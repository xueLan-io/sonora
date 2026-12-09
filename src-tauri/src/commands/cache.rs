//! 缓存治理：统一统计可以重建的缓存体积，清理一律移入回收站或 `data/.trash`。
//!
//! 这里只碰缓存产物——封面缓存、歌词版本归档、场景壁纸解包结果、视频兼容缓存、
//! 解密工作区与解密产物。`library.redb`、`library.stats.sqlite`、用户音乐文件与
//! 正在使用的封面一律不动。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use tauri::State;

use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::state::{AppState, Settings};

/// 未被引用的封面保护期：刚换下来的封面可能还显示在播放页或列表里，先留 7 天。
const COVER_MIN_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// `covers/.trash/<unix戳>/` 里孤儿封面的保留期。
///
/// 启动回收只"改名不删除"，是为了让换错封面的人还能找回原图；但没人清理的话
/// 这个目录只增不减——实测换过一次封面、启动一次就攒下 120 个文件 7.4 MB。
/// 给两周反悔窗口，之后才真正从磁盘上消失（优先系统回收站）。
const COVER_TRASH_RETENTION: Duration = Duration::from_secs(14 * 24 * 60 * 60);

const COVER_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];

/// 手动清理走系统回收站；应用自己的后台回收只挪进 `.trash`。
#[derive(Clone, Copy, PartialEq)]
enum Removal {
    Recycle,
    Stash,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheItem {
    pub id: String,
    pub label: String,
    /// 给用户看的一句话说明：清什么、什么会留下来
    pub note: String,
    /// 该项当前的总体积（文件数 / 字节）
    pub files: u64,
    pub bytes: u64,
    /// 本次真正会被移走的量（封面只算未被引用的旧文件）
    pub removable_files: u64,
    pub removable_bytes: u64,
    /// 可能是唯一副本，需要单独强提示且默认不勾选
    pub sensitive: bool,
    pub default_checked: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheReport {
    pub items: Vec<CacheItem>,
    pub files: u64,
    pub bytes: u64,
    /// 清理去向的说明（回收站 / data/.trash）
    pub trash_note: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanItemResult {
    pub id: String,
    pub label: String,
    pub files: u64,
    pub bytes: u64,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanResult {
    pub items: Vec<CleanItemResult>,
    pub files: u64,
    pub bytes: u64,
    pub failed: usize,
}

// ---------------------------------------------------------------------------
// 通用工具
// ---------------------------------------------------------------------------

fn path_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn tree_totals(path: &Path) -> (u64, u64) {
    let mut files = 0;
    let mut bytes = 0;
    fn walk(path: &Path, files: &mut u64, bytes: &mut u64) {
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    walk(&entry.path(), files, bytes);
                }
            }
        } else if meta.is_file() {
            *files += 1;
            *bytes = bytes.saturating_add(meta.len());
        }
    }
    walk(path, &mut files, &mut bytes);
    (files, bytes)
}

fn is_fresh(modified: Option<SystemTime>, now: SystemTime, age: Duration) -> bool {
    match modified {
        Some(time) => now.duration_since(time).map(|d| d < age).unwrap_or(true),
        // 读不到修改时间就当作还在用，宁可留着。
        None => true,
    }
}

/// 仍在被引用的封面（大小写与分隔符归一化后的绝对路径）。
/// 歌单封面与曲目封面共用 data/covers，两者都要算引用，否则独立封面会被启动清理误回收。
fn referenced_covers(db: &Db) -> HashSet<String> {
    db.all_tracks()
        .unwrap_or_default()
        .iter()
        .filter_map(|track| track.cover_path.as_deref())
        .chain(
            db.playlists()
                .unwrap_or_default()
                .iter()
                .filter_map(|playlist| playlist.cover_path.as_deref()),
        )
        .map(|path| path_key(Path::new(path)))
        .collect()
}

// ---------------------------------------------------------------------------
// 封面：扫描目录 + 求差集
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CoverPlan {
    total_files: u64,
    total_bytes: u64,
    orphan_files: u64,
    orphan_bytes: u64,
    orphans: Vec<PathBuf>,
}

/// 缩略图文件名 `{stem}_{size}.jpg` → `(stem, size)`；认不出就返回 None。
fn thumb_stem(name: &str) -> Option<(&str, u32)> {
    let stem = name.rsplit_once('.')?.0;
    let (head, tail) = stem.rsplit_once('_')?;
    tail.parse::<u32>().ok().map(|size| (head, size))
}

fn plan_covers(dir: &Path, referenced: &HashSet<String>, now: SystemTime) -> CoverPlan {
    let mut plan = CoverPlan::default();
    let mut kept_stems: HashSet<String> = HashSet::new();
    let mut cover_candidates: Vec<(PathBuf, u64)> = Vec::new();

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            // 只要封面目录的一级文件；`thumbs/`、`.trash/` 之类的目录单独处理。
            if !meta.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !COVER_EXTENSIONS.contains(&ext.as_str()) {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            plan.total_files += 1;
            plan.total_bytes = plan.total_bytes.saturating_add(meta.len());
            let used = referenced.contains(&path_key(&path));
            let fresh = is_fresh(meta.modified().ok(), now, COVER_MIN_AGE);
            if used || fresh {
                kept_stems.insert(stem);
            } else {
                cover_candidates.push((path, meta.len()));
            }
        }
    }

