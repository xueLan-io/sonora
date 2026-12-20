//! 资料库扫描：遍历目录 -> 解析标签 -> 提取封面缓存 -> 写入数据库。

pub mod artists;
pub mod covers;
pub mod cue;
pub mod matching;
pub mod repair;
pub mod tags;
pub mod tidy;

use crate::error::AppResult;
use crate::library::tags::{parse_file, ParsedTrack};
use crate::models::Track;
use crate::util;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

static SCAN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn fingerprint(path: &Path) -> AppResult<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// S234：启动时补齐丢失的指纹（文件还在就按内容 SHA-256 重算）。
/// 曲目 id / 收藏 / 歌单引用一律不动，只补 fingerprint 与文件时间戳，
/// 与 scan_inner 的回填口径一致；文件已失效的记录留给用户走「失效修复」。
pub fn backfill_fingerprints(db: &crate::db::Db) -> AppResult<usize> {
    let mut done = 0usize;
    for mut track in db.all_tracks()? {
        if track.fingerprint.is_some() {
            continue;
        }
        let path = Path::new(&track.path);
        if !path.is_file() {
            continue;
        }
        let Ok(hash) = fingerprint(path) else { continue };
        track.fingerprint = Some(hash);
        track.file_modified_ms = modified_ms(path);
        track.file_size = std::fs::metadata(path)
            .map(|m| m.len())
            .unwrap_or(track.file_size);
        db.upsert_track(&track)?;
        done += 1;
    }
    Ok(done)
}

fn modified_ms(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

#[derive(serde::Serialize, Clone, Debug, Default)]
pub struct ScanResult {
    pub added: usize,
    pub updated: usize,
    pub relocated: usize,
    pub merged: usize,
    pub failed: usize,
    pub errors: Vec<String>,
    /// 用户请求取消后提前结束；已完成部分保留
    #[serde(default)]
    pub cancelled: bool,
}

/// 扫描行为选项：`quality_merge` 开启同曲不同字节（不同音质版本）的自动合并；
/// `owned_dir` 为应用数据目录，音质并列时目录内的路径让位于外部音乐目录。
#[derive(Clone, Copy, Default)]
pub struct ScanOptions<'a> {
    pub quality_merge: bool,
    pub owned_dir: Option<&'a Path>,
}

/// 封面缓存目录下的文件名：内容寻址，同一张图无论被多少曲目引用都只落一份。
/// 旧版文件名是 `{fnv1a(曲目 id)}.{ext}`，改名只影响新写入，
/// 已有 `track.cover_path` 继续指向旧文件，不迁移、不清空（由清理器按引用关系回收）。
fn cover_file_name(digest: &str, ext: &str) -> String {
    format!("{digest}.{ext}")
}

/// 把封面字节写入缓存目录，返回缓存路径。
/// 同名文件已存在即同一份内容：直接复用，不重写（避免无谓 IO 与触发缩略图重生成）。
pub fn save_cover(covers_dir: &Path, bytes: &[u8]) -> Option<String> {
    if bytes.len() < 32 {
        return None;
    }
    let ext = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        "png"
    } else {
        return None;
    };
    std::fs::create_dir_all(covers_dir).ok()?;
    let digest = format!("{:x}", Sha256::digest(bytes));
    let path = covers_dir.join(cover_file_name(&digest, ext));
    if !path.is_file() {
        // 先写临时文件再改名：中途失败不会留下一个内容不符、又因为"已存在"永不复写的坏封面。
        let temporary = covers_dir.join(format!(".{digest}.tmp"));
        if std::fs::write(&temporary, bytes).is_err() {
            let _ = std::fs::remove_file(&temporary);
            return None;
        }
        if std::fs::rename(&temporary, &path).is_err() {
            let _ = std::fs::remove_file(&temporary);
            return None;
        }
    }
    // 缺哪档缩略图补哪档（幂等）：复用的文件在缩略图被清掉后也能恢复，
    // 老库的其余文件由启动时的 backfill 线程处理。
    covers::ensure_thumbs(&path);
    Some(path.to_string_lossy().to_string())
}

/// 构建曲目记录；`existing` 用于跳过重复的封面提取
pub fn build_track(path: &Path, covers_dir: &Path, existing: Option<&Track>) -> AppResult<Track> {
    let parsed: ParsedTrack = parse_file(path)?;
    let file_size = std::fs::metadata(path)?.len();
    let file_modified_ms = modified_ms(path);
    let fingerprint = match existing.filter(|t| {
        t.file_size == file_size
            && t.file_modified_ms.is_some()
            && t.file_modified_ms == file_modified_ms
    }) {
        Some(t) if t.fingerprint.is_some() => t.fingerprint.clone().unwrap(),
        _ => fingerprint(path)?,
    };
    let id = existing
        .map(|t| t.id.clone())
        .unwrap_or_else(|| format!("sha256:{fingerprint}"));

    // S233：缓存目录搬家后 cover_path 可能失效；除内嵌封面外还要认随音频保存的
    // `.sonora.cover` 旁车文件，否则「重启后全部封面丢失」明明有备份也恢复不回来。
    let cover_bytes = parsed
        .cover
        .clone()
        .or_else(|| covers::read_sidecar(path));
    let cover_path = if let Some(cp) = existing.and_then(|t| t.cover_path.clone()) {
        if Path::new(&cp).exists() {
            Some(cp)
        } else {
            cover_bytes.as_ref().and_then(|b| save_cover(covers_dir, b))
        }
    } else {
        cover_bytes.as_ref().and_then(|b| save_cover(covers_dir, b))
    };

    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    Ok(Track {
        id,
        path: path.to_string_lossy().to_string(),
        fingerprint: Some(fingerprint),
        file_modified_ms,
        title: parsed.title,
        artist: parsed.artist.clone(),
        album: parsed.album,
        album_artist: if parsed.album_artist.is_empty() {
            parsed.artist
        } else {
            parsed.album_artist
        },
        genre: parsed.genre,
        year: parsed.year,
        track_no: parsed.track_no,
        disc_no: parsed.disc_no,
        duration_ms: parsed.duration_ms,
        sample_rate: parsed.sample_rate,
        channels: parsed.channels.max(1),
        bit_depth: parsed.bit_depth,
        bitrate_kbps: parsed.bitrate_kbps,
        format: util::format_name(path),
        cover_path,
        file_size,
        date_added: existing
            .map(|t| t.date_added)
            .unwrap_or_else(util::now_unix),
        supported: util::is_supported_format(path),
        cue_start_ms: 0,
        replay_gain_db: parsed.replay_gain_db,
        replay_gain_peak: parsed.replay_gain_peak,
    })
}