    let thumbs = dir.join("thumbs");
    if let Ok(entries) = std::fs::read_dir(&thumbs) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            plan.total_files += 1;
            plan.total_bytes = plan.total_bytes.saturating_add(meta.len());
            let name = path
                .file_name()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            // 缩略图跟着原图走：原图已删或已被判为无引用，缩略图一起清理。
            match thumb_stem(&name) {
                Some((stem, size)) => {
                    // 档位不在当前清单里（比如以前做过 128 档）就不再需要，原图还在也清掉。
                    let stale_tier = !crate::library::covers::THUMB_SIZES.contains(&size);
                    if stale_tier || !kept_stems.contains(stem) {
                        cover_candidates.push((path, meta.len()));
                    }
                }
                // 认不出的名字（含正在写的 `.jpg.tmp`）给 7 天保护期，别抢在写入中间删。
                None => {
                    if !is_fresh(meta.modified().ok(), now, COVER_MIN_AGE) {
                        cover_candidates.push((path, meta.len()));
                    }
                }
            }
        }
    }

    for (path, bytes) in cover_candidates {
        plan.orphans.push(path);
        plan.orphan_files += 1;
        plan.orphan_bytes = plan.orphan_bytes.saturating_add(bytes);
    }
    plan
}

fn clean_covers(
    data_dir: &Path,
    covers: &Path,
    db: &Db,
    mode: Removal,
) -> Result<(u64, u64), String> {
    let plan = plan_covers(covers, &referenced_covers(db), SystemTime::now());
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    // 启动时的自动回收只挪进 covers/.trash（安静、可找回），不往系统回收站里塞
    // 上百张用户没主动删过的图；手动清理才走回收站。
    let bin = covers.join(".trash").join(crate::util::trash_stamp());
    for path in &plan.orphans {
        let size = std::fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
        match mode {
            Removal::Recycle => crate::util::discard(data_dir, path)?,
            Removal::Stash => crate::util::stash(&bin, path)?,
        }
        files += 1;
        bytes = bytes.saturating_add(size);
    }
    let thumbs = covers.join("thumbs");
    if thumbs.is_dir() && std::fs::read_dir(&thumbs).map(|mut d| d.next().is_none()).unwrap_or(false) {
        let _ = std::fs::remove_dir(&thumbs);
    }
    // 收回站里过期的批次：自动回收（Stash）只清满保留期的，用户手动清理
    // （Recycle）连回收站一起清空——否则"清理缓存"清不掉任何东西。
    let (trash_files, trash_bytes) = purge_cover_trash(data_dir, covers, mode);
    files += trash_files;
    bytes = bytes.saturating_add(trash_bytes);
    Ok((files, bytes))
}