fn scan_inner(
    db: &crate::db::Db,
    files: &[PathBuf],
    cue_files: &[PathBuf],
    covers_dir: &Path,
    options: ScanOptions<'_>,
    on_progress: &dyn Fn(usize, usize, &str),
    cancel: &std::sync::atomic::AtomicBool,
) -> AppResult<ScanResult> {
    use std::sync::atomic::Ordering;
    let _guard = SCAN_LOCK
        .lock()
        .map_err(|e| crate::error::AppError::Other(e.to_string()))?;
    let mut result = ScanResult::default();
    on_progress(0, files.len(), "正在校验音乐索引…");
    let mut records = db.all_tracks()?;
    // Backfill old libraries while the files are still available. Missing old files
    // can only be matched using a unique, strict metadata candidate below.
    for track in &mut records {
        if cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            break;
        }
        if Path::new(&track.path).is_file()
            && (track.fingerprint.is_none()
                || track.file_modified_ms != modified_ms(Path::new(&track.path)))
        {
            if let Ok(hash) = fingerprint(Path::new(&track.path)) {
                track.fingerprint = Some(hash);
                track.file_modified_ms = modified_ms(Path::new(&track.path));
                // 文件可能在校验与读取元数据之间被外部移除：保留旧大小即可，
                // 不让单文件竞态中止整个扫描。
                track.file_size = std::fs::metadata(&track.path)
                    .map(|m| m.len())
                    .unwrap_or(track.file_size);
                db.upsert_track(track)?;
            }
        }
    }
    // 同曲索引：仅对同（标题,歌手,专辑）键的记录做同曲比对，避免逐文件全库扫描。
    // 存记录 ID 而非下标——扫描循环中 records 会随合并增删，下标会失效。
    let song_index: std::collections::HashMap<(String, String, String), Vec<String>> = {
        let mut map: std::collections::HashMap<(String, String, String), Vec<String>> =
            std::collections::HashMap::new();
        for t in records.iter() {
            if let Some(key) = song_key(t) {
                map.entry(key).or_default().push(t.id.clone());
            }
        }
        map
    };
    // CUE 分轨：先解析 cue 生成虚拟曲目；被引用的整轨音频不再单独入库
    let mut cue_audio: std::collections::HashSet<String> = std::collections::HashSet::new();
    for cue_path in cue_files {
        if cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            break;
        }
        on_progress(0, files.len(), "正在解析 CUE 分轨…");
        match import_cue(db, cue_path, covers_dir, &records) {
            Ok((referenced, added, updated)) => {
                result.added += added;
                result.updated += updated;
                for id in referenced {
                    cue_audio.insert(id);
                }
            }
            Err(e) => {
                result.failed += 1;
                // 与前端“完整原因如下”的承诺保持一致：上限放宽到 200 条，
                // 超出仍由 failed 计数表达，避免报告静默截断。
                if result.errors.len() < 200 {
                    result
                        .errors
                        .push(format!("{}: {e}", cue_path.to_string_lossy()));
                }
            }
        }
    }
    let total = files.len();
    let mut candidates_pool: Vec<Track> = Vec::new();
    for (i, path) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            break;
        }
        on_progress(i + 1, total, &path.to_string_lossy());
        if !path.exists() {
            result.failed += 1;
            continue;
        }
        let path_key = util::path_id(path).to_string();
        if cue_audio.contains(&path_key) {
            // 已按 CUE 虚拟分轨入库，跳过整轨
            continue;
        }
        let existing = records
            .iter()
            .find(|t| util::path_id(Path::new(&t.path)) == path_key)
            .cloned();
        match build_track(path, covers_dir, existing.as_ref()) {
            Ok(mut track) => {
                let mut matches: Vec<Track> = records
                    .iter()
                    .filter(|t| t.fingerprint.is_some() && t.fingerprint == track.fingerprint)
                    .cloned()
                    .collect();
                if let Some(t) = &existing {
                    if !matches.iter().any(|m| m.id == t.id) {
                        matches.push(t.clone());
                    }
                }
                // 整轨导入不得合并 CUE 虚拟分轨：scan_files 不携带 CUE 列表，
                // 指纹会命中全部虚拟轨并经 merge_tracks 销毁分轨（scan_folder
                // 已由 cue_audio 保护，这里兜底拖拽/指定文件路径）。
                if !track.id.starts_with("cue-")
                    && matches.iter().any(|t| t.id.starts_with("cue-"))
                {
                    continue;
                }
                let legacy: Vec<_> = records
                    .iter()
                    .filter(|t| {
                        t.fingerprint.is_none()
                            && !Path::new(&t.path).exists()
                            && legacy_match(t, &track)
                    })
                    .cloned()
                    .collect();
                if legacy.len() == 1 && !matches.iter().any(|t| t.id == legacy[0].id) {
                    matches.extend(legacy);
                }
                // 同曲不同字节（不同音质版本）参与同一竞选：胜者文件成为唯一记录。
                if options.quality_merge {
                    if let Some(key) = song_key(&track) {
                        if let Some(ids) = song_index.get(&key) {
                            for id in ids {
                                let Some(candidate) = records.iter().find(|t| &t.id == id) else {
                                    continue;
                                };
                                if !matches.iter().any(|m| m.id == candidate.id)
                                    && same_song(candidate, &track)
                                {
                                    matches.push(candidate.clone());
                                }
                            }
                        }
                    }
                }
                if matches.is_empty() {
                    result.added += 1;
                } else {
                    // 胜者 = 音质最优且文件在磁盘上的候选（详见 pick_winner）。
                    candidates_pool.clear();
                    candidates_pool.extend(matches.iter().cloned());
                    candidates_pool.push(track.clone());
                    let winner = pick_winner(&candidates_pool, options.owned_dir);
                    let winner_is_scanned = util::path_id(Path::new(&winner.path))
                        == util::path_id(Path::new(&track.path));
                    let merged = if winner_is_scanned {
                        // 扫描文件是胜者：以它的标签/指纹/位置为准，继承已有记录的身份与收藏。
                        let identity = matches
                            .iter()
                            .find(|t| {
                                util::path_id(Path::new(&t.path))
                                    == util::path_id(Path::new(&track.path))
                            })
                            .or_else(|| matches.iter().find(|t| t.id == track.id));
                        if let Some(record) = identity {
                            if util::path_id(Path::new(&record.path))
                                != util::path_id(Path::new(&track.path))
                            {
                                result.relocated += 1;
                            }
                            track.id = record.id.clone();
                            track.date_added = record.date_added;
                            if record
                                .cover_path
                                .as_ref()
                                .is_some_and(|p| Path::new(p).exists())
                            {
                                track.cover_path = record.cover_path.clone();
                            }
                        } else {
                            track.date_added = matches
                                .iter()
                                .map(|t| t.date_added)
                                .min()
                                .unwrap_or(track.date_added);
                        }
                        track
                    } else {
                        // 已有记录的文件胜出：记录保持指向胜者文件，扫描文件不再单独入库。
                        winner.clone()
                    };
                    result.updated += 1;
                    let aliases: Vec<String> = matches
                        .iter()
                        .filter(|t| t.id != merged.id)
                        .map(|t| t.id.clone())
                        .collect();
                    db.merge_tracks(&merged, &aliases)?;
                    result.merged += aliases.len();
                    records.retain(|t| t.id != merged.id && !aliases.contains(&t.id));
                    records.push(merged);
                    continue;
                }
                let aliases: Vec<String> = matches
                    .iter()
                    .filter(|t| t.id != track.id)
                    .map(|t| t.id.clone())
                    .collect();
                db.merge_tracks(&track, &aliases)?;
                result.merged += aliases.len();
                records.retain(|t| t.id != track.id && !aliases.contains(&t.id));
                records.push(track);
            }
            Err(e) => {
                result.failed += 1;
                // 与前端“完整原因如下”的承诺保持一致：上限放宽到 200 条，
                // 超出仍由 failed 计数表达，避免报告静默截断。
                if result.errors.len() < 200 {
                    result
                        .errors
                        .push(format!("{}: {e}", path.to_string_lossy()));
                }
            }
        }
    }
    Ok(result)
}

/// 解析单个 CUE 文件并为每个引用的音频文件生成虚拟曲目。
/// 返回（被引用音频的 path_id、新增数、更新数），供扫描主流程跳过整轨并计数。
fn import_cue(
    db: &crate::db::Db,
    cue_path: &Path,
    covers_dir: &Path,
    records: &[Track],
) -> AppResult<(Vec<String>, usize, usize)> {
    let bytes = std::fs::read(cue_path)?;
    let sheet = cue::parse_cue(&bytes);
    let referenced = cue::expand_virtual_tracks(cue_path, &sheet, &|audio| {
        crate::library::tags::parse_file(audio).ok().map(|p| p.duration_ms)
    });
    if referenced.is_empty() {
        return Err(crate::error::AppError::Invalid(
            "CUE 未引用任何可用的音频文件".into(),
        ));
    }
    let mut referenced_ids = Vec::new();
    let mut added = 0usize;
    let mut updated = 0usize;
    // 同一音频文件的标签/指纹只解析一次
    let mut tech_cache: std::collections::HashMap<String, (crate::library::tags::ParsedTrack, String, Option<u64>)> =
        std::collections::HashMap::new();
    for (audio, track, duration) in &referenced {
        let audio_key = util::path_id(audio).to_string();
        referenced_ids.push(audio_key.clone());
        let (tech, hash, audio_mtime) = match tech_cache.get(&audio_key) {
            Some(cached) => cached.clone(),
            None => {
                let tech = crate::library::tags::parse_file(audio).map_err(|e| {
                    crate::error::AppError::Other(format!("{}: {e}", audio.to_string_lossy()))
                })?;
                let existing_audio = records
                    .iter()
                    .find(|t| util::path_id(Path::new(&t.path)) == audio_key)
                    .cloned();
                let hash = existing_audio
                    .as_ref()
                    .and_then(|t| t.fingerprint.clone())
                    .unwrap_or_else(|| {
                        fingerprint(audio).unwrap_or_else(|_| {
                            format!("path-{:016x}", util::fnv1a(&audio_key))
                        })
                    });
                let mtime = modified_ms(audio);
                tech_cache.insert(audio_key.clone(), (tech.clone(), hash.clone(), mtime));
                (tech, hash, mtime)
            }
        };
        let id = format!("cue-{:016x}-{:02x}", util::fnv1a(&hash), track.number);
        let existing = db
            .track(&id)?
            .or_else(|| records.iter().find(|t| t.id == id).cloned());
        if existing.is_some() {
            updated += 1;
        } else {
            added += 1;
        }
        let mut record = cue::virtual_track(
            audio,
            &hash,
            &sheet,
            track,
            *duration,
            &tech,
            existing.as_ref(),
            audio_mtime,
        );
        if record.cover_path.is_none() {
            if let Some(cover) = tech
                .cover
                .as_ref()
                .and_then(|bytes| save_cover(covers_dir, bytes))
            {
                record.cover_path = Some(cover);
            }
        }
        if let Some(previous) = existing.as_ref() {
            if previous
                .cover_path
                .as_ref()
                .is_some_and(|p| Path::new(p).exists())
            {
                record.cover_path = previous.cover_path.clone();
            }
        }
        db.upsert_track(&record)?;
    }
    Ok((referenced_ids, added, updated))
}

fn legacy_match(a: &Track, b: &Track) -> bool {
    !a.title.trim().is_empty()
        && a.duration_ms > 0
        && a.title.trim().to_lowercase() == b.title.trim().to_lowercase()
        && a.artist.trim().to_lowercase() == b.artist.trim().to_lowercase()
        && a.album.trim().to_lowercase() == b.album.trim().to_lowercase()
        && a.duration_ms.abs_diff(b.duration_ms) <= 250
        && a.file_size == b.file_size
        && a.format == b.format
        && a.sample_rate == b.sample_rate
        && a.channels == b.channels
}

/// 模糊匹配用的标签归一：去掉版本/格式等括号附注，统一大小写与空白/标点，
/// 让「群青 (Remastered 2021) [FLAC]」与「群青」能落入同一首歌的候选池。
pub(crate) fn normalize_tag_text(value: &str) -> String {
    let mut plain = String::new();
    let mut depth = 0usize;
    for ch in value.chars() {
        if "（([【〔".contains(ch) {
            depth += 1;
        } else if "）)]】〕".contains(ch) {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            plain.push(ch);
        }
    }
    plain
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 同曲索引键：标题/歌手/专辑全部非空时才参与匹配（空字段之间不允许互相认作同一首）。
fn song_key(t: &Track) -> Option<(String, String, String)> {
    let title = normalize_tag_text(&t.title);
    if title.is_empty() {
        return None;
    }
    let artist_field = if t.artist.trim().is_empty() {
        &t.album_artist
    } else {
        &t.artist
    };
    let artist = normalize_tag_text(artist_field);
    if artist.is_empty() {
        return None;
    }
    let album = normalize_tag_text(&t.album);
    if album.is_empty() {
        return None;
    }
    Some((title, artist, album))
}

/// 同一首歌判定（保守）：标题/歌手/专辑完全一致、时长差 ≤3 秒，
/// 双方都可播放且非 CUE 虚拟分轨。不同音质版本（字节不同）据此归组。
pub fn same_song(a: &Track, b: &Track) -> bool {
    if a.id.starts_with("cue-") || b.id.starts_with("cue-") || !a.supported || !b.supported {
        return false;
    }
    if a.duration_ms == 0 || b.duration_ms == 0 || a.duration_ms.abs_diff(b.duration_ms) > 3000 {
        return false;
    }
    match (song_key(a), song_key(b)) {
        (Some(ka), Some(kb)) => ka == kb,
        _ => false,
    }
}

/// 音质排序键：无损优先，其次采样率、位深、码率、文件大小（数值大者音质优先）。
pub fn quality_key(t: &Track) -> (u8, u32, u32, u32, u64) {
    (
        u8::from(is_lossless_format(&t.format)),
        t.sample_rate,
        t.bit_depth.unwrap_or(0),
        t.bitrate_kbps.unwrap_or(0),
        t.file_size,
    )
}

fn is_lossless_format(format: &str) -> bool {
    let f = format.to_lowercase();
    ["flac", "wav", "aiff", "ape", "dsd", "wavpack", "true audio", "tak", "alac"]
        .iter()
        .any(|marker| f.contains(marker))
}

/// 路径是否位于应用数据目录内（音质并列时这些路径让位于外部音乐目录）。
fn owned_penalty(path: &Path, owned_dir: Option<&Path>) -> u8 {
    match owned_dir {
        Some(dir) => u8::from(path_starts_with(path, dir)),
        None => 0,
    }
}

fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    let p = util::path_id(path);
    let d = util::path_id(prefix);
    p.len() >= d.len()
        && p.starts_with(&d)
        && (p.len() == d.len() || p.as_bytes()[d.len()] == b'/')
}