/// 清理 `covers/.trash/<unix戳>/` 的批次，返回删掉的文件数/字节数。
///
/// 保留期只约束自动回收：`Stash` 只清满 `COVER_TRASH_RETENTION` 的批次，
/// `Recycle`（用户手动清理）整批清空。批次目录名就是入站时刻（`util::trash_stamp`），
/// **只认这个名字**：认不出来的一律保留，绝不按 mtime 猜——mtime 会被复制、解压、
/// 备份还原改掉。
fn purge_cover_trash(data_dir: &Path, covers: &Path, mode: Removal) -> (u64, u64) {
    let bin = covers.join(".trash");
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0);
    let batches = match mode {
        // 用户点名清理：回收站不再保留，整批清空。
        Removal::Recycle => cover_trash_batches(&bin),
        Removal::Stash => expired_cover_trash(&bin, now),
    };
    let mut files = 0u64;
    let mut bytes = 0u64;
    for path in batches {
        let (batch_files, batch_bytes) = tree_totals(&path);
        if crate::util::discard(data_dir, &path).is_ok() {
            files += batch_files;
            bytes = bytes.saturating_add(batch_bytes);
        }
    }
    if std::fs::read_dir(&bin).map(|mut d| d.next().is_none()).unwrap_or(false) {
        let _ = std::fs::remove_dir(&bin);
    }
    (files, bytes)
}

fn cover_trash_batches(bin: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(bin) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

/// 过期批次的纯选择逻辑：只按目录名里的 unix 戳判，不做任何 I/O 删除。
fn expired_cover_trash(bin: &Path, now: u64) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(bin) else {
        return Vec::new();
    };
    let mut expired = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(stamp) = path
            .file_name()
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        if now.saturating_sub(stamp) >= COVER_TRASH_RETENTION.as_secs() {
            expired.push(path);
        }
    }
    expired
}

/// 启动时后台跑一次：回收"没被任何曲目引用且超过 7 天"的封面（含其缩略图），
/// 再清掉 `covers/.trash` 里躺过 14 天的批次。失败静默——清理是维护动作。
pub fn sweep_covers(data_dir: &Path, covers: &Path, db: &Db) -> usize {
    match clean_covers(data_dir, covers, db, Removal::Stash) {
        Ok((files, _)) => files as usize,
        Err(_) => 0,
    }
}

// ---------------------------------------------------------------------------
// 其余项目
// ---------------------------------------------------------------------------

fn clean_path(data_dir: &Path, path: &Path) -> Result<(u64, u64), String> {
    if !path.exists() {
        return Ok((0, 0));
    }
    let totals = tree_totals(path);
    crate::util::discard(data_dir, path)?;
    Ok(totals)
}

/// 解密临时目录与报告分两处，合并成一个清理项。
fn clean_decrypt_work(data_dir: &Path) -> Result<(u64, u64), String> {
    let (mut files, mut bytes) = clean_path(data_dir, &data_dir.join("decrypt-work"))?;
    let (report_files, report_bytes) = clean_path(data_dir, &data_dir.join("decrypt-reports"))?;
    files += report_files;
    bytes = bytes.saturating_add(report_bytes);
    Ok((files, bytes))
}

fn lyrics_stats(data_dir: &Path) -> (u64, u64) {
    let dir = data_dir.join("lyrics");
    let (mut files, mut bytes) = tree_totals(&dir.join("versions"));
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("");
            if name.ends_with(".versions.json") {
                if let Ok(meta) = std::fs::metadata(&path) {
                    files += 1;
                    bytes = bytes.saturating_add(meta.len());
                }
            }
        }
    }
    (files, bytes)
}

/// 歌词版本：整目录移走，同时把索引也挪开——索引留着就会指向已删版本。
/// 活跃歌词（`lyrics/<id>.json` 缓存与随音频旁车）不属于版本库，保持不动，
/// 所以清理之后当前显示的歌词、以及手动校准过的延迟都还在。
fn clean_lyrics(data_dir: &Path) -> Result<(u64, u64), String> {
    let (mut files, mut bytes) = clean_path(data_dir, &data_dir.join("lyrics").join("versions"))?;
    let dir = data_dir.join("lyrics");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path.file_name().and_then(|v| v.to_str()).unwrap_or("");
            if !name.ends_with(".versions.json") {
                continue;
            }
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            crate::util::discard(data_dir, &path)?;
            files += 1;
            bytes = bytes.saturating_add(size);
        }
    }
    Ok((files, bytes))
}