/// 在同内容/同曲候选中选胜者。
/// 音质等级按指纹分组计算：字节相同的候选共享组内最高音质键——旧记录可能带着
/// 过时/缺失的码率元数据，逐条比较会让字节相同的副本之间也分出"音质差"，把胜者
/// 错误地拉回应用目录。同等级内外部目录（非应用数据目录）优先，再取入库更早者
/// （ID 与统计稳定）。全部候选文件缺失时退回最早入库记录。
pub fn pick_winner(candidates: &[Track], owned_dir: Option<&Path>) -> Track {
    use std::collections::HashMap;
    // 指纹 → 该组内（文件在盘的）最高音质键；None 指纹的旧记录共享一组。
    let mut group_quality: HashMap<Option<&str>, (u8, u32, u32, u32, u64)> = HashMap::new();
    for t in candidates {
        if Path::new(&t.path).is_file() {
            let key = t.fingerprint.as_deref();
            let quality = quality_key(t);
            let entry = group_quality.entry(key).or_insert(quality);
            if *entry < quality {
                *entry = quality;
            }
        }
    }
    let best = group_quality.values().copied().max();
    let mut pool: Vec<&Track> = candidates
        .iter()
        .filter(|t| {
            Path::new(&t.path).is_file()
                && group_quality.get(&t.fingerprint.as_deref()) == best.as_ref()
        })
        .collect();
    pool.sort_by(|a, b| {
        owned_penalty(Path::new(&a.path), owned_dir)
            .cmp(&owned_penalty(Path::new(&b.path), owned_dir))
            .then_with(|| a.date_added.cmp(&b.date_added))
            .then_with(|| a.id.cmp(&b.id))
    });
    if let Some(winner) = pool.first() {
        return (*winner).clone();
    }
    // 全部候选文件缺失：退回最早入库记录（旧行为）
    let mut ordered: Vec<&Track> = candidates.iter().collect();
    ordered.sort_by(|a, b| a.date_added.cmp(&b.date_added).then_with(|| a.id.cmp(&b.id)));
    ordered.first().cloned().cloned().expect("候选列表非空")
}

/// 扫描文件夹（自动递归；.cue 文件解析为虚拟分轨）
pub fn scan_folder(
    db: &crate::db::Db,
    dir: &Path,
    covers_dir: &Path,
    options: ScanOptions<'_>,
    on_progress: &dyn Fn(usize, usize, &str),
    cancel: &std::sync::atomic::AtomicBool,
) -> AppResult<ScanResult> {
    let files = util::collect_audio_files(dir, 12);
    let cues = util::collect_cue_files(dir, 12);
    scan_inner(db, &files, &cues, covers_dir, options, on_progress, cancel)
}

/// 扫描指定文件列表
pub fn scan_files(
    db: &crate::db::Db,
    files: &[PathBuf],
    covers_dir: &Path,
    options: ScanOptions<'_>,
    on_progress: &dyn Fn(usize, usize, &str),
    cancel: &std::sync::atomic::AtomicBool,
) -> AppResult<ScanResult> {
    scan_inner(db, files, &[], covers_dir, options, on_progress, cancel)
}

/// 重新扫描单个文件（元数据编辑后刷新记录）
pub fn rescan_track(db: &crate::db::Db, id: &str, covers_dir: &Path) -> AppResult<Option<Track>> {
    let _guard = SCAN_LOCK
        .lock()
        .map_err(|e| crate::error::AppError::Other(e.to_string()))?;
    let Some(existing) = db.track(id)? else {
        return Ok(None);
    };
    let path = PathBuf::from(&existing.path);
    if !path.exists() {
        return Ok(None);
    }
    let mut original = existing.clone();
    original.file_modified_ms = None; // Tag edits can happen within one clock tick.
    let track = build_track(&path, covers_dir, Some(&original))?;
    db.upsert_track(&track)?;
    Ok(Some(track))
}

pub fn relocate_track(db: &crate::db::Db, id: &str, dir: &Path, covers: &Path) -> AppResult<Track> {
    let _guard = SCAN_LOCK
        .lock()
        .map_err(|e| crate::error::AppError::Other(e.to_string()))?;
    let original = db
        .track(id)?
        .ok_or_else(|| crate::error::AppError::NotFound("曲目不存在".into()))?;
    let mut matches = Vec::new();
    let files = if dir.is_file() {
        vec![dir.to_path_buf()]
    } else {
        util::collect_audio_files(dir, 12)
    };
    for path in files {
        if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(original.file_size) {
            continue;
        }
        if let Some(hash) = &original.fingerprint {
            if fingerprint(&path)? != *hash {
                continue;
            }
            let mut old = original.clone();
            old.file_modified_ms = None;
            matches.push(build_track(&path, covers, Some(&old))?);
        } else if let Ok(mut candidate) = build_track(&path, covers, None) {
            if legacy_match(&original, &candidate) {
                candidate.id = original.id.clone();
                candidate.date_added = original.date_added;
                matches.push(candidate);
            }
        }
    }
    if original.fingerprint.is_none() && matches.len() > 1 {
        return Err(crate::error::AppError::Invalid(
            "发现多个相同元数据的版本，请选择具体音频文件".into(),
        ));
    }
    let mut track = matches.into_iter().next().ok_or_else(|| {
        crate::error::AppError::NotFound(
            "所选文件夹中没有找到匹配的音频文件，请选择移动后的文件夹".into(),
        )
    })?;
    // Retain a usable cached cover even if the moved file no longer has one.
    if track.cover_path.is_none() {
        track.cover_path = original.cover_path;
    }
    let aliases = db
        .all_tracks()?
        .into_iter()
        .filter(|t| {
            t.id != track.id && t.fingerprint.is_some() && t.fingerprint == track.fingerprint
        })
        .map(|t| t.id)
        .collect::<Vec<_>>();
    db.merge_tracks(&track, &aliases)?;
    Ok(track)
}

/// 人工确认替换（单曲定位的第二阶段）：用户在定位对话框里**明确选中了具体
/// 音频文件**时使用。与 [`relocate_track`] 的区别：
///
/// - 不再要求文件大小 / SHA-256 指纹一致——文件被改过标签、换了容器、甚至
///   整份替换时，用户看得见差异并明确选择了这个文件，尊重其决定；
///   旧逻辑在这里直接拒绝，造成「批量修复失败 → 建议单曲定位 → 定位还是
///   失败」的死循环。
/// - 曲目 ID 经 `build_track(existing)` 保持不变：收藏、歌单、播放历史、
///   歌词等按 ID 关联的数据全部保留。
/// - 指纹重算为新文件的内容哈希，后续扫描/修复按新文件匹配。
///
/// **目标文件去重（验收第三/四轮）**：目标文件若已属于曲库中的其他曲目
/// （指纹或路径撞上），调用 `on_conflict` 让界面询问用户——参数是**全部**
/// 冲突记录（历史上可能有多份重复，第四轮意见：只展示一条但合并多条会
/// 让用户不知情），`true` = 合并（`merge_tracks` 把对方的收藏/歌单/播放
/// 历史转移到本曲目，并移除全部重复记录），`false` = 取消本次定位。
pub fn relocate_track_confirmed(
    db: &crate::db::Db,
    id: &str,
    path: &Path,
    covers: &Path,
    on_conflict: &dyn Fn(&[Track]) -> bool,
) -> AppResult<(Track, bool)> {
    let _guard = SCAN_LOCK
        .lock()
        .map_err(|e| crate::error::AppError::Other(e.to_string()))?;
    let original = db
        .track(id)?
        .ok_or_else(|| crate::error::AppError::NotFound("曲目不存在".into()))?;
    if !path.is_file() {
        return Err(crate::error::AppError::Invalid(
            "人工确认替换需要选择具体的音频文件".into(),
        ));
    }
    let mut old = original.clone();
    old.file_modified_ms = None;
    let mut track = build_track(path, covers, Some(&old))?;
    // Retain a usable cached cover even if the new file no longer has one.
    if track.cover_path.is_none() {
        track.cover_path = original.cover_path.clone();
    }
    // 目标文件已属于其他歌曲：指纹相同 = 同一份内容；路径相同 = 同一个文件。
    let conflicts: Vec<Track> = db
        .all_tracks()?
        .into_iter()
        .filter(|t| {
            t.id != track.id
                && (t.fingerprint.as_deref() == track.fingerprint.as_deref().filter(|f| !f.is_empty())
                    || t.path == track.path)
        })
        .collect();
    if !conflicts.is_empty() {
        let merge = on_conflict(&conflicts);
        if !merge {
            let listed = conflicts
                .iter()
                .take(6)
                .map(|t| format!("「{} — {}」", t.title, t.artist))
                .collect::<Vec<_>>()
                .join("、");
            let more = if conflicts.len() > 6 {
                format!(" 等 {} 首", conflicts.len())
            } else {
                String::new()
            };
            return Err(crate::error::AppError::Invalid(format!(
                "已取消：所选文件已属于曲库中的 {} 首{}：{}{}",
                conflicts.len(),
                if conflicts.len() == 1 { "歌曲" } else { "歌曲（将全部保留原样）" },
                listed,
                more
            )));
        }
        let aliases = conflicts.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        db.merge_tracks(&track, &aliases)?;
    } else {
        db.merge_tracks(&track, &[])?;
    }
    // 内容指纹与原记录不一致 = 用户换了一个（可能是转码/改标签/替换的）文件；
    // 一致 = 同内容搬家或改名。给界面提示「内容有差异」用。
    let content_changed = track.fingerprint != original.fingerprint;
    Ok((track, content_changed))
}

/// 按专辑分组
pub fn group_albums(tracks: &[Track]) -> Vec<crate::models::AlbumGroup> {
    let mut map: std::collections::BTreeMap<(String, String), crate::models::AlbumGroup> =
        std::collections::BTreeMap::new();
    for t in tracks {
        let key = (t.album.to_lowercase(), t.album_artist.to_lowercase());
        let entry = map.entry(key).or_insert_with(|| crate::models::AlbumGroup {
            album: t.album.clone(),
            artist: t.album_artist.clone(),
            year: t.year,
            cover_path: t.cover_path.clone(),
            track_ids: Vec::new(),
        });
        if entry.cover_path.is_none() {
            entry.cover_path = t.cover_path.clone();
        }
        if entry.year.is_none() {
            entry.year = t.year;
        }
        entry.track_ids.push(t.id.clone());
    }
    let mut groups: Vec<_> = map.into_values().collect();
    for g in &mut groups {
        g.track_ids.sort();
    }
    groups.sort_by_key(|a| a.album.to_lowercase());
    groups
}

/// 按艺术家分组
pub fn group_artists(tracks: &[Track]) -> Vec<crate::models::ArtistGroup> {
    let mut map: std::collections::BTreeMap<String, crate::models::ArtistGroup> =
        std::collections::BTreeMap::new();
    let mut albums: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for t in tracks {
        for artist in artists::credits(&t.artist) {
            let key = artist.to_lowercase();
            let entry = map
                .entry(key.clone())
                .or_insert_with(|| crate::models::ArtistGroup {
                    artist: artist.clone(),
                    track_count: 0,
                    album_count: 0,
                    cover_path: t.cover_path.clone(),
                    track_ids: Vec::new(),
                });
            entry.track_count += 1;
            if entry.cover_path.is_none() {
                entry.cover_path = t.cover_path.clone();
            }
            entry.track_ids.push(t.id.clone());
            albums
                .entry(key)
                .or_default()
                .insert(t.album.to_lowercase());
        }
    }
    let mut groups: Vec<_> = map.into_values().collect();
    for g in &mut groups {
        g.track_ids.sort();
        if let Some(set) = albums.get(&g.artist.to_lowercase()) {
            g.album_count = set.len();
        }
    }
    groups.sort_by_key(|a| a.artist.to_lowercase());
    groups
}

/// 简单搜索：标题/艺术家/专辑/流派/文件名 包含匹配（忽略大小写）
pub fn search_tracks<'a>(tracks: &'a [Track], query: &str) -> Vec<&'a Track> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    tracks
        .iter()
        .filter(|t| {
            t.title.to_lowercase().contains(&q)
                || t.artist.to_lowercase().contains(&q)
                || t.album.to_lowercase().contains(&q)
                || t.album_artist.to_lowercase().contains(&q)
                || t.genre.to_lowercase().contains(&q)
                || t.path.to_lowercase().contains(&q)
        })
        .collect()
}

// --- 歌手/专辑分段的展示助手（Slint 歌手页字母索引与专辑字形封面用） ---
// 口径与原版 app/js/views/library-browser.js 的 artistInitial / albumInitials 一致。
// zh-CN 的 Intl.Collator 在 Rust 里没有等价物，这里用 GB2312 一级汉字
// 「编码顺序即拼音顺序」的等价关系近似：把首字与 23 个参照字都编成 GB18030，
// 比较字节序即可归属字母段。二级字库（生僻字）在 GB2312 里按部首排在一级字之后，
// 会统一落到最后一个字母段，属已知近似。

/// 歌手名首字母：拉丁字母取大写，汉字按拼音分段，其余（数字/符号/空名）归 "#"。
pub fn artist_initial(name: &str) -> &'static str {
    const ALPHA_LETTERS: &[u8] = b"ABCDEFGHJKLMNOPQRSTWXYZ#";
    // 每个字母取一个拼音打头的参照字（原版 ALPHA_SAMPLES），GB18030 字节序可直接比较。
    const ALPHA_SAMPLES: &[&str] = &[
        "阿", "八", "擦", "大", "饿", "发", "嘎", "哈", "击", "喀", "垃", "妈", "拿", "哦", "啪",
        "期", "然", "撒", "塌", "挖", "昔", "压", "匝",
    ];

    let first = match name.trim().chars().next() {
        Some(c) => c,
        None => return "#",
    };
    if first.is_ascii_alphabetic() {
        // 返回静态串：拉丁字母只有 26 种，直接映射
        return match first {
            'A'..='Z' => static_letter(first),
            _ => static_letter(first.to_ascii_uppercase()),
        };
    }
    if !('\u{4e00}'..='\u{9fff}').contains(&first) {
        return "#";
    }
    let target = gb_bytes(&first.to_string());
    let mut index: i32 = -1;
    for (i, sample) in ALPHA_SAMPLES.iter().enumerate() {
        if target.as_slice() >= gb_bytes(sample).as_slice() {
            index = i as i32;
        }
    }
    if index < 0 {
        "#"
    } else {
        // ALPHA_LETTERS 是 ASCII 表，索引安全
        let i = index as usize;
        std::str::from_utf8(&ALPHA_LETTERS[i..=i]).unwrap_or("#")
    }
}