/// 播放路径落在 data/decrypted 里面的曲目数量：清理解密产物会让它们失效。
fn decrypted_track_count(db: &Db, data_dir: &Path) -> usize {
    let root = path_key(&data_dir.join("decrypted"));
    let prefix = format!("{root}\\");
    db.all_tracks()
        .unwrap_or_default()
        .iter()
        .filter(|track| path_key(Path::new(&track.path)).starts_with(&prefix))
        .count()
}

/// 设置里仍被引用的场景（`wallpapers` 中 kind=scene 的条目）。
fn referenced_scenes(data_dir: &Path, settings: &Settings) -> HashSet<String> {
    let root = data_dir.join("scenes");
    settings
        .wallpapers
        .iter()
        .filter(|entry| entry.kind == "scene")
        .filter_map(|entry| {
            let dir = Path::new(&entry.media_path).parent()?;
            // 只认直接落在 scenes 根下的一级解包目录，别把别处的同名目录当引用。
            if path_key(dir.parent()?) != path_key(&root) {
                return None;
            }
            dir.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect()
}

fn scenes_stats(data_dir: &Path, settings: &Settings) -> (u64, u64, u64, u64) {
    let root = data_dir.join("scenes");
    let (total_files, total_bytes) = tree_totals(&root);
    let keep = referenced_scenes(data_dir, settings);
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            let name = path.file_name().map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
            if keep.contains(&name) {
                continue;
            }
            let (f, b) = tree_totals(&path);
            files += f;
            bytes = bytes.saturating_add(b);
        }
    }
    (total_files, total_bytes, files, bytes)
}

fn clean_scenes(data_dir: &Path, settings: &Settings) -> Result<(u64, u64), String> {
    let root = data_dir.join("scenes");
    let keep = referenced_scenes(data_dir, settings);
    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            let name = path.file_name().map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
            if keep.contains(&name) {
                continue;
            }
            let (f, b) = clean_path(data_dir, &path)?;
            files += f;
            bytes = bytes.saturating_add(b);
        }
    }
    Ok((files, bytes))
}

// ---------------------------------------------------------------------------
// 报告
// ---------------------------------------------------------------------------

fn build_report(data_dir: &Path, covers: &Path, db: &Db, settings: &Settings) -> CacheReport {
    let now = SystemTime::now();
    let cover_plan = plan_covers(covers, &referenced_covers(db), now);
    let (lyric_files, lyric_bytes) = lyrics_stats(data_dir);
    let (scene_files, scene_bytes, scene_rm_files, scene_rm_bytes) = scenes_stats(data_dir, settings);
    let (video_files, video_bytes) = tree_totals(&data_dir.join("video-cache"));
    let (work_files, work_bytes) = {
        let (f, b) = tree_totals(&data_dir.join("decrypt-work"));
        let (f2, b2) = tree_totals(&data_dir.join("decrypt-reports"));
        (f + f2, b.saturating_add(b2))
    };
    let (decrypted_files, decrypted_bytes) = tree_totals(&data_dir.join("decrypted"));

    let items = vec![
        CacheItem {
            id: "covers".into(),
            label: "封面缓存".into(),
            note: if cover_plan.orphan_files > 0 {
                "只清理没有被任何曲目引用、且 7 天前就没再动过的旧封面；正在使用的封面保留。".into()
            } else {
                "没有被任何曲目引用的旧封面：暂时没有。".into()
            },
            files: cover_plan.total_files,
            bytes: cover_plan.total_bytes,
            removable_files: cover_plan.orphan_files,
            removable_bytes: cover_plan.orphan_bytes,
            sensitive: false,
            default_checked: true,
        },
        CacheItem {
            id: "lyrics".into(),
            label: "歌词版本".into(),
            note: "已下载/导入并归档的歌词版本会移除，需要时可以重新搜索下载；当前显示的歌词与手动校准的时间轴保留。".into(),
            files: lyric_files,
            bytes: lyric_bytes,
            removable_files: lyric_files,
            removable_bytes: lyric_bytes,
            sensitive: false,
            default_checked: true,
        },
        CacheItem {
            id: "scenes".into(),
            label: "场景壁纸解包".into(),
            note: "设置里已经不再使用的场景解包结果（纹理与清单）；正在缓存的场景保留，重新导入源包即可重建。".into(),
            files: scene_files,
            bytes: scene_bytes,
            removable_files: scene_rm_files,
            removable_bytes: scene_rm_bytes,
            sensitive: false,
            default_checked: true,
        },
        CacheItem {
            id: "video-cache".into(),
            label: "视频兼容缓存".into(),
            note: "为兼容播放转出的视频副本；原视频不动，下次兼容播放时重新转换。".into(),
            files: video_files,
            bytes: video_bytes,
            removable_files: video_files,
            removable_bytes: video_bytes,
            sensitive: false,
            default_checked: true,
        },
        CacheItem {
            id: "decrypt-work".into(),
            label: "解密工作区".into(),
            note: "解密过程的临时文件与报告，不参与播放；任务进行中无法清理。".into(),
            files: work_files,
            bytes: work_bytes,
            removable_files: work_files,
            removable_bytes: work_bytes,
            sensitive: false,
            default_checked: true,
        },
        CacheItem {
            id: "decrypted".into(),
            label: "解密产物".into(),
            note: {
                let in_use = decrypted_track_count(db, data_dir);
                let base = "data/decrypted 里的解密音频。它可能是这些歌曲的唯一副本，清理后只能回到原始加密文件重新解密。";
                if in_use > 0 {
                    format!("{base}当前有 {in_use} 首曲目的播放路径就在这里，清理后这些曲目会播放失败，需要用「失效修复」重新定位。")
                } else {
                    base.to_string()
                }
            },
            files: decrypted_files,
            bytes: decrypted_bytes,
            removable_files: decrypted_files,
            removable_bytes: decrypted_bytes,
            sensitive: true,
            default_checked: false,
        },
    ];

    let files = items.iter().map(|item| item.removable_files).sum();
    let bytes = items.iter().map(|item| item.removable_bytes).sum();
    CacheReport {
        items,
        files,
        bytes,
        trash_note: "清理不是永久删除：文件会移入系统回收站；回收站不可用时改放 data/.trash/<时间>。".into(),
    }
}