fn static_letter(c: char) -> &'static str {
    match c {
        'A' => "A", 'B' => "B", 'C' => "C", 'D' => "D", 'E' => "E", 'F' => "F", 'G' => "G",
        'H' => "H", 'J' => "J", 'K' => "K", 'L' => "L", 'M' => "M", 'N' => "N", 'O' => "O",
        'P' => "P", 'Q' => "Q", 'R' => "R", 'S' => "S", 'T' => "T", 'W' => "W", 'X' => "X",
        'Y' => "Y", 'Z' => "Z", _ => "#",
    }
}

/// 按拼音序比较（GB18030 字节序）：拉丁名排在汉字名前，与原版 zh-CN 排序器一致。
pub fn pinyin_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    gb_bytes(a).cmp(&gb_bytes(b))
}

/// 歌手页排序：先按字母索引的段序（A…Z 再到末尾 #），段内再按拼音序。
/// 原版 `library-browser.js` 的 `groups.sort` 就是「字母位次 → zh-CN collator」，
/// 保证同字母歌手连续成段，右侧字母栏 offset/end 才能与左侧实际分组一一对应。
pub fn artist_sort_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    const LETTERS: &str = "ABCDEFGHJKLMNOPQRSTWXYZ#";
    let rank = |name: &str| {
        LETTERS
            .find(artist_initial(name))
            .unwrap_or(LETTERS.len() - 1)
    };
    rank(a).cmp(&rank(b)).then_with(|| pinyin_cmp(a, b))
}

fn gb_bytes(text: &str) -> Vec<u8> {
    // GB18030 覆盖全部 Unicode，不会出错；只取编码字节
    let (cow, _, had_errors) = encoding_rs::GB18030.encode(text);
    debug_assert!(!had_errors, "GB18030 编码不应失败：{text}");
    cow.into_owned()
}

/// 专辑字形封面的缩写字：有汉字取前两个汉字，否则按空白/_/-分词取首字母，
/// 单词取前两个字符；空名用 ♪。与原版 albumInitials 同口径。
pub fn album_initials(name: &str) -> String {
    let text = name.trim();
    if text.is_empty() {
        return "♪".into();
    }
    let cjk: Vec<char> = text
        .chars()
        .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
        .take(2)
        .collect();
    if !cjk.is_empty() {
        return cjk.into_iter().collect();
    }
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == '/' || c == '_' || c == '-')
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() > 1 {
        words[..2]
            .iter()
            .filter_map(|w| w.chars().next())
            .collect::<String>()
            .to_uppercase()
    } else {
        text.chars().take(2).collect::<String>().to_uppercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, title: &str, artist: &str, album: &str) -> Track {
        Track {
            id: id.into(),
            path: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: artist.into(),
            ..Track::default()
        }
    }

    #[test]
    fn group_albums_basic() {
        let tracks = vec![
            track("a1", "S1", "Artist", "Album A"),
            track("a2", "S2", "Artist", "Album A"),
            track("b1", "S3", "Artist", "Album B"),
        ];
        let groups = group_albums(&tracks);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].album, "Album A");
        assert_eq!(groups[0].track_ids.len(), 2);
    }

    #[test]
    fn artist_page_includes_collaborations_without_changing_tags_or_double_counting() {
        let tracks = vec![
            track("a", "Solo", "ずっと真夜中でいいのに。", "One"),
            track(
                "b",
                "綺羅キラー",
                "ずっと真夜中でいいのに。、森カリオペ、ずっと真夜中でいいのに。",
                "Two",
            ),
            track("c", "Other", "ずっと真夜中でいいのに。Cover Band", "Three"),
        ];
        let groups = group_artists(&tracks);
        let artist = groups
            .iter()
            .find(|g| g.artist == "ずっと真夜中でいいのに。")
            .unwrap();
        assert_eq!(artist.track_count, 2);
        assert_eq!(artist.album_count, 2);
        assert_eq!(artist.track_ids, ["a", "b"]);
        assert_eq!(
            groups
                .iter()
                .find(|g| g.artist == "森カリオペ")
                .unwrap()
                .track_ids,
            ["b"]
        );
        assert_eq!(
            tracks[1].artist,
            "ずっと真夜中でいいのに。、森カリオペ、ずっと真夜中でいいのに。"
        );
    }

    #[test]
    fn group_artists_counts_albums() {
        let tracks = vec![
            track("a1", "S1", "Artist", "Album A"),
            track("a2", "S2", "Artist", "Album B"),
            track("a3", "S3", "Artist", "Album A"),
        ];
        let groups = group_artists(&tracks);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].track_count, 3);
        assert_eq!(groups[0].album_count, 2);
    }

    #[test]
    fn search_matches_fields() {
        let tracks = vec![
            track("a1", "夜曲", "周杰伦", "十一月的萧邦"),
            track("a2", "稻香", "周杰伦", "魔杰座"),
        ];
        assert_eq!(search_tracks(&tracks, "夜曲").len(), 1);
        assert_eq!(search_tracks(&tracks, "周杰伦").len(), 2);
        assert_eq!(search_tracks(&tracks, "魔杰座").len(), 1);
        assert_eq!(search_tracks(&tracks, "  ").len(), 0);
    }

    #[test]
    fn cover_name_stable() {
        assert_eq!(cover_file_name("x", "jpg"), cover_file_name("x", "jpg"));
        assert_ne!(cover_file_name("x", "jpg"), cover_file_name("y", "jpg"));
    }

    fn write_wav(path: &Path, duration_ms: u64) {
        let frames = (duration_ms * 48) as usize;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&48000u32.to_le_bytes());
        bytes.extend_from_slice(&192000u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
        for i in 0..frames {
            let sample =
                ((i as f64 / 48000.0 * 440.0 * std::f64::consts::TAU).sin() * 10000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn cue_scan_creates_virtual_tracks_and_skips_standalone_audio() {
        let dir = std::env::temp_dir().join(format!("sonora-cue-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_wav(&dir.join("album.wav"), 3000);
        std::fs::write(
            dir.join("album.cue"),
            "TITLE \"CUE 专辑\"\nPERFORMER \"CUE 歌手\"\nFILE \"album.wav\" WAVE\n  \
             TRACK 01 AUDIO\n    TITLE \"第一轨\"\n    INDEX 01 00:00:00\n  \
             TRACK 02 AUDIO\n    TITLE \"第二轨\"\n    INDEX 01 00:01:00\n",
        )
        .unwrap();
        let db = crate::db::Db::open(&dir.join("lib.redb")).unwrap();
        let covers = dir.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let result = scan_folder(&db, &dir, &covers, ScanOptions::default(), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
        let tracks = db.all_tracks().unwrap();
        assert_eq!(tracks.len(), 2, "整轨被跳过，只保留两条虚拟分轨");
        assert!(tracks.iter().all(|t| t.path.ends_with("album.wav")));
        let first = tracks.iter().find(|t| t.cue_start_ms == 0).unwrap();
        let second = tracks.iter().find(|t| t.cue_start_ms == 1_000).unwrap();
        assert_eq!(first.duration_ms, 1_000, "首轨时长=下一 INDEX");
        assert_eq!(second.duration_ms, 2_000, "末轨时长=文件时长-起点");
        assert_eq!(first.title, "第一轨");
        assert_eq!(first.album, "CUE 专辑");
        assert_eq!(first.artist, "CUE 歌手");
        assert_eq!(first.track_no, Some(1));
        assert!(first.supported);
        assert_eq!(result.added, 2);
        // 重复扫描：ID 稳定，记录更新而不新增
        let again = scan_folder(&db, &dir, &covers, ScanOptions::default(), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert_eq!(again.added, 0);
        assert_eq!(db.all_tracks().unwrap().len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cancelled_scan_stops_early_and_reports_cancelled() {
        let dir = std::env::temp_dir().join(format!("sonora-cancel-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write_wav(&dir.join("a.wav"), 800);
        // 时长不同保证指纹不同：相同内容会被指纹去重合并，无法验证逐文件取消
        write_wav(&dir.join("b.wav"), 1300);
        let db = crate::db::Db::open(&dir.join("lib.redb")).unwrap();
        let covers = dir.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        // 预先置位取消标志：扫描在第一个检查点停止，已完成部分保留且标记取消
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let result = scan_folder(&db, &dir, &covers, ScanOptions::default(), &|_, _, _| {}, &cancel).unwrap();
        assert!(result.cancelled, "取消标记应随结果返回");
        assert_eq!(result.added, 0, "取消后不应有新增");
        // 复位后可正常扫描
        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        let result = scan_folder(&db, &dir, &covers, ScanOptions::default(), &|_, _, _| {}, &cancel).unwrap();
        assert!(!result.cancelled);
        assert_eq!(result.added, 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn tagged_track(id: &str, title: &str, artist: &str, album: &str) -> Track {
        Track {
            id: id.into(),
            path: format!(r"D:\music\{id}.flac"),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: artist.into(),
            supported: true,
            ..Track::default()
        }
    }

    #[test]
    fn fuzzy_tag_normalization_merges_version_suffixes() {
        assert_eq!(normalize_tag_text("群青 (Remastered 2021) [FLAC]"), "群青");
        let mut a = tagged_track("a", "群青（Remastered）", "YOASOBI", "THE BOOK");
        let mut b = tagged_track("b", "群青", "yoasobi", "the book");
        a.duration_ms = 190_000;
        b.duration_ms = 190_800;
        // 括号内附注被剔除，归一后仍是同一首，可进入音质竞选。
        assert!(same_song(&a, &b));
        b.album = "THE BOOK (Deluxe)".into();
        assert!(same_song(&a, &b));
    }

    #[test]
    fn same_song_requires_matching_tags_and_nearby_duration() {
        let mut a = tagged_track("a", "群青", "YOASOBI", "SINGER");
        let mut b = tagged_track("b", " 群青 ", "yoasobi", "singer");
        b.duration_ms = 190_000;
        a.duration_ms = 190_500;
        assert!(same_song(&a, &b), "标签一致且时长接近应判同一首");
        // 时长差超过 3 秒不合并
        b.duration_ms = 200_000;
        assert!(!same_song(&a, &b));
        // 空专辑不参与匹配
        let c = tagged_track("c", "群青", "YOASOBI", "");
        assert!(!same_song(&a, &c));
        // CUE 虚拟分轨不参与
        let d = tagged_track("cue-abc-01", "群青", "YOASOBI", "SINGER");
        assert!(!same_song(&a, &d));
        // 不可播放的记录不参与
        let mut e = tagged_track("e", "群青", "YOASOBI", "SINGER");
        e.supported = false;
        assert!(!same_song(&a, &e));
    }

    #[test]
    fn quality_key_prefers_lossless_then_sample_rate() {
        let mut mp3 = tagged_track("mp3", "t", "a", "l");
        mp3.bitrate_kbps = Some(320);
        mp3.format = "MP3".into();
        let mut flac_low = tagged_track("fl", "t", "a", "l");
        flac_low.bitrate_kbps = Some(800);
        flac_low.format = "FLAC".into();
        assert!(quality_key(&flac_low) > quality_key(&mp3), "无损优先于码率");
        let mut hi_res = tagged_track("hi", "t", "a", "l");
        hi_res.format = "FLAC".into();
        hi_res.sample_rate = 96_000;
        assert!(quality_key(&hi_res) > quality_key(&flac_low), "采样率其次");
    }

    #[test]
    fn pick_winner_prefers_existing_external_file_over_owned_path() {
        let dir = std::env::temp_dir().join(format!("sonora-pick-{}", std::process::id()));
        let owned_dir_root = dir.join("app-data");
        std::fs::create_dir_all(&owned_dir_root).unwrap();
        let external = dir.join("external.flac");
        std::fs::write(&external, b"x").unwrap();
        let owned_path = owned_dir_root.join("owned.flac");
        std::fs::write(&owned_path, b"x").unwrap();
        let mut owned = tagged_track("owned", "t", "a", "l");
        owned.path = owned_path.to_string_lossy().into_owned();
        owned.fingerprint = Some("same".into());
        owned.date_added = 1; // 入库更早也不该赢：外部目录优先
        let mut outside = tagged_track("outside", "t", "a", "l");
        outside.path = external.to_string_lossy().into_owned();
        outside.fingerprint = Some("same".into());
        outside.date_added = 2;
        let owned_dir = Some(owned_dir_root.as_path());
        let winner = pick_winner(&[owned.clone(), outside.clone()], owned_dir);
        assert_eq!(winner.id, "outside", "字节相同且都在盘时外部目录优先");
        // 全部候选文件缺失时退回最早入库记录（旧行为）
        std::fs::remove_file(&external).unwrap();
        std::fs::remove_file(&owned_path).unwrap();
        let winner = pick_winner(&[owned, outside], owned_dir);
        assert_eq!(winner.id, "owned", "文件缺失兜底取最早入库");
        std::fs::remove_dir_all(&dir).ok();
    }

    fn write_tagged_wav(path: &Path, duration_ms: u64, title: &str, artist: &str, album: &str) {
        write_wav(path, duration_ms);
        use lofty::tag::{ItemKey, Tag, TagExt, TagType};
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::TrackTitle, title.into());
        tag.insert_text(ItemKey::TrackArtist, artist.into());
        tag.insert_text(ItemKey::AlbumTitle, album.into());
        tag.save_to_path(path, lofty::config::WriteOptions::new()).unwrap();
    }

    #[test]
    fn artist_initial_matches_pinyin_segments() {
        // 拉丁字母直接取大写
        assert_eq!(artist_initial("yoasobi"), "Y");
        assert_eq!(artist_initial("Ana"), "A");
        // 常见汉字按拼音分段（GB2312 一级字库字节序）
        assert_eq!(artist_initial("周杰伦"), "Z");
        assert_eq!(artist_initial("陈奕迅"), "C");
        assert_eq!(artist_initial("阿桑"), "A");
        // 数字/符号归 #
        assert_eq!(artist_initial("3unshine"), "#");
        assert_eq!(artist_initial(""), "#");
    }

    #[test]
    fn pinyin_cmp_orders_names_like_zh_collator() {
        // 拉丁在前、汉字按拼音序
        let mut names = vec!["周杰伦", "Beyond", "陈奕迅", "阿桑", "邓紫棋"];
        names.sort_by(|a, b| pinyin_cmp(a, b));
        assert_eq!(names, vec!["Beyond", "阿桑", "陈奕迅", "邓紫棋", "周杰伦"]);
    }

    #[test]
    fn artist_sort_keeps_letter_groups_contiguous() {
        // # 段（数字 / 符号）必须排在最后，字母段按 A…Z 连续，右侧索引 offset/end 才对得上
        let mut names = vec![
            "3unshine",
            "周杰伦",
            "Beyond",
            "阿桑",
            "陈奕迅",
            "邓紫棋",
            "adele",
            "zebra",
        ];
        names.sort_by(|a, b| artist_sort_cmp(a, b));
        const LETTERS: &str = "ABCDEFGHJKLMNOPQRSTWXYZ#";
        let ranks: Vec<usize> = names
            .iter()
            .map(|name| LETTERS.find(artist_initial(name)).unwrap())
            .collect();
        assert!(ranks.windows(2).all(|pair| pair[0] <= pair[1]), "字母段必须连续：{names:?}");
        assert_eq!(names.last(), Some(&"3unshine"), "# 段排在最末");
        assert_eq!(ranks[0], 0, "A 段在最前");
    }

    #[test]
    fn album_initials_follows_original_rules() {
        assert_eq!(album_initials("范特西"), "范特");
        assert_eq!(album_initials("叶惠美"), "叶惠");
        assert_eq!(album_initials("The Best"), "TB");
        assert_eq!(album_initials("hello-world"), "HW");
        assert_eq!(album_initials("OK"), "OK");
        assert_eq!(album_initials(""), "♪");
    }

    #[test]
    fn scan_merges_same_song_into_highest_quality_file() {
        let dir = std::env::temp_dir().join(format!("sonora-quality-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let low = dir.join("a-low.wav");
        let high = dir.join("b-high.wav");
        write_tagged_wav(&low, 800, "群青", "YOASOBI", "SINGER");
        write_tagged_wav(&high, 900, "群青", "YOASOBI", "SINGER");
        let db = crate::db::Db::open(&dir.join("lib.redb")).unwrap();
        let covers = dir.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        // 先关闭音质合并：两条记录并存，并给低音质那条建立收藏与播放统计
        scan_folder(&db, &dir, &covers, ScanOptions::default(), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
        let records = db.all_tracks().unwrap();
        assert_eq!(records.len(), 2, "未开启合并时不同字节各成一条");
        let low_record = records.iter().find(|t| t.path.ends_with("a-low.wav")).unwrap();
        db.update_stats(&low_record.id, |s| {
            s.favorite = true;
            s.play_count = 7;
        })
        .unwrap();
        // 开启音质合并重扫：两条并成一条，指向音质更高的文件，统计随合并迁移
        let result = scan_folder(&db, &dir, &covers, ScanOptions { quality_merge: true, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
        let records = db.all_tracks().unwrap();
        assert_eq!(records.len(), 1, "同曲不同字节合并为一条");
        let merged = &records[0];
        assert!(merged.path.ends_with("b-high.wav"), "记录指向音质更高的文件");
        let stats = db.stats(&merged.id).unwrap();
        assert!(stats.favorite, "收藏随合并迁移");
        assert_eq!(stats.play_count, 7, "播放计数随合并迁移");
        assert!(result.merged >= 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn relocate_confirmed_merges_or_cancels_when_target_already_in_library() {
        // 验收第三轮 P0：人工定位到已入库的文件不得产生重复记录。
        let dir = std::env::temp_dir().join(format!("sonora-relocate-conflict-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let song = dir.join("song.wav");
        write_tagged_wav(&song, 800, "群青", "YOASOBI", "SINGER");
        let db = crate::db::Db::open(&dir.join("lib.redb")).unwrap();
        let covers = dir.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let fingerprint = fingerprint(&song).unwrap();
        let size = std::fs::metadata(&song).unwrap().len();
        // A：失效记录（指向旧目录）；B：同一物理文件的在库记录，带收藏与播放统计
        db.upsert_track(&Track {
            id: "t-a".into(),
            path: r"D:\old-portable\data\song.wav".into(),
            fingerprint: Some(fingerprint.clone()),
            file_size: size,
            ..Track::default()
        })
        .unwrap();
        db.upsert_track(&Track {
            id: "t-b".into(),
            path: song.to_string_lossy().to_string(),
            title: "群青".into(),
            artist: "YOASOBI".into(),
            fingerprint: Some(fingerprint.clone()),
            file_size: size,
            ..Track::default()
        })
        .unwrap();
        db.update_stats("t-b", |s| {
            s.favorite = true;
            s.play_count = 5;
        })
        .unwrap();
        // t-c：历史遗留的第二份重复（同一物理文件，验收第四轮 P1 场景）
        db.upsert_track(&Track {
            id: "t-c".into(),
            path: song.to_string_lossy().to_string(),
            title: "群青（重复副本）".into(),
            artist: "YOASOBI".into(),
            fingerprint: Some(fingerprint.clone()),
            file_size: size,
            ..Track::default()
        })
        .unwrap();

        // 取消分支：on_conflict 收到全部冲突并返回 false → 报错列出总数，三条记录原样
        let error = relocate_track_confirmed(&db, "t-a", &song, &covers, &|conflicts| {
            assert_eq!(conflicts.len(), 2, "回调应收到全部冲突记录（t-b + t-c）");
            false
        })
        .unwrap_err();
        assert!(error.to_string().contains("2 首"), "错误信息应报出冲突总数：{error}");
        assert!(db.track("t-a").unwrap().is_some());
        assert!(db.track("t-b").unwrap().is_some());
        assert!(db.track("t-c").unwrap().is_some());

        // 合并分支：确认后全部冲突记录并入 A（第四轮意见：用户明确知道合并 N 首）
        let (merged, content_changed) =
            relocate_track_confirmed(&db, "t-a", &song, &covers, &|conflicts| {
                assert_eq!(conflicts.len(), 2);
                true
            })
            .unwrap();
        assert_eq!(merged.id, "t-a", "合并后保留发起定位的曲目 ID");
        assert_eq!(merged.path, song.to_string_lossy(), "路径指向目标文件");
        assert!(!content_changed, "同内容文件指纹不变");
        assert!(
            db.track("t-b").unwrap().is_none() && db.track("t-c").unwrap().is_none(),
            "全部重复记录（t-b、t-c）应被合并移除"
        );
        let stats = db.stats("t-a").unwrap();
        assert!(stats.favorite, "收藏随合并转移到 A");
        assert_eq!(stats.play_count, 5, "播放计数随合并转移到 A");
        std::fs::remove_dir_all(&dir).ok();
    }
}