// ---------------------------------------------------------------------------
// 命令
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn cache_report(state: State<'_, AppState>) -> AppResult<CacheReport> {
    let db = state.db.clone();
    let data_dir = state.data_dir.clone();
    let covers = state.covers_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let settings = Settings::load(&db);
        build_report(&data_dir, &covers, &db, &settings)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

/// 清理指定项。按项独立执行，单项失败不影响其它项，失败原因回传给界面。
#[tauri::command]
pub async fn clean_cache(
    state: State<'_, AppState>,
    jobs: State<'_, crate::commands::video_compat::VideoJobs>,
    items: Vec<String>,
) -> AppResult<CleanResult> {
    let known = ["covers", "lyrics", "scenes", "video-cache", "decrypt-work", "decrypted"];
    let mut picked: Vec<String> = Vec::new();
    for id in items {
        if !known.contains(&id.as_str()) {
            return Err(AppError::Invalid(format!("未知的缓存项：{id}")));
        }
        if !picked.contains(&id) {
            picked.push(id);
        }
    }
    if picked.is_empty() {
        return Err(AppError::Invalid("请先选择要清理的缓存".into()));
    }
    let db = state.db.clone();
    let data_dir = state.data_dir.clone();
    let covers = state.covers_dir.clone();
    let video_busy = jobs.active();
    tauri::async_runtime::spawn_blocking(move || {
        let settings = Settings::load(&db);
        let mut results = Vec::new();
        for id in picked {
            let outcome = match id.as_str() {
                "covers" => {
                    let plan = plan_covers(&covers, &referenced_covers(&db), SystemTime::now());
                    let expected = (plan.orphan_files, plan.orphan_bytes);
                    clean_covers(&data_dir, &covers, &db, Removal::Recycle).map(|_| expected)
                }
                "lyrics" => clean_lyrics(&data_dir),
                "scenes" => clean_scenes(&data_dir, &settings),
                "video-cache" => {
                    if video_busy {
                        Err("请先停止视频兼容转换和视频播放".to_string())
                    } else {
                        clean_path(&data_dir, &data_dir.join("video-cache"))
                    }
                }
                "decrypt-work" => clean_decrypt_work(&data_dir),
                "decrypted" => clean_path(&data_dir, &data_dir.join("decrypted")),
                _ => unreachable!(),
            };
            results.push(match outcome {
                Ok((files, bytes)) => CleanItemResult {
                    id: id.clone(),
                    label: label_of(&id).into(),
                    files,
                    bytes,
                    ok: true,
                    error: None,
                },
                Err(error) => {
                    let (files, bytes) = stats_of(&id, &data_dir, &covers, &db, &settings);
                    CleanItemResult {
                        id: id.clone(),
                        label: label_of(&id).into(),
                        files,
                        bytes,
                        ok: false,
                        error: Some(error),
                    }
                }
            });
        }
        let files = results.iter().filter(|r| r.ok).map(|r| r.files).sum();
        let bytes = results.iter().filter(|r| r.ok).map(|r| r.bytes).sum();
        CleanResult {
            failed: results.iter().filter(|r| !r.ok).count(),
            items: results,
            files,
            bytes,
        }
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

fn label_of(id: &str) -> &'static str {
    match id {
        "covers" => "封面缓存",
        "lyrics" => "歌词版本",
        "scenes" => "场景壁纸解包",
        "video-cache" => "视频兼容缓存",
        "decrypt-work" => "解密工作区",
        "decrypted" => "解密产物",
        _ => "缓存",
    }
}

/// 失败时回填该项原有体积，界面仍能显示"这次没变"。
fn stats_of(
    id: &str,
    data_dir: &Path,
    covers: &Path,
    db: &Db,
    settings: &Settings,
) -> (u64, u64) {
    match id {
        "covers" => {
            let plan = plan_covers(covers, &referenced_covers(db), SystemTime::now());
            (plan.orphan_files, plan.orphan_bytes)
        }
        "lyrics" => lyrics_stats(data_dir),
        "scenes" => {
            let (_, _, files, bytes) = scenes_stats(data_dir, settings);
            (files, bytes)
        }
        "decrypt-work" => {
            let (f, b) = tree_totals(&data_dir.join("decrypt-work"));
            let (f2, b2) = tree_totals(&data_dir.join("decrypt-reports"));
            (f + f2, b.saturating_add(b2))
        }
        _ => tree_totals(&data_dir.join(if id == "video-cache" { "video-cache" } else { "decrypted" })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sonora-cache-{}-{tag}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn age(path: &Path, days: u64) {
        let time = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    #[test]
    fn cover_plan_keeps_referenced_and_fresh_and_claims_orphans_with_their_thumbs() {
        let root = temp("plan");
        let covers = root.join("covers");
        std::fs::create_dir_all(covers.join("thumbs")).unwrap();
        let referenced = covers.join("aaaa.jpg");
        let orphan = covers.join("bbbb.jpg");
        let fresh = covers.join("cccc.jpg");
        for path in [&referenced, &orphan, &fresh] {
            std::fs::write(path, b"image-bytes").unwrap();
        }
        age(&referenced, 30);
        age(&orphan, 30);
        age(&fresh, 1);
        std::fs::write(covers.join("thumbs/aaaa_96.jpg"), b"thumb").unwrap();
        std::fs::write(covers.join("thumbs/bbbb_96.jpg"), b"thumb").unwrap();
        std::fs::write(covers.join("thumbs/dddd_96.jpg"), b"thumb").unwrap();
        age(&covers.join("thumbs/aaaa_96.jpg"), 30);
        age(&covers.join("thumbs/bbbb_96.jpg"), 30);
        age(&covers.join("thumbs/dddd_96.jpg"), 30);

        let used: HashSet<String> = [path_key(&referenced)].into_iter().collect();
        let plan = plan_covers(&covers, &used, SystemTime::now());

        let names: Vec<String> = plan
            .orphans
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(names.contains(&"bbbb.jpg".to_string()), "未被引用的旧封面应清理");
        assert!(
            names.contains(&"bbbb_96.jpg".to_string()),
            "无引用封面的缩略图应一起清理：{names:?}"
        );
        assert!(
            names.contains(&"dddd_96.jpg".to_string()),
            "原图已不存在的缩略图应清理"
        );
        assert!(!names.contains(&"aaaa.jpg".to_string()), "被引用的封面不能动");
        assert!(!names.contains(&"aaaa_96.jpg".to_string()), "被引用封面的缩略图不能动");
        assert!(!names.contains(&"cccc.jpg".to_string()), "7 天内动过的封面先留着");
        assert_eq!(plan.total_files, 6);
        assert_eq!(plan.orphan_files, 3);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn report_only_offers_scenes_that_settings_no_longer_reference() {
        let root = temp("scenes");
        let data = root.join("data");
        for id in ["keep", "stale"] {
            let dir = data.join("scenes").join(id);
            std::fs::create_dir_all(dir.join("textures")).unwrap();
            std::fs::write(dir.join("manifest.json"), b"{}").unwrap();
            std::fs::write(dir.join("textures/a.png"), b"tex").unwrap();
        }
        let mut settings = Settings::default();
        let mut entry = crate::state::WallpaperSettings::default();
        entry.id = "scene:keep".into();
        entry.kind = "scene".into();
        entry.media_path = data
            .join("scenes/keep/manifest.json")
            .to_string_lossy()
            .into_owned();
        settings.wallpapers.push(entry);

        let (total_files, _, removable_files, _) = scenes_stats(&data, &settings);
        assert_eq!(total_files, 4);
        assert_eq!(removable_files, 2, "只清理设置里不再引用的场景目录");

        let removed = clean_scenes(&data, &settings).unwrap();
        assert_eq!(removed.0, 2);
        assert!(data.join("scenes/keep").is_dir(), "正在用的场景必须保留");
        assert!(!data.join("scenes/stale").exists(), "未被引用的场景应移走");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn trash_batches_expire_by_directory_stamp_only() {
        let root = temp("trash-purge");
        let bin = root.join(".trash");
        let now = 1_800_000_000u64;
        let retention = COVER_TRASH_RETENTION.as_secs();
        let ancient = bin.join((now - retention - 86400).to_string());
        let edge = bin.join((now - retention).to_string());
        let fresh = bin.join((now - 60).to_string());
        let unnamed = bin.join("not-a-stamp");
        for dir in [&ancient, &edge, &fresh, &unnamed] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        }

        let mut expired: Vec<String> = expired_cover_trash(&bin, now)
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        expired.sort();
        let mut expected = vec![(now - retention - 86400).to_string(), (now - retention).to_string()];
        expected.sort();
        assert_eq!(
            expired, expected,
            "只清理满保留期的批次；认不出名字的目录一律保留，不按 mtime 猜"
        );
        assert_eq!(
            cover_trash_batches(&bin).len(),
            4,
            "手动清理不看保留期，四批全清（含认不出名字的那批）"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn quiet_sweep_only_stashes_unreferenced_old_covers() {
        let root = temp("sweep");
        let data = root.join("data");
        let covers = data.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let referenced = covers.join("aaaa.jpg");
        let orphan = covers.join("bbbb.jpg");
        std::fs::write(&referenced, b"used-image").unwrap();
        std::fs::write(&orphan, b"orphan-image").unwrap();
        age(&referenced, 30);
        age(&orphan, 30);
        let db = Db::open(&root.join("library.redb")).unwrap();
        let track = crate::models::Track {
            id: "one".into(),
            path: root.join("song.wav").to_string_lossy().into_owned(),
            cover_path: Some(referenced.to_string_lossy().into_owned()),
            ..Default::default()
        };
        db.upsert_track(&track).unwrap();

        let removed = sweep_covers(&data, &covers, &db);
        assert_eq!(removed, 1);
        assert!(referenced.is_file(), "被引用的封面不能被回收");
        assert!(!orphan.exists(), "无引用旧封面应移出缓存目录");
        let trash = covers.join(".trash");
        let stashed: Vec<String> = std::fs::read_dir(&trash)
            .unwrap()
            .flatten()
            .flat_map(|stamp| std::fs::read_dir(stamp.path()).unwrap().flatten())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(stashed, vec!["bbbb.jpg".to_string()], "应改名进 covers/.trash，而不是直接删");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn quiet_sweep_keeps_covers_referenced_only_by_playlists() {
        let root = temp("playlist-cover-sweep");
        let data = root.join("data");
        let covers = data.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let playlist_cover = covers.join("cccc.jpg");
        let orphan = covers.join("dddd.jpg");
        std::fs::write(&playlist_cover, b"used-image").unwrap();
        std::fs::write(&orphan, b"orphan-image").unwrap();
        age(&playlist_cover, 30);
        age(&orphan, 30);
        let db = Db::open(&root.join("library.redb")).unwrap();
        db.upsert_playlist(&crate::models::Playlist {
            id: "p".into(),
            cover_path: Some(playlist_cover.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();

        assert_eq!(sweep_covers(&data, &covers, &db), 1);
        assert!(playlist_cover.is_file(), "歌单独立封面不能被当作孤儿回收");
        assert!(!orphan.exists());
        drop(db);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn lyrics_cleanup_moves_versions_and_indexes_but_keeps_active_lyrics() {
        let root = temp("lyrics");
        let data = root.join("data");
        let lyrics = data.join("lyrics");
        std::fs::create_dir_all(lyrics.join("versions")).unwrap();
        std::fs::write(lyrics.join("versions/abc.json"), b"{\"lines\":[]}").unwrap();
        std::fs::write(lyrics.join("abc.versions.json"), b"{}").unwrap();
        std::fs::write(lyrics.join("active.json"), b"{\"lines\":[]}").unwrap();

        let (files, bytes) = clean_lyrics(&data).unwrap();
        assert_eq!(files, 2);
        assert!(bytes > 0);
        assert!(!lyrics.join("versions").exists(), "版本目录应整体移走");
        assert!(!lyrics.join("abc.versions.json").exists(), "索引也应移走，避免指向已删版本");
        assert!(lyrics.join("active.json").is_file(), "当前显示的歌词缓存必须保留");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn report_lists_every_entry_and_never_marks_decrypted_as_default() {
        let root = temp("report");
        let data = root.join("data");
        let covers = data.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let db = Db::open(&root.join("library.redb")).unwrap();
        let settings = Settings::default();
        let report = build_report(&data, &covers, &db, &settings);
        let ids: Vec<&str> = report.items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(
            ids,
            ["covers", "lyrics", "scenes", "video-cache", "decrypt-work", "decrypted"]
        );
        let decrypted = report.items.iter().find(|item| item.id == "decrypted").unwrap();
        assert!(decrypted.sensitive);
        assert!(!decrypted.default_checked);
        assert!(report.items.iter().filter(|i| i.id != "decrypted").all(|i| i.default_checked));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn thumb_stem_parses_only_size_suffixes() {
        assert_eq!(thumb_stem("abcdef_96.jpg"), Some(("abcdef", 96)));
        assert_eq!(thumb_stem("abcdef_320.jpeg"), Some(("abcdef", 320)));
        assert_eq!(thumb_stem("abcdef.jpg"), None);
        assert_eq!(thumb_stem("abc_def_x.jpg"), None);
        // 正在写的临时文件不能被当成缩略图
        assert_eq!(thumb_stem("abcdef_96.jpg.tmp"), None);
    }

    #[test]
    fn cover_plan_reclaims_stale_tier_and_unknown_thumbs() {
        let root = temp("thumb-tier");
        let covers = root.join("covers");
        let thumbs = covers.join("thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let original = covers.join("keepme.jpg");
        std::fs::write(&original, b"img").unwrap();
        let current = thumbs.join("keepme_96.jpg");
        let stale = thumbs.join("keepme_128.jpg");
        let unknown = thumbs.join("garbage.bin");
        for path in [&current, &stale, &unknown] {
            std::fs::write(path, b"thumb").unwrap();
            age(path, 30);
        }

        let mut referenced = HashSet::new();
        referenced.insert(path_key(&original));
        let plan = plan_covers(&covers, &referenced, SystemTime::now());

        assert!(
            plan.orphans.contains(&stale),
            "档位已废弃的缩略图即使原图还在也要回收"
        );
        assert!(plan.orphans.contains(&unknown), "认不出的旧文件过了保护期一并回收");
        assert!(!plan.orphans.contains(&current), "当前档位且原图在用，必须保留");
        assert!(!plan.orphans.contains(&original), "原图在用，不能回收");
        std::fs::remove_dir_all(root).ok();
    }
}
