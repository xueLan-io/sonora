//! SONORA 声屿 — Slint 壳入口。
//!
//! 业务逻辑全部来自 `sonora-core`（与 Tauri 版共用），这里只做三件事：
//! 解析数据目录、把曲库/播放状态映射成 Slint 属性、把 UI 回调翻译成引擎命令。

// release 做成 GUI 子系统：从资源管理器/快捷方式启动不再弹控制台黑窗口。
// debug 保留控制台，方便看 SONORA_SLINT_TRACE 的 eprintln 输出。
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

slint::include_modules!();

mod listing;
mod desktop_vertical;
mod local_update;
mod palette;
mod share_image;
mod video_shots;
#[cfg(target_os = "windows")]
mod integration;
#[cfg(target_os = "windows")]
mod media_controls;
#[cfg(target_os = "windows")]
mod native_win;
#[cfg(target_os = "windows")]
mod tray;
mod update_zip;
mod wallpaper_import;
mod wallpaper;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use listing::{Collection, Column, Selection, SortKey};
use share_image::{ShareKind, ShareRow, ShareSpec};
use slint::{Model, ModelRc, VecModel};

use sonora_core::audio::{AudioEngine, EngineCommand};
use sonora_core::db::statistics::{VideoEntry, VideoResume, VideoStatus};
use sonora_core::db::Db;
use sonora_core::dialog_dirs;
use sonora_core::library;
use sonora_core::events::Sink;
use sonora_core::lyrics::{self, Lyrics};
use sonora_core::models::{Playlist, PlayerState, Track, TrackStats};
use sonora_core::state::Settings;
use sonora_core::util;
use sonora_core::video::{Control, Open, VideoEngine};

/// S107/S109：选择跟随 occurrence key；所有编排目标均限制在当前之后的待播区。
fn queue_selected_indices(keys: &[String], start: usize, selection: &HashSet<String>) -> Vec<usize> {
    keys.iter().enumerate().skip(start)
        .filter_map(|(i, key)| selection.contains(key).then_some(i)).collect()
}

/// S118：右键「下一首 / 加入队列末尾」的 toast 文案（原版 queueActions 的 feedback）。
/// 有不可播条目时附「跳过 N 首不支持的歌曲」。
fn queue_feedback_text(base: &str, skipped: usize) -> String {
    if skipped > 0 {
        format!("{base}（跳过 {skipped} 首不支持的歌曲）")
    } else {
        base.to_string()
    }
}

fn queue_move_before(
    keys: &[String], start: usize, selection: &HashSet<String>, direction: &str,
) -> Result<Option<String>, &'static str> {
    let indices = queue_selected_indices(keys, start, selection);
    let (Some(&first), Some(&last)) = (indices.first(), indices.last()) else {
        return Err("请先勾选当前歌曲之后的待播条目");
    };
    // None 仅代表合法队尾落点；越界不能退化为 None，否则首待播会误移至队尾。
    match direction {
        "next" if first > start => Ok(keys.get(start).cloned()),
        "up" if first > start => Ok(keys.get(first - 1).cloned()),
        "down" if last + 1 < keys.len() => Ok(keys.get(last + 2).cloned()),
        "next" | "up" => Err("所选已在首待播位置，不能越过当前歌曲"),
        "down" => Err("所选已到待播末尾，不能继续下移"),
        _ => Err("未知编排动作"),
    }
}

#[cfg(test)]
mod queue_arrangement_tests {
    use super::{queue_move_before, queue_selected_indices};
    use std::collections::HashSet;

    fn keys(values: &[&str]) -> Vec<String> { values.iter().map(|v| (*v).into()).collect() }

    #[test]
    fn first_upcoming_cannot_move_up_or_cross_current() {
        let order = keys(&["played", "current", "next", "tail"]);
        let selected = HashSet::from(["next".into()]);
        assert!(queue_move_before(&order, 2, &selected, "up").is_err());
        assert!(queue_move_before(&order, 2, &selected, "next").is_err());
        let protected = HashSet::from(["current".into(), "played".into()]);
        assert!(queue_move_before(&order, 2, &protected, "down").is_err());
    }

    #[test]
    fn repeated_down_keeps_same_occurrence_selected() {
        let selected = HashSet::from(["song-a#1".into()]);
        let before = keys(&["current", "song-a#1", "song-b", "song-c"]);
        assert_eq!(queue_move_before(&before, 1, &selected, "down"), Ok(Some("song-c".into())));
        let after_first = keys(&["current", "song-b", "song-a#1", "song-c"]);
        assert_eq!(queue_selected_indices(&after_first, 1, &selected), vec![2]);
        assert_eq!(queue_move_before(&after_first, 1, &selected, "down"), Ok(None));
        let after_second = keys(&["current", "song-b", "song-c", "song-a#1"]);
        assert_eq!(queue_selected_indices(&after_second, 1, &selected), vec![3]);
        assert!(queue_move_before(&after_second, 1, &selected, "down").is_err());
    }

    #[test]
    fn duplicate_tracks_use_independent_occurrences() {
        let selected = HashSet::from(["same-song#2".into()]);
        let order = keys(&["current", "same-song#1", "same-song#2", "tail"]);
        assert_eq!(queue_selected_indices(&order, 1, &selected), vec![2]);
        assert_eq!(queue_move_before(&order, 1, &selected, "up"), Ok(Some("same-song#1".into())));
        let moved = keys(&["current", "same-song#2", "same-song#1", "tail"]);
        assert_eq!(queue_selected_indices(&moved, 1, &selected), vec![1]);
    }
}

/// 播放时钟不应重建行控件；同一队列只通知实际变化的行。
fn reconcile_queue_rows(model: ModelRc<TrackRow>, rows: Vec<TrackRow>) -> ModelRc<TrackRow> {
    let same_order = model.row_count() == rows.len()
        && rows.iter().enumerate().all(|(index, row)| {
            model.row_data(index).is_some_and(|old| old.id == row.id)
        });
    if !same_order {
        return ModelRc::new(VecModel::from(rows));
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
    model
}

/// 保留 EQ 控件及其按下状态，拖动时仅通知变化的行。
fn reconcile_eq_rows<T: Clone + PartialEq + 'static>(model: ModelRc<T>, rows: Vec<T>) -> ModelRc<T> {
    if model.row_count() != rows.len() {
        return ModelRc::new(VecModel::from(rows));
    }
    for (index, row) in rows.into_iter().enumerate() {
        if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
    model
}

/// 便携版：exe 同级 `portable.flag` 存在时用 `data/`；否则认 `SONORA_DATA_DIR`，
/// 最后退回 `%APPDATA%/Sonora`（与 Tauri 版保持同一套约定）。
fn data_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from));
    if let Some(dir) = &exe_dir {
        if dir.join("portable.flag").is_file() {
            return dir.join("data");
        }
    }
    if let Some(dir) = std::env::var_os("SONORA_DATA_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        return dir;
    }
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    appdata.join("Sonora")
}

/// 播放模式中文名与图标（顺序与 player.js 的 MODES 一致）。
const MODES: [(&str, &str, &str); 4] = [
    ("sequential", "arrow-right", "顺序播放"),
    ("shuffle", "shuffle", "随机播放"),
    ("repeat-one", "repeat-1", "单曲循环"),
    ("repeat-list", "repeat", "列表循环"),
];

/// 听歌背景模式：顺序与设置页 ModeThumb / 听歌页 NpModeChoice 一致（set-look.012）。
/// 键与原版 listeningModes / state.background_modes 同口径。
const BG_MODES: [(&str, &str); 10] = [
    ("cover", "封面"),
    ("large", "大字"),
    ("vinyl", "唱片"),
    ("disc", "彩胶"),
    ("halo", "光晕"),
    ("letter", "信笺"),
    ("river", "落川"),
    ("mist", "雾屿"),
    ("star", "星轨"),
    ("skin", "图片背景"),
];
const BG_MODE_MAX: usize = 6;

/// set-look.012：把 settings.background_modes 投到设置页多选列表 + 听歌页可见性。
/// 原版口径：背景模式面板只显示勾选项，但当前 fullscreen_mode 始终保留（避免落单）。
/// enabled 数组长度恒为 10，与 BG_MODES 一一对应。
fn sync_bg_mode_options(ui: &AppWindow, settings: &Settings) {
    let picked: Vec<&str> = settings
        .background_modes
        .iter()
        .map(|s| s.as_str())
        .collect();
    let count = picked.len();
    let rows: Vec<BgModeOption> = BG_MODES
        .iter()
        .map(|(key, label)| BgModeOption {
            key: (*key).into(),
            label: (*label).into(),
            checked: picked.contains(key),
            disabled: !picked.contains(key) && count >= BG_MODE_MAX,
        })
        .collect();
    let enabled: Vec<bool> = BG_MODES
        .iter()
        .map(|(key, _)| picked.contains(key) || settings.fullscreen_mode == *key)
        .collect();
    ui.set_bg_mode_options(ModelRc::new(VecModel::from(rows)));
    ui.set_bg_mode_enabled(ModelRc::new(VecModel::from(enabled)));
    ui.set_bg_mode_count(format!("已选 {count}/{BG_MODE_MAX} 项").into());
}

/// 把键值对写进 app_settings（任意线程可调；App::persist 的线程安全版）。
pub fn persist_settings(db: &Db, patch: &[(&str, serde_json::Value)]) {
    let patch = serde_json::Value::Object(
        patch
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect(),
    );
    if let Err(error) = db.patch_json_object_setting("app_settings", &patch) {
        eprintln!("设置写入失败：{error}");
    }
}

/// set-look.007：把 settings.wallpaper_blocklist 投到隐藏壁纸管理弹层与计数。
fn sync_blocklist(ui: &AppWindow, settings: &Settings) {
    let names: Vec<slint::SharedString> = settings
        .wallpaper_blocklist
        .iter()
        .map(|s| s.as_str().into())
        .collect();
    ui.set_blocklist_count(format!("已隐藏 {} 张", names.len()).into());
    ui.set_blocklist_names(ModelRc::new(VecModel::from(names)));
}

/// 候选预览图 → 弹层缩略图（S200：原版候选行左侧的预览小窗）。读图失败给空图，
/// 界面显示占位图标而不是裂图。
fn candidate_preview(path: &str) -> slint::Image {
    if path.is_empty() {
        return slint::Image::default();
    }
    let Ok(img) = image::open(path) else {
        return slint::Image::default();
    };
    let img = img.thumbnail(240, 140).into_rgba8();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    );
    slint::Image::from_rgba8(buf)
}

/// S200：点「导入壁纸」先弹文件夹选择（原版 importWallpapers → api.pickFolder），
/// 选定后后台扫描 → 回填候选 → 打开导入弹层；空目录给错误提示条，全部被
/// 「不再显示」挡住时仍开弹层说明去哪恢复（并给一条提示）。
///
/// 扫描线程只带纯数据（字符串/布尔），`WallpaperRow` 里的 `image` 非 Send，
/// 缩略图在事件循环里用 [`candidate_preview`] 现读现建。
struct WallCandidateRow {
    id: String,
    title: String,
    kind: String,
    supported: bool,
    reason: String,
    folder: String,
    preview: String,
}

fn pick_wallpaper_folder(app: &Arc<App>) {
    let db = app.db.clone();
    let weak = app.ui.as_weak();
    let candidates = app.wallpaper_candidates.clone();
    let blocked = Settings::load(&db).wallpaper_blocklist;
    // 线程内不能持有 Arc<App>（含 Slint 组件句柄，非 Send/Sync），只带 toast 队列。
    let toasts = app.toasts.clone();
    // 原生对话框也放本线程跑：rfd 的同步对话框在 Slint 事件循环线程上会
    // 阻塞 winit 消息泵——窗口“未响应”、点不了任何东西，对话框关闭后排队
    // 的点击被回放，看起来就像「导入一直触发」。rfd 的 AsyncFileDialog
    // 内部同样是独立线程跑同步对话框，这里保持同一口径。
    std::thread::spawn(move || {
        let Some(folder) = dialog_dirs::dialog(&db, dialog_dirs::WALLPAPER)
            .set_title("选择视频文件夹或 Wallpaper Engine 项目目录")
            .pick_folder()
        else {
            return;
        };
        let _ = dialog_dirs::remember_dir(&db, dialog_dirs::WALLPAPER, &folder);
        let weak2 = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak2.upgrade() {
                ui.set_wallpaper_status("正在扫描壁纸…".into());
            }
        });
        let result = wallpaper_import::scan(&folder);
        let prepared = result.map(|list| {
            let total = list.len();
            let visible: Vec<_> = list
                .into_iter()
                .filter(|item| !blocked.contains(&item.id))
                .collect();
            let hidden = total - visible.len();
            let mut map = HashMap::new();
            let mut rows = Vec::new();
            for item in visible {
                map.insert(item.id.clone(), item.folder.clone());
                rows.push(WallCandidateRow {
                    id: item.id,
                    title: item.title,
                    kind: item.kind,
                    supported: item.supported,
                    reason: item.reason,
                    folder: item.folder,
                    preview: item.preview,
                });
            }
            (total, hidden, map, rows)
        });
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            match prepared {
                Ok((total, hidden, map, rows)) => {
                    if total == 0 {
                        ui.set_wallpaper_status("".into());
                        toasts
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push("error", "这个文件夹里没有找到 Wallpaper Engine 壁纸（需包含 project.json）");
                        return;
                    }
                    {
                        let mut guard = candidates.lock().unwrap_or_else(|e| e.into_inner());
                        guard.clear();
                        guard.extend(map);
                    }
                    let empty = rows.is_empty();
                    let rows: Vec<WallpaperRow> = rows
                        .into_iter()
                        .map(|row| WallpaperRow {
                            id: row.id.into(),
                            title: row.title.into(),
                            kind: row.kind.into(),
                            supported: row.supported,
                            reason: row.reason.into(),
                            folder: row.folder.into(),
                            preview: candidate_preview(&row.preview),
                        })
                        .collect();
                    ui.set_wallpaper_rows(ModelRc::new(VecModel::from(rows)));
                    if empty {
                        toasts
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push("info", &format!("已隐藏 {hidden} 张壁纸，可在外观设置里恢复"));
                        ui.set_wallpaper_status(
                            "这个文件夹里的壁纸都已设为「不再显示」，可以到设置 → 外观 → 已隐藏的壁纸里恢复。"
                                .into(),
                        );
                    } else {
                        ui.set_wallpaper_status("".into());
                    }
                    ui.set_wallpaper_import_open(true);
                }
                Err(message) => {
                    ui.set_wallpaper_status("".into());
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("error", &message);
                }
            }
        });
    });
}

/// 集合详情页的「显示模型」：在曲目行前插 4 条等高占位行（pos=-1）。
/// 4 × 62px = 248px = 歌单 Hero 212px + 吸顶表头 36px，所有虚拟行等高，
/// 避免「一条 200px 大行混入 62px 列表」在虚拟列表里造成高度估算跳动。
/// 占位行只供 TrackTable 撑开滚动流，逻辑模型 collection-rows 保持纯净，
/// 键盘/定位/排序/计数读的还是它，零污染。
fn rows_with_hero_anchor(mut rows: Vec<TrackRow>) -> Vec<TrackRow> {
    const LEADING: usize = 4;
    let mut out = Vec::with_capacity(rows.len() + LEADING);
    for _ in 0..LEADING {
        out.push(TrackRow {
            pos: -1,
            id: "".into(),
            no: "".into(),
            title: "".into(),
            artist: "".into(),
            ..Default::default()
        });
    }
    out.append(&mut rows);
    out
}

/// 队列说明段落（原版 player-queue.js updateQueue 的 .queue-info）：
/// "N 首待播 · 约 mm:ss [· 随机顺序]"。时长含当前曲剩余 + 全部待播，
/// 随倍速折算；缺失时长的曲目按 0 计，与原版一致。
fn queue_info_text(state: &PlayerState, tracks: &[Track]) -> slint::SharedString {
    let upcoming = if state.track.is_some() {
        state.queue.len().saturating_sub(state.queue_index.saturating_add(1))
    } else {
        state.queue.len()
    };
    let by_id: std::collections::HashMap<&str, &Track> = tracks
        .iter()
        .map(|track| (track.id.as_str(), track))
        .collect();
    let mut ms: u64 = state
        .queue
        .iter()
        .skip(state.queue_index.saturating_add(1))
        .map(|id| by_id.get(id.as_str()).map_or(0, |t| t.duration_ms))
        .sum();
    if let Some(id) = state.queue.get(state.queue_index) {
        ms += by_id
            .get(id.as_str())
            .map_or(0, |t| t.duration_ms.saturating_sub(state.position_ms));
    }
    let speed = if state.speed > 0.0 { state.speed } else { 1.0 };
    let total = fmt_ms((ms as f64 / speed).round() as u64);
    let mode = if state.mode == "shuffle" { " · 随机顺序" } else { "" };
    format!("{upcoming} 首待播 · 约 {total}{mode}").into()
}

fn mode_text(mode: &str) -> &'static str {
    MODES
        .iter()
        .find(|(key, _, _)| *key == mode)
        .map(|(_, _, label)| *label)
        .unwrap_or("顺序播放")
}

fn mode_icon(mode: &str) -> &'static str {
    MODES
        .iter()
        .find(|(key, _, _)| *key == mode)
        .map(|(_, icon, _)| *icon)
        .unwrap_or("\u{E893}")
}

fn dir_size(path: &std::path::Path) -> u64 {
    dir_stat(path).1
}

/// 汉字区段判定（模拟逐字按「汉字 1 / 假名 0.65 / 标点 0.3 / 空格 0.12」分配时长）。
fn is_han(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2B740..=0x2B81F
            | 0x2F800..=0x2FA1F
    )
}

/// 组合字符（含 ZWJ 与变体选择符、肤色修饰）：不单独成字，粘到前一个字上。
fn is_combining(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200D
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0100..=0xE01EF
    )
}

/// 按字素切分（近似 Intl.Segmenter grapheme；组合符不另起一字）。
fn graphemes(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in text.chars() {
        let glue = is_combining(c) || out.last().is_some_and(|last| last.ends_with('\u{200d}'));
        if glue {
            if let Some(last) = out.last_mut() {
                last.push(c);
                continue;
            }
        }
        out.push(c.to_string());
    }
    out
}

/// 与 lyric-timing.js 的 characterWeight 同口径。
fn character_weight(text: &str) -> f64 {
    if text.chars().all(char::is_whitespace) {
        return 0.12;
    }
    if text.chars().any(is_han) {
        return 1.0;
    }
    if text.chars().all(|c| !c.is_alphanumeric() && !c.is_whitespace()) {
        return 0.3;
    }
    0.65
}

/// 单行逐字时间轴：原生 word_lines 优先，缺失 / 残缺则按字权重模拟。
/// 与 Tauri 版 lineTiming 同语义（含「不跨长间奏拉伸」的 12s 上限）。
fn line_words(lyrics: &Lyrics, index: usize) -> Vec<LyricWord> {
    let Some(line) = lyrics.lines.get(index) else {
        return Vec::new();
    };
    let text = line.text.trim();
    if !lyrics.is_synced || text.is_empty() {
        return Vec::new();
    }
    // 原生逐字：拼回去必须与原文一致、时间单调且不早于行起点（残缺行一律退模拟）
    if let Some(native) = lyrics
        .word_lines
        .iter()
        .find(|row| row.time_ms == line.time_ms)
    {
        let joined: String = native.words.iter().map(|w| w.text.as_str()).collect();
        let well_formed = !native.words.is_empty()
            && joined == text
            && native.words.iter().all(|w| {
                w.duration_ms > 0 && w.time_ms >= line.time_ms && w.time_ms <= i32::MAX as u64
            })
            && native
                .words
                .windows(2)
                .all(|pair| pair[1].time_ms >= pair[0].time_ms + pair[0].duration_ms);
        if well_formed {
            return native
                .words
                .iter()
                .map(|w| LyricWord {
                    text: w.text.clone().into(),
                    start_ms: w.time_ms as i32,
                    dur_ms: w.duration_ms.min(i32::MAX as u64) as i32,
                })
                .collect();
        }
    }
    let start = line.time_ms;
    let next = lyrics
        .lines
        .iter()
        .skip(index + 1)
        .find(|item| item.time_ms > start)
        .map(|item| item.time_ms)
        .unwrap_or(start + 4_000);
    let end = next.min(start + 12_000);
    let span = end.saturating_sub(start) as f64;
    if span <= 0.0 {
        return Vec::new();
    }
    let units = graphemes(text);
    let weights: Vec<f64> = units.iter().map(|unit| character_weight(unit)).collect();
    let total: f64 = weights.iter().sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let mut elapsed = 0.0;
    let mut out = Vec::with_capacity(units.len());
    for (unit, weight) in units.into_iter().zip(weights) {
        let begin = start as f64 + elapsed * span / total;
        elapsed += weight;
        let finish = start as f64 + elapsed * span / total;
        out.push(LyricWord {
            text: unit.into(),
            start_ms: begin.round().min(i32::MAX as f64) as i32,
            dur_ms: (finish - begin).round().max(1.0).min(i32::MAX as f64) as i32,
        });
    }
    out
}

/// 落川竖排的断列单元：对齐原版 riverSegments 的 "感知词段" —— 连续拉丁字母 /
/// 数字（含连接符与撇号）不拆成单字符，CJK 与标点逐字，段落拼接恒等于原文。
/// Slint 没有 writing-mode，逐段 Text 垂直堆叠来还原 vertical-rl 的列内行气。
fn river_segments(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut latin = String::new();
    for unit in graphemes(text.trim()) {
        let is_latin = unit
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '\'' | '.' | '/'));
        if is_latin {
            latin.push_str(&unit);
        } else {
            if !latin.is_empty() {
                out.push(std::mem::take(&mut latin));
            }
            out.push(unit);
        }
    }
    if !latin.is_empty() {
        out.push(latin);
    }
    out
}

/// 信笺句读分段的切点（对齐 letter-layout.js 的 letterPhrases）：在字素权重
/// 22%~72% 之间、逐字边界上找最靠近 46% 的断点，标点 / 停顿 / 空格优先。
/// 返回按「逐字时间轴单元」计的切分下标，-1 表示不分段。
fn letter_split_at(text: &str, words: &[LyricWord]) -> i32 {
    if words.is_empty() {
        return -1;
    }
    let units: Vec<String> = words.iter().map(|w| w.text.to_string()).collect();
    let weight = |s: &str| -> f64 {
        s.chars()
            .map(|c| if c.is_ascii() { 0.5 } else { 1.0 })
            .sum()
    };
    let length: f64 = units.iter().map(|u| weight(u)).sum();
    if length < 8.0 {
        return -1;
    }
    // 逐字边界（按字符数累计），对应 JS 里 words.slice(0,-1) 的 offset 集合
    let mut cursor = 0usize;
    let mut boundaries = std::collections::HashSet::new();
    for w in words.iter().take(words.len().saturating_sub(1)) {
        cursor += w.text.chars().count();
        boundaries.insert(cursor);
    }
    let mut pauses = std::collections::HashSet::new();
    cursor = 0;
    for pair in words.windows(2) {
        cursor += pair[0].text.chars().count();
        let gap = pair[1].start_ms - pair[0].start_ms - pair[0].dur_ms;
        if gap >= 180 {
            pauses.insert(cursor);
        }
    }
    let chars: Vec<char> = text.chars().collect();
    let mut acc = 0.0f64;
    let mut char_cursor = 0usize;
    let mut best: Option<(usize, f64)> = None;
    for (i, seg) in units.iter().enumerate() {
        if i == 0 {
            continue;
        }
        let seg_chars: Vec<char> = seg.chars().collect();
        for c in &seg_chars {
            acc += if c.is_ascii() { 0.5 } else { 1.0 };
        }
        char_cursor += seg_chars.len();
        if !boundaries.contains(&char_cursor) {
            continue;
        }
        let fraction = acc / length;
        if !(0.22..=0.72).contains(&fraction) {
            continue;
        }
        let last = *seg_chars.last().unwrap_or(&' ');
        let next = chars.get(char_cursor).copied().unwrap_or(' ');
        let punctuation = "，、。！？；：,!?:;—".contains(last);
        let space = last.is_whitespace();
        let pause = pauses.contains(&char_cursor);
        if length <= 14.0 && !punctuation && !pause && !(space && length >= 10.0) {
            continue;
        }
        // 拉丁词内部、开闭引号处不断
        if last.is_ascii_alphanumeric() && next.is_ascii_alphanumeric() {
            continue;
        }
        if "（(「『“‘".contains(last) || "，、。！？；：,.!?;:）)」』”’".contains(next) {
            continue;
        }
        let score = (fraction - 0.46).abs()
            - if pause { 0.4 } else if punctuation { 0.3 } else if space { 0.2 } else { 0.0 };
        if best.map_or(true, |(_, s)| score < s) {
            best = Some((i, score));
        }
    }
    best.map(|(i, _)| i as i32).unwrap_or(-1)
}

/// 文件数与体积一次走完（存储明细表要两列，分开递归等于走两遍）。
fn dir_stat(path: &std::path::Path) -> (usize, u64) {
    if path.is_file() {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        return (1, size);
    }
    let mut files = 0;
    let mut total = 0;
    let Ok(entries) = std::fs::read_dir(path) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        // .trash 是回收站暂存，不算进资料体积（与 data_package 的 skip_top 同口径）。
        if entry.file_name().to_string_lossy() == ".trash" {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            let (f, s) = dir_stat(&entry.path());
            files += f;
            total += s;
        } else {
            files += 1;
            total += meta.len();
        }
    }
    (files, total)
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

// S224：格式能力行数据（对齐原版 system-experience.js formats），
// 搜索过滤在这里做——Slint 字符串没有 contains，由 Rust 重建模型。
const FORMAT_GUIDES: [(&str, &[&str], &str); 10] = [
    ("常见音频", &["MP3", "MP2", "MP1", "FLAC", "WAV", "AIFF", "AAC", "M4A（含 ALAC）", "OGG Vorbis", "CAF"], "直接就能放。"),
    ("扩展音频", &["APE", "WMA", "WavPack（WV）", "Musepack（MPC）", "TTA", "TAK", "Opus", "Speex（SPX）", "M4B", "AC3", "EAC3", "DTS", "AMR", "AU", "SND", "RA", "MKA"], "兼容组件已就位，认得这些格式。"),
    ("DSD", &["DSF", "DFF"], "转成 PCM 播放；DST 压缩的 DFF 暂时放不了。"),
    ("视频容器", &["MP4", "M4V", "WEBM", "MKV", "MOV", "AVI", "WMV", "FLV", "F4V", "TS", "MTS", "M2TS", "M2V", "MPEG", "MPG", "VOB", "OGV", "3GP", "3G2", "ASF", "RM", "RMVB", "DIVX", "MXF"], "由随包视频内核直接播放。拖入或双击临时播放，MV 页添加文件或扫描后入库；两种方式都会保存续播位置。"),
    ("视频编码", &["H.264", "HEVC（H.265）", "AV1", "VP8", "VP9", "MPEG-2", "MPEG-4", "WMV", "VC-1", "RealVideo"], "多音轨和外挂字幕都能切。画面最高 1080p，光盘菜单和 HDR 还没做。"),
    ("视频字幕", &["内嵌字幕", "SRT", "ASS"], "字幕菜单可调整大小、颜色。入库 MV 优先内嵌字幕，无内嵌时读取歌曲与该 MV 关联的外挂字幕；歌曲 LRC 不会套用到 MV。"),
    ("歌词", &["LRC", "YRC", "已解密 QRC", "TTML", "内嵌歌词"], "支持双语与真实逐字；无逐字时间点时可接行或模拟逐字显示。在线搜索需要网络，保存后的歌词可以离线使用。"),
    ("标签写入", &["以现有标签编辑器支持为准"], "写不了会报错，原文件不会被改坏。"),
    ("无重编码剪辑", &["WAV PCM", "浮点、MP3 Layer III、原生 FLAC、AAC-LC ADTS"], "直接裁出新的文件，不重编码。M4A / MP4、HE-AAC、DST 暂不支持。"),
    ("内容与声道限制", &["DRM", "损坏文件", "多声道", "加密音乐"], "不碰 DRM。音乐按单声道/双声道输出，超过两声道的会拒播；音乐解密走本地客户端。"),
];

fn push_format_items(ui: &AppWindow, query: &str) {
    let q = query.trim().to_lowercase();
    let mut index = 0i32;
    let items: Vec<FormatItem> = FORMAT_GUIDES
        .iter()
        .filter(|(title, tags, note)| {
            q.is_empty()
                || title.to_lowercase().contains(&q)
                || note.to_lowercase().contains(&q)
                || tags.iter().any(|t| t.to_lowercase().contains(&q))
        })
        .map(|(title, tags, note)| {
            let rows: Vec<FormatTagRow> = tags
                .chunks(6)
                .map(|chunk| FormatTagRow {
                    tags: ModelRc::new(VecModel::from(
                        chunk.iter().map(|t| slint::SharedString::from(*t)).collect::<Vec<_>>(),
                    )),
                })
                .collect();
            index += 1;
            FormatItem {
                index,
                title: (*title).into(),
                note: (*note).into(),
                rows: ModelRc::new(VecModel::from(rows)),
            }
        })
        .collect();
    ui.set_format_items(ModelRc::new(VecModel::from(items)));
}

/// Win32 剪贴板写文本（CF_UNICODETEXT）：跟随 dwmapi 的做法直接 extern 声明，
/// 不为一次「复制路径」引入 windows 依赖。SetClipboardData 之后内存归系统，不需要释放。
#[cfg(target_os = "windows")]
mod win32 {
    use std::os::raw::c_void;
    type Handle = *mut c_void;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: Handle) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, handle: Handle) -> Handle;
        fn GetCursorPos(point: *mut POINT) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalLock(handle: Handle) -> *mut c_void;
        fn GlobalUnlock(handle: Handle) -> i32;
    }

    #[repr(C)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    /// 光标物理屏幕坐标（右键菜单定位用）
    pub fn cursor_pos() -> Option<(i32, i32)> {
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            if GetCursorPos(&mut pt) != 0 {
                Some((pt.x, pt.y))
            } else {
                None
            }
        }
    }

    pub fn copy(text: &str) -> bool {
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let bytes = utf16.len() * std::mem::size_of::<u16>();
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return false;
            }
            let mut ok = false;
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if !handle.is_null() {
                let dest = GlobalLock(handle);
                if !dest.is_null() {
                    std::ptr::copy_nonoverlapping(
                        utf16.as_ptr() as *const c_void,
                        dest,
                        bytes,
                    );
                    GlobalUnlock(handle);
                    ok = !SetClipboardData(CF_UNICODETEXT, handle).is_null();
                }
            }
            CloseClipboard();
            ok
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod win32 {
    pub fn cursor_pos() -> Option<(i32, i32)> {
        None
    }

    pub fn copy(_text: &str) -> bool {
        false
    }
}

/// 单实例：命名互斥体 + 唤起已存在窗口（原版 single-instance 插件口径）。
/// 首次实例拿到锁继续运行；后续实例发现锁已被持有，激活旧窗口后退出。
#[cfg(target_os = "windows")]
mod single_instance {
    use std::os::raw::c_void;

    type Handle = *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(attrs: *const c_void, initial: i32, name: *const u16) -> Handle;
        fn GetLastError() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> Handle;
        fn ShowWindow(hwnd: Handle, cmd: i32) -> i32;
        fn SetForegroundWindow(hwnd: Handle) -> i32;
        fn IsIconic(hwnd: Handle) -> i32;
    }

    const ERROR_ALREADY_EXISTS: u32 = 183;
    const SW_RESTORE: i32 = 9;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 拿锁成功返回 Some(handle)；已被占用返回 None。
    ///
    /// P1 修复：锁名按资料目录派生——正式便携版 / Slint 测试版 / 独立测试
    /// 资料目录各自一份锁，第二个实例只在自己那份资料已被占用时才去唤起
    /// 别人，不再互相顶掉（隔离验收环境不再被单实例干扰）。
    /// `wait_for_lock` = 更新重启场景（`--sonora-updated`）：新版启动时旧进程
    /// 可能还没释放锁，轮询等待最长 15 秒再放弃，避免「更新后播放器没打开」。
    pub fn acquire(data_dir: &std::path::Path, wait_for_lock: bool) -> Option<Handle> {
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in data_dir.to_string_lossy().to_lowercase().as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let name = wide(&format!("Global\\SonoraPlayerSingleInstance-{hash:016x}"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
            if handle.is_null() {
                return Some(handle); // 创建失败：不阻塞启动
            }
            if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
                return Some(handle);
            }
            if !wait_for_lock || std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    /// 唤起已运行实例的主窗口（按窗口标题查找并前置）。
    pub fn activate_existing() {
        let title = wide("SONORA 声屿");
        let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if !hwnd.is_null() {
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod single_instance {
    pub fn acquire(_data_dir: &std::path::Path, _wait_for_lock: bool) -> Option<()> {
        Some(())
    }
    pub fn activate_existing() {}
}

/// 全局快捷键：后台线程 RegisterHotKey + 消息泵，触发时把动作经事件发给主线程。
/// 与设置里的 GlobalShortcuts 一一对应（toggle/next/previous/show/lyrics）。
/// 全局快捷键：可停止的热键泵。保存时先停旧泵（线程退出即注销），再按新配置
/// 同步注册并回传每个槽位的注册结果（Windows 上被其他程序占用的组合键会失败）。
#[cfg(target_os = "windows")]
mod hotkeys {
    use std::os::raw::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    type Handle = *mut c_void;

    #[link(name = "user32")]
    extern "system" {
        fn RegisterHotKey(hwnd: Handle, id: i32, modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: Handle, id: i32) -> i32;
        fn GetMessageW(msg: *mut Msg, hwnd: Handle, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> i32;
        fn PostThreadMessageW(tid: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    #[repr(C)]
    struct Msg {
        hwnd: Handle,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }
    const WM_HOTKEY: u32 = 0x0312;
    const WM_QUIT: u32 = 0x0012;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;

    /// 把 "Ctrl+Alt+Space" 之类的组合解析成 (modifiers, vk)。
    fn parse(combo: &str) -> Option<(u32, u32)> {
        let mut mods = 0u32;
        let mut vk = 0u32;
        for part in combo.split('+').map(|p| p.trim()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods |= MOD_CONTROL,
                "alt" => mods |= MOD_ALT,
                "shift" => mods |= MOD_SHIFT,
                key => {
                    vk = match key {
                        "space" => 0x20,
                        "left" => 0x25,
                        "up" => 0x26,
                        "right" => 0x27,
                        "down" => 0x28,
                        "home" => 0x24,
                        "end" => 0x23,
                        _ => {
                            let mut chars = key.chars();
                            let c = chars.next()?;
                            if chars.next().is_some() {
                                return None;
                            }
                            c.to_ascii_uppercase() as u32
                        }
                    };
                }
            }
        }
        if vk == 0 {
            None
        } else {
            Some((mods, vk))
        }
    }

    static TID: AtomicU32 = AtomicU32::new(0);
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static PAUSED: AtomicBool = AtomicBool::new(false);

    /// 录入快捷键期间暂停触发（按下的测试组合键不会真的切歌/弹窗）。
    pub fn set_paused(on: bool) {
        PAUSED.store(on, Ordering::Relaxed);
    }

    /// 停掉旧泵：向泵线程投递 WM_QUIT，等它注销完已注册热键并退出。
    pub fn stop() {
        let tid = TID.swap(0, Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
            for _ in 0..400 {
                if !RUNNING.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }

    /// 注册一组热键并启动消息泵；返回每个尝试过的槽位是否注册成功。
    pub fn apply(
        slots: [(i32, &'static str, Option<String>); 5],
        emit: impl Fn(&str) + Send + 'static,
    ) -> Vec<(&'static str, bool)> {
        stop();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Vec<(&'static str, bool)>>();
        std::thread::spawn(move || {
            RUNNING.store(true, Ordering::SeqCst);
            let tid = unsafe { GetCurrentThreadId() };
            TID.store(tid, Ordering::SeqCst);
            let mut registered: Vec<(i32, &'static str)> = Vec::new();
            let mut results: Vec<(&'static str, bool)> = Vec::new();
            for (id, action, combo) in &slots {
                let Some(combo) = combo.as_deref() else { continue };
                let ok = match parse(combo) {
                    Some((mods, vk)) => unsafe {
                        RegisterHotKey(std::ptr::null_mut(), *id, mods, vk) != 0
                    },
                    None => false,
                };
                if ok {
                    registered.push((*id, *action));
                }
                results.push((*action, ok));
            }
            let _ = ready_tx.send(results);
            if !registered.is_empty() {
                let id_to_action: std::collections::HashMap<i32, &'static str> =
                    registered.iter().copied().collect();
                loop {
                    let mut msg: Msg = unsafe { std::mem::zeroed() };
                    let ret = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
                    if ret <= 0 {
                        break;
                    }
                    if msg.message == WM_HOTKEY {
                        if let Some(action) = id_to_action.get(&(msg.w_param as i32)) {
                            if !PAUSED.load(Ordering::Relaxed) {
                                emit(action);
                            }
                        }
                    } else {
                        unsafe {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }
                for (id, _) in &registered {
                    unsafe {
                        UnregisterHotKey(std::ptr::null_mut(), *id);
                    }
                }
            }
            TID.store(0, Ordering::SeqCst);
            RUNNING.store(false, Ordering::SeqCst);
        });
        ready_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or_default()
    }
}

#[cfg(not(target_os = "windows"))]
mod hotkeys {
    pub fn set_paused(_on: bool) {}
    pub fn stop() {}
    pub fn apply(
        slots: [(i32, &'static str, Option<String>); 5],
        _emit: impl Fn(&str) + Send + 'static,
    ) -> Vec<(&'static str, bool)> {
        slots
            .iter()
            .filter(|s| s.2.is_some())
            .map(|s| (s.1, true))
            .collect()
    }
}

/// 从资源管理器拖入文件（原版 window drop 导入）。Slint 1.19 的 winit 后端
/// 不转发系统 DroppedFile，DropArea 只认窗口内拖拽——所以这里直接在
/// HWND 上注册 OLE IDropTarget（跟 win32 模块同一口径：直接 extern，不引 COM 依赖）。
#[cfg(target_os = "windows")]
mod ole_drop {
    use std::os::raw::c_void;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::Mutex;

    type Handle = *mut c_void;

    #[link(name = "ole32")]
    extern "system" {
        fn OleInitialize(pv_reserved: Handle) -> i32;
        fn RegisterDragDrop(hwnd: Handle, droptarget: Handle) -> i32;
        fn RevokeDragDrop(hwnd: Handle) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalLock(handle: Handle) -> *mut c_void;
        fn GlobalUnlock(handle: Handle) -> i32;
    }

    const CF_HDROP: u16 = 15;
    const DVASPECT_CONTENT: u32 = 1;
    const TYMED_HGLOBAL: u32 = 1;
    const DROPEFFECT_COPY: u32 = 1;
    // S_OK / S_FALSE / E_FAIL / E_NOINTERFACE / DRAGDROP_E_ALREADYREGISTERED
    const S_OK: i32 = 0;
    const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;

    /// FORMATETC（格式描述）。指针字段按机器字长， 这里只用在 64 位 Windows。
    #[repr(C)]
    struct FormatEtc {
        cf_format: u16,
        ptd: Handle,
        dw_aspect: u32,
        l_index: i32,
        tymed: u32,
    }
    /// STGMEDIUM（传输介质）。
    #[repr(C)]
    struct StgMedium {
        tymed: u32,
        h_global: Handle,
        p_unk_for_release: Handle,
    }
    /// DROPFILES 头（CF_HGLOBAL 句柄锁出来的数据）。
    #[repr(C)]
    struct DropFiles {
        p_files: u32,
        pt_x: i32,
        pt_y: i32,
        f_nc: i32,
        f_wide: i32,
    }

    /// 回调句柄：drop 发生在事件循环线程（OLE 按消息走），直接调。
    type OnDrop = Box<dyn Fn(Vec<PathBuf>)>;
    /// 悬停进入 / 离开（拖放遮罩用）。
    type OnHover = Box<dyn Fn(bool)>;

    #[repr(C)]
    pub struct DropTarget {
        vtbl: &'static DropTargetVtbl,
        refc: AtomicI32,
        callback: Mutex<Option<OnDrop>>,
        hover: Mutex<Option<OnHover>>,
    }
    #[repr(C)]
    struct DropTargetVtbl {
        query_interface: unsafe extern "system" fn(Handle, Handle, Handle) -> i32,
        add_ref: unsafe extern "system" fn(Handle) -> u32,
        release: unsafe extern "system" fn(Handle) -> u32,
        drag_enter: unsafe extern "system" fn(Handle, Handle, u32, Handle, Handle) -> i32,
        drag_over: unsafe extern "system" fn(Handle, u32, Handle, Handle) -> i32,
        drag_leave: unsafe extern "system" fn(Handle) -> i32,
        drop: unsafe extern "system" fn(Handle, Handle, u32, Handle, Handle) -> i32,
    }

    // IID_IDropTarget {00000122-0000-0000-C000-000000000046}
    const IID_IDROPTARGET_BYTES: [u8; 16] = [
        0x22, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46,
    ];

    unsafe fn as_target(this: Handle) -> &'static DropTarget {
        &*(this as *const DropTarget)
    }

    unsafe extern "system" fn dt_query_interface(
        this: Handle,
        riid: Handle,
        out: Handle,
    ) -> i32 {
        let riid = std::slice::from_raw_parts(riid as *const u8, 16);
        if riid == IID_IDROPTARGET_BYTES {
            as_target(this).refc.fetch_add(1, Ordering::Relaxed);
            *(out as *mut Handle) = this;
            return S_OK;
        }
        *(out as *mut Handle) = std::ptr::null_mut();
        E_NOINTERFACE
    }
    unsafe extern "system" fn dt_add_ref(this: Handle) -> u32 {
        as_target(this)
            .refc
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1) as u32
    }
    unsafe extern "system" fn dt_release(this: Handle) -> u32 {
        let remaining = as_target(this)
            .refc
            .fetch_sub(1, Ordering::Relaxed)
            .wrapping_sub(1);
        if remaining == 0 {
            let _ = Box::from_raw(this as *mut DropTarget);
        }
        remaining as u32
    }
    unsafe extern "system" fn dt_drag_enter(
        this: Handle,
        _data: Handle,
        _keys: u32,
        _pt: Handle,
        effect: Handle,
    ) -> i32 {
        *(effect as *mut u32) = DROPEFFECT_COPY;
        if let Some(hover) = &*as_target(this)
            .hover
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            hover(true);
        }
        S_OK
    }
    unsafe extern "system" fn dt_drag_over(
        _this: Handle,
        _keys: u32,
        _pt: Handle,
        effect: Handle,
    ) -> i32 {
        *(effect as *mut u32) = DROPEFFECT_COPY;
        S_OK
    }
    unsafe extern "system" fn dt_drag_leave(this: Handle) -> i32 {
        if let Some(hover) = &*as_target(this)
            .hover
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            hover(false);
        }
        S_OK
    }
    unsafe extern "system" fn dt_drop(
        this: Handle,
        data: Handle,
        _keys: u32,
        _pt: Handle,
        effect: Handle,
    ) -> i32 {
        *(effect as *mut u32) = DROPEFFECT_COPY;
        if let Some(hover) = &*as_target(this)
            .hover
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            hover(false);
        }
        // IDataObject::GetData 是 vtable 第 4 个槽（IUnknown 三件套之后）
        let data_vtbl = *(data as *mut *const c_void);
        let get_data = std::mem::transmute::<
            *const c_void,
            unsafe extern "system" fn(Handle, *const FormatEtc, *mut StgMedium) -> i32,
        >(data_vtbl.add(3));
        let format = FormatEtc {
            cf_format: CF_HDROP,
            ptd: std::ptr::null_mut(),
            dw_aspect: DVASPECT_CONTENT,
            l_index: -1,
            tymed: TYMED_HGLOBAL,
        };
        let mut medium = StgMedium {
            tymed: 0,
            h_global: std::ptr::null_mut(),
            p_unk_for_release: std::ptr::null_mut(),
        };
        if get_data(data, &format, &mut medium) != S_OK || medium.h_global.is_null() {
            return S_OK;
        }
        // DROPFILES 头之后是「NUL 结尾宽字符串 × N，空串收尾」的路径表
        let head = GlobalLock(medium.h_global) as *const DropFiles;
        let mut paths = Vec::new();
        if !head.is_null() {
            let wide = (head as *const u16).add((*head).p_files as usize / 2);
            let mut scan = wide;
            loop {
                if *scan == 0 {
                    break; // 空串 = 列表结束
                }
                let mut end = scan;
                while *end != 0 {
                    end = end.add(1);
                }
                let len = end.offset_from(scan) as usize;
                paths.push(String::from_utf16_lossy(std::slice::from_raw_parts(
                    scan, len,
                )));
                scan = end.add(1);
            }
            GlobalUnlock(medium.h_global);
        }
        if let Some(callback) = &*as_target(this)
            .callback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            callback(paths.iter().map(PathBuf::from).collect());
        }
        S_OK
    }

    static VTBL: DropTargetVtbl = DropTargetVtbl {
        query_interface: dt_query_interface,
        add_ref: dt_add_ref,
        release: dt_release,
        drag_enter: dt_drag_enter,
        drag_over: dt_drag_over,
        drag_leave: dt_drag_leave,
        drop: dt_drop,
    };

    /// 在窗口建好（有 HWND）之后调用；一次成功即可，重复注册报错就忽略。
    pub fn install(
        hwnd: isize,
        on_drop: impl Fn(Vec<PathBuf>) + 'static,
        on_hover: impl Fn(bool) + 'static,
    ) -> bool {
        unsafe {
            OleInitialize(std::ptr::null_mut());
            let target = Box::new(DropTarget {
                vtbl: &VTBL,
                refc: AtomicI32::new(1),
                callback: Mutex::new(Some(Box::new(on_drop))),
                hover: Mutex::new(Some(Box::new(on_hover))),
            });
            let raw = Box::into_raw(target) as Handle;
            let result = RegisterDragDrop(hwnd as Handle, raw);
            if result != S_OK {
                // 注册失败：交还释放（refc 归零走 dt_release）
                dt_release(raw);
                return false;
            }
            true
        }
    }
}
#[cfg(not(target_os = "windows"))]
mod ole_drop {
    pub fn install(_hwnd: isize, _on_drop: impl Fn(Vec<PathBuf>) + 'static) -> bool {
        false
    }
}

/// MV 封面/分辨率后台补齐：生成完置 dirty 让主线程 tick 重刷卡片。
/// 参数全部 Arc 化，调用方（主线程或扫描线程）都不需要持有 App。
fn spawn_video_meta(
    snapshot: Arc<Vec<VideoStatus>>,
    data_dir: PathBuf,
    covers: Arc<std::sync::Mutex<std::collections::HashMap<String, PathBuf>>>,
    resolutions: Arc<std::sync::Mutex<std::collections::HashMap<String, (u32, u32)>>>,
    dirty: Arc<std::sync::atomic::AtomicBool>,
) {
    std::thread::spawn(move || {
        for video in snapshot.iter() {
            let id = video.video.id.as_str();
            let path = PathBuf::from(video.video.path.as_str());
            if video.available && path.is_file() {
                if let Some((width, height)) = video_shots::resolution(&path) {
                    resolutions
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.to_string(), (width, height));
                }
                // 生成失败（无 ffmpeg 等）静默跳过，占位图形兜底。
                if let Some(cover) = video_shots::cover(&data_dir, &path) {
                    covers
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.to_string(), cover);
                }
            }
        }
        dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

/// 从资源管理器拖入文件后按类型分派（原版 main.js 的 native drop 处理）：
/// 音频 / 文件夹 → 扫描入库（后台线程写进度与 reload）；视频 → 索引后打开独立播放窗；
/// 字幕暂与视频同样处理（只提示，不做逐条字幕加载）。
/// 全部只拿 Arc 化句柄 + db（Arc<Db>）——AppWindow 非 Sync，App 不能跨线程。
fn spawn_drop_import(
    paths: Vec<PathBuf>,
    db: Arc<Db>,
    covers_dir: PathBuf,
    quality_merge: bool,
    scan_state: Arc<std::sync::Mutex<Option<(usize, usize, String)>>>,
    reload: Arc<std::sync::atomic::AtomicBool>,
    videos_slot: Arc<std::sync::RwLock<Arc<Vec<VideoStatus>>>>,
    video_covers: Arc<std::sync::Mutex<std::collections::HashMap<String, PathBuf>>>,
    video_res: Arc<std::sync::Mutex<std::collections::HashMap<String, (u32, u32)>>>,
    mv_dirty: Arc<std::sync::atomic::AtomicBool>,
    status_slot: Arc<std::sync::Mutex<Option<String>>>,
    data_dir: PathBuf,
) {
    if paths.is_empty() {
        return;
    }
    let mut audio: Vec<PathBuf> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut videos: Vec<PathBuf> = Vec::new();
    for path in paths {
        if path.is_dir() {
            dirs.push(path);
        } else if sonora_core::video::is_video(&path) {
            videos.push(path);
        } else if sonora_core::util::is_audio_file(&path) {
            audio.push(path);
        }
        // 其它类型（字幕/图片等）忽略，与音频导入无关。
    }

    // 音频文件 + 文件夹：一次扫描（scan_files 只吃文件；文件夹走 scan_folder）。
    if !audio.is_empty() || !dirs.is_empty() {
        let db = db.clone();
        let covers = covers_dir.clone();
        let scan_state = scan_state.clone();
        let reload = reload.clone();
        let options_owned = quality_merge;
        std::thread::spawn(move || {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let options = library::ScanOptions {
                quality_merge: options_owned,
                owned_dir: None,
            };
            let on_progress = |done: usize, total: usize, name: &str| {
                if let Ok(mut slot) = scan_state.lock() {
                    *slot = Some((done, total, name.to_string()));
                }
            };
            if !audio.is_empty() {
                library::scan_files(&db, &audio, &covers, options, &on_progress, &cancel).ok();
            }
            for dir in &dirs {
                library::scan_folder(&db, dir, &covers, options, &on_progress, &cancel).ok();
            }
            if let Ok(mut slot) = scan_state.lock() {
                *slot = None;
            }
            reload.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }

    // 视频：逐个指纹索引后刷新 MV 页（与「添加视频文件」同口径）。
    if !videos.is_empty() {
        let db = db.clone();
        let videos_slot = videos_slot.clone();
        let video_covers = video_covers.clone();
        let video_res = video_res.clone();
        let mv_dirty = mv_dirty.clone();
        let status_slot = status_slot.clone();
        let data_dir = data_dir.clone();
        std::thread::spawn(move || {
            let mut indexed = 0usize;
            for path in &videos {
                let Ok(hash) = library::fingerprint(path) else {
                    continue;
                };
                let meta = path.metadata().ok();
                let video = VideoEntry {
                    id: format!("video:{hash}"),
                    title: path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    path: path.to_string_lossy().into_owned(),
                    file_size: meta.as_ref().map_or(0, |m| m.len()),
                    modified_ms: meta
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                    indexed_at: sonora_core::util::now_unix(),
                };
                if db
                    .statistics
                    .index_videos(std::slice::from_ref(&video))
                    .is_ok()
                {
                    indexed += 1;
                }
            }
            *status_slot.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(format!("已拖入 {indexed} 个视频"));
            let snapshot: Arc<Vec<VideoStatus>> =
                Arc::new(db.statistics.videos().unwrap_or_default());
            *videos_slot.write().unwrap_or_else(|e| e.into_inner()) = snapshot.clone();
            spawn_video_meta(snapshot, data_dir, video_covers, video_res, mv_dirty);
        });
    }
}

/// 歌词延迟读数（+0.2 秒 / −0.1 秒），面板里直接显示。
/// 预览页歌词文本：原文 + 按时间轴配对出的译文（最多 `limit` 句）。
fn preview_lyrics_text(lyrics: &Lyrics, limit: Option<usize>) -> String {
    let pairs = lyrics::translation_pairs(lyrics);
    let take = limit.map(|n| n.min(lyrics.lines.len())).unwrap_or(lyrics.lines.len());
    let mut out = String::new();
    for (index, line) in lyrics.lines.iter().take(take).enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(line.text.trim_end());
        let translated = lyrics::translation_for(lyrics, &pairs, index);
        if !translated.is_empty() {
            out.push_str("\n  ");
            out.push_str(translated);
        }
    }
    out
}

fn delay_text(ms: i64) -> String {
    if ms == 0 {
        return "0.0 秒".into();
    }
    format!(
        "{}{}.{} 秒",
        if ms > 0 { "+" } else { "−" },
        ms.abs() / 1000,
        (ms.abs() % 1000) / 100
    )
}

fn fmt_ms(ms: u64) -> String {
    let total = ms / 1000;
    format!("{}:{:02}", total / 60, total % 60)
}

/// S074/S075：与原版 playback-time.js 的 parsePlaybackTime 同口径：
/// `秒` / `分:秒` / `时:分:秒`，秒段可带 1–3 位小数（如 `1:23.5`），
/// 超出 JS 安全整数范围（Number.MAX_SAFE_INTEGER）按无效处理。
fn parse_playback_time(text: &str) -> Option<u64> {
    const MAX_SAFE: u128 = 9_007_199_254_740_991;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (text, None),
    };
    if let Some(fraction) = fraction {
        if fraction.is_empty()
            || fraction.len() > 3
            || !fraction.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
    }
    let parts: Vec<&str> = whole.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut seconds: u128 = 0;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if index > 0 && (part.len() != 2 || !matches!(part.as_bytes()[0], b'0'..=b'5')) {
            return None;
        }
        let value: u128 = part.parse().ok()?;
        seconds = seconds.checked_mul(60)?.checked_add(value)?;
    }
    let fraction_ms = match fraction {
        None => 0,
        Some(fraction) => {
            let mut digits = [0u8; 3];
            for (slot, byte) in digits.iter_mut().zip(fraction.bytes()) {
                *slot = byte - b'0';
            }
            digits[0] as u128 * 100 + digits[1] as u128 * 10 + digits[2] as u128
        }
    };
    let ms = seconds.checked_mul(1000)?.checked_add(fraction_ms)?;
    if ms > MAX_SAFE {
        return None;
    }
    Some(ms as u64)
}

/// 内核帧头里的序号（第 9–16 字节）：同一序号不重建 Image，暂停时不空转。
fn video_frame_serial(frame: &[u8]) -> Option<u64> {
    if frame.len() < 16 {
        return None;
    }
    Some(u64::from_le_bytes(frame[8..16].try_into().ok()?))
}

/// 内核帧（16 字节头 + RGBA）→ Slint 图像。mpv 的 alpha 不保证 255，这里强制不透明
/// （原版 WebGL canvas 路径同样处理）。按 snapshot.rotation 做 90° 步进顺时针旋转：
/// S017 —— libmpv render API 不应用 video-rotate，画面旋转必须在消费端完成。
fn video_frame_image(frame: &[u8], rotation: u32) -> Option<slint::Image> {
    let width = u32::from_le_bytes(frame.get(0..4)?.try_into().ok()?);
    let height = u32::from_le_bytes(frame.get(4..8)?.try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    let need = 16usize + width as usize * height as usize * 4;
    if frame.len() < need {
        return None;
    }
    let rot = rotation % 360 / 90 * 90;
    let (rw, rh, pixels) = if rot == 0 {
        (width, height, frame[16..need].to_vec())
    } else {
        video_shots::rotate_rgba(width, height, &frame[16..need], rot)
    };
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &pixels, rw, rh,
    );
    for pixel in buffer.make_mut_bytes().chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    Some(slint::Image::from_rgba8(buffer))
}

/// 帧缓存键：帧序号 + 旋转角（高 8 位）。暂停时序号不变，旋转后也要重绘一帧。
fn video_frame_key(serial: u64, rotation: u32) -> u64 {
    (serial & 0x00ff_ffff_ffff_ffff) | (((rotation % 360 / 90) as u64) << 56)
}

/// 内核轨道列表 → 内嵌页按钮行（音轨 / 字幕轨 + 字幕提示）。
/// 名字优先用轨道标题，其次语言代码，最后退回「音轨 N / 字幕 N」；字幕额外给「关闭」项。
fn video_track_rows(
    snapshot: &sonora_core::video::Snapshot,
) -> (Vec<VideoTrackRow>, Vec<VideoTrackRow>, String) {
    let name = |track: &sonora_core::video::Track, fallback: String| -> String {
        if !track.title.trim().is_empty() {
            track.title.clone()
        } else if !track.language.trim().is_empty() {
            track.language.to_uppercase()
        } else {
            fallback
        }
    };
    let (mut audio, mut subtitle) = (Vec::new(), Vec::new());
    let (mut audio_n, mut sub_n) = (0, 0);
    let mut sub_selected = false;
    for track in &snapshot.tracks {
        match track.kind.as_str() {
            "audio" => {
                audio_n += 1;
                audio.push(VideoTrackRow {
                    id: track.id as i32,
                    label: name(track, format!("音轨 {audio_n}")).into(),
                    selected: track.selected,
                });
            }
            "sub" => {
                sub_n += 1;
                sub_selected |= track.selected;
                let label = name(track, format!("字幕 {sub_n}"));
                subtitle.push(VideoTrackRow {
                    id: track.id as i32,
                    label: if track.external {
                        format!("{label}（外挂）").into()
                    } else {
                        label.into()
                    },
                    selected: track.selected,
                });
            }
            _ => {}
        }
    }
    let mut rows = Vec::with_capacity(subtitle.len() + 1);
    rows.push(VideoTrackRow {
        id: 0,
        label: "关闭".into(),
        selected: !sub_selected,
    });
    rows.extend(subtitle);
    let hint = if sub_n == 0 {
        "无字幕轨，可加载外挂 SRT / ASS".to_string()
    } else {
        String::new()
    };
    (audio, rows, hint)
}

/// 文件名安全化（与原版 playlist-export.js 的 safeName 同口径）：
/// Windows 非法字符换下划线，最长 80 字符，空名给「歌单」。
/// 导出文件名主干：安全化后去掉末尾 .txt/.png 等扩展名，避免出现 `歌单.txt.txt` 双扩展名。
fn export_base_name(name: &str) -> String {
    let base = safe_file_name(name);
    let lower = base.to_lowercase();
    for ext in [".txt", ".m3u8", ".png", ".jpg", ".jpeg"] {
        if lower.ends_with(ext) && base.len() > ext.len() {
            let trimmed = base[..base.len() - ext.len()].trim().trim_matches('.');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    base
}

fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .take(80)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "歌单".into()
    } else {
        trimmed
    }
}

/// 存储明细表（设置 → 更新与集成 → 存储与恢复）：标签、相对 data 的路径、是否单文件。
/// 顺序与原版表一致，缺目录就显示 0 个 / 0 B。
const STORAGE_ROWS: [(&str, &str, bool); 14] = [
    ("解密后的音频副本", "decrypted", false),
    ("场景壁纸解包结果", "scenes", false),
    ("背景图片", "backgrounds", false),
    ("封面", "covers", false),
    ("曲库（redb）", "library.redb", true),
    ("歌词", "lyrics", false),
    ("统计（sqlite）", "library.stats.sqlite", true),
    ("视频封面", "video-covers", false),
    ("整理报告", "tidy-reports", false),
    ("解密报告", "decrypt-reports", false),
    ("批量补全记录", "metadata-batch-last.json", true),
    ("剪辑预览", "clip-previews", false),
    ("解密临时目录", "decrypt-work", false),
    ("网络挂载", "mounts", false),
];

fn storage_rows(dir: &std::path::Path) -> Vec<StorageItem> {
    STORAGE_ROWS
        .iter()
        .map(|(label, rel, _)| {
            let (files, size) = dir_stat(&dir.join(rel));
            StorageItem {
                label: (*label).into(),
                files: format!("{files} 个").into(),
                size: human_size(size).into(),
            }
        })
        .collect()
}

/// data 根目录合计（排除 .trash 与 webview：前者是回收站、后者是 WebView2 的缓存）。
fn data_total(dir: &std::path::Path) -> (usize, u64) {
    let mut files = 0;
    let mut size = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".trash" || name == "webview" {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            let (f, s) = dir_stat(&entry.path());
            files += f;
            size += s;
        } else {
            files += 1;
            size += meta.len();
        }
    }
    (files, size)
}

/// 均衡器十段：读数由这里格式化（Slint 侧不做 float→string）。
fn eq_bands(eq: &[f64; 10]) -> Vec<EqBandItem> {
    const FREQS: [&str; 10] = ["31.25", "62.5", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
    eq.iter()
        .enumerate()
        .map(|(index, gain)| EqBandItem {
            index: index as i32,
            gain: *gain as f32,
            label: format!("{gain:.1}").into(),
            freq: FREQS[index].into(),
        })
        .collect()
}

/// EQ 预设循环顺序：全部内置曲线 id（通用在前、设备在后），外加「自定义」。
fn eq_preset_ids() -> Vec<(String, String)> {
    let catalog = sonora_core::eq_profiles::builtin_catalog();
    catalog
        .universal
        .into_iter()
        .chain(catalog.device)
        .map(|profile| (profile.id, profile.name))
        .collect()
}

/// 十段增益 → 设备 EQ 页的推子模型（带读数文本，Slint 不做 float→string）。
fn eq_dev_bands(eq: &[f64; 10]) -> Vec<DeviceEqBand> {
    const FREQS: [&str; 10] = ["31.25", "62.5", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
    eq.iter()
        .enumerate()
        .map(|(index, gain)| DeviceEqBand {
            index: index as i32,
            gain: *gain as f32,
            label: FREQS[index].into(),
            freq: format!("{gain:.1}").into(),
            gain_text: format!("{gain:.1}").into(),
        })
        .collect()
}

/// 十段增益 → 舞台曲线的 SVG path（viewbox 320×120，y 轴 0 dB 在 60）。
/// 折线点均匀分布在 x=10..310，y = 60 − gain/12·46。
fn eq_curve_path(gains: &[f64; 10]) -> (String, String) {
    let point = |i: usize| {
        let x = 10.0 + i as f64 * (300.0 / 9.0);
        let y = 60.0 - gains[i].clamp(-12.0, 12.0) / 12.0 * 46.0;
        (x, y)
    };
    let mut line = String::new();
    for i in 0..gains.len() {
        let (x, y) = point(i);
        if i == 0 {
            line.push_str(&format!("M {x:.1} {y:.1}"));
        } else {
            line.push_str(&format!(" L {x:.1} {y:.1}"));
        }
    }
    // 填充多边形：沿折线走一遍，再落到 0 dB 基线闭合。
    let (first_x, _) = point(0);
    let (last_x, _) = point(gains.len() - 1);
    let fill = format!("{line} L {last_x:.1} 60 L {first_x:.1} 60 Z");
    (line, fill)
}

/// 十段增益 → 列表里的一行摘要（"−1 −3 −4 −2 +1 +2 +2 +2 0 +2"）。
fn eq_gains_label(gains: &[f64; 10]) -> String {
    gains
        .iter()
        .map(|g| {
            if g.abs() < 0.05 {
                "0".to_string()
            } else if *g > 0.0 {
                format!("+{g:.0}")
            } else {
                format!("−{:.0}", g.abs())
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 设备曲线目标：生效中的曲线由 `active_eq` 决定，其余由舞台选中项决定。
fn device_eq_active_id(settings: &Settings) -> Option<String> {
    settings.active_eq.clone().filter(|id| {
        sonora_core::eq_profiles::resolve(id, &settings.eq_profiles)
            .is_some_and(|p| p.scope == sonora_core::eq_profiles::EqScope::Device)
    })
}

/// 交叉淡入百分比滑块（0..1）→ 毫秒读数（最大 12 秒 = 12000ms）。原版范围 0–12000。
fn crossfade_from_slider(value: f64) -> u32 {
    ((value.clamp(0.0, 1.0)) * 12_000.0).round() as u32
}
fn crossfade_text(ms: u32) -> String {
    if ms == 0 {
        "关闭".into()
    } else {
        format!("{:.1} 秒", ms as f64 / 1000.0)
    }
}
/// 播放速度滑块（0..1）→ 倍速 0.5..2.0；默认 1.0 落在 0.5。
fn speed_from_slider(value: f64) -> f64 {
    0.5 + value.clamp(0.0, 1.0) * 1.5
}
fn speed_to_slider(speed: f64) -> f64 {
    ((speed.clamp(0.5, 2.0) - 0.5) / 1.5).clamp(0.0, 1.0)
}
fn speed_text(speed: f64) -> String {
    format!("{speed:.2}×")
}
/// 睡眠定时档位：0(关) / 15 / 30 / 60 / 90 / 120 分钟，循环。
const SLEEP_STEPS: [u64; 6] = [0, 15, 30, 60, 90, 120];
fn sleep_text(minutes: u64) -> String {
    if minutes == 0 { "关闭".into() } else { format!("{minutes} 分钟") }
}

/// 桌面歌词字号步进（18–48）：按当前横/竖向分别保存对应字号（原版 style-font 行为），
/// 同步窗口尺寸、设置页读数与样式小窗。
fn adjust_desktop_font(app: &App, delta: i32) {
    let mut settings = Settings::load(&app.db);
    let vertical = settings.desktop_lyrics.layout == "vertical";
    let next = if vertical {
        (settings.desktop_lyrics.vertical_font_size as i32 + delta).clamp(18, 48) as u32
    } else {
        (settings.desktop_lyrics.font_size as i32 + delta).clamp(18, 48) as u32
    };
    if vertical {
        settings.desktop_lyrics.vertical_font_size = next;
    } else {
        settings.desktop_lyrics.font_size = next;
    }
    app.ui.set_lyric_font_size(next.to_string().into());
    if let Some(window) = app
        .desktop
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        window.set_lyric_size(next as f32);
        sync_desktop_size(window, &settings.desktop_lyrics, &app.db);
    }
    app.persist(&[(
        "desktop_lyrics",
        serde_json::to_value(&settings.desktop_lyrics).unwrap_or(serde_json::Value::Null),
    )]);
    app.push_desktop_style_window();
}

/// S213：设置页 / 样式小窗的字号输入框提交。范围 18–48，非法输入提示并回退。
fn commit_desktop_font(app: &App, text: &str) {
    let settings = Settings::load(&app.db);
    let vertical = settings.desktop_lyrics.layout == "vertical";
    let current = if vertical {
        settings.desktop_lyrics.vertical_font_size
    } else {
        settings.desktop_lyrics.font_size
    };
    let restore = || {
        app.ui.set_lyric_font_size(current.to_string().into());
        app.push_desktop_style_window();
    };
    let Ok(value) = text.trim().parse::<i32>() else {
        app.notify("字号范围为 18–48");
        restore();
        return;
    };
    if !(18..=48).contains(&value) {
        app.notify("字号范围为 18–48");
        restore();
        return;
    }
    let mut settings = settings;
    if vertical {
        settings.desktop_lyrics.vertical_font_size = value as u32;
    } else {
        settings.desktop_lyrics.font_size = value as u32;
    }
    app.save_desktop_style(&settings.desktop_lyrics);
    app.ui.set_lyric_font_size(value.to_string().into());
    if let Some(window) = app
        .desktop
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        window.set_lyric_size(value as f32);
        sync_desktop_size(window, &settings.desktop_lyrics, &app.db);
    }
}

/// 挂载 SMB 共享（Windows：net use 到空闲盘符；凭据来自环境变量）。
/// 返回 (规范化 UNC, 盘符)。与 Tauri 版 network.rs 同口径，但这里只做 Windows。
fn smb_mount(share: &str) -> Result<(String, String), String> {
    let s = share.trim();
    if s.is_empty() {
        return Err("共享路径不能为空".into());
    }
    let normalized = s.replace('/', "\\");
    let unc_body = normalized.trim_start_matches('\\').to_string();
    if unc_body.split('\\').count() < 2 {
        return Err("SMB 路径应形如 \\\\server\\share".into());
    }
    let unc = format!("\\\\{unc_body}");
    #[cfg(target_os = "windows")]
    {
        let mut drive = None;
        for c in (b'A'..=b'Z').rev() {
            let candidate = format!("{}:", c as char);
            if !std::path::Path::new(&candidate).exists() {
                drive = Some(candidate);
                break;
            }
        }
        let Some(drive) = drive else {
            return Err("没有可用的盘符".into());
        };
        let user = std::env::var("SONORA_SMB_USER").ok();
        let pass = std::env::var("SONORA_SMB_PASS").ok();
        let mut cmd = std::process::Command::new("net");
        cmd.arg("use").arg(&drive).arg(&unc).arg("/persistent:no");
        if let (Some(u), Some(p)) = (user.as_ref(), pass.as_ref()) {
            cmd.arg(format!("/user:{u}")).arg(p);
        }
        let output = cmd.output().map_err(|e| format!("执行 net use 失败: {e}"))?;
        if !output.status.success() {
            let msg = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Err(format!("{msg}{out}").trim().to_string());
        }
        Ok((unc, drive))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = unc;
        Err("当前平台未实现 SMB 挂载".into())
    }
}

fn sidebar_flags(items: &[String]) -> [bool; 5] {
    let has = |key: &str| items.iter().any(|item| item == key);
    [has("library"), has("ranking"), has("mv"), has("favorites"), has("recent")]
}

/// 专辑 / 歌手详情页的返回来源（原版 collections.js 的 history 栈元素）：
/// - View：一级页面（音乐库 0 / 排行 1 / MV 2 / 喜欢 6 / 最近 7 / 设置 8）
/// - Playlist：歌单详情（view 9，kind=0）
/// - Collection：另一个专辑 / 歌手详情（view 9，kind!=0），带页签以恢复「歌曲/专辑/详情」
#[derive(Clone, Debug, PartialEq)]
enum EntityReturn {
    View(i32),
    Playlist { id: String, query: String, sort: i32 },
    Collection { id: String, tab: i32 },
}

/// 竖版桌面歌词（原版 vertical-rl）的 Skia 预排版缓存。
/// 行文本 / 译文 / 词边界 / 样式 / 缩放都参与 key；命中时每帧只更新逐词进度与滚动量。
struct VerticalDesktopCache {
    key: u64,
    model: std::rc::Rc<slint::VecModel<DesktopWordLayer>>,
    words: Vec<desktop_vertical::WordArt>,
    spans: Vec<(f32, f32)>,
    orig_h: f32,
    trans_h: f32,
    progress: Vec<f32>,
    orig_scroll: f32,
    trans_scroll: f32,
}

struct App {
    ui: AppWindow,
    /// 进入覆盖全屏前的窗口几何（#31）：退出后原样还原。
    cover_fs_geometry: std::sync::Mutex<Option<(slint::PhysicalPosition, slint::PhysicalSize)>>,
    engine: AudioEngine,
    tracks: std::sync::RwLock<Arc<Vec<Track>>>,
    data_dir: PathBuf,
    db: Arc<Db>,
    collections: std::sync::Mutex<
        std::collections::HashMap<String, (String, String, Vec<String>, slint::Image, String)>,
    >,
    covers: std::sync::Mutex<std::collections::HashMap<String, slint::Image>>,
    /// 曲库检索 / 排序 / 显示列 / 批量勾选的状态（见 LibraryState）
    lib: std::sync::Mutex<LibraryState>,
    desktop: std::sync::Mutex<Option<DesktopLyrics>>,
    /// S070：桌面歌词「歌词样式」独立小窗（原版 desktop-lyrics-settings.html）
    desktop_style: std::sync::Mutex<Option<DesktopLyricsStyle>>,
    /// 竖版桌面歌词的 Skia 预排版缓存（见 VerticalDesktopCache）。
    desktop_vertical: std::sync::Mutex<Option<VerticalDesktopCache>>,
    /// 托盘图标句柄（Win32 Shell_NotifyIcon）：悬停提示与面板定位要用。
    #[cfg(target_os = "windows")]
    tray: std::sync::Mutex<Option<Arc<tray::Tray>>>,
    /// 托盘快捷控制面板（常驻窗口，右键托盘时按图标位置弹出）。
    tray_panel: std::sync::Mutex<Option<TrayPanel>>,
    /// 面板刚显示的时间点：失焦监听有 250ms 宽限，避免刚弹出就被判成失焦。
    #[cfg(target_os = "windows")]
    tray_panel_shown: std::sync::Mutex<Option<std::time::Instant>>,
    /// 面板窗口句柄（show 后才拿得到）。
    #[cfg(target_os = "windows")]
    tray_panel_hwnd: std::sync::atomic::AtomicIsize,
    /// 面板是否真的拿到过前台（没拿到就不按失焦收起，避免被别的窗口压着时闪没）。
    #[cfg(target_os = "windows")]
    tray_panel_focused: std::sync::atomic::AtomicBool,
    /// 托盘线程投递的事件：0 无 / 1 左键唤出 / 2 右键弹面板（由 tick 消费）。
    tray_pending: Arc<std::sync::atomic::AtomicI32>,
    /// 托盘 tooltip 上次内容（变化才 NIM_MODIFY）。
    #[cfg(target_os = "windows")]
    tray_tip: std::sync::Mutex<String>,
    desktop_shown: Arc<std::sync::atomic::AtomicBool>,
    /// 桌面歌词「降低刷新率」上次实际重绘的墙钟毫秒（0 = 未启用/未画过）。
    desktop_paint_ms: std::sync::atomic::AtomicU64,
    scan_state: Arc<std::sync::Mutex<Option<(usize, usize, String)>>>,
    /// 壁纸候选导入：id → 来源文件夹路径（import/hide 按 id 取）。
    /// Arc 包装：扫描后台线程回写映射时也要用。
    wallpaper_candidates: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>>,
    reload_flag: Arc<std::sync::atomic::AtomicBool>,
    shown_track: std::sync::Mutex<Option<String>>,
    queue_snapshot: std::sync::Mutex<Option<(Vec<String>, Vec<String>, usize)>>,
    lyrics: std::sync::Mutex<Option<Lyrics>>,
    active_line: std::sync::Mutex<Option<usize>>,
    /// 原文行 → 译文行下标（译文是独立时间轴，不能按下标硬配）。
    /// 每次换歌词算一次，面板行模型与桌面歌词共用同一份结果。
    lyric_pairs: std::sync::Mutex<Vec<Option<usize>>>,
    /// 原文行 → 罗马音行下标，与 lyric_pairs 同一套时间轴口径，供「音/译」二选一。
    romaji_pairs: std::sync::Mutex<Vec<Option<usize>>>,
    /// 歌词下载候选（后台搜索线程写入；面板按 idx 取用）
    lyric_picks: Arc<std::sync::Mutex<Vec<lyrics::online::Candidate>>>,
    /// 0 空闲 / 1 搜索中 / 2 有结果 / 3 空 / 4 失败
    lyric_search_state: Arc<std::sync::atomic::AtomicI32>,
    lyric_search_note: Arc<std::sync::Mutex<String>>,
    /// 歌词重载请求：时间校准落盘、导入/下载完成后由 tick 重读（不在 UI 线程读盘）
    lyrics_reload: Arc<std::sync::atomic::AtomicBool>,
    /// 当前封面的取色结果（跟随主题重新生成场景色）。
    tones: std::sync::Mutex<Option<palette::Tones>>,
    /// 听歌页频谱的平滑包络（引擎给的是瞬时值）。
    spectrum: std::sync::Mutex<Vec<f32>>,
    /// 右键菜单上下文：打开菜单时记住的曲目 id 与所在视图的播放顺序。
    menu_ctx: std::sync::Mutex<Option<(String, Vec<String>)>>,
    /// 引擎提示条：已弹过的文案（同一文案不重复弹）。
    notice_seen: std::sync::Mutex<Option<String>>,
    /// 播放条更多菜单的 AB 起点（终点在动作里现取播放位置）
    ab_anchor: std::sync::atomic::AtomicU64,
    /// 传输键防连点：双击「下一首」时只发一次引擎命令（#37）。
    last_transport_ms: std::sync::atomic::AtomicU64,
    /// MV 页：视频索引快照（切到 MV 页时从统计库读一次）。
    /// Arc 包装：后台扫描线程也要更新它，不能持整个 App（AppWindow 非 Sync）。
    videos: Arc<std::sync::RwLock<Arc<Vec<VideoStatus>>>>,
    /// MV 卡片封面文件路径 / 分辨率缓存（后台线程填充，写完置 mv_dirty 触发重绘）。
    /// Arc 包装：后台线程只拿这两个句柄，不持整个 App（AppWindow 非 Sync）。
    /// 存 PathBuf 而非 slint::Image——Image 带 VRc（!Send），跨线程只能传路径。
    video_covers: Arc<std::sync::Mutex<std::collections::HashMap<String, PathBuf>>>,
    video_res: Arc<std::sync::Mutex<std::collections::HashMap<String, (u32, u32)>>>,
    /// MV 页搜索词 / 当前页 / 菜单目标视频。
    mv_query: std::sync::Mutex<String>,
    /// 绑定选择器的搜索词（与卡片搜索互不影响）。
    mv_bind_query: std::sync::Mutex<String>,
    /// 绑定选择器排序键：0 默认 / 1 歌名 / 2 歌手 / 3 专辑 / 4 时长。
    mv_bind_sort: std::sync::atomic::AtomicI32,
    /// 歌曲 → MV 选择器当前目标曲目（S089）。
    mv_choose_track: std::sync::Mutex<Option<String>>,
    /// 收听排行筛选：0=累计 1=本周；指标 0=次数 1=总时长。
    rank_period: std::sync::atomic::AtomicI32,
    rank_metric: std::sync::atomic::AtomicI32,
    mv_page: std::sync::atomic::AtomicUsize,
    mv_ctx: std::sync::Mutex<Option<String>>,
    mv_dirty: Arc<std::sync::atomic::AtomicBool>,
    /// MV 页后台任务的状态提示（.task-message 文案，None 即隐藏）。
    mv_status: Arc<std::sync::Mutex<Option<String>>>,
    /// 输出设备枚举缓存：设置页「输出设备」下拉点击时后台拉一次（cpal 枚举会进 COM，
    /// 不能在 UI 线程同步阻塞），写完置 output-devices-loaded 让页面刷新列表。
    /// S203：每项带接入状态（false = 驱动仍枚举但插孔空置，界面置灰且不可选）。
    output_devices: Arc<std::sync::Mutex<Vec<(String, bool)>>>,
    output_selection: Arc<PendingOutputSelection>,
    output_devices_loaded: Arc<std::sync::atomic::AtomicBool>,
    /// 视频播放：内核引擎懒启动 + 第二窗口句柄 + 会话状态。
    video_engine: std::sync::Mutex<Option<Arc<VideoEngine>>>,
    video_window: std::sync::Mutex<Option<VideoWindow>>,
    video_visible: Arc<std::sync::atomic::AtomicBool>,
    video_gen: std::sync::atomic::AtomicU64,
    video_session: std::sync::Mutex<String>,
    /// 视频占用音频输出前的音频状态（曲目 id, 是否正在播放）：
    /// 对应原版 playbackAction owner-on/off 的 resumeAudio 上下文；视频结束时恢复。
    video_audio_resume: std::sync::Mutex<Option<(String, bool)>>,
    /// 拖入/转发新音频后台扫描完成后要自动开播的曲目 id：由 UI 线程 tick 取走再走
    /// 统一播放入口（后台线程不能自己发 Play——视频会话期间必须由主线程先踢视频）。
    pending_audio_play: Arc<std::sync::Mutex<Option<String>>>,
    /// 全局快捷键投递的上传控制：0 播放开关 / 1 下一首 / -1 上一首，由 tick 消费。
    pending_transport: Arc<std::sync::Mutex<Option<i32>>>,
    /// 视频小窗上次写入的帧序号（暂停时不再重建 Image）。
    video_serial: std::sync::atomic::AtomicU64,
    /// 视频小窗上次上报的渲染尺寸（变化才发 control("surface")）。
    video_surface: std::sync::Mutex<(u32, u32)>,
    /// video.011：主窗内嵌视频页占用画面。true 时帧推主窗、小窗让位（与独立小窗互斥）。
    video_embedded: Arc<std::sync::atomic::AtomicBool>,
    /// 内嵌页轨道按钮列表的签名；变了才重建 slint 模型（33ms 定时器不能每帧重建）。
    video_tracks_key: std::sync::Mutex<String>,
    /// Ctrl+O「打开视频」多选的临时播放队列：文件不写视频库，自然播完自动播下一个。
    temp_video_queue: std::sync::Mutex<std::collections::VecDeque<PathBuf>>,
    /// 歌单右键菜单上下文（当前右键的那张歌单）。
    pl_ctx: std::sync::Mutex<Option<String>>,
    /// 当前打开的歌单详情（view 9 且 kind=0），导出与删除后回退要用。
    current_playlist: std::sync::Mutex<Option<String>>,
    /// 当前打开的专辑 / 歌手详情 id（view 9 且 kind!=0），返回历史记录来源用。
    current_collection: std::sync::Mutex<Option<String>>,
    /// 专辑 / 歌手详情返回历史（S053/S054）：只记录用户主动进入的层级，
    /// 返回时逐级弹出、重进上一页不入栈，反复点返回不会叠出重复历史。
    entity_history: std::sync::Mutex<Vec<EntityReturn>>,
    /// 音量平滑过渡目标（f32 bits）：拖动滑杆只改目标，后台线程逐步逼近发 SetVolume（S058）。
    volume_target: Arc<std::sync::atomic::AtomicU32>,
    /// 歌单详情页的搜索词与排序（原版 playlistsView 的 search / sort）：
    /// 0 歌单顺序 / 1 歌名 / 2 歌手 / 3 专辑 / 4 时长。
    playlist_query: std::sync::Mutex<String>,
    playlist_sort: std::sync::atomic::AtomicI32,
    /// 歌单封面编辑弹层当前编辑的歌单（打开后选候选歌 / 本地图保存用）
    pl_cover_ctx: std::sync::Mutex<Option<String>>,
    /// 播放队列批量编排：按 occurrence key 保存，重复曲目独立勾选，移动后仍跟随原条目。
    queue_selection: std::sync::Mutex<std::collections::HashSet<String>>,
    /// 输入弹层的语义（新建 / 重命名 / 新建并加入）。
    prompt_kind: std::sync::Mutex<PromptKind>,
    /// 确认弹层的语义（清空 / 删除）。
    confirm_kind: std::sync::Mutex<Option<ConfirmKind>>,
    /// 「添加到歌单」选中的曲目（picker 弹出前写入）。
    pick_ids: std::sync::Mutex<Vec<String>>,
    /// 补全任务（歌词 / 封面）：内核逐首跑，同一时刻只有一个任务。
    metadata: sonora_core::metadata_jobs::MetadataJobs,
    /// 选歌器状态（原版 pickTracks 的闭包）：None = 没在选。
    track_pick: std::sync::Mutex<Option<TrackPick>>,
    /// 补全任务弹层：待开始的一批 id 与类型（空 = 只是看进度 / 上次结果）。
    batch_ids: std::sync::Mutex<Vec<String>>,
    batch_kind: std::sync::Mutex<String>,
    /// 待开始的这批是否已启动（启动后「开始补全」按钮不再出现，原版 start.hidden）
    batch_started: std::sync::atomic::AtomicBool,
    /// 弹层开着时 tick 每秒轮询一次进度
    batch_open: std::sync::atomic::AtomicBool,
    /// 音乐解密任务（内核自己起子进程，逐首跑）与弹层状态。
    decrypt: std::sync::Mutex<sonora_core::decrypt::DecryptJobs>,
    decrypt_paths: std::sync::Mutex<Vec<PathBuf>>,
    decrypt_output: std::sync::Mutex<String>,
    /// false 跟随源文件所在文件夹；true 保存到指定文件夹
    decrypt_fixed: std::sync::atomic::AtomicBool,
    decrypt_auto_import: std::sync::atomic::AtomicBool,
    decrypt_failed_only: std::sync::atomic::AtomicBool,
    decrypt_page: std::sync::Mutex<usize>,
    decrypt_open: std::sync::atomic::AtomicBool,
    /// 上次同步时任务是否在跑：结束时用来判断要不要刷新曲库、补一条提示
    decrypt_active: std::sync::atomic::AtomicBool,
    /// 工具弹层轮询节流：tick 100ms，进度每 1s 拉一次
    tool_poll: std::sync::atomic::AtomicU64,
    /// toast 队列（原版 ToastQueue）：后台线程也写，所以 Arc 包 Mutex
    toasts: Arc<std::sync::Mutex<ToastState>>,
    /// 失效修复页：最近一次报告的行 + 勾选集合 + 后台任务状态。
    repair_rows: std::sync::Mutex<Vec<sonora_core::library::repair::RepairRow>>,
    repair_checked: std::sync::Mutex<std::collections::HashSet<String>>,
    repair_status: Arc<std::sync::Mutex<String>>,
    repair_cancel: Arc<std::sync::atomic::AtomicBool>,
    repair_active: Arc<std::sync::atomic::AtomicBool>,
    /// 后台修复线程的完成结果（tick 里收走）。
    repair_result: Arc<
        std::sync::Mutex<Option<sonora_core::library::repair::RepairReport>>,
    >,
    /// 后台库整理（tidy）的状态：报告 / 进度 / 取消旗标 / 是否在跑。
    tidy_report: Arc<std::sync::Mutex<Option<sonora_core::library::tidy::TidyReport>>>,
    tidy_progress: Arc<std::sync::Mutex<String>>,
    tidy_cancel: Arc<std::sync::atomic::AtomicBool>,
    tidy_active: Arc<std::sync::atomic::AtomicBool>,
    /// 设备 EQ 页的草稿：正在查看/调校的曲线与十段增益。
    /// 拖动只改草稿，点「连接并应用 / 保存方案」才落盘并下发引擎。
    eqdev: std::sync::Mutex<EqDevDraft>,
    /// 快捷键录入器的进行态：Some(动作名) = 正在等按键。录制在主窗 key 事件里收。
    shortcut_record: std::sync::Mutex<Option<String>>,
    /// 后台控制草稿（与设置页共用）：保存才落盘并即时注册 / 注销热键。
    bg_draft: std::sync::Mutex<Option<BgDraft>>,
    /// 后台设置的行内错误（动作名 + 文案：冲突 / 被其他程序占用）。
    sc_error: std::sync::Mutex<(String, String)>,
    /// 运行时生效的「关闭窗口时最小化到托盘」：保存后立即生效，不等重启。
    close_to_tray_live: std::sync::atomic::AtomicBool,
    /// 热键泵线程投递给主线程的「解锁桌面歌词」动作。
    pending_hotkey: Arc<std::sync::Mutex<Option<&'static str>>>,
    /// 已选并校验过的更新包（准备安装）。
    update_prepared: std::sync::Mutex<Option<crate::local_update::Prepared>>,
    /// 帮助页上一次的搜索词（变了才重算 FAQ 列表）。
    help_query: std::sync::Mutex<String>,
    /// 系统媒体浮层（SMTC）；绑定失败时为 None（不影响播放）。
    #[cfg(target_os = "windows")]
    media_controls: Arc<std::sync::Mutex<Option<media_controls::MediaControls>>>,
    /// 当前投送中的渲染器（暂停/继续/音量/停止要用）。
    cast_renderer: Arc<std::sync::Mutex<Option<sonora_core::dlnacast::Renderer>>>,
    /// 已挂载的 SMB 共享（drive → UNC）。
    smb_mounts: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    /// 智能歌单构建器草稿。
    smart_draft: std::sync::Mutex<SmartDraft>,
    /// 封面选择器上下文。
    cover_ctx: std::sync::Mutex<Option<CoverCtx>>,
    /// 在线搜索结果（带请求代次：旧请求不会覆盖新搜索 / 新歌曲）。
    cover_result: Arc<std::sync::Mutex<Option<(u64, Result<sonora_core::library::covers::CoverSearch, String>)>>>,
    /// 当前搜索代次（每次搜索 / 打开 / 关闭都 +1）。
    cover_search_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// 候选缩略图回填（带代次 + 原始尺寸；缩略图已缩到 360px 内）。
    cover_preview_result: Arc<std::sync::Mutex<Vec<PreviewReady>>>,
    cover_preview_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// 候选封面套用结果（带 token）。
    cover_apply_result: Arc<std::sync::Mutex<Option<(u64, i32, Result<Vec<u8>, String>)>>>,
    cover_apply_epoch: Arc<std::sync::atomic::AtomicU64>,
    cover_applying: Arc<std::sync::atomic::AtomicBool>,
    /// 大图预览解码结果（候选）。
    cover_full_result: Arc<std::sync::Mutex<Option<FullReady>>>,
    cover_full_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// 当前封面原图解码结果。
    cover_cur_result: Arc<std::sync::Mutex<Option<(u64, Result<ImageBits, ()>)>>>,
    cover_cur_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// 标签编辑器草稿（保存时一次写入）。
    tag_draft: std::sync::Mutex<Option<TagDraft>>,
    /// 片段剪取的上下文（时长 + 选区）。
    clip_ctx: std::sync::Mutex<Option<ClipState>>,
    /// 频谱分析结果 / 后台运行态 / 最近一次可导出的报告。
    spectrum_report: Arc<std::sync::Mutex<Option<Result<sonora_core::audio::lossless::SpectralReport, String>>>>,
    spectrum_active: Arc<std::sync::atomic::AtomicBool>,
    spectrum_last: std::sync::Mutex<Option<serde_json::Value>>,
    /// 分享图的状态（当前条目 + 水印开关）。
    share_ctx: std::sync::Mutex<Option<ShareSpec>>,
    /// 分享弹层「导出文本」的数据：默认文件名 + 文本内容（目前只有歌单导出填）。
    share_text: std::sync::Mutex<Option<(String, String)>>,
    /// 在线歌词下载页：目标曲目 / 候选 / 后台运行态 / 下载完成结果。
    /// 结果槽都附带「页面纪元」：每次打开下载页纪元 +1，纪元不匹配的后台结果
    /// 一律视为过期丢弃，防止 A 歌的搜索/下载结果串进 B 歌的页面（P1 修复）。
    lyric_dl_track: Arc<std::sync::Mutex<Option<Track>>>,
    lyric_dl_result: Arc<
        std::sync::Mutex<
            Option<(
                u64,
                String,
                String,
                sonora_core::lyrics::online::SearchResult,
            )>,
        >,
    >,
    lyric_dl_picks: Arc<std::sync::Mutex<Vec<sonora_core::lyrics::online::Candidate>>>,
    /// 当前下载页纪元（0 = 没有打开过页面）。
    lyric_dl_page_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// 预览下载结果（只下载并解析，不落盘）：确认保存后由 lyric_dl_save 写入。
    lyric_dl_preview: Arc<
        std::sync::Mutex<
            Option<(
                u64,
                Result<(Lyrics, sonora_core::lyrics::online::Candidate), String>,
            )>,
        >,
    >,
    /// 预览页正在展示的歌词：点「保存并使用」时写盘。
    lyric_preview_lyrics: Arc<std::sync::Mutex<Option<Lyrics>>>,
    /// 预览对应候选的版本 key / label（download:provider:id、provider）。
    lyric_preview_version: Arc<std::sync::Mutex<Option<(String, String)>>>,
    /// 保存完成结果（带纪元，由 tick 收敛：成功关窗 + toast，失败留在预览页提示）。
    lyric_dl_done: Arc<std::sync::Mutex<Option<(u64, Result<String, String>)>>>,
    /// 本次睡眠定时总时长（秒），用于 S076 剩余进度条（引擎状态只给剩余秒数）。
    sleep_total_secs: std::sync::atomic::AtomicU64,
    /// 输出设备枚举是否由更多菜单触发（tick 据此更新菜单状态而不是打开设置页下拉）。
    output_refresh_for_menu: Arc<std::sync::atomic::AtomicBool>,
    /// 资料包导出/恢复的取消旗标与运行态。
    bundle_cancel: Arc<std::sync::atomic::AtomicBool>,
    bundle_active: Arc<std::sync::atomic::AtomicBool>,
    bundle_status: Arc<std::sync::Mutex<String>>,
    bundle_done: Arc<std::sync::Mutex<Option<Result<String, String>>>>,
}

/// 智能歌单构建器草稿（原版智能歌单规则表单）。
#[derive(Clone, Debug)]
struct SmartDraft {
    /// 字段下标，见 FIELDS
    field: usize,
    /// 运算符下标，见 OPS
    op: usize,
    value: String,
    /// 排序字段下标，见 SORTS
    sort: usize,
    desc: bool,
    /// 上限下标，见 LIMITS
    limit: usize,
}

impl Default for SmartDraft {
    fn default() -> Self {
        Self {
            field: 0,
            op: 0,
            value: String::new(),
            sort: 0,
            desc: false,
            limit: 0,
        }
    }
}

impl SmartDraft {
    /// (规则键, 人读名)
    const FIELDS: [(&'static str, &'static str); 9] = [
        ("artist", "歌手"),
        ("album", "专辑"),
        ("genre", "风格"),
        ("year", "年份"),
        ("rating", "评分"),
        ("playCount", "播放次数"),
        ("format", "格式"),
        ("added", "加入时间"),
        ("title", "标题"),
    ];
    const OPS: [(&'static str, &'static str); 6] = [
        ("contains", "包含"),
        ("equals", "等于"),
        ("gt", "大于"),
        ("lt", "小于"),
        ("gte", "不小于"),
        ("inLastDays", "最近 N 天"),
    ];
    const SORTS: [(&'static str, &'static str); 8] = [
        ("title", "标题"),
        ("artist", "歌手"),
        ("album", "专辑"),
        ("added", "加入时间"),
        ("playCount", "播放次数"),
        ("rating", "评分"),
        ("year", "年份"),
        ("duration", "时长"),
    ];
    const LIMITS: [u32; 5] = [0, 25, 50, 100, 200];
    const FIELD_COUNT: usize = 9;
    const OP_COUNT: usize = 6;
    const SORT_COUNT: usize = 8;
    const LIMITS_TEXT: [&'static str; 5] = ["不限", "25 首", "50 首", "100 首", "200 首"];

    fn field_label(&self) -> &'static str {
        Self::FIELDS[self.field.min(Self::FIELD_COUNT - 1)].1
    }
    fn op_label(&self) -> &'static str {
        Self::OPS[self.op.min(Self::OP_COUNT - 1)].1
    }
    fn sort_label(&self) -> &'static str {
        Self::SORTS[self.sort.min(Self::SORT_COUNT - 1)].1
    }
    fn order_label(&self) -> &'static str {
        if self.desc {
            "降序"
        } else {
            "升序"
        }
    }
    fn limit_label(&self) -> &'static str {
        Self::LIMITS_TEXT[self.limit.min(Self::LIMITS_TEXT.len() - 1)]
    }
    fn rule(&self) -> sonora_core::models::SmartRule {
        sonora_core::models::SmartRule {
            field: Self::FIELDS[self.field.min(Self::FIELD_COUNT - 1)].0.to_string(),
            op: Self::OPS[self.op.min(Self::OP_COUNT - 1)].0.to_string(),
            value: self.value.clone(),
            limit: Self::LIMITS[self.limit.min(Self::LIMITS.len() - 1)],
            sort_by: Self::SORTS[self.sort.min(Self::SORT_COUNT - 1)].0.to_string(),
            order: (if self.desc { "desc" } else { "asc" }).to_string(),
        }
    }
}

/// S101：设置页与已打开的业务入口共用插件运行态。
fn sync_plugin_ui(ui: &AppWindow, settings: &Settings) {
    let registry = sonora_core::plugins::registry();
    let mut enable_map = settings.plugin_enable.clone();
    for plugin in &registry.plugins {
        if plugin.path.file_name().and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("sonora_plugins.dll"))
        {
            let on = settings.plugin_enable.get(&plugin.name).copied()
                .or_else(|| settings.plugin_enable.get("sonora-plugins").copied()).unwrap_or(true);
            enable_map.insert(plugin.name.clone(), on);
        }
    }
    sonora_core::plugins::set_enable_map(enable_map);
    let lyrics_ok = sonora_core::plugins::available();
    ui.set_plugins_ok(lyrics_ok);
    ui.set_panel_downloadable(lyrics_ok);
    ui.set_lyric_dialog_plugins_ok(lyrics_ok);
    ui.set_cover_plugins_ok(!sonora_core::plugins::enabled_with_capability("cover_search").is_empty());
    ui.set_collection_bio_available(!sonora_core::plugins::enabled_with_capability("artist_info").is_empty());
    ui.set_batch_plugins_notice(if lyrics_ok { "" } else { "在线来源需要启用扩展插件，本地来源仍可使用。" }.into());
    let path = std::env::current_exe().ok()
        .and_then(|exe| exe.parent().map(|p| p.join("plugins").join("sonora_plugins.dll"))).unwrap_or_default();
    let present = path.is_file();
    let loaded = registry.plugins.iter().any(|p| {
        p.path.canonicalize().ok().zip(path.canonicalize().ok()).is_some_and(|(a, b)| a == b)
    });
    ui.set_plugin_present(present);
    ui.set_plugin_enabled(present && loaded && settings.plugin_enable.get("sonora-plugins").copied().unwrap_or(true));
    ui.set_plugin_path(if present { path.display().to_string() } else {
        "程序目录 / plugins / sonora_plugins.dll 未找到".into()
    }.into());
    let errors: Vec<String> = registry.failed.iter().map(|p| format!("{}：{}", p.path, p.error)).collect();
    ui.set_diagnostic_text(if errors.is_empty() {
        format!("已加载 {} 个插件；本次扫描没有加载失败的插件。", registry.plugins.len())
    } else { errors.join("；") }.into());
}

/// 封面候选预览/套用共用的本地缓存：同一 URL 下载一次，预览与套用都读这份。
fn cover_preview_cache_path(data_dir: &Path, url: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    data_dir
        .join("covers")
        .join("previews")
        .join(format!("{:016x}.img", hasher.finish()))
}

/// 读取/下载候选封面原图字节（优先本地缓存），供预览解码与套用共用。
fn cover_candidate_bytes(data_dir: &Path, url: &str) -> Result<Vec<u8>, String> {
    let cache = cover_preview_cache_path(data_dir, url);
    if let Ok(bytes) = std::fs::read(&cache) {
        if !bytes.is_empty() {
            return Ok(bytes);
        }
    }
    let bytes = library::covers::download(url)?;
    if let Some(dir) = cache.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&cache, &bytes);
    Ok(bytes)
}

/// 把图片字节解码并缩到长边不超过 `max`（原尺寸一并返回）。
/// 失败返回 None（预览行显示「加载失败 · 重试」）。
fn cover_decode_capped(bytes: &[u8], max: u32) -> Option<(u32, u32, u32, u32, Vec<u8>)> {
    let decoded = image::load_from_memory(bytes).ok()?;
    let (ow, oh) = (decoded.width(), decoded.height());
    if ow == 0 || oh == 0 || (ow as u64) * (oh as u64) > 120_000_000 {
        return None;
    }
    let small = if ow > max || oh > max {
        decoded.thumbnail(max, max)
    } else {
        decoded
    };
    let rgba = small.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    Some((ow, oh, w, h, rgba.into_raw()))
}

fn image_from_bits(bits: &ImageBits) -> slint::Image {
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &bits.pixels, bits.w, bits.h,
    );
    slint::Image::from_rgba8(buffer)
}

/// 候选来源显示名（插件可能返回 "Apple" / "apple" / "网易云音乐" 等写法）。
fn provider_label(raw: &str) -> String {
    let p = raw.trim();
    if p.is_empty() {
        return "未知来源".into();
    }
    let lower = p.to_ascii_lowercase();
    if lower.starts_with("apple") {
        "Apple Music".into()
    } else if p.contains("网易") || lower.starts_with("netease") {
        "网易云音乐".into()
    } else {
        p.to_string()
    }
}

fn dims_label(w: u32, h: u32) -> String {
    if w > 0 && h > 0 {
        format!("{w} × {h}")
    } else {
        String::new()
    }
}

/// 后台来源列表：由后台实际可用的封面插件能力决定。
fn cover_sources() -> (Vec<&'static str>, Vec<&'static str>) {
    if sonora_core::plugins::enabled_with_capability("cover_search").is_empty() {
        (vec!["全部来源"], vec!["all"])
    } else {
        (
            vec!["全部来源", "Apple Music", "网易云音乐"],
            vec!["all", "apple", "netease"],
        )
    }
}

/// 插件返回的原始错误是否像网络问题（主界面只显示「网络连接失败」，原文收进详情）。
fn looks_like_network_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    [
        "network", "connect", "dns", "timeout", "timed out", "offline", "socket", "tls",
        "ssl", "网络", "连接失败", "超时",
    ]
    .iter()
    .any(|key| lower.contains(key))
}

#[derive(Clone)]
struct ImageBits {
    w: u32,
    h: u32,
    pixels: Vec<u8>,
}

/// 候选缩略图回填（带代次与原始尺寸；缩略图已缩到 360px 内）。
struct PreviewReady {
    epoch: u64,
    index: i32,
    ok: bool,
    orig_w: u32,
    orig_h: u32,
    thumb: Option<ImageBits>,
}

/// 大图预览解码结果（index = -1 表示当前封面）。
struct FullReady {
    epoch: u64,
    index: i32,
    result: Result<ImageBits, ()>,
}

/// 每个候选的预览状态：0 未就绪 / 1 已就绪 / 2 失败。
#[derive(Clone)]
struct PreviewSlot {
    state: u8,
    w: u32,
    h: u32,
    thumb: Option<ImageBits>,
}

/// 本地图片选择结果（未点「使用封面」前不改动任何封面）。
#[derive(Clone)]
struct LocalPick {
    name: String,
    bytes: Vec<u8>,
    w: u32,
    h: u32,
    preview: ImageBits,
    full: ImageBits,
}

/// 封面选择器上下文。
#[derive(Clone)]
struct CoverCtx {
    id: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    has_cover: bool,
    current_path: Option<PathBuf>,
    current_dims: String,
    candidates: Vec<sonora_core::library::covers::CoverCandidate>,
    /// 网格显示顺序（候选下标）；按分辨率排序时按原图尺寸重排。
    order: Vec<usize>,
    sort: String,
    previews: Vec<PreviewSlot>,
    selected: Option<usize>,
    local_selected: bool,
    local: Option<LocalPick>,
    current_full: Option<ImageBits>,
}

/// 后台控制草稿（与设置页「后台与快捷键」共用同一份编辑副本）。
#[derive(Clone)]
struct BgDraft {
    close_to_tray: bool,
    shortcuts: bool,
    toggle: String,
    next: String,
    previous: String,
    show: String,
    lyrics: String,
}

impl BgDraft {
    fn from_settings(s: &Settings) -> Self {
        let g = &s.global_shortcuts;
        Self {
            close_to_tray: s.close_to_tray,
            shortcuts: g.enabled,
            toggle: g.toggle.clone(),
            next: g.next.clone(),
            previous: g.previous.clone(),
            show: g.show.clone(),
            lyrics: g.lyrics.clone(),
        }
    }
    fn to_shortcuts(&self) -> sonora_core::state::GlobalShortcuts {
        sonora_core::state::GlobalShortcuts {
            enabled: self.shortcuts,
            toggle: self.toggle.clone(),
            next: self.next.clone(),
            previous: self.previous.clone(),
            show: self.show.clone(),
            lyrics: self.lyrics.clone(),
        }
    }
}

/// 标签编辑器草稿（原版 tag 编辑器的表单值）。
#[derive(Clone, Debug)]
struct TagDraft {
    id: String,
    path: String,
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    genre: String,
    year: String,
    /// S128：作曲 / 曲目号 / 碟号 / 歌词（LRC 粘贴）
    composer: String,
    track_no: String,
    disc_no: String,
    lyrics: String,
    /// 打开时的原歌词；保存时对比决定是否写入（未动过就不碰歌词）
    lyrics_original: Option<String>,
}

/// 片段剪取上下文。
#[derive(Clone, Debug)]
struct ClipState {
    id: String,
    path: String,
    duration_ms: u64,
    start_ms: u64,
    end_ms: u64,
}

/// 设备 EQ 页的草稿状态（原版 eq-device-editor 的未保存改动）。
#[derive(Clone, Debug)]
struct EqDevDraft {
    /// 正在查看的曲线 id（None = 自定义草稿，不对应任何已存曲线）
    profile_id: Option<String>,
    /// 草稿十段增益
    gains: [f64; 10],
    /// 曲线名称（保存方案时用）
    name: String,
    /// 设备类型（0 真无线 / 1 头戴 / 2 音箱 / 3 解码耳放）
    kind: i32,
    /// 匹配关键词（已按逗号拆好）
    match_names: Vec<String>,
    /// 舞台标题（人读）
    title: String,
}

impl EqDevDraft {
    fn from_profile(profile: &sonora_core::eq_profiles::EqProfile) -> Self {
        Self {
            profile_id: Some(profile.id.clone()),
            gains: profile.gains,
            name: profile.name.clone(),
            kind: device_kind_index(profile.device_kind),
            match_names: profile.match_names.clone(),
            title: profile.name.clone(),
        }
    }

    /// 从当前设置构造「自定义」草稿（没有选中曲线时）。
    fn custom(settings: &Settings) -> Self {
        let device = settings.output_device.clone().unwrap_or_default();
        Self {
            profile_id: None,
            gains: settings.eq,
            name: if device.trim().is_empty() {
                "我的设备曲线".into()
            } else {
                device.clone()
            },
            kind: match sonora_core::eq_profiles::infer_device_kind(&device) {
                sonora_core::eq_profiles::DeviceKind::Earbuds => 0,
                sonora_core::eq_profiles::DeviceKind::Headphones => 1,
                sonora_core::eq_profiles::DeviceKind::Speaker => 2,
                sonora_core::eq_profiles::DeviceKind::Dac => 3,
            },
            match_names: Vec::new(),
            title: "未选择设备".into(),
        }
    }
}

/// DeviceKind → 页面里的类型下标（0 真无线 / 1 头戴 / 2 音箱 / 3 解码耳放）。
fn device_kind_index(kind: Option<sonora_core::eq_profiles::DeviceKind>) -> i32 {
    match kind {
        Some(sonora_core::eq_profiles::DeviceKind::Earbuds) => 0,
        Some(sonora_core::eq_profiles::DeviceKind::Speaker) => 2,
        Some(sonora_core::eq_profiles::DeviceKind::Dac) => 3,
        _ => 1,
    }
}

/// 类型下标 → DeviceKind。
fn device_kind_of(index: i32) -> sonora_core::eq_profiles::DeviceKind {
    use sonora_core::eq_profiles::DeviceKind;
    match index {
        0 => DeviceKind::Earbuds,
        2 => DeviceKind::Speaker,
        3 => DeviceKind::Dac,
        _ => DeviceKind::Headphones,
    }
}

const DEVICE_KIND_LABELS: [&str; 4] = ["真无线耳机", "头戴耳机", "音箱", "解码 / 耳放"];

/// 选歌器的目标（原版 pickTracks 的 excluded + onAdd）。
#[derive(Clone)]
enum PickTarget {
    /// 「批量添加收藏」：已收藏的不出现，提交后加入我喜欢
    AddFavorites,
    /// 「歌单添加歌曲」：已在歌单里的不出现，提交后加入指定歌单
    AddToPlaylist(String),
}

/// 选歌器的闭包状态：勾选按 id 记，跨搜索保留。
#[derive(Clone)]
struct TrackPick {
    target: PickTarget,
    selected: Vec<String>,
    query: String,
    sort: SortKey,
}

/// 选歌器排序下拉的五个键（原版 SORTS：歌名/专辑/时长/音质/评分）。
const PICK_SORTS: [SortKey; 5] = [
    SortKey::Title,
    SortKey::Album,
    SortKey::Duration,
    SortKey::Quality,
    SortKey::Rating,
];
const PICK_SORT_LABELS: [&str; 5] = ["歌名", "专辑", "时长", "音质", "评分"];

/// 原版 displayPath：去掉 Windows 扩展路径前缀（\\?\ 与 \\?\UNC\）。
fn display_path(path: impl AsRef<Path>) -> String {
    let path = path.as_ref().to_string_lossy();
    if let Some(rest) = path.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{}", rest)
    } else if let Some(rest) = path.strip_prefix("\\\\?\\") {
        rest.to_string()
    } else {
        path.into_owned()
    }
}

// ---------- toast 队列（原版 toast-model.js 的 ToastQueue） ----------
const TOAST_VISIBLE_LIMIT: usize = 4;
const TOAST_RETAIN_LIMIT: usize = 20;
const TOAST_DWELL_INFO: Duration = Duration::from_millis(3200);
const TOAST_DWELL_ERROR: Duration = Duration::from_millis(8000);

struct ToastEntry {
    seq: u64,
    kind: &'static str,
    text: String,
    count: u32,
    at: std::time::Instant,
}

#[derive(Default)]
struct ToastState {
    seq: u64,
    entries: Vec<ToastEntry>,
    archive: Vec<ToastEntry>,
    last_key: String,
}

/// 分组文本前缀（原版 toastPrefix）：取第一个分隔符之前的部分，太短退回全文前 24 字。
fn toast_prefix(text: &str) -> String {
    let clean = text.trim();
    if clean.is_empty() {
        return String::new();
    }
    let cut = clean
        .find(['：', ':', '，', ',', '。', '；', ';', '（', '(', '—', '–', '-']);
    let head = match cut {
        Some(index) if index > 0 => clean[..index].trim(),
        _ => clean,
    };
    let head = if head.chars().count() >= 2 { head } else { clean };
    head.chars().take(24).collect()
}

impl ToastState {
    /// 同 kind + 同前缀合并为一条（×N）；错误与提示即使文案相同也不合并。
    fn push(&mut self, kind: &'static str, text: &str) {
        let key = (kind, toast_prefix(text));
        if let Some(live) = self
            .entries
            .iter_mut()
            .find(|entry| entry.kind == key.0 && toast_prefix(&entry.text) == key.1)
        {
            live.count += 1;
            live.text = text.to_string();
            live.at = std::time::Instant::now();
            return;
        }
        self.seq += 1;
        self.entries.push(ToastEntry {
            seq: self.seq,
            kind,
            text: text.to_string(),
            count: 1,
            at: std::time::Instant::now(),
        });
        // 活动区超过可见上限时清掉最老的（折叠过的历史会兜底保留一部分）
        while self.entries.len() > TOAST_RETAIN_LIMIT {
            self.entries.remove(0);
        }
    }

    /// 手动清掉一条（×按钮）：移入历史，backlog 里还能看到。
    fn dismiss(&mut self, seq: u64) {
        if let Some(index) = self.entries.iter().position(|entry| entry.seq == seq) {
            let entry = self.entries.remove(index);
            self.archive.push(entry);
            while self.entries.len() + self.archive.len() > TOAST_RETAIN_LIMIT {
                if !self.archive.is_empty() {
                    self.archive.remove(0);
                } else {
                    self.entries.remove(0);
                }
            }
        }
    }

    /// 到期扫描：info 3.2s / error 8s，过期移入历史。
    fn expire(&mut self) {
        let mut expired = Vec::new();
        self.entries.retain(|entry| {
            let dwell = if entry.kind == "error" {
                TOAST_DWELL_ERROR
            } else {
                TOAST_DWELL_INFO
            };
            if entry.at.elapsed() >= dwell {
                expired.push(ToastEntry {
                    seq: entry.seq,
                    kind: entry.kind,
                    text: entry.text.clone(),
                    count: entry.count,
                    at: entry.at,
                });
                false
            } else {
                true
            }
        });
        if !expired.is_empty() {
            self.archive.extend(expired);
            while self.entries.len() + self.archive.len() > TOAST_RETAIN_LIMIT {
                self.archive.remove(0);
            }
        }
    }
}

/// 曲库列表的界面状态：三个分类（音乐库 / 我喜欢 / 最近播放）各自记住搜索词与排序
/// （原版 collectionStates / collectionSorts），可选列与批量勾选全局一份。
/// App 的方法都只拿 &self，所以整体放进锁里。
#[derive(Default)]
struct LibraryState {
    query: [String; 3],
    sort: [SortKey; 3],
    columns: Vec<Column>,
    bulk: bool,
    selection: Selection,
}

/// 输入弹层提交后要做什么。
#[derive(Clone)]
enum PromptKind {
    NewPlaylist,
    Rename(String),
    /// 新建歌单后把 pick_ids 里的曲目加进去
    NewPlaylistAndAdd,
    /// 编辑歌手简介（歌手页「详情」页签）
    EditArtistBio(String),
    /// S229：保存 EQ 预设（名称 + 设备类型）
    EqPreset,
}

/// 读回曲库的排序 / 可选列偏好（原版存 localStorage 的 sonora.library-sorts 与
/// sonora.columns，这里落在 app_settings 的两个键里）。读不到或键不合法就用默认值。
fn load_library_state(db: &Db) -> LibraryState {
    let raw = db
        .get_setting("app_settings")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s.as_str()).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let mut state = LibraryState::default();
    if let Some(sorts) = raw.get("library_sorts").and_then(|v| v.as_object()) {
        for collection in [Collection::All, Collection::Favorites, Collection::Recent] {
            if let Some(sort) = sorts
                .get(collection.storage_key())
                .and_then(|v| v.as_str())
                .and_then(SortKey::from_key)
            {
                state.sort[collection.index()] = sort;
            }
        }
    }
    if let Some(columns) = raw.get("library_columns").and_then(|v| v.as_array()) {
        state.columns = columns
            .iter()
            .filter_map(|v| v.as_str())
            .filter_map(Column::from_key)
            .collect();
    }
    state
}

/// 确认弹层接受后要做什么。
enum ConfirmKind {
    Clear(String),
    Delete(String),
    /// 批量 / 右键「从音乐库移除」：移除这些曲目（文件保留）
    RemoveTracks(Vec<String>),
    /// 替换 MV 绑定：曲目已绑到别的 MV，确认后改绑到 (track_id, video_id)。
    MvBind(String, String),
}

/// 十六进制颜色 → slint::Color（无效值退回白色）。
fn hex_color(value: &str) -> slint::Color {
    let trimmed = value.trim().trim_start_matches('#');
    let parse = |range: std::ops::Range<usize>| {
        u8::from_str_radix(trimmed.get(range).unwrap_or("00"), 16).unwrap_or(0)
    };
    if trimmed.len() == 6 {
        slint::Color::from_rgb_u8(parse(0..2), parse(2..4), parse(4..6))
    } else {
        slint::Color::from_rgb_u8(255, 255, 255)
    }
}

/// 重启桌面歌词窗的样式属性（原版 desktop-lyrics-style.js applyLyricStyle）。
/// 按 DesktopLyricsSettings::size_for() 把桌面歌词窗尺寸同步到字号/双语/横竖版。
/// 双语种由 lyric_mode != "original" 决定（与推给窗口的 show_translation 一致）。
fn sync_desktop_size(window: &DesktopLyrics, style: &sonora_core::state::DesktopLyricsSettings, db: &Db) {
    let bilingual = Settings::load(db).lyric_mode != "original";
    let (w, h) = style.size_for(bilingual);
    let scale = window.window().scale_factor().max(0.5) as f32;
    let current = window.window().size();
    let same = (current.width as f32 / scale - w as f32).abs() < 0.75
        && (current.height as f32 / scale - h as f32).abs() < 0.75;
    if !same {
        window.window().set_size(slint::LogicalSize::new(w as f32, h as f32));
    }
}

fn apply_desktop_style(
    window: &DesktopLyrics,
    style: &sonora_core::state::DesktopLyricsSettings,
    db: &Db,
) {
    window.set_sung_gradient(style.color_mode != "solid");
    window.set_sung_0(hex_color(&style.sung_colors[0]));
    window.set_sung_1(hex_color(&style.sung_colors[1]));
    window.set_sung_2(hex_color(&style.sung_colors[2]));
    window.set_gradient_angle(style.gradient_angle as i32);
    window.set_unsung(hex_color(&style.unsung_color));
    window.set_translation_color(hex_color(&style.translation_color));
    window.set_translation_follow(style.translation_follow);
    window.set_outline_color(hex_color(&style.outline_color));
    window.set_outline_width(style.outline_width as f32);
    window.set_text_shadow(style.shadow);
    window.set_lyric_size(if style.layout == "vertical" {
        style.vertical_font_size as f32
    } else {
        style.font_size as f32
    });
    window.set_layout_mode(if style.layout == "vertical" { 1 } else { 0 });
    window.set_locked(style.locked);
    window.set_click_through(style.click_through);
    // 工具条配色/双语按钮跟着全局设置走（原版 paintSettings）。
    let settings = Settings::load(db);
    window.set_theme_dark(settings.theme != "light");
    window.set_bilingual(settings.lyric_mode != "original");
}

/// 任意 Slint 窗口的 HWND（窗口 show 之后才存在）。
#[cfg(windows)]
fn window_hwnd(window: &slint::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    let inner = window.with_winit_window(|w| {
        let handle = w.window_handle().ok()?;
        match handle.as_raw() {
            RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
            _ => None,
        }
    });
    inner.flatten()
}

/// 桌面歌词窗口的 HWND。
#[cfg(windows)]
fn desktop_hwnd(window: &DesktopLyrics) -> Option<isize> {
    window_hwnd(&window.window())
}

/// S121-fix：自绘标题栏拖动。直接 ReleaseCapture + SendMessage(WM_NCLBUTTONDOWN,
/// HTCAPTION) 进系统移动循环，绕开 winit 的 drag_window——其内部 `dragging` 标志
/// 只在 WM_EXITSIZEMOVE 清除，一旦在鼠标已松开时被调用（系统贴靠打断模态循环后
/// Slint 的按下状态残留触发）就永久卡死，之后所有拖拽请求全部空转（tao#1470 同款）。
#[cfg(windows)]
fn start_native_window_move(ui: &AppWindow) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, VK_LBUTTON,
    };
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, HTCAPTION, PostMessageW, SendMessageW, WM_LBUTTONUP, WM_NCLBUTTONDOWN,
    };
    let Some(raw) = window_hwnd(&ui.window()) else { return };
    unsafe {
        // 只在左键确实按下（返回值高位为 1）时才发起：防「按下状态残留 →
        // 按钮已松开仍触发」的源头。
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 {
            return;
        }
        let mut pt = Default::default();
        let _ = GetCursorPos(&mut pt);
        // MAKELPARAM：坐标按 16 位回绕打包（负坐标安全）
        let lparam =
            LPARAM((((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32)) as isize);
        let _ = ReleaseCapture();
        SendMessageW(
            HWND(raw as *mut core::ffi::c_void),
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(lparam),
        );
        // 系统移动循环会消费真实的左键抬起，Slint 收不到 PointerEvent.up，
        // 导致 TouchArea 继续保持按下状态，后续全窗点击看起来都在拖动。
        // 系统循环返回后补投递 client mouse-up，让 winit/Slint 清除该状态。
        let hwnd = HWND(raw as *mut core::ffi::c_void);
        let _ = ScreenToClient(hwnd, &mut pt);
        let release_lparam =
            LPARAM((((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32)) as isize);
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), release_lparam);
    }
}

/// 桌面歌词点击穿透：整窗忽略鼠标（WS_EX_TRANSPARENT），但指针落在顶部工具条
/// 区域时临时恢复交互——原版 Rust 侧 desktop-lyrics-wake 的同一套语义。
#[cfg(windows)]
fn apply_desktop_click_through(window: &DesktopLyrics, on: bool) {
    let Some(hwnd) = desktop_hwnd(window) else { return };
    native_win::set_click_through(hwnd, on);
    if on {
        native_win::start_lyrics_wake(hwnd);
    }
}

/// 预设配色（原版 desktop-lyrics-style.js lyricPalettes）。
const LYRIC_PALETTES: [(&str, [&str; 3]); 5] = [
    ("晴空粉紫", ["#69E4FF", "#BBA6FF", "#FFB4D5"]),
    ("薄荷青蓝", ["#7FFFCB", "#5EDFFF", "#8EA8FF"]),
    ("落日暖橙", ["#FFE59A", "#FFB17A", "#FF8DA8"]),
    ("莓果霓虹", ["#FF99CB", "#D4A0FF", "#99BFFF"]),
    ("经典金黄", ["#FFF9B0", "#FFE06D", "#FFBD55"]),
];

/// 循环换色用的一组候选（已唱 / 未唱 / 译文 / 描边），点色块轮换。
const COLOR_CYCLE: [&str; 8] = [
    "#69E4FF", "#BBA6FF", "#FFB4D5", "#7FFFCB", "#FFE59A", "#FFFFFF", "#14131B", "#E5E5EE",
];

/// 渐变方向循环（度 → 人读）。
fn gradient_label(angle: u32) -> &'static str {
    match angle {
        90 => "从左到右",
        180 => "从上到下",
        135 => "斜向混合",
        270 => "从右到左",
        0 => "从下到上",
        _ => "从左到右",
    }
}


    /// 把文件关联状态推到设置页（状态行 + 旧版残留说明 + 视频默认应用一行）。
fn push_integration_status(app: &App) {
    #[cfg(target_os = "windows")]
    {
        let status = integration::status();
        app.ui.set_assoc_status(status.summary().into());
        app.ui.set_assoc_note(status.legacy_note().into());
        // #10：残留项数一并下发，清零后「清理旧版残留」按钮自动撤掉。
        app.ui.set_assoc_legacy(status.legacy.len() as i32);
        app.ui.set_video_assoc_ok(status.video);
        app.ui.set_video_assoc(
            (if status.video {
                "已注册为视频播放器"
            } else {
                "未注册为视频播放器"
            })
            .into(),
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
    }
}

/// 把更新环境状态推到设置页（便携 / 当前版本）。
fn push_update_status(app: &App) {
    let portable = local_update::portable_target().is_ok();
    app.ui.set_update_portable(portable);
    let version = env!("CARGO_PKG_VERSION");
    app.ui.set_update_status(
        (if portable {
            format!("当前版本 {version} · 绿色便携版。选 .sonora-update.zip 更新包即可原地更新。")
        } else {
            format!("当前版本 {version} · 不在便携目录，无法原地更新。")
        })
        .into(),
    );
}

/// 监控目录键：统一小写、正斜杠、去尾分隔符（原版 folder-scope.js folderKey）。
fn folder_key(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// 被外层目录「完全包含」的内层目录（原版 containedFolders）：内层在路径上位于外层之下，
/// 且内层所有曲目都在外层里。返回 (内层, 外层, 曲目数)。
fn contained_folders(folders: &[String], tracks: &[Track]) -> Vec<(String, String, usize)> {
    let mut hints = Vec::new();
    for inner in folders {
        let inner_key = folder_key(inner);
        if inner_key.is_empty() {
            continue;
        }
        let prefix = format!("{inner_key}/");
        let inner_ids: std::collections::HashSet<&str> = tracks
            .iter()
            .filter(|t| folder_key(&t.path).starts_with(&prefix))
            .map(|t| t.id.as_str())
            .collect();
        if inner_ids.is_empty() {
            continue;
        }
        for outer in folders {
            let outer_key = folder_key(outer);
            if outer_key == inner_key || !inner_key.starts_with(&format!("{outer_key}/")) {
                continue;
            }
            let outer_prefix = format!("{outer_key}/");
            let covered = inner_ids
                .iter()
                .all(|id| tracks.iter().any(|t| t.id == *id && folder_key(&t.path).starts_with(&outer_prefix)));
            if covered {
                hints.push((inner.clone(), outer.clone(), inner_ids.len()));
                break;
            }
        }
    }
    hints
}

/// 把嵌套提示推到设置页（有则显示，无则隐藏）。
fn push_nested_hint(app: &App) {
    let folders = Settings::load(&app.db).music_folders;
    let tracks = app.tracks();
    let hints = contained_folders(&folders, &tracks);
    app.ui.set_nested_folders_show(!hints.is_empty());
    if let Some((inner, outer, count)) = hints.first() {
        let name = |path: &str| {
            std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string())
        };
        let extra = if hints.len() > 1 {
            format!("（另有 {} 个）", hints.len() - 1)
        } else {
            String::new()
        };
        app.ui.set_nested_folders_hint(
            format!(
                "「{}」被「{}」完全包含：它下面 {count} 首曲目都在外层目录里，继续监控只是重复扫描，建议移除内层。{extra}",
                name(&inner),
                name(&outer)
            )
            .into(),
        );
    }
}

/// 一次按键 → "Ctrl+Alt+K" 组合键文本（原版 shortcut-capture.js shortcutFromEvent）。
/// 只接受字母 / 数字 / 方向键 / 空格 / Home / End / F1–F24；Esc 或无效键返回 None。
fn shortcut_from_key(text: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> Option<String> {
    let key = match text {
        " " => "Space".to_string(),
        "\u{F700}" => "Up".to_string(),
        "\u{F701}" => "Down".to_string(),
        "\u{F702}" => "Left".to_string(),
        "\u{F703}" => "Right".to_string(),
        "\u{F729}" => "Home".to_string(),
        "\u{F72B}" => "End".to_string(),
        t => {
            let mut chars = t.chars();
            let only = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            let code = only as u32;
            // F1–F24：U+F704 起连续（key_codes.rs）
            if (0xF704..0xF704 + 24).contains(&code) {
                format!("F{}", code - 0xF704 + 1)
            } else if only.is_ascii_alphanumeric() {
                only.to_ascii_uppercase().to_string()
            } else {
                return None;
            }
        }
    };
    let mut parts: Vec<&str> = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if meta {
        parts.push("Win");
    }
    parts.push(&key);
    Some(parts.join("+"))
}

// ── 封面选择器（补全 / 更换封面：本地图片 + 在线搜索 + 大图预览）─────────

impl App {
    /// 把当前上下文的网格顺序 / 选中态同步到界面模型。
    fn push_cover_model(&self) {
        let (rows, sel_row, sel_dims) = {
            let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = guard.as_ref() else { return };
            let rows: Vec<CoverGridItem> = ctx
                .order
                .iter()
                .filter_map(|&idx| {
                    let c = ctx.candidates.get(idx)?;
                    let slot = ctx.previews.get(idx);
                    let (preview, failed, dims) = match slot {
                        Some(s) if s.state == 1 => (
                            s.thumb.as_ref().map(image_from_bits).unwrap_or_default(),
                            false,
                            dims_label(s.w, s.h),
                        ),
                        Some(s) if s.state == 2 => (slint::Image::default(), true, String::new()),
                        _ => (slint::Image::default(), false, String::new()),
                    };
                    Some(CoverGridItem {
                        index: idx as i32,
                        title: if c.title.trim().is_empty() {
                            "未知标题".to_string()
                        } else {
                            c.title.clone()
                        }
                        .into(),
                        artist: if c.artist.trim().is_empty() {
                            "未知歌手".to_string()
                        } else {
                            c.artist.clone()
                        }
                        .into(),
                        provider: provider_label(&c.provider).into(),
                        dims: dims.into(),
                        preview,
                        preview_failed: failed,
                    })
                })
                .collect();
            let sel_row = ctx
                .selected
                .and_then(|idx| ctx.order.iter().position(|&o| o == idx))
                .map(|p| p as i32)
                .unwrap_or(-1);
            let sel_dims = ctx
                .selected
                .and_then(|idx| ctx.previews.get(idx))
                .filter(|s| s.state == 1)
                .map(|s| dims_label(s.w, s.h))
                .unwrap_or_default();
            (rows, sel_row, sel_dims)
        };
        self.ui.set_cover_candidates(ModelRc::new(VecModel::from(rows)));
        self.ui.set_cover_selected_row(sel_row);
        self.ui.set_cover_selected_dims(sel_dims.into());
    }

    /// 按当前排序方式重排网格顺序（default = 核心排序；resolution = 原图分辨率降序，未知排后）。
    fn cover_reorder(ctx: &mut CoverCtx) {
        let n = ctx.candidates.len();
        let mut order: Vec<usize> = (0..n).collect();
        if ctx.sort == "resolution" {
            order.sort_by(|&a, &b| {
                let da = ctx
                    .previews
                    .get(a)
                    .map(|s| s.w as u64 * s.h as u64)
                    .unwrap_or(0);
                let db = ctx
                    .previews
                    .get(b)
                    .map(|s| s.w as u64 * s.h as u64)
                    .unwrap_or(0);
                db.cmp(&da).then(a.cmp(&b))
            });
        }
        ctx.order = order;
    }

    fn update_cover_selected_dims(&self) {
        let dims = {
            let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|ctx| {
                    ctx.selected
                        .and_then(|idx| ctx.previews.get(idx))
                        .filter(|s| s.state == 1)
                        .map(|s| dims_label(s.w, s.h))
                })
                .unwrap_or_default()
        };
        self.ui.set_cover_selected_dims(dims.into());
    }

    /// 让所有在途的搜索 / 预览 / 套用失效。
    fn cover_cancel_inflight(&self) {
        self.cover_search_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_preview_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_full_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_cur_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_apply_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_applying
            .store(false, std::sync::atomic::Ordering::Relaxed);
        *self.cover_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.cover_apply_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.cover_full_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.cover_cur_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.cover_preview_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// 打开封面选择器：标题按有无封面给「补全封面 / 更换封面」。
    fn open_cover_editor(&self) {
        let Some(track) = self.menu_track().or_else(|| self.now_track()) else {
            self.notify("请先选中一首歌曲");
            return;
        };
        let has_cover = library::covers::has_cover(&track);
        let current_path = track
            .cover_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        let current_dims = current_path
            .as_ref()
            .and_then(|path| image::image_dimensions(path).ok())
            .map(|(w, h)| dims_label(w, h))
            .unwrap_or_default();
        let plugins_ok = !sonora_core::plugins::enabled_with_capability("cover_search").is_empty();
        let (labels, ids) = cover_sources();

        self.cover_cancel_inflight();
        *self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(CoverCtx {
            id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration_ms: track.duration_ms,
            has_cover,
            current_path,
            current_dims: current_dims.clone(),
            candidates: Vec::new(),
            order: Vec::new(),
            sort: "default".into(),
            previews: Vec::new(),
            selected: None,
            local_selected: false,
            local: None,
            current_full: None,
        });

        let reset = self.ui.get_cover_reset_seq().wrapping_add(1);
        self.ui.set_cover_reset_seq(reset);
        self.ui.set_cover_heading(
            if has_cover { "更换封面" } else { "补全封面" }.into(),
        );
        self.ui.set_cover_song_title(track.title.clone().into());
        self.ui.set_cover_artist_name(
            if track.artist.trim().is_empty() {
                "未知歌手".to_string()
            } else {
                track.artist.clone()
            }
            .into(),
        );
        self.ui.set_cover_has_cover(has_cover);
        self.ui.set_cover_current_dims(current_dims.into());
        self.ui
            .set_cover_current_image(self.cover_display_for(track.cover_path.as_deref(), 88));
        self.ui.set_cover_query_title(track.title.clone().into());
        self.ui.set_cover_query_artist(track.artist.clone().into());
        self.ui.set_cover_source_labels(ModelRc::new(VecModel::from(
            labels
                .iter()
                .map(|s| slint::SharedString::from(*s))
                .collect::<Vec<_>>(),
        )));
        self.ui.set_cover_source_ids(ModelRc::new(VecModel::from(
            ids.iter()
                .map(|s| slint::SharedString::from(*s))
                .collect::<Vec<_>>(),
        )));
        self.ui.set_cover_source_index(0);
        self.ui.set_cover_candidates(ModelRc::new(VecModel::from(
            Vec::<CoverGridItem>::new(),
        )));
        self.ui.set_cover_searching(false);
        self.ui.set_cover_applying(false);
        self.ui.set_cover_plugins_ok(plugins_ok);
        self.ui.set_cover_selected_row(-1);
        self.ui.set_cover_local_selected(false);
        self.ui.set_cover_selected_dims("".into());
        self.ui.set_cover_local_preview(slint::Image::default());
        self.ui.set_cover_local_full(slint::Image::default());
        self.ui.set_cover_local_dims("".into());
        self.ui.set_cover_local_name("".into());
        self.ui.set_cover_preview_image(slint::Image::default());
        self.ui.set_cover_current_full(slint::Image::default());
        self.ui.set_cover_current_failed(false);
        self.ui.set_cover_preview_loading(false);
        self.ui.set_cover_preview_failed(false);
        self.ui.set_cover_status("搜索在线封面，或选择本地图片".into());
        self.ui.set_cover_status_detail("".into());
        self.ui.set_cover_empty_hint(false);
        self.ui.set_cover_open(true);
    }

    /// 关闭封面选择器：丢弃上下文并让在途结果全部过期（防止旧结果串到下次打开）。
    fn close_cover_editor(&self) {
        self.cover_cancel_inflight();
        *self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.ui.set_cover_open(false);
        self.ui.set_cover_candidates(ModelRc::new(VecModel::from(
            Vec::<CoverGridItem>::new(),
        )));
        self.ui.set_cover_searching(false);
        self.ui.set_cover_applying(false);
        self.ui.set_cover_preview_image(slint::Image::default());
        self.ui.set_cover_current_full(slint::Image::default());
        self.ui.set_cover_current_failed(false);
        self.ui.set_cover_local_preview(slint::Image::default());
        self.ui.set_cover_local_full(slint::Image::default());
        self.ui.set_cover_local_dims("".into());
        self.ui.set_cover_local_name("".into());
        self.ui.set_cover_preview_loading(false);
        self.ui.set_cover_preview_failed(false);
        self.ui.set_cover_selected_row(-1);
        self.ui.set_cover_local_selected(false);
        self.ui.set_cover_selected_dims("".into());
        self.ui.set_cover_empty_hint(false);
    }

    /// 在线搜索：请求带代次，旧请求回来时不会覆盖新搜索 / 新歌曲的结果。
    fn cover_search(&self, query_title: &str, query_artist: &str, source: &str) {
        let Some((album, duration_ms)) = ({
            let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|c| (c.album.clone(), c.duration_ms))
        }) else {
            return;
        };
        let title = query_title.trim().to_string();
        let artist = query_artist.trim().to_string();
        let source = if matches!(source, "all" | "apple" | "netease") {
            source.to_string()
        } else {
            "all".to_string()
        };
        if title.is_empty() && artist.is_empty() {
            self.ui.set_cover_status("请输入歌曲名或歌手再搜索".into());
            self.ui.set_cover_status_detail("".into());
            self.ui.set_cover_empty_hint(false);
            return;
        }
        let epoch = self
            .cover_search_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        self.cover_preview_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_full_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_apply_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cover_applying
            .store(false, std::sync::atomic::Ordering::Relaxed);
        {
            self.cover_preview_result
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            *self.cover_full_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self.cover_apply_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ctx) = guard.as_mut() {
                ctx.candidates.clear();
                ctx.order.clear();
                ctx.previews.clear();
                ctx.selected = None;
                ctx.local_selected = false;
            }
        }
        self.ui.set_cover_candidates(ModelRc::new(VecModel::from(
            Vec::<CoverGridItem>::new(),
        )));
        self.ui.set_cover_selected_row(-1);
        self.ui.set_cover_local_selected(false);
        self.ui.set_cover_selected_dims("".into());
        self.ui.set_cover_searching(true);
        self.ui.set_cover_applying(false);
        self.ui.set_cover_preview_image(slint::Image::default());
        self.ui.set_cover_preview_loading(false);
        self.ui.set_cover_preview_failed(false);
        self.ui.set_cover_status("正在搜索封面…".into());
        self.ui.set_cover_status_detail("".into());
        self.ui.set_cover_empty_hint(false);
        let slot = self.cover_result.clone();
        std::thread::spawn(move || {
            let result = library::covers::search(&title, &artist, &album, duration_ms, &source);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((epoch, result));
        });
    }

    /// 并发下载候选原图并生成 360px 缩略图（记录原图尺寸）；结果带代次回填。
    fn spawn_cover_previews(&self, urls: Vec<(i32, String)>, epoch: u64) {
        if urls.is_empty() {
            return;
        }
        let queue = Arc::new(std::sync::Mutex::new(
            urls.into_iter().collect::<std::collections::VecDeque<_>>(),
        ));
        let slot = self.cover_preview_result.clone();
        let epoch_slot = self.cover_preview_epoch.clone();
        let data_dir = self.data_dir.clone();
        let workers = queue.lock().map(|q| q.len()).unwrap_or(1).min(6).max(1);
        for _ in 0..workers {
            let queue = queue.clone();
            let slot = slot.clone();
            let epoch_slot = epoch_slot.clone();
            let data_dir = data_dir.clone();
            std::thread::spawn(move || loop {
                if epoch_slot.load(std::sync::atomic::Ordering::Relaxed) != epoch {
                    break;
                }
                let item = {
                    let mut guard = queue.lock().unwrap_or_else(|e| e.into_inner());
                    guard.pop_front()
                };
                let Some((index, url)) = item else { break };
                let ready = match cover_candidate_bytes(&data_dir, &url) {
                    Ok(bytes) => match cover_decode_capped(&bytes, 360) {
                        Some((ow, oh, w, h, pixels)) => PreviewReady {
                            epoch,
                            index,
                            ok: true,
                            orig_w: ow,
                            orig_h: oh,
                            thumb: Some(ImageBits { w, h, pixels }),
                        },
                        None => {
                            // 坏图不进重试循环：删掉缓存，下次重试重新下载
                            let _ = std::fs::remove_file(cover_preview_cache_path(&data_dir, &url));
                            PreviewReady {
                                epoch,
                                index,
                                ok: false,
                                orig_w: 0,
                                orig_h: 0,
                                thumb: None,
                            }
                        }
                    },
                    Err(_) => PreviewReady {
                        epoch,
                        index,
                        ok: false,
                        orig_w: 0,
                        orig_h: 0,
                        thumb: None,
                    },
                };
                if epoch_slot.load(std::sync::atomic::Ordering::Relaxed) != epoch {
                    break;
                }
                slot.lock().unwrap_or_else(|e| e.into_inner()).push(ready);
            });
        }
    }

    /// 候选预览失败后的单条重试。
    fn cover_preview_retry(&self, index: i32) {
        let url = {
            let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|ctx| ctx.candidates.get(index.max(0) as usize))
                .map(|row| row.url.clone())
        };
        let Some(url) = url else { return };
        {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ctx) = guard.as_mut() {
                if index >= 0 && (index as usize) < ctx.previews.len() {
                    ctx.previews[index as usize] = PreviewSlot {
                        state: 0,
                        w: 0,
                        h: 0,
                        thumb: None,
                    };
                }
            }
        }
        let model = self.ui.get_cover_candidates();
        for row_i in 0..model.row_count() {
            if let Some(mut row) = model.row_data(row_i) {
                if row.index == index {
                    row.preview = slint::Image::default();
                    row.preview_failed = false;
                    model.set_row_data(row_i, row);
                }
            }
        }
        let epoch = self
            .cover_preview_epoch
            .load(std::sync::atomic::Ordering::Relaxed);
        self.spawn_cover_previews(vec![(index, url)], epoch);
    }

    /// 网格里选中某张候选（index 为候选下标）；本地图选中态同步取消。
    fn cover_select(&self, index: i32) {
        let (row, dims) = {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = guard.as_mut() else { return };
            if index < 0 || (index as usize) >= ctx.candidates.len() {
                return;
            }
            // S103：未加载出预览的候选不能直接套用（0=加载中 / 2=失败都不可选中；
            // 失败态由卡片自身转「重试」，加载完成后再次点击才生效）。
            if ctx.previews.get(index as usize).map(|s| s.state) != Some(1) {
                return;
            }
            ctx.selected = Some(index as usize);
            ctx.local_selected = false;
            let row = ctx
                .order
                .iter()
                .position(|&o| o == index as usize)
                .map(|p| p as i32)
                .unwrap_or(-1);
            let dims = ctx
                .previews
                .get(index as usize)
                .filter(|s| s.state == 1)
                .map(|s| dims_label(s.w, s.h))
                .unwrap_or_default();
            (row, dims)
        };
        self.ui.set_cover_selected_row(row);
        self.ui.set_cover_local_selected(false);
        self.ui.set_cover_selected_dims(dims.into());
    }

    /// 选中本地图片条。
    fn cover_select_local(&self) {
        let dims = {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = guard.as_mut() else { return };
            let Some(local) = ctx.local.as_ref() else { return };
            ctx.selected = None;
            ctx.local_selected = true;
            dims_label(local.w, local.h)
        };
        self.ui.set_cover_selected_row(-1);
        self.ui.set_cover_local_selected(true);
        self.ui.set_cover_selected_dims(dims.into());
    }

    fn cover_local_failed(&self, detail: &str) {
        self.ui.set_cover_status("无法读取这张图片".into());
        self.ui.set_cover_status_detail(detail.to_string().into());
        self.ui.set_cover_empty_hint(false);
    }

    /// 选择本地图片：读取 → 校验 → 解码 → 预览；点「使用封面」前不改动原封面。
    fn cover_pick_local(&self) {
        let path = dialog_dirs::dialog(&self.db, dialog_dirs::COVER)
            .set_title("选择封面图片")
            .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"])
            .pick_file();
        let Some(path) = path else { return };
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "图片".into());
        let bytes = match std::fs::read(&path) {
            Ok(b) if b.len() <= 8 * 1024 * 1024 => b,
            Ok(_) => {
                self.cover_local_failed("图片大于 8 MiB");
                return;
            }
            Err(error) => {
                self.cover_local_failed(&error.to_string());
                return;
            }
        };
        let Ok(decoded) = image::load_from_memory(&bytes) else {
            self.cover_local_failed("无法解码图片内容");
            return;
        };
        let (w, h) = (decoded.width(), decoded.height());
        if w == 0 || h == 0 || (w as u64) * (h as u64) > 120_000_000 {
            self.cover_local_failed("图片尺寸异常");
            return;
        }
        // 核心只接收 PNG / JPEG：其它格式（webp / bmp）先转成 PNG 再保存
        let is_native =
            bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"\xff\xd8\xff");
        let store_bytes = if is_native {
            bytes.clone()
        } else {
            let mut cursor = std::io::Cursor::new(Vec::new());
            if image::DynamicImage::ImageRgba8(decoded.to_rgba8())
                .write_to(&mut cursor, image::ImageFormat::Png)
                .is_err()
            {
                self.cover_local_failed("图片转码失败");
                return;
            }
            let out = cursor.into_inner();
            if out.len() > 8 * 1024 * 1024 {
                self.cover_local_failed("转换后的图片超过 8 MiB");
                return;
            }
            out
        };
        let Some((_ow, _oh, pw, ph, ppixels)) = cover_decode_capped(&store_bytes, 360) else {
            self.cover_local_failed("无法生成预览");
            return;
        };
        let Some((_fw, _fh, sw, sh, spixels)) = cover_decode_capped(&store_bytes, 1400) else {
            self.cover_local_failed("无法生成预览");
            return;
        };
        let preview = ImageBits {
            w: pw,
            h: ph,
            pixels: ppixels,
        };
        let full = ImageBits {
            w: sw,
            h: sh,
            pixels: spixels,
        };
        {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = guard.as_mut() else { return };
            ctx.selected = None;
            ctx.local_selected = true;
            ctx.local = Some(LocalPick {
                name: name.clone(),
                bytes: store_bytes,
                w,
                h,
                preview: preview.clone(),
                full: full.clone(),
            });
        }
        self.ui.set_cover_local_preview(image_from_bits(&preview));
        self.ui.set_cover_local_full(image_from_bits(&full));
        self.ui.set_cover_local_dims(dims_label(w, h).into());
        self.ui.set_cover_local_name(name.into());
        self.ui.set_cover_selected_row(-1);
        self.ui.set_cover_local_selected(true);
        self.ui.set_cover_status("已选择本地图片，点击「使用封面」生效".into());
        self.ui.set_cover_status_detail("".into());
        self.ui.set_cover_empty_hint(false);
    }

    /// 丢弃已读取的本地图片（不触碰当前封面）。
    fn cover_clear_local(&self) {
        let empty_list = {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = guard.as_mut() else { return };
            ctx.local = None;
            ctx.local_selected = false;
            ctx.candidates.is_empty()
        };
        self.ui.set_cover_local_preview(slint::Image::default());
        self.ui.set_cover_local_full(slint::Image::default());
        self.ui.set_cover_local_dims("".into());
        self.ui.set_cover_local_name("".into());
        self.ui.set_cover_local_selected(false);
        if empty_list {
            self.ui
                .set_cover_status("搜索在线封面，或选择本地图片".into());
            self.ui.set_cover_status_detail("".into());
            self.ui.set_cover_empty_hint(false);
        }
    }

    /// 排序切换（default / resolution）。
    fn cover_set_sort(&self, sort: &str) {
        let sort = if sort == "resolution" {
            "resolution"
        } else {
            "default"
        };
        {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = guard.as_mut() else { return };
            if ctx.sort == sort {
                return;
            }
            ctx.sort = sort.to_string();
            Self::cover_reorder(ctx);
        }
        self.push_cover_model();
    }

    /// 套用候选封面：后台读取 / 下载原图再落盘（不阻塞界面）。
    fn cover_apply(&self, index: i32) {
        if self
            .cover_applying
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let candidate = {
            let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let idx = index.max(0) as usize;
            let candidate = guard
                .as_ref()
                .and_then(|ctx| ctx.candidates.get(idx).cloned());
            // S103 双保险：预览未就绪（加载中/失败）的候选不允许套用
            let ready = guard
                .as_ref()
                .and_then(|ctx| ctx.previews.get(idx))
                .map(|s| s.state == 1)
                .unwrap_or(false);
            candidate.filter(|_| ready)
        };
        let Some(candidate) = candidate else {
            self.cover_applying
                .store(false, std::sync::atomic::Ordering::Relaxed);
            let not_ready = {
                let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
                let idx = index.max(0) as usize;
                guard
                    .as_ref()
                    .map(|ctx| ctx.candidates.get(idx).is_some())
                    .unwrap_or(false)
            };
            if not_ready {
                self.ui
                    .set_cover_status("这条候选还没有加载出预览，等缩略图出来后再套用".into());
            } else {
                self.ui.set_cover_status("这条候选已失效，请重新搜索".into());
            }
            self.ui.set_cover_status_detail("".into());
            return;
        };
        let token = self
            .cover_apply_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        self.ui.set_cover_applying(true);
        self.ui.set_cover_status("正在更新封面…".into());
        self.ui.set_cover_status_detail("".into());
        let slot = self.cover_apply_result.clone();
        let data_dir = self.data_dir.clone();
        let url = candidate.url.clone();
        std::thread::spawn(move || {
            let result = cover_candidate_bytes(&data_dir, &url);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((token, index, result));
        });
    }

    /// 套用本地图片（已通过读取 / 校验 / 预览，这里才真正写封面）。
    fn cover_apply_local(&self) {
        if self
            .cover_applying
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let picked = {
            let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|ctx| {
                ctx.local
                    .as_ref()
                    .map(|l| (ctx.id.clone(), l.bytes.clone()))
            })
        };
        let Some((id, bytes)) = picked else {
            self.cover_applying
                .store(false, std::sync::atomic::Ordering::Relaxed);
            return;
        };
        self.ui.set_cover_applying(true);
        self.ui.set_cover_status("正在更新封面…".into());
        self.ui.set_cover_status_detail("".into());
        self.apply_cover_bytes(&id, &bytes);
    }

    /// 大图预览：解码候选原图并缩到 1400px 内（index < 0 只清加载态）。
    fn cover_preview_load(&self, index: i32) {
        if index < 0 {
            self.cover_full_epoch
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *self.cover_full_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.ui.set_cover_preview_loading(false);
            self.ui.set_cover_preview_failed(false);
            self.ui.set_cover_preview_image(slint::Image::default());
            return;
        }
        let url = {
            let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|ctx| ctx.candidates.get(index as usize))
                .map(|c| c.url.clone())
        };
        let Some(url) = url else { return };
        let epoch = self
            .cover_full_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        self.ui.set_cover_preview_loading(true);
        self.ui.set_cover_preview_failed(false);
        self.ui.set_cover_preview_image(slint::Image::default());
        let slot = self.cover_full_result.clone();
        let data_dir = self.data_dir.clone();
        std::thread::spawn(move || {
            let result = cover_candidate_bytes(&data_dir, &url)
                .ok()
                .and_then(|bytes| cover_decode_capped(&bytes, 1400))
                .map(|(_ow, _oh, w, h, pixels)| ImageBits { w, h, pixels })
                .ok_or(());
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(FullReady {
                epoch,
                index,
                result,
            });
        });
    }

    /// 解码当前封面原图（供预览里按住对比 / 查看原图）。
    fn cover_preview_current_load(&self) {
        let (path, cached) = {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ctx) = guard.as_mut() else { return };
            (ctx.current_path.clone(), ctx.current_full.clone())
        };
        if let Some(bits) = cached {
            self.ui.set_cover_current_full(image_from_bits(&bits));
            self.ui.set_cover_current_failed(false);
            return;
        }
        let Some(path) = path else { return };
        self.ui.set_cover_current_failed(false);
        let epoch = self
            .cover_cur_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let slot = self.cover_cur_result.clone();
        let epoch_slot = self.cover_cur_epoch.clone();
        std::thread::spawn(move || {
            let result = std::fs::read(&path)
                .ok()
                .and_then(|bytes| cover_decode_capped(&bytes, 1400))
                .map(|(_ow, _oh, w, h, pixels)| ImageBits { w, h, pixels })
                .ok_or(());
            if let Ok(bits) = &result {
                if epoch_slot.load(std::sync::atomic::Ordering::Relaxed) != epoch {
                    return;
                }
                let _ = bits;
            }
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((epoch, result));
        });
    }

    /// 关闭大图预览：让在途解码作废并释放大图。
    fn cover_preview_close(&self) {
        self.cover_full_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *self.cover_full_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.ui.set_cover_preview_image(slint::Image::default());
        self.ui.set_cover_preview_loading(false);
        self.ui.set_cover_preview_failed(false);
    }

    /// 写封面缓存 + 重载曲库；成功后关闭弹窗并提示。
    fn apply_cover_bytes(&self, id: &str, bytes: &[u8]) {
        let covers = self.data_dir.join("covers");
        match library::covers::assign(&self.db, &covers, id, bytes) {
            Ok(_) => {
                self.reload_flag
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                self.cover_applying
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.ui.set_cover_applying(false);
                self.ui.set_cover_status("封面已更新".into());
                self.ui.set_cover_status_detail("".into());
                self.ui.set_cover_open(false);
                self.notify("封面已更新");
            }
            Err(error) => {
                self.cover_applying
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.ui.set_cover_applying(false);
                self.ui.set_cover_status("无法更新封面".into());
                self.ui.set_cover_status_detail(error.to_string().into());
            }
        }
    }

    /// tick：收在线搜索结果 / 候选缩略图 / 大图预览 / 套用结果（全部按代次过滤）。
    fn tick_cover_search(&self) {
        if !self.ui.get_cover_open() {
            return;
        }
        use std::sync::atomic::Ordering;

        // 1) 套用结果
        if let Some((token, _index, outcome)) = self
            .cover_apply_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            if token == self.cover_apply_epoch.load(Ordering::Relaxed) {
                self.cover_applying.store(false, Ordering::Relaxed);
                self.ui.set_cover_applying(false);
                match outcome {
                    Ok(bytes) => {
                        let id = self
                            .cover_ctx
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()
                            .map(|ctx| ctx.id.clone());
                        if let Some(id) = id {
                            self.apply_cover_bytes(&id, &bytes);
                        }
                    }
                    Err(error) => {
                        self.ui.set_cover_status("无法更新封面".into());
                        self.ui.set_cover_status_detail(error.into());
                    }
                }
            }
        }

        // 2) 大图预览（候选）
        if let Some(FullReady {
            epoch,
            index,
            result,
        }) = self
            .cover_full_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            if epoch == self.cover_full_epoch.load(Ordering::Relaxed) && index >= 0 {
                match result {
                    Ok(bits) => {
                        self.ui.set_cover_preview_image(image_from_bits(&bits));
                        self.ui.set_cover_preview_loading(false);
                        self.ui.set_cover_preview_failed(false);
                    }
                    Err(()) => {
                        self.ui.set_cover_preview_image(slint::Image::default());
                        self.ui.set_cover_preview_loading(false);
                        self.ui.set_cover_preview_failed(true);
                    }
                }
            }
        }
        // 2b) 当前封面原图
        if let Some((epoch, result)) = self
            .cover_cur_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            if epoch == self.cover_cur_epoch.load(Ordering::Relaxed) {
                match result {
                    Ok(bits) => {
                        self.ui.set_cover_current_full(image_from_bits(&bits));
                        self.ui.set_cover_current_failed(false);
                        let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(ctx) = guard.as_mut() {
                            ctx.current_full = Some(bits);
                        }
                    }
                    Err(()) => self.ui.set_cover_current_failed(true),
                }
            }
        }

        // 3) 候选缩略图回填
        let cur_preview = self.cover_preview_epoch.load(Ordering::Relaxed);
        let ready: Vec<PreviewReady> = self
            .cover_preview_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        let mut touched = false;
        let mut resort = false;
        if !ready.is_empty() {
            let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ctx) = guard.as_mut() {
                for p in ready {
                    if p.epoch != cur_preview {
                        continue;
                    }
                    if p.index < 0 || (p.index as usize) >= ctx.previews.len() {
                        continue;
                    }
                    let slot = &mut ctx.previews[p.index as usize];
                    if p.ok {
                        slot.state = 1;
                        slot.w = p.orig_w;
                        slot.h = p.orig_h;
                        slot.thumb = p.thumb;
                    } else {
                        slot.state = 2;
                    }
                    touched = true;
                }
                if touched && ctx.sort == "resolution" {
                    if ctx.previews.iter().all(|p| p.state != 0) {
                        Self::cover_reorder(ctx);
                        resort = true;
                    }
                }
            }
        }
        if touched {
            if resort {
                self.push_cover_model();
            } else {
                // 逐行回填（不重建模型：保持滚动位置与其他已加载缩略图）
                let model = self.ui.get_cover_candidates();
                let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(ctx) = guard.as_ref() {
                    for row_i in 0..model.row_count() {
                        let Some(mut row) = model.row_data(row_i) else { continue };
                        let Some(slot) = ctx.previews.get(row.index as usize) else { continue };
                        match slot.state {
                            1 => {
                                row.preview = slot
                                    .thumb
                                    .as_ref()
                                    .map(image_from_bits)
                                    .unwrap_or_default();
                                row.preview_failed = false;
                                row.dims = dims_label(slot.w, slot.h).into();
                            }
                            2 => {
                                row.preview = slint::Image::default();
                                row.preview_failed = true;
                                row.dims = "".into();
                            }
                            _ => {}
                        }
                        model.set_row_data(row_i, row);
                    }
                }
            }
            self.update_cover_selected_dims();
        }

        // 4) 在线搜索结果（代次不匹配直接丢弃）
        let result = self
            .cover_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some((epoch, result)) = result else { return };
        if epoch != self.cover_search_epoch.load(Ordering::Relaxed) {
            return;
        }
        self.ui.set_cover_searching(false);
        match result {
            Ok(found) => {
                let warn = !found.warnings.is_empty();
                let candidates = found.candidates;
                let n = candidates.len();
                {
                    let mut guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(ctx) = guard.as_mut() {
                        ctx.candidates = candidates;
                        ctx.previews = vec![
                            PreviewSlot {
                                state: 0,
                                w: 0,
                                h: 0,
                                thumb: None,
                            };
                            n
                        ];
                        ctx.selected = None;
                        Self::cover_reorder(ctx);
                    }
                }
                self.push_cover_model();
                let (status, hint) = if n == 0 {
                    if warn {
                        ("搜索失败，请稍后重试".to_string(), false)
                    } else {
                        ("未找到相关封面".to_string(), true)
                    }
                } else if warn {
                    (
                        format!("搜索结果 {n} · 部分来源暂时不可用"),
                        false,
                    )
                } else {
                    (format!("搜索结果 {n}"), false)
                };
                self.ui.set_cover_status(status.into());
                self.ui
                    .set_cover_status_detail(found.warnings.join("\n").into());
                self.ui.set_cover_empty_hint(hint);
                if n > 0 {
                    let epoch = self
                        .cover_preview_epoch
                        .fetch_add(1, Ordering::Relaxed)
                        + 1;
                    let urls: Vec<(i32, String)> = {
                        let guard = self.cover_ctx.lock().unwrap_or_else(|e| e.into_inner());
                        guard
                            .as_ref()
                            .map(|ctx| {
                                ctx.order
                                    .iter()
                                    .filter_map(|&idx| {
                                        ctx.candidates.get(idx).map(|c| (idx as i32, c.url.clone()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    self.spawn_cover_previews(urls, epoch);
                }
            }
            Err(error) => {
                let friendly = if looks_like_network_error(&error) {
                    "网络连接失败"
                } else {
                    "搜索失败，请稍后重试"
                };
                self.ui.set_cover_status(friendly.into());
                self.ui.set_cover_status_detail(error.into());
                self.ui.set_cover_empty_hint(false);
            }
        }
    }
}

/// 使用指南 FAQ（原版 settings-help 的展开条目）。
const HELP_FAQ: [(&str, &str); 7] = [
    ("第一次使用", "点侧栏「导入音乐」选一个文件夹；扫描完成后双击任意歌曲即可播放。曲库、歌词与设置都保存在 data 目录，随时可整份备份。"),
    ("更新与迁移", "设置 → 更新与集成 里选 .sonora-update.zip 更新包：先校验再备份 data，然后原地替换程序文件。整个目录搬家后重新注册一次文件关联即可修复路径。"),
    ("歌曲移动或改名", "文件被移走后会在「失效检查与修复」里列出来。按目录重新扫描或逐首定位，标签、收藏与统计都会保留。"),
    ("视频没有画面或声音", "先确认视频内核组件完整（设置 → 插件管理 里可看加载结果）。多音轨与外挂字幕在视频窗的「字幕」菜单里切换。"),
    ("播放无声或设备切换", "设置 → 播放 里点「重新连接」重开输出；蓝牙设备切到独占失败会自动落回共享模式。诊断按钮可导出当前输出链路快照。"),
    ("歌词、封面与联网", "在线歌词与封面需要插件与网络；保存后的歌词离线可用。本地已有歌词时优先使用本地版本，可在听歌页切换来源。"),
    ("退出、托盘与快捷键", "关闭主窗默认收进托盘（可在设置里改成直接退出）。全局快捷键在 设置 → 后台与快捷键 里录入，媒体键独立可用。"),
];

/// FAQ → 页面模型（按搜索词过滤标题与正文）。
fn push_help_faqs(app: &App, query: &str) {
    let needle = query.trim().to_lowercase();
    let rows: Vec<GuideFaq> = HELP_FAQ
        .iter()
        .enumerate()
        .filter(|(_, (title, body))| {
            needle.is_empty()
                || title.to_lowercase().contains(&needle)
                || body.to_lowercase().contains(&needle)
        })
        .map(|(index, (title, body))| GuideFaq {
            index: index as i32,
            title: (*title).into(),
            body: (*body).into(),
        })
        .collect();
    app.ui.set_help_faqs(ModelRc::new(VecModel::from(rows)));
}

/// 新手引导的三步要点（对齐原版 onboarding.js POINTS 文案），
/// 同时取前 9 张真实封面给左侧「封面收拢成岛」。
fn push_onboarding_points(app: &App) {
    let points = vec![
        GuidePoint {
            no: "01".into(),
            title: "合并重复与多版本".into(),
            body: "同一首存了 FLAC 和 MP3，留最好的，也不丢别的".into(),
        },
        GuidePoint {
            no: "02".into(),
            title: "逐字歌词与全屏听歌页".into(),
            body: "跟到句，切后台回来也不跑偏".into(),
        },
        GuidePoint {
            no: "03".into(),
            title: "均衡器与设备曲线".into(),
            body: "换耳机自动套用对应曲线".into(),
        },
    ];
    app.ui
        .set_onboarding_points(ModelRc::new(VecModel::from(points)));
    // 左侧封面岛：有真实封面就用，没有就留在唱片占位上。
    let mut covers: Vec<slint::Image> = Vec::new();
    if let Ok(tracks) = app.tracks.read() {
        for track in tracks.iter() {
            let Some(path) = track.cover_path.as_ref() else { continue };
            if let Ok(image) = image::open(path) {
                covers.push(crate::wallpaper::thumbnail_image(&image, 320));
            }
            if covers.len() >= 9 {
                break;
            }
        }
    }
    app.ui
        .set_onboarding_covers(ModelRc::new(VecModel::from(covers)));
}

/// 版本更新说明（对齐原版 whats-new.js / release-notes.js 的数据结构）：
/// 版本对照 + 四个重点方向 + 实机截图，底部完整清单（新增 / 改进 / 修复）。
/// 注意：只列相对上一版本（0.7.0）真正新增/变化的内容，0.7.0 已有的功能不重复罗列。
fn push_whats_new(app: &App) {
    app.ui
        .set_whatsnew_version(env!("CARGO_PKG_VERSION").into());
    app.ui.set_whatsnew_version_previous("0.7.0".into());
    app.ui.set_whatsnew_show_all(false);
    app.ui.set_whatsnew_lead(
        "界面 Slint 原生重写，背景模式与壁纸引擎按原版逐一对齐。".into(),
    );
    let themes = vec![
        ReleaseTheme {
            index: 0,
            no: "01".into(),
            name: "界面重写".into(),
            desc: "原生 Slint、转场、托盘".into(),
            points_lines: ModelRc::new(VecModel::from(vec![
                "窗口、托盘、弹层改为 Slint 原生实现，不再依赖 WebView".into(),
                "整页方向转场 + 封面共享元素，进出详情不再跳变".into(),
                "听歌页覆盖全屏，空闲 3 秒淡出控件并隐藏鼠标光标".into(),
            ])),
        },
        ReleaseTheme {
            index: 1,
            no: "02".into(),
            name: "背景模式".into(),
            desc: "光晕、信笺、落川、雾屿".into(),
            points_lines: ModelRc::new(VecModel::from(vec![
                "光晕 / 信笺 / 落川 / 雾屿 / 星轨按原版设计逐一对齐".into(),
                "动态壁纸下歌词区让位透明，不再有遮挡歌词的渐变底".into(),
                "图片背景歌词右移，歌名与歌手不再跑出窗口左缘".into(),
            ])),
        },
        ReleaseTheme {
            index: 2,
            no: "03".into(),
            name: "壁纸引擎".into(),
            desc: "导入、渲染、预览".into(),
            points_lines: ModelRc::new(VecModel::from(vec![
                "Wallpaper Engine 视频 / 图片 / 场景壁纸导入与实时渲染".into(),
                "预览 GIF 逐帧动画，缩略图失败可重试".into(),
                "导入全程后台线程化，原生对话框不再冻结窗口".into(),
            ])),
        },
        ReleaseTheme {
            index: 3,
            no: "04".into(),
            name: "细节打磨".into(),
            desc: "独占卡片、对话框、弹窗".into(),
            points_lines: ModelRc::new(VecModel::from(vec![
                "独占输出卡片恢复整卡拉丝金属底纹".into(),
                "原生对话框记住每个入口的上次目录，随资料库迁移".into(),
                "歌词设置弹窗跟随光标隐藏与唤醒，外观页预览栏对齐".into(),
            ])),
        },
    ];
    app.ui
        .set_whatsnew_themes(ModelRc::new(VecModel::from(themes)));
    // 完整清单：只列相对 0.7.0 的真实 delta。
    let groups_raw: Vec<(&str, Vec<String>)> = vec![
        (
            "新增",
            vec![
                "界面 Slint 原生重写：窗口、托盘、弹层不再依赖 WebView".into(),
                "听歌页背景模式体系：光晕 / 信笺 / 落川 / 雾屿 / 星轨等按原版重做".into(),
                "Wallpaper Engine 壁纸：视频 / 图片 / 场景导入与实时渲染".into(),
                "覆盖全屏：听歌页一键沉浸，控件与鼠标光标自动淡出".into(),
                "壁纸预览 GIF 逐帧动画".into(),
                "原生对话框记住每个入口的上次目录".into(),
            ],
        ),
        (
            "改进",
            vec![
                "整页方向转场与封面共享元素飞行动画".into(),
                "动态壁纸下歌词区让位透明，不再有遮挡歌词的半透明渐变".into(),
                "壁纸导入全程后台线程化，不再冻结窗口".into(),
                "歌词设置弹窗与主窗口联动光标隐藏与唤醒".into(),
                "设置页壁纸预览栏与内容卡片顶部对齐".into(),
            ],
        ),
        (
            "修复",
            vec![
                "场景壁纸不再因水波效果产生整层位移，人物不再重影发暗".into(),
                "图片背景歌词不再跑出窗口左缘".into(),
                "壁纸预览缩略图失败可重试，不再长期停留在占位图".into(),
                "独占输出卡片恢复整卡拉丝金属底纹（此前只剩一条斜纹补丁）".into(),
                "光晕 / 雾屿 / 星轨质感按原版重调：多色柔光、荧光衬底、细线刻度".into(),
                "导入壁纸的原生对话框不再被排队点击反复触发".into(),
            ],
        ),
    ];
    let total: usize = groups_raw.iter().map(|(_, items)| items.len()).sum();
    app.ui.set_whatsnew_change_count(format!("{total} 项").into());
    // 原版 wn-all-list 是两列网格：条目按奇偶拆左右两列。
    let groups = groups_raw
        .into_iter()
        .map(|(title, items)| {
            let count = items.len().to_string();
            let left: Vec<slint::SharedString> =
                items.iter().step_by(2).cloned().map(Into::into).collect();
            let right: Vec<slint::SharedString> =
                items.iter().skip(1).step_by(2).cloned().map(Into::into).collect();
            ReleaseGroup {
                title: title.into(),
                count: count.into(),
                items_lines: ModelRc::new(VecModel::from(left)),
                items_right_lines: ModelRc::new(VecModel::from(right)),
            }
        })
        .collect::<Vec<_>>();
    app.ui
        .set_whatsnew_groups(ModelRc::new(VecModel::from(groups)));
}

impl App {
    /// 刷新托盘面板上的曲目与按键状态（原版 tray-panel.js 的 paint）。
    fn paint_tray_panel(&self, panel: &TrayPanel) {
        let state = self
            .engine
            .state
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_else(|error| error.into_inner().clone());
        let settings = Settings::load(&self.db);
        let has_track = state.track.is_some() || !state.queue.is_empty();
        panel.set_playing(state.playing);
        panel.set_can_control(state.control_owner.is_empty() && has_track);
        panel.set_theme_dark(settings.theme != "light");
        panel.set_lyrics_click_through(settings.desktop_lyrics.click_through);
        match state.track.as_ref() {
            Some(track) => {
                panel.set_track_title(track.title.clone().into());
                panel.set_track_artist(
                    (if track.artist.is_empty() {
                        "未知歌手".to_string()
                    } else {
                        track.artist.clone()
                    })
                    .into(),
                );
            }
            None => {
                panel.set_track_title("暂无播放".into());
                panel.set_track_artist("右键托盘图标打开".into());
            }
        }
    }

    /// 右键托盘：面板当开关用——开着就收，关着就贴着图标上方弹出。
    /// 位置口径与原版 show_tray_panel 一致：图标水平居中、上方 10px，再按屏幕夹取。
    #[cfg(target_os = "windows")]
    fn toggle_tray_panel(&self) {
        let panel = self
            .tray_panel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|panel| panel.clone_strong());
        let Some(panel) = panel else { return };
        let mut shown = self
            .tray_panel_shown
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if shown.is_some() {
            panel.hide().ok();
            *shown = None;
            self.tray_panel_hwnd
                .store(0, std::sync::atomic::Ordering::Relaxed);
            self.tray_panel_focused
                .store(false, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        self.paint_tray_panel(&panel);
        let anchor = self
            .tray
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|tray| tray.icon_rect())
            .unwrap_or_else(|| {
                let (x, y) = native_win::cursor_pos();
                (x, y, 1, 1)
            });
        let (icon_x, icon_y, icon_w, _icon_h) = anchor;
        let scale = self.ui.window().scale_factor().max(0.5);
        let width = 168.0 * scale;
        let height = 264.0 * scale;
        let (screen_w, screen_h) = native_win::screen_size();
        let mut x = icon_x as f32 + icon_w as f32 / 2.0 - width / 2.0;
        let mut y = icon_y as f32 - height - 10.0 * scale;
        x = x.clamp(0.0, (screen_w as f32 - width).max(0.0));
        y = y.clamp(0.0, (screen_h as f32 - height).max(0.0));
        panel.window().set_position(slint::PhysicalPosition::new(
            x.round() as i32,
            y.round() as i32,
        ));
        panel.show().ok();
        *shown = Some(std::time::Instant::now());
        // HWND 只有 show 之后才存在：拿到就顶到前台，并记下来供失焦判断
        if let Some(hwnd) = window_hwnd(&panel.window()) {
            self.tray_panel_hwnd
                .store(hwnd, std::sync::atomic::Ordering::Relaxed);
            native_win::set_foreground(hwnd);
            if std::env::var("SONORA_SLINT_TRACE").as_deref() == Ok("1") {
                eprintln!("tray-panel hwnd={hwnd}");
            }
        }
    }

    fn hide_tray_panel(&self) {
        if let Some(panel) = self
            .tray_panel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            panel.hide().ok();
        }
        *self
            .tray_panel_shown
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        #[cfg(target_os = "windows")]
        {
            self.tray_panel_hwnd
                .store(0, std::sync::atomic::Ordering::Relaxed);
            self.tray_panel_focused
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 托盘悬停提示 + 面板失焦收起，由 100ms tick 驱动。
    fn tick_tray(&self, playing: bool, track: Option<(&str, &str)>) {
        // 托盘线程只置标志位，真正的窗口操作在这里（UI 线程）做。
        match self
            .tray_pending
            .swap(0, std::sync::atomic::Ordering::Relaxed)
        {
            1 => {
                self.ui.show().ok();
                self.ui.window().set_minimized(false);
                self.open_play_details();
            }
            2 => {
                #[cfg(target_os = "windows")]
                self.toggle_tray_panel();
            }
            _ => {}
        }
        #[cfg(target_os = "windows")]
        {
            if let Some(tray) = self
                .tray
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                let tip = match track {
                    Some((title, artist)) => format!(
                        "声屿 Sonora · {}\n{} · {}",
                        if playing { "正在播放" } else { "已暂停" },
                        title,
                        artist
                    ),
                    None => "声屿 Sonora · 暂无播放".to_string(),
                };
                let tip: String = tip.chars().take(120).collect();
                let mut last = self.tray_tip.lock().unwrap_or_else(|e| e.into_inner());
                if *last != tip {
                    *last = tip.clone();
                    tray.set_tooltip(&tip);
                }
            }
            // 失焦收起：250ms 宽限 + 「确实拿到过前台」才判定，避免一弹出就闪没
            let shown_at = *self
                .tray_panel_shown
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(at) = shown_at {
                if at.elapsed() >= Duration::from_millis(250) {
                    let hwnd = self
                        .tray_panel_hwnd
                        .load(std::sync::atomic::Ordering::Relaxed);
                    if hwnd != 0 {
                        // 失焦且指针已经离开面板才收起：部分窗口拿不到前台激活，
                        // 只按前台判断会让面板刚弹出就消失。
                        let inside = native_win::window_rect(hwnd)
                            .map(|(x, y, w, h)| {
                                let (cx, cy) = native_win::cursor_pos();
                                cx >= x && cx <= x + w && cy >= y && cy <= y + h
                            })
                            .unwrap_or(false);
                        if native_win::foreground() == hwnd {
                            self.tray_panel_focused
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                        } else if !inside && self
                            .tray_panel_focused
                            .load(std::sync::atomic::Ordering::Relaxed)
                        {
                            self.hide_tray_panel();
                        }
                    }
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        let _ = (playing, track);
    }

    /// 配色/布局/字号改动统一出口：落盘 → 刷新设置页、桌面歌词窗与样式小窗。
    fn save_desktop_style(&self, style: &sonora_core::state::DesktopLyricsSettings) {
        self.persist(&[(
            "desktop_lyrics",
            serde_json::to_value(style).unwrap_or(serde_json::Value::Null),
        )]);
        if let Some(window) = self
            .desktop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            apply_desktop_style(window, style, &self.db);
            sync_desktop_size(window, style, &self.db);
        }
        self.push_desktop_style_window();
    }

    /// S070：把当前桌面歌词样式推到独立「歌词样式」小窗（若已创建）。
    fn push_desktop_style_window(&self) {
        let settings = Settings::load(&self.db);
        let style = &settings.desktop_lyrics;
        let guard = self
            .desktop_style
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(win) = guard.as_ref() else { return };
        let vertical = style.layout == "vertical";
        win.set_theme_dark(settings.theme != "light");
        win.set_layout_vertical(vertical);
        win.set_layout_label(if vertical { "竖向" } else { "横向长条" }.into());
        let (font, width) = if vertical {
            (style.vertical_font_size, style.vertical_width)
        } else {
            (style.font_size, style.width)
        };
        win.set_font_size_text(font.to_string().into());
        win.set_width_text(format!("{}", width.round() as i64).into());
        win.set_bilingual(settings.lyric_mode != "original");
        win.set_sung_gradient(style.color_mode != "solid");
        win.set_sung_mode_label(
            (if style.color_mode == "solid" {
                "纯色"
            } else {
                "三色混合渐变"
            })
            .into(),
        );
        win.set_sung_0(hex_color(&style.sung_colors[0]));
        win.set_sung_1(hex_color(&style.sung_colors[1]));
        win.set_sung_2(hex_color(&style.sung_colors[2]));
        win.set_gradient_angle(style.gradient_angle as i32);
        win.set_gradient_label(gradient_label(style.gradient_angle).into());
        win.set_unsung(hex_color(&style.unsung_color));
        win.set_translation_color(hex_color(&style.translation_color));
        win.set_outline_color(hex_color(&style.outline_color));
        win.set_translation_follow(style.translation_follow);
        win.set_outline_width((style.outline_width as f32 / 3.0).clamp(0.0, 1.0));
        win.set_outline_label(format!("{}", style.outline_width).into());
        win.set_text_shadow(style.shadow);
        win.set_locked(style.locked);
        win.set_click_through(style.click_through);
        // 播放与操作卡读数（S215）：音量、歌词偏移
        let volume = self
            .engine
            .state
            .lock()
            .map(|state| state.volume as f32)
            .unwrap_or(0.8)
            .clamp(0.0, 1.0);
        win.set_volume(volume);
        win.set_volume_label(format!("{}%", (volume * 100.0).round() as i64).into());
        win.set_offset_text(self.lyric_delay_text().into());
        win.set_palettes(ModelRc::new(VecModel::from(
            LYRIC_PALETTES
                .iter()
                .enumerate()
                .map(|(index, (_, colors))| StylePalette {
                    index: index as i32,
                    c0: hex_color(colors[0]),
                    c1: hex_color(colors[1]),
                    c2: hex_color(colors[2]),
                })
                .collect::<Vec<_>>(),
        )));
    }

    /// 桌面歌词布局：横向 ⇄ 竖向（立即应用到歌词窗并同步尺寸/样式小窗）。
    fn cycle_desktop_layout(&self) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        let next = if style.layout == "vertical" {
            "horizontal"
        } else {
            "vertical"
        };
        style.layout = next.into();
        let label = if next == "vertical" { "竖向歌词" } else { "横向歌词" };
        self.ui.set_desktop_layout_text(label.into());
        self.save_desktop_style(&style);
        self.notify("桌面歌词布局已切换");
    }

    /// 桌面歌词宽度步进（原版 style-width 滑块 ±step）。
    fn adjust_desktop_width(&self, delta: f64) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        if style.layout == "vertical" {
            style.vertical_width = (style.vertical_width + delta).clamp(220.0, 900.0);
        } else {
            style.width = (style.width + delta).clamp(320.0, 1600.0);
        }
        self.save_desktop_style(&style);
    }

    /// S214：样式小窗宽度输入框提交（绝对值，按横/竖向分别夹取）。
    fn set_desktop_width_value(&self, value: f64) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        if style.layout == "vertical" {
            style.vertical_width = value.clamp(220.0, 900.0);
        } else {
            style.width = value.clamp(320.0, 1600.0);
        }
        self.save_desktop_style(&style);
    }

    /// 播放音量统一入口：视频会话活跃时走视频音量，否则写音量目标（由平滑线程落地）。
    fn set_playback_volume(&self, value: f32) {
        let value = value.clamp(0.0, 1.0);
        if self.video_is_active() {
            self.video_set_volume(value);
        } else {
            self.volume_target
                .store(value.to_bits(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 锁定位置开关（设置页 / 桌面歌词工具条 / 样式小窗共用，保证立即生效并持久化）。
    fn toggle_desktop_lock_now(&self) {
        let mut settings = Settings::load(&self.db);
        let next = !settings.desktop_lyrics.locked;
        settings.desktop_lyrics.locked = next;
        self.ui.set_desktop_locked(next);
        self.persist(&[(
            "desktop_lyrics",
            serde_json::to_value(&settings.desktop_lyrics).unwrap_or(serde_json::Value::Null),
        )]);
        if let Some(window) = self
            .desktop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.set_locked(next);
        }
        self.push_desktop_style_window();
        self.notify(if next { "桌面歌词已锁定" } else { "桌面歌词已解锁" });
    }

    /// 点击穿透开关（设置页 / 桌面歌词工具条 / 样式小窗共用）：
    /// 真正套用 Win32 穿透样式并按需启动工具条悬停唤醒（S069）。
    fn toggle_desktop_click_through_now(&self) {
        let mut settings = Settings::load(&self.db);
        let next = !settings.desktop_lyrics.click_through;
        settings.desktop_lyrics.click_through = next;
        self.ui.set_desktop_click_through(next);
        self.persist(&[(
            "desktop_lyrics",
            serde_json::to_value(&settings.desktop_lyrics).unwrap_or(serde_json::Value::Null),
        )]);
        if let Some(window) = self
            .desktop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.set_click_through(next);
            #[cfg(windows)]
            apply_desktop_click_through(window, next);
        }
        self.push_desktop_style_window();
        self.notify(if next {
            "已开启点击穿透 · 悬停工具条可临时恢复"
        } else {
            "已恢复点击"
        });
    }

    /// 已唱样式：三色渐变 ⇄ 纯色。
    fn cycle_sung_mode(&self) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        style.color_mode = if style.color_mode == "solid" {
            "gradient".into()
        } else {
            "solid".into()
        };
        self.save_desktop_style(&style);
    }

    /// 点色块换色：0/1/2 已唱三色；3 未唱；4 译文；5 描边。
    fn cycle_sung_color(&self, slot: i32) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        let next = |current: &str| -> String {
            let index = COLOR_CYCLE
                .iter()
                .position(|c| c.eq_ignore_ascii_case(current))
                .map(|i| (i + 1) % COLOR_CYCLE.len())
                .unwrap_or(0);
            COLOR_CYCLE[index].to_string()
        };
        match slot {
            0 => style.sung_colors[0] = next(&style.sung_colors[0]),
            1 => style.sung_colors[1] = next(&style.sung_colors[1]),
            2 => style.sung_colors[2] = next(&style.sung_colors[2]),
            3 => style.unsung_color = next(&style.unsung_color),
            4 => style.translation_color = next(&style.translation_color),
            5 => style.outline_color = next(&style.outline_color),
            _ => return,
        }
        self.save_desktop_style(&style);
    }

    /// 套用预设配色。
    fn apply_lyric_palette(&self, index: i32) {
        let Some((name, colors)) = LYRIC_PALETTES.get(index.max(0) as usize) else {
            return;
        };
        let mut style = Settings::load(&self.db).desktop_lyrics;
        style.sung_colors = [
            colors[0].to_string(),
            colors[1].to_string(),
            colors[2].to_string(),
        ];
        style.color_mode = "gradient".into();
        self.save_desktop_style(&style);
        self.notify(&format!("已套用「{name}」"));
    }

    /// 渐变方向循环。
    fn cycle_gradient_angle(&self) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        style.gradient_angle = match style.gradient_angle {
            90 => 180,
            180 => 135,
            135 => 270,
            270 => 0,
            _ => 90,
        };
        self.save_desktop_style(&style);
    }

    /// 译文跟随 / 描边粗细 / 文字阴影。
    fn set_translation_follow(&self, on: bool) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        style.translation_follow = on;
        self.save_desktop_style(&style);
    }

    fn set_outline_width(&self, value: f32) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        // 0..1 滑块 → 0..3 px（步进 0.25，原版 input step=.25）
        let width = ((value.clamp(0.0, 1.0) as f64 * 3.0) * 4.0).round() / 4.0;
        if (style.outline_width - width).abs() < 0.01 {
            return;
        }
        style.outline_width = width;
        self.save_desktop_style(&style);
    }

    fn set_text_shadow(&self, on: bool) {
        let mut style = Settings::load(&self.db).desktop_lyrics;
        style.shadow = on;
        self.save_desktop_style(&style);
    }

    /// 恢复默认配色（只动配色，不动位置/布局/字号）。
    fn reset_lyric_colors(&self) {
        let default = sonora_core::state::DesktopLyricsSettings::default();
        let mut style = Settings::load(&self.db).desktop_lyrics;
        style.color_mode = default.color_mode;
        style.sung_colors = default.sung_colors;
        style.gradient_angle = default.gradient_angle;
        style.unsung_color = default.unsung_color;
        style.translation_color = default.translation_color;
        style.translation_follow = default.translation_follow;
        style.outline_color = default.outline_color;
        style.outline_width = default.outline_width;
        style.shadow = default.shadow;
        self.save_desktop_style(&style);
        self.notify("已恢复默认配色");
    }

    fn tracks(&self) -> Arc<Vec<Track>> {
        self.tracks
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    fn lib(&self) -> std::sync::MutexGuard<'_, LibraryState> {
        self.lib.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 当前正在播放的曲目 id（行高亮与定位都用它）。
    fn playing_id(&self) -> Option<String> {
        self.engine
            .state
            .lock()
            .ok()
            .and_then(|guard| guard.track.as_ref().map(|t| t.id.clone()))
    }

    // ---------- 曲库列表：检索 / 排序 / 批量勾选 ----------

    /// 某个分类此刻可见的曲目（原版 visibleTracks：搜索词 + 分类过滤 + 排序）。
    fn library_tracks(&self, collection: Collection) -> Vec<Track> {
        let (query, sort) = {
            let lib = self.lib();
            (lib.query[collection.index()].clone(), lib.sort[collection.index()])
        };
        listing::visible_tracks(&self.tracks(), &self.stats(), collection, &query, sort)
    }

    /// 某个视图可见曲目的 id 顺序：播放队列按显示顺序走（原版 playFrom(listed, i)），
    /// 所以搜索 / 排序之后的列表就是队列。
    fn library_ids(&self, view: i32) -> Vec<String> {
        self.library_tracks(Collection::for_view(view))
            .into_iter()
            .map(|track| track.id)
            .collect()
    }

    /// 单行模型：序号、勾选态、收藏 / 评分与可选列文本都由这里带上。
    /// `selected` 是批量勾选的 id 集合（非批量模式 / 队列行传空集）。
    #[allow(clippy::too_many_arguments)]
    fn build_row(
        &self,
        track: &Track,
        stats: &HashMap<String, TrackStats>,
        selected: &std::collections::HashSet<String>,
        index: usize,
        playing: Option<&str>,
    ) -> TrackRow {
        self.build_row_tier(track, stats, selected, index, playing, 40)
    }

    /// 同 build_row，但封面显示逻辑尺寸可指定：曲库列表 40px，歌单页 44px。
    /// S051 后续：列表封面按显示物理像素做高质量预缩放（Lanczos）后再交给 Skia 1:1 绘制，
    /// 避免 Skia 仅双线性把 96px 缩略图直接缩到 40px（>2x 降采样）发糊。
    #[allow(clippy::too_many_arguments)]
    fn build_row_tier(
        &self,
        track: &Track,
        stats: &HashMap<String, TrackStats>,
        selected: &std::collections::HashSet<String>,
        index: usize,
        playing: Option<&str>,
        cover_px: u32,
    ) -> TrackRow {
        let stat = stats.get(&track.id);
        TrackRow {
            id: track.id.clone().into(),
            pos: index as i32,
            no: (index + 1).to_string().into(),
            title: track.title.clone().into(),
            artist: track.artist.clone().into(),
            album: track.album.clone().into(),
            // 原版 td.col-format 直接显示格式名
            format: track.format.clone().into(),
            duration: fmt_ms(track.duration_ms).into(),
            aux: fmt_ms(track.duration_ms).into(),
            playing: playing == Some(track.id.as_str()),
            // 列表行封面格 40px / 歌单页 44px：按显示尺寸预缩放，观感对齐原版浏览器高质量缩放。
            cover: self.cover_display_for(track.cover_path.as_deref(), cover_px),
            badge: Self::badge_of(track).into(),
            selected: selected.contains(&track.id),
            genre: track.genre.clone().into(),
            year: track
                .year
                .map(|year| year.to_string())
                .unwrap_or_default()
                .into(),
            rating: stat.map(|s| s.rating as i32).unwrap_or(0),
            supported: track.supported,
            liked: stat.is_some_and(|s| s.favorite),
        }
    }

    /// 按给定曲目顺序生成整表行：统计库只读一次，勾选态取批量选择的快照。
    fn rows_of_tracks(&self, tracks: &[Track], playing: Option<&str>) -> Vec<TrackRow> {
        let stats = self.stats();
        let selected: std::collections::HashSet<String> = {
            let lib = self.lib();
            if lib.bulk {
                lib.selection.ids().iter().cloned().collect()
            } else {
                std::collections::HashSet::new()
            }
        };
        tracks
            .iter()
            .enumerate()
            .map(|(index, track)| self.build_row(track, &stats, &selected, index, playing))
            .collect()
    }

    /// 某个视图当前显示的行（Rust 侧可就地改行的模型句柄）。
    fn rows_model(&self, view: i32) -> ModelRc<TrackRow> {
        match view {
            1 => self.ui.get_rank_rows(),
            6 => self.ui.get_fav_rows(),
            7 => self.ui.get_recent_rows(),
            9 => self.ui.get_collection_rows(),
            _ => self.ui.get_tracks(),
        }
    }

    fn listed_ids(&self, view: i32) -> Vec<String> {
        let model = self.rows_model(view);
        (0..model.row_count())
            .filter_map(|index| model.row_data(index))
            .map(|row| row.id.to_string())
            .collect()
    }

    /// 重建某个曲库分类的全部模型：行、计数、专辑 / 歌手网格（原版 render()）。
    /// 搜索词非空时专辑 / 歌手只留含匹配曲目的分组，其详情条目以 "q" 前缀存进查找表，
    /// 不覆盖无过滤的那一份（歌手跳转 open_entity 仍按全量找）。
    fn refresh_library(&self, view: i32) {
        let collection = Collection::for_view(view);
        let playing = self.playing_id();
        let tracks = self.library_tracks(collection);
        let filtered = {
            let lib = self.lib();
            !lib.query[collection.index()].trim().is_empty()
        };
        let rows = self.rows_of_tracks(&tracks, playing.as_deref());
        let base = match collection {
            Collection::Favorites => "fav-",
            Collection::Recent => "recent-",
            Collection::All => "",
        };
        let prefix = if filtered {
            format!("q{base}")
        } else {
            base.to_string()
        };
        let (albums, artists, rail, content_h, album_count, artist_count) = {
            let mut map = self.collections.lock().unwrap_or_else(|e| e.into_inner());
            self.build_library_models(&tracks, &prefix, &mut map)
        };
        let count: slint::SharedString = format!("{} 首", rows.len()).into();
        match collection {
            Collection::All => {
                self.ui
                    .set_album_rows(ModelRc::new(VecModel::from(albums)));
                self.ui
                    .set_artist_rows(ModelRc::new(VecModel::from(artists)));
                self.ui.set_artist_rail(ModelRc::new(VecModel::from(rail)));
                self.ui.set_artist_content_h(content_h as f32);
                self.ui.set_album_count(album_count);
                self.ui.set_artist_count(artist_count);
                self.ui.set_tracks(ModelRc::new(VecModel::from(rows)));
                self.ui.set_count_text(count.clone());
                self.ui.set_track_total(count);
            }
            Collection::Favorites => {
                self.ui.set_fav_albums(ModelRc::new(VecModel::from(albums)));
                self.ui.set_fav_artists(ModelRc::new(VecModel::from(artists)));
                self.ui.set_fav_rail(ModelRc::new(VecModel::from(rail)));
                self.ui.set_fav_content_h(content_h as f32);
                self.ui.set_fav_album_count(album_count);
                self.ui.set_fav_artist_count(artist_count);
                self.ui.set_fav_rows(ModelRc::new(VecModel::from(rows)));
                self.ui.set_fav_count(count);
            }
            Collection::Recent => {
                self.ui
                    .set_recent_albums(ModelRc::new(VecModel::from(albums)));
                self.ui
                    .set_recent_artists(ModelRc::new(VecModel::from(artists)));
                self.ui.set_recent_rail(ModelRc::new(VecModel::from(rail)));
                self.ui.set_recent_content_h(content_h as f32);
                self.ui.set_recent_album_count(album_count);
                self.ui.set_recent_artist_count(artist_count);
                self.ui
                    .set_recent_rows(ModelRc::new(VecModel::from(rows)));
                self.ui.set_recent_count(count);
            }
        }
        self.sync_selection_ui(view);
    }

    /// 把批量状态同步到界面：批量开关、已选计数、全选框（按「视图内覆盖数」呈现）。
    fn sync_selection_ui(&self, view: i32) {
        let listed = self.listed_ids(view);
        let (bulk, count, state) = {
            let lib = self.lib();
            let covered = listed
                .iter()
                .filter(|id| lib.selection.has(id))
                .count();
            let state = if listed.is_empty() || covered == 0 {
                0
            } else if covered == listed.len() {
                2
            } else {
                1
            };
            (lib.bulk, lib.selection.len(), state)
        };
        self.ui.set_library_bulk(bulk);
        self.ui.set_selected_count(if bulk { count as i32 } else { 0 });
        self.ui.set_select_all(state);
        self.sync_group_selection(view);
    }

    /// 专辑 / 歌手分组勾选态：0 未选 / 1 部分 / 2 全选（原版 `.group-checkbox` 的 checked/indeterminate）。
    /// 只改变化的卡片行，避免整表重建丢滚动位置。
    fn sync_group_selection(&self, view: i32) {
        let selected: HashSet<String> = self.lib().selection.ids().iter().cloned().collect();
        let (albums, artists) = match view {
            6 => (self.ui.get_fav_albums(), self.ui.get_fav_artists()),
            7 => (self.ui.get_recent_albums(), self.ui.get_recent_artists()),
            _ => (self.ui.get_album_rows(), self.ui.get_artist_rows()),
        };
        let (album_changes, artist_changes) = {
            let coll = self.collections.lock().unwrap_or_else(|e| e.into_inner());
            let state_of = |id: &str| -> i32 {
                let Some((_, _, ids, _, _)) = coll.get(id) else {
                    return 0;
                };
                if ids.is_empty() {
                    return 0;
                }
                let hits = ids
                    .iter()
                    .filter(|id| selected.contains(id.as_str()))
                    .count();
                if hits == 0 {
                    0
                } else if hits == ids.len() {
                    2
                } else {
                    1
                }
            };
            let mut album_changes = Vec::new();
            for index in 0..albums.row_count() {
                if let Some(mut row) = albums.row_data(index) {
                    let state = state_of(row.id.as_str());
                    if row.selected != state {
                        row.selected = state;
                        album_changes.push((index, row));
                    }
                }
            }
            let mut artist_changes = Vec::new();
            for index in 0..artists.row_count() {
                if let Some(mut row) = artists.row_data(index) {
                    if row.is_head {
                        continue;
                    }
                    let state = state_of(row.id.as_str());
                    if row.selected != state {
                        row.selected = state;
                        artist_changes.push((index, row));
                    }
                }
            }
            (album_changes, artist_changes)
        };
        for (index, row) in album_changes {
            let _ = albums.set_row_data(index, row);
        }
        for (index, row) in artist_changes {
            let _ = artists.set_row_data(index, row);
        }
    }

    /// 分组勾选框：整组未全选则补齐全组，已全选则整组取消（原版 checkbox change 语义）。
    fn toggle_group_selection(&self, view: i32, id: &str) {
        let members = {
            let coll = self.collections.lock().unwrap_or_else(|e| e.into_inner());
            coll.get(id).map(|(_, _, ids, _, _)| ids.clone())
        };
        let Some(members) = members else { return };
        if members.is_empty() {
            return;
        }
        let view = self.library_view(view);
        {
            let mut lib = self.lib();
            if !lib.bulk {
                return;
            }
            let all = members.iter().all(|item| lib.selection.has(item));
            for item in &members {
                lib.selection.set(item, !all);
            }
        }
        self.sync_selection_rows(view);
    }

    /// 勾选变化后只改受影响行的 selected，不重建整表（重建会丢滚动位置）。
    fn sync_selection_rows(&self, view: i32) {
        let model = self.rows_model(view);
        let changes: Vec<(usize, TrackRow)> = {
            let lib = self.lib();
            (0..model.row_count())
                .filter_map(|index| {
                    let mut row = model.row_data(index)?;
                    let selected = lib.bulk && lib.selection.has(row.id.as_str());
                    if row.selected == selected {
                        None
                    } else {
                        row.selected = selected;
                        Some((index, row))
                    }
                })
                .collect()
        };
        for (index, row) in changes {
            let _ = model.set_row_data(index, row);
        }
        self.sync_selection_ui(view);
    }

    /// 播放曲目变化：只改旧 / 新两行的 playing 标记（各列表就地更新，不重建整表）。
    /// 歌单详情的可见列表是 `collection_display_rows`（比逻辑行多 4 条 hero 占位），
    /// 只刷 `collection_rows` 会让歌单页的均衡条/高亮停在旧状态（S027），两份都要刷。
    fn sync_playing_rows(&self, current: Option<&str>) {
        for model in [
            self.ui.get_tracks(),
            self.ui.get_fav_rows(),
            self.ui.get_recent_rows(),
            self.ui.get_collection_rows(),
            self.ui.get_collection_display_rows(),
            self.ui.get_rank_rows(),
        ] {
            let changes: Vec<(usize, TrackRow)> = (0..model.row_count())
                .filter_map(|index| {
                    let mut row = model.row_data(index)?;
                    let playing = current == Some(row.id.as_str());
                    if row.playing == playing {
                        None
                    } else {
                        row.playing = playing;
                        Some((index, row))
                    }
                })
                .collect();
            for (index, row) in changes {
                let _ = model.set_row_data(index, row);
            }
        }
    }

    /// 排序下拉：当前分类的字段序号、显示名、方向箭头，以及七项的「名称 + 说明」
    /// （「默认排序」的说明随分类变：最近播放是「最近播放的在前」）。
    fn sync_sort_ui(&self, collection: Collection) {
        let sort = self.lib().sort[collection.index()];
        self.ui.set_sort_field(sort.index());
        self.ui.set_sort_label(sort.label().into());
        self.ui.set_sort_desc(sort.descending());
        let options: Vec<SortOption> = SortKey::ALL
            .iter()
            .map(|key| SortOption {
                index: key.index(),
                label: key.label().into(),
                hint: key.hint(collection == Collection::Recent).into(),
            })
            .collect();
        self.ui
            .set_sort_options(ModelRc::new(VecModel::from(options)));
    }

    /// 「显示列」面板的四项与曲目表的四个列开关。
    fn sync_column_ui(&self) {
        let columns = self.lib().columns.clone();
        let options: Vec<ColumnOption> = Column::ALL
            .iter()
            .map(|column| ColumnOption {
                index: Column::ALL.iter().position(|c| c == column).unwrap_or(0) as i32,
                label: column.label().into(),
                on: columns.contains(column),
            })
            .collect();
        self.ui
            .set_column_options(ModelRc::new(VecModel::from(options)));
        let has = |column: Column| columns.contains(&column);
        // S121 验收辅助：SONORA_SLINT_COLS=1 强制勾满四个可选列（窄窗核对横滚，不写回配置）
        let forced = std::env::var("SONORA_SLINT_COLS").as_deref() == Ok("1");
        self.ui.set_show_genre(has(Column::Genre) || forced);
        self.ui.set_show_year(has(Column::Year) || forced);
        self.ui.set_show_format(has(Column::Format) || forced);
        self.ui.set_show_rating(has(Column::Rating) || forced);
    }

    /// 按当前生效的行下标渲染歌词模型；翻译行作为第二行显示。
    /// 歌词玻璃面板：打开并同步行模型（原版 #lyrics-panel）。
    fn open_lyrics_panel(&self) {
        let mode = Settings::load(&self.db).lyric_mode;
        self.ui
            .set_panel_lyric_mode(if mode == "original" { 0 } else { 1 });
        let has_lyrics = self
            .lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !has_lyrics {
            self.notify("当前歌曲没有歌词");
        }
        self.ui.set_lyrics_panel_open(true);
        self.ui.set_queue_open(false);
        self.sync_lyrics_panel();
    }

    /// 面板行模型 + 「回到当前句」可见性 + 下载按钮可用性。
    fn sync_lyrics_panel(&self) {
        if !self.ui.get_lyrics_panel_open() {
            return;
        }
        let active = *self.active_line.lock().unwrap_or_else(|e| e.into_inner());
        let rows = self.lyric_rows(active);
        // 滚动离开当前句时给「回到当前句」；这里用「当前句不在可视中段」的粗判：
        // 有活动行且行数超过一屏（>14）时才需要回跳。
        let return_visible = active.is_some() && rows.len() > 14;
        self.ui.set_panel_return_visible(return_visible);
        self.ui.set_panel_active(active.map(|i| i as i32).unwrap_or(-1));
        self.ui
            .set_panel_downloadable(sonora_core::plugins::available());
        self.ui.set_panel_lines(ModelRc::new(VecModel::from(rows)));
    }

    /// 面板语言切换：原文 ⇄ 原文 + 翻译（与设置页同一个 lyric_mode）。
    fn panel_toggle_mode(&self) {
        // #37：与全屏「译」按钮共用同一套状态与键名（bilingual/original），
        // 之前这里写 "translation"、另一处写 "bilingual"，互相覆盖会误关歌词。
        let on = !self.ui.get_lyric_translation();
        self.set_lyric_translation(on);
        self.ui.set_panel_lyric_mode(if on { 1 } else { 0 });
    }

    /// 面板里点某一行：跳到那一句（原版 seek 到该行时间）。
    fn panel_activate(&self, index: i32) {
        let start = {
            let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|lyrics| {
                lyrics
                    .lines
                    .get(index.max(0) as usize)
                    .map(|line| line.time_ms)
            })
        };
        let Some(start) = start else { return };
        self.engine.send(EngineCommand::Seek(start));
    }

    /// ↑↓ 逐句（keys.008）：在当前活动行基础上前后跳一句。
    fn panel_step(&self, delta: i32) {
        let (current, total) = {
            let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(lyrics) => (
                    *self.active_line.lock().unwrap_or_else(|e| e.into_inner()),
                    lyrics.lines.len(),
                ),
                None => (None, 0),
            }
        };
        if total == 0 {
            return;
        }
        let base = current.unwrap_or(0) as i32;
        let target = (base + delta).clamp(0, total as i32 - 1);
        self.panel_activate(target);
        self.notify(&format!("第 {} / {} 句", target + 1, total));
    }

    /// 回到当前句：把面板滚到活动行（Rust 侧只重推模型，滚动由 Slint 侧按 active 定位）。
    fn panel_return_current(&self) {
        let active = *self.active_line.lock().unwrap_or_else(|e| e.into_inner());
        if active.is_none() {
            self.notify("还没有播放到歌词");
            return;
        }
        self.sync_lyrics_panel();
    }

    fn lyric_rows(&self, active: Option<usize>) -> Vec<LyricRow> {
        let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lyrics) = guard.as_ref() else {
            return Vec::new();
        };
        let total = lyrics.lines.len();
        // 副轨按时间戳配对（不按下标）：独立时间轴行数不一致时也不会整体错位。
        // romaji-on 决定副轨填罗马音还是译文；两条轨独立，切换不必重载歌词。
        let romaji_on = self.ui.get_lyric_romaji();
        let pairs = if romaji_on {
            self.romaji_pairs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            self.lyric_pairs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        };
        lyrics
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let secondary = if romaji_on {
                    lyrics::romaji_for(lyrics, &pairs, index)
                } else {
                    lyrics::translation_for(lyrics, &pairs, index)
                }
                .to_string();
                // 行内进度需要「本行 → 下一行」的窗口；末行按 +4s 兜底，
                // 与原版 lineTiming 的 end 计算同口径（不跨长间奏拉伸）。
                let start = line.time_ms as i32;
                let next = lyrics
                    .lines
                    .get(index + 1)
                    .map(|item| item.time_ms as i32)
                    .filter(|next| *next > start)
                    .unwrap_or(start + 4000);
                // 逐字时间轴只给当前生效那一行算：整列 400 行 × 每字一只 Text 没必要，
                // 非活动行也不画逐字层（切行时整份模型会重建）。
                let words = if active == Some(index) {
                    line_words(lyrics, index)
                } else {
                    Vec::new()
                };
                // 落川竖排与信笺断句都要逐字时间轴；非活动行原本不建 words，
                // 这里只为「当前句 ±1」临时算一份，不进模型（性能同原版口径）。
                let primary = line.text.trim();
                let v_chars = river_segments(primary);
                let v_translation = river_segments(&secondary);
                // 中文译文要 CJK 直立竖列：逐段用换行连成串，交给 Slint 的
                // 多行 Text 渲染（Latin 主句走旋转 90° 的 sideways 列）。
                let v_tr_vertical = v_translation.join("\n");
                let split = if active == Some(index) {
                    letter_split_at(primary, &words)
                } else {
                    -1
                };
                LyricRow {
                    index: index as i32,
                    text: primary.to_string().into(),
                    translation: secondary.into(),
                    active: active == Some(index),
                    synced: lyrics.is_synced,
                    start_ms: start,
                    next_ms: next,
                    chars: primary.chars().count() as i32,
                    words: ModelRc::new(VecModel::from(words)),
                    v_chars: ModelRc::new(VecModel::from(
                        v_chars.into_iter().map(slint::SharedString::from).collect::<Vec<_>>(),
                    )),
                    v_translation: ModelRc::new(VecModel::from(
                        v_translation
                            .into_iter()
                            .map(slint::SharedString::from)
                            .collect::<Vec<_>>(),
                    )),
                    v_tr_vertical: slint::SharedString::from(v_tr_vertical),
                    letter_split: split,
                }
            })
            .take(total)
            .collect()
    }

    /// 歌词时钟：与 core 的 active_line_index 同口径（position + offset - user_delay）。
    fn lyric_clock(&self, position_ms: u64) -> i32 {
        let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lyrics) = guard.as_ref() else {
            return position_ms as i32;
        };
        (position_ms as i64 + lyrics.offset_ms - lyrics.user_delay_ms).max(0) as i32
    }

    /// 听歌页状态标签：「原生逐字 / 模拟逐字 / 行高亮 · 延迟 ±0.x 秒」
    fn lyric_timing_label(&self) -> String {
        let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .map(|lyrics| self.timing_label_for(lyrics))
            .unwrap_or_default()
    }

    /// S062/S064：桌面歌词 16ms 连续同步（原版 render 的变化感知 rAF）。
    /// 行文本/译文按活动行；已唱进度按逐字时间轴平滑累计（smoothstep），
    /// 让 Slint 侧按宽度连续裁切渐变，长行按进度横向滚动把末尾字带入视野。
    fn update_desktop_lyrics(&self, position_ms: u64, playing: bool, fallback_title: &str) {
        if !self.desktop_shown.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        // 原版 desktop-lyrics.js:211 `if (lowRefresh()) { setTimeout(tick, 120) }`：
        // 「降低桌面歌词刷新率」是约 8fps 的极限省电档，只降桌面歌词窗，
        // 主窗逐字高亮仍走 16ms 时钟。Slint 版此前开关只落盘 + 写 UI 属性，
        // 这里补上实际节流（整段重算：pairs clone / 逐字权重 / 竖版预排版）。
        if self.ui.get_lyric_low_refresh() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let last = self
                .desktop_paint_ms
                .load(std::sync::atomic::Ordering::Relaxed);
            if now.saturating_sub(last) < 120 {
                return;
            }
            self.desktop_paint_ms
                .store(now, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.desktop_paint_ms
                .store(0, std::sync::atomic::Ordering::Relaxed);
        }
        let clock = self.lyric_clock(position_ms) as i64;
        let romaji_on = self.ui.get_lyric_romaji();
        let (line, translation, has_translation, progress, words) = {
            let lyrics_guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            let active = *self.active_line.lock().unwrap_or_else(|e| e.into_inner());
            let pairs = if romaji_on {
                self.romaji_pairs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            } else {
                self.lyric_pairs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            };
            let has_translation = lyrics_guard.as_ref().is_some_and(|lyrics| {
                pairs.iter().enumerate().any(|(index, slot)| {
                    slot.is_some()
                        && if romaji_on {
                            !lyrics::romaji_for(lyrics, &pairs, index).is_empty()
                        } else {
                            !lyrics::translation_for(lyrics, &pairs, index).is_empty()
                        }
                })
            });
            match (lyrics_guard.as_ref(), active) {
                (Some(lyrics), Some(index)) => {
                    let text = lyrics
                        .lines
                        .get(index)
                        .map(|line| line.text.trim().to_string())
                        .unwrap_or_default();
                    let translation = if romaji_on {
                        lyrics::romaji_for(lyrics, &pairs, index)
                    } else {
                        lyrics::translation_for(lyrics, &pairs, index)
                    }
                    .to_string();
                    let line_mode = self.ui.get_word_mode() == "整行高亮";
                    let word_gradient = self.ui.get_lyric_gradient();
                    // 竖版逐词高亮与横版共用同一份逐字时间轴；整行模式 / 关闭逐字渐变退化为整句点亮。
                    let words: Vec<LyricWord> = if !word_gradient || line_mode {
                        Vec::new()
                    } else {
                        line_words(lyrics, index)
                    };
                    let progress = if words.is_empty() {
                        1.0f32
                    } else {
                        let weights: Vec<f64> = words
                            .iter()
                            .map(|word| {
                                word.text
                                    .chars()
                                    .map(|c| {
                                        let mut buf = [0u8; 4];
                                        character_weight(c.encode_utf8(&mut buf))
                                    })
                                    .sum::<f64>()
                            })
                            .collect();
                        let total: f64 = weights.iter().sum();
                        if total <= 0.0 {
                            1.0
                        } else {
                            let t = clock.max(0) as f64;
                            let mut acc = 0.0f64;
                            let mut done = 0.0f64;
                            for (i, word) in words.iter().enumerate() {
                                let start = word.start_ms as f64;
                                let end = (word.start_ms + word.dur_ms) as f64;
                                if t >= end {
                                    acc += weights[i];
                                    done = acc;
                                } else if t > start {
                                    let p = ((t - start) / (end - start).max(1.0))
                                        .clamp(0.0, 1.0);
                                    let s = p * p * (3.0 - 2.0 * p);
                                    done = acc + weights[i] * s;
                                    break;
                                } else {
                                    done = acc;
                                    break;
                                }
                            }
                            (done / total).clamp(0.0, 1.0) as f32
                        }
                    };
                    (text, translation, has_translation, progress, words)
                }
                (Some(lyrics), None) => {
                    let text = if lyrics.is_synced {
                        // 前奏/活动行之前：原版显示一个音符占位
                        "♪".to_string()
                    } else {
                        "纯文本歌词 · 返回主窗阅读整首".to_string()
                    };
                    (text, String::new(), has_translation, 0.0f32, Vec::new())
                }
                _ => {
                    let title = if fallback_title.trim().is_empty() {
                        "暂无播放".to_string()
                    } else {
                        fallback_title.to_string()
                    };
                    (title, String::new(), has_translation, 0.0f32, Vec::new())
                }
            }
        };
        let guard = self.desktop.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(window) = guard.as_ref() {
            if window.get_line().as_str() != line {
                window.set_line(line.as_str().into());
            }
            if window.get_translation().as_str() != translation {
                window.set_translation(translation.as_str().into());
            }
            if window.get_playing() != playing {
                window.set_playing(playing);
            }
            if window.get_has_translation() != has_translation {
                window.set_has_translation(has_translation);
            }
            if (window.get_sung_progress() - progress).abs() > 0.0004 {
                window.set_sung_progress(progress);
            }
            if window.get_layout_mode() == 1 {
                self.update_desktop_vertical(window, clock, &line, &translation, &words);
            }
        }
    }

    /// 竖版桌面歌词（原版 `vertical-rl` 真竖排）。
    /// 行 / 译文 / 词边界 / 样式 / DPI 变化时用 Skia 重新预排位图；其余帧只推逐词进度与纵向滚动。
    fn update_desktop_vertical(
        &self,
        window: &DesktopLyrics,
        clock: i64,
        line: &str,
        translation: &str,
        words: &[LyricWord],
    ) {
        use std::hash::{Hash, Hasher};
        let scale = window.window().scale_factor().max(0.5) as f32;
        let font_size = window.get_lyric_size();
        let translation_size = (font_size * 0.55).clamp(12.0, 24.0);
        let show_translation = window.get_show_translation() && !translation.is_empty();
        let word_texts: Vec<String> = words.iter().map(|w| w.text.to_string()).collect();

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        line.hash(&mut hasher);
        translation.hash(&mut hasher);
        show_translation.hash(&mut hasher);
        font_size.to_bits().hash(&mut hasher);
        scale.to_bits().hash(&mut hasher);
        for text in &word_texts {
            text.hash(&mut hasher);
        }
        let unsung = window.get_unsung();
        let sung0 = window.get_sung_0();
        let sung1 = window.get_sung_1();
        let sung2 = window.get_sung_2();
        let outline = window.get_outline_color();
        let outline_w = window.get_outline_width();
        let angle = window.get_gradient_angle();
        let sung_gradient = window.get_sung_gradient();
        let shadow = window.get_text_shadow();
        let translation_color = window.get_translation_color();
        let translation_follow = window.get_translation_follow();
        for c in [unsung, sung0, sung1, sung2, outline, translation_color] {
            c.red().hash(&mut hasher);
            c.green().hash(&mut hasher);
            c.blue().hash(&mut hasher);
            c.alpha().hash(&mut hasher);
        }
        outline_w.to_bits().hash(&mut hasher);
        angle.hash(&mut hasher);
        sung_gradient.hash(&mut hasher);
        shadow.hash(&mut hasher);
        translation_follow.hash(&mut hasher);
        let key = hasher.finish();

        let c4 = desktop_vertical::color4;
        let style = desktop_vertical::VStyle {
            font_size,
            translation_size,
            unsung: c4(unsung),
            sung: [c4(sung0), c4(sung1), c4(sung2)],
            sung_gradient,
            gradient_angle: angle as f32,
            outline: c4(outline),
            outline_width: outline_w,
            shadow,
            translation: c4(translation_color),
            translation_follow,
            scale,
        };

        let mut cache = self
            .desktop_vertical
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.as_ref().map(|c| c.key != key).unwrap_or(true) {
            let art =
                desktop_vertical::render(line, translation, &word_texts, show_translation, &style);
            let rows: Vec<DesktopWordLayer> = art
                .orig_words
                .iter()
                .map(|w| DesktopWordLayer {
                    top: w.top,
                    height: w.height,
                    progress: 0.0,
                    image: w.image.clone(),
                })
                .collect();
            let spans = art.word_spans.clone();
            let count = rows.len();
            let model = std::rc::Rc::new(slint::VecModel::from(rows));
            window.set_v_orig_base(art.orig_base);
            window.set_v_orig_w(art.orig_w);
            window.set_v_orig_h(art.orig_h);
            window.set_v_orig_words(slint::ModelRc::from(model.clone()));
            window.set_v_trans_image(art.trans_image.unwrap_or_default());
            window.set_v_trans_w(art.trans_w);
            window.set_v_trans_h(art.trans_h);
            window.set_v_orig_scroll(0.0);
            window.set_v_trans_scroll(0.0);
            *cache = Some(VerticalDesktopCache {
                key,
                model,
                words: art.orig_words,
                spans,
                orig_h: art.orig_h,
                trans_h: art.trans_h,
                progress: vec![-1.0; count],
                orig_scroll: 0.0,
                trans_scroll: 0.0,
            });
        }
        let Some(cached) = cache.as_mut() else {
            return;
        };

        // 逐词进度：原版 wordProgress = smoothstep((t - start) / dur)。
        // 整行模式 / 无时间轴时构建期只有单个伪词，整句一次点亮（progress 恒 1）。
        let n = cached.words.len();
        if words.is_empty() {
            if cached.progress.iter().any(|p| *p < 0.999) {
                for i in 0..n {
                    Self::v_set_layer_progress(cached, i, 1.0);
                    cached.progress[i] = 1.0;
                }
            }
        } else {
            for (i, word) in words.iter().enumerate() {
                if i >= n {
                    break;
                }
                let start = word.start_ms as f64;
                let end = (word.start_ms + word.dur_ms) as f64;
                let p = ((clock as f64 - start) / (end - start).max(1.0)).clamp(0.0, 1.0);
                let eased = (p * p * (3.0 - 2.0 * p)) as f32;
                if (cached.progress[i] - eased).abs() > 0.0005
                    || (eased >= 1.0 && cached.progress[i] < 1.0)
                {
                    Self::v_set_layer_progress(cached, i, eased);
                    cached.progress[i] = eased;
                }
            }
        }

        // 纵向滚动：原版 target = max(0, word.offsetTop - line.clientHeight * .45)，
        // 浏览器按 scrollHeight - clientHeight 自动 clamp；译文列按原文列滚动比例跟随。
        let size = window.window().size();
        let view_h = (size.height as f32 / scale - 63.0).max(0.0);
        let current = if words.is_empty() {
            0
        } else {
            words
                .iter()
                .position(|w| (w.start_ms as i64 + w.dur_ms as i64) > clock)
                .unwrap_or(words.len().saturating_sub(1))
        };
        let word_top = cached.spans.get(current).map(|s| s.0).unwrap_or(0.0);
        let orig_max = (cached.orig_h - view_h).max(0.0);
        let orig_scroll = (word_top - view_h * 0.45).clamp(0.0, orig_max);
        let trans_max = (cached.trans_h - view_h).max(0.0);
        let trans_scroll = if orig_max > 0.0 {
            orig_scroll / orig_max * trans_max
        } else {
            0.0
        };
        if (cached.orig_scroll - orig_scroll).abs() > 0.01 {
            cached.orig_scroll = orig_scroll;
            window.set_v_orig_scroll(orig_scroll);
        }
        if (cached.trans_scroll - trans_scroll).abs() > 0.01 {
            cached.trans_scroll = trans_scroll;
            window.set_v_trans_scroll(trans_scroll);
        }
    }

    fn v_set_layer_progress(cached: &mut VerticalDesktopCache, index: usize, progress: f32) {
        let Some(word) = cached.words.get(index) else {
            return;
        };
        cached.model.set_row_data(
            index,
            DesktopWordLayer {
                top: word.top,
                height: word.height,
                progress,
                image: word.image.clone(),
            },
        );
    }

    fn sync_lyrics(&self, track: &Track) {
        let loaded = lyrics::load_for_record(&self.data_dir, track);
        let hint = match &loaded {
            Some(l) if l.is_synced => "",
            Some(_) => "纯文本歌词 · 无时间轴",
            None => "暂无歌词",
        };
        self.ui.set_lyric_empty(hint.into());
        // 译文 / 罗马音各自按时间戳配对算一次，面板与桌面歌词共用；
        // 「译」「音」按钮分别按「真的有句子配上该轨」置灰。
        let pairs = loaded
            .as_ref()
            .map(lyrics::translation_pairs)
            .unwrap_or_default();
        let romaji_pairs = loaded
            .as_ref()
            .map(lyrics::romaji_pairs)
            .unwrap_or_default();
        let has_translation = loaded.as_ref().is_some_and(|l| {
            (0..l.lines.len()).any(|index| !lyrics::translation_for(l, &pairs, index).is_empty())
        });
        let has_romaji = loaded.as_ref().is_some_and(|l| {
            (0..l.lines.len()).any(|index| !lyrics::romaji_for(l, &romaji_pairs, index).is_empty())
        });
        {
            let mut guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            *guard = loaded;
            if let Some(lyrics) = guard.as_ref() {
                self.ui
                    .set_lyric_delay((lyrics.user_delay_ms.clamp(-30_000, 30_000)) as i32);
                self.ui
                    .set_lyric_delay_text(delay_text(lyrics.user_delay_ms).into());
            } else {
                self.ui.set_lyric_delay(0);
                self.ui.set_lyric_delay_text("0.0 秒".into());
            }
            *self.lyric_pairs.lock().unwrap_or_else(|e| e.into_inner()) = pairs;
            *self.romaji_pairs.lock().unwrap_or_else(|e| e.into_inner()) = romaji_pairs;
        }
        self.ui.set_lyric_translation_available(has_translation);
        self.ui.set_lyric_romaji_available(has_romaji);
        self.ui
            .set_plugins_ok(sonora_core::plugins::available());
        let rows = self.lyric_rows(None);
        self.ui
            .set_lyric_lines(ModelRc::new(VecModel::from(rows)));
        self.ui.set_lyric_active(-1);
        self.ui.set_lyric_timing_label(self.lyric_timing_label().into());
        *self.active_line.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.sync_lyric_versions(track);
    }

    /// 已保存歌词版本 → 监听页「歌词设置」面板里的版本列表（切换 / 删除）。
    fn sync_lyric_versions(&self, track: &Track) {
        let index = lyrics::versions::load_index(&self.data_dir, &track.id);
        let active = index.active_key.clone();
        let mut rows: Vec<LyricVersionRow> = Vec::new();
        // 本地文件歌词作为可选的一项（active_key == "local" 或未显式选择时高亮本地）
        rows.push(LyricVersionRow {
            key: "local".into(),
            label: "本地文件歌词".into(),
            active: active.as_deref().map(|k| k == "local").unwrap_or(true),
        });
        for version in &index.versions {
            rows.push(LyricVersionRow {
                key: version.key.clone().into(),
                label: version.label.clone().into(),
                active: active.as_deref() == Some(version.key.as_str()),
            });
        }
        self.ui.set_lyric_versions(ModelRc::new(VecModel::from(rows)));
    }

    /// 听歌页提示条：与引擎 notice 共用右下角那条 toast（不经过 tick_notice 的去重）。
    fn notify(&self, text: &str) {
        self.toast_push("info", text);
    }

    /// 错误提示：红描边卡片，停留 8 秒（原版 kind=error 的停留时长）。
    fn notify_err(&self, text: &str) {
        self.toast_push("error", text);
    }

    /// 入队（任意线程可调）；界面模型由 tick 的 tick_toasts 统一重建。
    fn toast_push(&self, kind: &'static str, text: &str) {
        self.toasts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(kind, text);
    }

    /// toast 队列 → UI 模型：到期扫描 + 4 条可见 + 折叠计数 + backlog。
    /// 每 tick 跑，内容没变时跳过 set（模型重建会打断卡片淡入动画）。
    fn tick_toasts(&self) {
        let snapshot = {
            let mut state = self.toasts.lock().unwrap_or_else(|e| e.into_inner());
            state.expire();
            let visible_start = state.entries.len().saturating_sub(TOAST_VISIBLE_LIMIT);
            let row_of = |entry: &ToastEntry| ToastRow {
                seq: entry.seq as i32,
                text: entry.text.clone().into(),
                count: entry.count as i32,
                kind: entry.kind.into(),
            };
            let rows: Vec<ToastRow> =
                state.entries[visible_start..].iter().map(&row_of).collect();
            let mut backlog: Vec<ToastRow> = state
                .entries
                .iter()
                .chain(state.archive.iter().rev())
                .map(&row_of)
                .collect();
            backlog.reverse();
            backlog.truncate(TOAST_RETAIN_LIMIT);
            let folded = state.entries.len().saturating_sub(TOAST_VISIBLE_LIMIT);
            let key = format!(
                "{}|{}|{}",
                rows.iter()
                    .map(|row| format!("{}:{}:{}:{}", row.seq, row.text, row.count, row.kind))
                    .collect::<Vec<_>>()
                    .join(","),
                folded,
                backlog
                    .iter()
                    .map(|row| format!("{}:{}:{}", row.seq, row.text, row.count))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            if key == state.last_key {
                return;
            }
            state.last_key = key;
            (rows, folded, backlog)
        };
        let (rows, folded, backlog) = snapshot;
        self.ui.set_toast_rows(ModelRc::new(VecModel::from(rows)));
        self.ui.set_toast_folded(folded as i32);
        self.ui.set_toast_backlog(ModelRc::new(VecModel::from(backlog)));
    }

    /// 当前播放曲目（歌词校准 / 来源 / 导出都要按 id 定位）。
    fn now_track(&self) -> Option<Track> {
        let guard = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.track.clone()
    }

    /// 当前歌词偏移的读数文本（桌面歌词窗控制条用）。
    fn lyric_delay_text(&self) -> String {
        let ms = self
            .lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|l| l.user_delay_ms)
            .unwrap_or(0);
        delay_text(ms)
    }

    /// 歌词时间校准：±0.1s 步进，写盘在后台线程，UI 只更新读数。
    /// 与 Tauri 版 adjust_lyrics_delay 同语义（±30 秒、即时保存、保留原延迟）。
    fn adjust_lyrics_delay(&self, delta_ms: i64) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        let current = {
            let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|l| l.user_delay_ms).unwrap_or(0)
        };
        if current == 0
            && self
                .lyrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
        {
            self.notify("当前歌曲没有歌词");
            return;
        }
        let next = (current + delta_ms).clamp(-30_000, 30_000);
        if next == current {
            return;
        }
        // 先改内存里的副本：读数与行高亮立刻跟着走，不等写盘
        {
            let mut guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(lyrics) = guard.as_mut() {
                lyrics.user_delay_ms = next;
            }
        }
        self.ui.set_lyric_delay(next as i32);
        self.ui.set_lyric_delay_text(delay_text(next).into());
        self.ui.set_lyric_timing_label(self.lyric_timing_label().into());
        // 不重建整屏歌词：只把活动行缓存清掉，下一次 tick 按新延迟重算。
        // （长按连发时每秒 8 次重建模型会让整列闪动）
        *self.active_line.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let position = self
            .engine
            .state
            .lock()
            .map(|state| state.position_ms)
            .unwrap_or(0);
        let clock = self.lyric_clock(position);
        self.ui.set_lyric_clock(clock);

        let data_dir = self.data_dir.clone();
        let reload = self.lyrics_reload.clone();
        std::thread::spawn(move || {
            let _guard = match lyrics::WRITE_LOCK.lock() {
                Ok(guard) => guard,
                Err(error) => error.into_inner(),
            };
            let Some(mut lyrics) = lyrics::load_for_record(&data_dir, &track) else {
                return;
            };
            lyrics.user_delay_ms = next;
            match lyrics::save_for_record(&data_dir, &track, &lyrics) {
                Ok(_) => reload.store(true, std::sync::atomic::Ordering::Relaxed),
                Err(error) => eprintln!("歌词延迟写入失败：{error}"),
            }
        });
    }

    /// 归零：一次性把延迟写 0。
    fn reset_lyrics_delay(&self) {
        let current = self
            .lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|l| l.user_delay_ms)
            .unwrap_or(0);
        if current != 0 {
            self.adjust_lyrics_delay(-current);
        }
    }

    /// 导出歌词到音频同目录（`<文件名>.lrc`，重名时 `.sonora.lrc`）。
    fn export_lyrics(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        let text = {
            let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(lyrics) if !lyrics.lines.is_empty() => lyrics::to_lrc(lyrics),
                _ => {
                    self.notify("当前歌曲没有歌词可导出");
                    return;
                }
            }
        };
        let stem = std::path::Path::new(&track.path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "lyrics".into());
        let target = dialog_dirs::dialog(&self.db, dialog_dirs::LYRICS_EXPORT)
            .set_title("导出歌词")
            .set_file_name(format!("{stem}.lrc"))
            .add_filter("LRC 歌词", &["lrc"])
            .save_file();
        let Some(target) = target else { return };
        match std::fs::write(&target, text) {
            Ok(_) => {
                dialog_dirs::remember(&self.db, dialog_dirs::LYRICS_EXPORT, &target);
                self.notify(&format!("歌词已导出：{}", target.display()));
            }
            Err(error) => self.notify(&format!("导出失败：{error}")),
        }
    }

    // ── 工具弹层：标签编辑器 / 片段剪取 / 频谱报告 / 分享图 ─────────────

    /// 打开标签编辑器：先读文件标签（只读文件也能查看）。
    fn open_tag_editor(&self) {
        let Some(track) = self.menu_track().or_else(|| self.now_track()) else {
            self.notify("请先选中一首歌曲");
            return;
        };
        let path = PathBuf::from(&track.path);
        let snapshot = sonora_core::tag_tools::storage::inspect(&path);
        let (writable, reason) = match &snapshot {
            Ok(snap) => (snap.writable, snap.reason.clone()),
            Err(error) => (false, Some(error.clone())),
        };
        // S128：作曲/曲目号/碟号/歌词直接读文件（曲库模型不带这些字段）
        let (composer, track_no, disc_no, lyrics) = match &snapshot {
            Ok(snap) => (
                snap.composer.clone().unwrap_or_default(),
                snap.track_no.map(|v| v.to_string()).unwrap_or_default(),
                snap.disc_no.map(|v| v.to_string()).unwrap_or_default(),
                snap.lyrics.clone().unwrap_or_default(),
            ),
            Err(_) => (String::new(), String::new(), String::new(), String::new()),
        };
        *self.tag_draft.lock().unwrap_or_else(|e| e.into_inner()) = Some(TagDraft {
            id: track.id.clone(),
            path: track.path.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            album_artist: track.album_artist.clone(),
            genre: track.genre.clone(),
            year: track.year.map(|v| v.to_string()).unwrap_or_default(),
            composer,
            track_no,
            disc_no,
            lyrics_original: match &snapshot {
                Ok(snap) => snap.lyrics.clone(),
                Err(_) => None,
            },
            lyrics,
        });
        self.ui.set_tag_file(
            std::path::Path::new(&track.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| track.path.clone())
                .into(),
        );
        self.ui.set_tag_writable(writable);
        self.ui.set_tag_saving(false);
        self.ui.set_tag_status(
            match &reason {
                Some(why) => format!("不可写：{why}"),
                None => "标题/歌手/专辑/专辑歌手/风格/年份/作曲/曲目号/碟号/歌词都能改；歌词框可直接粘贴 LRC，保存会先备份原标签。".into(),
            }
            .into(),
        );
        self.sync_tag_fields();
        self.ui.set_tag_open(true);
    }

    /// 草稿 → 弹层字段模型。
    fn sync_tag_fields(&self) {
        let draft = self.tag_draft.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(draft) = draft else { return };
        let fields = vec![
            TagFieldItem {
                key: "title".into(),
                label: "标题".into(),
                value: draft.title.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "artist".into(),
                label: "歌手".into(),
                value: draft.artist.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "album".into(),
                label: "专辑".into(),
                value: draft.album.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "album_artist".into(),
                label: "专辑歌手".into(),
                value: draft.album_artist.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "genre".into(),
                label: "风格".into(),
                value: draft.genre.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "year".into(),
                label: "年份".into(),
                value: draft.year.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "composer".into(),
                label: "作曲".into(),
                value: draft.composer.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "track_no".into(),
                label: "曲目号".into(),
                value: draft.track_no.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "disc_no".into(),
                label: "碟号".into(),
                value: draft.disc_no.into(),
                multiline: false,
            },
            TagFieldItem {
                key: "lyrics".into(),
                label: "歌词（可直接粘贴 LRC）".into(),
                value: draft.lyrics.into(),
                multiline: true,
            },
        ];
        self.ui.set_tag_fields(ModelRc::new(VecModel::from(fields)));
    }

    /// 编辑一个字段（草稿内联改）。
    fn tag_edit(&self, key: &str, value: &str) {
        let mut guard = self.tag_draft.lock().unwrap_or_else(|e| e.into_inner());
        let Some(draft) = guard.as_mut() else { return };
        let text = value.trim().to_string();
        match key {
            "title" => draft.title = text,
            "artist" => draft.artist = text,
            "album" => draft.album = text,
            "album_artist" => draft.album_artist = text,
            "genre" => draft.genre = text,
            "year" => draft.year = text,
            "composer" => draft.composer = text,
            "track_no" => draft.track_no = text,
            "disc_no" => draft.disc_no = text,
            // 歌词不 trim 前后空白行由用户自行控制，但行尾统一化避免脏数据
            "lyrics" => draft.lyrics = value.replace("\r\n", "\n"),
            _ => {}
        }
    }

    /// 写回标签：safe_edit（复制-校验-备份事务），完成后重读曲库。
    fn tag_save(self: &Arc<Self>) {
        let draft = self.tag_draft.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(draft) = draft else { return };
        let path = PathBuf::from(&draft.path);
        self.ui.set_tag_saving(true);
        self.ui.set_tag_status("正在写入标签…".into());
        let basic = sonora_core::tag_tools::storage::BasicTag {
            title: draft.title.clone(),
            artist: draft.artist.clone(),
            album: draft.album.clone(),
            album_artist: draft.album_artist.clone(),
            genre: draft.genre.clone(),
            year: draft.year.trim().parse::<u32>().ok(),
            // S128：作曲 + 曲目号/碟号（空串/0 = 清除；非法数字忽略不覆盖）
            composer: draft.composer.clone(),
            track_no: draft.track_no.trim().parse::<u32>().ok(),
            disc_no: draft.disc_no.trim().parse::<u32>().ok(),
        };
        let lyrics_changed = draft.lyrics_original.as_deref() != Some(draft.lyrics.as_str());
        let lyrics_write = if draft.lyrics.trim().is_empty() {
            None
        } else {
            Some(draft.lyrics.clone())
        };
        let result = sonora_core::tag_tools::storage::safe_edit(&path, |tag| {
            sonora_core::tag_tools::storage::apply_basic(tag, &basic)?;
            // 歌词只在用户动过时写入；清空 = 删除歌词字段
            if lyrics_changed {
                sonora_core::tag_tools::storage::set_lyrics(tag, lyrics_write.as_deref().unwrap_or(""))?;
            }
            Ok(())
        });
        self.ui.set_tag_saving(false);
        match result {
            Ok(()) => {
                self.ui.set_tag_status("已写入。回库刷新…".into());
                self.ui.set_tag_open(false);
                // 曲库条目（标题/歌手/专辑）跟着变：让 tick 重读一次
                self.reload_flag
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                self.notify("标签已保存");
            }
            Err(error) => self
                .ui
                .set_tag_status(format!("写入失败：{error}").into()),
        }
    }

    /// 打开片段剪取：读时长并校验格式是否原生支持。
    fn open_clip_editor(&self) {
        let Some(track) = self.menu_track().or_else(|| self.now_track()) else {
            self.notify("请先选中一首歌曲");
            return;
        };
        let duration = track.duration_ms;
        if duration == 0 {
            // S135：打开阶段单独报错，给出可能原因
            self.notify("读不到时长，无法剪取（文件可能不完整或索引信息缺失）");
            return;
        }
        let ext = std::path::Path::new(&track.path)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let supported = matches!(ext.as_str(), "wav" | "mp3" | "flac" | "aac");
        *self.clip_ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ClipState {
            id: track.id.clone(),
            path: track.path.clone(),
            duration_ms: duration,
            start_ms: 0,
            end_ms: duration,
        });
        self.ui.set_clip_file(track.title.clone().into());
        self.ui.set_clip_duration(format!("全长 {}", fmt_ms(duration)).into());
        self.ui.set_clip_supported(supported);
        self.ui.set_clip_busy(false);
        self.ui.set_clip_status(
            (if supported {
                "拖动两条游标选区间，或点「用当前」按播放位置取值；导出不会覆盖源文件。"
            } else {
                "这个格式不能原生剪取：先转成 WAV / MP3 / FLAC / AAC 再试，源文件不会被改动。"
            })
            .into(),
        );
        self.clip_refresh_ui();
        self.ui.set_clip_open(true);
    }

    /// 剪取状态 → 弹层读数（比例 × 时长）。
    fn clip_refresh_ui(&self) {
        let state = self.clip_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(state) = state else { return };
        let total = state.duration_ms.max(1) as f64;
        self.ui
            .set_clip_start_ratio((state.start_ms as f64 / total) as f32);
        self.ui.set_clip_end_ratio((state.end_ms as f64 / total) as f32);
        self.ui
            .set_clip_start_text(fmt_ms(state.start_ms).into());
        self.ui.set_clip_end_text(fmt_ms(state.end_ms).into());
        let span = state.end_ms.saturating_sub(state.start_ms);
        self.ui
            .set_clip_selection(format!("选区 {}", fmt_ms(span)).into());
    }

    fn clip_set_start(&self, ratio: f32) {
        let mut guard = self.clip_ctx.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_mut() {
            let total = state.duration_ms.max(1) as f64;
            let value = (ratio as f64 * total).clamp(0.0, total - 1.0);
            if value < state.end_ms as f64 {
                state.start_ms = value.round() as u64;
            }
        }
        drop(guard);
        self.clip_refresh_ui();
    }

    fn clip_set_end(&self, ratio: f32) {
        let mut guard = self.clip_ctx.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_mut() {
            let total = state.duration_ms.max(1) as f64;
            let value = (ratio as f64 * total).clamp(0.0, total);
            if value > state.start_ms as f64 {
                state.end_ms = value.round() as u64;
            }
        }
        drop(guard);
        self.clip_refresh_ui();
    }

    /// 「用当前」：把播放位置取成起点/终点。
    fn clip_pick_current(&self, as_start: bool) {
        let position = self
            .engine
            .state
            .lock()
            .map(|state| state.position_ms)
            .unwrap_or(0);
        let mut guard = self.clip_ctx.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = guard.as_mut() {
            if as_start {
                if position < state.end_ms {
                    state.start_ms = position;
                }
            } else if position > state.start_ms {
                state.end_ms = position.min(state.duration_ms);
            }
        }
        drop(guard);
        self.clip_refresh_ui();
    }

    /// 导出片段：选目标文件 → clip::clip（不覆盖已有文件）。
    fn clip_export(&self) {
        let state = self.clip_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(state) = state else { return };
        let stem = std::path::Path::new(&state.path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "clip".into());
        let ext = std::path::Path::new(&state.path)
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default();
        let destination = dialog_dirs::dialog(&self.db, dialog_dirs::CLIP_EXPORT)
            .set_title("导出片段")
            .set_file_name(format!("{stem}-片段.{ext}"))
            .save_file();
        let Some(destination) = destination else { return };
        self.ui.set_clip_busy(true);
        self.ui.set_clip_status("正在导出…".into());
        match sonora_core::audio::clip::clip(
            std::path::Path::new(&state.path),
            &destination,
            state.start_ms,
            state.end_ms,
        ) {
            Ok(report) => {
                self.ui.set_clip_busy(false);
                self.ui.set_clip_open(false);
                self.notify(&format!(
                    "已导出片段 {} · {}",
                    fmt_ms(state.end_ms - state.start_ms),
                    destination.display()
                ));
                let _ = report;
            }
            Err(error) => {
                self.ui.set_clip_busy(false);
                // S135：错误分层提示——截断文件（unexpected end of file）与目标已存在
                // 各给一句明确说明；其余原样透出。两种情况原文件都未被改动。
                let lowered = error.to_lowercase();
                let friendly = if lowered.contains("unexpected end of file")
                    || lowered.contains("unexpected eof")
                {
                    "导出失败：源文件数据不完整（unexpected end of file）。已放弃导出，原文件未改动；可把选区改到文件完整的前段再试。".to_string()
                } else if lowered.contains("已存在") || lowered.contains("already exists") {
                    "导出失败：目标文件已存在。为避免覆盖任何文件，请换一个文件名再导出。".to_string()
                } else {
                    format!("导出失败：{error}")
                };
                self.ui.set_clip_status(friendly.into());
            }
        }
    }

    /// 打开频谱 / 假无损检测（后台跑 analyze_file，结果回推弹层）。
    fn open_spectrum(&self) {
        let Some(track) = self.menu_track().or_else(|| self.now_track()) else {
            self.notify("请先选中一首歌曲");
            return;
        };
        self.ui.set_spectrum_file(track.title.clone().into());
        self.ui.set_spectrum_verdict("".into());
        self.ui.set_spectrum_summary("抽样三处窗口做平均功率谱，判断高频是否被提前截止。".into());
        self.ui.set_spectrum_detail("".into());
        self.ui
            .set_spectrum_fields(ModelRc::new(VecModel::from(Vec::new())));
        self.ui
            .set_spectrum_bands(ModelRc::new(VecModel::from(Vec::new())));
        self.ui.set_spectrum_busy(true);
        self.ui.set_spectrum_open(true);
        let path = PathBuf::from(&track.path);
        let slot = self.spectrum_report.clone();
        let active = self.spectrum_active.clone();
        let weak = self.ui.as_weak();
        active.store(true, std::sync::atomic::Ordering::Relaxed);
        std::thread::spawn(move || {
            let report = sonora_core::audio::lossless::analyze_file(&path);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
            active.store(false, std::sync::atomic::Ordering::Relaxed);
            let _ = weak;
        });
    }

    /// tick：频谱结果 → 弹层。
    fn tick_spectrum_report(&self) {
        if !self.ui.get_spectrum_open() {
            return;
        }
        if self
            .spectrum_active
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let report = self
            .spectrum_report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(report) = report else { return };
        self.ui.set_spectrum_busy(false);
        match report {
            Ok(report) => {
                // 频带：按参考电平归一，-60 dB 以下贴底
                let bands: Vec<SpectrumBandItem> = report
                    .bands
                    .iter()
                    .map(|band| {
                        let level = ((band.level_db + 60.0) / 60.0).clamp(0.0, 1.0) as f32;
                        SpectrumBandItem {
                            label: if band.center_hz >= 1000.0 {
                                format!("{:.0}k", band.center_hz / 1000.0).into()
                            } else {
                                format!("{:.0}", band.center_hz).into()
                            },
                            // S138：悬浮信息条用的完整频段文本
                            hz: if band.center_hz >= 1000.0 {
                                format!("{:.1} kHz", band.center_hz / 1000.0).into()
                            } else {
                                format!("{:.0} Hz", band.center_hz).into()
                            },
                            level,
                            db: format!("{:.0}", band.level_db.max(-60.0)).into(),
                        }
                    })
                    .collect();
                self.ui
                    .set_spectrum_bands(ModelRc::new(VecModel::from(bands)));
                self.ui.set_spectrum_verdict(report.verdict.label().into());
                self.ui.set_spectrum_summary(report.summary.clone().into());
                // S137：检测明细分区（两列栅格），替代原来的一行长串
                let line = |label: &str, value: String| DetailLine {
                    label: label.into(),
                    value: value.into(),
                };
                let fields = vec![
                    line(
                        "容器",
                        format!(
                            "{}（{}）",
                            report.container,
                            if report.lossless_container { "无损" } else { "有损" }
                        ),
                    ),
                    line("解码器", report.decoder.clone()),
                    line("采样率", format!("{} Hz", report.nominal_sample_rate)),
                    line("声道", report.channels.to_string()),
                    line("时长", fmt_ms(report.duration_ms)),
                    line(
                        "分析窗口",
                        format!(
                            "{} 帧 / {:.1} s",
                            report.frames_analyzed,
                            report.analyzed_ms / 1000.0
                        ),
                    ),
                    line("奈奎斯特", format!("{:.0} Hz", report.nyquist_hz)),
                    line("参考电平", format!("{:.1} dB", report.reference_db)),
                    line(
                        "有效截止",
                        format!(
                            "{:.0} Hz（{:.2}×奈奎斯特）",
                            report.effective_cutoff_hz, report.cutoff_ratio
                        ),
                    ),
                    line("断崖落差", format!("{:.0} dB", report.wall_drop_db)),
                    line("高频段电平", format!("{:.0} dB", report.high_band_db)),
                    line("置信度", format!("{:.0}%", report.confidence * 100.0)),
                ];
                // 两两配对成行：左列偶数下标、右列奇数下标
                let mut rows = Vec::new();
                for pair in fields.chunks(2) {
                    let right = pair.get(1);
                    rows.push(SpectrumFieldRow {
                        label1: pair[0].label.clone(),
                        value1: pair[0].value.clone(),
                        label2: right.map(|f| f.label.clone()).unwrap_or_default(),
                        value2: right.map(|f| f.value.clone()).unwrap_or_default(),
                    });
                }
                self.ui
                    .set_spectrum_fields(ModelRc::new(VecModel::from(rows)));
                // 备注行：结论文本 + 分析备注
                let mut notes = Vec::new();
                if !report.verdict_text.trim().is_empty() {
                    notes.push(report.verdict_text.clone());
                }
                for note in &report.notes {
                    if !note.trim().is_empty() {
                        notes.push(note.clone());
                    }
                }
                self.ui.set_spectrum_detail(notes.join("　·　").into());
                *self.spectrum_last.lock().unwrap_or_else(|e| e.into_inner()) =
                    serde_json::to_value(&report).ok();
            }
            Err(error) => {
                self.ui.set_spectrum_verdict("分析失败".into());
                self.ui.set_spectrum_summary(error.into());
            }
        }
    }

    /// 导出频谱报告 JSON 到 data/exports。
    fn export_spectrum_report(&self) {
        let report = self
            .spectrum_last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(report) = report else {
            self.notify("还没有可导出的分析结果");
            return;
        };
        let dir = self.data_dir.join("exports");
        std::fs::create_dir_all(&dir).ok();
        let name = self.ui.get_spectrum_file().to_string();
        let path = dir.join(format!("spectrum-{}.json", safe_file_name(&name)));
        match std::fs::write(
            &path,
            serde_json::to_string_pretty(&report).unwrap_or_default(),
        ) {
            Ok(_) => {
                self.notify(&format!("报告已导出：{}", path.display()));
                self.reveal_path(&dir);
            }
            Err(error) => self.notify(&format!("导出失败：{error}")),
        }
    }

    // ── 分享图（歌单 / 排行榜）：Rust 侧画 PNG ───────────────────────

    /// 刷新分享弹层里的预览图：与导出的 PNG 共用同一套 Skia 渲染。
    fn refresh_share_preview(&self) {
        let state = self.share_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(state) = state else {
            self.ui.set_share_preview(slint::Image::default());
            return;
        };
        let watermark = self.ui.get_share_watermark();
        let target = std::env::temp_dir().join(format!(
            "sonora-share-preview-{}.png",
            std::process::id()
        ));
        match share_image::render(&state, watermark)
            .and_then(|img| img.save(&target).map_err(|e| e.to_string()))
        {
            Ok(()) => {
                let image = slint::Image::load_from_path(&target).unwrap_or_default();
                self.ui.set_share_preview(image);
            }
            Err(error) => {
                self.ui.set_share_preview(slint::Image::default());
                self.ui.set_share_status(format!("预览失败：{error}").into());
            }
        }
    }

    /// 单曲分享图（含收听次数与评分：右键「分享收听次数」用的就是这份数据）。
    fn open_share_track(&self) {
        let Some(track) = self.menu_track().or_else(|| self.now_track()) else {
            self.notify("请先选中一首歌曲");
            return;
        };
        let stats = self.db.stats(&track.id).unwrap_or_default();
        let title = if track.title.trim().is_empty() {
            "未知歌曲".to_string()
        } else {
            track.title.clone()
        };
        let artist = if track.artist.trim().is_empty() {
            "未知歌手".to_string()
        } else {
            track.artist.clone()
        };
        let cover = track
            .cover_path
            .as_deref()
            .map(Path::new)
            .filter(|p| p.is_file());
        let accent = share_image::accent_from_cover(cover);
        // 原版 openPlayCountExport：标题「分享收听次数」、文件名「<歌名>-收听次数.png」、
        // 图内仅「我的收听记录」+ 封面 + 歌名/歌手 +「我听了这首歌 N 次」（无文本导出）
        let file_title = if track.title.trim().is_empty() {
            "歌曲"
        } else {
            track.title.trim()
        };
        let spec = ShareSpec {
            kind: ShareKind::Track,
            head: title,
            caption: artist,
            description: String::new(),
            cover: cover.map(Path::to_path_buf),
            lines: Vec::new(),
            rows: Vec::new(),
            period_label: String::new(),
            total_rows: 0,
            slug: safe_file_name(&format!("{file_title}-收听次数")),
            accent,
            play_count: stats.play_count.max(0) as u64,
            meta: String::new(),
        };
        self.share_text
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.ui.set_share_title("分享收听次数".into());
        self.ui.set_share_can_export_text(false);
        self.ui.set_share_head(spec.head.clone().into());
        self.ui.set_share_caption(spec.caption.clone().into());
        self.ui.set_share_preview_lines("".into());
        *self.share_ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(spec);
        self.ui.set_share_status("".into());
        self.ui.set_share_busy(false);
        self.ui.set_share_watermark(true);
        self.refresh_share_preview();
        self.ui.set_share_open(true);
    }

    /// 歌单导出弹窗（原版 openPlaylistExport → openShareExport）：分享图预览 + 水印开关 +
    /// 导出文本 / 导出图片，两种导出都走系统保存对话框选路径。
    fn open_share_playlist(&self, playlist_id: &str) {
        let Some(playlist) = self.db.resolved_playlist(playlist_id).ok().flatten() else {
            self.notify("歌单不存在");
            return;
        };
        let snapshot = self.tracks();
        let tracks: Vec<&Track> = playlist
            .track_ids
            .iter()
            .filter_map(|id| snapshot.iter().find(|track| &track.id == id))
            .collect();
        if tracks.is_empty() {
            self.notify("歌单还没有歌曲");
            return;
        }
        let total_ms: u64 = tracks.iter().map(|track| track.duration_ms).sum();
        // 封面优先级同原版 playlistCoverPath：独立封面 > 指定曲目封面 > 第一首有封面的曲目
        let cover: Option<PathBuf> = playlist
            .cover_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .or_else(|| {
                playlist.cover_track_id.as_deref().and_then(|id| {
                    tracks
                        .iter()
                        .find(|track| track.id == id)
                        .and_then(|track| track.cover_path.as_deref())
                        .map(PathBuf::from)
                        .filter(|path| path.is_file())
                })
            })
            .or_else(|| {
                tracks.iter().find_map(|track| {
                    track
                        .cover_path
                        .as_deref()
                        .map(PathBuf::from)
                        .filter(|path| path.is_file())
                })
            });
        let rows: Vec<ShareRow> = tracks
            .iter()
            .take(80)
            .map(|track| {
                let artist = if track.artist.is_empty() {
                    "未知歌手".to_string()
                } else {
                    track.artist.clone()
                };
                let subtitle = if track.album.is_empty() {
                    artist
                } else {
                    format!("{artist} · {}", track.album)
                };
                ShareRow {
                    title: if track.title.is_empty() {
                        "未知歌曲".into()
                    } else {
                        track.title.clone()
                    },
                    subtitle,
                    value: Self::fmt_time_export(track.duration_ms),
                    cover: None,
                }
            })
            .collect();
        let head = playlist.name.clone();
        let caption = format!(
            "{} 首歌曲 · {}",
            tracks.len(),
            Self::fmt_time_export(total_ms)
        );
        let accent = share_image::accent_from_cover(cover.as_deref());
        let slug = export_base_name(&head);
        let text = Self::playlist_text_of(&head, &tracks);
        let spec = ShareSpec {
            kind: ShareKind::Playlist,
            head: head.clone(),
            caption: caption.clone(),
            description: playlist.description.trim().to_string(),
            cover,
            lines: Vec::new(),
            rows,
            period_label: String::new(),
            total_rows: tracks.len(),
            slug: slug.clone(),
            accent,
            play_count: 0,
            meta: String::new(),
        };
        *self
            .share_text
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((format!("{slug}.txt"), text));
        self.ui.set_share_title("导出歌单".into());
        self.ui.set_share_head(head.into());
        self.ui.set_share_caption(caption.into());
        self.ui.set_share_preview_lines("".into());
        *self.share_ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(spec);
        self.ui.set_share_status("".into());
        self.ui.set_share_busy(false);
        self.ui.set_share_watermark(true);
        self.ui.set_share_can_export_text(true);
        self.refresh_share_preview();
        self.ui.set_share_open(true);
    }

    /// 收听排行分享图：名次 + 封面 + 歌名/歌手 + 次数（与原版 rankingImageOf 同构）。
    fn open_share_ranking(&self) {
        let period = self
            .rank_period
            .load(std::sync::atomic::Ordering::Relaxed);
        let metric = self
            .rank_metric
            .load(std::sync::atomic::Ordering::Relaxed);
        let period_label = if period == 1 { "本周榜" } else { "累计榜" };
        let order = self.rank_order();
        let snapshot = self.tracks();
        let stats = self.stats();
        let week_counts: std::collections::HashMap<String, u64> = if period == 1 {
            let local = sonora_core::util::now_unix() + 8 * 3600;
            let day = local.div_euclid(86400);
            let monday = day - (day + 3).rem_euclid(7);
            let since = monday * 86400 - 8 * 3600;
            self.db
                .statistics
                .ranking(Some(since))
                .unwrap_or_default()
                .into_iter()
                .map(|row| (row.id, row.play_count as u64))
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        let mut rows: Vec<ShareRow> = Vec::new();
        let mut accent: Option<[u8; 3]> = None;
        // 不在这里截断：渲染层只画前 24 名并在超出时标注「仅展示前 24 名」（原版 rankingImageOf）
        for id in order.iter() {
            let Some(track) = snapshot.iter().find(|t| &t.id == id) else {
                continue;
            };
            let plays = if period == 1 {
                week_counts.get(id).copied().unwrap_or(0)
            } else {
                stats.get(id).map(|s| s.play_count as u64).unwrap_or(0)
            };
            let value = if metric == 1 {
                format!("约 {}", fmt_ms(plays.saturating_mul(track.duration_ms)))
            } else {
                format!("{plays} 次")
            };
            let cover = track
                .cover_path
                .as_deref()
                .map(Path::new)
                .filter(|p| p.is_file())
                .map(Path::to_path_buf);
            if accent.is_none() {
                if let Some(c) = cover.as_deref() {
                    accent = Some(share_image::accent_from_cover(Some(c)));
                }
            }
            rows.push(ShareRow {
                title: if track.title.is_empty() {
                    "未知歌曲".into()
                } else {
                    track.title.clone()
                },
                subtitle: if track.artist.is_empty() {
                    "未知歌手".into()
                } else {
                    track.artist.clone()
                },
                value,
                cover,
            });
        }
        let accent = accent.unwrap_or([120, 190, 220]);
        let total = rows.len();
        let caption = format!("{} · {} 首上榜歌曲", period_label, total);
        let spec = ShareSpec {
            kind: ShareKind::Ranking,
            head: "收听排行榜".into(),
            caption: caption.clone(),
            description: String::new(),
            cover: None,
            lines: Vec::new(),
            rows,
            period_label: period_label.to_string(),
            total_rows: total,
            slug: safe_file_name(&format!("收听排行-{period_label}")),
            accent,
            play_count: 0,
            meta: String::new(),
        };
        self.share_text
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.ui.set_share_title("分享收听排行".into());
        self.ui.set_share_can_export_text(false);
        self.ui.set_share_head("收听排行".into());
        self.ui.set_share_caption(caption.into());
        self.ui.set_share_preview_lines("".into());
        *self.share_ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(spec);
        self.ui.set_share_status("".into());
        self.ui.set_share_busy(false);
        self.ui.set_share_watermark(true);
        self.refresh_share_preview();
        self.ui.set_share_open(true);
    }

    /// 出图：1080 宽 PNG（文字、封面缩略图、圆角卡片与水印），保存对话框选路径。
    /// 导出成功后关弹窗并提示路径；不自动打开资源管理器（对齐原版 saveExportFile）。
    fn share_export_image(&self) {
        let state = self.share_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(state) = state else { return };
        let watermark = self.ui.get_share_watermark();
        let target = dialog_dirs::dialog(&self.db, dialog_dirs::EXPORT_FILE)
            .set_title("导出分享图")
            .set_file_name(format!("{}.png", state.slug))
            .add_filter("PNG 图片", &["png"])
            .save_file();
        let Some(target) = target else { return };
        self.ui.set_share_busy(true);
        self.ui.set_share_status("正在画图…".into());
        let result = share_image::render(&state, watermark)
            .and_then(|image| image.save(&target).map_err(|e| e.to_string()));
        self.ui.set_share_busy(false);
        match result {
            Ok(()) => {
                self.ui.set_share_status("已导出".into());
                self.ui.set_share_open(false);
                self.share_ctx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                self.share_text
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                self.notify(&format!("已导出到 {}", target.display()));
            }
            Err(error) => self
                .ui
                .set_share_status(format!("导出失败：{error}").into()),
        }
    }

    /// 导出文本（歌单导出弹窗）：原版同款系统保存对话框选路径，写入 txt 后关弹窗并提示。
    fn share_export_text(&self) {
        let pending = self
            .share_text
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some((file_name, content)) = pending else {
            return;
        };
        let target = dialog_dirs::dialog(&self.db, dialog_dirs::EXPORT_FILE)
            .set_title("导出歌单")
            .set_file_name(&file_name)
            .add_filter("歌单导出", &["txt"])
            .save_file();
        let Some(target) = target else { return };
        match std::fs::write(&target, content.as_bytes()) {
            Ok(()) => {
                self.ui.set_share_open(false);
                self.share_ctx
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                self.share_text
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                self.notify(&format!("已导出到 {}", target.display()));
            }
            Err(error) => self
                .ui
                .set_share_status(format!("导出失败：{error}").into()),
        }
    }


    /// 右键菜单上下文里的曲目（不是「当前播放」，是右键点中的那首）。
    fn menu_track(&self) -> Option<Track> {
        let id = self
            .menu_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(id, _)| id.clone())?;
        self.tracks().iter().find(|t| t.id == id).cloned()
    }

    /// 右键菜单「歌曲详情」：独立详情页（字段表 + 路径 + 统计），不再是转瞬即逝的 toast。
    fn show_track_details(&self) {
        let Some(track) = self.menu_track() else { return };
        let stats = self.db.stats(&track.id).unwrap_or_default();
        let size_mb = track.file_size as f64 / (1024.0 * 1024.0);
        let line = |label: &str, value: String| DetailLine {
            label: label.into(),
            value: value.into(),
        };
        let lines = vec![
            line("标题", track.title.clone()),
            line("歌手", track.artist.clone()),
            line(
                "专辑",
                if track.album.trim().is_empty() {
                    "—".into()
                } else {
                    track.album.clone()
                },
            ),
            line(
                "专辑歌手",
                if track.album_artist.trim().is_empty() {
                    "—".into()
                } else {
                    track.album_artist.clone()
                },
            ),
            line(
                "风格",
                if track.genre.trim().is_empty() {
                    "—".into()
                } else {
                    track.genre.clone()
                },
            ),
            line(
                "年份",
                track
                    .year
                    .map(|y| y.to_string())
                    .unwrap_or_else(|| "—".into()),
            ),
            line(
                "音质",
                format!(
                    "{} · {} kbps · {} Hz · {} bit · {} 声道",
                    track.format,
                    track.bitrate_kbps.unwrap_or(0),
                    track.sample_rate,
                    track.bit_depth.unwrap_or(0),
                    track.channels
                ),
            ),
            line("时长", fmt_ms(track.duration_ms)),
            line("文件大小", format!("{size_mb:.2} MB")),
            line(
                "曲目号",
                match (track.disc_no, track.track_no) {
                    (Some(d), Some(n)) if d > 1 => format!("第 {d} 碟 · 第 {n} 首"),
                    (_, Some(n)) => format!("第 {n} 首"),
                    _ => "—".into(),
                },
            ),
        ];
        self.ui
            .set_details_subtitle(format!("{} — {}", track.title, track.artist).into());
        self.ui.set_details_lines(ModelRc::new(VecModel::from(lines)));
        self.ui.set_details_path(track.path.clone().into());
        self.ui
            .set_details_stats(
                format!(
                    "播放 {} 次 · 跳过 {} 次 · 评分 {} · {}",
                    stats.play_count,
                    stats.skip_count,
                    if stats.rating == 0 {
                        "未评分".to_string()
                    } else {
                        format!("{} / 5", stats.rating)
                    },
                    if stats.favorite {
                        "已收藏"
                    } else {
                        "未收藏"
                    }
                )
                .into(),
            );
        self.ui.set_details_heading("歌曲详情".into());
        self.ui.set_track_details_open(true);
    }

    /// 右键菜单「导出歌词」：按上下文曲目导出（不要求它是当前播放）。
    fn export_lyrics_for(&self, track: &Track) {
        let loaded = lyrics::load_for_record(&self.data_dir, track);
        let text = match loaded {
            Some(lyrics) if !lyrics.lines.is_empty() => lyrics::to_lrc(&lyrics),
            _ => {
                self.notify("这首歌曲没有可用歌词");
                return;
            }
        };
        let stem = std::path::Path::new(&track.path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "lyrics".into());
        let target = dialog_dirs::dialog(&self.db, dialog_dirs::LYRICS_EXPORT)
            .set_title("导出歌词")
            .set_file_name(format!("{stem}.lrc"))
            .add_filter("LRC 歌词", &["lrc"])
            .save_file();
        let Some(target) = target else { return };
        match std::fs::write(&target, text) {
            Ok(_) => {
                dialog_dirs::remember(&self.db, dialog_dirs::LYRICS_EXPORT, &target);
                self.notify(&format!("歌词已导出：{}", target.display()));
            }
            Err(error) => self.notify(&format!("导出失败：{error}")),
        }
    }

    /// 右键菜单「重新定位文件」/ 更多菜单 / 播放条「文件已移动」统一入口：
    /// 先弹应用内重定位弹窗（原路径 + 目录 / 单文件 / 取消），再按选择开原生选择器。
    fn relocate_menu_track(self: &Arc<Self>) {
        let Some(track) = self.menu_track().or_else(|| self.now_track()) else { return };
        self.open_relocate_popup_for(&track.id);
    }

    fn open_relocate_for_current(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        self.open_relocate_popup_for(&track.id);
    }

    fn open_relocate_popup_for(&self, id: &str) {
        let Some(track) = self.tracks().iter().find(|t| t.id == id).cloned() else {
            return;
        };
        *self.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((track.id.clone(), vec![track.id.clone()]));
        self.ui.set_relocate_title(track.title.clone().into());
        self.ui.set_relocate_path(track.path.clone().into());
        self.ui.set_relocate_open(true);
    }

    /// 重定位弹窗里点了「选择移动后的文件夹 / 具体音频文件」：关弹窗后走对应选择流程。
    fn relocate_popup_pick(self: &Arc<Self>, specific: bool) {
        let Some(track) = self.menu_track() else { return };
        self.ui.set_relocate_open(false);
        self.relocate_popup_run(track.id, specific);
    }

    fn relocate_popup_run(self: &Arc<Self>, id: String, specific: bool) {
        let db = self.db.clone();
        let covers = self.data_dir.join("covers");
        let reload = self.reload_flag.clone();
        let toasts = self.toasts.clone();
        std::thread::spawn(move || {
            let mut outcome: Result<Option<Track>, String> = Ok(None);
            let mut confirmed = false;
            let mut note: Option<String> = None;
            if specific {
                let files = dialog_dirs::dialog(&db, dialog_dirs::MUSIC_FILES)
                    .set_title("重新定位 · 选择具体音频文件（明确选中即替换）")
                    .pick_files();
                let Some(files) = files else { return };
                let old = match db.track(&id) {
                    Ok(Some(old)) => old,
                    _ => return,
                };
                let mut chosen: Option<PathBuf> = None;
                for file in &files {
                    if confirm_replace_diff(&old, Path::new(file)) {
                        chosen = Some(file.clone());
                        break;
                    }
                }
                if let Some(file) = chosen {
                    match library::relocate_track_confirmed(
                        &db,
                        &id,
                        Path::new(&file),
                        &covers,
                        &|others| {
                            let listed = others
                                .iter()
                                .take(6)
                                .map(|t| format!("· 「{} — {}」", t.title, t.artist))
                                .collect::<Vec<_>>()
                                .join("\n");
                            let more = if others.len() > 6 {
                                format!("\n· …等共 {} 首", others.len())
                            } else {
                                String::new()
                            };
                            message_box_yes_no(
                                "文件已属于曲库中的其他歌曲",
                                &format!(
                                    "所选文件与曲库中 {} 条记录指向同一份音频：\n{listed}{more}\n\n\
                                     「是」= 合并：这些记录全部并入本曲目，收藏、歌单、播放历史转移，重复记录移除；\n\
                                     「否」= 取消本次定位，所有歌曲保持原样。",
                                    others.len()
                                ),
                            )
                        },
                    ) {
                        Ok((track, content_changed)) => {
                            outcome = Ok(Some(track));
                            confirmed = true;
                            if content_changed {
                                note = Some("新文件与原文件内容不同（已按你的确认替换）".into());
                            }
                        }
                        Err(error) => outcome = Err(error.to_string()),
                    }
                } else {
                    return;
                }
            } else {
                let Some(dir) = dialog_dirs::dialog(&db, dialog_dirs::MUSIC_FOLDER)
                    .set_title("重新定位 · 选择移动后的文件夹")
                    .pick_folder()
                else {
                    return;
                };
                outcome = library::relocate_track(&db, &id, &dir, &covers)
                    .map(Some)
                    .map_err(|error| {
                        format!("{error}；也可以改选具体的音频文件（明确选中即替换）")
                    });
            }
            let message = match outcome {
                Ok(Some(_)) if confirmed => Some(note.unwrap_or_else(|| {
                    "已按你的选择替换关联文件（曲目 ID、收藏、歌单、历史均保留）".to_string()
                })),
                Ok(Some(_)) => Some("已在所选文件夹中找回".to_string()),
                Ok(None) => None,
                Err(error) => {
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("error", &format!("定位失败：{error}"));
                    None
                }
            };
            if let Some(message) = message {
                reload.store(true, std::sync::atomic::Ordering::Relaxed);
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("info", &message);
            }
        });
    }

    /// S094：从更多菜单打开独立评分弹窗（当前播放曲目 → 右键同款 RatingDialog）。
    fn open_rating_for_current(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        *self.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((track.id.clone(), vec![track.id.clone()]));
        let rating = self.db.stats(&track.id).map(|s| s.rating).unwrap_or(0);
        let menu = self.ui.global::<SongMenuCtl>();
        menu.set_rating_title(track.title.clone().into());
        menu.set_rating(rating as i32);
        menu.set_rating_open(true);
    }

    /// S088：更多菜单 → 歌曲详情与文件路径（字段表 + 完整路径 + 播放统计）。
    fn open_details_for_current(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        *self.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((track.id.clone(), vec![track.id.clone()]));
        self.show_track_details();
    }

    /// S090：更多菜单 → 剪取片段（复用右键同款 ClipPopup）。
    fn open_clip_for_current(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        *self.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((track.id.clone(), vec![track.id.clone()]));
        self.open_clip_editor();
    }

    /// S090：更多菜单 → 分享收听次数（复用右键同款 ShareImagePopup / 单曲分享图）。
    fn open_share_plays_for_current(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        *self.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((track.id.clone(), vec![track.id.clone()]));
        self.open_share_track();
    }

    /// S089：更多菜单 → 绑定 / 播放 MV（当前播放曲目）。
    fn open_mv_for_current(self: &Arc<Self>) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        self.open_mv_for_track(track.id);
    }

    /// 曲目当前绑定的 MV（mv_bindings 以 track_id 为主键，一首歌最多绑一个 MV）。
    fn bound_video_for_track(&self, track_id: &str) -> Option<VideoStatus> {
        self.videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|video| video.track_ids.iter().any(|id| id == track_id))
            .cloned()
    }

    /// 播放某曲目已绑定的 MV：曲目正是当前播放曲时从音频进度接着放（原版渐进语义）。
    fn play_bound_mv(self: &Arc<Self>, track_id: &str) -> bool {
        let Some(video) = self.bound_video_for_track(track_id) else {
            return false;
        };
        if !video.available {
            return false;
        }
        let (start_ms, paused) = if self
            .player_state()
            .track
            .as_ref()
            .map(|t| t.id.as_str())
            == Some(track_id)
        {
            (
                Some(self.player_state().position_ms),
                !self.player_state().playing,
            )
        } else {
            (None, false)
        };
        self.play_mv_video(&video, Some(track_id.to_string()), start_ms, paused);
        true
    }

    /// 歌曲 → MV 选择器（原版 chooseMv）：列出全部视频索引，标注当前绑定 / 失效。
    fn open_mv_chooser(self: &Arc<Self>, track_id: &str) {
        let tracks = self.tracks();
        let Some(track) = tracks.iter().find(|t| t.id == track_id).cloned() else {
            self.notify("找不到这首歌");
            return;
        };
        let videos = self
            .videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let rows: Vec<MvChooseRow> = videos
            .iter()
            .map(|v| {
                let is_current = v.track_ids.iter().any(|id| id == track_id);
                let note = if is_current {
                    if v.available {
                        "当前绑定".to_string()
                    } else {
                        "当前绑定（文件失效）".to_string()
                    }
                } else if !v.available {
                    "文件失效".to_string()
                } else if v.track_ids.is_empty() {
                    "未绑定歌曲".to_string()
                } else {
                    format!("已绑定 {} 首歌曲", v.track_ids.len())
                };
                MvChooseRow {
                    id: v.video.id.clone().into(),
                    title: v.video.title.clone().into(),
                    note: note.into(),
                    available: v.available,
                }
            })
            .collect();
        self.ui.set_mv_choose_title(track.title.clone().into());
        self.ui
            .set_mv_choose_rows(ModelRc::new(VecModel::from(rows)));
        *self
            .mv_choose_track
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(track.id);
        self.ui.invoke_show_mv_choose();
    }

    /// S134：歌曲通道的「绑定 / 播放 MV」——按曲目 id（右键/更多菜单/播放条共用）。
    /// 已绑定可用 MV 时直接播放（同标题右侧按钮）；未绑定或失效时弹出视频索引
    /// 选择器绑定。此前右键误走了 open_bind_picker（那是「视频 → 绑定歌曲」的
    /// 反向选择器，弹的是歌曲列表、点任意项都会以假上下文提交并退出）。
    fn open_mv_for_track(self: &Arc<Self>, track_id: String) {
        let tracks = self.tracks();
        let Some(track) = tracks.iter().find(|t| t.id == track_id).cloned() else {
            self.notify("找不到这首歌");
            return;
        };
        if self.play_bound_mv(&track.id) {
            return;
        }
        self.open_mv_chooser(track.id.as_str());
    }

    /// 单曲定位通用流程（修复行 / 右键 / 播放条三处入口共用，P0 修复）。
    ///
    /// 先弹**具体文件**选择框：用户明确选中 = 人工确认替换，允许大小/指纹
    /// 变化（`relocate_track_confirmed`）。旧流程文件大小或指纹一变就拒绝，
    /// 与「批量修复失败 → 建议单曲定位」形成死循环，这也是用户感觉
    /// 「根本不认文件」的主因之一。
    /// 取消后再弹文件夹框：文件夹模式走严格匹配（`relocate_track`），
    /// 找不到时报错并提示可以改选具体文件。
    fn relocate_track_flow(self: &Arc<Self>, id: &str) {
        let db = self.db.clone();
        let covers = self.data_dir.join("covers");
        let reload = self.reload_flag.clone();
        let toasts = self.toasts.clone();
        let id = id.to_string();
        std::thread::spawn(move || {
            let mut outcome: Result<Option<Track>, String> = Ok(None);
            let mut confirmed = false;
            let mut note: Option<String> = None;
            let files = dialog_dirs::dialog(&db, dialog_dirs::MUSIC_FILES)
                .set_title("重新定位 · 选择具体音频文件（明确选中即替换）")
                .pick_files();
            if let Some(files) = files {
                // 用户明确指定文件：替换前先给**新旧差异对照**（验收第三轮 P1），
                // 确认后才动库；目标文件若已属于其他歌曲，再询问合并还是取消
                // （核心库的 on_conflict 回调，防重复记录）。
                let old = match db.track(&id) {
                    Ok(Some(old)) => old,
                    _ => return,
                };
                let mut chosen: Option<PathBuf> = None;
                for file in &files {
                    if confirm_replace_diff(&old, Path::new(file)) {
                        chosen = Some(file.clone());
                        break;
                    }
                    // 用户在差异对照里点了否：换下一个候选文件继续对照。
                }
                if let Some(file) = chosen {
                    match library::relocate_track_confirmed(
                        &db,
                        &id,
                        Path::new(&file),
                        &covers,
                        &|others| {
                            // 第四轮意见：列出全部冲突记录（封顶 6 条 + 总数），
                            // 用户确认的是「合并这 N 首」，不是只看见第一条。
                            let listed = others
                                .iter()
                                .take(6)
                                .map(|t| format!("· 「{} — {}」", t.title, t.artist))
                                .collect::<Vec<_>>()
                                .join("\n");
                            let more = if others.len() > 6 {
                                format!("\n· …等共 {} 首", others.len())
                            } else {
                                String::new()
                            };
                            message_box_yes_no(
                                "文件已属于曲库中的其他歌曲",
                                &format!(
                                    "所选文件与曲库中 {} 条记录指向同一份音频：\n{listed}{more}\n\n\
                                     「是」= 合并：这些记录全部并入本曲目，收藏、歌单、播放历史转移，重复记录移除；\n\
                                     「否」= 取消本次定位，所有歌曲保持原样。",
                                    others.len()
                                ),
                            )
                        },
                    ) {
                        Ok((track, content_changed)) => {
                            outcome = Ok(Some(track));
                            confirmed = true;
                            if content_changed {
                                note =
                                    Some("新文件与原文件内容不同（已按你的确认替换）".into());
                            }
                        }
                        Err(error) => outcome = Err(error.to_string()),
                    }
                } else {
                    return; // 用户在差异对照里取消了全部候选
                }
            } else if let Some(dir) = dialog_dirs::dialog(&db, dialog_dirs::MUSIC_FOLDER)
                .set_title("重新定位 · 选择移动后的文件夹")
                .pick_folder()
            {
                outcome = library::relocate_track(&db, &id, &dir, &covers)
                    .map(Some)
                    .map_err(|error| {
                        format!("{error}；也可以改选具体的音频文件（明确选中即替换）")
                    });
            } else {
                return; // 用户取消
            }
            let message = match outcome {
                Ok(Some(_)) if confirmed => Some(note.unwrap_or_else(|| {
                    "已按你的选择替换关联文件（曲目 ID、收藏、歌单、历史均保留）".to_string()
                })),
                Ok(Some(_)) => Some("已在所选文件夹中找回".to_string()),
                Ok(None) => None,
                Err(error) => {
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("error", &format!("定位失败：{error}"));
                    None
                }
            };
            if let Some(message) = message {
                reload.store(true, std::sync::atomic::Ordering::Relaxed);
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("info", &message);
            }
        });
    }

    /// 导入歌词文件（原生选择框在后台线程弹，解析后写回缓存并重载）。
    fn import_lyrics(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        self.import_lyrics_for(track);
    }

    fn import_lyrics_for(&self, track: Track) {
        let db = self.db.clone();
        let data_dir = self.data_dir.clone();
        let reload = self.lyrics_reload.clone();
        let toasts = self.toasts.clone();
        std::thread::spawn(move || {
            let picked = dialog_dirs::dialog(&db, dialog_dirs::LYRICS_IMPORT)
                .set_title("导入歌词")
                .add_filter("歌词文件", &["lrc", "krc", "yrc", "qrc", "ttml", "xml", "txt"])
                .pick_file();
            let Some(path) = picked else {
                return;
            };
            dialog_dirs::remember(&db, dialog_dirs::LYRICS_IMPORT, &path);
            let fail = |toasts: &Arc<std::sync::Mutex<ToastState>>, message: String| {
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("error", &message);
            };
            if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 4 * 1024 * 1024 {
                fail(&toasts, "歌词文件超过 4 MB".into());
                return;
            }
            let is_krc = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("krc"))
                .unwrap_or(false);
            let parsed = if is_krc {
                match std::fs::read(&path)
                    .map_err(|e| format!("无法读取歌词文件：{e}"))
                    .and_then(|bytes| {
                        lyrics::krc::parse_krc_bytes(&bytes)
                            .ok_or_else(|| "KRC 歌词解析失败".to_string())
                    }) {
                    Ok(parsed) => parsed,
                    Err(message) => {
                        fail(&toasts, message);
                        return;
                    }
                }
            } else {
                let text = match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    Err(error) => {
                        fail(&toasts, format!("读取歌词失败：{error}"));
                        return;
                    }
                };
                let format = path
                    .extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                match lyrics::parse_format(&text, &format) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        fail(&toasts, error);
                        return;
                    }
                }
            };
            let label = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| format!("本地导入 · {}", s.chars().take(24).collect::<String>()))
                .unwrap_or_else(|| "本地导入".into());
            let digest = {
                use sha2::{Digest, Sha256};
                let lines = match serde_json::to_vec(&parsed.lines) {
                    Ok(lines) => lines,
                    Err(error) => {
                        fail(&toasts, format!("歌词保存失败：{error}"));
                        return;
                    }
                };
                format!("{:x}", Sha256::digest(&lines))[..12].to_string()
            };
            let _guard = match lyrics::WRITE_LOCK.lock() {
                Ok(guard) => guard,
                Err(error) => error.into_inner(),
            };
            let mut lyrics = parsed;
            // 保留原有时间校准；新文件没带译文时沿用旧译文（与原版 import_lyrics 一致）
            if let Some(old) = lyrics::load_for_record(&data_dir, &track) {
                lyrics.user_delay_ms = old.user_delay_ms;
                if lyrics.translations.is_empty() {
                    lyrics.translations = old.translations;
                }
            }
            let saved = lyrics::save_for_record(&data_dir, &track, &lyrics).and_then(|saved| {
                lyrics::versions::archive_version(
                    &data_dir,
                    &track.id,
                    format!("import:{digest}"),
                    label,
                    &lyrics,
                )?;
                Ok(saved)
            });
            match saved {
                Ok(_) => {
                    reload.store(true, std::sync::atomic::Ordering::Relaxed);
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("info", "歌词已导入");
                }
                Err(error) => fail(&toasts, format!("歌词保存失败：{error}")),
            }
        });
    }

    fn quick_download_lyrics_for(&self, track: Track) {
        let data_dir = self.data_dir.clone();
        let reload = self.lyrics_reload.clone();
        let toasts = self.toasts.clone();
        self.notify("正在搜索并下载歌词…");
        std::thread::spawn(move || {
            let result = lyrics::online::search(&track.title, &track.artist, track.duration_ms);
            let downloaded = result.candidates.iter().find_map(|candidate| {
                lyrics::online::download(
                    &candidate.provider, candidate.id, &candidate.token,
                    if candidate.plugin.is_empty() { None } else { Some(candidate.plugin.as_str()) },
                ).ok()
            });
            let outcome = if let Some(mut downloaded) = downloaded {
                let _guard = lyrics::WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(old) = lyrics::load_for_record(&data_dir, &track) {
                    downloaded.user_delay_ms = old.user_delay_ms;
                }
                lyrics::save_for_record(&data_dir, &track, &downloaded)
                    .map(|_| {
                        reload.store(true, std::sync::atomic::Ordering::Relaxed);
                        format!("已下载「{}」的歌词", track.title)
                    })
                    .map_err(|error| error.to_string())
            } else {
                Err(if result.warnings.is_empty() { "没有找到可下载的歌词".to_string() }
                    else { result.warnings.join("；") })
            };
            let (kind, message) = match outcome {
                Ok(message) => ("info", message),
                Err(message) => ("error", message),
            };
            toasts.lock().unwrap_or_else(|e| e.into_inner()).push(kind, &message);
        });
    }

    /// 右键「快速下载歌词」：打开「下载歌词」弹窗并自动搜索该曲目（目标取右键那首）。
    fn open_lyrics_download_page(&self) {
        let Some(track) = self.menu_track().or_else(|| self.now_track()) else {
            self.notify("请先选中一首歌曲");
            return;
        };
        self.open_lyrics_download_for(track);
    }

    /// 打开原版「下载歌词」弹窗：当前歌词版本 + 搜索表单 + 候选列表 + 预览保存。
    /// 与「歌词设置」浮层分离（设置只做校准 / 导入入口）。
    fn open_lyrics_download_for(&self, track: Track) {
        *self
            .lyric_dl_track
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(track.clone());
        // 新纪元：旧搜索/下载结果（哪怕还在后台跑）到期作废，不串到新目标曲目。
        self.lyric_dl_page_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        *self
            .lyric_dl_result
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .lyric_dl_done
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .lyric_dl_preview
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .lyric_preview_lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .lyric_preview_version
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.lyric_dl_picks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.ui
            .set_lyric_download_title(track.title.clone().into());
        self.ui
            .set_lyric_dialog_title_query(track.title.clone().into());
        self.ui
            .set_lyric_dialog_artist_query(track.artist.clone().into());
        self.ui
            .set_lyric_download_rows(ModelRc::new(VecModel::from(Vec::new())));
        self.ui.set_lyric_download_busy(false);
        self.ui.set_lyric_download_note("".into());
        self.ui.set_lyric_dialog_warning("".into());
        self.ui.set_lyric_preview_open(false);
        self.ui.set_lyric_preview_title("".into());
        self.ui.set_lyric_preview_meta("".into());
        self.ui.set_lyric_preview_text("".into());
        self.ui.set_lyric_preview_full("".into());
        self.ui.set_lyric_preview_lines(0);
        self.ui.set_lyric_preview_truncated(false);
        self.ui
            .set_lyric_dialog_plugins_ok(sonora_core::plugins::available());
        self.sync_lyric_download_for(&track);
        self.ui.set_lyric_download_open(true);
        self.lyric_dl_search(track.title.clone(), track.artist.clone());
    }

    fn lyric_dl_target(&self) -> Option<Track> {
        self.lyric_dl_track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| self.now_track())
    }

    fn lyric_dialog_is_now(&self, track: &Track) -> bool {
        self.now_track().is_some_and(|now| now.id == track.id)
    }

    fn timing_label_for(&self, lyrics: &Lyrics) -> String {
        if lyrics.lines.is_empty() {
            return String::new();
        }
        let line_mode = self.ui.get_word_mode() == "整行高亮";
        let mut label = if !lyrics.is_synced {
            "行显示".to_string()
        } else if line_mode {
            "行高亮".to_string()
        } else if !lyrics.word_lines.is_empty() {
            "原生逐字".to_string()
        } else {
            "模拟逐字".to_string()
        };
        if lyrics.user_delay_ms != 0 {
            label.push_str(&format!(
                " · 延迟 {}{:.1}s",
                if lyrics.user_delay_ms > 0 { "+" } else { "-" },
                (lyrics.user_delay_ms as f64 / 1000.0).abs()
            ));
        }
        label
    }

    /// 把目标曲目的现有歌词与已保存版本推给「下载歌词」弹窗的「当前歌词」区。
    /// 目标不是当前播放曲时从磁盘读已保存版本，不打断正在播放的歌词。
    fn sync_lyric_download_for(&self, track: &Track) {
        let loaded: Option<Lyrics> = if self.lyric_dialog_is_now(track) {
            self.lyrics
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        } else {
            lyrics::load_for_record(&self.data_dir, track)
        };
        let current = match &loaded {
            Some(l) if !l.lines.is_empty() => {
                let source = l
                    .source
                    .clone()
                    .unwrap_or_else(|| "本地文件歌词".to_string());
                // S086：当前歌词卡片同时展示现有歌词首句，便于和候选对比（过长截断）。
                let line = l
                    .lines
                    .iter()
                    .find(|line| !line.text.trim().is_empty())
                    .map(|line| line.text.trim())
                    .unwrap_or("");
                let snippet: String = line.chars().take(28).collect();
                if snippet.is_empty() {
                    format!("当前使用：{source}")
                } else {
                    format!("当前使用：{source} · 「{snippet}{}」", if line.chars().count() > 28 { "…" } else { "" })
                }
            }
            _ => "这首歌还没有已保存的歌词版本；下载或导入后会在这里列出，可随时切换。"
                .to_string(),
        };
        let index = lyrics::versions::load_index(&self.data_dir, &track.id);
        let active = index.active_key.clone();
        let mut versions: Vec<LyricDialogVersion> = index
            .versions
            .iter()
            .map(|version| LyricDialogVersion {
                key: version.key.clone().into(),
                label: version.label.clone().into(),
                active: active.as_deref() == Some(version.key.as_str()),
            })
            .collect();
        // 本地文件歌词：只在本地源真实存在（或正在使用本地）时列出，与原版 refreshCurrent 一致
        let has_local = !lyrics::versions::detect_local_sources(track).is_empty();
        if has_local || active.as_deref() == Some("local") {
            let local_active = active.as_deref() == Some("local")
                || (active.is_none()
                    && loaded
                        .as_ref()
                        .is_some_and(|lyrics| lyrics.source.is_none()));
            versions.push(LyricDialogVersion {
                key: "local".into(),
                label: "本地文件歌词".into(),
                active: local_active,
            });
        }
        self.ui.set_lyric_dialog_current(current.into());
        self.ui
            .set_lyric_dialog_versions(ModelRc::new(VecModel::from(versions)));
        self.ui
            .set_lyric_dialog_plugins_ok(sonora_core::plugins::available());
    }

    /// 后台搜索在线歌词（结果由 tick 收；结果带纪元与查询词，过期结果丢弃）。
    fn lyric_dl_search(&self, title: String, artist: String) {
        let Some(track) = self.lyric_dl_target() else {
            return;
        };
        let title = title.trim().to_string();
        let artist = artist.trim().to_string();
        self.ui.set_lyric_preview_open(false);
        self.ui.set_lyric_preview_title("".into());
        self.ui.set_lyric_preview_meta("".into());
        self.ui.set_lyric_preview_text("".into());
        self.ui.set_lyric_preview_full("".into());
        self.ui.set_lyric_preview_lines(0);
        self.ui.set_lyric_preview_truncated(false);
        *self
            .lyric_preview_lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .lyric_preview_version
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        if title.is_empty() && artist.is_empty() {
            self.ui.set_lyric_download_busy(false);
            self.ui
                .set_lyric_download_rows(ModelRc::new(VecModel::from(Vec::new())));
            self.ui.set_lyric_download_note("请先填写歌名或歌手".into());
            self.ui.set_lyric_dialog_warning("".into());
            return;
        }
        if !sonora_core::plugins::available() {
            self.ui.set_lyric_download_busy(false);
            self.ui
                .set_lyric_download_rows(ModelRc::new(VecModel::from(Vec::new())));
            self.ui.set_lyric_download_note("".into());
            self.ui.set_lyric_dialog_warning(
                "在线歌词由扩展插件提供：请将 sonora_plugins.dll 放入程序 plugins 目录后重启。已有歌词的切换不受影响。"
                    .into(),
            );
            return;
        }
        let epoch = self
            .lyric_dl_page_epoch
            .load(std::sync::atomic::Ordering::Relaxed);
        if epoch == 0 {
            return;
        }
        self.lyric_dl_picks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.ui
            .set_lyric_download_rows(ModelRc::new(VecModel::from(Vec::new())));
        self.ui.set_lyric_download_busy(true);
        self.ui.set_lyric_download_note("正在查找歌词…".into());
        self.ui.set_lyric_dialog_warning("".into());
        let slot = self.lyric_dl_result.clone();
        let duration_ms = track.duration_ms;
        std::thread::spawn(move || {
            // online::search 自己把各来源的失败收进 warnings 并统一去重，永远返回一份结果：
            // 单个来源报错不会拦截其它来源已经拿到的候选。
            let result = lyrics::online::search(&title, &artist, duration_ms);
            *slot.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((epoch, title, artist, result));
        });
    }

    /// tick：歌词搜索 / 预览下载 / 保存结果回填到弹窗。
    /// 纪元不匹配的结果一律丢弃：旧页面的候选绝不显示到新目标曲目的页面上。
    fn tick_lyric_download(&self) {
        if !self.ui.get_lyric_download_open() {
            return;
        }
        let page_epoch = self
            .lyric_dl_page_epoch
            .load(std::sync::atomic::Ordering::Relaxed);

        if let Some((epoch, outcome)) = self
            .lyric_dl_preview
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            if epoch == page_epoch {
                self.ui.set_lyric_download_busy(false);
                match outcome {
                    Ok((lyrics, candidate)) => {
                        let pairs = lyrics::translation_pairs(&lyrics);
                        let translated = (0..lyrics.lines.len())
                            .filter(|index| !lyrics::translation_for(&lyrics, &pairs, *index).is_empty())
                            .count();
                        let meta = format!(
                            "{} · {} 句{}",
                            if lyrics.is_synced { "同步歌词" } else { "纯文本歌词" },
                            lyrics.lines.len(),
                            if translated > 0 {
                                format!(" · {translated} 句译文")
                            } else {
                                " · 此来源没有译文".to_string()
                            }
                        );
                        let truncated = lyrics.lines.len() > 50;
                        self.ui.set_lyric_preview_title(
                            format!(
                                "{} · {} · {}",
                                candidate.title, candidate.artist, candidate.provider
                            )
                            .into(),
                        );
                        let preview_text = preview_lyrics_text(&lyrics, Some(50));
                        let full_text = preview_lyrics_text(&lyrics, None);
                        let line_count = full_text.lines().count().max(1) as i32;
                        self.ui.set_lyric_preview_meta(meta.into());
                        self.ui.set_lyric_preview_text(preview_text.into());
                        self.ui.set_lyric_preview_full(full_text.into());
                        self.ui.set_lyric_preview_lines(line_count);
                        self.ui.set_lyric_preview_truncated(truncated);
                        *self
                            .lyric_preview_lyrics
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some(lyrics);
                        *self
                            .lyric_preview_version
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = Some((
                            format!("download:{}:{}", candidate.provider, candidate.id),
                            candidate.provider.clone(),
                        ));
                        self.ui.set_lyric_preview_open(true);
                    }
                    Err(error) => {
                        self.ui
                            .set_lyric_download_note(format!("下载失败：{error}").into());
                    }
                }
            }
        }

        if let Some((epoch, done)) = self
            .lyric_dl_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            if epoch == page_epoch {
                self.ui.set_lyric_download_busy(false);
                match done {
                    Ok(message) => {
                        self.ui.set_lyric_preview_open(false);
                        self.ui.set_lyric_download_open(false);
                        *self
                            .lyric_preview_lyrics
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = None;
                        self.notify(&message);
                        if let Some(track) = self.lyric_dl_target() {
                            self.sync_lyric_download_for(&track);
                        }
                    }
                    Err(error) => {
                        self.ui
                            .set_lyric_preview_meta(format!("保存失败：{error}").into());
                    }
                }
            }
        }

        let Some((epoch, query_title, query_artist, result)) = self
            .lyric_dl_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        if epoch != page_epoch {
            // 旧目标曲目的搜索结果：直接丢弃，绝不显示、绝不能被点选保存。
            return;
        }
        self.ui.set_lyric_download_busy(false);
        let duration_ms = self
            .lyric_dl_track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|track| track.duration_ms)
            .unwrap_or(0);
        let mut picks = result.candidates;
        // 按匹配度排序，分数相同再按时长差；不截断、不硬编码条数。
        picks.sort_by(|a, b| {
            let score = |candidate: &lyrics::online::Candidate| {
                lyrics::online::candidate_rating(&query_title, &query_artist, duration_ms, candidate)
                    .score
            };
            score(b).cmp(&score(a)).then_with(|| {
                a.duration_ms
                    .abs_diff(duration_ms)
                    .cmp(&b.duration_ms.abs_diff(duration_ms))
            })
        });
        let count = picks.len();
        let rows: Vec<LyricPickRow> = picks
            .iter()
            .enumerate()
            .map(|(index, candidate)| {
                let rating = lyrics::online::candidate_rating(
                    &query_title,
                    &query_artist,
                    duration_ms,
                    candidate,
                );
                let stars = format!(
                    "{}{}",
                    "★".repeat(rating.stars as usize),
                    "☆".repeat(5usize.saturating_sub(rating.stars as usize))
                );
                let album = if candidate.album.trim().is_empty() {
                    "未知专辑"
                } else {
                    candidate.album.trim()
                };
                LyricPickRow {
                    idx: index as i32,
                    title: candidate.title.clone().into(),
                    artist: candidate.artist.clone().into(),
                    detail: format!(
                        "{album} · {} · {}",
                        fmt_ms(candidate.duration_ms),
                        candidate.provider
                    )
                    .into(),
                    rating: format!("来源匹配 {stars} · {}%", rating.score).into(),
                }
            })
            .collect();
        let note = if count > 0 {
            format!("找到 {count} 个歌词版本，点一条即可下载预览")
        } else {
            "没有找到歌词，请调整歌名或歌手后重试。".to_string()
        };
        // 来源失败单独列原因（灰色提示），不管有没有失败都照常展示已收到的候选。
        self.ui
            .set_lyric_dialog_warning(result.warnings.join("；").into());
        self.ui
            .set_lyric_download_rows(ModelRc::new(VecModel::from(rows)));
        self.ui.set_lyric_download_note(note.into());
        *self
            .lyric_dl_picks
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = picks;
    }

    /// 点候选：只下载并解析，拿到预览页后由用户决定「保存并使用」还是「返回搜索」。
    fn lyric_dl_pick(&self, index: i32) {
        if self.ui.get_lyric_download_busy() {
            return;
        }
        let track = self
            .lyric_dl_track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(_track) = track else { return };
        let candidate = self
            .lyric_dl_picks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(index.max(0) as usize)
            .cloned();
        let Some(candidate) = candidate else { return };
        let epoch = self
            .lyric_dl_page_epoch
            .load(std::sync::atomic::Ordering::Relaxed);
        self.ui.set_lyric_download_busy(true);
        self.ui.set_lyric_download_note("正在下载歌词…".into());
        self.ui.set_lyric_preview_open(false);
        *self
            .lyric_preview_lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self
            .lyric_preview_version
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let preview = self.lyric_dl_preview.clone();
        std::thread::spawn(move || {
            let plugin = if candidate.plugin.is_empty() {
                None
            } else {
                Some(candidate.plugin.as_str())
            };
            let outcome = lyrics::online::download(
                &candidate.provider,
                candidate.id,
                candidate.token.as_str(),
                plugin,
            )
            .map(|downloaded| (downloaded, candidate.clone()))
            .map_err(|error| error.to_string());
            *preview.lock().unwrap_or_else(|e| e.into_inner()) = Some((epoch, outcome));
        });
    }

    /// 预览页「返回搜索」：保留候选列表与查询词，回到列表。
    fn lyric_dl_preview_back(&self) {
        self.ui.set_lyric_download_busy(false);
        self.ui.set_lyric_preview_open(false);
    }

    /// 预览页「保存并使用」：保留已有时间校准后落盘，成功关窗并 toast。
    fn lyric_dl_save(&self) {
        if self.ui.get_lyric_download_busy() {
            return;
        }
        let Some(track) = self
            .lyric_dl_track
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let Some(lyrics) = self
            .lyric_preview_lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let version = self
            .lyric_preview_version
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| {
                (
                    format!(
                        "download:{}",
                        lyrics
                            .source
                            .clone()
                            .unwrap_or_else(|| "lyrics".to_string())
                    ),
                    lyrics
                        .source
                        .clone()
                        .unwrap_or_else(|| "下载歌词".to_string()),
                )
            });
        let epoch = self
            .lyric_dl_page_epoch
            .load(std::sync::atomic::Ordering::Relaxed);
        self.ui.set_lyric_download_busy(true);
        let data_dir = self.data_dir.clone();
        let reload = self.lyrics_reload.clone();
        let done = self.lyric_dl_done.clone();
        std::thread::spawn(move || {
            let _guard = lyrics::WRITE_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut lyrics = lyrics;
            if let Some(old) = lyrics::load_for_record(&data_dir, &track) {
                lyrics.user_delay_ms = old.user_delay_ms;
            }
            let source = lyrics
                .source
                .clone()
                .unwrap_or_else(|| "在线歌词".to_string());
            let outcome = lyrics::save_for_record(&data_dir, &track, &lyrics)
                .and_then(|saved| {
                    // 与原版 store_lyrics 一致：同时归档为可切换的歌词版本
                    lyrics::versions::archive_version(
                        &data_dir,
                        &track.id,
                        version.0.clone(),
                        version.1.clone(),
                        &lyrics,
                    )?;
                    reload.store(true, std::sync::atomic::Ordering::Relaxed);
                    Ok(saved.warning.unwrap_or_else(|| {
                        format!("已保存「{source}」的歌词，下次打开会自动读取；点击“译”切换翻译")
                    }))
                })
                .map_err(|error| error.to_string());
            *done.lock().unwrap_or_else(|e| e.into_inner()) = Some((epoch, outcome));
        });
    }

    fn lyric_dialog_use_version(&self, key: &str) {
        let Some(track) = self.lyric_dl_target() else {
            return;
        };
        match lyrics::versions::set_choice(&self.data_dir, &track, key) {
            Ok(_) => {
                if self.lyric_dialog_is_now(&track) {
                    self.sync_lyrics(&track);
                }
                self.sync_lyric_download_for(&track);
            }
            Err(error) => self.notify(&format!("切换歌词版本失败：{error}")),
        }
    }

    fn lyric_dialog_delete_version(&self, key: &str) {
        let Some(track) = self.lyric_dl_target() else {
            return;
        };
        match lyrics::versions::delete_version(&self.data_dir, &track, key) {
            Ok(_) => {
                if self.lyric_dialog_is_now(&track) {
                    self.sync_lyrics(&track);
                }
                self.sync_lyric_download_for(&track);
            }
            Err(error) => self.notify(&format!("删除歌词版本失败：{error}")),
        }
    }

    /// 歌词设置浮层：校准（±0.1s / 长按连发 / 归零）与底部状态文案。
    fn menu_adjust_lyric_delay(&self, delta_ms: i64, reset: bool) {
        let has_lyrics = self
            .lyrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|l| !l.lines.is_empty());
        if !has_lyrics {
            self.set_menu_error("当前歌曲没有歌词");
            self.ui.set_lyric_calib_status("当前歌曲没有歌词".into());
            return;
        }
        if reset {
            self.reset_lyrics_delay();
            self.ui.set_lyric_calib_status("已归零".into());
        } else {
            self.adjust_lyrics_delay(delta_ms);
            self.ui.set_lyric_calib_status("已即时保存".into());
        }
    }

    /// S079：更多菜单「声音与输出」子页动作。
    fn handle_menu_output_action(&self, action: &str) {
        let rest = &action["output:".len()..];
        match rest {
            "refresh" => {
                self.ui.set_bar_output_status("正在刷新设备…".into());
                self.sync_output_menu_state();
                self.refresh_output_devices(true);
            }
            "reconnect" => {
                if self
                    .output_selection
                    .busy
                    .load(std::sync::atomic::Ordering::Acquire)
                {
                    self.ui
                        .set_bar_output_status("正在切换音频输出，请稍候".into());
                    return;
                }
                let settings = Settings::load(&self.db);
                self.ui.set_bar_output_status("正在重新连接…".into());
                self.switch_device(settings.output_device, settings.wasapi_exclusive);
            }
            "sound-settings" => {
                let _ = std::process::Command::new("cmd")
                    .args(["/c", "start", "", "ms-settings:sound"])
                    .spawn();
                self.ui
                    .set_bar_output_status("已打开 Windows 声音设置".into());
            }
            other if other.starts_with("pick|") => {
                let value = &other["pick|".len()..];
                self.select_output_from_menu(value);
            }
            _ => {}
        }
    }

    fn refresh_output_devices(&self, for_menu: bool) {
        self.output_refresh_for_menu
            .store(for_menu, std::sync::atomic::Ordering::Relaxed);
        let slot = self.output_devices.clone();
        let loaded = self.output_devices_loaded.clone();
        loaded.store(false, std::sync::atomic::Ordering::Relaxed);
        std::thread::spawn(move || {
            let list = sonora_core::audio::output::list_devices_detailed();
            if let Ok(mut guard) = slot.lock() {
                *guard = list;
            }
            loaded.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }

    /// 组装更多菜单「期望输出」下拉项与当前选择（缺失的偏好设备保留并标注未连接）。
    fn sync_output_menu_state(&self) {
        let preferred = Settings::load(&self.db)
            .output_device
            .unwrap_or_default();
        let devices = self
            .output_devices
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        let mut options = vec![OutputOption {
            value: "".into(),
            label: "跟随系统默认".into(),
        }];
        // S203：未接入（插孔空置）的端点不进菜单可选列表；偏好仍按名称保留，
        // 缺失时用「（未连接）」占位展示。
        let available: Vec<String> = devices
            .iter()
            .filter(|(_, live)| *live)
            .map(|(name, _)| name.clone())
            .collect();
        for name in &available {
            options.push(OutputOption {
                value: name.clone().into(),
                label: name.clone().into(),
            });
        }
        let missing = !preferred.is_empty() && !available.iter().any(|name| name == &preferred);
        if missing {
            options.push(OutputOption {
                value: preferred.clone().into(),
                label: format!("{preferred}（未连接）").into(),
            });
        }
        let selected = if preferred.is_empty() {
            "跟随系统默认".to_string()
        } else if missing {
            format!("{preferred}（未连接）")
        } else {
            preferred.clone()
        };
        self.ui
            .set_bar_output_options(ModelRc::new(VecModel::from(options)));
        self.ui.set_bar_output_preferred(preferred.into());
        self.ui.set_bar_output_selected(selected.into());
    }

    fn select_output_from_menu(&self, value: &str) {
        if self
            .output_selection
            .busy
            .load(std::sync::atomic::Ordering::Acquire)
        {
            self.ui
                .set_bar_output_status("正在切换音频输出，请稍候".into());
            return;
        }
        let value = value.trim();
        let device = if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        };
        let settings = Settings::load(&self.db);
        let exclusive = device
            .as_deref()
            .is_some_and(sonora_core::audio::output::direct_device)
            || (settings.wasapi_exclusive
                && !settings
                    .output_device
                    .as_deref()
                    .is_some_and(sonora_core::audio::output::direct_device));
        // 先保存选择：指定设备缺失时仍保留偏好（原版「指定设备缺失时保留选择」）。
        self.persist(&[(
            "output_device",
            match &device {
                Some(name) => serde_json::json!(name),
                None => serde_json::Value::Null,
            },
        )]);
        self.ui.set_bar_output_status("正在连接…".into());
        self.sync_output_menu_state();
        self.switch_device(device, exclusive);
    }

    /// S077：倍速统一校验并应用（0.25–4，两位小数；预设/输入/步进共用）。
    fn apply_playback_speed(&self, value: f64) -> Result<(), String> {
        if !value.is_finite() || !(0.25..=4.0).contains(&value) {
            return Err("倍速请输入 0.25–4 之间的数字".into());
        }
        let value = ((value * 100.0).round() / 100.0).clamp(0.25, 4.0);
        self.engine.send(EngineCommand::SetSpeed(value));
        let label = if (value - 1.0).abs() < 0.001 {
            "1× 标准".to_string()
        } else {
            format!("{value}×")
        };
        self.ui.set_speed_text(label.into());
        self.ui.set_eq_speed(speed_text(value).into());
        self.ui.set_eq_speed_value(speed_to_slider(value) as f32);
        self.persist(&[("speed", serde_json::json!(value))]);
        Ok(())
    }

    /// 在线搜词：插件能力（`lyrics_search`），后台线程搜索，结果回写候选表。
    fn search_lyrics(&self) {
        let Some(track) = self.now_track() else {
            self.notify("请先播放一首歌曲");
            return;
        };
        if !sonora_core::plugins::available() {
            self.ui
                .set_lyric_search_note("在线歌词由扩展插件提供：请把插件 dll 放进程序 plugins 目录后重启".into());
            self.ui.set_lyric_search_state(4);
            return;
        }
        self.ui.set_lyric_search_state(1);
        self.ui.set_lyric_search_note("正在搜索…".into());
        let state = self.lyric_search_state.clone();
        let picks = self.lyric_picks.clone();
        let note = self.lyric_search_note.clone();
        std::thread::spawn(move || {
            let result = lyrics::online::search(&track.title, &track.artist, track.duration_ms);
            let mut slot = picks.lock().unwrap_or_else(|e| e.into_inner());
            *slot = result.candidates.clone();
            let count = slot.len();
            drop(slot);
            let text = if count > 0 {
                format!("找到 {count} 个歌词版本")
            } else if result.warnings.is_empty() {
                "没有找到匹配的歌词".to_string()
            } else {
                result.warnings.join("；")
            };
            *note.lock().unwrap_or_else(|e| e.into_inner()) = text;
            state.store(if count > 0 { 2 } else { 3 }, std::sync::atomic::Ordering::Relaxed);
        });
    }

    /// 使用第 idx 个候选：下载 → 保存 → 重载。
    fn apply_lyric_pick(&self, idx: i32) {        let Some(track) = self.now_track() else {
            return;
        };
        let candidate = {
            let picks = self.lyric_picks.lock().unwrap_or_else(|e| e.into_inner());
            picks.get(idx.max(0) as usize).cloned()
        };
        let Some(candidate) = candidate else {
            return;
        };
        self.ui.set_lyric_search_state(1);
        self.ui
            .set_lyric_search_note(format!("正在使用「{}」的歌词…", candidate.provider).into());
        let data_dir = self.data_dir.clone();
        let state = self.lyric_search_state.clone();
        let note = self.lyric_search_note.clone();
        let reload = self.lyrics_reload.clone();
        let toasts = self.toasts.clone();
        std::thread::spawn(move || {
            let plugin = if candidate.plugin.is_empty() {
                None
            } else {
                Some(candidate.plugin.as_str())
            };
            let downloaded = lyrics::online::download(
                &candidate.provider,
                candidate.id,
                candidate.token.as_str(),
                plugin,
            );
            let message;
            match downloaded {
                Ok(mut lyrics) => {
                    let _guard = match lyrics::WRITE_LOCK.lock() {
                        Ok(guard) => guard,
                        Err(error) => error.into_inner(),
                    };
                    if let Some(old) = lyrics::load_for_record(&data_dir, &track) {
                        lyrics.user_delay_ms = old.user_delay_ms;
                    }
                    message = match lyrics::save_for_record(&data_dir, &track, &lyrics) {
                        Ok(_) => {
                            reload.store(true, std::sync::atomic::Ordering::Relaxed);
                            format!("已使用 {} 的歌词", candidate.provider)
                        }
                        Err(error) => format!("歌词保存失败：{error}"),
                    };
                }
                Err(error) => message = error,
            }
            *note.lock().unwrap_or_else(|e| e.into_inner()) = message.clone();
            state.store(0, std::sync::atomic::Ordering::Relaxed);
            toasts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push("info", &message);
        });
    }

    /// 按名称打开专辑 / 歌手详情（播放条、听歌页标题行、列表右键共用）。
    /// 歌手串可能是多人 credits（如 `HOYO-MiX、VMIR`），歌手表按单人聚合，
    /// 所以按内核同一套 credits 规则逐段匹配，命中第一段就进详情。
    fn open_entity(&self, want_artist: bool, name: &str) {
        if name.trim().is_empty() {
            return;
        }
        let names = if want_artist {
            sonora_core::library::artists::credits(name)
        } else {
            vec![name.to_string()]
        };
        let prefix = if want_artist { "artist:" } else { "album:" };
        let mut found = None;
        {
            let map = self.collections.lock().unwrap_or_else(|e| e.into_inner());
            'outer: for candidate in names {
                if let Some((id, _)) = map.iter().find(|(id, (title, _, ids, _, _))| {
                    // 只认曲库主键（album:/artist:）：收藏页/最近播放的副本键
                    // （fav-album: 之类）也以同一标题存在，先匹配到会开错详情页。
                    !ids.is_empty() && title == &candidate && id.starts_with(prefix)
                }) {
                    found = Some(id.clone());
                    break 'outer;
                }
            }
        }
        if let Some(id) = found {
            self.ui.set_listening(false);
            self.open_collection(&id);
        }
    }

    /// 听歌页更多菜单的动作（字符串键，见 .slint 的 np-action 调用点）。
    /// #37：相邻两次传输命令至少间隔 260ms，避免双击「下一首」连跳两首。
    fn transport_throttled(&self) -> bool {
        use std::sync::atomic::Ordering;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let last = self.last_transport_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) < 260 {
            return true;
        }
        self.last_transport_ms.store(now, Ordering::Relaxed);
        false
    }

    /// #37：副轨开关只认一个状态源，三处读数一次写齐，避免「译」误关整块歌词。
    /// `translation-on` 是副轨总开关；`romaji-on` 决定副轨显示哪条轨。
    fn set_lyric_translation(&self, on: bool) {
        self.ui.set_lyric_translation(on);
        // 开启译文时退出罗马音模式，保证「译」「音」二选一。
        if on {
            self.ui.set_lyric_romaji(false);
        }
        self.ui.set_lyric_mode((if on { "原文 + 翻译" } else { "原文" }).into());
        self.persist(&[
            (
                "lyric_mode",
                serde_json::json!(if on { "bilingual" } else { "original" }),
            ),
            ("lyric_secondary", serde_json::json!("translation")),
        ]);
        self.rebuild_lyric_rows_for_lane();
    }

    /// 音译开关：与译文共用副轨总开关，romaji-on 决定填罗马音轨。
    fn set_lyric_romaji(&self, on: bool) {
        // 总开关随 on 走；关闭时 romaji-on 也归零，回到「仅原文」。
        self.ui.set_lyric_translation(on);
        self.ui.set_lyric_romaji(on);
        self.ui.set_lyric_mode((if on { "原文 + 罗马音" } else { "原文" }).into());
        self.persist(&[
            (
                "lyric_mode",
                serde_json::json!(if on { "bilingual" } else { "original" }),
            ),
            (
                "lyric_secondary",
                serde_json::json!(if on { "romaji" } else { "translation" }),
            ),
        ]);
        self.rebuild_lyric_rows_for_lane();
    }

    /// 二选一状态变化后重建行模型：按当前 lane 重新填副轨，不清空 line。
    fn rebuild_lyric_rows_for_lane(&self) {
        self.ui.set_lyric_lines(ModelRc::new(VecModel::from(
            self.lyric_rows(*self.active_line.lock().unwrap_or_else(|e| e.into_inner())),
        )));
    }

    /// #22：真下拉的候选项选中。key 来自设置页组件，index 与 UI 里的 options 顺序一致。
    /// 这里直接写设置/引擎，不再靠「点一下切下一个」逼近目标值。
    fn select_choice(&self, key: &str, index: i32) {
        let i = index.max(0) as usize;
        match key {
            "theme" => {
                let dark = i == 1;
                self.ui.set_theme_dark(dark);
                self.ui.global::<Theme>().set_dark(dark);
                self.apply_scene(dark);
                self.persist(&[("theme", serde_json::json!(if dark { "dark" } else { "light" }))]);
            }
            "policy" => {
                let (value, label) = match i {
                    1 => ("always", "总是跟随"),
                    2 => ("manual", "仅手动"),
                    _ => ("smart", "智能记忆"),
                };
                self.ui.set_device_policy(label.into());
                self.persist(&[("device_switch_policy", serde_json::json!(value))]);
            }
            "channel" => {
                let (value, label) = if i == 1 {
                    ("stereo", "始终立体声")
                } else {
                    ("auto", "按设备自动")
                };
                self.ui.set_channel_text(label.into());
                self.persist(&[("channel_mapping", serde_json::json!(value))]);
                self.notify("声道映射已更新，重连输出后生效");
            }
            "mode" => {
                if let Some((value, icon, label)) = MODES.get(i) {
                    self.engine.send(EngineCommand::SetMode((*value).into()));
                    self.ui.set_mode_glyph((*icon).into());
                    self.ui.set_mode_text((*label).into());
                    self.ui.set_queue_mode_text((*label).into());
                    self.persist(&[("mode", serde_json::json!(value))]);
                }
            }
            "speed" => {
                const SPEEDS: [f64; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];
                if let Some(&speed) = SPEEDS.get(i) {
                    self.engine.send(EngineCommand::SetSpeed(speed));
                    let label = if (speed - 1.0).abs() < 0.001 {
                        "1× 标准".to_string()
                    } else {
                        format!("{speed}×")
                    };
                    self.ui.set_speed_text(label.into());
                    self.ui.set_eq_speed(speed_text(speed).into());
                    self.ui.set_eq_speed_value(speed_to_slider(speed) as f32);
                    self.persist(&[("speed", serde_json::json!(speed))]);
                }
            }
            "lyric-mode" => {
                // 设置页只切「原文 / 原文 + 译文」，回到译文轨；罗马音在听歌页用「音」键选。
                let (value, label, bilingual) = if i == 1 {
                    ("bilingual", "原文 + 翻译", true)
                } else {
                    ("original", "原文", false)
                };
                self.ui.set_lyric_mode(label.into());
                self.ui.set_lyric_translation(bilingual);
                self.ui.set_lyric_romaji(false);
                self.persist(&[
                    ("lyric_mode", serde_json::json!(value)),
                    ("lyric_secondary", serde_json::json!("translation")),
                ]);
                self.rebuild_lyric_rows_for_lane();
                self.notify("显示语言已更新");
            }
            "word-mode" => {
                let (value, label) = if i == 1 { ("line", "整行高亮") } else { ("auto", "逐字优先") };
                self.ui.set_word_mode(label.into());
                self.persist(&[("word_mode", serde_json::json!(value))]);
                self.notify("高亮方式已更新");
            }
            "sung-mode" => {
                let mut style = Settings::load(&self.db).desktop_lyrics;
                style.color_mode = if i == 1 { "solid" } else { "gradient" }.into();
                self.save_desktop_style(&style);
            }
            "gradient" => {
                const ANGLES: [u32; 5] = [90, 180, 135, 270, 0];
                if let Some(&angle) = ANGLES.get(i) {
                    let mut style = Settings::load(&self.db).desktop_lyrics;
                    style.gradient_angle = angle;
                    self.save_desktop_style(&style);
                }
            }
            "sleep" => {
                if let Some(&minutes) = SLEEP_STEPS.get(i) {
                    let seconds = if minutes == 0 { None } else { Some(minutes * 60) };
                    self.sleep_total_secs
                        .store(seconds.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
                    self.engine.send(EngineCommand::SetSleepTimer(seconds));
                    let label = sleep_text(minutes);
                    self.ui.set_eq_sleep_text(label.clone().into());
                    self.ui.set_sleep_label(label.into());
                    self.notify(if minutes == 0 { "睡眠定时已关闭" } else { "睡眠定时已开始" });
                }
            }
            "eq-preset" => self.apply_eq_preset_index(i),
            _ => {}
        }
    }

    /// 播放栏与全屏听歌页共用的动作分发入口（#21/#36）：两条路径走同一套逻辑，
    /// 避免听歌页的歌词/封面/AB 动作落进 np_action 的「未处理」分支。
    /// S072–S075：更多操作浮层打开时先清掉上次错误，失败再回写到底部 status。
    fn dispatch_more_action(self: &Arc<Self>, action: &str) {
        self.set_menu_error("");
        match action {
            "menu-reset" => {}
            "desktop-lyrics" => self.ui.invoke_toggle_desktop_lyrics(),
            // S158：保留居中歌词设置及已保存版本，下载仍走独立弹窗。
            "lyric-settings-open" => {
                self.ui.set_lyric_calib_status("".into());
                self.set_menu_error("");
                self.ui.set_bar_menu_open(false);
                self.ui.set_lyric_settings_open(true);
            }
            "lyric-download" | "lyric-panel" => {
                if let Some(track) = self.now_track() {
                    self.open_lyrics_download_for(track);
                } else {
                    self.notify("请先播放一首歌曲");
                }
            }
            "lyric-import" => self.import_lyrics(),
            "cover" => {
                if let Some(track) = self.now_track() {
                    *self.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((track.id.clone(), vec![track.id]));
                    self.open_cover_editor();
                }
            }
            "lyric-export" => self.export_lyrics(),
            // S093 / S133：播放条与更多菜单共用重定位弹窗（展示原路径 + 目录/单文件/取消）。
            "relocate" => self.open_relocate_for_current(),
            // S094：评分改为独立弹窗直接点选五星（不再在菜单里堆叠加星按钮）。
            "open-rating" => self.open_rating_for_current(),
            // S088：歌曲详情与文件路径（字段表 + 完整路径 + 播放统计）。
            "details" => self.open_details_for_current(),
            // S089：绑定 / 播放 MV。
            "bind-mv" => self.open_mv_for_current(),
            // S090：剪取片段、分享收听次数（导入歌词由 lyric-import 走同一套原生文件选择）。
            "clip" => self.open_clip_for_current(),
            "share-plays" => self.open_share_plays_for_current(),
            // S095：后台控制在独立弹层完成（打开时从已保存配置创建编辑副本）。
            "background" => self.open_background_dialog(),
            // 标 A / 标 B 走内核 experience：与「已标 A / 循环」摘要、徽章共用同一份状态。
            "ab:start" => {
                let pos = self.engine.state.lock().map(|s| s.position_ms).unwrap_or(0);
                match self.experience_call("mark-a", vec![], None, None) {
                    Ok(()) => self
                        .ab_anchor
                        .store(pos, std::sync::atomic::Ordering::Relaxed),
                    Err(message) => self.set_menu_error(&message),
                }
            }
            "ab:end" => match self.experience_call("mark-b", vec![], None, None) {
                Ok(()) => {
                    if let Some((a, b)) = self
                        .engine
                        .state
                        .lock()
                        .ok()
                        .and_then(|state| state.ab_loop)
                    {
                        self.ab_anchor.store(a, std::sync::atomic::Ordering::Relaxed);
                        self.ui
                            .set_eq_ab_text(format!("{}–{}", fmt_ms(a), fmt_ms(b)).into());
                    }
                }
                Err(message) => self.set_menu_error(&message),
            },
            "ab:clear" => {
                // SetAbLoop(None) 会清掉 ab_loop 与 pending_a（原版 setAbLoop([null]) 同义）。
                self.engine.send(EngineCommand::SetAbLoop(None));
                self.ui.set_eq_ab_text("未设置".into());
            }
            other if other.starts_with("ab:apply|") => {
                let payload = &other["ab:apply|".len()..];
                let mut parts = payload.split('|');
                let a_text = parts.next().unwrap_or("");
                let b_text = parts.next().unwrap_or("");
                let duration_ms = self
                    .engine
                    .state
                    .lock()
                    .map(|state| state.duration_ms)
                    .unwrap_or(0);
                let (Some(a), Some(b)) =
                    (parse_playback_time(a_text), parse_playback_time(b_text))
                else {
                    self.set_menu_error("请输入有效的 A / B 时间，B 须晚于 A 且不超过曲长");
                    return;
                };
                if b <= a || b > duration_ms {
                    self.set_menu_error("请输入有效的 A / B 时间，B 须晚于 A 且不超过曲长");
                    return;
                }
                self.engine.send(EngineCommand::SetAbLoop(Some((a, b))));
                self.ui
                    .set_eq_ab_text(format!("{}–{}", fmt_ms(a), fmt_ms(b)).into());
            }
            other if other.starts_with("seek:") => {
                let text = &other["seek:".len()..];
                let duration_ms = self
                    .engine
                    .state
                    .lock()
                    .map(|state| state.duration_ms)
                    .unwrap_or(0);
                let Some(ms) = parse_playback_time(text) else {
                    self.set_menu_error("请输入曲长以内的秒数或 分:秒，可含小数");
                    return;
                };
                if ms > duration_ms {
                    self.set_menu_error("请输入曲长以内的秒数或 分:秒，可含小数");
                    return;
                }
                if let Err(message) = self.experience_call("seek", vec![], None, Some(ms)) {
                    self.set_menu_error(&message);
                }
            }
            other if other.starts_with("stop:") => {
                let condition = &other["stop:".len()..];
                if matches!(condition, "off" | "current" | "queue") {
                    let action = format!("stop-{condition}");
                    if let Err(message) = self.experience_call(&action, vec![], None, None) {
                        self.set_menu_error(&message);
                    }
                }
            }
            other if other.starts_with("delay:") => {
                let arg = other["delay:".len()..].trim();
                if arg == "reset" {
                    self.menu_adjust_lyric_delay(0, true);
                } else if let Ok(delta) = arg.parse::<i64>() {
                    self.menu_adjust_lyric_delay(delta, false);
                }
            }
            other if other.starts_with("sleep:") => {
                let text = other["sleep:".len()..].trim();
                // 兼容旧入口的「关闭」，新面板用「取消停止任务」。
                if text == "0" {
                    self.sleep_total_secs
                        .store(0, std::sync::atomic::Ordering::Relaxed);
                    self.engine.send(EngineCommand::SetSleepTimer(None));
                    return;
                }
                let Some(minutes) = text
                    .parse::<u32>()
                    .ok()
                    .filter(|minutes| (1..=1440).contains(minutes))
                else {
                    self.set_menu_error("睡眠定时请输入 1–1440 分钟");
                    return;
                };
                let seconds = minutes as u64 * 60;
                self.sleep_total_secs
                    .store(seconds, std::sync::atomic::Ordering::Relaxed);
                self.engine.send(EngineCommand::SetSleepTimer(Some(seconds)));
            }
            // S077：倍速输入 / 步进（±0.05）统一走同一校验与落盘。
            other if other.starts_with("speed-step:") => {
                let payload = &other["speed-step:".len()..];
                let (base_text, delta_text) = payload.rsplit_once('|').unwrap_or((payload, "0"));
                let delta = delta_text.trim().parse::<f64>().unwrap_or(0.0);
                let base = base_text
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .unwrap_or_else(|| {
                        self.engine
                            .state
                            .lock()
                            .map(|state| state.speed)
                            .unwrap_or(1.0)
                    });
                let next = ((base + delta) * 100.0).round() / 100.0;
                if let Err(message) = self.apply_playback_speed(next) {
                    self.set_menu_error(&message);
                }
            }
            other if other.starts_with("speed:") => {
                let text = other["speed:".len()..].trim();
                match text.parse::<f64>() {
                    Ok(value) => {
                        if let Err(message) = self.apply_playback_speed(value) {
                            self.set_menu_error(&message);
                        }
                    }
                    Err(_) => self.set_menu_error("倍速请输入 0.25–4 之间的数字"),
                }
            }
            // S079：声音与输出子页（刷新 / 重连 / 选设备 / 系统设置 / 均衡器入口）。
            other if other.starts_with("output:") => {
                self.handle_menu_output_action(other);
            }
            other => self.np_action(other),
        }
    }

    fn base_action(&self, action: &str) {
        if let Some(rest) = action.strip_prefix("speed:") {
            // 原版 openTools 的 setSpeed：先改引擎，再持久化 settings.speed；成功不弹 toast。
            if let Ok(value) = rest.parse::<f64>() {
                let _ = self.apply_playback_speed(value);
            }
            return;
        }
        if let Some(rest) = action.strip_prefix("sleep:") {
            if let Ok(minutes) = rest.parse::<u64>() {
                let seconds = if minutes == 0 { None } else { Some(minutes * 60) };
                self.sleep_total_secs
                    .store(seconds.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
                self.engine.send(EngineCommand::SetSleepTimer(seconds));
                self.notify(if minutes == 0 {
                    "睡眠定时已关闭"
                } else {
                    "睡眠定时已开始"
                });
            }
            return;
        }
        if let Some(rest) = action.strip_prefix("rate:") {
            if let (Ok(stars), Some(track)) = (rest.parse::<u8>(), self.now_track()) {
                let mut stats = self.db.stats(&track.id).unwrap_or_default();
                stats.rating = stars.min(5);
                if let Err(error) = self.db.upsert_stats(&track.id, &stats) {
                    self.notify(&format!("评分写入失败：{error}"));
                } else {
                    self.notify(if stars == 0 { "已清除评分" } else { "已评分" });
                }
            }
            return;
        }
        match action {
            "eq" => {
                self.ui.set_listening(false);
                self.ui.set_current_view(8);
                self.ui.set_settings_page(9);
            }
            "background" => {
                self.ui.set_listening(false);
                self.ui.set_current_view(8);
                self.ui.set_settings_page(5);
            }
            "copy" => {
                if let Some(track) = self.now_track() {
                    #[cfg(target_os = "windows")]
                    {
                        if win32::copy(&track.path) {
                            self.notify("已复制完整路径");
                        } else {
                            self.notify("复制失败");
                        }
                    }
                    #[cfg(not(target_os = "windows"))]
                    {
                        self.notify(&track.path);
                    }
                }
            }
            "reveal" => {
                if let Some(track) = self.now_track() {
                    let dir = std::path::Path::new(&track.path)
                        .parent()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_default();
                    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                }
            }
            other => eprintln!("未处理的听歌页动作：{other}"),
        }
    }

    /// 基础动作（供分发器兜底）；别在这里再调 dispatch，否则未处理动作会无限递归。
    fn np_action(&self, action: &str) {
        self.base_action(action);
    }

    /// 播放位置变化时只更新活动行（每秒最多几次模型重建）。
    fn sync_active_line(&self, position_ms: u64) {
        let next = {
            let guard = self.lyrics.lock().unwrap_or_else(|e| e.into_inner());
            let Some(lyrics) = guard.as_ref() else {
                return;
            };
            if !lyrics.is_synced {
                return;
            }
            lyrics::active_line_index(lyrics, position_ms)
        };
        let mut current = self.active_line.lock().unwrap_or_else(|e| e.into_inner());
        if *current == next {
            return;
        }
        let previous = *current;
        *current = next;
        drop(current);
        let rows = self.lyric_rows(next);
        let index = next.map(|i| i as i32).unwrap_or(-1);
        // Keep the model identity: replacing it resets LyricDrum's scroll position.
        let model = self.ui.get_lyric_lines();
        for row_index in previous.into_iter().chain(next) {
            if let Some(row) = rows.get(row_index) {
                model.set_row_data(row_index, row.clone());
            }
        }
        self.ui.set_lyric_active(index);
    }

    /// 局部写入设置：读最新 JSON 打补丁再整份写回（与命令层同一把语义）。
    fn switch_device(&self, device: Option<String>, exclusive: bool) {
        if self.output_selection.busy.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.notify("正在切换音频输出，请稍候");
            return;
        }
        let slot = self.output_selection.clone();
        let engine = self.engine.clone();
        self.notify("正在连接音频输出…");
        std::thread::spawn(move || {
            let result = engine.configure_output(device, exclusive).map(|r| r.landed);
            *slot.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        });
    }

    /// S209：交叉淡入（毫秒）唯一的落盘入口。设置页的输入框 / 上下微调与均衡器页的
    /// 滑块共用：夹到 0–12000，写引擎、写设置，并把两处读数（数字文本 + 秒读数）对齐。
    fn apply_crossfade(&self, ms: u32) {
        let ms = ms.min(12_000);
        self.ui.set_crossfade_text(format!("{ms}").into());
        self.ui.set_eq_crossfade(crossfade_text(ms).into());
        self.ui
            .set_eq_crossfade_value((ms as f32 / 12_000.0).clamp(0.0, 1.0));
        self.engine.send(EngineCommand::SetCrossfade(ms));
        self.persist(&[("crossfade_ms", serde_json::json!(ms))]);
    }

    fn persist(&self, patch: &[(&str, serde_json::Value)]) {
        persist_settings(&self.db, patch);
    }

    /// 扫描/导入/移除后从数据库重建曲库视图；失败的曲目（文件已移走）继续隐藏。
    fn reload_library(&self) {
        let tracks: Vec<Track> = self
            .db
            .all_tracks()
            .unwrap_or_default()
            .into_iter()
            .filter(|track| std::path::Path::new(&track.path).is_file())
            .collect();
        {
            let mut guard = self.tracks.write().unwrap_or_else(|e| e.into_inner());
            *guard = Arc::new(tracks);
        }
        // 勾选跟着数据源走：已从曲库消失的 id 清掉，锚点失效则清空（原版 selected.bind）
        {
            let snapshot = self.tracks();
            let known: std::collections::HashSet<&str> =
                snapshot.iter().map(|t| t.id.as_str()).collect();
            self.lib()
                .selection
                .bind(&|id| known.contains(id));
        }
        // 三个分类一起重建：收藏 / 最近播放的成员随统计库变，不能只刷当前这一屏
        for view in [0, 6, 7] {
            self.refresh_library(view);
        }
        self.load_playlists();
        let view = self.ui.get_current_view();
        self.refresh_view(view);
    }

    fn playlist_row(
        &self,
        playlist: &sonora_core::models::Playlist,
        active: bool,
    ) -> PlaylistRow {
        let cover_path = self.playlist_cover_source(playlist);
        PlaylistRow {
            id: playlist.id.clone().into(),
            name: playlist.name.clone().into(),
            active,
            count: playlist.track_ids.len().to_string().into(),
            // 侧栏歌单头像 26px：按显示尺寸预缩放（96→26 预缩，避免 Skia 双线性发糊）。
            cover: self.cover_display_for(cover_path.as_deref(), 26),
        }
    }

    // ---------- 歌单管理（新建 / 重命名 / 清空 / 删除 / 导出 / 加入歌单） ----------

    fn load_playlists(&self) {
        let playlists = self.db.playlists().unwrap_or_default();
        let rows: Vec<PlaylistRow> = playlists
            .iter()
            .map(|playlist| self.playlist_row(playlist, false))
            .collect();
        self.ui.set_playlists(ModelRc::new(VecModel::from(rows)));
    }

    /// 「加入歌单」选择器的行模型（封面与计数复用侧栏行结构）。
    fn load_pick_rows(&self) {
        let playlists = self.db.playlists().unwrap_or_default();
        let rows: Vec<PlaylistRow> = playlists
            .iter()
            .map(|playlist| self.playlist_row(playlist, false))
            .collect();
        self.ui.set_pick_rows(ModelRc::new(VecModel::from(rows)));
    }


    /// 轻提示：toast 队列的别名（历史命名保留，调用点不必动）。
    fn flash(&self, text: &str) {
        self.notify(text);
    }

    /// 弹层定位：与歌曲菜单同一套（GetCursorPos + 窗口原点 / 缩放，贴边收进来）。
    fn cursor_menu_pos(&self, menu_w: f32, menu_h: f32) -> Option<(f32, f32)> {
        let window = self.ui.window();
        let scale = window.scale_factor() as f64;
        let origin = window.position();
        let size = window.size();
        let (cx, cy) = win32::cursor_pos()?;
        let mut x = ((cx - origin.x) as f64) / scale;
        let mut y = ((cy - origin.y) as f64) / scale;
        x = x.clamp(8.0, ((size.width as f64) / scale - (menu_w as f64 + 8.0)).max(8.0));
        y = y.clamp(8.0, ((size.height as f64) / scale - (menu_h as f64 + 8.0)).max(8.0));
        Some((x as f32, y as f32))
    }

    fn playlist_name(&self, id: &str) -> String {
        self.db
            .playlist(id)
            .ok()
            .flatten()
            .map(|playlist| playlist.name)
            .unwrap_or_default()
    }

    fn create_playlist(&self, name: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let playlist = Playlist {
            id: util::new_id(),
            name: name.to_string(),
            description: String::new(),
            tags: Vec::new(),
            track_ids: Vec::new(),
            pinned_track_ids: Vec::new(),
            excluded_track_ids: Vec::new(),
            created: util::now_unix(),
            is_smart: false,
            rule: None,
            cover_path: None,
            cover_track_id: None,
        };
        match self.db.upsert_playlist(&playlist) {
            Ok(()) => {
                self.load_playlists();
                Some(playlist.id)
            }
            Err(error) => {
                self.flash(&format!("新建歌单失败：{error}"));
                None
            }
        }
    }

    fn rename_playlist(&self, id: &str, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let Some(mut playlist) = self.db.playlist(id).ok().flatten() else {
            return false;
        };
        playlist.name = name.to_string();
        match self.db.upsert_playlist(&playlist) {
            Ok(()) => {
                self.load_playlists();
                let current = self
                    .current_playlist
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if current.as_deref() == Some(id) {
                    self.open_playlist(id);
                }
                true
            }
            Err(error) => {
                self.flash(&format!("重命名失败：{error}"));
                false
            }
        }
    }

    fn delete_playlist(&self, id: &str) {
        let name = self.playlist_name(id);
        if let Err(error) = self.db.delete_playlist(id) {
            self.flash(&format!("删除歌单失败：{error}"));
            return;
        }
        // 删的是正在看的歌单 → 退回音乐库，避免详情页停在已不存在的集合上
        let current = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.load_playlists();
        if current.as_deref() == Some(id) {
            self.ui.set_current_view(0);
            self.refresh_view(0);
        }
        self.flash(&format!("已删除「{name}」，音乐文件保留"));
    }

    fn clear_playlist(&self, id: &str) {
        let Some(mut playlist) = self.db.playlist(id).ok().flatten() else {
            return;
        };
        if playlist.is_smart {
            self.flash("智能歌单不能清空");
            return;
        }
        playlist.track_ids.clear();
        if let Err(error) = self.db.upsert_playlist(&playlist) {
            self.flash(&format!("清空失败：{error}"));
            return;
        }
        self.load_playlists();
        let current = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if current.as_deref() == Some(id) {
            self.open_playlist(id);
        }
        self.flash(&format!("已清空「{}」，音乐文件保留", playlist.name));
    }

    /// 智能歌单：按规则重算一次（内核 resolve_playlist 对 is_smart 会跑规则）。
    /// 智能歌单构建器的当前草稿（字段/运算符/排序/上限）。
    fn smart_draft(&self) -> SmartDraft {
        self.smart_draft.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 打开构建器：默认「歌手 包含 <空>」。
    fn open_smart_builder(&self) {
        let draft = SmartDraft::default();
        *self.smart_draft.lock().unwrap_or_else(|e| e.into_inner()) = draft.clone();
        self.ui.set_smart_name(format!("智能歌单 {}", util::now_unix() % 1000).into());
        self.ui.set_smart_value(draft.value.clone().into());
        self.push_smart_ui(&draft);
        self.ui.set_smart_open(true);
    }

    /// 草稿 → 弹层标签 + 预览。
    fn push_smart_ui(&self, draft: &SmartDraft) {
        self.ui.set_smart_field(draft.field_label().into());
        self.ui.set_smart_op(draft.op_label().into());
        self.ui.set_smart_sort(draft.sort_label().into());
        self.ui.set_smart_order(draft.order_label().into());
        self.ui.set_smart_limit(draft.limit_label().into());
        let matched = sonora_core::smart::evaluate(
            &draft.rule(),
            &self.tracks(),
            &self.stats(),
        );
        self.ui.set_smart_preview(
            format!("当前规则会收到 {} 首曲目", matched.len()).into(),
        );
    }

    fn smart_cycle_field(&self) {
        let mut draft = self.smart_draft();
        draft.field = (draft.field + 1) % SmartDraft::FIELD_COUNT;
        *self.smart_draft.lock().unwrap_or_else(|e| e.into_inner()) = draft.clone();
        self.push_smart_ui(&draft);
    }

    fn smart_cycle_op(&self) {
        let mut draft = self.smart_draft();
        draft.op = (draft.op + 1) % SmartDraft::OP_COUNT;
        *self.smart_draft.lock().unwrap_or_else(|e| e.into_inner()) = draft.clone();
        self.push_smart_ui(&draft);
    }

    fn smart_cycle_sort(&self) {
        let mut draft = self.smart_draft();
        draft.sort = (draft.sort + 1) % SmartDraft::SORT_COUNT;
        *self.smart_draft.lock().unwrap_or_else(|e| e.into_inner()) = draft.clone();
        self.push_smart_ui(&draft);
    }

    fn smart_cycle_order(&self) {
        let mut draft = self.smart_draft();
        draft.desc = !draft.desc;
        *self.smart_draft.lock().unwrap_or_else(|e| e.into_inner()) = draft.clone();
        self.push_smart_ui(&draft);
    }

    fn smart_cycle_limit(&self) {
        let mut draft = self.smart_draft();
        draft.limit = (draft.limit + 1) % SmartDraft::LIMITS.len();
        *self.smart_draft.lock().unwrap_or_else(|e| e.into_inner()) = draft.clone();
        self.push_smart_ui(&draft);
    }

    /// 建歌单：写 rule + is_smart，随后 resolve 一次落 track_ids。
    fn smart_create(&self) {
        let name = self.ui.get_smart_name().to_string();
        let name = name.trim();
        if name.is_empty() {
            self.notify_err("请填写歌单名称");
            return;
        }
        let mut draft = self.smart_draft();
        draft.value = self.ui.get_smart_value().to_string();
        let playlist = Playlist {
            id: util::new_id(),
            name: name.to_string(),
            description: String::new(),
            tags: Vec::new(),
            track_ids: Vec::new(),
            pinned_track_ids: Vec::new(),
            excluded_track_ids: Vec::new(),
            created: util::now_unix(),
            is_smart: true,
            rule: Some(draft.rule()),
            cover_path: None,
            cover_track_id: None,
        };
        let id = playlist.id.clone();
        match self.db.upsert_playlist(&playlist) {
            Ok(()) => {
                self.refresh_smart_playlist(&id);
                self.load_playlists();
                self.ui.set_smart_open(false);
                self.open_playlist(&id);
                self.notify(&format!("已创建智能歌单「{name}」"));
            }
            Err(error) => self.notify_err(&format!("创建失败：{error}")),
        }
    }

    fn refresh_smart_playlist(&self, id: &str) {
        let Some(playlist) = self.db.playlist(id).ok().flatten() else {
            return;
        };
        if !playlist.is_smart {
            return;
        }
        match self.db.resolve_playlist(playlist) {
            Ok(_) => {
                let current = self
                    .current_playlist
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if current.as_deref() == Some(id) {
                    self.open_playlist(id);
                }
                self.flash("智能歌单已刷新");
            }
            Err(error) => self.flash(&format!("刷新失败：{error}")),
        }
    }

    fn add_ids_to_playlist(&self, id: &str, ids: &[String]) {
        let name = self.playlist_name(id);
        match self.db.edit_playlist_members(id, ids, true) {
            Ok(_) => {
                self.load_playlists();
                let current = self
                    .current_playlist
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if current.as_deref() == Some(id) {
                    self.open_playlist(id);
                }
                self.flash(&format!("已添加 {} 首到「{name}」", ids.len()));
            }
            Err(error) => self.flash(&format!("添加失败：{error}")),
        }
    }

    /// 从歌单移除曲目：内核按 id+add=false 编辑成员，随后整表刷新。
    /// 撤销由上层在移除前缓存整份 playlist 快照实现。
    fn remove_from_playlist(&self, pl_id: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        match self.db.edit_playlist_members(pl_id, ids, false) {
            Ok(_) => {
                self.load_playlists();
                let current = self
                    .current_playlist
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if current.as_deref() == Some(pl_id) {
                    // S127：原地刷新（副标题计数/封面/行模型），滚动位置保留
                    self.refresh_playlist_page();
                }
                self.flash(&format!("已从歌单移除 {} 首", ids.len()));
            }
            Err(error) => self.flash(&format!("移除失败：{error}")),
        }
    }

    /// 从监控目录移除一个文件夹（不动音频文件，只停监控 + 重扫计数）。
    fn remove_music_folder(&self, path: &str) {
        let mut settings = Settings::load(&self.db);
        let before = settings.music_folders.len();
        settings.music_folders.retain(|f| f != path);
        if settings.music_folders.len() == before {
            return;
        }
        self.persist(&[
            ("music_folders", serde_json::json!(settings.music_folders)),
        ]);
        self.refresh_folders();
        self.notify("已从监控目录移除（音频文件保留）");
    }

    /// 重建设置页的监控目录列表模型。
    fn refresh_folders(&self) {
        let settings = Settings::load(&self.db);
        let tracks = self.tracks();
        let mut folders: Vec<FolderItem> = Vec::new();
        for folder in &settings.music_folders {
            let path = std::path::Path::new(folder);
            let count = tracks
                .iter()
                .filter(|track| track.path.starts_with(folder.as_str()))
                .count();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| folder.clone());
            folders.push(FolderItem {
                name: name.into(),
                path: folder.clone().into(),
                count: format!("{count} 首").into(),
            });
        }
        self.ui.set_folders(ModelRc::new(VecModel::from(folders)));
        // 目录变动后重算「嵌套完全包含」提示
        let tracks = self.tracks();
        let hints = contained_folders(&settings.music_folders, &tracks);
        self.ui.set_nested_folders_show(!hints.is_empty());
        if let Some((inner, outer, count)) = hints.first() {
            let name = |path: &str| {
                std::path::Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.to_string())
            };
            let extra = if hints.len() > 1 {
                format!("（另有 {} 个）", hints.len() - 1)
            } else {
                String::new()
            };
            self.ui.set_nested_folders_hint(
                format!(
                    "「{}」被「{}」完全包含：它下面 {count} 首曲目都在外层目录里，继续监控只是重复扫描，建议移除内层。{extra}",
                    name(inner),
                    name(outer)
                )
                .into(),
            );
        }
    }

    // ── 更新与集成：文件关联 / 本地更新 / 资料包 ─────────────────────

    /// 注册文件关联（audio/video）并刷新设置页状态行。
    fn register_associations(&self, audio: bool, video: bool) {
        #[cfg(target_os = "windows")]
        {
            match integration::register(audio, video) {
                Ok(()) => self.notify("已注册，可在「打开方式」中选择声屿"),
                Err(error) => self.notify_err(&format!("注册失败：{error}")),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (audio, video);
            self.notify_err("文件关联仅支持 Windows");
        }
        push_integration_status(self);
    }

    /// 移除声屿注册（保留程序与资料）。
    fn unregister_associations(&self) {
        #[cfg(target_os = "windows")]
        {
            match integration::unregister() {
                Ok(()) => self.notify("已移除声屿注册"),
                Err(error) => self.notify_err(&format!("移除失败：{error}")),
            }
        }
        push_integration_status(self);
    }

    /// 只清理旧版残留注册。
    fn cleanup_legacy_associations(&self) {
        #[cfg(target_os = "windows")]
        {
            let removed = integration::cleanup_legacy();
            self.notify(if removed == 0 {
                "没有需要清理的旧版残留"
            } else {
                "已清理旧版残留"
            });
        }
        push_integration_status(self);
    }

    /// 选包 → 解压 → 校验，成功后把版本/说明/体积摊到设置页。
    fn pick_update_package(&self) {
        let picked = dialog_dirs::dialog(&self.db, dialog_dirs::UPDATE_PACKAGE)
            .set_title("选择 Sonora 本地更新包")
            .add_filter("Sonora 更新包", &["zip"])
            .pick_file();
        let Some(path) = picked else { return };
        let _ = dialog_dirs::remember(&self.db, dialog_dirs::UPDATE_PACKAGE, &path);
        self.ui.set_update_status("正在解压并校验更新包…".into());
        self.ui.set_update_ready(false);
        self.ui.set_update_preview("".into());
        let current = env!("CARGO_PKG_VERSION");
        match local_update::prepare(&path, current) {
            Ok(prepared) => {
                let preview = prepared.preview(current);
                let notes = preview
                    .notes
                    .lines()
                    .take(4)
                    .collect::<Vec<_>>()
                    .join("\n");
                self.ui.set_update_preview(
                    format!(
                        "{} → {} · {} 个文件 · {}\n{notes}",
                        preview.current,
                        preview.version,
                        preview.files,
                        human_size(preview.bytes)
                    )
                    .into(),
                );
                self.ui.set_update_ready(true);
                self.ui.set_update_status(
                    "已校验通过。更新会先备份 data，再原位替换程序文件。".into(),
                );
                *self.update_prepared.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepared);
            }
            Err(error) => {
                self.ui
                    .set_update_status(format!("更新包不可用：{error}").into());
            }
        }
    }

    /// 安装：备份 data + 原位替换 + 拉起新版并退出当前进程。
    fn install_update_package(self: &Arc<Self>) {
        let prepared = self
            .update_prepared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(prepared) = prepared else {
            self.notify_err("请先选择并校验更新包");
            return;
        };
        // 更新过程中这些后台任务必须先停：不然文件占用会导致回退。
        if self.batch_open.load(std::sync::atomic::Ordering::Relaxed)
            || self
                .decrypt_active
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            self.notify_err("请先等待补全 / 解密任务完成");
            *self.update_prepared.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepared);
            return;
        }
        self.ui.set_update_ready(false);
        self.ui.set_update_status("正在备份资料并替换程序文件…".into());
        let weak = self.ui.as_weak();
        let progress = move |phase: &str, done: usize, total: usize, text: &str| {
            let line = format!("{phase} · {done}/{total} · {text}").into();
            let _ = weak.upgrade_in_event_loop(move |ui: AppWindow| {
                ui.set_update_progress(line);
            });
        };
        match local_update::install(&prepared, &progress) {
            Ok(backup) => {
                self.ui
                    .set_update_progress(format!("资料已备份到 {}", backup.display()).into());
                self.ui.set_update_status("更新完成，正在打开新版…".into());
                match local_update::portable_target() {
                    Ok(target) => {
                        local_update::restart(&target, true);
                        // P0 修复：不再 std::process::exit(0)——那会绕过 ui.run()
                        // 之后的清理（音频/视频引擎关闭、续播进度保存）。
                        // 走 quit_event_loop 正常收尾：旧进程退出时才释放单实例锁，
                        // 新版（--sonora-updated）会轮询等锁，时序冲突消除。
                        let _ = slint::quit_event_loop();
                    }
                    Err(_) => self
                        .ui
                        .set_update_status(format!(
                            "更新完成，请手动重新打开 {}",
                            local_update::exe_file_name()
                        )
                        .into()),
                }
            }
            Err(error) => {
                self.ui.set_update_progress("".into());
                self.ui
                    .set_update_status(format!("更新失败：{error}").into());
                self.ui.set_update_ready(true);
                *self.update_prepared.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepared);
            }
        }
    }

    /// 导出资料包：把 data 打成 zip（三个开关：核心 / 场景壁纸 / 解密副本）。
    fn export_data_bundle(self: &Arc<Self>) {
        if self
            .bundle_active
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            self.notify("资料包任务进行中");
            return;
        }
        let data_dir = self.data_dir.clone();
        let scenes = self.ui.get_bundle_scenes();
        let decrypted = self.ui.get_bundle_decrypted();
        let cancel = self.bundle_cancel.clone();
        let active = self.bundle_active.clone();
        let status = self.bundle_status.clone();
        let done = self.bundle_done.clone();
        let db_for_bundle = self.db.clone();
        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        self.ui.set_bundle_running(true);
        self.ui.set_bundle_status("选择保存位置…".into());
        std::thread::spawn(move || {
            let mut temporary_output: Option<std::path::PathBuf> = None;
            let result = (|| -> Result<String, String> {
                let target = dialog_dirs::dialog(&db_for_bundle, dialog_dirs::EXPORT_FILE)
                    .set_title("导出资料包")
                    .set_file_name("sonora-data.zip")
                    .add_filter("Sonora 资料包", &["zip"])
                    .save_file();
                let Some(target) = target else {
                    return Err("已取消".into());
                };
                let rows = update_zip::collect_bundle_files(
                    &data_dir,
                    scenes,
                    decrypted,
                    &cancel,
                    &|_, _, text| {
                        if let Ok(mut slot) = status.lock() {
                            *slot = text.to_string();
                        }
                    },
                )?;
                // P0 修复：包内路径带 `data/` 前缀 + 附 manifest.json（与 Tauri
                // 端资料包同一布局）。以前导出的包没有清单也没有前缀，自己都
                // 恢复不了。
                let total = rows.len();
                let temp_target = target.with_file_name(format!(
                    ".sonora-export-{}.partial",
                    sonora_core::util::new_id()
                ));
                temporary_output = Some(temp_target.clone());
                let mut writer =
                    update_zip::ZipWriter::new(&temp_target).map_err(|e| e.to_string())?;
                let mut manifest_files = Vec::with_capacity(total);
                let mut total_bytes = 0u64;
                for (index, rel) in rows.iter().enumerate() {
                    if let Ok(mut slot) = status.lock() {
                        *slot = format!("正在打包 {}/{} · {rel}", index + 1, total);
                    }
                    let source = data_dir.join(rel);
                    writer
                        .add_file(&format!("data/{rel}"), &source, &|| {
                            cancel.load(std::sync::atomic::Ordering::Relaxed)
                        })
                        .map_err(|e| e.to_string())?;
                    let bytes = std::fs::metadata(&source).map(|m| m.len()).unwrap_or(0);
                    total_bytes += bytes;
                    manifest_files.push(update_zip::BundleManifestFile {
                        path: format!("data/{rel}"),
                        bytes,
                        sha256: crate::local_update::hash(&source)?,
                        method: "deflate".into(),
                    });
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let manifest = update_zip::BundleManifest {
                    schema: update_zip::BUNDLE_SCHEMA,
                    product: update_zip::BUNDLE_PRODUCT.into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    created: bundle_created_string(now),
                    created_unix: now,
                    total_bytes,
                    included: update_zip::BundleIncluded { scenes, decrypted },
                    excluded: vec![],
                    transient: vec![],
                    source: update_zip::BundleSource {
                        data_dir: data_dir.to_string_lossy().to_string(),
                    },
                    files: manifest_files,
                    sha256: String::new(),
                };
                let manifest = update_zip::BundleManifest {
                    sha256: update_zip::bundle_manifest_digest(&manifest),
                    ..manifest
                };
                // manifest.json 先落临时文件再入包（ZipWriter 只吃文件）。
                let manifest_tmp = std::env::temp_dir().join(format!(
                    "sonora-manifest-{}.json",
                    sonora_core::util::new_id()
                ));
                std::fs::write(
                    &manifest_tmp,
                    serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
                writer
                    .add_file("manifest.json", &manifest_tmp, &|| {
                        cancel.load(std::sync::atomic::Ordering::Relaxed)
                    })
                    .map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(&manifest_tmp);
                writer.finish().map_err(|e| e.to_string())?;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&temp_target)
                    .and_then(|file| file.sync_all())
                    .map_err(|e| e.to_string())?;
                let previous = update_zip::commit_file_preserving_previous(&temp_target, &target)
                    .map_err(|e| e.to_string())?;
                let previous_note = previous
                    .map(|path| format!("；旧资料包保留在 {}", path.display()))
                    .unwrap_or_default();
                Ok(format!(
                    "已导出 {total} 个文件（含清单）到 {}{}",
                    target.display(),
                    previous_note
                ))
            })();
            if let Some(path) = temporary_output {
                let _ = std::fs::remove_file(path);
            }
            *done.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            active.store(false, std::sync::atomic::Ordering::Relaxed);
        });
    }

    /// 从资料包恢复：解压覆盖 data，完成后提示退出重启。
    fn restore_data_bundle(self: &Arc<Self>) {
        if self
            .bundle_active
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            self.notify("资料包任务进行中");
            return;
        }
        let data_dir = self.data_dir.clone();
        let cancel = self.bundle_cancel.clone();
        let active = self.bundle_active.clone();
        let status = self.bundle_status.clone();
        let done = self.bundle_done.clone();
        let db_for_bundle = self.db.clone();
        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        self.ui.set_bundle_running(true);
        self.ui.set_bundle_status("选择资料包…".into());
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                let archive = dialog_dirs::dialog(&db_for_bundle, dialog_dirs::LYRICS_IMPORT)
                    .set_title("从资料包恢复")
                    .add_filter("Sonora 资料包", &["zip"])
                    .pick_file();
                let Some(archive) = archive else {
                    return Err("已取消".into());
                };
                let stage = update_zip::extract_data_bundle(
                    &archive,
                    &data_dir,
                    &cancel,
                    &|index, total, rel| {
                        if let Ok(mut slot) = status.lock() {
                            *slot = format!("正在校验 {index}/{total} · {rel}");
                        }
                    },
                )?;
                Ok(format!(
                    "已校验并暂存 {} 个文件，将在下次启动声屿时自动应用（当前资料不受影响）。",
                    stage.files
                ))
            })();
            *done.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
            active.store(false, std::sync::atomic::Ordering::Relaxed);
        });
    }

    /// tick：收资料包进度与结果。
    fn tick_bundle(&self) {
        let running = self
            .bundle_active
            .load(std::sync::atomic::Ordering::Relaxed);
        if self.ui.get_bundle_running() != running {
            self.ui.set_bundle_running(running);
        }
        if running {
            let text = self
                .bundle_status
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !text.is_empty() {
                self.ui.set_bundle_status(text.into());
            }
            return;
        }
        let done = self
            .bundle_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(result) = done {
            match result {
                Ok(text) => {
                    self.ui.set_bundle_status(text.clone().into());
                    self.notify(&text);
                }
                Err(error) => {
                    self.ui.set_bundle_status(format!("失败：{error}").into());
                    if error != "已取消" {
                        self.notify_err(&error);
                    }
                }
            }
        }
    }

    /// S223：清理缓存弹窗——列出各项体积与可清理量，勾选 + 勾上确认框后才执行。
    /// 报告与清理实现在 sonora_core::cache，与 Tauri 壳同一口径。
    fn open_cache_dialog(&self) {
        let settings = Settings::load(&self.db);
        let report =
            sonora_core::cache::build_report(&self.data_dir, &self.data_dir.join("covers"), &self.db, &settings);
        let rows: Vec<CacheCleanRow> = report
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| CacheCleanRow {
                index: index as i32,
                id: item.id.clone().into(),
                label: item.label.clone().into(),
                note: item.note.clone().into(),
                size_text: format!("{} 个 · {}", item.files, human_size(item.bytes)).into(),
                removable_text: if item.removable_files == 0 {
                    "没有可清理的旧文件".into()
                } else {
                    format!(
                        "可清理 {} 个 · {}",
                        item.removable_files,
                        human_size(item.removable_bytes)
                    )
                    .into()
                },
                sensitive: item.sensitive,
                empty: item.removable_files == 0,
                checked: item.default_checked && item.removable_files > 0,
            })
            .collect();
        let picked = rows.iter().filter(|r| r.checked).count();
        self.ui.set_cache_items(ModelRc::new(VecModel::from(rows)));
        self.ui.set_cache_trash_note(report.trash_note.into());
        self.ui.set_cache_ack(false);
        self.ui.set_cache_can_clean(picked > 0);
        self.ui.set_cache_clean_label(if picked > 0 {
            format!("清理 {} 项", picked).into()
        } else {
            "清理选中项".into()
        });
        self.ui.set_cache_open(true);
    }

    fn cache_set_checked(&self, index: i32, on: bool) {
        let model = self.ui.get_cache_items();
        let Some(vec) = model.as_any().downcast_ref::<VecModel<CacheCleanRow>>() else {
            return;
        };
        let mut picked = 0usize;
        for row in vec.iter() {
            let checked = if row.index == index { on } else { row.checked };
            if checked {
                picked += 1;
            }
        }
        if let Some(row) = vec.iter().find(|row| row.index == index) {
            let i = index as usize;
            vec.set_row_data(i, CacheCleanRow { checked: on, ..row });
        }
        self.ui.set_cache_can_clean(picked > 0);
        self.ui.set_cache_clean_label(if picked > 0 {
            format!("清理 {} 项", picked).into()
        } else {
            "清理选中项".into()
        });
    }

    fn cache_confirm_clean(&self) {
        let model = self.ui.get_cache_items();
        let Some(vec) = model.as_any().downcast_ref::<VecModel<CacheCleanRow>>() else {
            return;
        };
        let ids: Vec<String> = vec
            .iter()
            .filter(|row| row.checked)
            .map(|row| row.id.to_string())
            .filter(|id| !id.is_empty())
            .collect();
        if ids.is_empty() {
            return;
        }
        let settings = Settings::load(&self.db);
        let result = sonora_core::cache::clean_items(
            &self.data_dir,
            &self.data_dir.join("covers"),
            &self.db,
            &settings,
            &ids,
            self.video_is_active(),
        );
        self.ui.set_cache_open(false);
        if result.files > 0 {
            self.notify(&format!(
                "已清理 {} 个文件 · {}（已移入回收站）",
                result.files,
                human_size(result.bytes)
            ));
        } else if result.failed == 0 {
            self.notify("没有需要清理的文件");
        }
        for item in &result.items {
            if let Some(error) = &item.error {
                self.notify_err(&format!("{}未清理：{}", item.label, error));
            }
        }
        self.reload_library();
    }

    /// 清理视频兼容缓存（video-covers）。
    fn clean_video_cache(&self) {
        let dir = self.data_dir.join("video-covers");
        let freed = dir_size(&dir);
        if sonora_core::util::discard(&self.data_dir, &dir).is_ok() {
            std::fs::create_dir_all(&dir).ok();
        }
        self.mv_dirty
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.notify(&format!("已清理视频缓存 {}", human_size(freed)));
    }

    // ---------- 失效检查与修复页（view 11） ----------
    /// 歌单内上移 / 下移右键曲目（原版 playlist move）。
    fn move_menu_track(&self, delta: isize) {
        let Some((id, _)) = self
            .menu_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let Some(pl_id) = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let Some(mut playlist) = self.db.playlist(&pl_id).ok().flatten() else {
            return;
        };
        if playlist.is_smart {
            return;
        }
        let Some(index) = playlist.track_ids.iter().position(|t| *t == id) else {
            return;
        };
        let target = index as isize + delta;
        if target < 0 || target as usize >= playlist.track_ids.len() {
            return;
        }
        playlist.track_ids.swap(index, target as usize);
        if let Err(error) = self.db.upsert_playlist(&playlist) {
            self.notify(&format!("移动失败：{error}"));
            return;
        }
        // S127：原地刷新行模型，滚动位置保留（不再整页重开跳回顶部）
        self.refresh_playlist_page();
    }

    /// 重新检查：列出失效曲目（不落盘、不改库）。
    fn repair_recheck(&self) {        match sonora_core::library::repair::missing(&self.db) {
            Ok(rows) => {
                let missing = rows.len();
                *self.repair_rows.lock().unwrap_or_else(|e| e.into_inner()) = rows;
                self.repair_checked
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                self.ui.set_repair_scanned(0);
                self.ui.set_repair_missing(missing as i32);
                self.ui.set_repair_matched(0);
                self.ui.set_repair_failed(0);
                self.ui.set_repair_selected(0);
                self.ui.set_repair_progress(
                    (if missing == 0 {
                        "没有失效曲目".to_string()
                    } else {
                        format!("发现 {missing} 首失效曲目")
                    })
                    .into(),
                );
                self.sync_repair_rows();
            }
            Err(error) => self.notify(&format!("检查失败：{error}")),
        }
    }

    /// 把 repair_rows + 勾选集合同步成页面模型。
    fn sync_repair_rows(&self) {
        let checked = self
            .repair_checked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let rows: Vec<RepairRowItem> = self
            .repair_rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|row| RepairRowItem {
                id: row.id.clone().into(),
                title: row.title.clone().into(),
                original_path: display_path(&row.original_path).into(),
                new_path: row.new_path.clone().unwrap_or_default().into(),
                status: match row.status.as_str() {
                    "repaired" => 1,
                    "failed" => 2,
                    _ => 0,
                },
                reason: row.reason.clone().unwrap_or_default().into(),
                selected: checked.contains(&row.id),
            })
            .collect();
        let selected = rows.iter().filter(|r| r.selected).count();
        self.ui.set_repair_selected(selected as i32);
        self.ui.set_repair_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn repair_toggle_row(&self, id: &str) {
        let mut checked = self.repair_checked.lock().unwrap_or_else(|e| e.into_inner());
        if !checked.remove(id) {
            checked.insert(id.to_string());
        }
        drop(checked);
        self.sync_repair_rows();
    }

    fn repair_select_all(&self) {
        let ids: Vec<String> = self
            .repair_rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|r| r.status == "missing")
            .map(|r| r.id.clone())
            .collect();
        {
            let mut checked = self.repair_checked.lock().unwrap_or_else(|e| e.into_inner());
            if ids.iter().all(|id| checked.contains(id)) {
                for id in &ids {
                    checked.remove(id);
                }
            } else {
                checked.extend(ids);
            }
        }
        self.sync_repair_rows();
    }

    /// 批量修复：后台线程跑 repair_selected（阻塞），进度写回 repair_status 由 tick 呈现。
    /// 勾选了行就只修勾选的曲目（P1 修复：以前勾选范围根本没传给后台）；
    /// 一行都没勾 = 修全部失效曲目（保持旧行为）。
    fn repair_run(self: &Arc<Self>, dir: std::path::PathBuf) {
        if self
            .repair_active
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            self.notify("修复任务进行中");
            return;
        }
        self.repair_cancel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let checked: Vec<String> = {
            self.repair_checked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned()
                .collect()
        };
        let ids: Option<Vec<String>> = if checked.is_empty() { None } else { Some(checked) };
        let db = self.db.clone();
        let covers = self.data_dir.join("covers");
        let status = self.repair_status.clone();
        let cancel = self.repair_cancel.clone();
        let active = self.repair_active.clone();
        let result_slot = self.repair_result.clone();
        let reload = self.reload_flag.clone();
        let toasts = self.toasts.clone();
        std::thread::spawn(move || {
            let on_progress = |done: usize, total: usize, name: &str| {
                if let Ok(mut slot) = status.lock() {
                    *slot = format!("正在扫描 {done}/{total} · {name}");
                }
            };
            // P1 修复：修复过程整体出错（如目录不可读）不再被 result.ok() 吞掉。
            match sonora_core::library::repair::repair_selected(
                &db,
                &dir,
                &covers,
                ids.as_deref(),
                &on_progress,
                &cancel,
            ) {
                Ok(report) => {
                    *result_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
                }
                Err(error) => {
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("error", &format!("批量修复失败：{error}"));
                }
            }
            status
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            active.store(false, std::sync::atomic::Ordering::Relaxed);
            reload.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        // 先清空上一轮的行，结果由 tick 收。
        *self.repair_rows.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
        self.notify("开始扫描并修复…");
    }

    /// 单行定位：对该曲目单独走定位流程（弹窗选择单文件 / 文件夹）。
    fn repair_relocate_one(self: &Arc<Self>, id: &str) {
        self.open_relocate_popup_for(id);
    }

    /// 跑一次整理：`execute=false` 只出报告；`true` 合并记录并把败者移入回收站。
    /// 目录取设置里监控的音乐文件夹；后台线程跑，进度写 tidy_progress。
    fn tidy_run(self: &Arc<Self>, execute: bool) {
        if self
            .tidy_active
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            self.notify("整理任务进行中");
            return;
        }
        let dirs: Vec<PathBuf> = Settings::load(&self.db)
            .music_folders
            .iter()
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .collect();
        if dirs.is_empty() {
            self.tidy_active
                .store(false, std::sync::atomic::Ordering::Relaxed);
            self.notify("先在设置 → 音乐库里添加音乐文件夹");
            return;
        }
        self.tidy_cancel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.ui.set_repair_tidy_running(true);
        self.ui.set_repair_tidy_stage(0);
        self.ui
            .set_repair_tidy_rows(ModelRc::new(VecModel::from(Vec::new())));
        self.ui.set_repair_tidy_summary(
            (if execute {
                "正在合并并清理（败者文件进回收站）…"
            } else {
                "正在扫描并生成整理报告…"
            })
            .into(),
        );

        let db = self.db.clone();
        let data_dir = self.data_dir.clone();
        let covers = self.data_dir.join("covers");
        let progress = self.tidy_progress.clone();
        let cancel = self.tidy_cancel.clone();
        let active = self.tidy_active.clone();
        let report_slot = self.tidy_report.clone();
        let reload = self.reload_flag.clone();
        std::thread::spawn(move || {
            let on_progress = |done: usize, total: usize, name: &str| {
                if let Ok(mut slot) = progress.lock() {
                    *slot = format!("{done}/{total} · {name}");
                }
            };
            let result = sonora_core::library::tidy::tidy(
                &db,
                &dirs,
                &data_dir,
                &covers,
                execute,
                &on_progress,
                &cancel,
            );
            if let Ok(report) = &result {
                // 报告一律落盘（data/tidy-reports），执行结果也留档
                let _ = sonora_core::library::tidy::save_report(&data_dir, report);
            }
            *report_slot.lock().unwrap_or_else(|e| e.into_inner()) = result.ok();
            progress.lock().unwrap_or_else(|e| e.into_inner()).clear();
            active.store(false, std::sync::atomic::Ordering::Relaxed);
            if execute {
                reload.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
    }

    /// 整理结果 → 页面模型（报告行 + 摘要 + 阶段）。
    fn sync_tidy_report(&self) {
        let report = self
            .tidy_report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(report) = report else { return };
        let kind_label = |kind: &str| -> String {
            match kind {
            "merge" => "完全重复",
            "quality" => "同曲不同音质",
            "source" => "已解密源",
            "dangling" => "失效记录",
            other => other,
            }
            .to_string()
        };
        let status_label = |status: &str| -> String {
            match status {
            "pending" => "仅报告",
            "merged" => "已合并",
            "recycled" => "已回收",
            "failed" => "失败",
            "skipped" => "跳过",
            "reported" => "已报告",
            other => other,
            }
            .to_string()
        };
        let rows: Vec<TidyRowItem> = report
            .rows
            .iter()
            .map(|row| TidyRowItem {
                kind: kind_label(&row.kind).into(),
                title: row.title.clone().into(),
                keep_path: display_path(&row.winner_path).into(),
                drop_path: if row.loser_path.is_empty() {
                    row.winner_quality.clone().into()
                } else {
                    display_path(&row.loser_path).into()
                },
                quality: row.loser_quality.clone().into(),
                status: status_label(&row.status).into(),
                reason: row.reason.clone().unwrap_or_default().into(),
            })
            .collect();
        let executed = report.recycled_files > 0
            || report.recycled_sources > 0
            || report
                .rows
                .iter()
                .any(|r| r.status == "merged" || r.status == "recycled");
        let summary = if report.cancelled {
            format!(
                "已取消：扫描 {} 个文件，已处理 {} 组",
                report.scanned, report.groups
            )
        } else {
            format!(
                "扫描 {} 个文件 · 同曲组 {} · 合并记录 {} · 回收文件 {} · 解密源 {} · 失败 {}",
                report.scanned,
                report.groups,
                report.merged_records,
                report.recycled_files,
                report.recycled_sources,
                report.failed
            )
        };
        self.ui.set_repair_tidy_summary(summary.into());
        self.ui.set_repair_tidy_stage(if executed {
            2
        } else if rows.is_empty() {
            0
        } else {
            1
        });
        self.ui.set_repair_tidy_status(
            (if report.cancelled {
                "整理已取消"
            } else if executed {
                "整理完成，败者文件已进回收站"
            } else if rows.is_empty() {
                "没有需要整理的曲目"
            } else {
                "报告已生成，确认后点「执行合并与清理」"
            })
            .into(),
        );
        self.ui
            .set_repair_tidy_rows(ModelRc::new(VecModel::from(rows)));
    }

    /// tick 里：收 tidy 进度与结果。
    fn tick_tidy(&self) {
        let running = self
            .tidy_active
            .load(std::sync::atomic::Ordering::Relaxed);
        if self.ui.get_repair_tidy_running() != running {
            self.ui.set_repair_tidy_running(running);
            if !running {
                self.sync_tidy_report();
            }
        }
        if running {
            let text = self
                .tidy_progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !text.is_empty() {
                self.ui
                    .set_repair_tidy_status(format!("整理中 · {text}").into());
            }
        }
    }

    /// tick 里收 repair 结果并刷模型。
    fn tick_repair(&self) {
        let result = self
            .repair_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(report) = result {
            *self.repair_rows.lock().unwrap_or_else(|e| e.into_inner()) = report.rows.clone();
            self.ui.set_repair_scanned(report.scanned as i32);
            self.ui.set_repair_missing(report.missing as i32);
            self.ui.set_repair_matched(report.matched as i32);
            self.ui.set_repair_failed(report.failed as i32);
            self.ui.set_repair_progress(
                (if report.cancelled {
                    format!("已取消：修复 {} 首", report.matched)
                } else {
                    format!(
                        "扫描 {} · 原失效 {} · 已修复 {} · 未匹配 {}",
                        report.scanned, report.missing, report.matched, report.failed
                    )
                })
                .into(),
            );
            self.repair_checked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            self.sync_repair_rows();
        }
        // 进度文本
        let status = self
            .repair_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !status.is_empty() {
            self.ui.set_repair_progress(status.into());
        }
    }

    /// 原版 ui.js fmtTime：m:ss / h:mm:ss（导出文本与歌单分享图共用口径）。
    fn fmt_time_export(ms: u64) -> String {
        if ms == 0 {
            return "0:00".into();
        }
        let total = ms / 1000;
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m}:{s:02}")
        }
    }

    /// 导出文本正文：逐字对齐原版 `playlist-export.js textOf`（LF 换行、末尾无换行）。
    fn playlist_text_of(name: &str, tracks: &[&Track]) -> String {
        let total: u64 = tracks.iter().map(|t| t.duration_ms).sum();
        let mut lines = vec![
            format!("歌单：{name}"),
            format!("歌曲：{} 首 · {}", tracks.len(), Self::fmt_time_export(total)),
            String::new(),
        ];
        for (i, track) in tracks.iter().enumerate() {
            let title = if track.title.is_empty() { "未知歌曲" } else { track.title.as_str() };
            let artist = if track.artist.is_empty() { "未知歌手" } else { track.artist.as_str() };
            let album = if track.album.is_empty() {
                String::new()
            } else {
                format!(" · {}", track.album)
            };
            lines.push(format!("{:02}. {title} — {artist}{album}", i + 1));
        }
        lines.push(String::new());
        lines.push("由 SONORA 声屿 生成".into());
        lines.join("\n")
    }

    /// 歌单导出：打开原版同款导出弹窗（图片预览 + 水印开关 + 导出文本 / 导出图片）。
    /// 不再直接往 data/exports 里写 txt+m3u8 并自动打开文件夹（S032–S034）。
    fn export_playlist(&self, id: &str) {
        self.open_share_playlist(id);
    }

    /// 专辑/歌手分组生成集合行，并把 id→(标题, 副标题, 曲目顺序, 封面) 存起来供详情页取用。
    /// 专辑页签 = AlbumTile 网格（无封面走字形卡，monogram 与原版 albumInitials 同口径）；
    /// 歌手页签 = ArtistEntry 行 + 字母分段头 + 右侧字母索引（RailLetter.offset/end 为内容 px）。
    /// prefix 用于过滤视图隔离 map 键（主曲库 ""、收藏 "fav"、最近 "recent"）。
    #[allow(clippy::type_complexity)]
    fn build_library_models(
        &self,
        tracks: &[Track],
        prefix: &str,
        map: &mut std::collections::HashMap<
            String,
            (String, String, Vec<String>, slint::Image, String),
        >,
    ) -> (
        Vec<AlbumTile>,
        Vec<ArtistEntry>,
        Vec<RailLetter>,
        f64,
        i32,
        i32,
    ) {
        let mut albums = library::group_albums(tracks);
        albums.sort_by(|a, b| library::pinyin_cmp(&a.album, &b.album));
        // 专辑内曲序按 (碟号, 轨号) 排（原版 td 曲序），缺字段的排到末尾再按标题。
        let order_of: std::collections::HashMap<&str, (i64, i64, String)> = tracks
            .iter()
            .map(|t| {
                (
                    t.id.as_str(),
                    (
                        t.disc_no.unwrap_or(999),
                        t.track_no.unwrap_or(999),
                        t.title.to_lowercase(),
                    ),
                )
            })
            .collect();
        for group in &mut albums {
            group.track_ids.sort_by(|a, b| {
                let ka = order_of.get(a.as_str());
                let kb = order_of.get(b.as_str());
                match (ka, kb) {
                    (Some(ka), Some(kb)) => ka.cmp(kb),
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, None) => a.cmp(b),
                }
            });
        }
        let mut artists = library::group_artists(tracks);
        // 原版：先按字母段序（含末尾 #）分组，再按 zh-CN 排序器排组内——字母段必须连续，
        // 否则右侧字母栏的 offset/end 会与左侧实际分段错位（#005 高亮错位 / 点击不到 A–D）。
        artists.sort_by(|a, b| library::artist_sort_cmp(&a.artist, &b.artist));

        let album_rows: Vec<AlbumTile> = albums
            .iter()
            .enumerate()
            .map(|(index, group)| {
                let id = format!("{prefix}album:{index}");
                let subtitle = if group.artist.is_empty() {
                    format!("{} 首", group.track_ids.len())
                } else {
                    format!("{} · {} 首", group.artist, group.track_ids.len())
                };
                // 专辑网格卡片约 160px / 详情头图最大 210px：按显示尺寸预缩放（212 档含 DPI ≥ 2 的余量）。
                let cover = self.cover_display_for(
                    group
                        .cover_path
                        .as_deref()
                        .filter(|path| std::path::Path::new(path).is_file()),
                    212,
                );
                // 详情页要显示歌手名（S178）：优先专辑艺术家，缺省回退首曲歌手
                let artist_name = if !group.artist.trim().is_empty() {
                    group.artist.clone()
                } else {
                    group
                        .track_ids
                        .iter()
                        .find_map(|tid| tracks.iter().find(|t| &t.id == tid))
                        .map(|t| t.artist.clone())
                        .unwrap_or_default()
                };
                map.insert(
                    id.clone(),
                    (
                        group.album.clone(),
                        subtitle.clone(),
                        group.track_ids.clone(),
                        cover.clone(),
                        artist_name,
                    ),
                );
                AlbumTile {
                    id: id.into(),
                    name: group.album.clone().into(),
                    meta: subtitle.into(),
                    monogram: library::album_initials(&group.album).into(),
                    cover,
                    selected: 0,
                }
            })
            .collect();

        // 行高常量须与 artist-list.slint 里的 head-h/row-h 一致：
        // 字母头 30 内容 + 8 间隔 = 38；歌手行 78 行体 + 8 间隔 = 86。
        const HEAD_H: f64 = 38.0;
        const ROW_H: f64 = 86.0;
        let letter_strs: Vec<String> = "ABCDEFGHJKLMNOPQRSTWXYZ#"
            .chars()
            .map(|c| c.to_string())
            .collect();
        let mut rail: Vec<RailLetter> = letter_strs
            .iter()
            .map(|letter| RailLetter {
                letter: letter.clone().into(),
                available: false,
                offset: 0.0,
                end: 0.0,
            })
            .collect();
        let mut artist_entries: Vec<ArtistEntry> = Vec::new();
        let mut y = 0.0f64;
        let mut last_letter = String::new();
        for group in &artists {
            let letter = library::artist_initial(&group.artist).to_string();
            if letter != last_letter {
                artist_entries.push(ArtistEntry {
                    is_head: true,
                    letter: letter.clone().into(),
                    id: "".into(),
                    name: "".into(),
                    meta: "".into(),
                    separator: false,
                    cover: slint::Image::default(),
                    selected: 0,
                    top: y as f32,
                });
                if let Some(r) = rail.iter_mut().find(|r| r.letter.as_str() == letter) {
                    r.available = true;
                    r.offset = y as f32;
                }
                y += HEAD_H;
                last_letter = letter;
            }
            // id 含字母头计数也能保证唯一（字母头不入 map）
            let id = format!("{prefix}artist:{}", artist_entries.len());
            let subtitle = format!("{} 首", group.track_count);
            // 列表头像 54px；详情页头图最大 210px：分开预缩放，详情大图不能拿 54 档拉伸（会糊）。
            let cover_src = group
                .cover_path
                .as_deref()
                .filter(|path| std::path::Path::new(path).is_file());
            let cover = self.cover_display_for(cover_src, 54);
            let hero_cover = self.cover_display_for(cover_src, 212);
            artist_entries.push(ArtistEntry {
                is_head: false,
                letter: "".into(),
                id: id.clone().into(),
                name: group.artist.clone().into(),
                meta: subtitle.clone().into(),
                separator: false,
                cover: cover.clone(),
                selected: 0,
                top: y as f32,
            });
            y += ROW_H;
            map.insert(
                id,
                (
                    group.artist.clone(),
                    subtitle,
                    group.track_ids.clone(),
                    hero_cover,
                    group.artist.clone(),
                ),
            );
        }
        // 组间分隔线：只有「下一位还是歌手」的条目画（字母头之后、分段末位不画）
        for i in 0..artist_entries.len().saturating_sub(1) {
            if !artist_entries[i].is_head && !artist_entries[i + 1].is_head {
                artist_entries[i].separator = true;
            }
        }
        let content_h = y;
        // 分段 end = 下一个有内容的字母的 offset；最后一个字母到内容末尾
        let mut last_end = content_h;
        for r in rail.iter_mut().rev() {
            if r.available {
                r.end = last_end as f32;
                last_end = r.offset as f64;
            }
        }
        let album_count = album_rows.len() as i32;
        let artist_count = artists.len() as i32;
        (album_rows, artist_entries, rail, content_h, album_count, artist_count)
    }

    /// 按给定 id 顺序生成行；找不到的 id 直接跳过。
    fn rows_of(&self, ids: &[String], playing: Option<&str>) -> Vec<TrackRow> {
        let snapshot = self.tracks();
        let by_id: HashMap<&str, &Track> = snapshot
            .iter()
            .map(|track| (track.id.as_str(), track))
            .collect();
        let stats = self.stats();
        ids.iter()
            .filter_map(|id| by_id.get(id.as_str()).map(|track| (*track, id)))
            .enumerate()
            .map(|(index, (track, id))| {
                let mut row = self.build_row(
                    track,
                    &stats,
                    &std::collections::HashSet::new(),
                    index,
                    playing,
                );
                // 歌单里可能有已并入的重复条目：行 id 用调用方给的 id
                row.id = id.clone().into();
                row
            })
            .collect()
    }

    /// 同 rows_of，但行封面取 320 档（歌单详情 44px 行封面 + Hero 场景用）。
    fn rows_of_hd(&self, ids: &[String], playing: Option<&str>) -> Vec<TrackRow> {
        let snapshot = self.tracks();
        let by_id: HashMap<&str, &Track> = snapshot
            .iter()
            .map(|track| (track.id.as_str(), track))
            .collect();
        let stats = self.stats();
        ids.iter()
            .filter_map(|id| by_id.get(id.as_str()).map(|track| (*track, id)))
            .enumerate()
            .map(|(index, (track, id))| {
                let mut row = self.build_row_tier(
                    track,
                    &stats,
                    &std::collections::HashSet::new(),
                    index,
                    playing,
                    44,
                );
                row.id = id.clone().into();
                row
            })
            .collect()
    }

    /// 当前所在位置 → 返回历史元素（S053/S054）：优先歌单详情，其次专辑/歌手详情。
    fn location_now(&self) -> EntityReturn {
        let view = self.ui.get_current_view();
        if view == 9 {
            if let Some(id) = self
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                // 连带记住歌单内搜索词与排序，返回时恢复原样（原版 DOM 保留）
                return EntityReturn::Playlist {
                    id,
                    query: self
                        .playlist_query
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone(),
                    sort: self
                        .playlist_sort
                        .load(std::sync::atomic::Ordering::Relaxed),
                };
            }
            if let Some(id) = self
                .current_collection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return EntityReturn::Collection {
                    id,
                    tab: self.ui.get_collection_artist_tab(),
                };
            }
        }
        EntityReturn::View(view)
    }

    fn open_collection(&self, id: &str) {
        self.open_collection_from(id, true, None);
    }

    /// 打开专辑 / 歌手详情。`remember`：是否把来源页压入返回历史（返回重进上一页时
    /// 传 false，避免越点返回历史越多——S053）；`restore_tab`：从历史恢复的歌手页签。
    fn open_collection_from(&self, id: &str, remember: bool, restore_tab: Option<i32>) {
        let entry = {
            let map = self.collections.lock().unwrap_or_else(|e| e.into_inner());
            map.get(id).cloned()
        };
        let Some((title, _subtitle, ids, cover, artist)) = entry else {
            return;
        };
        // 已经停在这张专辑/歌手页：不重复入栈、不重刷（点同页歌手链接不再叠历史）。
        let same = self.ui.get_current_view() == 9
            && self
                .current_collection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                == Some(id);
        if same {
            return;
        }
        if remember {
            let previous = self.location_now();
            self.entity_history
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(previous);
        }
        self.current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        *self
            .current_collection
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
        let rows = self.rows_of(&ids, self.playing_id().as_deref());
        // id 形如 album:3 / fav-album:0 / qrecent-artist:1：带 "artist:" 的是歌手页
        self.ui
            .set_collection_kind(if id.contains("artist:") { 2 } else { 1 });
        // 集合身份 key：Slint 侧靠它的变化在 view 停留 9 时重放整页转场
        self.ui.set_collection_key(id.into());
        self.ui.set_collection_cover(cover);
        self.ui.set_collection_title(title.clone().into());
        self.ui.set_collection_artist(artist.into());
        self.ui.set_cover_gallery_open(false);
        self.ui.set_cover_gallery_view(0);
        // 原版 entity 元信息行：「N 首歌曲 · 总时长」
        self.ui.set_collection_subtitle(
            format!("{} 首歌曲 · {}", ids.len(), fmt_ms(self.duration_of(&ids))).into(),
        );
        self.ui
            .set_collection_display_rows(ModelRc::new(VecModel::from(rows.clone())));
        self.ui
            .set_collection_rows(ModelRc::new(VecModel::from(rows)));
        // 歌手页：默认「歌曲」页签（从返回历史进来时恢复原来的页签）；专辑页：生成封面画廊
        let is_artist = id.contains("artist:");
        self.ui.set_collection_artist_tab(
            restore_tab
                .filter(|tab| (0..=2).contains(tab))
                .unwrap_or(0),
        );
        self.ui.set_collection_artist_albums(ModelRc::new(VecModel::from(Vec::new())));
        self.ui.set_collection_gallery(ModelRc::new(VecModel::from(Vec::new())));
        self.ui.set_collection_gallery_index(0);
        self.ui.set_collection_hero_collapsed(false);
        if is_artist {
            self.load_artist_side(&title, &ids);
        } else {
            self.load_album_gallery(&ids);
        }
        self.ui.set_current_view(9);
    }

    /// 专辑 / 歌手详情页「返回上一页」（原版 collections.js goBack）：
    /// 逐级弹出历史——上一个详情页就带着原页签重进（不入栈），
    /// 否则回到来源页面（歌单详情 / 音乐库 / 排行 / 喜欢 / 最近…），空栈兜底音乐库。
    fn collection_back(self: &Arc<Self>) {
        let previous = self
            .entity_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop();
        match previous {
            Some(EntityReturn::Collection { id, tab }) => {
                self.open_collection_from(&id, false, Some(tab));
            }
            Some(EntityReturn::Playlist { id, query, sort }) => {
                // 先正常打开歌单，再把来源页当时的搜索词/排序写回并重算可见行
                self.open_playlist(&id);
                *self
                    .playlist_query
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = query.clone();
                self.playlist_sort
                    .store(sort, std::sync::atomic::Ordering::Relaxed);
                self.ui.set_collection_query(query.into());
                self.ui.set_playlist_sort(sort);
                self.refresh_playlist_view();
            }
            Some(EntityReturn::View(view)) => self.navigate_view(view),
            None => self.navigate_view(0),
        }
    }

    /// 歌手页的「专辑」作品集与「详情」简介。
    fn load_artist_side(&self, name: &str, ids: &[String]) {
        // 作品集：按专辑名分组（保持曲目顺序）
        let snapshot = self.tracks();
        let mut seen = std::collections::HashSet::new();
        let mut albums: Vec<ArtistAlbum> = Vec::new();
        for id in ids {
            let Some(track) = snapshot.iter().find(|t| &t.id == id) else {
                continue;
            };
            if track.album.trim().is_empty() || !seen.insert(track.album.to_lowercase()) {
                continue;
            }
            let album_ids: Vec<&String> = ids
                .iter()
                .filter(|other| {
                    snapshot
                        .iter()
                        .find(|t| &&t.id == other)
                        .is_some_and(|t| t.album.eq_ignore_ascii_case(&track.album))
                })
                .collect();
            let album_tracks: Vec<&Track> = album_ids
                .iter()
                .filter_map(|other| snapshot.iter().find(|t| &&t.id == other))
                .collect();
            let duration: u64 = album_tracks.iter().map(|t| t.duration_ms).sum();
            // 副标题对齐原版 artist-album-card small（年份 + 曲目数，保留时长）
            let year = album_tracks.iter().find_map(|t| t.year);
            let subtitle = match year {
                Some(y) => format!("{} · {} 首 · {}", y, album_ids.len(), fmt_ms(duration)),
                None => format!("{} 首 · {}", album_ids.len(), fmt_ms(duration)),
            };
            albums.push(ArtistAlbum {
                id: format!("artist-album:{}", track.album).into(),
                title: track.album.clone().into(),
                subtitle: subtitle.into(),
                // 歌手页作品集网格卡（S172）约 140–200px：按显示尺寸预缩放。
                cover: self.cover_display_for(track.cover_path.as_deref(), 200),
            });
        }
        self.ui
            .set_collection_artist_albums(ModelRc::new(VecModel::from(albums)));
        // 简介：artist_meta 存
        let bio = self
            .db
            .get_artist_meta(&format!("bio:{}", name.to_lowercase()))
            .ok()
            .flatten()
            .unwrap_or_default();
        self.ui.set_collection_artist_bio(bio.into());
        self.ui.set_collection_bio_available(
            !sonora_core::plugins::enabled_with_capability("artist_info")
                .is_empty(),
        );
    }

    /// 专辑页的封面画廊：同专辑里出现过的不同封面路径。
    fn load_album_gallery(&self, ids: &[String]) {
        let snapshot = self.tracks();
        let mut seen = std::collections::HashMap::new();
        let mut gallery: Vec<GalleryCover> = Vec::new();
        // 主封面（collection-cover）来自分组时选定的首张封面路径；画廊高亮项须与之对齐
        let main_cover = ids
            .iter()
            .filter_map(|id| snapshot.iter().find(|t| &t.id == id))
            .find_map(|t| t.cover_path.clone())
            .filter(|p| Path::new(p).is_file());
        for id in ids {
            let Some(track) = snapshot.iter().find(|t| &t.id == id) else {
                continue;
            };
            let Some(path) = track.cover_path.clone() else { continue };
            if seen.contains_key(&path) {
                continue;
            }
            seen.insert(path.clone(), gallery.len());
            gallery.push(GalleryCover {
                index: gallery.len() as i32,
                // 全屏查看器（S175）需要原图清晰度，直接取原封面
                source: self.cover_for(Some(&path)),
                active: main_cover
                    .as_deref()
                    .is_some_and(|main| main == path.as_str()),
            });
        }
        if !gallery.is_empty() && !gallery.iter().any(|cover| cover.active) {
            gallery[0].active = true;
        }
        self.ui
            .set_collection_gallery(ModelRc::new(VecModel::from(gallery)));
    }

    /// 歌单有效封面来源（对齐原版 playlistCoverPath）：
    /// 独立封面 cover_path > 指定曲目 cover_track_id > 第一首带封面的曲目。
    fn playlist_cover_source(&self, playlist: &Playlist) -> Option<String> {
        if let Some(path) = playlist
            .cover_path
            .as_deref()
            .filter(|p| !p.trim().is_empty() && Path::new(p).is_file())
        {
            return Some(path.to_string());
        }
        let snapshot = self.tracks();
        if let Some(tid) = playlist.cover_track_id.as_deref() {
            if let Some(path) = snapshot
                .iter()
                .find(|t| t.id == tid)
                .and_then(|t| t.cover_path.as_deref())
                .filter(|p| Path::new(p).is_file())
            {
                return Some(path.to_string());
            }
        }
        playlist
            .track_ids
            .iter()
            .filter_map(|id| snapshot.iter().find(|t| &t.id == id))
            .filter_map(|t| t.cover_path.as_deref())
            .find(|p| Path::new(p).is_file())
            .map(|p| p.to_string())
    }

    /// 封面变化后的刷新：侧栏歌单头像 + 当前打开的歌单详情（含 Hero 封面）。
    fn refresh_playlist_cover(&self, pl_id: &str) {
        self.load_playlists();
        let current = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if current.as_deref() == Some(pl_id) {
            self.refresh_playlist_page();
        }
    }

    /// S127：歌单详情的「原地刷新」——只更新行模型/副标题/封面，
    /// 不改 collection-key、不切视图、不折叠 Hero，页内滚动位置因此保留
    /// （删除 / 上移 / 下移 / 换封面后不再跳回顶部）。
    fn refresh_playlist_page(&self) {
        let Some(id) = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let Some(playlist) = self.db.resolved_playlist(&id).ok().flatten() else {
            return;
        };
        self.ui.set_collection_subtitle(
            format!(
                "{} 首歌曲 · {}",
                playlist.track_ids.len(),
                fmt_ms(self.duration_of(&playlist.track_ids))
            )
            .into(),
        );
        let cover = self.cover_display_for(self.playlist_cover_source(&playlist).as_deref(), 168);
        self.ui.set_collection_cover(cover);
        self.ui
            .set_playlist_total_count(playlist.track_ids.len() as i32);
        self.apply_playlist_models(&playlist);
    }

    /// 用歌单内某首歌的封面作为歌单封面（写 cover_track_id、清独立封面）。
    /// 歌单右键「用作歌单封面」与封面编辑弹层共用。
    fn set_playlist_cover_from_track(&self, pl_id: &str, track_id: &str) {
        let Some(mut playlist) = self.db.playlist(pl_id).ok().flatten() else {
            self.notify("歌单不存在，无法设置封面");
            return;
        };
        // S126：智能歌单由规则生成，写 cover_track_id 会在下次 resolve 时被冲掉，
        // 原样写回等于「点了没反应」——明确告知而不是静默失败。
        if playlist.is_smart {
            self.notify("智能歌单由规则生成，不支持自定义封面");
            return;
        }
        let Some(track) = self.tracks().iter().find(|t| t.id == track_id).cloned() else {
            self.notify("找不到这首歌，无法设置封面");
            return;
        };
        // 曲目必须真的在歌单里（右键语义），并且要有可用封面文件
        if !playlist.track_ids.iter().any(|id| id == track_id) {
            self.notify("这首歌不在当前歌单里，无法用作封面");
            return;
        }
        let has_cover = track
            .cover_path
            .as_deref()
            .is_some_and(|p| Path::new(p).is_file());
        if !has_cover {
            self.notify("这首歌没有可用封面，换一首有封面的试试");
            return;
        }
        playlist.cover_track_id = Some(track_id.to_string());
        playlist.cover_path = None;
        match self.db.upsert_playlist(&playlist) {
            Ok(()) => {
                self.refresh_playlist_cover(pl_id);
                self.notify(&format!("歌单封面已改为《{}》", track.title));
            }
            Err(error) => self.notify(&format!("设置封面失败：{error}")),
        }
    }

    /// 打开「更换歌单封面」二级弹层（原版 openPlaylistCoverEditor 的简化版：
    /// 歌单内带封面的曲目候选最多 24 首 + 选择本地图片）。
    fn open_playlist_cover_editor(&self, pl_id: &str) {
        let Some(playlist) = self.db.resolved_playlist(pl_id).ok().flatten() else {
            self.notify("歌单不存在");
            return;
        };
        let source = self.playlist_cover_source(&playlist);
        let current = self.cover_display_for(source.as_deref(), 84);
        let snapshot = self.tracks();
        let picks: Vec<CoverPickRow> = playlist
            .track_ids
            .iter()
            .filter_map(|id| snapshot.iter().find(|t| &t.id == id))
            .filter(|t| {
                t.cover_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).is_file())
            })
            .take(24)
            .map(|t| CoverPickRow {
                id: t.id.clone().into(),
                title: t.title.clone().into(),
                cover: self.cover_display_for(t.cover_path.as_deref(), 68),
            })
            .collect();
        let note = if playlist
            .cover_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty() && Path::new(p).is_file())
        {
            "当前：独立封面".to_string()
        } else if let Some(tid) = playlist.cover_track_id.as_deref() {
            let name = snapshot
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.title.clone())
                .unwrap_or_default();
            if name.is_empty() {
                "当前：使用歌单内歌曲封面".to_string()
            } else {
                format!("当前：使用《{name}》的封面")
            }
        } else if source.is_some() {
            "未设置，当前显示歌单内首张封面".to_string()
        } else {
            "未设置，当前显示占位图".to_string()
        };
        *self
            .pl_cover_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(pl_id.to_string());
        self.ui.set_pl_cover_name(playlist.name.clone().into());
        self.ui.set_pl_cover_current(current);
        self.ui
            .set_pl_cover_picks(ModelRc::new(VecModel::from(picks)));
        self.ui.set_pl_cover_note(note.into());
        self.ui.set_pl_cover_open(true);
    }

    /// 选本地图片当歌单封面（写 covers/<sha256>.jpg，设置独立封面）。成功后返回 true。
    fn pick_playlist_cover_file(&self, pl_id: &str) -> bool {
        let Some(path) = dialog_dirs::dialog(&self.db, dialog_dirs::COVER)
            .set_title("选择歌单封面")
            .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"])
            .pick_file()
        else {
            return false;
        };
        let bytes = match library::covers::read_image(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.notify_err(&format!("读取失败：{error}"));
                return false;
            }
        };
        // 落到 covers 缓存目录（用内容哈希命名，多歌单共用同一张图时只存一份）
        let covers = self.data_dir.join("covers");
        std::fs::create_dir_all(&covers).ok();
        let hash = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(&bytes))
        };
        let target = covers.join(format!("{hash}.jpg"));
        if !target.is_file() && std::fs::write(&target, &bytes).is_err() {
            self.notify_err("封面写入失败");
            return false;
        }
        library::covers::ensure_thumbs(&target);
        let Some(mut playlist) = self.db.playlist(pl_id).ok().flatten() else {
            return false;
        };
        playlist.cover_path = Some(target.to_string_lossy().into_owned());
        playlist.cover_track_id = None;
        match self.db.upsert_playlist(&playlist) {
            Ok(()) => {
                self.refresh_playlist_cover(pl_id);
                self.notify("歌单封面已更换");
                true
            }
            Err(error) => {
                self.notify_err(&format!("保存失败：{error}"));
                false
            }
        }
    }

    /// 歌单拖动/上移排序后的落盘（仅普通歌单）：把 from 位置曲目移到 to。
    fn reorder_current_playlist(&self, from: i32, to: i32) {
        let Some(pl_id) = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let Some(mut playlist) = self.db.playlist(&pl_id).ok().flatten() else {
            return;
        };
        // 智能歌单由规则自动生成，不允许手动排序（对齐原版 reorder_playlist 的拒绝逻辑）
        if playlist.is_smart {
            return;
        }
        let len = playlist.track_ids.len();
        if from < 0 || to < 0 || from as usize >= len || to as usize >= len || from == to {
            return;
        }
        let item = playlist.track_ids.remove(from as usize);
        playlist.track_ids.insert(to as usize, item);
        match self.db.upsert_playlist(&playlist) {
            Ok(()) => self.open_playlist(&pl_id),
            Err(error) => self.notify(&format!("排序失败：{error}")),
        }
    }

    fn open_playlist(&self, id: &str) {
        let Some(playlist) = self.db.resolved_playlist(id).ok().flatten() else {
            return;
        };
        // 进入歌单详情：退出专辑/歌手详情的历史链（返回键不再跨到旧详情）
        self.current_collection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.entity_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        // 清掉上一张专辑/歌手详情残留的歌手名（S178），避免歌单侧误读
        self.ui.set_collection_artist("".into());
        self.ui.set_cover_gallery_open(false);
        self.ui.set_cover_gallery_view(0);
        let previous = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // 原版 showPlaylist：切到另一个歌单时重置搜索词与排序（同歌单刷新保留）
        if previous.as_deref() != Some(id) {
            *self
                .playlist_query
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = String::new();
            self.playlist_sort
                .store(0, std::sync::atomic::Ordering::Relaxed);
            self.ui.set_collection_query("".into());
            self.ui.set_playlist_sort(0);
        }
        *self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
        {
            let playlists = self.db.playlists().unwrap_or_default();
            let rows: Vec<PlaylistRow> = playlists
                .iter()
                .map(|item| self.playlist_row(item, item.id == id))
                .collect();
            self.ui.set_playlists(ModelRc::new(VecModel::from(rows)));
        }
        // 封面优先级与清晰度对齐原版 playlistCoverPath：独立封面 > 指定曲目 > 第一首
        // 带封面的曲目；Hero 展示 168px，按显示尺寸预缩放。
        let cover = self.cover_display_for(self.playlist_cover_source(&playlist).as_deref(), 168);
        self.ui.set_collection_kind(0);
        // 歌单身份 key：Slint 侧切歌单时重放整页转场。
        // S127：先清成空再写回，保证「重进同一个歌单」也触发 changed page-key
        // （页内滚动复位 + 转场重放）；原地刷新（refresh_playlist_page）不动这个 key，
        // 所以删除/上移/下移/换封面不会把列表拽回顶部。
        self.ui.set_collection_key("".into());
        self.ui.set_collection_key(id.into());
        self.ui.set_collection_cover(cover);
        self.ui
            .set_collection_title(playlist.name.clone().into());
        // 原版 playlist meta：「N 首歌曲 · 总时长」
        self.ui.set_collection_subtitle(
            format!(
                "{} 首歌曲 · {}",
                playlist.track_ids.len(),
                fmt_ms(self.duration_of(&playlist.track_ids))
            )
            .into(),
        );
        // 简介：非空显示原文；空时普通歌单显示占位「添加歌单简介」，
        // 智能歌单按原版显示规则描述 + 自动同步说明
        let description = if !playlist.description.trim().is_empty() {
            playlist.description.trim().to_string()
        } else if playlist.is_smart {
            match playlist.rule.as_ref() {
                Some(rule) => format!(
                    "{} · 自动同步，可手动补充或移除",
                    sonora_core::smart::describe(rule)
                ),
                None => "自动同步，可手动补充或移除".to_string(),
            }
        } else {
            "添加歌单简介".to_string()
        };
        self.ui.set_collection_description(description.into());
        // 标签只展示一行：最多 6 个，多出的折成「+N」徽标。Hero 高度有界，
        // 标签再多也不会换行把「播放全部」按钮组挤下去（原版允许换行撑高）。
        const HERO_TAG_LIMIT: usize = 6;
        let mut tags: Vec<slint::SharedString> = playlist
            .tags
            .iter()
            .take(HERO_TAG_LIMIT)
            .map(|tag| tag.as_str().into())
            .collect();
        if playlist.tags.len() > HERO_TAG_LIMIT {
            tags.push(format!("+{}", playlist.tags.len() - HERO_TAG_LIMIT).into());
        }
        self.ui
            .set_collection_tags(ModelRc::new(VecModel::from(tags)));
        self.ui.set_collection_smart(playlist.is_smart);
        self.ui
            .set_playlist_total_count(playlist.track_ids.len() as i32);
        self.apply_playlist_models(&playlist);
        // 换歌单时复位头图折叠态
        self.ui.set_collection_hero_collapsed(false);
        self.ui.set_current_view(9);
    }

    /// 歌单详情的可见行：按 search 过滤（原版 matches）→ 按 sort 排序（歌单顺序保持原序）。
    fn playlist_rows(&self, playlist: &Playlist) -> Vec<TrackRow> {
        let snapshot = self.tracks();
        let query = self
            .playlist_query
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let q = query.trim().to_lowercase();
        let mut picked: Vec<&Track> = playlist
            .track_ids
            .iter()
            .filter_map(|id| snapshot.iter().find(|track| &track.id == id))
            .collect();
        if !q.is_empty() {
            picked.retain(|track| listing::matches(track, &q));
        }
        let sort = self
            .playlist_sort
            .load(std::sync::atomic::Ordering::Relaxed);
        match sort {
            1 => picked.sort_by(|a, b| library::pinyin_cmp(&a.title, &b.title)),
            2 => picked.sort_by(|a, b| library::pinyin_cmp(&a.artist, &b.artist)),
            3 => picked.sort_by(|a, b| library::pinyin_cmp(&a.album, &b.album)),
            4 => picked.sort_by_key(|track| track.duration_ms),
            _ => {}
        }
        let ids: Vec<String> = picked.iter().map(|track| track.id.clone()).collect();
        self.rows_of_hd(&ids, self.playing_id().as_deref())
    }

    /// 把当前搜索 / 排序结果推进两份行模型（显示模型带 4 条 hero 占位；逻辑模型纯净）。
    fn apply_playlist_models(&self, playlist: &Playlist) {
        let rows = self.playlist_rows(playlist);
        self.ui
            .set_collection_display_rows(ModelRc::new(VecModel::from(rows_with_hero_anchor(
                rows.clone(),
            ))));
        self.ui
            .set_collection_rows(ModelRc::new(VecModel::from(rows)));
    }

    /// 歌单内搜索 / 排序变化：保持当前歌单，仅重算可见行（原版 selectPlaylist 重绘）。
    fn refresh_playlist_view(&self) {
        let Some(id) = self
            .current_playlist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let Some(playlist) = self.db.resolved_playlist(&id).ok().flatten() else {
            return;
        };
        self.apply_playlist_models(&playlist);
    }

    /// 曲目 id 列表的总时长（详情页元信息行用）。
    fn duration_of(&self, ids: &[String]) -> u64 {
        let tracks = self.tracks();
        ids.iter()
            .filter_map(|id| {
                tracks
                    .iter()
                    .find(|track| &track.id == id)
                    .map(|track| track.duration_ms)
            })
            .sum()
    }

    /// 封面按路径缓存：列表每次重建不会重复解码 JPEG。
    /// size=0 取原图（听歌页/封面画廊等大图），96/320 取内核预生成的缩略图，
    /// 与 Tauri 版 coverSrc(path, size) 同档位：40px 的列表格子必须吃 96 档，
    /// 直接拿 1000–3000px 原图缩到 40px 会发糊，还会把图像解码缓存撑爆。
    fn cover_for(&self, path: Option<&str>) -> slint::Image {
        self.cover_sized_for(path, 0)
    }

    fn cover_sized_for(&self, path: Option<&str>, size: u32) -> slint::Image {
        let Some(path) = path.filter(|p| std::path::Path::new(p).is_file()) else {
            return slint::Image::default();
        };
        let actual = if size > 0 {
            library::covers::thumb_path(Path::new(path), size)
                .filter(|thumb| thumb.is_file())
                .unwrap_or_else(|| PathBuf::from(path))
        } else {
            PathBuf::from(path)
        };
        let key = actual.to_string_lossy().into_owned();
        {
            let cache = self.covers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(image) = cache.get(&key) {
                return image.clone();
            }
        }
        let image = slint::Image::load_from_path(&actual).unwrap_or_default();
        self.covers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, image.clone());
        image
    }

    /// S051 后续：按**显示逻辑像素**取封面——选最近档缩略图（≤96 用 96，否则 320）后用
    /// Lanczos3 预缩放到物理像素（逻辑 × 窗口 scale）并居中裁成方形，Skia 再 1:1 绘制。
    /// 背景：Skia 渲染器只有双线性采样，96→40px（2.4x 降采样）直接画会发糊；原版浏览器
    /// 会做高质量重采样。这里一次性高质量缩好并按 `path@target` 缓存。
    fn cover_display_for(&self, path: Option<&str>, display_px: u32) -> slint::Image {
        let Some(path) = path.filter(|p| std::path::Path::new(p).is_file()) else {
            return slint::Image::default();
        };
        let scale = self.ui.window().scale_factor().max(0.5);
        let target = ((display_px as f32) * scale).round().max(1.0) as u32;
        let source = if target > 320 {
            // 物理像素超过 320 档（如 2x 屏头图/网格）：用原图 Lanczos3 缩到目标，避免 320 档放大发糊。
            PathBuf::from(path)
        } else if target > 96 {
            library::covers::thumb_path(Path::new(path), 320)
                .filter(|thumb| thumb.is_file())
                .unwrap_or_else(|| PathBuf::from(path))
        } else {
            library::covers::thumb_path(Path::new(path), 96)
                .filter(|thumb| thumb.is_file())
                .unwrap_or_else(|| PathBuf::from(path))
        };
        let key = format!("{}@{}", source.to_string_lossy(), target);
        {
            let cache = self.covers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(image) = cache.get(&key) {
                return image.clone();
            }
        }
        let image = image::open(&source)
            .ok()
            .and_then(|img| {
                let (w, h) = (img.width(), img.height());
                if w == 0 || h == 0 {
                    return None;
                }
                let ratio = (target as f32 / w as f32).max(target as f32 / h as f32);
                let rw = ((w as f32 * ratio).ceil() as u32).max(target);
                let rh = ((h as f32 * ratio).ceil() as u32).max(target);
                let resized = img.resize_exact(rw, rh, image::imageops::FilterType::Lanczos3);
                let cropped = resized
                    .crop_imm((rw - target) / 2, (rh - target) / 2, target, target)
                    .to_rgba8();
                let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    cropped.as_raw(),
                    target,
                    target,
                );
                Some(slint::Image::from_rgba8(buffer))
            })
            .unwrap_or_default();
        self.covers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, image.clone());
        image
    }

    /// 音质档位：与 Web 端 app/js/quality-badge.js 的 audioQualityTier 同口径，
    /// 每个曲目都有档位（normal 也上徽章），Slint 侧按档位选图标与配色。
    fn badge_of(track: &Track) -> String {
        let f = track.format.to_ascii_lowercase();
        if f.contains("mqa") {
            return "mqa".into();
        }
        if f.contains("dsd") || f.contains("dsf") || f.contains("dff") {
            return "dsd".into();
        }
        let lossless = ["flac", "wav", "aiff", "ape", "wavpack", "true audio", "tak", "alac"]
            .iter()
            .any(|m| f.contains(m));
        let sr = track.sample_rate;
        let bd = track.bit_depth.unwrap_or(0);
        if lossless && (sr >= 192_000 || bd >= 32) {
            return "hires-gold".into();
        }
        if lossless && (sr > 48_000 || bd > 16) {
            return "hires".into();
        }
        if f.contains("ape") {
            return "sq".into();
        }
        if f.contains("flac") {
            return "flac".into();
        }
        if lossless {
            return "lossless".into();
        }
        let br = track.bitrate_kbps.unwrap_or(0);
        if br >= 320 || (br >= 256 && ["ogg", "opus", "aac", "m4a", "mp3"].iter().any(|m| f.contains(m))) {
            return "hq".into();
        }
        "normal".into()
    }

    /// 听歌页标签 chips（原版 #npf-tags）：格式 / 采样率 / 位深 / 流派 / 年份。
    /// 质量徽章单独走 QualityMark（tier），这里只给文字标签。
    fn np_tags(track: &Track) -> Vec<NpTag> {
        let mut tags: Vec<NpTag> = Vec::new();
        let mut push = |text: String| {
            if !text.trim().is_empty() {
                tags.push(NpTag {
                    text: text.into(),
                    kind: 1,
                });
            }
        };
        push(track.format.to_uppercase());
        if track.sample_rate > 0 {
            push(format!("{:.1} kHz", track.sample_rate as f64 / 1000.0));
        }
        if let Some(depth) = track.bit_depth {
            push(format!("{depth}-bit"));
        }
        push(track.genre.clone());
        if let Some(year) = track.year {
            push(year.to_string());
        }
        tags
    }

    fn stats(&self) -> std::collections::HashMap<String, TrackStats> {
        self.db.all_stats().unwrap_or_default()
    }

    /// 播放次数排行：只列播过的，降序。
    fn rank_order(&self) -> Vec<String> {
        // 原版 ranking.js：周期（累计=track_stats / 本周=play_events 周一 0 点起），
        // 指标（次数=count / 总时长=count×曲目时长估算）。
        let period = self
            .rank_period
            .load(std::sync::atomic::Ordering::Relaxed);
        let metric = self
            .rank_metric
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut items: Vec<(String, u64)> = if period == 1 {
            // 日历周（周一 0 点 Asia/Shanghai），与 src-tauri get_ranking 同口径。
            let local = sonora_core::util::now_unix() + 8 * 3600;
            let day = local.div_euclid(86400);
            let monday = day - (day + 3).rem_euclid(7);
            let since = monday * 86400 - 8 * 3600;
            self.db
                .statistics
                .ranking(Some(since))
                .unwrap_or_default()
                .into_iter()
                .filter(|row| row.play_count > 0)
                .map(|row| (row.id, row.play_count as u64))
                .collect()
        } else {
            self.stats()
                .iter()
                .filter(|(_, s)| s.play_count > 0)
                .map(|(id, s)| (id.clone(), s.play_count as u64))
                .collect()
        };
        if metric == 1 {
            // 总时长 = 次数 × 曲目时长；缺时长的曲目按 0 计。
            let track_snapshot = self.tracks();
            let durations: std::collections::HashMap<&str, u64> = track_snapshot
                .iter()
                .map(|t| (t.id.as_str(), t.duration_ms))
                .collect();
            items.sort_by(|a, b| {
                let wa = a.1 * durations.get(a.0.as_str()).copied().unwrap_or(0);
                let wb = b.1 * durations.get(b.0.as_str()).copied().unwrap_or(0);
                wb.cmp(&wa).then_with(|| a.0.cmp(&b.0))
            });
        } else {
            items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        }
        items.into_iter().map(|(id, _)| id).collect()
    }

    /// 队列行：下标与引擎队列严格对齐（失效曲目也保留占位行），这样 jump/remove/拖动
    /// 的下标就是引擎下标。勾选态由 queue_selection 写回，供批量编排显示。
    fn queue_rows(&self, state: &PlayerState) -> Vec<TrackRow> {
        let tracks = self.tracks();
        let by_id: std::collections::HashMap<&str, &Track> = tracks
            .iter()
            .map(|track| (track.id.as_str(), track))
            .collect();
        let stats = self.stats();
        let selection = self
            .queue_selection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state
            .queue
            .iter()
            .enumerate()
            .map(|(index, id)| {
                let playing = state.track.is_some() && state.queue_index == index;
                let track = by_id.get(id.as_str()).copied().cloned().unwrap_or_else(|| Track {
                    id: id.clone(),
                    title: "曲目已从音乐库移除".into(),
                    ..Default::default()
                });
                // 队列行不参与曲库批量勾选（它的勾选是编排下标），所以传空集
                let mut row = self.build_row(
                    &track,
                    &stats,
                    &std::collections::HashSet::new(),
                    index,
                    if playing { Some(id.as_str()) } else { None },
                );
                row.selected = state.queue_keys.get(index).is_some_and(|key| selection.contains(key));
                row.id = id.clone().into();
                row
            })
            .collect()
    }

    fn clear_queue_selection(&self) {
        self.queue_selection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn player_state(&self) -> PlayerState {
        self.engine
            .state
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// 队列快照刷新：计数、当前位置、行模型（含勾选态）与菜单状态同源，
    /// 避免"更多"菜单里的倒计时/清空按钮停留在旧值。
    fn refresh_queue_rows(&self) {
        let state = self.player_state();
        // 原版 #queue-heading = "播放队列 · N"（数字直接拼在标题里），
        // queue-info 独立段落 = "N 首待播 · 约 mm:ss [· 随机顺序]"。
        // 两端文本都在 Rust 侧算好：Slint 里没有对格式化时长字符串的解析。
        self.ui
            .set_queue_count(state.queue.len().to_string().into());
        self.ui.set_queue_info_text(queue_info_text(&state, &self.tracks()));
        self.ui.set_queue_current_pos(if state.track.is_some() { state.queue_index as i32 } else { -1 });
        // 只保留仍在待播区的 occurrence；移动不会改变 key，因此连续编排不丢勾选。
        let start = if state.track.is_some() { state.queue_index + 1 } else { 0 };
        let mut selection = self.queue_selection.lock().unwrap_or_else(|e| e.into_inner());
        selection.retain(|key| state.queue_keys.iter().skip(start).any(|item| item == key));
        let selected = queue_selected_indices(&state.queue_keys, start, &selection);
        drop(selection);
        self.ui.set_queue_selected_count(selected.len() as i32);
        self.ui.set_queue_selected_first(selected.first().map_or(-1, |i| *i as i32));
        self.ui.set_queue_selected_last(selected.last().map_or(-1, |i| *i as i32));
        let rows = self.queue_rows(&state);
        let model = reconcile_queue_rows(self.ui.get_queue_rows(), rows);
        if model != self.ui.get_queue_rows() {
            self.ui.set_queue_rows(model);
        }
        *self.queue_snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Some((
            state.queue.clone(), state.queue_keys.clone(), state.queue_index,
        ));
        self.sync_queue_menu(&state);
    }

    fn sync_queue_menu(&self, state: &PlayerState) {
        let menu = self.ui.global::<QueueMenuCtl>();
        menu.set_undo_seconds(state.undo_seconds as i32);
        // S097：清空待播只影响当前曲目之后的行；无待播（含只剩当前与已播）时禁用。
        let upcoming_start = if state.track.is_some() {
            state.queue_index + 1
        } else {
            0
        };
        menu.set_can_clear(state.queue.len() > upcoming_start);
        menu.set_editing(self.ui.get_queue_editing());
    }

    /// 走内核的通用 experience 命令（remove/clear/undo/move/jump）。
    /// reply 只用来收错误文案；状态广播由引擎自己做，UI 下一帧 tick 就会刷新。
    fn queue_experience(&self, action: &str, keys: Vec<String>, before: Option<String>) {
        let (reply, receiver) = std::sync::mpsc::channel();
        self.engine.send(EngineCommand::Experience {
            action: action.into(),
            keys,
            before,
            number: None,
            reply,
        });
        if let Ok(Err(message)) = receiver.recv_timeout(std::time::Duration::from_millis(150)) {
            self.flash(&message);
        }
    }

    /// S073–S075：播放工具动作同步等引擎回执，把错误留在浮层里（原版面板底部的
    /// `p[role=status]`），成功不弹 toast；状态由引擎广播，下一帧 tick 刷新读数。
    fn experience_call(
        &self,
        action: &str,
        keys: Vec<String>,
        before: Option<String>,
        number: Option<u64>,
    ) -> Result<(), String> {
        let (reply, receiver) = std::sync::mpsc::channel();
        self.engine.send(EngineCommand::Experience {
            action: action.into(),
            keys,
            before,
            number,
            reply,
        });
        match receiver.recv_timeout(std::time::Duration::from_millis(300)) {
            Ok(Ok(_state)) => Ok(()),
            Ok(Err(message)) => Err(message),
            // 回执超时不误报：引擎已经收到命令，状态仍由下一次 tick 同步。
            Err(_) => Ok(()),
        }
    }

    /// 浮层错误回显：对应原版播放工具每页底部的 role=status 文案。
    fn set_menu_error(&self, message: &str) {
        if self.ui.get_bar_menu_error().as_str() != message {
            self.ui.set_bar_menu_error(message.into());
        }
    }

    fn queue_key_at(&self, state: &PlayerState, index: usize) -> Option<String> {
        state.queue_keys.get(index).cloned()
    }

    // ==================== MV 页 ====================

    /// 视频画质徽标档位（原版 videoQualityTier 同口径：按短边分档）。
    fn quality_tier(width: u32, height: u32) -> &'static str {
        let short = width.min(height);
        if short >= 4320 {
            "8K"
        } else if short >= 2160 {
            "4K"
        } else if short >= 1440 {
            "2K"
        } else if short >= 1080 {
            "FHD"
        } else if short >= 720 {
            "HD"
        } else {
            ""
        }
    }

    /// 读统计库视频索引快照；后台线程补分辨率/封面，完成后置 mv_dirty 触发 UI 重绘。
    /// 线程只拿 Arc 化的句柄——AppWindow 非 Sync，绝不能把整个 App 跨线程传。
    fn load_videos(&self) {
        let snapshot: Arc<Vec<VideoStatus>> =
            Arc::new(self.db.statistics.videos().unwrap_or_default());
        *self
            .videos
            .write()
            .unwrap_or_else(|e| e.into_inner()) = snapshot.clone();
        spawn_video_meta(
            snapshot,
            self.data_dir.clone(),
            self.video_covers.clone(),
            self.video_res.clone(),
            self.mv_dirty.clone(),
        );
    }

    /// 按 mv_query 过滤 + 12/页分页，重建 mv-rows 模型（后台补齐封面后再刷一次）。
    fn refresh_mv(&self) {
        let videos = self
            .videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let query = self
            .mv_query
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .to_lowercase();
        let tracks = self.tracks();
        let title_by_id: std::collections::HashMap<&str, &str> = tracks
            .iter()
            .map(|track| (track.id.as_str(), track.title.as_str()))
            .collect();
        let filtered: Vec<&VideoStatus> = videos
            .iter()
            .filter(|video| {
                query.is_empty()
                    || video.video.title.to_lowercase().contains(&query)
                    || video
                        .track_ids
                        .iter()
                        .any(|id| title_by_id.get(id.as_str()).map_or(false, |t| t.to_lowercase().contains(&query)))
            })
            .collect();

        const PAGE: usize = 12;
        let pages = filtered.len().div_ceil(PAGE).max(1);
        let page = self
            .mv_page
            .load(std::sync::atomic::Ordering::Relaxed)
            .min(pages - 1);
        self.mv_page
            .store(page, std::sync::atomic::Ordering::Relaxed);

        let covers = self.video_covers.lock().unwrap_or_else(|e| e.into_inner());
        // Image 非 Send，路径由后台线程准备，解码只能在主线程做（12 张/页，开销可忽略）。
        let cover_images: std::collections::HashMap<String, slint::Image> = covers
            .iter()
            .filter_map(|(id, path)| {
                slint::Image::load_from_path(path)
                    .ok()
                    .map(|image| (id.clone(), image))
            })
            .collect();
        let res = self.video_res.lock().unwrap_or_else(|e| e.into_inner());
        let resume: std::collections::HashMap<String, (u64, u64)> = self
            .db
            .statistics
            .video_history()
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row.id, (row.position_ms, row.duration_ms)))
            .collect();
        let rows: Vec<MvRow> = filtered[page * PAGE..((page + 1) * PAGE).min(filtered.len())]
            .iter()
            .enumerate()
            .map(|(idx, video)| {
                let id = video.video.id.as_str();
                let cover = cover_images.get(id).cloned().unwrap_or_default();
                let (width, height) = res.get(id).copied().unwrap_or((0, 0));
                let bound = video
                    .track_ids
                    .first()
                    .and_then(|id| title_by_id.get(id.as_str()))
                    .map(|title| title.to_string())
                    .unwrap_or_default();
                let (position_ms, duration_ms) =
                    resume.get(id).copied().unwrap_or((0, 0));
                let progress = if duration_ms > 0 {
                    (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                // 元信息显示时长（原版 mv-card.js：仅 progress.duration_ms > 0 时显示时钟 + 时长），
                // 不再拿文件占用大小冒充时长；未播放过的视频没有时长记录，整行留空。
                let duration_text = if duration_ms > 0 {
                    fmt_ms(duration_ms)
                } else {
                    String::new()
                };
                MvRow {
                    id: id.into(),
                    path: video.video.path.clone().into(),
                    title: video.video.title.clone().into(),
                    bound: bound.into(),
                    meta: duration_text.into(),
                    status: if video.available { "" } else { "文件缺失" }.into(),
                    badge: Self::quality_tier(width, height).into(),
                    cover,
                    progress,
                    progress_text: if duration_ms > 0 {
                        format!("已看 {} / {}", fmt_ms(position_ms), fmt_ms(duration_ms)).into()
                    } else {
                        "".into()
                    },
                    available: video.available,
                    // 网格位置必须按序递增；此前恒为 0 导致所有卡片叠在同一格、标题文字互相覆盖（#17）。
                    pos: idx as i32,
                }
            })
            .collect();
        self.ui.set_mv_rows(ModelRc::new(VecModel::from(rows)));
        self.ui
            .set_mv_count(format!("{} 个视频", filtered.len()).into());
        self.ui.set_mv_pager(
            format!("第 {} / {} 页 · 共 {} 个视频", page + 1, pages, filtered.len()).into(),
        );
        self.ui.set_mv_has_prev(page > 0);
        self.ui.set_mv_has_next(page + 1 < pages);
    }

    /// MV 菜单上下文对应的视频（菜单动作都取它）。
    fn mv_ctx_video(&self) -> Option<VideoStatus> {
        let ctx = self
            .mv_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        self.videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|video| video.video.id == ctx)
            .cloned()
    }

    /// 打开绑定歌曲选择器：mv-bind-title / mv-bind-rows 按搜索词重建并弹层。
    fn open_bind_picker(&self, id: &str) {
        let videos = self
            .videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let title = videos
            .iter()
            .find(|video| video.video.id == id)
            .map(|video| video.video.title.clone())
            .unwrap_or_default();
        self.ui.set_mv_bind_title(title.into());
        self.refresh_bind_rows();
        *self
            .mv_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
        self.ui.set_mv_bind_open(true);
        self.ui.invoke_show_mv_bind();
    }

    /// 绑定选择器行：按 mv_bind_query 过滤曲目，再按 mv_bind_sort 排序（原版 track-picker）。
    fn refresh_bind_rows(&self) {
        let query = self
            .mv_bind_query
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let lowered = query.to_lowercase();
        let sort = self
            .mv_bind_sort
            .load(std::sync::atomic::Ordering::Relaxed);
        let snapshot = self.tracks();
        let stats = self.stats();
        let mut filtered: Vec<&sonora_core::models::Track> = snapshot
            .iter()
            .filter(|track| {
                lowered.is_empty()
                    || track.title.to_lowercase().contains(&lowered)
                    || track.artist.to_lowercase().contains(&lowered)
                    || track.album.to_lowercase().contains(&lowered)
            })
            .collect();
        match sort {
            1 => filtered.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
            2 => filtered.sort_by(|a, b| a.artist.to_lowercase().cmp(&b.artist.to_lowercase())),
            3 => filtered.sort_by(|a, b| a.album.to_lowercase().cmp(&b.album.to_lowercase())),
            4 => filtered.sort_by_key(|t| t.duration_ms),
            _ => {}
        }
        let total = filtered.len();
        let rows: Vec<TrackRow> = filtered
            .into_iter()
            .take(60)
            .enumerate()
            .map(|(index, track)| self.build_row(track, &stats, &HashSet::new(), index, None))
            .collect();
        self.ui.set_mv_bind_rows(ModelRc::new(VecModel::from(rows)));
        self.ui
            .set_mv_bind_count(format!("{total} 首可绑定").into());
        self.ui.set_mv_bind_sort_label(
            match sort {
                1 => "歌名",
                2 => "歌手",
                3 => "专辑",
                4 => "时长",
                _ => "默认",
            }
            .into(),
        );
    }

    /// 统一的绑定落库入口（两个方向共用）：失败给出明确原因，成功才关闭
    /// 绑定/更换选择器并提示；不再出现「绑定失败仍提示成功」。
    fn mv_bind_commit(&self, track_id: &str, video_id: &str) -> Result<(), String> {
        let track_title = self
            .tracks()
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "歌曲已移除".to_string());
        let video_title = self
            .videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|v| v.video.id == video_id)
            .map(|v| v.video.title.clone())
            .unwrap_or_else(|| "未知视频".to_string());
        match self.db.statistics.bind(track_id, Some(video_id)) {
            Ok(()) => {
                self.ui.set_mv_bind_open(false);
                self.ui.invoke_mv_bind_close();
                self.ui.set_mv_choose_open(false);
                self.ui.invoke_mv_choose_close();
                *self.mv_status.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("已为「{track_title}」绑定 MV「{video_title}」"));
                self.load_videos();
                self.refresh_mv();
                Ok(())
            }
            Err(error) => {
                let message = format!("绑定失败：{error}");
                *self.mv_status.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.clone());
                Err(message)
            }
        }
    }

    /// 两个方向共用的绑定请求（MV→歌曲 与 歌曲→MV 同一套校验与确认）：
    /// 目标视频必须存在且可用；曲目已绑定其他 MV 时弹「替换 MV 绑定」确认，
    /// 确认后才落库。返回 true 表示已提交成功或已进入确认流程。
    fn request_mv_bind(self: &Arc<Self>, track_id: &str, video_id: &str) -> bool {
        let videos = self
            .videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(target) = videos.iter().find(|v| v.video.id == video_id) else {
            *self.mv_status.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("绑定失败：找不到该视频索引，请重新扫描视频文件夹".into());
            return false;
        };
        if !target.available {
            *self.mv_status.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("绑定失败：该视频文件已失效，请重新扫描或选择其他 MV".into());
            return false;
        }
        let track_title = self
            .tracks()
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "歌曲已移除".to_string());
        if let Some(old) = videos.iter().find(|v| {
            v.video.id != video_id && v.track_ids.iter().any(|id| id == track_id)
        }) {
            *self
                .confirm_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner()) =
                Some(ConfirmKind::MvBind(track_id.to_string(), video_id.to_string()));
            self.ui.set_confirm_title("替换 MV 绑定".into());
            self.ui.set_confirm_message(
                format!(
                    "「{track_title}」已绑定「{}」，替换为「{}」？",
                    old.video.title, target.video.title
                )
                .into(),
            );
            self.ui.set_confirm_accept_label("替换绑定".into());
            self.ui.invoke_show_confirm();
            return true;
        }
        self.mv_bind_commit(track_id, video_id).is_ok()
    }

    /// 解除歌曲的 MV 绑定：只删 mv_bindings 关联，视频文件、视频索引与观看记录保留。
    fn unbind_mv(&self, track_id: &str) -> bool {
        let title = self
            .tracks()
            .iter()
            .find(|t| t.id == track_id)
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "歌曲".to_string());
        match self.db.statistics.bind(track_id, None) {
            Ok(()) => {
                *self.mv_status.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("已解除「{title}」的 MV 绑定"));
                self.load_videos();
                self.refresh_mv();
                true
            }
            Err(error) => {
                *self.mv_status.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("解除绑定失败：{error}"));
                false
            }
        }
    }

    /// MV 右键「管理绑定歌曲」弹层数据：按当前 mv_ctx 视频重建已绑定歌曲列表。
    fn refresh_mv_manage(&self) {
        let Some(video_id) = self
            .mv_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return;
        };
        let videos = self
            .videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(video) = videos.iter().find(|v| v.video.id == video_id) else {
            return;
        };
        let tracks = self.tracks();
        let by_id: std::collections::HashMap<&str, &sonora_core::models::Track> =
            tracks.iter().map(|t| (t.id.as_str(), t)).collect();
        let rows: Vec<MvManageRow> = video
            .track_ids
            .iter()
            .map(|id| match by_id.get(id.as_str()) {
                Some(track) => MvManageRow {
                    id: id.clone().into(),
                    title: track.title.clone().into(),
                    note: if track.artist.is_empty() {
                        "音乐库中的歌曲".into()
                    } else {
                        track.artist.clone().into()
                    },
                },
                None => MvManageRow {
                    id: id.clone().into(),
                    title: "歌曲已移除".into(),
                    note: format!("曲目 ID：{id}").into(),
                },
            })
            .collect();
        self.ui
            .set_mv_manage_title(video.video.title.clone().into());
        self.ui
            .set_mv_manage_rows(ModelRc::new(VecModel::from(rows)));
    }

    /// MV 详情弹层数据：绑定歌曲 + 文件路径 + 续播进度。
    fn show_mv_details(&self, id: &str) {        let Some(video) = self.mv_ctx_video() else {
            return;
        };
        let tracks = self.tracks();
        let title_by_id: std::collections::HashMap<&str, &str> = tracks
            .iter()
            .map(|track| (track.id.as_str(), track.title.as_str()))
            .collect();
        let bound = video
            .track_ids
            .iter()
            .filter_map(|id| title_by_id.get(id.as_str()))
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        let resume = self.db.statistics.video_resume(id).ok();
        let (position_ms, duration_ms) = resume
            .map(|row| (row.position_ms, row.duration_ms))
            .unwrap_or((0, 0));
        let progress = if duration_ms > 0 {
            format!(
                "上次看到 {} / {}",
                fmt_ms(position_ms),
                fmt_ms(duration_ms)
            )
        } else {
            "暂无观看记录".to_string()
        };
        self.ui.set_mv_details_path(video.video.path.into());
        self.ui.set_mv_details_bound(bound.into());
        self.ui.set_mv_details_progress(progress.into());
        self.ui.invoke_show_mv_details();
    }

    /// 视频引擎懒启动（复用已有实例；audio=true 独立窗口播视频要出声）。
    fn engine_for(self: &Arc<Self>) -> Option<Arc<VideoEngine>> {
        let mut slot = self
            .video_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(engine) = slot.as_ref() {
            return Some(engine.clone());
        }
        match VideoEngine::start(self.db.clone(), Arc::new(|_| {}), true) {
            Ok(engine) => {
                let engine = Arc::new(engine);
                *slot = Some(engine.clone());
                Some(engine)
            }
            Err(error) => {
                self.trace_video(&format!("engine start err {error}"));
                *self
                    .mv_status
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(format!("视频内核启动失败：{error}"));
                self.mv_dirty
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                None
            }
        }
    }

    /// 控制指令（带会话校验，失败静默——窗口关闭瞬间会话已失效属正常）。
    fn vw_control(&self, action: &str, value: serde_json::Value) {
        let engine = {
            let slot = self
                .video_engine
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            slot.as_ref().cloned()
        };
        let Some(engine) = engine else {
            return;
        };
        let session = {
            self.video_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        };
        if session.is_empty() {
            return;
        }
        let _ = engine.control(Control {
            session,
            action: action.into(),
            value,
        });
    }

    /// 播放 MV：引擎打开视频 → 记会话 → 显示独立播放窗（帧由采样定时器写入）。
    fn mv_play(self: &Arc<Self>) {
        let Some(video) = self.mv_ctx_video() else {
            return;
        };
        if !video.available {
            return;
        }
        let Some(engine) = self.engine_for() else {
            return;
        };
        // 单一播放源：上一支视频先静默停掉（保留音频交接上下文），再接管本地音频输出
        if self.video_is_active() {
            self.video_stop(false);
        }
        self.video_claim_audio();
        let generation = self
            .video_gen
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let bound_id = video.track_ids.first().cloned();
        let open = Open {
            path: video.video.path.clone(),
            title: video.video.title.clone(),
            bound_id,
            start_ms: None,
            paused: false,
            generation,
        };
        match engine.open(open) {
            Ok(snapshot) => {
                *self
                    .video_session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = snapshot.session.clone();
                self.video_serial
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                // video.011：画面交给主窗内嵌页；小窗让位（同一帧来源，只允许一个消费者）
                self.video_visible
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.video_embedded
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(window) = self
                    .video_window
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    window.hide().ok();
                }
                self.video_enter_embedded(video.video.title.as_str(), &snapshot);
            }
            Err(error) => {
                self.video_abort_audio();
                *self
                    .mv_status
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(format!("视频打开失败：{error}"));
                self.mv_dirty
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    // ---------- video.010 / video.011：主窗内嵌视频页 ----------

    /// 进入内嵌页（view 10）：清掉上一支视频的画面与轨道，再切页。
    /// 初始进度 / 音量 / 倍速直接取内核快照：从小窗或其它分页收回时进度条立刻接上
    /// 当前播放位置，不先闪回 0:00 再等下一帧绘制补值。
    fn video_enter_embedded(&self, title: &str, snapshot: &sonora_core::video::Snapshot) {
        if let Some(window) = self
            .video_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.hide().ok();
        }
        self.video_serial
            .store(0, std::sync::atomic::Ordering::Relaxed);
        // 尺寸清零：内嵌页第一次布局上报时一定触发一次 control("surface")
        *self
            .video_surface
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (0, 0);
        *self
            .video_tracks_key
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = String::new();
        let paused = snapshot.paused;
        let indexed = snapshot.indexed;
        let position = snapshot.position.max(0.0) as f32;
        let duration = snapshot.duration.max(0.0) as f32;
        let volume = snapshot.volume.clamp(0.0, 1.0) as f32;
        let position_ms = (snapshot.position.max(0.0) * 1000.0) as u64;
        let duration_ms = (snapshot.duration.max(0.0) * 1000.0) as u64;
        let ui = &self.ui;
        ui.set_video_frame(slint::Image::default());
        let suffix = if indexed { "入库 MV" } else { "临时播放" };
        ui.set_video_play_title(format!("{title} · {suffix}").into());
        ui.set_video_play_volume(volume);
        ui.set_video_play_volume_percent(
            format!("{}%", (volume * 100.0).round() as i32).into(),
        );
        ui.set_video_play_muted(snapshot.muted);
        ui.set_video_play_speed(snapshot.speed as f32);
        ui.set_video_play_speed_label(Self::video_speed_label(snapshot.speed).into());
        ui.set_video_play_bound(indexed);
        ui.set_video_play_time(
            format!("{} / {}", fmt_ms(position_ms), fmt_ms(duration_ms)).into(),
        );
        ui.set_video_play_status("".into());
        ui.set_video_play_paused(paused);
        ui.set_video_play_position(position);
        ui.set_video_play_duration(duration);
        ui.set_video_audio_tracks(slint::ModelRc::from(std::rc::Rc::new(
            VecModel::<VideoTrackRow>::default(),
        )));
        ui.set_video_subtitle_tracks(slint::ModelRc::from(std::rc::Rc::new(
            VecModel::<VideoTrackRow>::default(),
        )));
        ui.set_video_subtitle_hint("正在读取轨道…".into());
        ui.set_video_subtitle_current("关闭".into());
        ui.set_video_can_associate_subtitle(false);
        self.sync_video_pref_ui();
        self.ui.set_video_mini(false);
        self.ui.set_current_view(10);
    }

    /// 离开内嵌视频页时进入应用内小窗：不结束会话，主窗继续吃帧，浮层里接着播
    /// （原版 view-changed → setVideoMini(activeView !== "video")）。
    fn video_enter_mini(&self) {
        if self
            .video_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return;
        }
        if self.ui.get_video_mini() {
            return;
        }
        self.ui.set_video_mini(true);
        // 应用内小窗画布 400×250：内核按小窗尺寸出帧，省掉大画面解码/缩放
        self.video_report_surface(400.0, 250.0);
        self.trace_video("enter in-app mini");
    }

    /// 应用内小窗「返回视频页」：清掉浮层并回到内嵌视频页（会话不停）。
    fn video_mini_restore(&self) {
        if !self.ui.get_video_mini() {
            return;
        }
        self.ui.set_video_mini(false);
        // 尺寸清零：内嵌页重新挂载后一定上报一次画布尺寸，内核按主窗重开缓冲
        *self
            .video_surface
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (0, 0);
        self.ui.set_current_view(10);
    }

    /// 应用内小窗「关闭」：结束会话并回到 MV 列表（原版 close → stopVideo → navigate("mv")）。
    fn video_mini_close(self: &Arc<Self>) {
        self.clear_temp_video_queue();
        self.video_stop(true);
        self.ui.set_current_view(2);
        self.refresh_view(2);
    }

    /// 视频打开链路诊断（受 SONORA_SLINT_TRACE 开关控制，写 data/video-start.log）。
    fn trace_video(&self, line: &str) {
        if std::env::var_os("SONORA_SLINT_TRACE").is_none() {
            return;
        }
        eprintln!("TRACE video {line}");
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.data_dir.join("video-start.log"))
        {
            let _ = writeln!(file, "{line}");
        }
    }

    /// 直接按路径打开视频并进入内嵌页（Ctrl+O 的「打开」路径 / 验收入口共用）。
    fn start_video_path(self: &Arc<Self>, path: &Path) {
        let Some(engine) = self.engine_for() else {
            self.trace_video("engine unavailable");
            return;
        };
        let title = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "视频".into());
        if self.video_is_active() {
            self.video_stop(false);
        }
        self.video_claim_audio();
        let generation = self
            .video_gen
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let open = Open {
            path: path.to_string_lossy().into_owned(),
            title: title.clone(),
            bound_id: None,
            start_ms: Some(0),
            paused: true,
            generation,
        };
        match engine.open(open) {
            Ok(snapshot) => {
                self.trace_video(&format!(
                    "open ok session={} ready={} tracks={}",
                    snapshot.session,
                    snapshot.ready,
                    snapshot.tracks.len()
                ));
                *self
                    .video_session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = snapshot.session.clone();
                self.video_visible
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.video_embedded
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                self.video_enter_embedded(&title, &snapshot);
            }
            Err(error) => {
                self.video_abort_audio();
                self.trace_video(&format!("open err {error}"));
                self.notify(format!("视频打开失败：{error}").as_str());
            }
        }
    }

    /// 内嵌页页头「返回」：与切分页一致，不结束会话——自动收进应用内小窗后回到 MV 页。
    /// （原版 video-back 只 navigate("mv")，view-changed 触发 setVideoMini。）
    fn video_back(self: &Arc<Self>) {
        let alive = !self
            .video_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if alive {
            self.video_enter_mini();
            self.ui.set_current_view(2);
            self.refresh_mv();
        } else {
            self.video_stop(true);
            self.ui.set_current_view(2);
            self.refresh_view(2);
        }
    }

    /// 内嵌视频页右上「关闭视频」：结束会话并回 MV 列表（原版 #video-close）。
    fn video_close_video(self: &Arc<Self>) {
        self.video_mini_close();
    }

    /// 结束视频会话：stop（内核存续播）+ 清画面 + 复位标志。
    /// `resume_audio` 为真时按视频接管前的上下文恢复本地音频（原版 stopVideo(true)）；
    /// 为假时保留上下文供「切到另一支视频 / 切回绑定歌曲」交接。
    fn video_stop(self: &Arc<Self>, resume_audio: bool) {
        self.vw_control("stop", serde_json::Value::Null);
        *self
            .video_session
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = String::new();
        self.video_visible
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.video_embedded
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.ui.set_video_mini(false);
        if let Some(window) = self
            .video_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.hide().ok();
        }
        self.ui.set_video_frame(slint::Image::default());
        self.ui.set_video_play_status("".into());
        if resume_audio {
            self.video_release_audio();
        }
    }

    /// 内嵌页「小窗播放」：画面交给预创建常驻小窗，主窗回到 MV 列表。
    fn video_small_window(self: &Arc<Self>) {
        let alive = !self
            .video_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if !alive {
            return;
        }
        self.video_embedded
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.video_visible
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.video_serial
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.ui.set_video_mini(false);
        self.ui
            .set_video_play_status("正在小窗播放，关掉小窗可收回主窗".into());
        let title = self.ui.get_video_play_title();
        if let Some(window) = self
            .video_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.set_video_title(title);
            window.set_ready(true);
            window.show().ok();
        }
        self.ui.set_current_view(2);
        self.refresh_mv();
    }

    /// 小窗「收回主窗」：画面接回主窗内嵌页，会话继续（不停播）。
    fn video_back_to_page(&self) {
        let snapshot = self
            .video_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|engine| engine.snapshot.lock().ok().map(|s| s.clone()));
        let Some(snapshot) = snapshot else {
            return;
        };
        if snapshot.session.is_empty() {
            return;
        }
        self.video_visible
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.video_embedded
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.video_serial
            .store(0, std::sync::atomic::Ordering::Relaxed);
        // 尺寸清零：内嵌页重新上报一次，内核按主窗画布重开缓冲
        *self
            .video_surface
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (0, 0);
        if let Some(window) = self
            .video_window
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.hide().ok();
        }
        if self.ui.get_current_view() == 10 && !self.ui.get_video_mini() {
            self.ui.set_video_play_status("".into());
        } else {
            // 不在视频页（小窗播放期间回了别处 / 仍挂着应用内小窗）：直接进内嵌页
            self.video_enter_embedded(snapshot.title.as_str(), &snapshot);
        }
    }

    /// 播放条封面 / 托盘唤起 / 桌面歌词「返回主窗」统一的「播放详情」入口。
    /// 视频会话存活时按原版 #np-open 语义：不展开听歌页（会把内嵌视频页盖住且
    /// 把视频伪曲目当歌曲操作），而是回到内嵌视频页；已在内嵌视频页时不重进
    /// 页面（避免重置进度与画面），进度条由 33ms 绘制循环持续同步。
    fn open_play_details(&self) {
        if !self.video_is_active() {
            self.ui.set_listening(true);
            return;
        }
        // 听歌页若经别的路径盖在视频上：先收起（含全屏封面还原）
        if self.ui.get_listening() {
            if self.ui.get_cover_fullscreen() {
                self.set_cover_fullscreen(false);
            }
            self.ui.set_listening(false);
        }
        let on_embedded = self.ui.get_current_view() == 10
            && self
                .video_embedded
                .load(std::sync::atomic::Ordering::Relaxed)
            && !self
                .video_visible
                .load(std::sync::atomic::Ordering::Relaxed)
            && !self.ui.get_video_mini();
        if on_embedded {
            // 已经在内嵌视频页：不做任何操作，保持当前播放与进度
            return;
        }
        // 应用内小窗 / 独立小窗 / 其它分页：收回内嵌视频页，进度按快照接上
        self.video_back_to_page();
    }

    fn video_toggle(&self) {
        let paused = self
            .video_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|engine| engine.snapshot.lock().ok().map(|s| s.paused))
            .unwrap_or(false);
        self.ui.set_video_play_paused(!paused);
        self.vw_control("pause", serde_json::json!(!paused));
    }

    fn video_seek(&self, sec: f32) {
        let target = (sec as f64).max(0.0);
        self.ui.set_video_play_position(target as f32);
        self.vw_control("seek", serde_json::json!(target));
    }

    /// 倍速标签（原版 select 的 `${v}×`：整数不带小数位）。
    fn video_speed_label(speed: f64) -> String {
        if (speed - speed.round()).abs() < 0.001 {
            format!("{}×", speed.round() as i64)
        } else {
            format!("{speed}×")
        }
    }

    fn video_set_volume(&self, value: f32) {
        let value = value.clamp(0.0, 1.0);
        self.ui.set_video_play_volume(value);
        self.ui.set_video_play_volume_percent(
            format!("{}%", (value * 100.0).round() as i32).into(),
        );
        self.vw_control("volume", serde_json::json!(value));
    }

    fn video_toggle_mute(&self) {
        let muted = !self.ui.get_video_play_muted();
        self.ui.set_video_play_muted(muted);
        self.vw_control("muted", serde_json::json!(muted));
    }

    /// 切换视频倍速：只改内核倍速与胶囊标签，绝不碰 current-view / 小窗可见性。
    /// （S015：原版切倍速会误判「离开了播放页」而弹出独立小窗，这里保持留在当前内嵌页。）
    fn video_set_speed(&self, value: f32) {
        let value = value.clamp(0.25, 4.0);
        self.ui.set_video_play_speed(value);
        self.ui
            .set_video_play_speed_label(Self::video_speed_label(value as f64).into());
        self.vw_control("speed", serde_json::json!(value));
    }

    /// 视频会话是否存活（内嵌页 / 应用内小窗 / 独立小窗共用同一会话）。
    fn video_is_active(&self) -> bool {
        !self
            .video_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    fn video_snapshot_live(&self) -> Option<sonora_core::video::Snapshot> {
        if !self.video_is_active() {
            return None;
        }
        let engine = self.video_engine_arc()?;
        let snapshot = engine.snapshot.lock().ok()?.clone();
        if snapshot.session.is_empty() {
            None
        } else {
            Some(snapshot)
        }
    }

    /// 视频接管音频输出（原版 playVideo → playbackAction owner-on）：
    /// 记下当前音频曲目/播放态（首次接管时，切换视频不覆盖），然后暂停本地音频，
    /// 避免视频与歌曲同时出声。视频期间播放条改用视频状态（见 video_overlay_state）。
    fn video_claim_audio(&self) {
        {
            let mut slot = self
                .video_audio_resume
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                let state = self
                    .engine
                    .state
                    .lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                *slot = Some((
                    state
                        .track
                        .as_ref()
                        .map(|track| track.id.clone())
                        .unwrap_or_default(),
                    state.playing,
                ));
            }
        }
        self.engine.send(EngineCommand::Pause);
    }

    /// 清掉音频交接上下文（切回绑定歌曲 / 明确放弃视频时）。
    fn video_audio_forget(&self) {
        self.video_audio_resume
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// 释放音频输出：若视频开始前音频正在播放且曲目未变，恢复播放（owner-off + resume）。
    fn video_release_audio(&self) {
        let ctx = self
            .video_audio_resume
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some((id, was_playing)) = ctx {
            if was_playing && !id.is_empty() && self.playing_id().as_deref() == Some(id.as_str()) {
                self.engine.send(EngineCommand::Resume);
            }
        }
    }

    /// 打开视频失败时回滚音频接管（原版 playVideo catch 里 resume）。
    fn video_abort_audio(&self) {
        self.video_release_audio();
    }

    /// 视频当前绑定的歌曲 id（无会话 / 未绑定为 None）。
    fn video_bound_id(&self) -> Option<String> {
        self.video_snapshot_live().and_then(|snapshot| snapshot.bound_id)
    }

    /// 手动开播音频时视频立即让位：结束会话并收起内嵌页 / 应用内小窗 / 独立小窗，
    /// 丢弃视频前的音频恢复上下文（不再 Resume 旧歌，新歌接管共享播放条）。
    /// 手动播放必须切到音乐列表进行，页面通常不在视频内嵌页；极端情况仍停在
    /// 内嵌页（view 10）时退回音乐库，避免停在已关闭的视频页。
    fn video_kick_for_audio(self: &Arc<Self>) {
        if !self.video_is_active() {
            return;
        }
        self.video_stop(false);
        self.video_audio_forget();
        if self.ui.get_current_view() == 10 {
            self.ui.set_current_view(0);
            self.refresh_view(0);
        }
    }

    /// 手动播放入口统一前置（瞬时生效）：
    /// - 视频存活且手动播的正是视频绑定歌曲 → 走「切回对应歌曲」（`video_to_audio`，
    ///   延续视频进度与暂停态，等同关闭键左侧的切换钮）；返回 true 由调用方直接 return；
    /// - 其它歌曲 → 先把视频踢掉，再由调用方正常 `Play` 新歌。
    fn video_yield_for_audio(self: &Arc<Self>, target_id: &str) -> bool {
        if !self.video_is_active() {
            return false;
        }
        if self.video_bound_id().as_deref() == Some(target_id) {
            self.video_to_audio();
            return true;
        }
        self.video_kick_for_audio();
        false
    }

    /// 底部播放条 / 托盘 / 媒体键 / 热键共用的播放开关：视频存活时控制视频，否则控制音频。
    fn transport_toggle(self: &Arc<Self>) {
        if self.video_is_active() {
            self.video_toggle();
        } else {
            self.engine.send(EngineCommand::Toggle);
        }
    }

    /// 上一首 / 下一首：视频存活时在入库 MV 队列里切视频，否则切音频队列。
    fn transport_step(self: &Arc<Self>, direction: i32) {
        if self.video_is_active() {
            self.video_step(direction);
        } else if direction >= 0 {
            self.engine.send(EngineCommand::Next);
        } else {
            self.engine.send(EngineCommand::Prev);
        }
    }

    /// 播放条 / 托盘 / 歌词状态在视频会话期间改为反映视频
    /// （对应原版 videoPlayerState(audio)：以音频状态为底，覆盖当前曲目与进度/播放/音量/倍速）。
    fn video_overlay_state(&self, base: &PlayerState) -> Option<PlayerState> {
        let snapshot = self.video_snapshot_live()?;
        let tracks = self.tracks();
        let bound = snapshot
            .bound_id
            .as_ref()
            .and_then(|id| tracks.iter().find(|track| &track.id == id));
        let cover_path = {
            let covers = self
                .video_covers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            covers
                .get(&snapshot.id)
                .filter(|path| path.is_file())
                .map(|path| path.to_string_lossy().into_owned())
                .or_else(|| bound.and_then(|track| track.cover_path.clone()))
        };
        let duration_ms = (snapshot.duration.max(0.0) * 1000.0).round() as u64;
        let track = Track {
            id: snapshot.id.clone(),
            path: snapshot.path.clone(),
            title: snapshot.title.clone(),
            artist: bound
                .map(|track| track.artist.clone())
                .unwrap_or_else(|| "视频".into()),
            album: bound.map(|track| track.album.clone()).unwrap_or_default(),
            album_artist: bound
                .map(|track| track.album_artist.clone())
                .unwrap_or_default(),
            format: "VIDEO".into(),
            cover_path,
            supported: true,
            duration_ms,
            ..Default::default()
        };
        let mut state = base.clone();
        state.track = Some(track);
        state.playing = !snapshot.paused && !snapshot.ended;
        state.position_ms = (snapshot.position.max(0.0) * 1000.0).round() as u64;
        state.duration_ms = duration_ms;
        state.volume = snapshot.volume;
        state.muted = snapshot.muted;
        state.speed = snapshot.speed;
        state.notice = snapshot.error.clone();
        state.status = if !snapshot.ready {
            "loading".into()
        } else if snapshot.paused {
            "paused".into()
        } else {
            "playing".into()
        };
        Some(state)
    }

    /// 视频中切上一首/下一首（原版 videoAction prev/next：仅在入库 MV 的队列里切视频）。
    fn video_step(self: &Arc<Self>, direction: i32) {
        let Some(snapshot) = self.video_snapshot_live() else {
            return;
        };
        if !snapshot.indexed {
            return;
        }
        let videos = self
            .videos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let ids: Vec<String> = videos
            .iter()
            .filter(|video| video.available)
            .map(|video| video.video.id.clone())
            .collect();
        let Some(index) = ids.iter().position(|id| id == &snapshot.id) else {
            return;
        };
        let next = index as i32 + direction;
        if next < 0 || next as usize >= ids.len() {
            return;
        }
        *self.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ids[next as usize].clone());
        self.mv_play();
    }

    fn video_engine_arc(&self) -> Option<Arc<VideoEngine>> {
        self.video_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
    }

    fn video_snapshot_now(&self) -> Option<sonora_core::video::Snapshot> {
        self.video_engine_arc()
            .and_then(|engine| engine.snapshot.lock().ok().map(|s| s.clone()))
    }

    /// 字幕 / 画面偏好同步到内嵌视频页控件（S016）。
    fn sync_video_pref_ui_with(&self, prefs: &sonora_core::video_settings::VideoSettings) {
        let ui = &self.ui;
        if ui.get_video_subtitles_on() != prefs.subtitles {
            ui.set_video_subtitles_on(prefs.subtitles);
        }
        if (ui.get_video_subtitle_size() - prefs.subtitle_size as f32).abs() > 0.01 {
            ui.set_video_subtitle_size(prefs.subtitle_size as f32);
        }
        let color = hex_color(&prefs.subtitle_color);
        if ui.get_video_subtitle_color() != color {
            ui.set_video_subtitle_color(color);
        }
        let fit: slint::SharedString = prefs.fit.clone().into();
        if ui.get_video_fit() != fit {
            ui.set_video_fit(fit);
        }
    }

    fn sync_video_pref_ui(&self) {
        let prefs = Settings::load(&self.db).video;
        self.sync_video_pref_ui_with(&prefs);
    }

    /// 修改单条视频偏好：先把运行时音量/静音/倍速写回设置，避免推 preferences
    /// 时把当前正在播放的控制值带回旧值；落盘后同步 UI 并通知内核应用。
    fn update_video_preferences(
        &self,
        change: impl FnOnce(&mut sonora_core::video_settings::VideoSettings),
    ) {
        let mut settings = Settings::load(&self.db);
        if let Some(snapshot) = self.video_snapshot_now() {
            settings.video.volume = snapshot.volume;
            settings.video.muted = snapshot.muted;
            settings.video.speed = snapshot.speed;
        }
        change(&mut settings.video);
        if settings.video.validate().is_err() {
            return;
        }
        if let Ok(video) = serde_json::to_value(&settings.video) {
            if let Err(error) = self.db.patch_json_object_setting(
                "app_settings",
                &serde_json::json!({"video": video}),
            ) {
                eprintln!("视频设置写入失败：{error}");
            }
        }
        self.sync_video_pref_ui_with(&settings.video);
        if let Ok(value) = serde_json::to_value(&settings.video) {
            self.vw_control("preferences", value);
        }
    }

    fn video_toggle_subtitles(&self) {
        self.update_video_preferences(|p| p.subtitles = !p.subtitles);
    }

    fn video_set_subtitle_size(&self, value: f32) {
        let size = (value.round() as i32).clamp(16, 72) as u32;
        self.update_video_preferences(|p| p.subtitle_size = size);
    }

    fn video_cycle_subtitle_color(&self) {
        const COLORS: [&str; 8] = [
            "#ffffff", "#ffe66d", "#7fe3c2", "#69e4ff", "#ffb4d5", "#ff9b7a", "#c9a66f", "#000000",
        ];
        self.update_video_preferences(|p| {
            let idx = COLORS
                .iter()
                .position(|c| c.eq_ignore_ascii_case(p.subtitle_color.as_str()))
                .map(|i| (i + 1) % COLORS.len())
                .unwrap_or(1);
            p.subtitle_color = COLORS[idx].into();
        });
    }

    /// 画面比例下拉：显式选 "contain" / "cover" / "fill"（原版 select#video-fit 的 change 事件）。
    fn video_set_fit(&self, value: &str) {
        let fit = match value {
            "contain" => "contain",
            "cover" => "cover",
            "fill" => "fill",
            _ => return,
        };
        self.update_video_preferences(|p| p.fit = fit.into());
    }

    /// 「为歌曲与此 MV 关联字幕…」（仅入库且已绑定歌曲时显示）：写 video_subtitles，
    /// 有内嵌字幕时沿用内嵌，否则立即加载外挂字幕（与 video-playback.js 同口径）。
    fn video_associate_subtitle(&self) {
        let Some((engine, snapshot)) =
            self.video_engine_arc().zip(self.video_snapshot_now())
        else {
            return;
        };
        if snapshot.session.is_empty() {
            return;
        }
        let Some(bound) = snapshot.bound_id.clone().filter(|_| snapshot.indexed) else {
            self.notify("请先绑定入库 MV 与歌曲");
            return;
        };
        let dialog = dialog_dirs::dialog(&self.db, dialog_dirs::VIDEO_SUBTITLE)
            .set_title("关联视频字幕")
            .add_filter("字幕", &["srt", "ass"]);
        let Some(path) = dialog.pick_file() else {
            return;
        };
        let text = path.to_string_lossy().into_owned();
        if sonora_core::video::check_subtitle(&text).is_err() {
            self.notify("请选择存在的 SRT 或 ASS 字幕文件");
            return;
        }
        match self
            .db
            .statistics
            .bind_video_subtitle(&snapshot.id, &bound, Some(&text))
        {
            Ok(()) => {
                dialog_dirs::remember(&self.db, dialog_dirs::VIDEO_SUBTITLE, &path);
                self.update_video_preferences(|p| p.subtitles = true);
                let has_embedded = snapshot
                    .tracks
                    .iter()
                    .any(|track| track.kind == "sub" && !track.external);
                if has_embedded {
                    self.notify("已关联外挂字幕；当前优先使用内嵌字幕");
                } else {
                    let _ = engine.control(Control {
                        session: snapshot.session.clone(),
                        action: "subtitle-file".into(),
                        value: serde_json::json!(text),
                    });
                    *self
                        .video_tracks_key
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = String::new();
                    self.notify("已关联此歌曲与 MV 的外挂字幕");
                }
            }
            Err(error) => self.notify(format!("关联字幕失败：{error}").as_str()),
        }
    }

    /// 画面菜单「用当前帧做封面」：把内核最新帧按当前旋转角存成自定义 MV 封面（S016）。
    fn video_set_cover(&self) {
        let Some(engine) = self.video_engine_arc() else {
            return;
        };
        let Some(snapshot) = self.video_snapshot_now() else {
            return;
        };
        if snapshot.session.is_empty() {
            return;
        }
        let frame = engine.surface.frame();
        match video_shots::save_frame_cover(
            &self.data_dir,
            Path::new(&snapshot.path),
            &frame,
            snapshot.rotation,
        ) {
            Ok(path) => {
                self.video_covers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(snapshot.id.clone(), path);
                self.refresh_mv();
                self.notify("已把当前帧设为 MV 封面");
            }
            Err(error) => self.notify(format!("设置封面失败：{error}").as_str()),
        }
    }

    /// 画面菜单「恢复自动封面」：删除自定义封面并回到缓存 / 自动抽帧。
    fn video_reset_cover(&self) {
        let Some(snapshot) = self.video_snapshot_now() else {
            return;
        };
        let video = Path::new(&snapshot.path);
        video_shots::reset_custom_cover(&self.data_dir, video);
        let auto = video_shots::cover(&self.data_dir, video);
        {
            let mut covers = self
                .video_covers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(path) = auto {
                covers.insert(snapshot.id.clone(), path);
            } else {
                covers.remove(&snapshot.id);
            }
        }
        self.refresh_mv();
        self.notify("已恢复自动封面");
    }

    /// 画面菜单「旋转 90°」：读当前角度再 +90（内核自己取模）。
    fn video_rotate(&self) {
        let rotation = self
            .video_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|engine| engine.snapshot.lock().ok().map(|s| s.rotation))
            .unwrap_or(0);
        self.vw_control("rotate", serde_json::json!((rotation + 90) % 360));
    }

    /// 标题条「音乐」钮：结束视频，回到它绑定的歌曲（原版 #video-to-audio / switchVideoToAudio）。
    /// S024：进度延续——视频播到 1:22，歌曲也从 1:22 开始（并按曲目时长封顶），暂停态同样延续。
    fn video_to_audio(self: &Arc<Self>) {
        let snapshot = self
            .video_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|engine| engine.snapshot.lock().ok().map(|s| s.clone()));
        let Some(snapshot) = snapshot else {
            return;
        };
        let Some(id) = snapshot.bound_id.clone() else {
            return;
        };
        let position_ms = (snapshot.position.max(0.0) * 1000.0).round() as u64;
        let playing = !snapshot.paused;
        // 原版：duration ? min(position, max(0, duration - 20)) : position
        let duration = self
            .tracks()
            .iter()
            .find(|track| track.id == id)
            .map(|track| track.duration_ms)
            .unwrap_or(0);
        let target = if duration > 0 {
            position_ms.min(duration.saturating_sub(20))
        } else {
            position_ms
        };
        self.video_stop(false);
        // 切回歌曲不再恢复旧音频，直接按视频进度播放绑定歌曲
        self.video_audio_forget();
        // 原版 switchVideoToAudio 结束视频后 navigate("library")：回音乐库并播放绑定歌曲
        self.ui.set_current_view(0);
        self.refresh_view(0);
        self.play_ids_at(vec![id], target, playing);
    }

    /// S025：播放条曲名右侧「播放此歌曲的 MV」——找当前曲目绑定的可用 MV，
    /// 暂停本地音频后按当前播放进度/播放态打开内嵌视频页（原版 switchAudioToVideo → playVideo syncFromAudio）。
    fn open_now_mv(self: &Arc<Self>) {
        let state = self.player_state();
        let Some(track) = state.track.clone() else {
            return;
        };
        let video = {
            let videos = self
                .videos
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            videos
                .iter()
                .find(|video| {
                    video.available && video.track_ids.iter().any(|id| id == &track.id)
                })
                .cloned()
        };
        let Some(video) = video else {
            self.notify("这首歌曲还没有可用 MV");
            return;
        };
        // 音频 → 视频交棒：MV 从音频当前进度接着放（原版渐进语义）
        self.play_mv_video(&video, Some(track.id), Some(state.position_ms), !state.playing);
    }

    fn clear_temp_video_queue(&self) {
        self.temp_video_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Ctrl+O 临时打开视频（不写视频库）：直接交给内核按路径播放，指纹由内核
    /// 工作线程自己算，UI 线程不再同步读完整文件哈希。
    fn play_temp_video(self: &Arc<Self>, path: PathBuf) {
        let title = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "视频".into());
        let meta = path.metadata().ok();
        let video = VideoStatus {
            video: VideoEntry {
                id: String::new(),
                title: title.clone(),
                path: path.to_string_lossy().into_owned(),
                file_size: meta.as_ref().map_or(0, |m| m.len()),
                modified_ms: meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
                indexed_at: sonora_core::util::now_unix(),
            },
            available: true,
            track_ids: Vec::new(),
        };
        self.play_video_entry(&video, None, None, false);
    }

    /// 临时打开一批视频：第一支立即播放，其余进队列，播完自动接下一支。
    fn play_temp_videos(self: &Arc<Self>, paths: Vec<PathBuf>) {
        let mut iter = paths.into_iter().filter(|p| sonora_core::video::is_video(p));
        let Some(first) = iter.next() else {
            self.notify("请选择有效的视频文件");
            return;
        };
        {
            let mut queue = self
                .temp_video_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            queue.clear();
            queue.extend(iter);
        }
        self.play_temp_video(first);
    }

    /// S134：统一 MV 播放入口（当前播放渐进 / 右键直接播放共用）。
    fn play_mv_video(
        self: &Arc<Self>,
        video: &VideoStatus,
        bound_track_id: Option<String>,
        start_ms: Option<u64>,
        paused: bool,
    ) {
        // 从视频库打开的 MV 会打断临时播放队列。
        self.clear_temp_video_queue();
        self.play_video_entry(video, bound_track_id, start_ms, paused);
    }

    /// 实际打开内核会话：调用方负责区分 MV 库播放与 Ctrl+O 临时播放。
    fn play_video_entry(
        self: &Arc<Self>,
        video: &VideoStatus,
        bound_track_id: Option<String>,
        start_ms: Option<u64>,
        paused: bool,
    ) {
        let Some(engine) = self.engine_for() else {
            return;
        };
        if self.video_is_active() {
            self.video_stop(false);
        }
        // 音频交棒给视频：记上下文并暂停本地音频（原版 owner-on）
        self.video_claim_audio();
        let generation = self
            .video_gen
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let open = Open {
            path: video.video.path.clone(),
            title: video.video.title.clone(),
            bound_id: bound_track_id,
            start_ms,
            paused,
            generation,
        };
        match engine.open(open) {
            Ok(snapshot) => {
                *self
                    .video_session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = snapshot.session.clone();
                self.video_serial
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                self.video_visible
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.video_embedded
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(window) = self
                    .video_window
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    window.hide().ok();
                }
                self.video_enter_embedded(video.video.title.as_str(), &snapshot);
            }
            Err(error) => {
                self.video_abort_audio();
                self.notify(format!("视频打开失败：{error}").as_str());
            }
        }
    }

    fn video_select_audio(&self, id: i32) {
        self.vw_control("audio", serde_json::json!(id as i64));
    }

    /// 轨道快照（音轨 / 字幕轨的 id + 选中态），验收与诊断用。
    fn video_track_snapshot(&self) -> Vec<(String, i64, bool)> {
        self.video_engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|engine| engine.snapshot.lock().ok().map(|s| s.clone()))
            .map(|snapshot| {
                snapshot
                    .tracks
                    .iter()
                    .filter(|t| t.kind == "audio" || t.kind == "sub")
                    .map(|t| (t.kind.clone(), t.id, t.selected))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn video_select_subtitle(&self, id: i32) {
        self.vw_control("subtitle", serde_json::json!(id as i64));
    }

    /// video.010：加载外挂字幕（SRT / ASS）。内核 check_subtitle 会把关，
    /// 无效路径给明确提示；成功后下一帧重建轨道列表（sub-add 会多出一条外挂轨）。
    fn video_load_subtitle(&self) {
        let session = self
            .video_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if session.is_empty() {
            return;
        }
        let dialog = dialog_dirs::dialog(&self.db, dialog_dirs::VIDEO_SUBTITLE)
            .set_title("加载字幕")
            .add_filter("字幕", &["srt", "ass"]);
        let Some(path) = dialog.pick_file() else {
            return;
        };
        let text = path.to_string_lossy().into_owned();
        if sonora_core::video::check_subtitle(&text).is_err() {
            self.notify("请选择存在的 SRT 或 ASS 字幕文件");
            return;
        }
        let engine = {
            let slot = self
                .video_engine
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            slot.as_ref().cloned()
        };
        let Some(engine) = engine else {
            return;
        };
        match engine.control(Control {
            session,
            action: "subtitle-file".into(),
            value: serde_json::json!(text),
        }) {
            Ok(_) => {
                dialog_dirs::remember(&self.db, dialog_dirs::VIDEO_SUBTITLE, &path);
                self.update_video_preferences(|p| p.subtitles = true);
                *self
                    .video_tracks_key
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = String::new();
            }
            Err(error) => self.notify(format!("字幕加载失败：{error}").as_str()),
        }
    }

    /// 内嵌页画面尺寸上报：只有内嵌页占着画面时才改内核缓冲（避免与独立小窗互抢）。
    fn video_report_surface(&self, width: f32, height: f32) {
        if !self
            .video_embedded
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let size = (width.max(0.0).round() as u32, height.max(0.0).round() as u32);
        if size.0 < 16 || size.1 < 16 {
            return;
        }
        let mut slot = self
            .video_surface
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if *slot == size {
            return;
        }
        *slot = size;
        drop(slot);
        self.vw_control(
            "surface",
            serde_json::json!({ "width": size.0, "height": size.1 }),
        );
    }

    /// 33ms 定时器：把内核帧与播放状态推到主窗内嵌页（小窗在用画面时这段是空的）。
    fn video_paint_embedded(self: &Arc<Self>, engine: &Arc<VideoEngine>) {
        let snapshot = match engine.snapshot.lock() {
            Ok(snapshot) => snapshot.clone(),
            Err(_) => return,
        };
        // Ctrl+O 多选的临时播放队列：当前视频自然播完后自动接下一支。
        if snapshot.ended && !snapshot.session.is_empty() {
            let next = self
                .temp_video_queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front();
            if let Some(next) = next {
                self.play_temp_video(next);
                return;
            }
        }
        // 先比序号再构造 Image：暂停或序号未变时不再重复整帧拷贝 + 旋转 + alpha 修正。
        // 与小窗消费端（video.011 分发）的顺序保持一致。
        let frame = engine.surface.frame();
        if frame.len() > 16 {
            let serial = video_frame_serial(&frame).unwrap_or(0);
            let key = video_frame_key(serial, snapshot.rotation);
            if self
                .video_serial
                .swap(key, std::sync::atomic::Ordering::Relaxed)
                != key
            {
                if let Some(image) = video_frame_image(&frame, snapshot.rotation) {
                    self.ui.set_video_frame(image);
                }
            }
        }
        let ui = &self.ui;
        ui.set_video_play_paused(snapshot.paused);
        ui.set_video_play_position(snapshot.position as f32);
        ui.set_video_play_duration(snapshot.duration as f32);
        ui.set_video_play_time(
            format!(
                "{} / {}",
                fmt_ms((snapshot.position.max(0.0) * 1000.0) as u64),
                fmt_ms((snapshot.duration.max(0.0) * 1000.0) as u64)
            )
            .into(),
        );
        // 播放器控件状态（音量 / 静音 / 倍速 / 是否绑定歌曲）：值变了才写，避免每帧脏属性
        if (ui.get_video_play_volume() - snapshot.volume as f32).abs() > 0.001 {
            ui.set_video_play_volume(snapshot.volume as f32);
            ui.set_video_play_volume_percent(
                format!("{}%", (snapshot.volume * 100.0).round() as i32).into(),
            );
        }
        if ui.get_video_play_muted() != snapshot.muted {
            ui.set_video_play_muted(snapshot.muted);
        }
        if (ui.get_video_play_speed() - snapshot.speed as f32).abs() > 0.001 {
            ui.set_video_play_speed(snapshot.speed as f32);
            ui.set_video_play_speed_label(Self::video_speed_label(snapshot.speed).into());
        }
        if ui.get_video_play_bound() != snapshot.bound_id.is_some() {
            ui.set_video_play_bound(snapshot.bound_id.is_some());
        }
        if self
            .video_visible
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            ui.set_video_play_status("正在小窗播放，关掉小窗可收回主窗".into());
        } else if let Some(error) = snapshot.error.as_deref() {
            ui.set_video_play_status(error.into());
        } else {
            ui.set_video_play_status("".into());
        }
        if !snapshot.ready {
            return;
        }
        // 轨道列表只在内容变化时重建（33ms 一帧不能每次建 VecModel）
        let (audio, subtitle, hint) = video_track_rows(&snapshot);
        // 字幕面板的当前轨道名 / 「关联字幕」入口显隐（S016）
        let current_label = subtitle
            .iter()
            .find(|row| row.selected)
            .map(|row| row.label.to_string())
            .unwrap_or_else(|| "关闭".into());
        if ui.get_video_subtitle_current().to_string() != current_label {
            ui.set_video_subtitle_current(current_label.into());
        }
        let can_associate = snapshot.indexed && snapshot.bound_id.is_some();
        if ui.get_video_can_associate_subtitle() != can_associate {
            ui.set_video_can_associate_subtitle(can_associate);
        }
        let key = format!("{audio:?}|{subtitle:?}");
        {
            let mut slot = self
                .video_tracks_key
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *slot == key {
                return;
            }
            *slot = key;
        }
        ui.set_video_audio_tracks(slint::ModelRc::from(std::rc::Rc::new(
            VecModel::from(audio),
        )));
        ui.set_video_subtitle_tracks(slint::ModelRc::from(std::rc::Rc::new(
            VecModel::from(subtitle),
        )));
        ui.set_video_subtitle_hint(hint.into());
    }

    /// 切视图时刷新对应列表（数据量小，直接读一次统计库）。
    /// 切到一级分页（侧栏点击 / 详情返回 / 历史返回共用）：
    /// 离开歌单详情清上下文并重建侧栏歌单高亮；离开专辑/歌手详情清空返回历史；
    /// 内嵌视频页（10）离页自动收进应用内小窗。
    fn navigate_view(self: &Arc<Self>, view: i32) {
        // S232：任何一级分页导航都收起听歌页覆盖层（含全屏封面）。
        // collapse_listening 幂等且只在真的处于听歌/全屏时动窗口，直接调用即可——
        // 全屏封面存在但 listening 尚未置位（调试钩子、时序边界）时也能兜住。
        self.collapse_listening();
        // 程序内导航（详情页返回历史等）也要写回 current-view：.slint 侧的侧栏点击
        // 会先改 root.current-view 再 navigate，而返回历史直接调这里，不写会停在 9 不动（S053）。
        if self.ui.get_current_view() != view {
            self.ui.set_current_view(view);
        }
        // 离开歌单详情（9）时清掉上下文，避免「导出」按钮留在过期歌单上；
        // 同时重建侧栏歌单行（active 全清），防切到其它分页后歌单高亮残留
        if view != 9 {
            let had = self
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .is_some();
            if had {
                self.load_playlists();
            }
            // 主动切到其它分页＝新的浏览起点：详情返回历史作废（S054）
            self.current_collection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            self.entity_history
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        // 从内嵌视频页（10）切到应用内其它分页：不结束会话，自动收进应用内小窗
        // 继续播放（原版 view-changed → setVideoMini，用户点侧栏/返回不会打断视频）。
        // 已是应用内小窗时继续其余导航，不重复处理；独立小窗（video_visible）不归这里管。
        if view != 10
            && self
                .video_embedded
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            if self
                .video_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            {
                self.video_stop(true);
            } else {
                self.video_enter_mini();
            }
        } else if view == 10 && self.ui.get_video_mini() {
            // 其它入口直接回到视频页：收起应用内小窗
            self.ui.set_video_mini(false);
            *self
                .video_surface
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = (0, 0);
        }
        self.refresh_view(view);
    }

    fn refresh_view(&self, view: i32) {
        match view {
            0 => {
                // 音乐库：换回该分类记住的搜索词与排序（原版 showCollection 的恢复逻辑）
                self.sync_sort_ui(Collection::All);
                self.restore_library_query(view);
                self.refresh_library(0);
            }
            1 => {
                let period = self
                    .rank_period
                    .load(std::sync::atomic::Ordering::Relaxed);
                let metric = self
                    .rank_metric
                    .load(std::sync::atomic::Ordering::Relaxed);
                // 本周榜单的次数取自 play_events 聚合，不是 track_stats 快照。
                let week_counts: std::collections::HashMap<String, u64> = if period == 1 {
                    let local = sonora_core::util::now_unix() + 8 * 3600;
                    let day = local.div_euclid(86400);
                    let monday = day - (day + 3).rem_euclid(7);
                    let since = monday * 86400 - 8 * 3600;
                    self.db
                        .statistics
                        .ranking(Some(since))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|row| (row.id, row.play_count as u64))
                        .collect()
                } else {
                    std::collections::HashMap::new()
                };
                let stats = self.stats();
                let order = self.rank_order();
                let track_snapshot = self.tracks();
                let durations: std::collections::HashMap<&str, u64> = track_snapshot
                    .iter()
                    .map(|t| (t.id.as_str(), t.duration_ms))
                    .collect();
                let mut rows = self.rows_of(&order, None);
                for row in rows.iter_mut() {
                    let plays: u64 = if period == 1 {
                        week_counts.get(row.id.as_str()).copied().unwrap_or(0)
                    } else {
                        stats.get(row.id.as_str()).map(|s| s.play_count as u64).unwrap_or(0)
                    };
                    row.aux = if metric == 1 {
                        let duration = durations
                            .get(row.id.as_str())
                            .copied()
                            .unwrap_or(0);
                        fmt_ms(plays.saturating_mul(duration))
                    } else {
                        format!("{plays} 次")
                    }
                    .into();
                }
                self.ui.set_rank_count(format!("{} 首", rows.len()).into());
                self.ui.set_rank_rows(ModelRc::new(VecModel::from(rows)));
            }
            2 => {
                // MV 页：读一次视频索引，封面/分辨率由后台线程补齐后再刷。
                self.refresh_mv();
            }
            6 => {
                // 我喜欢 = 曲库过滤视图（搜索 / 排序各自记忆），行与专辑 / 歌手网格一并重建。
                self.sync_sort_ui(Collection::Favorites);
                self.restore_library_query(6);
                self.refresh_library(6);
            }
            7 => {
                // 最近播放 = 曲库过滤视图（默认排序按最近播放在前）。
                self.sync_sort_ui(Collection::Recent);
                self.restore_library_query(7);
                self.refresh_library(7);
                let snapshot = self.tracks();
                // 「视频」页签：video_history 按 last_played 倒序，元数据取视频索引。
                // 封面/分辨率沿用 MV 页后台补齐的缓存，不在 UI 线程重新抽帧。
                let history = self.db.statistics.video_history().unwrap_or_default();
                let index = self.videos.read().map(|g| g.clone()).unwrap_or_default();
                let by_id: std::collections::HashMap<&str, &VideoStatus> = index
                    .iter()
                    .map(|v| (v.video.id.as_str(), v))
                    .collect();
                let cover_images: std::collections::HashMap<String, slint::Image> = {
                    let guard = self.video_covers.lock().unwrap_or_else(|e| e.into_inner());
                    guard
                        .iter()
                        .filter_map(|(id, path)| {
                            slint::Image::load_from_path(path).ok().map(|img| (id.clone(), img))
                        })
                        .collect()
                };
                let res = {
                    let guard = self.video_res.lock().unwrap_or_else(|e| e.into_inner());
                    guard.clone()
                };
                let track_titles: std::collections::HashMap<&str, &str> = snapshot
                    .iter()
                    .map(|t| (t.id.as_str(), t.title.as_str()))
                    .collect();
                let mut entries: Vec<(&VideoResume, &VideoStatus)> = history
                    .iter()
                    .filter_map(|h| by_id.get(h.id.as_str()).map(|v| (h, *v)))
                    .collect();
                entries.sort_by(|a, b| b.0.last_played.cmp(&a.0.last_played));
                let video_rows: Vec<MvRow> = entries
                    .iter()
                    .map(|item| {
                        let (h, v) = *item;
                        let id = v.video.id.as_str();
                        let (width, height) = res.get(id).copied().unwrap_or((0, 0));
                        let bound = v
                            .track_ids
                            .first()
                            .and_then(|id| track_titles.get(id.as_str()).copied())
                            .unwrap_or("");
                        let progress = if h.duration_ms > 0 {
                            (h.position_ms as f32 / h.duration_ms as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let status = if !v.available {
                            "文件失效"
                        } else if h.completed {
                            "已播放完成"
                        } else {
                            "可续播"
                        };
                        MvRow {
                            id: id.into(),
                            path: v.video.path.clone().into(),
                            title: v.video.title.clone().into(),
                            bound: bound.into(),
                            meta: if h.duration_ms > 0 {
                                fmt_ms(h.duration_ms)
                            } else {
                                String::new()
                            }
                            .into(),
                            status: status.into(),
                            badge: Self::quality_tier(width, height).into(),
                            cover: cover_images.get(id).cloned().unwrap_or_default(),
                            progress,
                            progress_text: format!(
                                "续播 {} / {}",
                                fmt_ms(h.position_ms),
                                fmt_ms(h.duration_ms)
                            )
                            .into(),
                            available: v.available,
                            pos: 0,
                        }
                    })
                    .collect();
                self.ui
                    .set_recent_video_count(format!("{} 个 MV", video_rows.len()).into());
                self.ui
                    .set_recent_video_rows(ModelRc::new(VecModel::from(video_rows)));
            }
            _ => {}
        }
    }

    fn order_for_view(&self, view: i32) -> Vec<String> {
        if view == 9 {
            // 集合详情页：按当前展示的行顺序取 id
            let rows = self.ui.get_collection_rows();
            return (0..rows.row_count())
                .filter_map(|index| rows.row_data(index))
                .map(|row| row.id.to_string())
                .collect();
        }
        match view {
            1 => self.rank_order(),
            // 0 / 6 / 7：显示顺序就是队列（搜索 / 排序之后的那一份）
            _ => self.library_ids(view),
        }
    }

    /// 按显示顺序播放：队列只留可播曲目，下标按过滤后的位置（原版 playFrom）。
    /// 点到不支持格式时只提示，不出声也不改队列。
    /// 命令行 / 文件关联打开媒体文件（P1 修复 R2-06：文件关联注册了 "%1"
    /// 但启动逻辑从不消费，双击音乐文件只开窗不播放）。
    /// 音频：曲库已有的直接播放；新文件后台导入（scan_files）完成后自动播放。
    /// 视频 / 文件夹：走拖拽导入的同一套分派（spawn_drop_import）。
    fn open_media_paths(self: &Arc<Self>, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let snapshot = self.tracks();
        let mut lib_ids: Vec<String> = Vec::new();
        let mut new_audio: Vec<PathBuf> = Vec::new();
        let mut others: Vec<PathBuf> = Vec::new();
        for path in paths {
            if let Some(track) = snapshot
                .iter()
                .find(|t| Path::new(&t.path) == path.as_path())
                .cloned()
            {
                lib_ids.push(track.id);
            } else if sonora_core::util::is_audio_file(&path) {
                new_audio.push(path);
            } else {
                // 视频与文件夹交给拖拽导入的同一套分派。
                others.push(path);
            }
        }
        if !lib_ids.is_empty() {
            self.play_from(lib_ids, 0);
        }
        if !new_audio.is_empty() {
            // 只捕获 Send 组件（App 持 Slint 句柄不能跨线程）。
            let db = self.db.clone();
            let reload = self.reload_flag.clone();
            let pending_play = self.pending_audio_play.clone();
            let covers = self.data_dir.join("covers");
            let files = new_audio;
            std::thread::spawn(move || {
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let options = library::ScanOptions {
                    quality_merge: Settings::load(&db).auto_quality_merge,
                    owned_dir: None,
                };
                let _ = library::scan_files(&db, &files, &covers, options, &|_, _, _| {}, &cancel);
                reload.store(true, std::sync::atomic::Ordering::Relaxed);
                // 导入完成后自动播放第一个成功入库的文件（单曲队列）。
                // 不直接发 Play：交给 UI 线程 tick 走统一播放入口（视频会话要先踢掉）。
                for path in &files {
                    let found = db.all_tracks().ok().and_then(|tracks| {
                        tracks
                            .into_iter()
                            .find(|t| Path::new(&t.path) == path.as_path())
                    });
                    if let Some(track) = found {
                        if track.supported {
                            *pending_play.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(track.id.clone());
                        }
                        break;
                    }
                }
            });
        }
        if !others.is_empty() {
            let quality_merge = Settings::load(&self.db).auto_quality_merge;
            spawn_drop_import(
                others,
                self.db.clone(),
                self.data_dir.join("covers"),
                quality_merge,
                self.scan_state.clone(),
                self.reload_flag.clone(),
                self.videos.clone(),
                self.video_covers.clone(),
                self.video_res.clone(),
                self.mv_dirty.clone(),
                self.mv_status.clone(),
                self.data_dir.clone(),
            );
        }
    }

    /// 单实例转发：第二个实例把命令行媒体文件写进 `data/.open-files.json`，
    /// 运行中的实例由 tick 消费（P1 修复 R2-06：以前双击文件只会激活窗口）。
    fn tick_open_files(self: &Arc<Self>) {
        let path = self.data_dir.join(".open-files.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let _ = std::fs::remove_file(&path);
        let Ok(paths) = serde_json::from_str::<Vec<String>>(&text) else {
            return;
        };
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .collect();
        self.open_media_paths(paths);
    }

    fn play_from(self: &Arc<Self>, order: Vec<String>, index: usize) {
        let Some(id) = order.get(index) else {
            return;
        };
        let snapshot = self.tracks();
        let Some(track) = snapshot.iter().find(|t| &t.id == id).cloned() else {
            return;
        };
        if !track.supported {
            self.notify("该格式暂不支持播放");
            return;
        }
        // 手动开播：视频存活时立刻让位（绑定歌曲走切回，其它歌曲踢掉视频）
        if self.video_yield_for_audio(&track.id) {
            return;
        }
        let playable: Vec<String> = order
            .into_iter()
            .filter(|key| snapshot.iter().any(|t| &t.id == key && t.supported))
            .collect();
        let Some(position) = playable.iter().position(|key| *key == track.id) else {
            return;
        };
        self.engine.send(EngineCommand::Play {
            track: Box::new(track),
            queue: playable,
            index: position,
            start_ms: 0,
        });
    }

    /// 「播放全部」：从这个视图的第一首可播曲目开始（原版 #library-play-all）。
    fn play_all(self: &Arc<Self>, view: i32) {
        let order = self.order_for_view(view);
        let snapshot = self.tracks();
        let first = order
            .iter()
            .position(|id| snapshot.iter().any(|t| &t.id == id && t.supported));
        if let Some(index) = first {
            self.play_from(order, index);
        }
    }

    /// 「随机播放」：从当前列表里随机挑一首可播的当起点，队列仍是整份列表
    /// （后续顺序交给播放模式）。
    fn play_random(self: &Arc<Self>, view: i32) {
        let order = self.order_for_view(view);
        let snapshot = self.tracks();
        let playable: Vec<usize> = order
            .iter()
            .enumerate()
            .filter(|(_, id)| snapshot.iter().any(|t| t.id == **id && t.supported))
            .map(|(index, _)| index)
            .collect();
        if playable.is_empty() {
            return;
        }
        // xorshift：只是挑个起点，不需要密码学强度
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
        let mut x = seed;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.play_from(order, playable[(x % playable.len() as u64) as usize]);
    }

    // ---------- 批量勾选 / 收藏 / 定位 ----------

    /// 换到某个曲库分类时，把它记住的搜索词写回输入框（原版 collectionStates）。
    fn restore_library_query(&self, view: i32) {
        let collection = Collection::for_view(view);
        let query = self.lib().query[collection.index()].clone();
        if self.ui.get_library_query().as_str() != query {
            self.ui.set_library_query(query.into());
        }
    }

    fn set_library_query(&self, view: i32, query: &str) {
        let collection = Collection::for_view(view);
        let changed = {
            let mut lib = self.lib();
            let slot = &mut lib.query[collection.index()];
            let changed = slot != query;
            *slot = query.to_string();
            // 改搜索词即清勾选（原版 bindListSearch 的 apply）
            lib.selection.clear();
            changed
        };
        if changed {
            self.refresh_library(view);
        } else {
            self.sync_selection_rows(view);
        }
    }

    fn set_library_sort(&self, view: i32, index: i32) {
        let sort = SortKey::from_index(index);
        let patch = {
            let mut lib = self.lib();
            lib.sort[Collection::for_view(view).index()] = sort;
            // 换排序即清勾选（原版 #library-sort 的 change）
            lib.selection.clear();
            serde_json::json!({
                "all": lib.sort[Collection::All.index()].key(),
                "favorites": lib.sort[Collection::Favorites.index()].key(),
                "recent": lib.sort[Collection::Recent.index()].key(),
            })
        };
        // 排序偏好按分类落盘（原版 localStorage sonora.library-sorts）
        self.persist(&[("library_sorts", patch)]);
        self.sync_sort_ui(Collection::for_view(view));
        self.refresh_library(view);
    }

    fn toggle_library_column(&self, index: i32) {
        let patch = {
            let mut lib = self.lib();
            if let Some(column) = Column::ALL.get(index.max(0) as usize).copied() {
                if lib.columns.contains(&column) {
                    lib.columns.retain(|c| *c != column);
                } else {
                    lib.columns.push(column);
                }
            }
            serde_json::json!(lib.columns.iter().map(|c| c.key()).collect::<Vec<_>>())
        };
        // 可选列偏好落盘（原版 localStorage sonora.columns）
        self.persist(&[("library_columns", patch)]);
        self.sync_column_ui();
    }

    fn toggle_library_bulk(&self, view: i32) {
        {
            let mut lib = self.lib();
            lib.bulk = !lib.bulk;
            // 进出批量模式都清勾选（原版 #library-bulk 的 click）
            lib.selection.clear();
        }
        self.sync_selection_rows(view);
    }

    fn select_row(&self, view: i32, id: &str) {
        let view = self.library_view(view);
        self.lib().selection.toggle(id);
        self.sync_selection_rows(view);
    }

    /// Shift 单击：从锚点勾到这一行；keep=true 追加（复选框），否则替换范围（行本体）。
    fn select_row_range(&self, view: i32, id: &str, keep: bool) {
        let view = self.library_view(view);
        let listed = self.listed_ids(view);
        self.lib().selection.range_to(id, &listed, keep);
        self.sync_selection_rows(view);
    }

    /// 全选框：当前列表已全部覆盖就清掉这些行，否则整表勾上（原版 selectAll 的 change）。
    fn toggle_select_all(&self, view: i32) {
        let view = self.library_view(view);
        let listed = self.listed_ids(view);
        {
            let mut lib = self.lib();
            if !listed.is_empty() && listed.iter().all(|id| lib.selection.has(id)) {
                for id in &listed {
                    lib.selection.remove(id);
                }
            } else {
                lib.selection.replace_all(&listed);
            }
        }
        self.sync_selection_rows(view);
    }

    /// 清空批量勾选并同步行上的勾选态（换页签 / 换排序 / 搜索词变化后调用）。
    fn clear_selection(&self) {
        let view = self.library_view(self.ui.get_current_view());
        self.lib().selection.clear();
        self.sync_selection_rows(view);
    }

    /// 批量刷选：起点行到目标行之间全部设成 want。
    fn paint_selection(&self, view: i32, from: i32, to: i32, want: bool) {
        let view = self.library_view(view);
        let listed = self.listed_ids(view);
        let (low, high) = (from.min(to).max(0) as usize, (from.max(to) + 1).min(listed.len() as i32) as usize);
        {
            let mut lib = self.lib();
            for id in listed.iter().take(high).skip(low) {
                lib.selection.set(id, want);
            }
        }
        self.sync_selection_rows(view);
    }

    /// 勾选只对三个曲库分类有意义；别的视图一律落到音乐库。
    fn library_view(&self, view: i32) -> i32 {
        match view {
            6 | 7 => view,
            _ => 0,
        }
    }

    fn selected_ids(&self) -> Vec<String> {
        self.lib().selection.ids().to_vec()
    }

    /// 右键菜单作用到的曲目：批量模式下右键落在已勾选的多选上就是整批
    /// （原版 trackContextMenu 的 ids），否则就是右键的那一首。
    fn menu_ids(&self) -> Vec<String> {
        let Some((id, _)) = self
            .menu_ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return Vec::new();
        };
        let lib = self.lib();
        if lib.bulk && lib.selection.len() > 1 && lib.selection.has(&id) {
            lib.selection.ids().to_vec()
        } else {
            vec![id]
        }
    }

    /// S118：这批右键曲目里有多少首不可播（原版 feedback 的「跳过 N 首」）。
    fn count_unplayable(&self, ids: &[String]) -> usize {
        let snapshot = self.tracks();
        ids.iter()
            .filter(|id| {
                snapshot
                    .iter()
                    .find(|track| &track.id == *id)
                    .map(|track| !track.supported)
                    .unwrap_or(true)
            })
            .count()
    }

    /// 「播放选中的 N 首」：队列是这批选中曲目，从第一首可播的开始
    /// （原版 playFrom(selectedTracks, findIndex supported)）。
    fn play_ids(self: &Arc<Self>, ids: Vec<String>) {
        self.play_ids_at(ids, 0, true);
    }

    /// 同 play_ids，但从指定毫秒位置开始；`playing` 为假时起播后立刻暂停
    /// （S024：MV 切回绑定歌曲时延续视频进度与暂停状态，对应原版 switchVideoToAudio）。
    fn play_ids_at(self: &Arc<Self>, ids: Vec<String>, start_ms: u64, playing: bool) {
        let snapshot = self.tracks();
        let by_id: HashMap<&str, &Track> =
            snapshot.iter().map(|t| (t.id.as_str(), t)).collect();
        let members: Vec<Track> = ids
            .iter()
            .filter_map(|id| by_id.get(id.as_str()).map(|t| (*t).clone()))
            .collect();
        let Some(first) = members.iter().find(|t| t.supported) else {
            self.notify("选中的曲目都暂不支持播放");
            return;
        };
        let first_id = first.id.clone();
        // 手动开播：视频存活时立刻让位（绑定歌曲走切回，其它歌曲踢掉视频）
        if self.video_yield_for_audio(&first_id) {
            return;
        }
        let playable: Vec<String> = members
            .iter()
            .filter(|t| t.supported)
            .map(|t| t.id.clone())
            .collect();
        let Some(index) = playable.iter().position(|id| *id == first.id) else {
            return;
        };
        self.engine.send(EngineCommand::Play {
            track: Box::new(first.clone()),
            queue: playable,
            index,
            start_ms,
        });
        if !playing {
            self.engine.send(EngineCommand::Pause);
        }
    }

    /// 行尾收藏心：写统计库后只改这一行（各列表就地更新），喜欢页的成员变了才整表重建。
    fn set_favorite(&self, id: &str, favorite: bool) {
        let mut stats = self.db.stats(id).unwrap_or_default();
        if stats.favorite == favorite {
            return;
        }
        stats.favorite = favorite;
        if let Err(error) = self.db.upsert_stats(id, &stats) {
            self.notify(&format!("收藏写入失败：{error}"));
            return;
        }
        // 各列表里的同一首同步心形状态
        for model in [
            self.ui.get_tracks(),
            self.ui.get_fav_rows(),
            self.ui.get_recent_rows(),
            self.ui.get_collection_rows(),
            // S119：歌单 / 专辑 / 歌手详情页的可见行是 display 模型（比逻辑行多 hero 占位），
            // 只刷 collection_rows 时当前页的心形不更新，要切页才刷新
            self.ui.get_collection_display_rows(),
            self.ui.get_rank_rows(),
            self.ui.get_queue_rows(),
        ] {
            let changes: Vec<(usize, TrackRow)> = (0..model.row_count())
                .filter_map(|index| {
                    let mut row = model.row_data(index)?;
                    if row.id.as_str() != id || row.liked == favorite {
                        None
                    } else {
                        row.liked = favorite;
                        Some((index, row))
                    }
                })
                .collect();
            for (index, row) in changes {
                let _ = model.set_row_data(index, row);
            }
        }
        if self.playing_id().as_deref() == Some(id) {
            self.ui.set_now_liked(favorite);
        }
        let view = self.ui.get_current_view();
        if view == 6 {
            self.refresh_library(6);
        }
    }

    // ---------- 均衡器页真实动作（接引擎 + 落盘设置） ----------
    /// 把当前 eq / active_eq 重新推给引擎并刷新页面读数（十段读数、预设名）。
    fn push_eq(&self) {
        let settings = Settings::load(&self.db);
        self.ui
            .set_bands(ModelRc::new(VecModel::from(eq_bands(&settings.eq))));
        self.push_eq_curve(&settings.eq);
        self.ui.set_eq_preset(
            settings
                .active_eq
                .as_ref()
                .and_then(|id| sonora_core::eq_profiles::resolve(id, &settings.eq_profiles))
                .map(|profile| profile.name)
                .unwrap_or_else(|| "自定义".into())
                .into(),
        );
        self.engine
            .send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
    }

    /// 十段增益 → 均衡器页的曲线（Rust 侧算 SVG path，Slint 只画）。
    fn push_eq_curve(&self, gains: &[f64; 10]) {
        let (line, fill) = eq_curve_path(gains);
        self.ui.set_eq_curve_line(line.into());
        self.ui.set_eq_curve_fill(fill.into());
    }

    /// 启用 / 关闭均衡器。
    fn set_eq_enabled(&self, on: bool) {
        self.ui.set_eq_enabled(on);
        self.persist(&[("eq_enabled", serde_json::json!(on))]);
        let settings = Settings::load(&self.db);
        self.engine.send(EngineCommand::SetEq(settings.eq, on));
    }

    /// 拖拽某一段：改该段增益、按自定义写回、重推引擎。
    fn set_eq_gain(&self, index: i32, gain: f32) {
        let index = index.clamp(0, 9) as usize;
        let clamped = (gain as f64).clamp(-12.0, 12.0);
        let mut settings = Settings::load(&self.db);
        if (settings.eq[index] - clamped).abs() < 0.001 {
            return;
        }
        settings.eq[index] = clamped;
        // 手动改任一段 → 视为自定义曲线（清掉预设引用）
        settings.active_eq = None;
        self.persist(&[
            ("eq", serde_json::json!(settings.eq)),
            ("active_eq", serde_json::Value::Null),
        ]);
        self.ui.set_bands(reconcile_eq_rows(self.ui.get_bands(), eq_bands(&settings.eq)));
        self.push_eq_curve(&settings.eq);
        self.ui.set_eq_preset("自定义".into());
        self.engine
            .send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
    }

    /// #22：下拉里看到的预设名顺序——自定义 → 内置曲线 → 用户曲线。
    fn eq_preset_options(settings: &Settings) -> Vec<String> {
        let mut names = vec!["自定义".to_string()];
        names.extend(eq_preset_ids().into_iter().map(|(_, name)| name));
        names.extend(settings.eq_profiles.iter().map(|p| p.name.clone()));
        names
    }

    /// #22：直接套用下拉选中的预设（不再靠 cycle 逐个点）。
    fn apply_eq_preset_index(&self, index: usize) {
        let settings = Settings::load(&self.db);
        let names = Self::eq_preset_options(&settings);
        let Some(name) = names.get(index) else { return; };
        if index == 0 {
            self.persist(&[("active_eq", serde_json::Value::Null)]);
            let settings = Settings::load(&self.db);
            self.ui.set_bands(ModelRc::new(VecModel::from(eq_bands(&settings.eq))));
            self.push_eq_curve(&settings.eq);
            self.ui.set_eq_preset("自定义".into());
            self.engine.send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
            self.sync_eq_preset_options();
            return;
        }
        let id = eq_preset_ids()
            .into_iter()
            .find(|(_, preset_name)| preset_name == name)
            .map(|(id, _)| id)
            .or_else(|| {
                settings
                    .eq_profiles
                    .iter()
                    .find(|p| &p.name == name)
                    .map(|p| p.id.clone())
            });
        let Some(id) = id else { return; };
        let Some(profile) = sonora_core::eq_profiles::resolve(&id, &settings.eq_profiles) else {
            return;
        };
        self.persist(&[
            ("eq", serde_json::json!(profile.gains)),
            ("active_eq", serde_json::json!(id)),
        ]);
        self.ui.set_bands(ModelRc::new(VecModel::from(eq_bands(&profile.gains))));
        self.push_eq_curve(&profile.gains);
        self.ui.set_eq_preset(name.clone().into());
        self.engine
            .send(EngineCommand::SetEq(profile.gains, settings.eq_enabled));
        self.sync_eq_preset_options();
    }

    /// 预设候选随用户曲线增删刷新到设置页下拉。
    fn sync_eq_preset_options(&self) {
        let settings = Settings::load(&self.db);
        let names = Self::eq_preset_options(&settings);
        self.ui.set_eq_preset_options(ModelRc::new(VecModel::from(names.into_iter().map(slint::SharedString::from).collect::<Vec<_>>())));
    }

    /// 预设循环：「自定义」→ 各内置曲线 → 回到自定义。
    fn cycle_eq_preset(&self) {
        let presets = eq_preset_ids();
        let settings = Settings::load(&self.db);
        let current = settings.active_eq.clone();
        let next_index = match current
            .as_ref()
            .and_then(|id| presets.iter().position(|(pid, _)| pid == id))
        {
            None => 0,                                     // 自定义 → 第一个内置
            Some(i) if i + 1 >= presets.len() => usize::MAX, // 最后一个 → 自定义
            Some(i) => i + 1,
        };
        if next_index == usize::MAX {
            self.persist(&[("active_eq", serde_json::Value::Null)]);
            let settings = Settings::load(&self.db);
            self.ui
                .set_bands(ModelRc::new(VecModel::from(eq_bands(&settings.eq))));
            self.push_eq_curve(&settings.eq);
            self.ui.set_eq_preset("自定义".into());
            self.engine
                .send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
            return;
        }
        let (id, name) = presets[next_index].clone();
        if let Some(profile) = sonora_core::eq_profiles::resolve(&id, &settings.eq_profiles) {
            self.persist(&[
                ("eq", serde_json::json!(profile.gains)),
                ("active_eq", serde_json::json!(id)),
            ]);
            self.ui
                .set_bands(ModelRc::new(VecModel::from(eq_bands(&profile.gains))));
            self.push_eq_curve(&profile.gains);
            self.ui.set_eq_preset(name.into());
            self.engine
                .send(EngineCommand::SetEq(profile.gains, settings.eq_enabled));
        }
    }

    /// 平直复位：十段全 0，转自定义。
    fn eq_reset_flat(&self) {
        let flat = [0.0f64; 10];
        self.persist(&[
            ("eq", serde_json::json!(flat)),
            ("active_eq", serde_json::Value::Null),
        ]);
        self.ui
            .set_bands(ModelRc::new(VecModel::from(eq_bands(&flat))));
        self.push_eq_curve(&flat);
        self.ui.set_eq_preset("自定义".into());
        self.engine
            .send(EngineCommand::SetEq(flat, Settings::load(&self.db).eq_enabled));
        self.notify("已复位为平直");
    }

    /// S229：保存预设弹输入框（原版 promptDialog 的口径），可选设备类型。
    /// 不再自动命名——自动名字既不能改，也无法区分耳机/音箱曲线。
    fn eq_save_preset(&self) {
        let settings = Settings::load(&self.db);
        *self
            .prompt_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = PromptKind::EqPreset;
        self.ui.set_prompt_title("保存预设".into());
        self.ui.set_prompt_label("给当前十段增益起个名字".into());
        self.ui
            .set_prompt_placeholder("例如：夜间人声".into());
        self.ui
            .set_prompt_value(format!("我的曲线 {}", settings.eq_profiles.len() + 1).into());
        self.ui.set_prompt_error("".into());
        let kinds: Vec<slint::SharedString> = [
            "通用",
            "真无线耳机",
            "头戴耳机",
            "音箱",
            "解码 / 耳放",
        ]
        .iter()
        .map(|s| slint::SharedString::from(*s))
        .collect();
        self.ui
            .set_prompt_kind_options(ModelRc::new(VecModel::from(kinds)));
        self.ui.set_prompt_kind_index(0);
        self.ui.invoke_show_prompt();
    }

    /// 真正落盘：名称由弹层给出，设备类型 0=通用，1..4 对应四种 DeviceKind。
    fn eq_save_preset_commit(&self, raw_name: &str, kind_index: i32) {
        let name = raw_name.trim().to_string();
        if name.is_empty() || name.chars().count() > 40 {
            self.notify("预设名称不能为空且不超过 40 个字符");
            return;
        }
        let settings = Settings::load(&self.db);
        if settings
            .eq_profiles
            .iter()
            .any(|profile| profile.name == name)
        {
            self.notify(&format!("已存在同名预设「{name}」，请换一个名称"));
            return;
        }
        let (scope, device_kind, id_kind) = match kind_index {
            1 => (
                sonora_core::eq_profiles::EqScope::Device,
                Some(sonora_core::eq_profiles::DeviceKind::Earbuds),
                "d",
            ),
            2 => (
                sonora_core::eq_profiles::EqScope::Device,
                Some(sonora_core::eq_profiles::DeviceKind::Headphones),
                "d",
            ),
            3 => (
                sonora_core::eq_profiles::EqScope::Device,
                Some(sonora_core::eq_profiles::DeviceKind::Speaker),
                "d",
            ),
            4 => (
                sonora_core::eq_profiles::EqScope::Device,
                Some(sonora_core::eq_profiles::DeviceKind::Dac),
                "d",
            ),
            _ => (sonora_core::eq_profiles::EqScope::Universal, None, "u"),
        };
        let profile = sonora_core::eq_profiles::EqProfile {
            id: format!("user:{id_kind}:{}", util::new_id()),
            name: name.clone(),
            scope,
            source: sonora_core::eq_profiles::EqSource::User,
            gains: settings.eq,
            device_kind,
            match_names: Vec::new(),
            note: String::new(),
        };
        if let Err(error) = profile.validate() {
            self.notify(&format!("保存失败：{error}"));
            return;
        }
        let mut profiles = settings.eq_profiles.clone();
        profiles.push(profile.clone());
        self.persist(&[
            ("eq_profiles", serde_json::json!(profiles)),
            ("active_eq", serde_json::json!(profile.id)),
        ]);
        self.ui.set_eq_preset(name.clone().into());
        self.sync_eq_preset_options();
        self.notify(&format!("已保存预设「{name}」"));
    }

    /// 删除当前生效的用户曲线（内置曲线不可删）。
    fn eq_delete_preset(&self) {
        let settings = Settings::load(&self.db);
        let Some(active) = settings.active_eq.clone() else {
            self.notify("当前是自定义曲线，没有可删除的预设");
            return;
        };
        if !active.starts_with("user:") {
            self.notify("内置曲线不可删除");
            return;
        }
        let profiles: Vec<_> = settings
            .eq_profiles
            .iter()
            .filter(|p| p.id != active)
            .cloned()
            .collect();
        self.persist(&[
            ("eq_profiles", serde_json::json!(profiles)),
            ("active_eq", serde_json::Value::Null),
        ]);
        self.ui.set_eq_preset("自定义".into());
        self.notify("已删除该预设");
    }

    /// 导入 EQ 预设 JSON（{name, gains[10]}）。
    fn eq_import_preset(&self) {
        let db = self.db.clone();
        let data_dir = self.data_dir.clone();
        let toasts = self.toasts.clone();
        let weak = self.ui.as_weak();
        std::thread::spawn(move || {
            let picked = dialog_dirs::dialog(&db, dialog_dirs::EQ_PRESETS)
                .set_title("导入 EQ 预设")
                .add_filter("EQ 预设", &["json"])
                .pick_file();
            let Some(path) = picked else { return };
            dialog_dirs::remember(&db, dialog_dirs::EQ_PRESETS, &path);
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("error", &format!("读取失败：{e}"));
                    return;
                }
            };
            let value: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => {
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push("error", &format!("JSON 解析失败：{e}"));
                    return;
                }
            };
            // 兼容两种文件：原版导出的曲线数组，或旧版单条 {name, gains}。
            let entries: Vec<serde_json::Value> = value
                .as_array()
                .map(|list| list.clone())
                .unwrap_or_else(|| vec![value.clone()]);
            let mut settings = Settings::load(&db);
            let mut profiles = settings.eq_profiles.clone();
            let mut imported = 0usize;
            let mut last_name = String::new();
            let mut invalid = 0usize;
            for entry in entries {
                let gains: [f64; 10] = match entry.get("gains").and_then(|g| serde_json::from_value(g.clone()).ok()) {
                    Some(g) => g,
                    None => {
                        invalid += 1;
                        continue;
                    }
                };
                let name = entry
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("导入曲线")
                    .to_string();
                if profiles.iter().any(|p| p.name == name) {
                    invalid += 1;
                    continue;
                }
                let mut profile: sonora_core::eq_profiles::EqProfile =
                    serde_json::from_value(entry.clone()).unwrap_or_else(|_| sonora_core::eq_profiles::EqProfile {
                        id: format!("user:u:{}", sonora_core::util::new_id()),
                        name: name.clone(),
                        scope: sonora_core::eq_profiles::EqScope::Universal,
                        source: sonora_core::eq_profiles::EqSource::User,
                        gains,
                        device_kind: None,
                        match_names: Vec::new(),
                        note: String::new(),
                    });
                // 身份永远重新生成，避免导入别人导出的曲线时撞 id。
                let kind_tag = if profile.device_kind.is_some() { "d" } else { "u" };
                profile.id = format!("user:{kind_tag}:{}", sonora_core::util::new_id());
                profile.source = sonora_core::eq_profiles::EqSource::User;
                if profile.validate().is_err() {
                    invalid += 1;
                    continue;
                }
                last_name = profile.name.clone();
                profiles.push(profile);
                imported += 1;
            }
            let _ = &data_dir;
            if imported > 0 {
                settings.eq_profiles = profiles;
                settings.active_eq = Some(
                    settings
                        .eq_profiles
                        .last()
                        .map(|p| p.id.clone())
                        .unwrap_or_default(),
                );
                let patch = serde_json::json!({
                    "eq_profiles": settings.eq_profiles,
                    "active_eq": settings.active_eq,
                });
                if let Err(error) = db.patch_json_object_setting("app_settings", &patch) {
                    eprintln!("EQ 预设写入失败：{error}");
                }
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_eq_preset(last_name.into());
                });
                toasts.lock().unwrap_or_else(|e| e.into_inner()).push(
                    "info",
                    &format!("EQ 预设已导入 {imported} 条{}", if invalid > 0 { format!("，跳过 {invalid} 条无效/同名") } else { String::new() }),
                );
            } else {
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("error", "没有可导入的曲线（格式不符或全部同名）");
            }
        });
    }

    /// S230：原版导出会先弹保存框选路径，导出全部「我的预设 + 设备曲线」。
    /// 对话框必须在后台线程开（UI 线程直接调 rfd 会卡住 Slint 事件循环）。
    fn eq_export_preset(&self) {
        let db = self.db.clone();
        let toasts = self.toasts.clone();
        std::thread::spawn(move || {
            let settings = Settings::load(&db);
            let users: Vec<_> = settings
                .eq_profiles
                .iter()
                .filter(|p| matches!(p.source, sonora_core::eq_profiles::EqSource::User))
                .cloned()
                .collect();
            if users.is_empty() {
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("error", "还没有可导出的自定义预设或设备曲线");
                return;
            }
            let picked = dialog_dirs::dialog(&db, dialog_dirs::EQ_PRESETS)
                .set_title("导出 EQ 预设")
                .set_file_name("sonora-eq-presets.json")
                .add_filter("EQ 预设", &["json"])
                .save_file();
            let Some(path) = picked else { return };
            dialog_dirs::remember(&db, dialog_dirs::EQ_PRESETS, &path);
            let text = serde_json::to_string_pretty(&users).unwrap_or_default();
            let result = std::fs::write(&path, text).map_err(|e| e.to_string());
            let message = match result {
                Ok(()) => format!("已导出 {} 条曲线到 {}", users.len(), path.display()),
                Err(error) => format!("导出失败：{error}"),
            };
            toasts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(if message.starts_with("导出失败") { "error" } else { "info" }, &message);
        });
    }

    // ── 设备 EQ 页（view 12） ────────────────────────────────────────

    /// 重画设备 EQ 页：草稿 → 舞台曲线 / 推子 / 列表 / 脏标记。
    fn sync_eq_device(&self) {
        let settings = Settings::load(&self.db);
        let draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let active = device_eq_active_id(&settings);
        let selected = draft.profile_id.clone();

        let (line, fill) = eq_curve_path(&draft.gains);
        self.ui.set_eqd_curve_line(line.into());
        self.ui.set_eqd_curve_fill(fill.into());

        self.ui.set_eqd_bands(reconcile_eq_rows(self.ui.get_eqd_bands(), eq_dev_bands(&draft.gains)));

        let active_profile = &settings;
        // 舞台：选中曲线是不是生效中的那条
        let on_draft = draft.profile_id.is_some() && draft.profile_id == active_profile.active_eq
            && active_profile.eq == draft.gains;
        self.ui.set_eqd_stage_state(if on_draft { 1 } else { 0 });
        self.ui.set_eqd_connection(
            (if active_profile.active_eq.is_some() {
                "当前生效的曲线"
            } else {
                "未连接"
            })
            .into(),
        );

        // 脏标记：草稿与它对应的已存曲线不一致
        let dirty = match &draft.profile_id {
            Some(id) => sonora_core::eq_profiles::resolve(id, &settings.eq_profiles)
                .map(|p| p.gains != draft.gains)
                .unwrap_or(true),
            None => true,
        };
        self.ui.set_eqd_dirty(dirty);
        self.ui.set_eqd_stage_title(draft.title.clone().into());
        self.ui.set_eqd_stage_hint(
            (if draft.profile_id.is_none() {
                "这是一份还没有保存的草稿；保存方案后才会进入下方列表"
            } else if dirty {
                "十段增益已改动，点「保存方案」写入曲线"
            } else {
                "点「连接并应用」把它设为当前生效的 EQ"
            })
            .into(),
        );
        self.ui.set_eqd_has_selection(draft.profile_id.is_some() || dirty);
        self.ui.set_eqd_kind(draft.kind);
        self.ui
            .set_eqd_kind_label(DEVICE_KIND_LABELS[draft.kind.clamp(0, 3) as usize].into());
        self.ui.set_eqd_match_text(draft.match_names.join(", ").into());
        self.ui.set_eqd_auto_match(settings.eq_auto_match);

        // 列表：我的曲线在前，内置设备曲线在后。
        let catalog = sonora_core::eq_profiles::builtin_catalog();
        let mut rows: Vec<DeviceEqItem> = Vec::new();
        let mut push = |profile: &sonora_core::eq_profiles::EqProfile| {
            rows.push(DeviceEqItem {
                id: profile.id.clone().into(),
                name: profile.name.clone().into(),
                kind: DEVICE_KIND_LABELS
                    [device_kind_index(profile.device_kind).clamp(0, 3) as usize]
                    .into(),
                scope: (if profile.source == sonora_core::eq_profiles::EqSource::Builtin {
                    "内置"
                } else {
                    "我的"
                })
                .into(),
                active: Some(&profile.id) == active.as_ref() && profile.gains == settings.eq,
                selected: Some(&profile.id) == selected.as_ref(),
                match_text: (if profile.match_names.is_empty() {
                    "未设关键词".to_string()
                } else {
                    profile.match_names.join(", ")
                })
                .into(),
                gains_label: eq_gains_label(&profile.gains).into(),
            });
        };
        for profile in settings
            .eq_profiles
            .iter()
            .filter(|p| p.scope == sonora_core::eq_profiles::EqScope::Device)
        {
            push(profile);
        }
        for profile in &catalog.device {
            push(profile);
        }
        self.ui
            .set_eqd_profiles(ModelRc::new(VecModel::from(rows)));
    }

    /// 打开设备 EQ 页：默认选中生效中的曲线，否则取当前自定义 EQ 作草稿。
    fn open_eq_device(&self) {
        // S232：从听歌页/全屏直接进设备 EQ 时先收覆盖层，避免整窗拖不动。
        self.collapse_listening();
        let settings = Settings::load(&self.db);
        let draft = device_eq_active_id(&settings)
            .and_then(|id| sonora_core::eq_profiles::resolve(&id, &settings.eq_profiles))
            .map(|profile| EqDevDraft::from_profile(&profile))
            .unwrap_or_else(|| EqDevDraft::custom(&settings));
        *self.eqdev.lock().unwrap_or_else(|e| e.into_inner()) = draft;
        self.ui.set_current_view(12);
        self.sync_eq_device();
    }

    /// 选中列表里的一条曲线作为舞台目标。
    fn eq_device_pick(&self, id: &str) {
        let settings = Settings::load(&self.db);
        let Some(profile) = sonora_core::eq_profiles::resolve(id, &settings.eq_profiles) else {
            self.notify("这条曲线已不存在");
            return;
        };
        *self.eqdev.lock().unwrap_or_else(|e| e.into_inner()) =
            EqDevDraft::from_profile(&profile);
        self.sync_eq_device();
    }

    /// 拖推子：只改草稿（原版拖动只是试听）。
    fn eq_device_set_gain(&self, index: i32, gain: f32) {
        let index = index.clamp(0, 9) as usize;
        {
            let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
            let clamped = (gain as f64).clamp(-12.0, 12.0);
            if (draft.gains[index] - clamped).abs() < 0.001 {
                return;
            }
            draft.gains[index] = clamped;
        }
        self.sync_eq_device();
    }

    /// 恢复平直：草稿十段归零（不动已存曲线，除非之后保存）。
    fn eq_device_flat(&self) {
        {
            let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
            draft.gains = [0.0; 10];
        }
        self.sync_eq_device();
        self.notify("草稿已恢复平直，保存后才写入曲线");
    }

    /// 连接并应用：把草稿设为当前生效的 EQ（写 eq + active_eq，并下发引擎）。
    fn eq_device_apply(&self) {
        let draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut settings = Settings::load(&self.db);
        // 设备曲线生效时记下被顶掉的通用选择，切走才恢复得回来。
        let previous = settings.clone();
        settings.eq = draft.gains;
        settings.active_eq = draft.profile_id.clone().filter(|id| {
            sonora_core::eq_profiles::resolve(id, &settings.eq_profiles).is_some()
        });
        settings.settle_eq_restore(&previous);
        let patch = serde_json::json!({
            "eq": draft.gains,
            "active_eq": settings.active_eq,
            "eq_restore": settings.eq_restore,
        });
        self.persist_patch(&patch);
        self.engine
            .send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
        self.ui
            .set_eqd_bands(ModelRc::new(VecModel::from(eq_dev_bands(&draft.gains))));
        self.ui.set_bands(reconcile_eq_rows(self.ui.get_bands(), eq_bands(&settings.eq)));
        self.push_eq_curve(&settings.eq);
        self.ui.set_eq_preset(draft.title.clone().into());
        self.sync_eq_device();
        self.notify(&format!("已应用「{}」", draft.title));
    }

    /// 保存方案：把草稿写回它对应的曲线；内置曲线另存为「我的」。
    /// 没有选中曲线时按草稿名称新建一条。
    fn eq_device_save_plan(&self) {
        let draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut settings = Settings::load(&self.db);
        let kind = device_kind_of(draft.kind);
        let name = if draft.name.trim().is_empty() {
            "我的设备曲线".to_string()
        } else {
            draft.name.trim().to_string()
        };

        // 目标：草稿对应的用户曲线（内置不覆盖，另存）。
        let existing = draft.profile_id.as_ref().and_then(|id| {
            settings
                .eq_profiles
                .iter()
                .position(|p| &p.id == id)
                .filter(|_| id.starts_with("user:"))
        });

        let (id, created) = match existing {
            Some(index) => {
                let id = settings.eq_profiles[index].id.clone();
                let mut updated = settings.eq_profiles[index].clone();
                updated.name = name.clone();
                updated.gains = draft.gains;
                updated.device_kind = Some(kind);
                updated.match_names = draft.match_names.clone();
                updated.scope = sonora_core::eq_profiles::EqScope::Device;
                if let Err(error) = updated.validate() {
                    self.notify(&format!("保存失败：{error}"));
                    return;
                }
                settings.eq_profiles[index] = updated;
                (id, false)
            }
            None => {
                let profile = sonora_core::eq_profiles::EqProfile {
                    id: format!("user:d:{}", sonora_core::util::new_id()),
                    name: name.clone(),
                    scope: sonora_core::eq_profiles::EqScope::Device,
                    source: sonora_core::eq_profiles::EqSource::User,
                    gains: draft.gains,
                    device_kind: Some(kind),
                    match_names: draft.match_names.clone(),
                    note: String::new(),
                };
                if let Err(error) = profile.validate() {
                    self.notify(&format!("保存失败：{error}"));
                    return;
                }
                let id = profile.id.clone();
                settings.eq_profiles.push(profile);
                (id, true)
            }
        };

        self.persist_patch(&serde_json::json!({
            "eq_profiles": settings.eq_profiles,
        }));
        {
            let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
            draft.profile_id = Some(id);
            draft.name = name.clone();
            draft.title = name.clone();
        }
        self.sync_eq_device();
        self.notify(if created {
            "已新建设备曲线"
        } else {
            "设备曲线已更新"
        });
    }

    /// 保存当前 EQ：用当前十段增益新建一条设备曲线（原版「保存当前 EQ」）。
    fn eq_device_save_current(&self) {
        let draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut settings = Settings::load(&self.db);
        let profile = sonora_core::eq_profiles::EqProfile {
            id: format!("user:d:{}", sonora_core::util::new_id()),
            name: if draft.name.trim().is_empty() {
                "我的设备曲线".into()
            } else {
                draft.name.trim().to_string()
            },
            scope: sonora_core::eq_profiles::EqScope::Device,
            source: sonora_core::eq_profiles::EqSource::User,
            gains: draft.gains,
            device_kind: Some(device_kind_of(draft.kind)),
            match_names: draft.match_names.clone(),
            note: String::new(),
        };
        if let Err(error) = profile.validate() {
            self.notify(&format!("保存失败：{error}"));
            return;
        }
        let id = profile.id.clone();
        let name = profile.name.clone();
        settings.eq_profiles.push(profile);
        self.persist_patch(&serde_json::json!({
            "eq_profiles": settings.eq_profiles,
        }));
        {
            let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
            draft.profile_id = Some(id);
            draft.name = name.clone();
            draft.title = name;
        }
        self.sync_eq_device();
        self.notify("已把当前 EQ 存为设备曲线");
    }

    /// 删除选中的用户曲线（内置曲线不可删）。
    fn eq_device_delete(&self, id: &str) {
        let target = {
            let draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if id.is_empty() {
                draft.profile_id.unwrap_or_default()
            } else {
                id.to_string()
            }
        };
        if !target.starts_with("user:") {
            self.notify("内置曲线不可删除");
            return;
        }
        let settings = Settings::load(&self.db);
        let profiles: Vec<_> = settings
            .eq_profiles
            .iter()
            .filter(|p| p.id != target)
            .cloned()
            .collect();
        let mut patch = serde_json::json!({ "eq_profiles": profiles });
        // 删的就是生效中的那条：退回自定义，同时清掉恢复点。
        if settings.active_eq.as_deref() == Some(target.as_str()) {
            patch["active_eq"] = serde_json::Value::Null;
            patch["eq_restore"] = serde_json::Value::Null;
            self.ui.set_eq_preset("自定义".into());
        }
        self.persist_patch(&patch);
        {
            let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
            if draft.profile_id.as_deref() == Some(target.as_str()) {
                draft.profile_id = None;
                draft.title = "未选择设备".into();
            }
        }
        self.sync_eq_device();
        self.notify("已删除设备曲线");
    }

    /// 切设备类型：4 种循环。
    fn eq_device_cycle_kind(&self) {
        let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
        draft.kind = (draft.kind + 1) % 4;
        drop(draft);
        self.sync_eq_device();
    }

    /// 匹配关键词：按逗号拆、去空、去重（大小写不敏感）。
    fn eq_device_commit_match(&self, text: &str) {
        let mut seen = std::collections::HashSet::new();
        let names: Vec<String> = text
            .split(|c| c == ',' || c == '，' || c == ';' || c == '；')
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .filter(|part| seen.insert(part.to_lowercase()))
            .collect();
        {
            let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
            draft.match_names = names;
        }
        self.sync_eq_device();
    }

    /// 用当前输出设备命名 + 加为匹配关键词。
    fn eq_device_use_current_output(&self) {
        let device = self.ui.get_output_device().to_string();
        if device.trim().is_empty() {
            self.notify("还没有输出设备信息");
            return;
        }
        {
            let mut draft = self.eqdev.lock().unwrap_or_else(|e| e.into_inner());
            draft.name = device.clone();
            draft.title = device.clone();
            draft.kind = match sonora_core::eq_profiles::infer_device_kind(&device) {
                sonora_core::eq_profiles::DeviceKind::Earbuds => 0,
                sonora_core::eq_profiles::DeviceKind::Headphones => 1,
                sonora_core::eq_profiles::DeviceKind::Speaker => 2,
                sonora_core::eq_profiles::DeviceKind::Dac => 3,
            };
            // 设备名做关键词时去掉括号里的通道信息（"耳机 (realme Buds T310 Stereo)"）
            let keyword = device
                .split(['(', '（'])
                .next()
                .unwrap_or(&device)
                .trim()
                .to_string();
            if !keyword.is_empty() && !draft.match_names.contains(&keyword) {
                draft.match_names.push(keyword);
            }
        }
        self.sync_eq_device();
        self.notify("已用当前输出设备命名");
    }

    /// 自动匹配开关：切换 eq_auto_match；开启时顺便按当前设备套一次。
    fn eq_device_set_auto_match(&self, on: bool) {
        let mut settings = Settings::load(&self.db);
        settings.eq_auto_match = on;
        self.persist(&[("eq_auto_match", serde_json::json!(on))]);
        self.ui.set_eqd_auto_match(on);
        if on {
            self.apply_device_eq_for_output();
        }
        self.sync_eq_device();
        self.notify(if on {
            "已开启设备曲线自动匹配"
        } else {
            "已关闭自动匹配"
        });
    }

    /// 按当前输出设备决定要不要套用/恢复设备曲线（内核纯函数 decide_device_eq）。
    fn apply_device_eq_for_output(&self) {
        let mut settings = Settings::load(&self.db);
        let device = {
            let live = self.ui.get_output_device().to_string();
            if live.trim().is_empty() {
                settings.output_device.clone().unwrap_or_default()
            } else {
                live
            }
        };
        let decision = sonora_core::eq_profiles::decide_device_eq(
            settings.eq_auto_match,
            settings.eq,
            settings.active_eq.as_deref(),
            settings.eq_restore.as_ref(),
            &settings.eq_profiles,
            &device,
        );
        match decision {
            sonora_core::eq_profiles::DeviceEqDecision::Keep => {}
            sonora_core::eq_profiles::DeviceEqDecision::Apply(profile) => {
                let name = profile.name.clone();
                settings.select_eq(profile.gains, Some(profile.id.clone()));
                self.persist_patch(&serde_json::json!({
                    "eq": settings.eq,
                    "active_eq": settings.active_eq,
                    "eq_restore": settings.eq_restore,
                }));
                self.engine
                    .send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
                self.ui
                    .set_bands(ModelRc::new(VecModel::from(eq_bands(&settings.eq))));
                self.push_eq_curve(&settings.eq);
                self.ui.set_eq_preset(name.clone().into());
                self.notify(&format!("已自动套用「{name}」"));
                self.sync_eq_device();
            }
            sonora_core::eq_profiles::DeviceEqDecision::Restore(selection) => {
                settings.select_eq(selection.gains, selection.active_eq.clone());
                self.persist_patch(&serde_json::json!({
                    "eq": settings.eq,
                    "active_eq": settings.active_eq,
                    "eq_restore": settings.eq_restore,
                }));
                self.engine
                    .send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
                self.ui
                    .set_bands(ModelRc::new(VecModel::from(eq_bands(&settings.eq))));
                self.push_eq_curve(&settings.eq);
                self.ui.set_eq_preset("自定义".into());
                self.sync_eq_device();
            }
        }
    }

    // ── 后台控制 · 草稿 / 快捷键录入 / 保存（弹窗与设置页共用）────────────

    fn bg_draft_now(&self) -> BgDraft {
        let mut guard = self.bg_draft.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get_or_insert_with(|| BgDraft::from_settings(&Settings::load(&self.db)))
            .clone()
    }

    fn set_sc_error(&self, action: &str, text: &str) {
        *self.sc_error.lock().unwrap_or_else(|e| e.into_inner()) =
            (action.to_string(), text.to_string());
        self.ui.set_sc_error_action(action.into());
        self.ui.set_sc_error_text(text.into());
    }

    fn clear_sc_error(&self) {
        *self.sc_error.lock().unwrap_or_else(|e| e.into_inner()) =
            (String::new(), String::new());
        self.ui.set_sc_error_action("".into());
        self.ui.set_sc_error_text("".into());
    }

    /// 只清掉本次编辑产生的临时错误（重复 / 按键不支持），保留「被占用」这类真实状态提示。
    fn clear_transient_sc_error(&self) {
        let transient = {
            let guard = self.sc_error.lock().unwrap_or_else(|e| e.into_inner());
            guard.1.contains("重复") || guard.1.contains("需同时按住") || guard.1.contains("不支持")
        };
        if transient {
            self.clear_sc_error();
        }
    }

    fn clear_sc_error_for(&self, action: &str) {
        let hit = {
            let guard = self.sc_error.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 == action
        };
        if hit {
            self.clear_sc_error();
        }
    }

    /// 草稿内重复组合键检查：优先报 focus 行，否则报任意一对冲突。
    fn bg_conflict(&self, draft: &BgDraft, focus: &str) -> Option<(String, String)> {
        let rows: [(&str, &str, &str); 5] = [
            ("toggle", "播放 / 暂停", &draft.toggle),
            ("previous", "上一首", &draft.previous),
            ("next", "下一首", &draft.next),
            ("show", "显示主窗口", &draft.show),
            ("lyrics", "解锁桌面歌词", &draft.lyrics),
        ];
        if !focus.is_empty() {
            for (key, _, value) in rows.iter() {
                if *key == focus {
                    if let Some((_, label, _)) = rows
                        .iter()
                        .find(|(k, _, v)| *k != focus && v.eq_ignore_ascii_case(value))
                    {
                        return Some((focus.to_string(), format!("与“{label}”重复")));
                    }
                }
            }
            return None;
        }
        for (i, (k1, _, v1)) in rows.iter().enumerate() {
            for (_, label2, v2) in rows.iter().skip(i + 1) {
                if v1.eq_ignore_ascii_case(v2) {
                    return Some((k1.to_string(), format!("与“{label2}”重复")));
                }
            }
        }
        None
    }

    fn bg_draft_dirty(&self, draft: &BgDraft, saved: &Settings) -> bool {
        let g = &saved.global_shortcuts;
        draft.close_to_tray != saved.close_to_tray
            || draft.shortcuts != g.enabled
            || draft.toggle != g.toggle
            || draft.next != g.next
            || draft.previous != g.previous
            || draft.show != g.show
            || draft.lyrics != g.lyrics
    }

    /// 草稿 → 界面属性；保存按钮只在「有改动且无冲突」时可用。
    fn push_bg_state(&self) {
        let draft = self.bg_draft_now();
        let saved = Settings::load(&self.db);
        let dirty = self.bg_draft_dirty(&draft, &saved);
        let conflict = self.bg_conflict(&draft, "");
        self.ui.set_close_to_tray(draft.close_to_tray);
        self.ui.set_shortcuts(draft.shortcuts);
        self.ui.set_sc_toggle(draft.toggle.clone().into());
        self.ui.set_sc_next(draft.next.clone().into());
        self.ui.set_sc_previous(draft.previous.clone().into());
        self.ui.set_sc_show(draft.show.clone().into());
        self.ui.set_sc_lyrics(draft.lyrics.clone().into());
        self.ui.set_bg_dirty(dirty && conflict.is_none());
    }

    /// 启动：同步草稿读数并注册热键；注册失败的槽位立刻在对应行给出提示。
    fn init_background_state(&self) {
        self.push_bg_state();
        let draft = self.bg_draft_now();
        let results = self.apply_hotkeys(&draft);
        if let Some((action, _)) = results.iter().find(|(_, ok)| !ok) {
            self.set_sc_error(action, "此快捷键已被其他程序占用");
        }
    }

    /// 按配置即时应用热键：先停旧泵，再同步注册新组合键并回传每个槽位结果。
    fn apply_hotkeys(&self, draft: &BgDraft) -> Vec<(&'static str, bool)> {
        let pending = self.pending_transport.clone();
        let weak = self.ui.as_weak();
        let pending_hotkey = self.pending_hotkey.clone();
        let slots: [(i32, &'static str, Option<String>); 5] = [
            (
                1,
                "toggle",
                if draft.shortcuts {
                    Some(draft.toggle.clone())
                } else {
                    None
                },
            ),
            (
                2,
                "next",
                if draft.shortcuts {
                    Some(draft.next.clone())
                } else {
                    None
                },
            ),
            (
                3,
                "previous",
                if draft.shortcuts {
                    Some(draft.previous.clone())
                } else {
                    None
                },
            ),
            (
                4,
                "show",
                if draft.shortcuts {
                    Some(draft.show.clone())
                } else {
                    None
                },
            ),
            (5, "lyrics", Some(draft.lyrics.clone())),
        ];
        hotkeys::apply(slots, move |action| match action {
            "toggle" => {
                *pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(0);
            }
            "next" => {
                *pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(1);
            }
            "previous" => {
                *pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(-1);
            }
            "show" => {
                if let Some(ui) = weak.upgrade() {
                    ui.show().ok();
                    ui.window().set_minimized(false);
                }
            }
            "lyrics" => {
                *pending_hotkey.lock().unwrap_or_else(|e| e.into_inner()) = Some("lyrics");
            }
            _ => {}
        })
    }

    /// tick：消费热键泵投递的动作（解锁桌面歌词）。
    fn tick_hotkey_actions(&self) {
        let action = self
            .pending_hotkey
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if action == Some("lyrics") {
            self.recover_desktop_lyrics();
        }
    }

    /// 解锁桌面歌词：关掉点击穿透并显示桌面歌词窗（热键 / 托盘「恢复歌词点击」共用）。
    fn recover_desktop_lyrics(&self) {
        let mut settings = Settings::load(&self.db);
        if settings.desktop_lyrics.click_through {
            settings.desktop_lyrics.click_through = false;
            self.persist(&[(
                "desktop_lyrics",
                serde_json::to_value(&settings.desktop_lyrics)
                    .unwrap_or(serde_json::Value::Null),
            )]);
        }
        self.ui.set_desktop_click_through(false);
        if let Some(window) = self
            .desktop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.set_click_through(false);
            #[cfg(target_os = "windows")]
            apply_desktop_click_through(window, false);
            window.show().ok();
        }
        self.desktop_shown
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.ui.set_desktop_lyrics_on(true);
        self.notify("桌面歌词已解锁");
    }

    /// 打开后台控制：从当前已保存配置创建编辑副本，清掉上一轮的行内错误。
    fn open_background_dialog(&self) {
        self.stop_shortcut_record(None);
        self.clear_transient_sc_error();
        let saved = Settings::load(&self.db);
        *self.bg_draft.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(BgDraft::from_settings(&saved));
        self.ui.set_sc_status("".into());
        self.push_bg_state();
        self.ui.set_background_open(true);
    }

    /// 放弃未保存修改：草稿回到已保存配置并关闭弹窗。
    fn discard_background_draft(&self) {
        self.stop_shortcut_record(None);
        self.clear_transient_sc_error();
        let saved = Settings::load(&self.db);
        *self.bg_draft.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(BgDraft::from_settings(&saved));
        self.push_bg_state();
        self.ui.set_sc_status("".into());
        self.ui.set_background_open(false);
    }

    /// 草稿内的开关（托盘 / 全局快捷键）只改副本；保存才落盘。
    fn set_bg_close_tray(&self, on: bool) {
        let mut draft = self.bg_draft_now();
        draft.close_to_tray = on;
        *self.bg_draft.lock().unwrap_or_else(|e| e.into_inner()) = Some(draft);
        self.push_bg_state();
    }

    fn set_bg_shortcuts(&self, on: bool) {
        if !on {
            // 关闭总开关：放弃正在录入的状态（草稿里的组合键保留）
            self.stop_shortcut_record(None);
        }
        let mut draft = self.bg_draft_now();
        draft.shortcuts = on;
        *self.bg_draft.lock().unwrap_or_else(|e| e.into_inner()) = Some(draft);
        self.push_bg_state();
    }

    /// 开始录入某一组：切到捕获模式并暂停热键泵触发；先清掉该行旧错误。
    fn start_shortcut_record(&self, action: &str) {
        let known = ["toggle", "next", "previous", "show", "lyrics"];
        if !known.contains(&action) {
            return;
        }
        let draft = self.bg_draft_now();
        if action != "lyrics" && !draft.shortcuts {
            return;
        }
        self.clear_sc_error_for(action);
        *self
            .shortcut_record
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(action.to_string());
        hotkeys::set_paused(true);
        self.ui.set_sc_recording(action.into());
    }

    /// 结束录入（不改配置）：Esc 取消 / 点到别处 / 保存前都走这里。
    fn stop_shortcut_record(&self, status: Option<&str>) {
        let was = self
            .shortcut_record
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if was.is_some() {
            hotkeys::set_paused(false);
            self.ui.set_sc_recording("".into());
        }
        if let Some(text) = status {
            self.ui.set_sc_status(text.into());
        }
    }

    /// 录入器收到一次按键：写入草稿并结束录入；冲突基于草稿（不是磁盘）检查。
    fn shortcut_captured(&self, action: &str, combo: &str) {
        let is_current = {
            let current = self
                .shortcut_record
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            current.as_deref() == Some(action)
        };
        if !is_current {
            return;
        }
        if combo.is_empty() {
            self.stop_shortcut_record(None);
            return;
        }
        if !combo.starts_with("Ctrl+")
            && !combo.starts_with("Alt+")
            && !combo.starts_with("Win+")
        {
            self.set_sc_error(action, "需同时按住 Ctrl / Alt / Win 之一");
            return;
        }
        let mut draft = self.bg_draft_now();
        match action {
            "toggle" => draft.toggle = combo.to_string(),
            "next" => draft.next = combo.to_string(),
            "previous" => draft.previous = combo.to_string(),
            "show" => draft.show = combo.to_string(),
            "lyrics" => draft.lyrics = combo.to_string(),
            _ => return,
        }
        *self.bg_draft.lock().unwrap_or_else(|e| e.into_inner()) = Some(draft.clone());
        // 输入组合键后自动结束录入
        self.stop_shortcut_record(None);
        self.push_bg_state();
        if let Some((act, text)) = self.bg_conflict(&draft, action) {
            self.set_sc_error(&act, &text);
        } else {
            self.clear_sc_error();
        }
    }

    /// 恢复默认：编辑副本回到默认配置（不直接落盘，保存后生效）。
    fn reset_shortcuts(&self) {
        self.stop_shortcut_record(None);
        self.clear_sc_error();
        let defaults = Settings::default();
        *self.bg_draft.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(BgDraft::from_settings(&defaults));
        self.push_bg_state();
        self.ui.set_sc_status("已恢复默认，保存后生效".into());
    }

    /// 保存：校验草稿 → 即时注册 / 注销热键 → 落盘；注册失败回滚到之前有效的配置。
    fn save_background(self: &Arc<Self>) {
        self.stop_shortcut_record(None);
        let draft = self.bg_draft_now();
        if let Some((act, text)) = self.bg_conflict(&draft, "") {
            self.set_sc_error(&act, &text);
            self.push_bg_state();
            return;
        }
        let saved = Settings::load(&self.db);
        let previous = BgDraft::from_settings(&saved);
        let results = self.apply_hotkeys(&draft);
        if let Some((action, _)) = results.iter().find(|(_, ok)| !ok) {
            // 失败：回滚热键泵到之前有效的配置，保留旧快捷键
            let _ = self.apply_hotkeys(&previous);
            self.set_sc_error(action, "此快捷键已被其他程序占用");
            self.push_bg_state();
            return;
        }
        let mut settings = saved;
        settings.close_to_tray = draft.close_to_tray;
        settings.global_shortcuts = draft.to_shortcuts();
        let patch = serde_json::json!({
            "global_shortcuts": settings.global_shortcuts,
            "close_to_tray": settings.close_to_tray,
        });
        self.persist_patch(&patch);
        self.close_to_tray_live.store(
            draft.close_to_tray,
            std::sync::atomic::Ordering::Relaxed,
        );
        self.clear_sc_error();
        self.ui.set_background_open(false);
        self.push_bg_state();
        self.ui.set_sc_status("后台设置已保存".into());
        self.notify("后台设置已保存");
    }

/// 一次写多个设置键（与 persist 同路径，但接受已组装好的 JSON 对象）。
    fn persist_patch(&self, patch: &serde_json::Value) {
        if let Err(error) = self.db.patch_json_object_setting("app_settings", patch) {
            eprintln!("设置写入失败：{error}");
        }
    }

    /// 「定位当前歌曲」的到位闪烁：对照原版 locate-flash（1200ms 内两下脉冲），
    /// 这里 180ms 淡入 / 180ms 淡出连闪两次（总 720ms），落点行背景用 bg-active。
    fn flash_row_pulses(&self, index: i32) {
        self.ui.set_flash_row(index);
        self.ui.set_flash_on(true);
        let weak = self.ui.as_weak();
        for (delay, on) in [(180u64, false), (360, true), (540, false)] {
            let weak = weak.clone();
            slint::Timer::single_shot(Duration::from_millis(delay), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_flash_on(on);
                }
            });
        }
    }

    /// 「定位当前歌曲」：滚到播放中的那一行并闪两下；不在列表里时说明原因（原版 F06）。
    fn locate_playing(self: &Arc<Self>) {
        let Some(current) = self.playing_id() else {
            self.notify("当前没有播放中的歌曲");
            return;
        };
        let view = self.ui.get_current_view();
        // 集合详情页（专辑/歌手/歌单）：按当前详情列表（已搜索 / 排序）定位。
        if view == 9 {
            let kind = self.ui.get_collection_kind();
            // 歌手页定位按钮在头图动作行（页签之外，原版同布局）：停在「专辑/详情」页签时
            // 先切回「歌曲」，等曲目表重建后再滚动并闪烁（S179）。
            if kind == 2 && self.ui.get_collection_artist_tab() != 0 {
                self.ui.set_collection_artist_tab(0);
                let app = Arc::clone(self);
                slint::Timer::single_shot(Duration::from_millis(90), move || {
                    app.locate_playing();
                });
                return;
            }
            let rows = self.ui.get_collection_rows();
            let ids: Vec<String> = (0..rows.row_count())
                .filter_map(|i| rows.row_data(i).map(|row| row.id.to_string()))
                .collect();
            match ids.iter().position(|id| *id == current) {
                Some(index) => {
                    self.ui.invoke_reveal_library_row(index as i32);
                    self.flash_row_pulses(index as i32);
                }
                None => {
                    // 歌单页区分「被搜索词过滤」与「不在此歌单中」（原版 locateCurrentSong）
                    if kind == 0 {
                        let filtered = !self
                            .playlist_query
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .trim()
                            .is_empty();
                        let in_playlist = self
                            .current_playlist
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                            .and_then(|id| self.db.resolved_playlist(&id).ok().flatten())
                            .is_some_and(|playlist| playlist.track_ids.contains(&current));
                        if in_playlist && filtered {
                            self.notify("当前歌曲被搜索词过滤，清除搜索后可定位");
                        } else {
                            self.notify("当前歌曲不在此歌单中");
                        }
                    } else if kind == 1 {
                        self.notify("当前歌曲不在这张专辑里");
                    } else {
                        self.notify("当前歌曲不在这位歌手的歌曲里");
                    }
                }
            }
            return;
        }
        let view = self.library_view(view);
        let listed = self.listed_ids(view);
        let Some(index) = listed.iter().position(|id| *id == current) else {
            let query = {
                let lib = self.lib();
                lib.query[Collection::for_view(view).index()].clone()
            };
            let text = if !query.trim().is_empty() {
                "当前歌曲被搜索词过滤，清除搜索后可定位"
            } else {
                match view {
                    6 => "当前歌曲未收藏，不在「我喜欢」中",
                    7 => "当前歌曲还没有播放记录，不在「最近播放」中",
                    _ => "当前歌曲不在音乐库列表中",
                }
            };
            self.notify(text);
            return;
        };
        self.ui.invoke_reveal_library_row(index as i32);
        self.flash_row_pulses(index as i32);
    }

    // ---------- 批量条 / 补全任务 / 从音乐库移除 ----------

    /// 打开歌单选择器，把 ids 加进点中的歌单（原版 playlistsView.pickPlaylistFor）。
    fn pick_playlist_for(&self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        *self.pick_ids.lock().unwrap_or_else(|e| e.into_inner()) = ids.clone();
        self.load_pick_rows();
        self.ui
            .set_pick_head(format!("加入歌单 · {} 首", ids.len()).into());
        self.ui.invoke_show_playlist_pick();
    }

    /// 二次确认弹层（原版 confirmDialog）：接受后按 kind 执行。
    fn confirm(&self, title: &str, message: &str, label: &str, kind: ConfirmKind) {
        *self.confirm_kind.lock().unwrap_or_else(|e| e.into_inner()) = Some(kind);
        self.ui.set_confirm_title(title.into());
        self.ui.set_confirm_message(message.into());
        self.ui.set_confirm_accept_label(label.into());
        self.ui.invoke_show_confirm();
    }

    /// 从音乐库移除：记录、统计、歌单引用一并清掉，音频文件保留
    /// （原版 removeLibraryTracks 确认后的动作）。
    fn remove_tracks(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        match self.db.remove_tracks(ids) {
            Ok(count) => {
                self.lib().selection.clear();
                self.reload_library();
                self.notify(&format!("已从音乐库移除 {count} 首，音乐文件保留"));
            }
            Err(error) => self.notify(&format!("移除失败：{error}")),
        }
    }

    /// 批量收藏 / 取消收藏：逐首写统计库（单项失败不中断其余项，最后汇总）。
    fn set_favorites(&self, ids: &[String], favorite: bool) {
        let (ok, failed) = ids.iter().fold((0usize, 0usize), |(ok, failed), id| {
            let current = self.db.stats(id).map(|s| s.favorite).unwrap_or(false);
            if current == favorite {
                return (ok + 1, failed);
            }
            let mut stats = self.db.stats(id).unwrap_or_default();
            stats.favorite = favorite;
            match self.db.upsert_stats(id, &stats) {
                Ok(()) => (ok + 1, failed),
                Err(_) => (ok, failed + 1),
            }
        });
        let verb = if favorite { "收藏" } else { "取消收藏" };
        if failed > 0 {
            self.notify(&format!("{verb} {ok} 首，{failed} 首失败"));
        } else if ids.len() > 1 {
            self.notify(&format!("已{verb} {ok} 首"));
        }
        let view = self.ui.get_current_view();
        self.refresh_library(6);
        if view == 6 {
            self.sync_selection_rows(6);
        }
    }

    /// 启动一次补全任务（歌词 / 封面）：内核自己起线程逐首跑，进度由 tick 轮询呈现。
    fn start_metadata_batch(&self, ids: Vec<String>, kind: &str, embed: bool) {
        let reload = self.reload_flag.clone();
        let ctx = sonora_core::metadata_jobs::Context {
            db: self.db.clone(),
            data: self.data_dir.clone(),
            covers: self.data_dir.join("covers"),
            embed,
            // 每保存一首就标记重载；tick 会在任务结束后统一重建曲库
            on_saved: Box::new(move |_track| {
                reload.store(true, std::sync::atomic::Ordering::Relaxed);
            }),
        };
        match self.metadata.start(ids, kind.to_string(), ctx) {
            Ok(progress) => {
                self.batch_started
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                self.batch_ids
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                self.ui.set_batch_report(true);
                self.notify(&format!(
                    "已开始{}：{} 首",
                    if kind == "lyrics" { "补全歌词" } else { "补全封面" },
                    progress.rows.len()
                ));
            }
            Err(error) => self.notify(&error),
        }
    }

    /// 批量条：加入歌单 / 加入队列 / 下载歌词 / 补全封面 / 补全任务 / 取消收藏 / 批量移除 / 取消选择。
    fn bulk_action(&self, name: &str) {
        let view = self.library_view(self.ui.get_current_view());
        let ids = self.selected_ids();
        match name {
            "clear" => {
                self.lib().selection.clear();
                self.sync_selection_rows(view);
            }
            "playlist" => self.pick_playlist_for(ids),
            "queue" => {
                let count = ids.len();
                self.engine.send(EngineCommand::Enqueue { ids, next: false });
                self.notify(&format!("已加入队列：{count} 首"));
            }
            "lyrics" | "covers" => {
                // 原版不直接开跑：先把待补全的一批写进弹层状态，用户点「开始补全」才启动
                let kind = if name == "lyrics" { "lyrics" } else { "covers" };
                self.batch_started
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                *self.batch_ids.lock().unwrap_or_else(|e| e.into_inner()) = ids.clone();
                *self.batch_kind.lock().unwrap_or_else(|e| e.into_inner()) = kind.into();
                self.open_batch();
            }
            "batch" => self.ui.invoke_open_batch(),
            "unfavorite" => {
                self.set_favorites(&ids, false);
                self.lib().selection.clear();
                self.sync_selection_rows(view);
            }
            "remove" => {
                let count = ids.len();
                let kind = ConfirmKind::RemoveTracks(ids);
                self.confirm(
                    &format!("从音乐库移除 {count} 首"),
                    "音乐文件保留，歌曲会从所有歌单中同步移除。重新扫描文件夹后可能再次加入。",
                    "移除所选",
                    kind,
                );
            }
            _ => {}
        }
    }

    // ---------- 工具弹层（tool-popups.slint）：选歌器 / 补全任务 / 音乐解密 ----------

    /// 打开选歌器（原版 pickTracks）：目标固定为「批量添加到我喜欢」，
    /// 已收藏的曲目不出现；勾选按 id 记，跨搜索保留。
    fn open_track_picker(&self, target: PickTarget) {
        *self.track_pick.lock().unwrap_or_else(|e| e.into_inner()) = Some(TrackPick {
            target,
            selected: Vec::new(),
            query: String::new(),
            sort: SortKey::Title,
        });
        self.sync_track_pick();
        self.ui.invoke_show_pick_track();
        // 弹出后再把焦点交给搜索框（先设 focus-request 时弹层还没 show，grab-focus 无效）
        self.ui.set_pick_track_focus(self.ui.get_pick_track_focus() + 1);
    }

    /// 选歌器整刷：过滤 + 排序 + 行模型 + 计数。搜索 / 排序 / 全选后调用。
    fn sync_track_pick(&self) {
        let pick = self.track_pick.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pick) = pick.as_ref() else {
            return;
        };
        // 排除集：已收藏的不出现（原版 excluded ids）；歌单添加时排除已在歌单内的
        let stats = self.stats();
        let excluded: std::collections::HashSet<String> = match &pick.target {
            PickTarget::AddFavorites => stats
                .iter()
                .filter(|(_, stat)| stat.favorite)
                .map(|(id, _)| id.clone())
                .collect(),
            PickTarget::AddToPlaylist(pl_id) => self
                .db
                .playlist(pl_id)
                .ok()
                .flatten()
                .map(|pl| pl.track_ids.into_iter().collect())
                .unwrap_or_default(),
        };
        let mut filtered: Vec<Track> = self
            .tracks()
            .iter()
            .filter(|track| {
                !excluded.contains(&track.id) && listing::matches(track, &pick.query)
            })
            .cloned()
            .collect();
        listing::sort_tracks(&mut filtered, &stats, pick.sort, false);
        let selected: std::collections::HashSet<String> =
            pick.selected.iter().cloned().collect();
        let rows: Vec<TrackRow> = filtered
            .iter()
            .enumerate()
            .map(|(index, track)| {
                self.build_row(track, &stats, &selected, index, None)
            })
            .collect();
        // 全选框：0 未选 / 1 部分 / 2 全选
        let hit = rows.iter().filter(|row| row.selected).count();
        let select_all = if filtered.is_empty() || hit == 0 {
            0
        } else if hit == filtered.len() {
            2
        } else {
            1
        };
        self.ui.set_pick_track_title("批量添加到我喜欢".into());
        self.ui.set_pick_track_rows(ModelRc::new(VecModel::from(rows)));
        self.ui.set_pick_track_count(
            format!(
                "已选 {} 首 · 可添加 {} 首",
                pick.selected.len(),
                filtered.len()
            )
            .into(),
        );
        self.ui.set_pick_track_select_all(select_all);
        self.ui.set_pick_track_sort_label(
            PICK_SORTS
                .iter()
                .position(|key| *key == pick.sort)
                .and_then(|index| PICK_SORT_LABELS.get(index))
                .copied()
                .unwrap_or("歌名")
                .into(),
        );
        self.ui.set_pick_track_can_submit(!pick.selected.is_empty());
    }

    /// 选歌器勾选一行：只改受影响行的 selected，不重建整表（保留滚动位置）。
    fn toggle_track_pick(&self, id: &str) {
        // S029：第一段锁必须在改模型 / 再锁之前释放——原来 `drop(pick)` 只丢了引用，
        // guard 活到函数末尾，后面再次 `track_pick.lock()` 自锁 → UI 线程死锁整进程卡死。
        let (want, count);
        {
            let mut guard = self.track_pick.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pick) = guard.as_mut() else {
                return;
            };
            match pick.selected.iter().position(|item| item == id) {
                Some(index) => {
                    pick.selected.remove(index);
                }
                None => pick.selected.push(id.to_string()),
            }
            want = pick.selected.iter().any(|item| item == id);
            count = pick.selected.len();
        }
        let model = self.ui.get_pick_track_rows();
        let changes: Vec<(usize, TrackRow)> = (0..model.row_count())
            .filter_map(|index| {
                let mut row = model.row_data(index)?;
                if row.id.as_str() == id && row.selected != want {
                    row.selected = want;
                    return Some((index, row));
                }
                None
            })
            .collect();
        for (index, row) in changes {
            let _ = model.set_row_data(index, row);
        }
        // 只刷计数与按钮态，不动行模型
        let total = model.row_count();
        let hit = (0..model.row_count())
            .filter_map(|index| model.row_data(index))
            .filter(|row| row.selected)
            .count();
        self.ui.set_pick_track_count(
            format!("已选 {} 首 · 可添加 {} 首", count, total).into(),
        );
        let select_all = if total == 0 || hit == 0 {
            0
        } else if hit == total {
            2
        } else {
            1
        };
        self.ui.set_pick_track_select_all(select_all);
        self.ui.set_pick_track_can_submit(count > 0);
    }

    fn close_track_picker(&self, submit_ids: Option<Vec<String>>) {
        let target = self
            .track_pick
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map(|pick| pick.target);
        self.ui.invoke_pick_track_close_pop();
        if let Some(ids) = submit_ids {
            match target {
                Some(PickTarget::AddFavorites) => self.set_favorites(&ids, true),
                Some(PickTarget::AddToPlaylist(pl_id)) => {
                    self.add_ids_to_playlist(&pl_id, &ids);
                }
                None => {}
            }
        }
    }

    /// 打开补全任务弹层（原版 openMetadataBatch 的外壳）：待开始的批次保持不动，
    /// 已启动 / 上次结果只展示进度。
    fn open_batch(&self) {
        self.batch_open
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.sync_batch();
        self.ui.invoke_show_batch();
    }

    /// 补全任务整刷：汇总文案、四个按钮的可见 / 可用、逐首结果行全部由 Rust 算好下发。
    fn sync_batch(&self) {
        let progress = self.metadata.snapshot(&self.data_dir);
        let pending = self.batch_ids.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let kind = self.batch_kind.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let started = self
            .batch_started
            .load(std::sync::atomic::Ordering::Relaxed);
        let active = progress.active;
        let kind_name = if kind == "lyrics" { "歌词" } else { "封面" };

        // 标题：还没启动的一批是「批量下载歌词 / 补全封面」，其余是查看任务
        self.ui.set_batch_title(if !started && !pending.is_empty() {
            if kind == "lyrics" { "批量下载歌词" } else { "批量补全封面" }.into()
        } else {
            "补全任务与上次结果".into()
        });
        // 汇总行（原版 summary 的三段式）
        let labels: [(&str, &str); 7] = [
            ("saved", "已保存"),
            ("skipped", "已有，保留"),
            ("review", "需手动核对"),
            ("failed", "失败"),
            ("cancelled", "已取消"),
            ("pending", "等待"),
            ("running", "查询中"),
        ];
        let summary = if !progress.id.is_empty() {
            let mut counts = labels
                .iter()
                .map(|(key, label)| {
                    (
                        label,
                        progress.rows.iter().filter(|row| row.status == *key).count(),
                    )
                })
                .filter(|(_, count)| *count > 0)
                .map(|(label, count)| format!("{} {}", label, count))
                .collect::<Vec<_>>();
            counts.sort_by_key(|text| {
                labels
                    .iter()
                    .position(|(_, label)| text.starts_with(label))
                    .unwrap_or(99)
            });
            format!(
                "{} · {} · {}/{} · {}{}",
                kind_name,
                if progress.current.is_empty() { "准备中" } else { progress.current.as_str() },
                progress.done,
                progress.rows.len(),
                counts.join(" / "),
                progress
                    .warning
                    .as_deref()
                    .map(|warning| format!("；{}", warning))
                    .unwrap_or_default()
            )
        } else if !pending.is_empty() {
            format!(
                "已选择 {} 首，准备{}",
                pending.len(),
                if kind == "lyrics" { "下载歌词" } else { "补全封面" }
            )
        } else {
            "还没有补全任务。请在音乐库批量选择歌曲后开始。".into()
        };
        self.ui.set_batch_summary(summary.into());
        self.ui.set_batch_has_task(!progress.id.is_empty());
        self.ui.set_batch_progress(
            progress.done as f32 / progress.rows.len().max(1) as f32,
        );
        self.ui.set_batch_embed_label(
            if kind == "lyrics" {
                "优先使用本地同名歌词并内嵌到音频标签；缺失时在线搜索下载后同样内嵌"
            } else {
                "优先使用本地同名或约定命名的封面并内嵌到音频标签；缺失时在线搜索下载后同样内嵌"
            }
            .into(),
        );
        // 插件未启用：本地来源照常，在线来源不可用（原版 pluginsNotice）
        self.ui.set_batch_plugins_notice(if self.ui.get_plugins_ok() {
            "".into()
        } else {
            "扩展插件未启用（设置 → 插件管理）：本地来源照常工作，在线来源不可用，相关曲目会在结果中逐项标注。".into()
        });
        // 四个按钮：文案为空即隐藏（原版 hidden 语义）
        self.ui.set_batch_start_label(
            if !started && !pending.is_empty() && !active {
                format!("开始补全 {} 首", pending.len()).into()
            } else {
                "".into()
            },
        );
        self.ui.set_batch_can_start(!active);
        self.ui.set_batch_cancel_label(if active {
            if progress.cancelling {
                "正在取消，等待当前请求结束…".into()
            } else {
                "取消任务".into()
            }
        } else {
            "".into()
        });
        self.ui.set_batch_can_cancel(!progress.cancelling);
        self.ui.set_batch_retry_label(
            if !active
                && progress
                    .rows
                    .iter()
                    .any(|row| matches!(row.status.as_str(), "failed" | "cancelled" | "review"))
            {
                "重试未完成项".into()
            } else {
                "".into()
            },
        );
        self.ui.set_batch_close_label(if active { "关闭（后台继续）" } else { "关闭" }.into());
        // 逐首结果行：任务结束后「需核对 / 失败 / 已取消」给手动核对按钮
        let rows: Vec<BatchItem> = progress
            .rows
            .iter()
            .map(|row| BatchItem {
                id: row.id.clone().into(),
                title: row.title.clone().into(),
                status: labels
                    .iter()
                    .find(|(key, _)| *key == row.status)
                    .map(|(_, label)| (*label).into())
                    .unwrap_or_else(|| row.status.clone().into()),
                message: row.message.clone().into(),
                review: !active
                    && matches!(row.status.as_str(), "review" | "failed" | "cancelled"),
            })
            .collect();
        self.ui.set_batch_rows(ModelRc::new(VecModel::from(rows)));
        // 常驻批量条：任务在跑显示「补全中 N/M」，结束收回并重刷曲库
        if active {
            self.ui.set_batch_report(true);
            self.ui.set_batch_report_label(
                format!("补全中 {}/{}", progress.done, progress.rows.len()).into(),
            );
        } else if self.ui.get_batch_report() {
            self.ui.set_batch_report(false);
            self.reload_library();
        }
    }

    fn close_batch(&self) {
        self.batch_open
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.ui.invoke_batch_close_pop();
    }

    /// 打开音乐解密弹层：默认输出目录 = 数据目录下 decrypted（原版 decryptInfo）。
    fn open_decrypt(&self) {
        {
            let mut output = self.decrypt_output.lock().unwrap_or_else(|e| e.into_inner());
            if output.is_empty() {
                *output = self.data_dir.join("decrypted").to_string_lossy().into_owned();
            }
        }
        self.decrypt_open
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.sync_decrypt();
        self.ui.invoke_show_decrypt();
    }

    /// 音乐解密整刷：任务快照 → 选择列表、按钮态、结果分页全部算好下发。
    fn sync_decrypt(&self) {
        let snapshot = self
            .decrypt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot();
        let busy = snapshot.active;
        let paths = self.decrypt_paths.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let fixed = self
            .decrypt_fixed
            .load(std::sync::atomic::Ordering::Relaxed);
        let auto_import = self
            .decrypt_auto_import
            .load(std::sync::atomic::Ordering::Relaxed);
        let failed_only = self
            .decrypt_failed_only
            .load(std::sync::atomic::Ordering::Relaxed);
        let output_dir = self.decrypt_output.lock().unwrap_or_else(|e| e.into_inner()).clone();

        self.ui.set_decrypt_backend_ok(sonora_core::decrypt::backend_path().is_some());
        self.ui.set_decrypt_selection_title(if paths.is_empty() {
            "未选择文件".into()
        } else {
            format!("已选择 {} 项", paths.len()).into()
        });
        let files: Vec<PickFile> = paths
            .iter()
            .map(|path| {
                let shown = display_path(path);
                PickFile {
                    name: shown
                        .rsplit(['\\', '/'])
                        .next()
                        .unwrap_or(&shown)
                        .to_string()
                        .into(),
                    path: shown.into(),
                }
            })
            .collect();
        self.ui.set_decrypt_files(ModelRc::new(VecModel::from(files)));
        self.ui.set_decrypt_fixed_output(fixed);
        self.ui.set_decrypt_output_dir(display_path(Path::new(&output_dir)).into());
        self.ui.set_decrypt_auto_import(auto_import);
        // 位置说明随模式变（原版 updateModeUi）
        self.ui.set_decrypt_output_note(
            if fixed {
                "歌曲集中保存到指定文件夹；加密原文件会备份到该目录的“源文件”子文件夹。已有文件不会覆盖。"
            } else {
                "解密产物直接保存到每首歌所在的文件夹，与本机的音乐文件放在一起；已有文件不会覆盖。"
            }
            .into(),
        );
        self.ui.set_decrypt_busy(busy);
        self.ui.set_decrypt_cancel_label(if busy {
            if snapshot.cancelling {
                "正在取消…".into()
            } else {
                "取消任务".into()
            }
        } else {
            "".into()
        });
        self.ui.set_decrypt_retry_label(
            if !busy
                && snapshot
                    .rows
                    .iter()
                    .any(|row| matches!(row.status.as_str(), "failed" | "cancelled"))
            {
                "重试失败与取消项".into()
            } else {
                "".into()
            },
        );
        // 处理结果面板：有过任务才出现
        let has_task = !snapshot.id.is_empty();
        self.ui.set_decrypt_has_task(has_task);
        if has_task {
            let completed = snapshot
                .rows
                .iter()
                .filter(|row| row.status == "done")
                .count();
            let failed = snapshot.rows.iter().filter(|row| row.status == "failed").count();
            let imported = snapshot
                .rows
                .iter()
                .filter(|row| row.status == "done" && row.imported)
                .count();
            self.ui.set_decrypt_summary(
                format!(
                    "已处理 {} / {} · 成功 {} · 失败 {} · 已入库 {}",
                    snapshot.done, snapshot.total, completed, failed, imported
                )
                .into(),
            );
            self.ui
                .set_decrypt_progress(snapshot.done as f32 / snapshot.total.max(1) as f32);
            self.ui
                .set_decrypt_current(display_path(Path::new(&snapshot.current)).into());
            self.ui
                .set_decrypt_error(snapshot.error.clone().unwrap_or_default().into());
            // 打开输出位置：跟随源文件 = 最后一个成功产物；固定 = 输出目录
            let reveal_target = if snapshot.output_mode == "source" {
                snapshot
                    .rows
                    .iter()
                    .filter(|row| row.status == "done")
                    .filter_map(|row| row.output.as_deref())
                    .last()
                    .map(PathBuf::from)
            } else if !output_dir.is_empty() {
                Some(PathBuf::from(&output_dir))
            } else {
                None
            };
            self.ui.set_decrypt_can_reveal(reveal_target.is_some());
            self.ui.set_decrypt_can_report(snapshot.report_path.is_some());
            // 分页：只看未完成项时过滤掉 done，每页 50 行
            let visible: Vec<&sonora_core::decrypt::DecryptRow> = snapshot
                .rows
                .iter()
                .filter(|row| !failed_only || row.status != "done")
                .collect();
            let pages = visible.len().div_ceil(50).max(1);
            let mut page = *self.decrypt_page.lock().unwrap_or_else(|e| e.into_inner());
            page = page.min(pages - 1);
            *self.decrypt_page.lock().unwrap_or_else(|e| e.into_inner()) = page;
            let status = [
                ("queued", "等待"),
                ("working", "处理中"),
                ("done", "完成"),
                ("failed", "失败"),
                ("cancelled", "已取消"),
            ];
            let rows: Vec<DecryptItem> = visible
                .iter()
                .skip(page * 50)
                .take(50)
                .map(|row| DecryptItem {
                    head: format!(
                        "{} · {}{}{}",
                        status
                            .iter()
                            .find(|(key, _)| *key == row.status)
                            .map(|(_, label)| *label)
                            .unwrap_or(&row.status),
                        row.platform,
                        if row.reused { " · 复用结果" } else { "" },
                        if row.imported { " · 已入库" } else { "" },
                    )
                    .into(),
                    source: display_path(Path::new(&row.source)).into(),
                    error: row.error.clone().unwrap_or_default().into(),
                    output: row
                        .output
                        .as_deref()
                        .map(|output| display_path(Path::new(output)).into())
                        .unwrap_or_default(),
                    failed: row.status == "failed",
                })
                .collect();
            self.ui.set_decrypt_rows(ModelRc::new(VecModel::from(rows)));
            self.ui.set_decrypt_failed_only(failed_only);
            self.ui.set_decrypt_pagination(
                if visible.is_empty() {
                    "暂无结果".to_string()
                } else {
                    format!("{} / {} 页", page + 1, pages)
                }
                .into(),
            );
            self.ui.set_decrypt_can_prev(page > 0);
            self.ui.set_decrypt_can_next((page + 1) * 50 < visible.len());
        }
        // 任务结束：自动入库时重刷曲库，补一条完成提示（原版 poll 的收尾）
        if self.decrypt_active.load(std::sync::atomic::Ordering::Relaxed) && !busy {
            self.decrypt_active
                .store(false, std::sync::atomic::Ordering::Relaxed);
            if auto_import {
                self.reload_library();
            }
            if !snapshot.current.is_empty() {
                self.notify(&snapshot.current);
            }
        }
        if busy {
            self.decrypt_active
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 解密提交：当前选择 + 输出模式 + 自动入库 → 内核起子进程逐首跑。
    fn start_decrypt(&self) {
        let paths = self.decrypt_paths.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let fixed = self
            .decrypt_fixed
            .load(std::sync::atomic::Ordering::Relaxed);
        let auto_import = self
            .decrypt_auto_import
            .load(std::sync::atomic::Ordering::Relaxed);
        let output = if fixed {
            let dir = self.decrypt_output.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if dir.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(&dir))
            }
        } else {
            None
        };
        let Some(backend) = sonora_core::decrypt::backend_path() else {
            self.notify("未找到解密后台，请使用包含 qkkdecrypt 文件夹的完整便携包");
            return;
        };
        let ctx = sonora_core::decrypt::DecryptContext {
            data: self.data_dir.clone(),
            covers: self.data_dir.join("covers"),
            db: self.db.clone(),
            backend,
            quality_merge: Settings::load(&self.db).auto_quality_merge,
        };
        let names: Vec<String> = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        match self
            .decrypt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start(names, output, auto_import, ctx)
        {
            Ok(_) => {
                *self.decrypt_page.lock().unwrap_or_else(|e| e.into_inner()) = 0;
                self.decrypt_failed_only
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                self.sync_decrypt();
            }
            Err(error) => self.notify(&error.to_string()),
        }
    }

    /// 打开输出位置 / 报告：explorer 打开目录或文件所在目录。
    fn reveal_path(&self, target: &Path) {
        let target = target.to_path_buf();
        let dir = if target.is_dir() {
            target
        } else {
            target.parent().map(Path::to_path_buf).unwrap_or(target)
        };
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }

    fn close_decrypt(&self) {
        self.decrypt_open
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.ui.invoke_decrypt_close_pop();
    }

    /// 工具弹层的进度轮询：弹层开着时每 1s 整刷一次（tick 是 100ms，节流 10 倍）。
    /// 补全任务即使弹层没开也要轮：结束后要收批量条、重刷曲库。
    fn tick_tool_popups(&self) {
        let count = self
            .tool_poll
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if count % 10 != 0 {
            return;
        }
        if self.batch_open.load(std::sync::atomic::Ordering::Relaxed)
            || self.metadata.snapshot(&self.data_dir).active
        {
            self.sync_batch();
        }
        if self.decrypt_open.load(std::sync::atomic::Ordering::Relaxed) {
            self.sync_decrypt();
        } else if self
            .decrypt_active
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            self.sync_decrypt();
        }
    }

    /// 按当前主题重算五档场景色；封面缺失时退回中性灰。
    fn apply_scene(&self, dark: bool) {
        let tones = *self.tones.lock().unwrap_or_else(|e| e.into_inner());
        let scene = palette::scene_palette(tones.as_ref(), dark);
        self.ui.set_scene_base(scene.base);
        self.ui.set_scene_soft(scene.soft);
        self.ui.set_scene_accent(scene.accent);
        self.ui.set_scene_lyric(scene.lyric);
        self.ui.set_scene_record(scene.record);
    }

    /// 听歌页频谱：引擎 64 个 bin，按 16ms 帧做平滑包络，只在页面打开时更新。
    /// S146：降低密度直接输出 64 根（不再插值成 128 根），并提供平滑起落包络。
    fn tick_spectrum(&self) {
        if !self.ui.get_listening() {
            return;
        }
        // 原版 viz_enabled 的三道闸口：内核停喂频谱、#npf-spectrum.hidden、
        // 频谱 poll 降到 800ms。这里对齐「页面关掉频谱时不再逐帧算包络」：
        // 关的那一刻按 visualizer.clear() 清零一次柱高与能量，之后直接返回。
        // 用既有模型逐行通知清零，不换 ModelRc（不重建 64 个 repeater 行）。
        if !self.ui.get_viz() {
            let model = self.ui.get_spectrum();
            let zeros = vec![0.0f32; model.row_count()];
            let updated = reconcile_eq_rows(model.clone(), zeros);
            if updated != model {
                self.ui.set_spectrum(updated);
            }
            self.ui.set_spectrum_energy(0.0);
            self.spectrum
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fill(0.0);
            return;
        }
        let raw = {
            let guard = self
                .engine
                .shared
                .spectrum
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let mut smooth = self.spectrum.lock().unwrap_or_else(|e| e.into_inner());
        if smooth.len() != raw.len() {
            smooth.resize(raw.len(), 0.0);
        }
        // 原版 visualizer：起音时间常数约 65ms、衰减约 220ms（16ms 一帧的指数逼近）
        for (slot, value) in smooth.iter_mut().zip(raw.iter()) {
            let target = value.clamp(0.0, 1.0);
            let alpha = if target > *slot { 0.22 } else { 0.07 };
            *slot += (target - *slot) * alpha;
        }
        let bars: Vec<f32> = smooth
            .iter()
            .map(|value| {
                if *value > 0.001 {
                    // S146：视觉增益。实曲的频带峰值多集中在 0.02~0.2，直接 pow(v,.62)
                    // 只有几像素高（“就冒出一点点”）；先放大 2.6 倍再开 .55 次方，动态更明显。
                    ((*value * 2.6).min(1.0)).powf(0.55)
                } else {
                    0.0
                }
            })
            .collect();
        // 原版 visualizer.js 每帧把 128 个平滑 bin 的均值写进 --spectrum-energy，
        // 星轨刻度环 / 光晕 / 雾层共用它做轻微提亮；这里 64 bin 同口径。
        let energy = if smooth.is_empty() {
            0.0
        } else {
            smooth.iter().sum::<f32>() / smooth.len() as f32
        };
        drop(smooth);
        self.ui.set_spectrum_energy(energy);
        // 复用 reconcile_eq_rows：只通知真正变化的 bin，不再每 16ms 换掉整个 ModelRc。
        // 换模型会让 `for value[index] in root.spectrum` 的 64 个 repeater 行整体重建；
        // Slint 的 Model 文档同样建议「operate on the model and send changes through
        // the ModelNotify rather than resetting the property with a different model」。
        let model = self.ui.get_spectrum();
        let updated = reconcile_eq_rows(model.clone(), bars);
        if updated != model {
            self.ui.set_spectrum(updated);
        }
    }

    /// 引擎提示条：state.notice 变化时弹出，约 4.5 秒后自动收起。
    /// 引擎自身对同一文案有去重（experience.rs），这里再记一层「文案没变就不重弹」，
    /// 免得清空前每帧都刷新计时。notice 被引擎清空时立刻收起。
    fn tick_notice(&self, notice: Option<&str>) {
        // 引擎提示入 toast 队列：变化才入队（notice_seen 去重），到期由队列自己收
        let changed = {
            let mut seen = self
                .notice_seen
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if seen.as_deref() == notice {
                false
            } else {
                *seen = notice.map(str::to_string);
                true
            }
        };
        if changed {
            if let Some(text) = notice {
                self.toast_push("info", text);
            }
        }
    }

    /// 播放状态轮询：引擎每 250ms 发布一次，UI 以 100ms 采样，进度条足够顺滑。
    fn tick(self: &Arc<Self>) {
        // S162: follow Windows snap/maximize/restore as well as our own button.
        let maximized = self.ui.window().is_maximized();
        if self.ui.get_window_maximized() != maximized {
            self.ui.set_window_maximized(maximized);
        }
        let audio_state = {
            let guard = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        // 期间有视频会话时，播放条/进度/播放态全部改由视频状态驱动（原版 videoPlayerState）：
        // 底部播放条与内嵌页进度同步、播放键同时控制视频，不再显示另播的歌曲。
        let overlay = self.video_overlay_state(&audio_state);
        let video_active = overlay.is_some();
        let state = overlay.unwrap_or(audio_state);

        if self.ui.get_playing() != state.playing {
            self.ui.set_playing(state.playing);
        }
        // Theme.playing 是均衡条动画 / 行首图标的实时来源：必须与引擎逐拍对账。
        // 原来只在 ui.playing 变化时「顺带」写一次，两个状态源一旦漂移（例如某条路径
        // 先写了 ui.playing）就再也不会纠正，表现就是暂停后动画 / 图标残留。
        if self.ui.global::<Theme>().get_playing() != state.playing {
            self.ui.global::<Theme>().set_playing(state.playing);
        }
        self.ui.set_volume(state.volume as f32);
        self.ui.set_position_text(fmt_ms(state.position_ms).into());
        self.ui.set_duration_text(fmt_ms(state.duration_ms).into());
        let progress = if state.duration_ms > 0 {
            (state.position_ms as f32 / state.duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.ui.set_progress(progress);
        // ── 播放条完整状态 ──────────────────────────────────────────────
        self.ui.set_duration_ms(state.duration_ms as f32);
        self.ui.set_muted(state.muted);
        // 原版 #silent-badge：引擎无输出设备时常驻侧栏底部
        self.ui.set_audio_silent(state.status == "output-unavailable");
        self.ui.set_volume_percent(format!("{:.0}%", state.volume * 100.0).into());
        // 本地曲目整体可读，缓冲段铺满（对应原版 seek-buffer 满格）；失效/网络源留空
        let readable = state
            .track
            .as_ref()
            .map(|t| std::path::Path::new(&t.path).is_file())
            .unwrap_or(false);
        self.ui.set_buffer(if readable { 1.0 } else { 0.0 });
        self.ui.set_bar_relocate_visible(
            state
                .track
                .as_ref()
                .map(|t| !std::path::Path::new(&t.path).is_file())
                .unwrap_or(false),
        );
        // S073/S075：播放条徽章与播放工具读数都取自同一份引擎快照（原版 paint）。
        self.ui.set_bar_position_ms(state.position_ms as f32);
        self.ui.set_bar_speed_badge(
            if (state.speed - 1.0).abs() > 0.001 {
                format!("{:.2}×", state.speed)
            } else {
                String::new()
            }
            .into(),
        );
        let ab_badge = if state.ab_loop.is_some() {
            "AB"
        } else if state.pending_a.is_some() {
            "已标 A"
        } else {
            ""
        };
        self.ui.set_bar_ab_badge(ab_badge.into());
        let stop_condition = if state.stop_condition.is_empty() {
            "off"
        } else {
            state.stop_condition.as_str()
        };
        self.ui.set_bar_stop_condition(stop_condition.into());
        self.ui.set_bar_sleep_badge(
            match stop_condition {
                "countdown" => fmt_ms(state.sleep_timer.unwrap_or(0).saturating_mul(1000)),
                "current" => "本曲后暂停".to_string(),
                "queue" => "队列后暂停".to_string(),
                _ => String::new(),
            }
            .into(),
        );
        let ab_a_ms = state.ab_loop.map(|(a, _)| a).or(state.pending_a).unwrap_or(0);
        let ab_b_ms = state
            .ab_loop
            .and_then(|(_, b)| if b != 0 { Some(b) } else { None })
            .or(if state.position_ms != 0 {
                Some(state.position_ms)
            } else {
                None
            })
            .unwrap_or(0);
        self.ui
            .set_bar_ab_a_default(format!("{:.1}", ab_a_ms as f64 / 1000.0).into());
        self.ui
            .set_bar_ab_b_default(format!("{:.1}", ab_b_ms as f64 / 1000.0).into());
        self.ui
            .set_bar_speed_default(format!("{}", state.speed).into());
        self.ui.set_bar_ab_summary(
            match state.ab_loop {
                Some((a, b)) => format!("循环 {} – {}", fmt_ms(a), fmt_ms(b)),
                None => match state.pending_a {
                    Some(a) => format!("已标 A：{}，继续播放或定位后标 B", fmt_ms(a)),
                    None => "未设置循环".to_string(),
                },
            }
            .into(),
        );
        self.ui.set_bar_timer_status(
            match state.sleep_timer {
                Some(secs) => format!(
                    "剩余 {}（暂停时仍计时）",
                    fmt_ms(secs.saturating_mul(1000))
                ),
                None => match stop_condition {
                    "current" => "当前条目结束后暂停，手动换曲取消".to_string(),
                    "queue" => "播到可见待播末尾暂停，增删同步更新".to_string(),
                    _ => "没有停止任务".to_string(),
                },
            }
            .into(),
        );
        // S076：当前倒计时任务的剩余进度（相对设定总时长；暂停仍计时）
        let timer_progress = match state.sleep_timer {
            Some(remaining) if remaining > 0 => {
                let mut total = self
                    .sleep_total_secs
                    .load(std::sync::atomic::Ordering::Relaxed);
                if total < remaining {
                    total = remaining;
                    self.sleep_total_secs
                        .store(total, std::sync::atomic::Ordering::Relaxed);
                }
                (remaining as f32 / total.max(1) as f32).clamp(0.0, 1.0)
            }
            Some(_) => 0.0,
            None => {
                self.sleep_total_secs
                    .store(0, std::sync::atomic::Ordering::Relaxed);
                0.0
            }
        };
        if (self.ui.get_bar_timer_progress() - timer_progress).abs() > 0.001 {
            self.ui.set_bar_timer_progress(timer_progress);
        }
        // S079：实际输出 + 引擎提示（原版 openSound 的 paint）
        let mut actual_output = match state.output_device.as_deref() {
            Some(name) if !name.trim().is_empty() => format!("实际输出：{name}"),
            _ => "实际输出：不可用，已暂停".to_string(),
        };
        if let Some(notice) = state.notice.as_deref() {
            if !notice.trim().is_empty() {
                actual_output.push_str(" · ");
                actual_output.push_str(notice);
            }
        }
        if self.ui.get_bar_output_actual().as_str() != actual_output {
            self.ui.set_bar_output_actual(actual_output.into());
        }
        self.tick_notice(state.notice.as_deref());

        if std::env::var_os("SONORA_SLINT_TRACE").is_some() {
            eprintln!(
                "trace: playing={} pos={} dur={} track={:?} status={} notice={:?}",
                state.playing,
                state.position_ms,
                state.duration_ms,
                state.track.as_ref().map(|t| t.title.clone()),
                state.status,
                state.notice
            );
        }
        #[cfg(target_os = "windows")]
        if let Some(controls) = self
            .media_controls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            controls.update(state.track.as_ref(), state.playing, state.position_ms);
        }
        // 睡眠定时倒计时（eq.017）：mm:ss 递减，关闭时显示「关闭」
        {
            let label = match state.sleep_timer {
                Some(0) => "即将停止".to_string(),
                Some(seconds) => {
                    let minutes = seconds / 60;
                    let rest = seconds % 60;
                    if minutes > 0 {
                        format!("{minutes} 分 {rest} 秒")
                    } else {
                        format!("{rest} 秒")
                    }
                }
                None => "关闭".to_string(),
            };
            if self.ui.get_eq_sleep_text() != label {
                self.ui.set_eq_sleep_text(label.into());
            }
        }
        self.tick_tool_popups();
        self.tick_toasts();
        self.tick_repair();
        self.tick_tidy();
        self.tick_bundle();
        self.tick_spectrum_report();
        self.tick_hotkey_actions();
        self.tick_cover_search();
        self.tick_lyric_download();
        // 歌词面板的行模型跟着活动行走（与听歌页整屏歌词同一份歌词对象）
        if self.ui.get_lyrics_panel_open() {
            self.sync_lyrics_panel();
        }
        // 帮助页搜索：查询词变了就重算 FAQ 列表
        {
            let query = self.ui.get_help_query().to_string();
            let mut last = self.help_query.lock().unwrap_or_else(|e| e.into_inner());
            if *last != query {
                *last = query.clone();
                push_help_faqs(self, &query);
            }
        }
        // 单实例转发：别的实例用「打开方式」发来的媒体文件（data/.open-files.json）
        self.tick_open_files();

        // 歌词重载：时间校准落盘、导入/下载完成后在这里统一重读（UI 线程不碰磁盘）
        if self
            .lyrics_reload
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            if let Some(track) = self.now_track() {
                self.sync_lyrics(&track);
            }
            if self.ui.get_lyric_download_open() {
                if let Some(track) = self
                    .lyric_dl_track
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    self.sync_lyric_download_for(&track);
                }
            }
        }
        // 歌词搜索状态（后台线程只写原子量与候选表，界面刷新在这里）
        {
            let next = self
                .lyric_search_state
                .load(std::sync::atomic::Ordering::Relaxed);
            if next != self.ui.get_lyric_search_state() {
                let picks: Vec<NpPick> = self
                    .lyric_picks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .enumerate()
                    .map(|(index, candidate)| NpPick {
                        idx: index as i32,
                        title: candidate.title.clone().into(),
                        artist: candidate.artist.clone().into(),
                        detail: format!(
                            "{} · {}",
                            candidate.provider,
                            fmt_ms(candidate.duration_ms)
                        )
                        .into(),
                    })
                    .collect();
                self.ui
                    .set_lyric_picks(ModelRc::new(VecModel::from(picks)));
                self.ui.set_lyric_search_state(next);
            }
            let note = self
                .lyric_search_note
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if self.ui.get_lyric_search_note().as_str() != note {
                self.ui.set_lyric_search_note(note.into());
            }
        }
        // 播放速度 / 睡眠定时读数（更多菜单里显示当前值）
        {
            let (speed, sleep) = {
                let guard = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
                (guard.speed, guard.sleep_timer)
            };
            let speed_text = format!("{speed:.2}×");
            if self.ui.get_speed_label().as_str() != speed_text {
                self.ui.set_speed_label(speed_text.into());
            }
            let sleep_text = match sleep {
                None => "关闭".to_string(),
                Some(secs) => format!("{} 分", (secs + 59) / 60),
            };
            if self.ui.get_sleep_label().as_str() != sleep_text {
                self.ui.set_sleep_label(sleep_text.into());
            }
        }


        // 扫描 / 导入完成后重建曲库视图
        if self
            .reload_flag
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            self.reload_library();
        }
        // 新导入音频的自动开播：曲库已重载后由 UI 线程走统一入口（视频存活先让位）
        if let Some(id) = self
            .pending_audio_play
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            self.play_from(vec![id], 0);
        }
        // 全局快捷键投递的传输动作：与播放条同一套视频/音频分流
        if let Some(action) = self
            .pending_transport
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            match action {
                0 => self.transport_toggle(),
                1 => self.transport_step(1),
                -1 => self.transport_step(-1),
                _ => {}
            }
        }

        // 状态槽作为一次性消息读取。进行中的任务保留横条，结果交给有到期时间的 toast；
        // 后台补封面、搜索和翻页不会再次展示已完成的扫描结果。
        let mv_message = self.mv_status.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(message) = mv_message {
            if message.starts_with("正在") {
                self.ui.set_mv_status(message.into());
            } else {
                self.ui.set_mv_status("".into());
                if message.contains("失败：") {
                    self.notify_err(&message);
                } else {
                    self.notify(&message);
                }
            }
        }

        // MV 页后台封面/分辨率补齐完成 → 重刷卡片。
        if self
            .mv_dirty
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            self.refresh_mv();
        }
        {
            let scan = self
                .scan_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            match scan {
                Some((done, total, name)) => {
                    // set-lib.009：真正的进度条 + 当前文件（取文件名，避免整条路径撑破布局）。
                    let current = std::path::Path::new(&name)
                        .file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| name.clone());
                    let label = if total > 0 {
                        format!("正在导入 {done}/{total} · {current}")
                    } else {
                        format!("正在导入 · {current}")
                    };
                    self.ui.set_count_text(label.into());
                    self.ui.set_scan_active(true);
                    self.ui.set_scan_progress(if total > 0 {
                        (done as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    });
                    self.ui.set_scan_done(if total > 0 {
                        format!("{done}/{total}").into()
                    } else {
                        "".into()
                    });
                    self.ui.set_scan_current(current.into());
                }
                // 扫描结束主动复位，不再靠 reload_library 间接改计数行。
                None => {
                    self.ui.set_scan_active(false);
                    self.ui.set_scan_progress(0.0);
                    self.ui.set_scan_done("".into());
                    self.ui.set_scan_current("".into());
                }
            }
        }

        // S061：桌面歌词窗口真实可见性自愈（外部隐藏/关闭后状态不错位）。
        if let Some(window) = self
            .desktop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let visible = window.window().is_visible();
            if visible != self.ui.get_desktop_lyrics_on() {
                self.desktop_shown
                    .store(visible, std::sync::atomic::Ordering::Relaxed);
                self.ui.set_desktop_lyrics_on(visible);
            }
        }
        // 双语：桌面歌词按设置里的 lyric_mode 决定是否显示译文（原版双语开关）。
        if self
            .desktop_shown
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            let settings = Settings::load(&self.db);
            let show_translation = settings.lyric_mode != "original";
            if let Some(window) = self
                .desktop
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                window.set_show_translation(show_translation);
                window.set_bilingual(show_translation);
                window.set_theme_dark(settings.theme != "light");
                window.set_click_through(settings.desktop_lyrics.click_through);
                // 双语切换会改变 size_for 的高度（多一行译文），同步窗口尺寸。
                sync_desktop_size(window, &settings.desktop_lyrics, &self.db);
            }
        }
        self.ui
            .set_queue_mode_text(mode_text(&state.mode).into());
        self.ui.set_queue_undo_seconds(state.undo_seconds as i32);
        self.sync_queue_menu(&state);
        if self.ui.get_queue_open() {
            let changed = self.queue_snapshot.lock().unwrap_or_else(|e| e.into_inner())
                .as_ref().is_none_or(|(ids, keys, index)| {
                    ids != &state.queue || keys != &state.queue_keys || *index != state.queue_index
                });
            if changed { self.refresh_queue_rows(); }
        }

        // 托盘：悬停提示跟着播放状态走，面板失焦即收（原版 tray 的 tooltip + blur）
        self.tick_tray(
            state.playing,
            state
                .track
                .as_ref()
                .map(|track| (track.title.as_str(), track.artist.as_str())),
        );

        let current_id = state.track.as_ref().map(|t| t.id.clone());
        let previous = {
            let mut shown = self.shown_track.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *shown, current_id.clone())
        };

        // S025：当前曲目有绑定可用 MV 且未在播视频时，播放条显示「播放此歌曲的 MV」按钮
        let has_mv = state.track.as_ref().is_some_and(|track| {
            let videos = self
                .videos
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            videos.iter().any(|video| {
                video.available && video.track_ids.iter().any(|id| id == &track.id)
            })
        });
        let show_mv = has_mv
            && self
                .video_session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            && self.ui.get_current_view() != 10;
        if self.ui.get_now_has_mv() != show_mv {
            self.ui.set_now_has_mv(show_mv);
        }

        if previous != current_id {
            if let Some(track) = &state.track {
                self.ui.set_now_title(track.title.clone().into());
                self.ui.set_now_artist(track.artist.clone().into());
                self.ui.set_now_album(track.album.clone().into());
                self.ui.set_now_tier(Self::badge_of(track).into());
                self.ui
                    .set_np_tags(ModelRc::new(VecModel::from(Self::np_tags(track))));
                let liked = self.db.stats(&track.id).map(|s| s.favorite).unwrap_or(false);
                self.ui.set_now_liked(liked);
                self.ui.set_now_badge(Self::badge_of(track).into());
                let cover = track
                    .cover_path
                    .as_deref()
                    .filter(|path| std::path::Path::new(path).is_file())
                    .and_then(|path| slint::Image::load_from_path(std::path::Path::new(path)).ok());
                self.ui.set_now_cover(cover.unwrap_or_default());
                // S051：播放条封面 52px，用 96 档缩略图（Skia 只有线性采样，
                // 直接拿千级原图缩到 52px 会发虚/锯齿；原版由 Chromium 做高质量缩放）。
                self.ui
                    .set_now_bar_cover(self.cover_display_for(track.cover_path.as_deref(), 52));
                // 封面取色 → 场景色（原版 color.js 的 coverTones/scenePalette）
                let tones = track
                    .cover_path
                    .as_deref()
                    .filter(|path| std::path::Path::new(path).is_file())
                    .and_then(palette::tones_from_path);
                *self.tones.lock().unwrap_or_else(|e| e.into_inner()) = tones;
                self.apply_scene(self.ui.get_theme_dark());
                if video_active {
                    // 视频有自己的字幕设置（原版 ensureLyrics：视频字幕请在视频播放器中设置）
                    *self.lyrics.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    *self.lyric_pairs.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
                    *self.romaji_pairs.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
                    self.ui
                        .set_lyric_empty("视频字幕请在视频播放器中设置".into());
                } else {
                    self.sync_lyrics(track);
                }
            } else {
                self.ui.set_now_title("未在播放".into());
                self.ui.set_now_artist("".into());
                self.ui.set_now_album("".into());
                self.ui.set_now_tier("".into());
                self.ui.set_np_tags(ModelRc::new(VecModel::from(Vec::new())));
                self.ui.set_now_cover(slint::Image::default());
                self.ui.set_now_bar_cover(slint::Image::default());
                *self.tones.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.apply_scene(self.ui.get_theme_dark());
            }
            // 行高亮跟着当前曲目走：各列表只改旧 / 新两行，不重建整表
            self.sync_playing_rows(current_id.as_deref());
        }

        let switched = self.output_selection.result.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(result) = switched {
            self.output_selection.busy.store(false, std::sync::atomic::Ordering::Release);
            match result {
                Ok(config) => {
                    self.persist(&[
                        ("output_device", serde_json::json!(config.device)),
                        ("wasapi_exclusive", serde_json::json!(config.exclusive)),
                    ]);
                    let name = config.device.as_deref().unwrap_or("系统默认设备");
                    self.ui.set_output_device(name.into());
                    self.ui.set_exclusive(config.exclusive);
                    self.notify(&format!("已连接 · {name}"));
                    self.ui
                        .set_bar_output_status(format!("已连接 · {name}").into());
                    self.sync_output_menu_state();
                }
                Err(error) => {
                    self.notify_err(&error);
                    self.ui
                        .set_bar_output_status(format!("连接失败：{error}").into());
                    self.sync_output_menu_state();
                }
            }
        }
        // 输出设备下拉：后台枚举完成后把列表推到页面（仅一次）。
        if self
            .output_devices_loaded
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            let for_menu = self
                .output_refresh_for_menu
                .swap(false, std::sync::atomic::Ordering::Relaxed);
            let list = self
                .output_devices
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            // S203：只把当前接入的设备算作可用；插孔空置的端点带 available=false 置灰。
            let extra = list.iter().filter(|(_, live)| *live).count();
            let current = self.ui.get_output_device().to_string();
            let saved = Settings::load(&self.db)
                .output_device
                .unwrap_or_default();
            let mut rows = vec![DeviceOption {
                name: "系统默认设备".into(),
                current: current == "系统默认设备" || current.trim().is_empty(),
                available: true,
            }];
            let mut listed: HashSet<String> = HashSet::new();
            for (name, live) in list {
                listed.insert(name.clone());
                rows.push(DeviceOption {
                    current: name == current,
                    name: name.into(),
                    available: live,
                });
            }
            // 偏好设备已完全不在枚举里（蓝牙关机、USB 拔掉）：保留置灰一行，不丢偏好。
            if !saved.is_empty() && !listed.contains(&saved) {
                rows.push(DeviceOption {
                    current: saved == current,
                    name: saved.into(),
                    available: false,
                });
            }
            self.ui.set_device_options(ModelRc::new(VecModel::from(rows)));
            if for_menu {
                // S079：更多菜单「声音与输出」请求的设备列表，只更新菜单而不弹设置页下拉
                self.sync_output_menu_state();
                let status = if extra > 0 {
                    format!("已刷新设备列表（{extra} 个可用设备）")
                } else {
                    "没有枚举到额外输出设备，可使用系统默认".to_string()
                };
                self.ui.set_bar_output_status(status.into());
            } else {
                self.ui.set_device_options_open(true);
            }
        }

        // 实时输出链路状态：把引擎快照里的采样率 / 独占位深 / FIR / 蓝牙汇总成一行，
        // 同时刷新采样率徽标。只在变化时写，避免每帧重设打断绑定。
        {
            let (rate, bit_perfect, connected) = {
                let guard = self.engine.state.lock().unwrap_or_else(|e| e.into_inner());
                (guard.output_rate, guard.bit_perfect, guard.output_device.is_some())
            };
            let rate_text = if rate > 0 {
                format!("{:.1} kHz", rate as f64 / 1000.0)
            } else {
                "— kHz".to_string()
            };
            if self.ui.get_sample_rate().as_str() != rate_text {
                self.ui.set_sample_rate(rate_text.into());
            }
            let link = {
                let dev = self.ui.get_output_device().to_string();
                let dev = if dev.trim().is_empty() {
                    "系统默认设备".to_string()
                } else {
                    dev
                };
                let mode = if !connected {
                    "未连接"
                } else if dev.starts_with(sonora_core::audio::output::ASIO) {
                    "声道 1 / 2"
                } else if bit_perfect {
                    "Bit-Perfect 独占"
                } else if self.ui.get_exclusive() {
                    "独占"
                } else {
                    "共享"
                };
                let mut parts = vec![format!("{dev} · {mode}")];
                if rate > 0 {
                    parts.push(format!("{:.1} kHz", rate as f64 / 1000.0));
                }
                let bt = sonora_core::eq_profiles::infer_device_kind(&dev)
                    == sonora_core::eq_profiles::DeviceKind::Earbuds;
                if bt {
                    parts.push("蓝牙".into());
                }
                parts.join(" · ")
            };
            if self.ui.get_signal_text().as_str() != link {
                self.ui.set_signal_text(link.into());
            }
        }
    }

    /// S232：离开听歌页（含全屏封面）的统一收口。
    /// 听歌页覆盖整个窗口并自带 WindowMoveArea；只切 current-view 不收它，
    /// 标题栏仍被盖住、WindowMoveArea 又因 cover-fullscreen 关闭，整窗就拖不动。
    fn collapse_listening(&self) {
        if self.ui.get_cover_fullscreen() {
            self.set_cover_fullscreen(false);
        }
        self.ui.set_listening(false);
    }

    /// 覆盖全屏开关：进入前记住窗口几何，退出后原样还原（#31）。
    /// 直接 set_fullscreen(false) 在部分平台上不会把窗口摆回原位，
    /// 所以这里显式写回进入前的物理坐标与尺寸。
    fn set_cover_fullscreen(&self, on: bool) {
        if self.ui.get_cover_fullscreen() == on {
            return;
        }
        if on {
            let pos = self.ui.window().position();
            let size = self.ui.window().size();
            *self
                .cover_fs_geometry
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some((pos, size));
        }
        self.ui.set_cover_fullscreen(on);
        self.ui.window().set_fullscreen(on);
        if !on {
            self.ui.window().set_maximized(false);
            let saved = self
                .cover_fs_geometry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some((pos, size)) = saved {
                self.ui.window().set_size(size);
                self.ui.window().set_position(pos);
            }
        }
    }
}


/// Windows 11 圆角：原版窗口四角是系统圆弧，Slint 的 no-frame 窗口默认直角。
/// 用 DWM 的 DWMWA_WINDOW_CORNER_PREFERENCE 交给系统绘制圆角（阴影一并处理）。
/// 注意：必须等原生窗口建好（show 之后的事件循环里）才有 HWND。
#[cfg(target_os = "windows")]
fn apply_window_chrome(ui: &AppWindow) {
    let weak = ui.as_weak();
    slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use slint::winit_030::WinitWindowAccessor;

        ui.window().with_winit_window(|w| {
            let Ok(handle) = w.window_handle() else {
                return;
            };
            let RawWindowHandle::Win32(h) = handle.as_raw() else {
                return;
            };
            let hwnd = h.hwnd.get() as *mut core::ffi::c_void;

            #[link(name = "dwmapi")]
            extern "system" {
                fn DwmSetWindowAttribute(
                    hwnd: *mut core::ffi::c_void,
                    attr: u32,
                    pv: *const core::ffi::c_void,
                    size: u32,
                ) -> i32;
            }

            const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
            const DWMWCP_ROUND: i32 = 2;
            let hr = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &DWMWCP_ROUND as *const i32 as *const core::ffi::c_void,
                    std::mem::size_of::<i32>() as u32,
                )
            };
            if std::env::var_os("SONORA_SLINT_TRACE").is_some() {
                let line = format!("dwm corner hr={hr}\n");
                eprintln!("TRACE {line}");
                std::fs::write(data_dir_for_trace().join("dwm-corner.log"), line).ok();
            }
        });
    })
    .ok();
}

#[cfg(not(target_os = "windows"))]
fn apply_window_chrome(_ui: &AppWindow) {}

/// 把 OLE IDropTarget 注册到主窗口（HWND 只有 show 之后才存在）。
/// `on_drop` 在事件循环线程（OLE 按消息走）回调；悬停进入/离开写回 `drop-hover` 显示遮罩。
/// 与 apply_window_chrome 一样走 invoke_from_event_loop，拿到 Win32 HWND 再注册。
#[cfg(target_os = "windows")]
fn install_window_drop(
    ui: &AppWindow,
    on_drop: impl Fn(Vec<std::path::PathBuf>) + Send + 'static,
) {
    let weak = ui.as_weak();
    let hover_weak = ui.as_weak();
    slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use slint::winit_030::WinitWindowAccessor;
        ui.window().with_winit_window(|w| {
            let Ok(handle) = w.window_handle() else {
                return;
            };
            let RawWindowHandle::Win32(h) = handle.as_raw() else {
                return;
            };
            let hwnd = h.hwnd.get() as isize;
            let hw = hover_weak.clone();
            let ok = ole_drop::install(
                hwnd,
                on_drop,
                move |active| {
                    if let Some(ui) = hw.upgrade() {
                        ui.set_drop_hover(active);
                    }
                },
            );
            if std::env::var_os("SONORA_SLINT_TRACE").is_some() {
                eprintln!("TRACE ole drop install ok={ok}");
            }
        });
    })
    .ok();
}

#[cfg(not(target_os = "windows"))]
fn install_window_drop(
    _ui: &AppWindow,
    _on_drop: impl Fn(Vec<std::path::PathBuf>) + Send + 'static,
) {
}

fn data_dir_for_trace() -> std::path::PathBuf {
    std::env::var_os("SONORA_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// 开发期尺寸诊断：SONORA_SLINT_TRACE=1 时打印窗口逻辑/物理/外部尺寸。
fn trace_window_size(ui: &AppWindow) {
    if std::env::var_os("SONORA_SLINT_TRACE").is_none() {
        return;
    }
    let weak = ui.as_weak();
    slint::invoke_from_event_loop(move || {
        let Some(ui) = weak.upgrade() else { return };
        use slint::winit_030::WinitWindowAccessor;
        let logical = ui.window().size();
        let sizes = ui.window().with_winit_window(|w| {
            let inner = w.inner_size();
            let outer = w.outer_size();
            (inner.width, inner.height, outer.width, outer.height, w.scale_factor())
        });
        let line = format!(
            "logical={}x{} winit={:?}\n",
            logical.width, logical.height, sizes
        );
        eprintln!("TRACE window {line}");
        // Start-Process 不转发 stderr，同时落盘一份便于核对
        let path = data_dir_for_trace().join("window-size.log");
        std::fs::write(path, line).ok();
    })
    .ok();
}

// Output selection transaction (UI tick commits persisted selection only after stream opens).
struct PendingOutputSelection {
    result: std::sync::Mutex<Option<Result<sonora_core::audio::OutputConfig, String>>>,
    busy: std::sync::atomic::AtomicBool,
}

/// 命令行里的媒体文件（文件关联 "%1" / 拖到 exe 上）：跳过旗标参数，
/// 相对路径按 cwd 展开，只收真实存在的音频/视频文件。
fn collect_cli_media_files() -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_default();
    std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with('-'))
        .map(|arg| {
            let path = Path::new(&arg);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                cwd.join(path)
            }
        })
        .filter(|path| {
            path.is_file()
                && (sonora_core::util::is_audio_file(path) || sonora_core::video::is_video(path))
        })
        .collect()
}

/// 已有实例在跑：把本次命令行的媒体文件写进 data/.open-files.json 给它消费
/// （tick 轮询），再唤起其窗口——双击文件不再只激活窗口不播放。
fn write_open_files_handoff(data_dir: &Path) {
    let files = collect_cli_media_files();
    if files.is_empty() {
        return;
    }
    std::fs::create_dir_all(data_dir).ok();
    let path = data_dir.join(".open-files.json");
    let mut all: Vec<String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    all.extend(files.iter().map(|p| p.to_string_lossy().to_string()));
    let _ = std::fs::write(&path, serde_json::to_string(&all).unwrap_or_default());
}

/// 资料包清单的 created 字段（与 Tauri 端同格式「YYYY-MM-DD HH:MM:SS」，本机时间）。
/// 不引 chrono，civil-from-days 直接换算。
fn bundle_created_string(unix: u64) -> String {
    let days = (unix / 86400) as i64;
    let secs = unix % 86400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let (h, min, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
}

/// 原生「是/否」对话框（定位确认用，后台线程可直接弹）。
#[cfg(windows)]
fn message_box_yes_no(title: &str, text: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            kind: u32,
        ) -> i32;
    }
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    const MB_YESNO: u32 = 0x4;
    const MB_ICONQUESTION: u32 = 0x20;
    const IDYES: i32 = 6;
    let text_w = wide(text);
    let title_w = wide(title);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text_w.as_ptr(),
            title_w.as_ptr(),
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES
    }
}

#[cfg(not(windows))]
fn message_box_yes_no(title: &str, text: &str) -> bool {
    let _ = (title, text);
    true
}

/// 人工替换前的新旧差异对照（P1，验收第三轮）：标题/歌手/时长/格式/大小
/// 与内容指纹异同一屏展示，「是」才替换。误选文件不再无感改变歌曲关联。
fn confirm_replace_diff(old: &Track, file: &Path) -> bool {
    let parsed = sonora_core::library::tags::parse_file(file);
    let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    let new_hash = sonora_core::library::fingerprint(file).ok();
    let same_content =
        new_hash.as_deref().is_some() && old.fingerprint.as_deref() == new_hash.as_deref();
    let (new_title, new_artist, new_duration) = match &parsed {
        Ok(p) => (p.title.clone(), p.artist.clone(), p.duration_ms),
        Err(_) => (
            file.file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            String::new(),
            0,
        ),
    };
    let text = format!(
        "确认把这首歌的关联文件替换为所选文件？\n\n\
         ── 旧文件 ──\n{} — {}\n{} · {} · {}\n\n\
         ── 新文件 ──\n{} — {}\n{} · {} · {}\n\n\
         内容指纹：{}\n\n\
         「是」= 替换关联（曲目 ID、收藏、歌单、播放历史、歌词都保留）\n\
         「否」= 取消",
        old.title,
        old.artist,
        fmt_ms(old.duration_ms),
        old.format,
        human_size(old.file_size),
        new_title,
        new_artist,
        fmt_ms(new_duration),
        sonora_core::util::format_name(file),
        human_size(size),
        if same_content { "相同（同一份内容搬家/改名）" } else { "不同（换了内容，请确认选对文件）" },
    );
    message_box_yes_no("替换关联文件", &text)
}

fn main() -> Result<(), slint::PlatformError> {
    // 渲染器选择：默认 Skia（文字与图片质量明显优于 femtovg，滚动帧率也更稳）。
    // femtovg / software 仍编译在内，可用环境变量覆盖做对比或兜底：
    //   SLINT_BACKEND=winit-femtovg / winit-software
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-skia");
    }
    // 单实例：命名 Mutex 已存在则说明另一个实例在跑——唤起它的窗口后退出。
    // 锁名按资料目录派生（不同便携目录/测试资料互不干扰）；
    // `--sonora-updated` = 更新重启，轮询等旧进程释放锁（最长 15 秒）。
    let dir = data_dir();
    let wait_for_lock = std::env::args().any(|arg| arg == "--sonora-updated");
    #[cfg(target_os = "windows")]
    if let Some(_guard) = single_instance::acquire(&dir, wait_for_lock) {
        // 首次运行：拿到锁，_guard 活到 main 结束（进程退出时释放）。
        // 保持在栈上直到函数末尾由 Drop 释放；用 std::mem::forget 也行，
        // 这里直接让它在作用域末尾自然 drop（进程退出本来就会释放）。
        std::mem::forget(_guard);
    } else {
        // 已有实例：先把命令行里的媒体文件写给它（.open-files.json），再唤起窗口。
        write_open_files_handoff(&dir);
        single_instance::activate_existing();
        return Ok(());
    }
    std::fs::create_dir_all(&dir).ok();
    // 资料包恢复：上一次恢复走的是暂存，这里在开库前应用——redb / WebView
    // 句柄在那一刻都不存在，整份覆盖才安全（P0 修复，对齐 Tauri 的跨重启恢复）。
    // 回滚失败（资料处于未知状态）时拒绝启动，避免半新半旧的数据被打开。
    match update_zip::apply_pending_restore(&dir) {
        Ok(0) => {}
        Ok(count) => eprintln!(
            "资料包恢复：已应用 {count} 个文件；原库备份为 data/library.redb.pre-restore"
        ),
        Err(error) if error.rolled_back => {
            eprintln!("资料包恢复应用失败，已完整回滚：{error}");
            let _ = std::fs::remove_file(dir.join(".sonora-restore-pending.json"));
        }
        Err(error) => {
            // 尚未打开数据库/引擎，无资源需要清理；直接终止并留说明。
            eprintln!("资料包恢复应用失败且回滚失败，拒绝启动：{error}");
            std::process::exit(1);
        }
    }
    let db = Arc::new(
        Db::open(&dir.join("library.redb")).expect("无法打开曲库数据库（另一个 Sonora 进程可能正占用）"),
    );
    // 与 Tauri 版一致：换目录/换机后把封面缓存路径重定位到当前 data/covers。
    let covers_dir = dir.join("covers");
    std::fs::create_dir_all(&covers_dir).ok();
    if let Err(error) = db.relocate_cached_covers(&covers_dir) {
        eprintln!("封面缓存重定位失败：{error}");
    }
    // 便携目录改名/升级/搬迁后的音乐文件重定位：失效路径按相对后缀在新目录里
    // 找同尺寸候选，SHA-256 指纹一致才更新路径（P0 修复，对齐封面重定位机制）。
    match library::repair::relocate_portable_music(&db, &dir, &covers_dir) {
        Ok(0) => {}
        Ok(count) => eprintln!("便携音乐重定位：{count} 首已指向当前目录"),
        Err(error) => eprintln!("便携音乐重定位失败：{error}"),
    }
    // S234：指纹字段缺失时按文件内容补回，避免「重启后指纹丢失、库只剩 8 首」。
    match library::backfill_fingerprints(&db) {
        Ok(0) => {}
        Ok(count) => eprintln!("指纹回填：{count} 首"),
        Err(error) => eprintln!("指纹回填失败：{error}"),
    }
    // 老库缩略图回填：只补缺失档位，后台跑不阻塞启动（与 Tauri 版 setup 一致）。
    // 列表封面优先读 96 档，缺档时会暂时回退原图，回填后自动切回清晰档。
    {
        let backfill_dir = covers_dir.clone();
        std::thread::spawn(move || {
            let done = library::covers::backfill(&backfill_dir);
            if done > 0 {
                eprintln!("封面缩略图回填完成：{done} 张");
            }
        });
    }
    let settings = Settings::load(&db);
    // S234：失效文件仍留在曲库里（与 Tauri 版 all_tracks 口径一致），
    // 让用户能在「失效修复」里重定位；不能在启动时静默丢掉，否则库只剩几首。
    let tracks: Vec<Track> = db.all_tracks().unwrap_or_else(|error| {
        eprintln!("读取曲库失败：{error}");
        Vec::new()
    });

    if std::env::var_os("SONORA_SLINT_TRACE").is_some() {
        let stats = db.all_stats().unwrap_or_default();
        let played = stats.values().filter(|s| s.play_count > 0).count();
        let favs = stats.values().filter(|s| s.favorite).count();
        eprintln!(
            "stats: rows={} played={} favs={} / tracks={}",
            stats.len(),
            played,
            favs,
            tracks.len()
        );
        for track in tracks.iter().take(3) {
            eprintln!(
                "cover: title={:?} path={:?} exists={}",
                track.title,
                track.cover_path,
                track
                    .cover_path
                    .as_deref()
                    .map(|p| std::path::Path::new(p).is_file())
                    .unwrap_or(false)
            );
        }
    }

    let ui = AppWindow::new()?;
    // Observe before Slint hit testing. Never consume the wake-up gesture.
    {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        let timer = slint::Timer::default();
        let weak = ui.as_weak();
        ui.on_fullscreen_activity(move || {
            let Some(ui) = weak.upgrade() else { return };
            timer.stop();
            ui.set_controls_idle(false);
            if ui.get_cover_fullscreen() {
                let weak = ui.as_weak();
                timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(3), move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_controls_idle(ui.get_cover_fullscreen());
                    }
                });
            }
        });
        let weak = ui.as_weak();
        ui.window().on_winit_window_event(move |_, event| {
            // S052：播放条窄窗模式（<1100px）由窗口实际宽度驱动；用事件更新而不是
            // 在 .slint 里读 root.width，避免「宽度→间距→首选宽→宽度」布局绑定环。
            if let WindowEvent::Resized(size) = event {
                if let Some(ui) = weak.upgrade() {
                    let logical = size.width as f32 / ui.window().scale_factor().max(0.1);
                    let compact = logical < 1100.0;
                    if ui.get_window_compact() != compact {
                        ui.set_window_compact(compact);
                    }
                    if (ui.get_window_w() - logical).abs() > 0.5 {
                        ui.set_window_w(logical);
                    }
                }
            }
            if matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. } | WindowEvent::Touch(_) | WindowEvent::KeyboardInput { .. }) {
                if let Some(ui) = weak.upgrade() {
                    if ui.get_cover_fullscreen() {
                        ui.invoke_fullscreen_activity();
                    }
                }
            }
            EventResult::Propagate
        });
    }
    // 与原来 .slint 里的 width/height 同尺寸，但交给后端管理，
    // 最大化/全屏时不会再被布局绑定拽回固定尺寸。
    ui.window().set_size(slint::LogicalSize::new(1322.0, 862.0));
    apply_window_chrome(&ui);
    trace_window_size(&ui);
    ui.set_count_text(format!("{} 首", tracks.len()).into());
    ui.set_volume(settings.volume as f32);
    ui.set_theme_dark(settings.theme != "light");
    ui.set_output_device(
        settings
            .output_device
            .clone()
            .unwrap_or_else(|| "系统默认设备".into())
            .into(),
    );
    ui.set_exclusive(settings.wasapi_exclusive);
    ui.set_mode_text(
        match settings.mode.as_str() {
            "shuffle" => "随机播放",
            "repeat-one" => "单曲循环",
            "repeat-list" => "列表循环",
            _ => "顺序播放",
        }
        .into(),
    );
    ui.set_volume_text(format!("{:.0}%", settings.volume * 100.0).into());
    ui.set_mode_glyph(mode_icon(&settings.mode).into());
    ui.set_reduce_motion(settings.reduce_motion);
    ui.set_close_to_tray(settings.close_to_tray);
    ui.set_app_version("0.8.0-slint.1".into());
    ui.set_wallpaper_text(
        if settings.wallpaper_enabled && settings.wallpaper.is_some() {
            "已启用".into()
        } else {
            "未启用".into()
        },
    );
    ui.set_blur_text(format!("{:.0}%", settings.wallpaper_blur).into());
    if let Some(bg) = settings.background_image.as_ref() {
        let name = std::path::Path::new(bg)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        ui.set_bg_image_name(name.into());
    }
    ui.set_channel_text(
        match settings.channel_mapping.as_str() {
            "stereo" => "始终立体声",
            _ => "按设备自动",
        }
        .into(),
    );
    ui.set_fir_text(
        if settings.fir_enabled && !settings.fir_path.trim().is_empty() {
            "已启用".into()
        } else {
            "未启用".into()
        },
    );
    // S209：设置页交叉淡入是数字输入框（0–12000 毫秒），显示纯数字。
    ui.set_crossfade_text(format!("{}", settings.crossfade_ms).into());
    ui.set_gapless(settings.gapless);
    ui.set_data_dir_text(dir.display().to_string().into());
    ui.set_track_total(format!("{} 首", tracks.len()).into());
    ui.set_cache_size(format!(
        "{} · {}",
        human_size(dir_size(&dir.join("covers"))),
        human_size(dir_size(&dir.join("lyrics")))
    )
    .into());

    // ── 设置页（外观 / 播放 / 歌词 / 音乐库 / 后台 / 更新 / 均衡器）─────────────
    let flags = sidebar_flags(&settings.sidebar_items);
    ui.set_nav_library(flags[0]);
    ui.set_nav_ranking(flags[1]);
    ui.set_nav_mv(flags[2]);
    ui.set_nav_favorites(flags[3]);
    ui.set_nav_recent(flags[4]);
    ui.set_reduce_motion(settings.reduce_motion);
    ui.set_blur((settings.wallpaper_blur / 100.0) as f32);
    // S191：窗口透明强度初始档位（原版 strengthForOpacity；设置存 0.5–1.0 真实不透明度）
    let opacity_strength = (((1.0 - settings.window_opacity) / 0.5).clamp(0.0, 1.0)).sqrt();
    let opacity_pct = (opacity_strength * 100.0).round() as i32;
    ui.set_window_opacity_strength(opacity_pct as f32 / 100.0);
    ui.set_opacity_text(format!("{opacity_pct}%").into());
    ui.set_wallpaper_name(
        settings
            .wallpaper
            .as_ref()
            .map(|w| w.title.clone())
            .unwrap_or_default()
            .into(),
    );
    // S198：标题下「类型 · 已缓存 N 张」的类型文案（Renderer tick 会再按最新设置刷新）。
    ui.set_wallpaper_kind(
        settings
            .wallpaper
            .as_ref()
            .map(|w| wallpaper::kind_label(&w.kind))
            .unwrap_or("")
            .into(),
    );
    ui.set_bg_mode(
        BG_MODES
            .iter()
            .position(|(key, _)| *key == settings.fullscreen_mode)
            .map(|index| index as i32)
            .unwrap_or(0),
    );
    // set-look.012：背景模式多选初始状态（main 阶段尚未构造 App，用自由函数）。
    sync_bg_mode_options(&ui, &settings);
    // set-look.007：已隐藏壁纸列表
    sync_blocklist(&ui, &settings);
    ui.set_signal_text(
        format!(
            "当前输出：{} · {}模式 · 就绪",
            settings
                .output_device
                .clone()
                .unwrap_or_else(|| "系统默认设备".into()),
            if settings.wasapi_exclusive {
                "独占"
            } else {
                "共享"
            }
        )
        .into(),
    );
    ui.set_speed_text(
        if (settings.speed - 1.0).abs() < 0.001 {
            "1× 标准".to_string()
        } else {
            format!("{}×", settings.speed)
        }
        .into(),
    );
    ui.set_replay_gain(settings.replay_gain);
    ui.set_hw_accel(settings.hardware_acceleration);
    let bilingual = settings.lyric_mode == "bilingual";
    let romaji_mode = bilingual && settings.lyric_secondary == "romaji";
    ui.set_lyric_mode(
        match (bilingual, romaji_mode) {
            (true, true) => "原文 + 罗马音",
            (true, false) => "原文 + 翻译",
            _ => "原文",
        }
        .into(),
    );
    ui.set_lyric_translation(bilingual);
    ui.set_lyric_romaji(romaji_mode);
    // S101：启动时把已保存的插件开关写入运行态，并同步所有在线入口的可用性。
    sync_plugin_ui(&ui, &settings);
    ui.set_lyric_search_state(0);
    ui.set_lyric_search_note("".into());
    ui.set_speed_label("1.00×".into());
    ui.set_sleep_label("关闭".into());
    // S072–S075：更多操作浮层的初始读数（tick 会持续同步为引擎快照）。
    ui.set_bar_ab_badge("".into());
    ui.set_bar_stop_condition("off".into());
    ui.set_bar_ab_summary("未设置循环".into());
    ui.set_bar_timer_status("没有停止任务".into());
    ui.set_bar_ab_a_default("0.0".into());
    ui.set_bar_ab_b_default("0.0".into());
    ui.set_bar_speed_default("1".into());
    ui.set_bar_menu_error("".into());
    // 截图/回归辅助：SONORA_SLINT_BG=vinyl|0..9 临时切背景模式，
    // SONORA_SLINT_TRANSLATION=0/1 临时切双语，不写回用户配置。
    if let Ok(raw) = std::env::var("SONORA_SLINT_BG") {
        const BG_KEYS: [&str; 10] = [
            "cover", "large", "vinyl", "disc", "halo", "letter", "river", "mist", "star", "skin",
        ];
        let index = raw
            .parse::<i32>()
            .ok()
            .or_else(|| BG_KEYS.iter().position(|key| *key == raw).map(|i| i as i32));
        if let Some(index) = index {
            ui.set_bg_mode(index.clamp(0, 9));
        }
    }
    if let Ok(raw) = std::env::var("SONORA_SLINT_TRANSLATION") {
        ui.set_lyric_translation(raw != "0");
        ui.set_lyric_romaji(false);
    }
    // 截图/验收辅助：SONORA_SLINT_ROMAJI=1 临时切罗马音副轨，不写回用户配置。
    if let Ok(raw) = std::env::var("SONORA_SLINT_ROMAJI") {
        ui.set_lyric_translation(raw != "0");
        ui.set_lyric_romaji(raw != "0");
    }
    if std::env::var("SONORA_SLINT_COVER_FS").as_deref() == Ok("1") {
        ui.set_cover_fullscreen(true);
        ui.window().set_fullscreen(true);
    }
    ui.set_word_mode(
        match settings.word_mode.as_str() {
            "line" => "整行高亮",
            _ => "逐字优先",
        }
        .into(),
    );
    ui.set_lyric_font_size(settings.desktop_lyrics.font_size.to_string().into());
    ui.set_lyric_low_refresh(settings.desktop_lyrics.low_refresh);
    ui.set_lyric_gradient(settings.desktop_lyrics.word_gradient);
    ui.set_auto_scan(settings.auto_scan_on_start);
    ui.set_quality_merge(settings.auto_quality_merge);
    // S224：格式能力行初值（后续按搜索词重建）
    push_format_items(&ui, "");
    ui.set_shortcuts(settings.global_shortcuts.enabled);
    // 五组组合键读数（录入前显示设置里的现值）
    ui.set_sc_toggle(settings.global_shortcuts.toggle.clone().into());
    ui.set_sc_next(settings.global_shortcuts.next.clone().into());
    ui.set_sc_previous(settings.global_shortcuts.previous.clone().into());
    ui.set_sc_show(settings.global_shortcuts.show.clone().into());
    ui.set_sc_lyrics(settings.global_shortcuts.lyrics.clone().into());
    {
        let plugin = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|p| p.join("plugins").join("sonora_plugins.dll")))
            .unwrap_or_default();
        // S100：以程序目录 plugins 下是否存在主插件为准；缺失时插件管理页显示
        // 未安装空态，不再渲染可勾选的启用开关（开发树回退加载也不冒充「已安装」）。
        let present = plugin.is_file();
        ui.set_plugin_present(present);
        ui.set_plugin_enabled(
            present
                && settings
                    .plugin_enable
                    .get("sonora-plugins")
                    .copied()
                    .unwrap_or(true),
        );
        ui.set_plugin_path(
            if present {
                plugin.display().to_string()
            } else {
                "程序目录 / plugins / sonora_plugins.dll 未找到".into()
            }
            .into(),
        );
        // 加载诊断：列出 plugins 目录下所有 dll；主插件之外的 dll 标记为「未识别」。
        let dir = plugin.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mut lines: Vec<String> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.path().extension().map(|e| e == "dll").unwrap_or(false) {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name != "sonora_plugins.dll" {
                        lines.push(format!("{name} · 未识别，已跳过"));
                    }
                }
            }
        }
        ui.set_diagnostic_text(
            if lines.is_empty() {
                "本次扫描没有加载失败的插件。".to_string()
            } else {
                lines.join("；")
            }
            .into(),
        );
    }
    {
        // 监控目录：目录名 + 该目录下的曲目数（与原版 .folder-item 一致）
        let mut folders: Vec<FolderItem> = Vec::new();
        for folder in &settings.music_folders {
            let path = std::path::Path::new(folder);
            let count = tracks
                .iter()
                .filter(|track| track.path.starts_with(folder.as_str()))
                .count();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| folder.clone());
            folders.push(FolderItem {
                name: name.into(),
                path: folder.clone().into(),
                count: format!("{count} 首").into(),
            });
        }
        ui.set_folder_path(
            settings
                .music_folders
                .first()
                .cloned()
                .unwrap_or_default()
                .into(),
        );
        if let Some(first) = folders.first() {
            ui.set_folder_name(first.name.clone());
        }
        ui.set_folders(ModelRc::new(VecModel::from(folders)));
    }
    {
        let (files, size) = data_total(&dir);
        ui.set_total_files(format!("{files} 个").into());
        ui.set_total_size(human_size(size).into());
        // 打包耗时按 60 MB/s 估算（压缩+校验的实测档位），最少 5 秒
        let seconds = (size / (60 * 1024 * 1024)).max(5);
        ui.set_estimate(format!("预计 {} · 约 {seconds} 秒", human_size(size)).into());
        ui.set_storage(ModelRc::new(VecModel::from(storage_rows(&dir))));
    }
    ui.set_bands(ModelRc::new(VecModel::from(eq_bands(&settings.eq))));
    let (eq_line, eq_fill) = eq_curve_path(&settings.eq);
    ui.set_eq_curve_line(eq_line.into());
    ui.set_eq_curve_fill(eq_fill.into());
    ui.set_eq_enabled(settings.eq_enabled);
    ui.set_eq_preset(
        settings
            .active_eq
            .as_ref()
            .and_then(|id| {
                settings
                    .eq_profiles
                    .iter()
                    .find(|profile| &profile.id == id)
                    .map(|profile| profile.name.clone())
            })
            .unwrap_or_else(|| "自定义".into())
            .into(),
    );
    // #22：把候选名一次推给真下拉（自定义 + 内置 + 用户曲线）。
    {
        let preset_names = App::eq_preset_options(&settings);
        ui.set_eq_preset_options(ModelRc::new(VecModel::from(preset_names.into_iter().map(slint::SharedString::from).collect::<Vec<_>>())));
    }

    // 事件通道暂时留空：UI 直接采样引擎状态快照，事件只用于后续 toast/通知。
    let engine = AudioEngine::start(
        Sink::null(),
        db.clone(),
        settings.output_device.clone(),
        settings.eq,
        settings.volume,
    );
    engine.send(EngineCommand::SetMode(settings.mode.clone()));
    engine.send(EngineCommand::SetSpeed(settings.speed));
    engine.send(EngineCommand::SetMuted(settings.muted));
    engine.send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
    engine.send(EngineCommand::SetCrossfade(settings.crossfade_ms));
    engine.send(EngineCommand::SetGapless(settings.gapless));
    // 原版启动即把 viz_enabled 写进 engine.shared（src-tauri/src/lib.rs:348）：
    // 内核音频回调按它决定是否逐样本喂频谱（render.rs:204 → feed_spectrum）。
    // Slint 版此前只在设置开关回调里写 UI 属性 + 落盘，内核恒为默认 true，
    // 关掉「频谱可视化」后音频线程仍在求和/入队，重启也不恢复。
    engine
        .shared
        .viz_enabled
        .store(settings.viz_enabled, std::sync::atomic::Ordering::Relaxed);
    ui.set_viz(settings.viz_enabled);
    // S061：启动恢复上次播放会话（曲目/队列/进度/模式，暂停态），对齐原版 Tauri 启动
    // 无条件 RestoreSession；之前被环境变量门住导致重进应用直接空状态。
    engine.send(EngineCommand::RestoreSession);

    // Theme 全局由 app-window.slint 导出，Rust 侧在这里统一改。
    ui.global::<Theme>().set_dark(settings.theme != "light");

    let app = Arc::new(App {
        ui: ui.clone_strong(),
        cover_fs_geometry: std::sync::Mutex::new(None),
        engine: engine.clone(),
        tracks: std::sync::RwLock::new(Arc::new(tracks)),
        data_dir: dir.clone(),
        db: db.clone(),
        collections: std::sync::Mutex::new(std::collections::HashMap::new()),
        covers: std::sync::Mutex::new(std::collections::HashMap::new()),
        lib: std::sync::Mutex::new(load_library_state(&db)),
        desktop: std::sync::Mutex::new(None),
        desktop_style: std::sync::Mutex::new(None),
        desktop_vertical: std::sync::Mutex::new(None),
        #[cfg(target_os = "windows")]
        tray: std::sync::Mutex::new(None),
        tray_panel: std::sync::Mutex::new(None),
        #[cfg(target_os = "windows")]
        tray_panel_shown: std::sync::Mutex::new(None),
        #[cfg(target_os = "windows")]
        tray_panel_hwnd: std::sync::atomic::AtomicIsize::new(0),
        #[cfg(target_os = "windows")]
        tray_panel_focused: std::sync::atomic::AtomicBool::new(false),
        tray_pending: Arc::new(std::sync::atomic::AtomicI32::new(0)),
        #[cfg(target_os = "windows")]
        tray_tip: std::sync::Mutex::new(String::new()),
        desktop_shown: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        desktop_paint_ms: std::sync::atomic::AtomicU64::new(0),
        scan_state: Arc::new(std::sync::Mutex::new(None)),
        wallpaper_candidates: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        reload_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        shown_track: std::sync::Mutex::new(None),
        queue_snapshot: std::sync::Mutex::new(None),
        lyrics: std::sync::Mutex::new(None),
        active_line: std::sync::Mutex::new(None),
        lyric_pairs: std::sync::Mutex::new(Vec::new()),
        romaji_pairs: std::sync::Mutex::new(Vec::new()),
        lyric_picks: Arc::new(std::sync::Mutex::new(Vec::new())),
        lyric_search_state: Arc::new(std::sync::atomic::AtomicI32::new(0)),
        lyric_search_note: Arc::new(std::sync::Mutex::new(String::new())),
        lyrics_reload: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        tones: std::sync::Mutex::new(None),
        spectrum: std::sync::Mutex::new(vec![0.0; 64]),
        menu_ctx: std::sync::Mutex::new(None),
        // 引擎提示：已弹过的文案（同一文案不重复弹）。
        notice_seen: std::sync::Mutex::new(None),
        ab_anchor: std::sync::atomic::AtomicU64::new(0),
        last_transport_ms: std::sync::atomic::AtomicU64::new(0),
        videos: Arc::new(std::sync::RwLock::new(Arc::new(Vec::new()))),
        video_covers: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        video_res: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        mv_query: std::sync::Mutex::new(String::new()),
        mv_bind_query: std::sync::Mutex::new(String::new()),
        mv_bind_sort: std::sync::atomic::AtomicI32::new(0),
        mv_choose_track: std::sync::Mutex::new(None),
        rank_period: std::sync::atomic::AtomicI32::new(0),
        rank_metric: std::sync::atomic::AtomicI32::new(0),
        mv_page: std::sync::atomic::AtomicUsize::new(0),
        mv_ctx: std::sync::Mutex::new(None),
        mv_dirty: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        mv_status: Arc::new(std::sync::Mutex::new(None)),
        output_devices: Arc::new(std::sync::Mutex::new(Vec::new())),
        output_selection: Arc::new(PendingOutputSelection { result: Default::default(), busy: Default::default() }),
        output_devices_loaded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        video_engine: std::sync::Mutex::new(None),
        video_window: std::sync::Mutex::new(None),
        video_visible: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        video_gen: std::sync::atomic::AtomicU64::new(0),
        video_session: std::sync::Mutex::new(String::new()),
        video_audio_resume: std::sync::Mutex::new(None),
        pending_audio_play: Arc::new(std::sync::Mutex::new(None)),
        pending_transport: Arc::new(std::sync::Mutex::new(None)),
        video_serial: std::sync::atomic::AtomicU64::new(0),
        video_surface: std::sync::Mutex::new((0, 0)),
        video_embedded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        video_tracks_key: std::sync::Mutex::new(String::new()),
        temp_video_queue: std::sync::Mutex::new(std::collections::VecDeque::new()),
        pl_ctx: std::sync::Mutex::new(None),
        current_playlist: std::sync::Mutex::new(None),
        current_collection: std::sync::Mutex::new(None),
        entity_history: std::sync::Mutex::new(Vec::new()),
        volume_target: Arc::new(std::sync::atomic::AtomicU32::new(
            (settings.volume as f32).to_bits(),
        )),
        playlist_query: std::sync::Mutex::new(String::new()),
        playlist_sort: std::sync::atomic::AtomicI32::new(0),
        pl_cover_ctx: std::sync::Mutex::new(None),
        queue_selection: std::sync::Mutex::new(std::collections::HashSet::new()),
        prompt_kind: std::sync::Mutex::new(PromptKind::NewPlaylist),
        confirm_kind: std::sync::Mutex::new(None),
        pick_ids: std::sync::Mutex::new(Vec::new()),
        metadata: sonora_core::metadata_jobs::MetadataJobs::default(),
        track_pick: std::sync::Mutex::new(None),
        batch_ids: std::sync::Mutex::new(Vec::new()),
        batch_kind: std::sync::Mutex::new("lyrics".into()),
        batch_started: std::sync::atomic::AtomicBool::new(false),
        batch_open: std::sync::atomic::AtomicBool::new(false),
        decrypt: std::sync::Mutex::new(sonora_core::decrypt::DecryptJobs::default()),
        decrypt_paths: std::sync::Mutex::new(Vec::new()),
        decrypt_output: std::sync::Mutex::new(String::new()),
        decrypt_fixed: std::sync::atomic::AtomicBool::new(false),
        decrypt_auto_import: std::sync::atomic::AtomicBool::new(true),
        decrypt_failed_only: std::sync::atomic::AtomicBool::new(false),
        decrypt_page: std::sync::Mutex::new(0),
        decrypt_open: std::sync::atomic::AtomicBool::new(false),
        decrypt_active: std::sync::atomic::AtomicBool::new(false),
        tool_poll: std::sync::atomic::AtomicU64::new(0),
        toasts: Arc::new(std::sync::Mutex::new(ToastState::default())),
        repair_rows: std::sync::Mutex::new(Vec::new()),
        repair_checked: std::sync::Mutex::new(std::collections::HashSet::new()),
        repair_status: Arc::new(std::sync::Mutex::new(String::new())),
        repair_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        repair_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        repair_result: Arc::new(std::sync::Mutex::new(None)),
        tidy_report: Arc::new(std::sync::Mutex::new(None)),
        tidy_progress: Arc::new(std::sync::Mutex::new(String::new())),
        tidy_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        tidy_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        eqdev: std::sync::Mutex::new(EqDevDraft {
            profile_id: None,
            gains: settings.eq,
            name: "我的设备曲线".into(),
            kind: 1,
            match_names: Vec::new(),
            title: "未选择设备".into(),
        }),
        shortcut_record: std::sync::Mutex::new(None),
        bg_draft: std::sync::Mutex::new(Some(BgDraft::from_settings(&settings))),
        sc_error: std::sync::Mutex::new((String::new(), String::new())),
        close_to_tray_live: std::sync::atomic::AtomicBool::new(settings.close_to_tray),
        pending_hotkey: Arc::new(std::sync::Mutex::new(None)),
        update_prepared: std::sync::Mutex::new(None),
        help_query: std::sync::Mutex::new(String::new()),
        #[cfg(target_os = "windows")]
        media_controls: Arc::new(std::sync::Mutex::new(None)),
        cast_renderer: Arc::new(std::sync::Mutex::new(None)),
        smb_mounts: Arc::new(std::sync::Mutex::new(Vec::new())),
        smart_draft: std::sync::Mutex::new(SmartDraft::default()),
        cover_ctx: std::sync::Mutex::new(None),
        cover_result: Arc::new(std::sync::Mutex::new(None)),
        cover_search_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        cover_preview_result: Arc::new(std::sync::Mutex::new(Vec::new())),
        cover_preview_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        cover_apply_result: Arc::new(std::sync::Mutex::new(None)),
        cover_apply_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        cover_applying: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cover_full_result: Arc::new(std::sync::Mutex::new(None)),
        cover_full_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        cover_cur_result: Arc::new(std::sync::Mutex::new(None)),
        cover_cur_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        tag_draft: std::sync::Mutex::new(None),
        clip_ctx: std::sync::Mutex::new(None),
        spectrum_report: Arc::new(std::sync::Mutex::new(None)),
        spectrum_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        spectrum_last: std::sync::Mutex::new(None),
        share_ctx: std::sync::Mutex::new(None),
        share_text: std::sync::Mutex::new(None),
        lyric_dl_track: Arc::new(std::sync::Mutex::new(None)),
        lyric_dl_result: Arc::new(std::sync::Mutex::new(None)),
        lyric_dl_picks: Arc::new(std::sync::Mutex::new(Vec::new())),
        lyric_dl_page_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        lyric_dl_preview: Arc::new(std::sync::Mutex::new(None)),
        lyric_preview_lyrics: Arc::new(std::sync::Mutex::new(None)),
        lyric_preview_version: Arc::new(std::sync::Mutex::new(None)),
        lyric_dl_done: Arc::new(std::sync::Mutex::new(None)),
        sleep_total_secs: std::sync::atomic::AtomicU64::new(0),
        output_refresh_for_menu: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        bundle_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        bundle_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        bundle_status: Arc::new(std::sync::Mutex::new(String::new())),
        bundle_done: Arc::new(std::sync::Mutex::new(None)),
    });

    app.apply_scene(settings.theme != "light");
    // 后台与快捷键：同步草稿读数并即时注册热键（失败的行内提示）
    app.init_background_state();
    // 启动即载入已索引的 MV（以前只在添加/绑定/删除视频后才读统计库，
    // 冷启动进 MV 页一直显示 0 个视频，封面自然也无从显示）。
    app.load_videos();

    // 曲库：排序下拉 / 显示列读回偏好，三个分类的模型先各建一份
    app.sync_column_ui();
    app.sync_sort_ui(Collection::All);
    for view in [0, 6, 7] {
        app.refresh_library(view);
    }
    {
        let app = app.clone();
        ui.on_play_track(move |id| {
            // 队列 = 音乐库当前的显示顺序（搜索 / 排序之后）
            let order = app.order_for_view(0);
            if let Some(index) = order.iter().position(|key| key == id.as_str()) {
                app.play_from(order, index);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_play_all(move || {
            app.play_all(0);
        });
    }
    {
        let app = app.clone();
        ui.on_shuffle(move || {
            app.play_random(0);
        });
    }
    {
        // 单一播放源：视频会话存在时底部播放键/上一首/下一首同样控制视频
        let app = app.clone();
        ui.on_toggle(move || {
            app.transport_toggle();
        });
    }
    {
        let app = app.clone();
        ui.on_next(move || {
            // #37：双击只前进一步，第二次点击落在 260ms 保护窗内直接忽略。
            if !app.transport_throttled() {
                app.transport_step(1);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_prev(move || {
            app.transport_step(-1);
        });
    }
    {
        let app = app.clone();
        ui.on_seek(move |ratio| {
            if let Some(snapshot) = app.video_snapshot_live() {
                let duration = snapshot.duration.max(0.0);
                if duration > 0.0 {
                    app.video_seek(
                        (ratio.clamp(0.0, 1.0) as f64 * duration) as f32,
                    );
                }
                return;
            }
            let duration = app
                .engine
                .state
                .lock()
                .map(|s| s.duration_ms)
                .unwrap_or(0);
            if duration > 0 {
                let target = (ratio.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
                app.engine.send(EngineCommand::Seek(target));
            }
        });
    }
    {
        let set_app = app.clone();
        ui.on_set_volume(move |value| {
            let value = value.clamp(0.0, 1.0);
            if set_app.video_is_active() {
                set_app.video_set_volume(value);
            } else {
                set_app
                    .volume_target
                    .store(value.to_bits(), std::sync::atomic::Ordering::Relaxed);
            }
        });
        // 音量平滑线程（常驻，目标==当前时不发命令）。只捕获引擎与目标原子量：
        // App 握着 Slint 窗口（非 Send），不能带进后台线程。
        let ramp_engine = app.engine.clone();
        let ramp_target = app.volume_target.clone();
        std::thread::spawn(move || {
            use std::sync::atomic::Ordering;
            let mut current = f32::from_bits(ramp_target.load(Ordering::Relaxed));
            let mut last_target = current;
            loop {
                std::thread::sleep(Duration::from_millis(16));
                let target = f32::from_bits(ramp_target.load(Ordering::Relaxed));
                if (target - last_target).abs() > 0.0005 {
                    // 新目标（含刚取消静音后首次拖动）：从引擎当前音量起步，避免跳变
                    let live = ramp_engine
                        .state
                        .lock()
                        .map(|s| s.volume as f32)
                        .unwrap_or(current);
                    current = live;
                    last_target = target;
                }
                if (target - current).abs() < 0.0008 {
                    continue;
                }
                let mut next = current + (target - current) * 0.35;
                if (target - next).abs() < 0.003 {
                    next = target;
                }
                current = next;
                ramp_engine.send(EngineCommand::SetVolume(next as f64));
            }
        });
    }
    {
        let app = app.clone();
        ui.on_hover_ratio(move |ratio| {
            if let Some(snapshot) = app.video_snapshot_live() {
                // 视频会话：进度条悬停按视频时长显示时间，不显示音频歌词
                let duration_ms = (snapshot.duration.max(0.0) * 1000.0).round() as u64;
                let target = (ratio.clamp(0.0, 1.0) as f64 * duration_ms as f64) as u64;
                app.ui.set_seek_hover_time(fmt_ms(target).into());
                app.ui.set_seek_hover_lyric("".into());
                return;
            }
            let duration = app
                .engine
                .state
                .lock()
                .map(|s| s.duration_ms)
                .unwrap_or(0);
            let target = (ratio.clamp(0.0, 1.0) as f64 * duration as f64) as u64;
            // 悬停只预览原文，不把翻译混进小气泡（与 Web 端 lyricAt 同口径）
            let lyric = {
                let guard = app.lyrics.lock().unwrap_or_else(|e| e.into_inner());
                guard.as_ref().map(|data| {
                    let mut text = String::new();
                    for line in &data.lines {
                        if line.time_ms <= target {
                            text = line.text.trim().to_string();
                        } else {
                            break;
                        }
                    }
                    text
                }).unwrap_or_default()
            };
            app.ui.set_seek_hover_time(fmt_ms(target).into());
            app.ui.set_seek_hover_lyric(lyric.into());
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_mute(move || {
            if app.video_is_active() {
                app.video_toggle_mute();
                return;
            }
            let muted = !app
                .engine
                .state
                .lock()
                .map(|s| s.muted)
                .unwrap_or(false);
            app.engine.send(EngineCommand::SetMuted(muted));
        });
    }
    {
        let app = app.clone();
        ui.on_bar_relocate(move || {
            let Some(track) = app.now_track() else { return; };
            app.open_relocate_popup_for(&track.id);
        });
    }
    {
        // S093 重定位弹窗：目录 / 单文件 / 取消（右键、更多菜单、修复行、播放条共用）
        let app = app.clone();
        ui.on_relocate_pick_folder(move || app.relocate_popup_pick(false));
    }
    {
        let app = app.clone();
        ui.on_relocate_pick_file(move || app.relocate_popup_pick(true));
    }
    {
        let app = app.clone();
        ui.on_relocate_cancel(move || app.ui.set_relocate_open(false));
    }
    {
        let app = app.clone();
        ui.on_bar_action(move |action| {
            app.dispatch_more_action(&action);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_window_minimize(move || {
            if let Some(ui) = weak.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        // S121-fix：标题栏拖动走 Win32 移动循环，绕开 winit drag_window 的
        // dragging 标志缺陷（系统贴靠打断后永久拖不动，tao#1470 同款）。
        let weak = ui.as_weak();
        ui.on_titlebar_drag(move || {
            if let Some(ui) = weak.upgrade() {
                #[cfg(windows)]
                start_native_window_move(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_window_maximize(move || {
            if let Some(ui) = weak.upgrade() {
                let window = ui.window();
                let maximized = window.is_maximized();
                window.set_maximized(!maximized);
                ui.set_window_maximized(!maximized);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_window_close(move || {
            if app
                .close_to_tray_live
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                app.ui.hide().ok();
            } else {
                let _ = slint::quit_event_loop();
            }
        });
    }
    {
        // S025：播放条曲名右侧「播放此歌曲的 MV」
        let app = app.clone();
        ui.on_open_mv_from_bar(move || {
            app.open_now_mv();
        });
    }
    {
        let app = app.clone();
        ui.on_open_details(move || {
            app.open_play_details();
        });
    }
    {
        let app = app.clone();
        ui.on_seek_line(move |index| {
            let target = {
                let guard = app.lyrics.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .as_ref()
                    .and_then(|lyrics| lyrics.lines.get(index as usize).map(|line| line.time_ms))
            };
            if let Some(ms) = target {
                app.engine.send(EngineCommand::Seek(ms));
            }
        });
    }
    // ── 歌词玻璃面板（原版 #lyrics-panel）──────────────────────────────
    {
        let app = app.clone();
        ui.on_panel_close(move || {
            app.ui.set_lyrics_panel_open(false);
        });
    }
    {
        let app = app.clone();
        ui.on_panel_toggle_mode(move || app.panel_toggle_mode());
    }
    {
        // 设置入口：跳到设置 → 歌词
        let app = app.clone();
        ui.on_panel_open_settings(move || {
            app.ui.set_settings_page(2);
            app.ui.set_current_view(8);
        });
    }
    {
        let app = app.clone();
        ui.on_panel_download(move || {
            app.search_lyrics();
            app.ui.set_listening(true);
        });
    }
    {
        let app = app.clone();
        ui.on_panel_return_current(move || app.panel_return_current());
    }
    {
        let app = app.clone();
        ui.on_panel_activate(move |index| app.panel_activate(index));
    }
    {
        let app = app.clone();
        ui.on_panel_step(move |delta| app.panel_step(delta));
    }
    // ── 听歌页歌词：校准 / 来源 / 导出导入 / 跳转 / 更多动作 ────────────────
    {
        let app = app.clone();
        ui.on_adjust_lyrics_delay(move |delta| {
            app.adjust_lyrics_delay(delta as i64);
        });
    }
    {
        let app = app.clone();
        ui.on_reset_lyrics_delay(move || {
            app.reset_lyrics_delay();
        });
    }
    {
        let app = app.clone();
        ui.on_export_lyrics(move || {
            app.export_lyrics();
        });
    }
    {
        let app = app.clone();
        ui.on_import_lyrics(move || {
            app.import_lyrics();
        });
    }
    {
        let app = app.clone();
        ui.on_search_lyrics(move || {
            if let Some(track) = app.now_track() {
                app.open_lyrics_download_for(track);
            } else {
                app.notify("请先播放一首歌曲");
            }
        });
    }
    {
        let app = app.clone();
        ui.on_apply_lyric_pick(move |index| {
            app.apply_lyric_pick(index);
        });
    }
    {
        // 切换到某个已保存的歌词版本：set_choice 写回活跃缓存并重载。
        let app = app.clone();
        ui.on_use_lyric_version(move |key| {
            let Some(track) = app.now_track() else { return };
            match lyrics::versions::set_choice(&app.data_dir, &track, key.as_str()) {
                Ok(_) => {
                    app.sync_lyrics(&track);
                    app.notify("已切换歌词版本");
                }
                Err(error) => app.notify(&format!("切换歌词版本失败：{error}")),
            }
        });
    }
    {
        // 删除某歌词版本：删当前版本会回落到剩余最新一版或本地，删除后重载。
        let app = app.clone();
        ui.on_delete_lyric_version(move |key| {
            let Some(track) = app.now_track() else { return };
            match lyrics::versions::delete_version(&app.data_dir, &track, key.as_str()) {
                Ok(_) => {
                    app.sync_lyrics(&track);
                    app.notify("已删除该歌词版本");
                }
                Err(error) => app.notify(&format!("删除歌词版本失败：{error}")),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_open_now_artist(move || {
            if let Some(track) = app.now_track() {
                app.open_entity(true, &track.artist);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_open_now_album(move || {
            if let Some(track) = app.now_track() {
                app.open_entity(false, &track.album);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_np_action(move |action| {
            // #21/#36：听歌页菜单与播放栏菜单共用同一动作分发。
            app.dispatch_more_action(&action);
        });
    }
    {
        let app = app.clone();
        ui.on_close_details(move || {
            // 退出听歌页时一并收回全局全屏并还原窗口几何（#31、S232）。
            app.collapse_listening();
        });
    }
    {
        let app = app.clone();
        ui.on_set_theme(move |dark| {
            app.ui.set_theme_dark(dark);
            app.ui.global::<Theme>().set_dark(dark);
            app.apply_scene(dark);
            app.persist(&[("theme", serde_json::json!(if dark { "dark" } else { "light" }))]);
        });
    }
    {
        let app = app.clone();
        ui.on_set_exclusive(move |on| {
            let device = Settings::load(&app.db).output_device;
            if device.as_deref().is_some_and(sonora_core::audio::output::direct_device) {
                app.notify("请在输出设备中选择普通设备以退出直连");
                return;
            }
            app.switch_device(device, on);
        });
    }
    {
        let app = app.clone();
        ui.on_set_desktop_lyrics(move |on| {
            let mut shown = false;
            {
                let guard = app.desktop.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(window) = guard.as_ref() {
                    if on {
                        window.invoke_reset_hover();
                        window.show().ok();
                    } else {
                        window.invoke_reset_hover();
                        window.hide().ok();
                    }
                    shown = window.window().is_visible();
                }
            }
            app.desktop_shown
                .store(shown, std::sync::atomic::Ordering::Relaxed);
            app.ui.set_desktop_lyrics_on(shown);
            // 与播放条按钮共用同一份持久化状态（S060），设置页开关重启后也保持一致
            let mut settings = Settings::load(&app.db);
            if settings.desktop_lyrics.enabled != shown {
                settings.desktop_lyrics.enabled = shown;
                app.persist(&[(
                    "desktop_lyrics",
                    serde_json::to_value(&settings.desktop_lyrics)
                        .unwrap_or(serde_json::Value::Null),
                )]);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_set_gapless(move |on| {
            app.ui.set_gapless(on);
            app.engine.send(EngineCommand::SetGapless(on));
            app.persist(&[("gapless", serde_json::json!(on))]);
        });
    }
    {
        let app = app.clone();
        ui.on_set_close_tray(move |on| app.set_bg_close_tray(on));
    }
    {
        let app = app.clone();
        ui.on_set_shortcuts(move |on| app.set_bg_shortcuts(on));
    }
    {
        let app = app.clone();
        ui.on_bg_discard(move || app.discard_background_draft());
    }
    // ── 快捷键录入器 ───────────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_record_shortcut(move |action| app.start_shortcut_record(&action));
    }
    {
        let app = app.clone();
        ui.on_cancel_record(move || app.stop_shortcut_record(None));
    }
    {
        let app = app.clone();
        ui.on_shortcut_captured(move |action, text, ctrl, alt, shift, meta| {
            if action.is_empty() || text.is_empty() || text == "\u{1b}" {
                app.stop_shortcut_record(None);
                return;
            }
            let Some(combo) = shortcut_from_key(&text, ctrl, alt, shift, meta) else {
                app.set_sc_error(&action, "不支持的按键，请换一个组合键");
                return;
            };
            app.shortcut_captured(&action, &combo);
        });
    }
    {
        let app = app.clone();
        ui.on_save_background(move || app.save_background());
    }
    {
        let app = app.clone();
        ui.on_reset_shortcuts(move || app.reset_shortcuts());
    }
    {
        // 减少动效：Slint 壳的动效很少，只落设置，页面切换不再另做处理。
        let app = app.clone();
        ui.on_set_reduce_motion(move |on| {
            app.ui.set_reduce_motion(on);
            app.persist(&[("reduce_motion", serde_json::json!(on))]);
        });
    }
    {
        // 侧栏分页：按当前四项勾选重排列表，写回 sidebar_items，左栏即时反映。
        let app = app.clone();
        ui.on_set_nav_item(move |index, on| {
            let mut list: Vec<String> = Vec::new();
            let keys = ["library", "ranking", "mv", "favorites", "recent"];
            let states = [
                app.ui.get_nav_library(),
                app.ui.get_nav_ranking(),
                app.ui.get_nav_mv(),
                app.ui.get_nav_favorites(),
                app.ui.get_nav_recent(),
            ];
            for (position, key) in keys.iter().enumerate() {
                let enabled = if position == index as usize { on } else { states[position] };
                if enabled {
                    list.push((*key).to_string());
                }
            }
            match index {
                0 => app.ui.set_nav_library(on),
                1 => app.ui.set_nav_ranking(on),
                2 => app.ui.set_nav_mv(on),
                3 => app.ui.set_nav_favorites(on),
                _ => app.ui.set_nav_recent(on),
            }
            app.persist(&[("sidebar_items", serde_json::json!(list))]);
        });
    }
    {
        let app = app.clone();
        ui.on_set_replay_gain(move |on| {
            app.ui.set_replay_gain(on);
            app.persist(&[("replay_gain", serde_json::json!(on))]);
        });
    }
    {
        let app = app.clone();
        ui.on_set_hw_accel(move |on| {
            app.ui.set_hw_accel(on);
            app.persist(&[("hardware_acceleration", serde_json::json!(on))]);
        });
    }
    {
        let app = app.clone();
        ui.on_set_auto_scan(move |on| {
            app.ui.set_auto_scan(on);
            app.persist(&[("auto_scan_on_start", serde_json::json!(on))]);
        });
    }
    {
        let app = app.clone();
        ui.on_set_quality_merge(move |on| {
            app.ui.set_quality_merge(on);
            app.persist(&[("auto_quality_merge", serde_json::json!(on))]);
        });
    }
    {
        let app = app.clone();
        ui.on_set_plugin_enabled(move |on| {
            // S100：插件文件缺失时禁止写入启用状态，避免「没装插件却显示已启用」。
            if !app.ui.get_plugin_present() {
                app.ui.set_plugin_enabled(false);
                app.notify("未检测到扩展插件，请先把 sonora_plugins.dll 放进 plugins 目录");
                return;
            }
            app.persist(&[("plugin_enable", serde_json::json!({ "sonora-plugins": on }))]);
            // S101：启用开关不只落盘；同步核心运行态，刷新已打开对话框中的「获取」等入口。
            let settings = Settings::load(&app.db);
            sync_plugin_ui(&app.ui, &settings);
            app.notify(if on { "扩展插件已启用，在线获取入口已刷新" } else { "扩展插件已停用，在线获取入口已置灰" });
        });
    }
    {
        // 打开插件目录（exe 同级 plugins/，不存在则创建后打开）。
        let app = app.clone();
        ui.on_open_plugin_dir(move || {
            let dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|p| p.join("plugins")))
                .unwrap_or_else(|| app.data_dir.join("plugins"));
            std::fs::create_dir_all(&dir).ok();
            app.reveal_path(&dir);
        });
    }
    {
        // 导入插件：选 dll → 复制到 exe 同级 plugins/（需重启加载）。
        let app = app.clone();
        ui.on_import_plugin(move || {
            let dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|p| p.join("plugins")))
                .unwrap_or_else(|| app.data_dir.join("plugins"));
            std::fs::create_dir_all(&dir).ok();
            let dialog = dialog_dirs::dialog(&app.db, dialog_dirs::MUSIC_FILES)
                .set_title("导入插件")
                .add_filter("插件", &["dll"]);
            let Some(path) = dialog.pick_file() else { return };
            let name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
            let dest = dir.join(&name);
            match std::fs::copy(&path, &dest) {
                Ok(_) => app.notify("插件已复制到 plugins 目录，重启后加载"),
                Err(error) => app.notify(&format!("导入失败：{error}")),
            }
        });
    }
    // ── 均衡器页真实动作 ──────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_set_eq_enabled(move |on| app.set_eq_enabled(on));
    }
    {
        let app = app.clone();
        ui.on_set_eq_gain(move |index, gain| app.set_eq_gain(index, gain));
    }
    {
        let app = app.clone();
        ui.on_eq_cycle_preset(move || app.cycle_eq_preset());
    }
    {
        let app = app.clone();
        ui.on_eq_reset_flat(move || app.eq_reset_flat());
    }
    {
        let app = app.clone();
        ui.on_set_crossfade(move |value| {
            let ms = crossfade_from_slider(value as f64);
            app.apply_crossfade(ms);
            app.ui.set_eq_crossfade_value(value);
        });
    }
    {
        let app = app.clone();
        ui.on_set_speed(move |value| {
            let speed = speed_from_slider(value as f64);
            app.ui.set_eq_speed(speed_text(speed).into());
            app.ui.set_eq_speed_value(value);
            app.ui.set_speed_text(speed_text(speed).into());
            app.engine.send(EngineCommand::SetSpeed(speed));
            app.persist(&[("speed", serde_json::json!(speed))]);
        });
    }
    {
        let app = app.clone();
        ui.on_ab_mark(move |which| {
            // 与播放工具共用内核 experience：设置页标 A 后，播放工具的「已标 A」摘要
            // 与徽章也能立即读到同一份 pending_a（S073）。
            match which.as_str() {
                "a" => match app.experience_call("mark-a", vec![], None, None) {
                    Ok(()) => {
                        let pos = app.engine.state.lock().map(|s| s.position_ms).unwrap_or(0);
                        app.ab_anchor.store(pos, std::sync::atomic::Ordering::Relaxed);
                        app.notify(&format!("AB 起点 {}", fmt_ms(pos)));
                    }
                    Err(message) => app.notify(&message),
                },
                "b" => match app.experience_call("mark-b", vec![], None, None) {
                    Ok(()) => {
                        if let Some((a, b)) = app
                            .engine
                            .state
                            .lock()
                            .ok()
                            .and_then(|state| state.ab_loop)
                        {
                            app.ab_anchor.store(a, std::sync::atomic::Ordering::Relaxed);
                            app.ui
                                .set_eq_ab_text(format!("{}–{}", fmt_ms(a), fmt_ms(b)).into());
                            app.notify(&format!("AB 区间 {}–{}", fmt_ms(a), fmt_ms(b)));
                        }
                    }
                    Err(message) => app.notify(&message),
                },
                _ => {
                    app.engine.send(EngineCommand::SetAbLoop(None));
                    app.ui.set_eq_ab_text("未设置".into());
                    app.notify("已清除 AB 区间");
                }
            }
        });
    }
    {
        let app = app.clone();
        ui.on_cycle_sleep(move || {
            // 从当前读数找下一档（简化：按循环顺序推进，不读回引擎剩余时间）
            let current = app
                .engine
                .state
                .lock()
                .ok()
                .and_then(|s| s.sleep_timer)
                .map(|secs| (secs + 59) / 60)
                .unwrap_or(0);
            let next = SLEEP_STEPS
                .iter()
                .copied()
                .find(|m| *m > current)
                .unwrap_or(0);
            let seconds = if next == 0 { None } else { Some(next * 60) };
            app.sleep_total_secs
                .store(seconds.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
            app.engine.send(EngineCommand::SetSleepTimer(seconds));
            app.ui.set_eq_sleep_text(sleep_text(next).into());
            app.notify(if next == 0 { "睡眠定时已关闭" } else { "睡眠定时已开始" });
        });
    }
    // ── 均衡器预设：保存 / 删除 / 导入 / 导出 ─────────────────────────
    {
        let app = app.clone();
        ui.on_eq_save_preset(move || app.eq_save_preset());
    }
    {
        let app = app.clone();
        ui.on_eq_delete_preset(move || app.eq_delete_preset());
    }
    {
        let app = app.clone();
        ui.on_eq_import_preset(move || app.eq_import_preset());
    }
    {
        let app = app.clone();
        ui.on_eq_export_preset(move || app.eq_export_preset());
    }
    // ── 设备 EQ 页（view 12）───────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_eqd_open(move || app.open_eq_device());
    }
    {
        let app = app.clone();
        ui.on_eqd_back(move || {
            app.ui.set_current_view(8);
            app.ui.set_settings_page(9);
        });
    }
    {
        let app = app.clone();
        ui.on_eqd_toggle_auto(move |on| app.eq_device_set_auto_match(on));
    }
    {
        let app = app.clone();
        ui.on_eqd_flat(move || app.eq_device_flat());
    }
    {
        let app = app.clone();
        ui.on_eqd_save_plan(move || app.eq_device_save_plan());
    }
    {
        let app = app.clone();
        ui.on_eqd_save_current(move || app.eq_device_save_current());
    }
    {
        let app = app.clone();
        ui.on_eqd_apply(move || app.eq_device_apply());
    }
    {
        let app = app.clone();
        ui.on_eqd_set_gain(move |index, gain| app.eq_device_set_gain(index, gain));
    }
    {
        let app = app.clone();
        ui.on_eqd_cycle_kind(move || app.eq_device_cycle_kind());
    }
    {
        let app = app.clone();
        ui.on_eqd_commit_match(move |text| app.eq_device_commit_match(&text));
    }
    {
        let app = app.clone();
        ui.on_eqd_use_output(move || app.eq_device_use_current_output());
    }
    {
        let app = app.clone();
        ui.on_eqd_pick(move |id| app.eq_device_pick(&id));
    }
    {
        let app = app.clone();
        ui.on_eqd_delete(move |id| app.eq_device_delete(&id));
    }
    // 启动时把交叉淡入 / 速度读数同步到设置页（值以设置库为准）。
    ui.set_eq_crossfade(crossfade_text(settings.crossfade_ms).into());
    ui.set_eq_crossfade_value((settings.crossfade_ms as f32 / 12_000.0).clamp(0.0, 1.0));
    ui.set_eq_gapless(settings.gapless);
    ui.set_eq_speed(speed_text(settings.speed).into());
    ui.set_eq_speed_value(speed_to_slider(settings.speed) as f32);
    // ── 播放设置页真实动作 ────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_cycle_speed(move || {
            const SPEEDS: [f64; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];
            let current = app.engine.state.lock().map(|s| s.speed).unwrap_or(1.0);
            let idx = SPEEDS
                .iter()
                .position(|s| (*s - current).abs() < 0.01)
                .unwrap_or(1);
            let next = SPEEDS[(idx + 1) % SPEEDS.len()];
            app.engine.send(EngineCommand::SetSpeed(next));
            let label = if (next - 1.0).abs() < 0.001 {
                "1× 标准".to_string()
            } else {
                format!("{next}×")
            };
            app.ui.set_speed_text(label.clone().into());
            app.ui.set_eq_speed(speed_text(next).into());
            app.ui.set_eq_speed_value(speed_to_slider(next) as f32);
            app.persist(&[("speed", serde_json::json!(next))]);
        });
    }
    {
        // 声道映射：auto ⇄ stereo，写回设置（下次切设备/重连生效）。
        let app = app.clone();
        ui.on_cycle_channel(move || {
            let current = Settings::load(&app.db).channel_mapping;
            let next = if current == "stereo" { "auto" } else { "stereo" };
            app.ui.set_channel_text(
                if next == "stereo" { "始终立体声" } else { "按设备自动" }.into(),
            );
            app.persist(&[("channel_mapping", serde_json::json!(next))]);
            app.notify("声道映射已更新，重连输出后生效");
        });
    }
    {
        // 新设备自动切换策略：smart → always → manual 循环。
        let app = app.clone();
        ui.on_cycle_policy(move || {
            let current = Settings::load(&app.db).device_switch_policy;
            let (next, label) = match current.as_str() {
                "smart" => ("always", "总是跟随"),
                "always" => ("manual", "仅手动"),
                _ => ("smart", "智能记忆"),
            };
            app.ui.set_device_policy(label.into());
            app.persist(&[("device_switch_policy", serde_json::json!(next))]);
        });
    }
    {
        // S209：交叉淡入改为数字输入框 + 上下微调（原版 number：0–12000，步进 500）。
        // 上下按钮按档位加减，夹在 0–12000；非法输入提示并回填当前值。
        let app_step = app.clone();
        ui.on_step_crossfade(move |delta| {
            let current = Settings::load(&app_step.db).crossfade_ms as i64;
            let next = (current + delta as i64 * 500).clamp(0, 12_000) as u32;
            app_step.apply_crossfade(next);
        });
        let app_commit = app.clone();
        ui.on_commit_crossfade(move |text| {
            let current = Settings::load(&app_commit.db).crossfade_ms;
            match text.trim().parse::<i64>() {
                Ok(value) if (0..=12_000).contains(&value) => {
                    app_commit.apply_crossfade(value as u32);
                }
                _ => {
                    app_commit.notify("请输入 0–12000 毫秒");
                    app_commit.ui.set_crossfade_text(format!("{current}").into());
                }
            }
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_viz(move |on| {
            app.ui.set_viz(on);
            // 对齐原版 set_viz_enabled：开关要真的停掉内核音频线程的频谱喂入。
            app.engine
                .shared
                .viz_enabled
                .store(on, std::sync::atomic::Ordering::Relaxed);
            app.persist(&[("viz_enabled", serde_json::json!(on))]);
        });
    }
    {
        // 重新连接输出：后台线程按当前设备 + 独占意图重开输出链路。
        let app = app.clone();
        ui.on_reconnect(move || {
            let settings = Settings::load(&app.db);
            app.switch_device(settings.output_device, settings.wasapi_exclusive);
        });
    }
    {
        // 输出设备下拉：点击「输出设备」时后台枚举所有渲染端点（cpal，含 COM），
        // 结果写入共享槽并由 tick 推到页面（避免阻塞 UI 线程）。
        let app = app.clone();
        ui.on_refresh_devices(move || {
            app.refresh_output_devices(false);
        });
    }
    {
        // #22：设置页真下拉选中——选项与 UI options 数组同序，直接落设置。
        // SelectPill 通过 ChoiceActions 全局桥接发出，绕开 @children 作用域里的 root 指向问题。
        let choice_app = app.clone();
        ui.global::<ChoiceActions>()
            .on_select(move |key: slint::SharedString, index: i32| {
                choice_app.select_choice(key.as_str(), index);
            });
        let bar_app = app.clone();
        ui.on_select_choice(move |key, index| bar_app.select_choice(&key, index));
    }
    {
        // 选定输出设备：写 output_device，页面同步显示名，按新设备重连输出（含独占意图）。
        let app = app.clone();
        ui.on_select_device(move |name| {
            use sonora_core::audio::output::direct_device;
            let settings = Settings::load(&app.db);
            let exclusive = direct_device(&name) || (settings.wasapi_exclusive
                && !settings.output_device.as_deref().is_some_and(direct_device));
            app.switch_device((name != "系统默认设备").then(|| name.to_string()), exclusive);
        });
    }
    {
        // 读取设备与声道诊断：把引擎状态里的实际采样率/独占位深/卷积摘要汇总成提示。
        let app = app.clone();
        ui.on_diagnose(move || {
            let text = {
                let state = app
                    .engine
                    .state
                    .lock()
                    .map(|s| s.clone())
                    .unwrap_or_default();
                let rate = if state.output_rate > 0 {
                    format!("{:.1} kHz", state.output_rate as f64 / 1000.0)
                } else {
                    "未知采样率".into()
                };
                let mode = if state.bit_perfect {
                    "Bit-Perfect 独占"
                } else if state.output_device.is_some() {
                    "共享 / 独占"
                } else {
                    "共享"
                };
                let fir = state
                    .fir
                    .as_ref()
                    .map(|summary| {
                        format!(
                            " · FIR {} 抽头 · 延迟 {:.1}ms",
                            summary.taps, summary.latency_ms
                        )
                    })
                    .unwrap_or_default();
                format!("{mode} · {rate}{fir}")
            };
            app.ui.set_signal_text(text.clone().into());
            app.notify(&text);
        });
    }
    // ── 卷积校正（FIR）────────────────────────────────────────────────
    {
        // 选择脉冲响应 WAV：后台加载 → 引擎 SetFir → 落设置。
        let app = app.clone();
        let db = db.clone();
        let toasts = app.toasts.clone();
        let weak = app.ui.as_weak();
        ui.on_fir_pick(move || {
            let picked = dialog_dirs::dialog(&db, dialog_dirs::MUSIC_FOLDER)
                .set_title("选择脉冲响应 WAV")
                .add_filter("脉冲响应", &["wav"])
                .pick_file();
            let Some(path) = picked else { return };
            match sonora_core::audio::fir::FirSource::load(&path) {
                Ok(source) => {
                    app.engine
                        .send(EngineCommand::SetFir(Some(std::sync::Arc::new(source))));
                    app.persist(&[
                        ("fir_enabled", serde_json::json!(true)),
                        (
                            "fir_path",
                            serde_json::json!(path.to_string_lossy().to_string()),
                        ),
                    ]);
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    app.ui.set_fir_text(format!("已启用：{name}").into());
                    app.notify("卷积校正已启用");
                }
                Err(error) => app.notify(&format!("加载脉冲响应失败：{error}")),
            }
        });
    }
    {
        // 重新应用：从设置的 fir_path 重新加载。
        let app = app.clone();
        ui.on_fir_apply(move || {
            let settings = Settings::load(&app.db);
            if settings.fir_path.trim().is_empty() {
                app.notify("还没有选择脉冲响应");
                return;
            }
            let path = std::path::PathBuf::from(&settings.fir_path);
            match sonora_core::audio::fir::FirSource::load(&path) {
                Ok(source) => {
                    app.engine
                        .send(EngineCommand::SetFir(Some(std::sync::Arc::new(source))));
                    app.notify("卷积校正已重新应用");
                }
                Err(error) => app.notify(&format!("应用失败：{error}")),
            }
        });
    }
    {
        // 关闭卷积：SetFir(None)，保留路径但 enabled=false。
        let app = app.clone();
        ui.on_fir_close(move || {
            app.engine.send(EngineCommand::SetFir(None));
            app.persist(&[("fir_enabled", serde_json::json!(false))]);
            app.ui.set_fir_text("未启用".into());
            app.notify("卷积校正已关闭");
        });
    }
    {
        // Windows 声音系统入口：直接打开系统设置/控制面板对应页。
        ui.on_open_system(move |kind| {
            let target = match kind.as_str() {
                "mono" => "ms-settings:easeofaccess-audio",
                "enhance" => "ms-settings:privacy-microphone",
                _ => "ms-settings:sound",
            };
            let _ = std::process::Command::new("cmd")
                .args(["/c", "start", "", target])
                .spawn();
        });
    }
    {
        // 打开数据目录 / 清理可重建缓存 / 清理视频兼容缓存。
        let app = app.clone();
        ui.on_open_data_dir(move || app.reveal_path(&app.data_dir));
    }
    {
        // S223：清理缓存改为弹窗（列体积 → 勾选 → 确认 → 回收站）
        let app = app.clone();
        ui.on_open_cache_dialog(move || app.open_cache_dialog());
    }
    {
        let app = app.clone();
        ui.on_cache_set_checked(move |index, on| app.cache_set_checked(index, on));
    }
    {
        let app = app.clone();
        ui.on_cache_confirm_clean(move || app.cache_confirm_clean());
    }
    {
        let app = app.clone();
        ui.on_cache_close(move || app.ui.set_cache_open(false));
    }
    {
        let app = app.clone();
        ui.on_clean_video_cache(move || app.clean_video_cache());
    }
    // ── 更新与集成：文件关联 / 本地更新 / 资料包 ──────────────────────
    {
        let app = app.clone();
        ui.on_register_all(move || app.register_associations(true, true));
    }
    {
        let app = app.clone();
        ui.on_register_audio(move || app.register_associations(true, false));
    }
    {
        ui.on_open_default_apps(|| {
            #[cfg(target_os = "windows")]
            integration::open_default_apps();
        });
        // S227：关于页 GitHub / MIT / 插件 SDK 三个外链
        ui.on_open_link(|url| integration::open_external_url(&url));
    }
    {
        let app = app.clone();
        ui.on_unregister_player(move || app.unregister_associations());
    }
    {
        let app = app.clone();
        ui.on_cleanup_legacy(move || app.cleanup_legacy_associations());
    }
    // ── 投送控制（暂停/继续 · 音量 · 停止）与 SMB 卸载 ────────────────
    {
        let app = app.clone();
        ui.on_cast_toggle(move || {
            let renderer = app
                .cast_renderer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let Some(renderer) = renderer else {
                app.notify("当前没有投送");
                return;
            };
            // 0 = 暂停中 → 继续；其余 → 暂停
            let paused = app.ui.get_cast_state() == "已暂停";
            let result = if paused {
                sonora_core::dlnacast::resume(&renderer)
            } else {
                sonora_core::dlnacast::pause(&renderer)
            };
            match result {
                Ok(()) => {
                    let label = if paused { "投送中" } else { "已暂停" };
                    app.ui.set_cast_state(label.into());
                    app.notify(if paused { "已继续投送" } else { "已暂停投送" });
                }
                Err(error) => app.notify_err(&format!("操作失败：{error}")),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_cast_stop(move || {
            let renderer = app
                .cast_renderer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let Some(renderer) = renderer else {
                app.notify("当前没有投送");
                return;
            };
            match sonora_core::dlnacast::stop(&renderer) {
                Ok(()) => {
                    app.ui.set_cast_current("".into());
                    app.ui.set_cast_state("未投送".into());
                    app.notify("已停止投送");
                }
                Err(error) => app.notify_err(&format!("停止失败：{error}")),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_set_cast_volume(move |value| {
            let renderer = app
                .cast_renderer
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let Some(renderer) = renderer else { return };
            let level = ((value.clamp(0.0, 1.0) * 100.0).round() as u8).min(100);
            app.ui.set_cast_volume(value);
            if let Err(error) = sonora_core::dlnacast::set_volume(&renderer, level) {
                app.notify_err(&format!("音量设置失败：{error}"));
            }
        });
    }
    {
        // SMB 卸载：net use <盘符> /delete
        let app = app.clone();
        ui.on_unmount_smb(move |label| {
            let label = label.to_string();
            let drive = label.split(' ').next().unwrap_or("").to_string();
            if drive.is_empty() {
                return;
            }
            let result = std::process::Command::new("net")
                .args(["use", &drive, "/delete", "/y"])
                .output();
            match result {
                Ok(output) if output.status.success() => {
                    {
                        let mut mounts = app.smb_mounts.lock().unwrap_or_else(|e| e.into_inner());
                        mounts.retain(|(d, _, _)| d != &drive);
                        let labels: Vec<String> = mounts
                            .iter()
                            .map(|(d, unc, _)| format!("{d} → {unc}"))
                            .collect();
                        app.ui.set_smb_mounts(ModelRc::new(VecModel::from(
                            labels.into_iter().map(|s| s.into()).collect::<Vec<slint::SharedString>>(),
                        )));
                    }
                    app.notify(&format!("已卸载 {drive}"));
                }
                Ok(output) => {
                    let text = String::from_utf8_lossy(&output.stderr).to_string();
                    app.notify_err(&format!("卸载失败：{}", text.trim()));
                }
                Err(error) => app.notify_err(&format!("卸载失败：{error}")),
            }
        });
    }
    // ── 智能歌单构建器 ─────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_new_smart_playlist(move || app.open_smart_builder());
    }
    {
        let app = app.clone();
        ui.on_smart_cycle_field(move || app.smart_cycle_field());
    }
    {
        let app = app.clone();
        ui.on_smart_cycle_op(move || app.smart_cycle_op());
    }
    {
        let app = app.clone();
        ui.on_smart_cycle_sort(move || app.smart_cycle_sort());
    }
    {
        let app = app.clone();
        ui.on_smart_cycle_order(move || app.smart_cycle_order());
    }
    {
        let app = app.clone();
        ui.on_smart_cycle_limit(move || app.smart_cycle_limit());
    }
    {
        let app = app.clone();
        ui.on_smart_create(move || app.smart_create());
    }
    {
        // 输入值变化时刷新预览
        let app = app.clone();
        let ui_weak = ui.as_weak();
        ui.on_smart_close(move || {
            app.ui.set_smart_open(false);
            let _ = ui_weak.upgrade();
        });
    }
    {
        // 歌单换封面：顶部封面 / 歌单菜单「更换歌单封面…」→ 打开二级弹层
        // （歌单内歌曲候选 + 本地图片）
        let app_change = app.clone();
        ui.on_change_playlist_cover(move || {
            let Some(pl_id) = app_change
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                app_change.notify("先打开一个歌单");
                return;
            };
            app_change.open_playlist_cover_editor(&pl_id);
        });
        // 封面弹层：选中歌单内某首歌的封面（或本地图片 / 取消）
        let app_pick = app.clone();
        ui.on_pl_cover_pick(move |track_id| {
            let pl_id = app_pick
                .pl_cover_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(pl_id) = pl_id {
                app_pick.ui.set_pl_cover_open(false);
                app_pick.set_playlist_cover_from_track(&pl_id, track_id.as_str());
            }
        });
        let app_file = app.clone();
        ui.on_pl_cover_file(move || {
            let pl_id = app_file
                .pl_cover_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(pl_id) = pl_id {
                // 取消选图时保持弹层开着；成功则关闭
                if app_file.pick_playlist_cover_file(&pl_id) {
                    *app_file.pl_cover_ctx.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    app_file.ui.set_pl_cover_open(false);
                }
            }
        });
        let app_cancel = app.clone();
        ui.on_pl_cover_cancel(move || {
            *app_cancel
                .pl_cover_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
            app_cancel.ui.set_pl_cover_open(false);
        });
        // 歌单拖动 / 右键上移下移后的重排（仅普通歌单）
        let app_reorder = app.clone();
        ui.on_playlist_reorder(move |from, to| {
            app_reorder.reorder_current_playlist(from, to);
        });
    }
    {
        // 歌单分享图：当前打开的歌单 → ShareImagePopup
        let app = app.clone();
        ui.on_share_current_playlist(move || {
            let id = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            match id {
                Some(id) => app.open_share_playlist(&id),
                None => app.notify("先打开一个歌单"),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_share_ranking(move || app.open_share_ranking());
    }
    {
        let app = app.clone();
        ui.on_pick_update(move || app.pick_update_package());
    }
    {
        let app = app.clone();
        ui.on_install_update(move || app.install_update_package());
    }
    {
        let app = app.clone();
        ui.on_export_bundle(move || app.export_data_bundle());
    }
    {
        let app = app.clone();
        ui.on_restore_bundle(move || app.restore_data_bundle());
    }
    {
        let app = app.clone();
        ui.on_cancel_bundle(move || {
            app.bundle_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            app.notify("已请求取消资料包任务");
        });
    }
    {
        // 资料包三开关（核心必选，其余两个可关）
        let app = app.clone();
        ui.on_toggle_bundle(move |index, on| {
            match index {
                1 => app.ui.set_bundle_scenes(on),
                2 => app.ui.set_bundle_decrypted(on),
                _ => app.ui.set_bundle_core(true),
            }
            app.persist(&[("bundle_flags", serde_json::json!({
                "scenes": app.ui.get_bundle_scenes(),
                "decrypted": app.ui.get_bundle_decrypted(),
            }))]);
        });
    }
    // 启动时读一次关联状态与更新状态（磁盘/注册表都轻量，主线程直接做）
    push_integration_status(&app);
    push_update_status(&app);
    // 启动时把卷积状态同步到设置页读数。
    ui.set_fir_text(        if settings.fir_enabled && !settings.fir_path.trim().is_empty() {
            let name = std::path::Path::new(&settings.fir_path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            format!("已启用：{name}")
        } else {
            "未启用".into()
        }
        .into(),
    );
    // ── 歌词设置页真实动作 ────────────────────────────────────────────
    {
        // 显示语言：原文 ⇄ 原文 + 翻译
        let app = app.clone();
        ui.on_cycle_lyric_mode(move || {
            // 显示语言在「原文 ⇄ 原文 + 翻译」间切；罗马音由听歌页「音」键单独选。
            let current = Settings::load(&app.db).lyric_mode;
            let on = current != "bilingual";
            app.set_lyric_translation(on);
            app.notify("已切换歌词语言");
        });
    }
    {
        // 高亮方式：逐字优先 ⇄ 整行高亮
        let app = app.clone();
        ui.on_cycle_word_mode(move || {
            let current = Settings::load(&app.db).word_mode;
            let next = if current == "auto" { "line" } else { "auto" };
            let label = if next == "auto" { "逐字优先" } else { "整行高亮" };
            app.ui.set_word_mode(label.into());
            app.persist(&[("word_mode", serde_json::json!(next))]);
            app.notify("已切换高亮方式");
        });
    }
    {
        // 桌面歌词布局：横向 ⇄ 竖向（同时应用到歌词窗尺寸/样式与样式小窗）
        let app = app.clone();
        ui.on_cycle_desktop_layout(move || app.cycle_desktop_layout());
    }
    {
        let app = app.clone();
        ui.on_toggle_low_refresh(move |on| {
            let mut settings = Settings::load(&app.db);
            settings.desktop_lyrics.low_refresh = on;
            app.ui.set_lyric_low_refresh(on);
            app.persist(&[(
                "desktop_lyrics",
                serde_json::to_value(&settings.desktop_lyrics).unwrap_or(serde_json::Value::Null),
            )]);
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_word_gradient(move |on| {
            let mut settings = Settings::load(&app.db);
            settings.desktop_lyrics.word_gradient = on;
            app.ui.set_lyric_gradient(on);
            app.persist(&[(
                "desktop_lyrics",
                serde_json::to_value(&settings.desktop_lyrics).unwrap_or(serde_json::Value::Null),
            )]);
        });
    }
    // ── 桌面歌词样式动作 ──────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_toggle_desktop_lock(move || app.toggle_desktop_lock_now());
    }
    {
        let app = app.clone();
        ui.on_toggle_desktop_click_through(move || app.toggle_desktop_click_through_now());
    }
    {
        // 恢复屏内位置：清掉保存的坐标，下次显示时回落到默认位置（居中）。
        let app = app.clone();
        ui.on_restore_desktop_position(move || {
            let mut settings = Settings::load(&app.db);
            settings.desktop_lyrics.x = None;
            settings.desktop_lyrics.y = None;
            app.persist(&[(
                "desktop_lyrics",
                serde_json::to_value(&settings.desktop_lyrics).unwrap_or(serde_json::Value::Null),
            )]);
            app.notify("桌面歌词位置已恢复");
        });
    }
    {
        // S213：设置页字号行（步进 ±1）
        let app = app.clone();
        ui.on_step_desktop_font(move |delta| adjust_desktop_font(&app, delta));
    }
    {
        // S213：设置页字号输入框（范围 18–48，非法输入回退旧值）
        let app = app.clone();
        ui.on_commit_desktop_font(move |text| commit_desktop_font(&app, &text));
    }
    {
        // S212：对齐原版——「歌词样式与渐变配色」打开独立样式小窗。
        let app = app.clone();
        ui.on_open_style_window(move || {
            app.push_desktop_style_window();
            let guard = app.desktop_style.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(win) = guard.as_ref() {
                win.show().ok();
            }
        });
    }
    // ── 投送与共享：发现设备 / 投送 / SMB 挂载 ──────────────────────────
    {
        // 发现设备：后台跑 dlnacast::discover（阻塞 3 秒），完成后回写列表。
        let app = app.clone();
        let renderers: Arc<std::sync::Mutex<Vec<sonora_core::dlnacast::Renderer>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let renderers_disc = renderers.clone();
        let weak_disc = app.ui.as_weak();
        let app_for_disc = app.clone();
        ui.on_discover(move || {
            app_for_disc.ui.set_cast_status("正在搜索设备…".into());
            let slot = renderers_disc.clone();
            let weak = weak_disc.clone();
            std::thread::spawn(move || {
                let found = sonora_core::dlnacast::discover(3000);
                let items: Vec<RendererItem> = found
                    .iter()
                    .map(|r| RendererItem {
                        id: r.id.clone().into(),
                        name: r.name.clone().into(),
                    })
                    .collect();
                let count = items.len();
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = found;
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_renderers(ModelRc::new(VecModel::from(items)));
                    ui.set_cast_status(
                        (if count == 0 {
                            "未发现设备，请确认电视/音箱与电脑在同一局域网".to_string()
                        } else {
                            format!("发现 {count} 台设备，点卡片即可投送")
                        })
                        .into(),
                    );
                });
            });
        });
        // 投送：把当前播放曲目通过 CastServer 暴露成 HTTP，再向渲染器发 SetAVTransportURI。
        let app_disc = app.clone();
        let app_cast = app_disc.clone();
        let renderers_cast = renderers.clone();
        ui.on_cast_to(move |id| {
            let Some(renderer) = renderers_cast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|r| r.id == id.as_str())
                .cloned()
            else {
                app_cast.notify("设备已离线，请重新发现");
                return;
            };
            let Some(track) = app_cast.now_track() else {
                app_cast.notify("请先播放一首歌曲");
                return;
            };
            let toasts = app_cast.toasts.clone();
            let cast_active = app_cast.cast_renderer.clone();
            let weak_cast = app_cast.ui.as_weak();
            let weak_for_status = weak_cast.clone();
            std::thread::spawn(move || {
                let mut server = sonora_core::dlnacast::CastServer::new();
                let mime = if track.format.eq_ignore_ascii_case("flac") {
                    "audio/flac"
                } else if track.format.eq_ignore_ascii_case("wav") {
                    "audio/wav"
                } else {
                    "audio/mpeg"
                };
                let url = server.register(&track.id, std::path::PathBuf::from(&track.path), mime);
                let result = sonora_core::dlnacast::cast(&renderer, &url, &track.title);
                let msg = match result {
                    Ok(_) => {
                        // 记住当前渲染器，供暂停/继续/音量/停止使用
                        *cast_active.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(renderer.clone());
                        let name = renderer.name.clone();
                        // S235：投送在后台线程完成，UI 属性必须回事件循环写，
                        // 否则 weak.upgrade() 在非 UI 线程可能拿不到窗口，状态条不刷新。
                        let status_name = name.clone();
                        let _ = weak_for_status.upgrade_in_event_loop(move |ui| {
                            ui.set_cast_current(status_name.into());
                            ui.set_cast_state("投送中".into());
                        });
                        format!("正在投送到 {name}")
                    }
                    Err(error) => format!("投送失败：{error}"),
                };
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("info", &msg);
                // 单次投送场景：让 server 常驻直到进程退出。
                std::mem::forget(server);
            });
        });
    }
    {
        // SMB 挂载：net use 到空闲盘符，成功后加入音乐文件夹并触发扫描。
        let app = app.clone();
        ui.on_mount_smb(move |share| {
            let share = share.to_string();
            let toasts = app.toasts.clone();
            let reload = app.reload_flag.clone();
            let weak = app.ui.as_weak();
            let mounts_slot = app.smb_mounts.clone();
            std::thread::spawn(move || {
                let (status, toast) = match smb_mount(&share) {
                    Ok((unc, drive)) => {
                        reload.store(true, std::sync::atomic::Ordering::Relaxed);
                        // 记进已挂载列表（盘符 → UNC → 原始输入）
                        let labels = {
                            let mut mounts =
                                mounts_slot.lock().unwrap_or_else(|e| e.into_inner());
                            if !mounts.iter().any(|(d, _, _)| d == &drive) {
                                mounts.push((drive.clone(), unc.clone(), share.clone()));
                            }
                            mounts
                                .iter()
                                .map(|(d, u, _)| format!("{d} → {u}"))
                                .collect::<Vec<_>>()
                        };
                        let weak_list = weak.clone();
                        let _ = weak_list.upgrade_in_event_loop(move |ui| {
                            ui.set_smb_mounts(ModelRc::new(VecModel::from(
                                labels
                                    .into_iter()
                                    .map(|s| s.into())
                                    .collect::<Vec<slint::SharedString>>(),
                            )));
                        });
                        (
                            format!("已挂载 {unc} → {drive}"),
                            format!("已挂载 {unc} 到 {drive}"),
                        )
                    }
                    Err(error) => (format!("挂载失败：{error}"), format!("挂载失败：{error}")),
                };
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("info", &toast);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.set_mount_status(status.into());
                });
            });
        });
    }
    // 开机读一次现有网络盘（net use 列出已连接的共享）
    {
        if let Ok(output) = std::process::Command::new("net").arg("use").output() {
            let text = String::from_utf8_lossy(&output.stdout).to_string();
            let mut mounts = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                // 形如 "Z        \server\share     Microsoft Windows Network"
                if trimmed.len() > 2
                    && trimmed.as_bytes().get(1) == Some(&b':')
                    && trimmed.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                {
                    let drive = format!("{}:", &trimmed[..1]);
                    if let Some(rest) = trimmed[2..].split_whitespace().next() {
                        if rest.starts_with("\\") || rest.starts_with("//") {
                            mounts.push((drive.clone(), rest.to_string(), rest.to_string()));
                        }
                    }
                }
            }
            if !mounts.is_empty() {
                let labels: Vec<slint::SharedString> = mounts
                    .iter()
                    .map(|(d, u, _)| format!("{d} → {u}").into())
                    .collect();
                ui.set_smb_mounts(ModelRc::new(VecModel::from(labels)));
                *app.smb_mounts.lock().unwrap_or_else(|e| e.into_inner()) = mounts;
            }
        }
    }
    app.load_playlists();

    // 验收辅助（只影响开发）：SONORA_SLINT_DIALOG=prompt|confirm|pick 启动即弹对应弹层，
    // 供 scripts/capture-window.ps1 截图做版式对照；正式发行不会设这个变量。
    if let Some(kind) = std::env::var_os("SONORA_SLINT_DIALOG") {
        let kind = kind.to_string_lossy().to_string();
        let weak = ui.as_weak();
        let pick_rows = ui.get_playlists();
        slint::Timer::single_shot(Duration::from_millis(400), move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            match kind.as_str() {
                "confirm" => {
                    ui.set_confirm_title("删除歌单".into());
                    ui.set_confirm_message(
                        "确定删除「深夜循环」吗？歌单本身会被移除，音乐文件保留。".into(),
                    );
                    ui.set_confirm_accept_label("删除".into());
                    ui.invoke_show_confirm();
                }
                "pick" => {
                    ui.set_pick_rows(pick_rows);
                    ui.set_pick_head("加入歌单 · 1 首".into());
                    ui.invoke_show_playlist_pick();
                }
                _ => {
                    ui.set_prompt_title("新建歌单".into());
                    ui.set_prompt_label("歌单名称".into());
                    ui.set_prompt_placeholder("例如：深夜循环".into());
                    ui.set_prompt_value("".into());
                    ui.set_prompt_error("".into());
                    ui.invoke_show_prompt();
                }
            }
        });
    }
    {
        let app = app.clone();
        ui.on_open_collection(move |id, _sx, _sy, _sw, _sh| {
            app.open_collection(id.as_str());
        });
    }
    {
        let app = app.clone();
        ui.on_open_playlist(move |id| {
            app.open_playlist(id.as_str());
        });
    }

    // ── 曲库检索 / 排序 / 显示列 / 批量 ──────────────────────────────────────
    {
        let app = app.clone();
        // 搜索图标只负责展开 / 收起输入框；搜索词留在状态里，
        // 收起后列表仍按它过滤（原版只切 .search-open，不清 query）
        ui.on_toggle_search(move || {
            let open = !app.ui.get_searching();
            if std::env::var_os("SONORA_SLINT_TRACE").is_some() {
                eprintln!("[s123] toggle-search -> {open}");
            }
            app.ui.set_searching(open);
        });
    }
    {
        let app = app.clone();
        ui.on_open_settings(move || {
            // S232：从听歌页/全屏进设置（含 EQ）先收覆盖层，标题栏与拖动手势才能回来。
            app.collapse_listening();
            app.ui.set_current_view(8);
        });
    }
    {
        let app = app.clone();
        ui.on_search(move |query| {
            app.set_library_query(app.ui.get_current_view(), query.as_str());
        });
    }
    {
        let app = app.clone();
        ui.on_set_sort(move |index| {
            app.set_library_sort(app.ui.get_current_view(), index);
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_bulk(move || {
            app.toggle_library_bulk(app.ui.get_current_view());
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_column(move |index| {
            app.toggle_library_column(index);
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_group(move |id| {
            let view = app.ui.get_current_view();
            app.toggle_group_selection(view, id.as_str());
        });
    }
    {
        // 切换音乐库 / 我喜欢 / 最近播放的页签：原版点页签即 selected.clear()。
        let app = app.clone();
        ui.on_library_tab_changed(move || {
            app.clear_selection();
        });
    }
    {
        let app = app.clone();
        ui.on_select_row(move |id| {
            app.select_row(app.ui.get_current_view(), id.as_str());
        });
    }
    {
        let app = app.clone();
        ui.on_select_row_range(move |id, keep| {
            app.select_row_range(app.ui.get_current_view(), id.as_str(), keep);
        });
    }
    {
        let app = app.clone();
        ui.on_select_all_toggled(move || {
            app.toggle_select_all(app.ui.get_current_view());
        });
    }
    {
        let app = app.clone();
        ui.on_paint_select(move |from, to, want| {
            app.paint_selection(app.ui.get_current_view(), from, to, want);
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_row_favorite(move |id| {
            let favorite = !app
                .db
                .stats(id.as_str())
                .map(|stats| stats.favorite)
                .unwrap_or(false);
            app.set_favorite(id.as_str(), favorite);
        });
    }
    {
        let app = app.clone();
        ui.on_locate_playing(move || {
            app.locate_playing();
        });
    }
    {
        let app = app.clone();
        ui.on_bulk_action(move |name| {
            app.bulk_action(name.as_str());
        });
    }

    // ── 工具弹层：选歌器 ─────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_add_favorites(move || {
            app.open_track_picker(PickTarget::AddFavorites);
        });
    }
    {
        let app = app.clone();
        ui.on_pick_track_query(move |text| {
            if let Some(pick) = app.track_pick.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                pick.query = text.to_string();
            }
            app.sync_track_pick();
        });
    }
    {
        let app = app.clone();
        ui.on_pick_track_toggle(move |id| {
            app.toggle_track_pick(id.as_str());
        });
    }
    {
        let app = app.clone();
        ui.on_pick_track_select_all_toggled(move || {
            let add = app.ui.get_pick_track_select_all() != 2;
            let ids: Vec<String> = if add {
                (0..app.ui.get_pick_track_rows().row_count())
                    .filter_map(|index| app.ui.get_pick_track_rows().row_data(index))
                    .filter(|row| !row.selected)
                    .map(|row| row.id.to_string())
                    .collect()
            } else {
                Vec::new()
            };
            if let Some(pick) = app.track_pick.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                if add {
                    pick.selected.extend(ids);
                } else {
                    pick.selected.clear();
                }
            }
            app.sync_track_pick();
        });
    }
    {
        let app = app.clone();
        ui.on_pick_track_set_sort(move |index| {
            if let Some(pick) = app.track_pick.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                pick.sort = PICK_SORTS
                    .get(index.max(0) as usize)
                    .copied()
                    .unwrap_or(SortKey::Title);
            }
            app.sync_track_pick();
        });
    }
    {
        let app = app.clone();
        ui.on_pick_track_submit(move || {
            let ids = app
                .track_pick
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|pick| pick.selected.clone())
                .unwrap_or_default();
            if ids.is_empty() {
                return;
            }
            app.close_track_picker(Some(ids));
        });
    }
    {
        let app = app.clone();
        ui.on_pick_track_close(move || {
            app.close_track_picker(None);
        });
    }

    // ── 工具弹层：补全任务 ───────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_open_batch(move || {
            app.open_batch();
        });
    }
    {
        let app = app.clone();
        ui.on_batch_start(move || {
            let pending = app.batch_ids.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let kind = app.batch_kind.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let started = app
                .batch_started
                .load(std::sync::atomic::Ordering::Relaxed);
            if !started && !pending.is_empty() {
                let embed = app.ui.get_batch_embed();
                app.start_metadata_batch(pending, &kind, embed);
            }
            app.sync_batch();
        });
    }
    {
        let app = app.clone();
        ui.on_batch_cancel(move || {
            let id = app.metadata.snapshot(&app.data_dir).id;
            if !id.is_empty() {
                app.metadata.cancel(&id);
            }
            app.sync_batch();
        });
    }
    {
        let app = app.clone();
        ui.on_batch_retry(move || {
            let progress = app.metadata.snapshot(&app.data_dir);
            let ids: Vec<String> = progress
                .rows
                .iter()
                .filter(|row| matches!(row.status.as_str(), "failed" | "cancelled" | "review"))
                .map(|row| row.id.clone())
                .collect();
            if ids.is_empty() || progress.active {
                return;
            }
            let kind = if progress.kind.is_empty() {
                "lyrics".to_string()
            } else {
                progress.kind
            };
            let embed = app.ui.get_batch_embed();
            app.start_metadata_batch(ids, &kind, embed);
            app.sync_batch();
        });
    }
    {
        let app = app.clone();
        ui.on_batch_review(move |id| {
            // 手动核对：按曲打开对应工具页（P1 修复）。
            // 以前只弹提示让用户自己去听歌页找入口，批量处理后逐首核对断成两截；
            // 现在歌词任务直接打开该曲的歌词下载页，封面任务打开该曲的封面编辑器。
            app.close_batch();
            let track = app
                .tracks()
                .iter()
                .find(|track| track.id == id.as_str())
                .cloned();
            let Some(track) = track else {
                app.notify("歌曲已不在音乐库中");
                return;
            };
            let kind = app.metadata.snapshot(&app.data_dir).kind;
            // open_lyrics_download_page / open_cover_editor 都从 menu_ctx 取「右键点中的那首」，
            // 这里把上下文指到目标曲目，即可按曲打开。
            *app.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((track.id.clone(), Vec::new()));
            if kind == "covers" {
                app.open_cover_editor();
            } else {
                app.open_lyrics_download_page();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_batch_close(move || {
            app.close_batch();
        });
    }

    // ── 工具弹层：音乐解密 ───────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_open_decrypt(move || {
            app.open_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_pick_files(move || {
            let db = app.db.clone();
            let dialog = dialog_dirs::dialog(&db, dialog_dirs::DECRYPT_FILES)
                .set_title("选择加密音乐")
                .add_filter(
                    "加密音乐",
                    &[
                        "mflac", "mgg", "mmp4", "kwm", "kgm", "kgma", "kgg", "vpr", "ncm", "flac",
                    ],
                );
            if let Some(first) = dialog.pick_files() {
                if let Some(path) = first.first() {
                    dialog_dirs::remember(&db, dialog_dirs::DECRYPT_FILES, path);
                }
                let mut paths = app.decrypt_paths.lock().unwrap_or_else(|e| e.into_inner());
                for path in first {
                    if !paths.contains(&path) {
                        paths.push(path);
                    }
                }
                drop(paths);
                app.sync_decrypt();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_pick_folder(move || {
            let db = app.db.clone();
            if let Some(dir) =
                dialog_dirs::dialog(&db, dialog_dirs::DECRYPT_FOLDER).pick_folder()
            {
                dialog_dirs::remember_dir(&db, dialog_dirs::DECRYPT_FOLDER, &dir);
                let mut paths = app.decrypt_paths.lock().unwrap_or_else(|e| e.into_inner());
                if !paths.contains(&dir) {
                    // 文件夹只记一层：解密内核会自己递归找加密文件
                    if !paths.iter().any(|path| path.starts_with(&dir)) {
                        paths.retain(|path| !dir.starts_with(path));
                        paths.push(dir);
                    }
                }
                drop(paths);
                app.sync_decrypt();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_clear_files(move || {
            app.decrypt_paths
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            app.sync_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_change_output(move || {
            let db = app.db.clone();
            if let Some(dir) =
                dialog_dirs::dialog(&db, dialog_dirs::DECRYPT_OUTPUT).pick_folder()
            {
                dialog_dirs::remember_dir(&db, dialog_dirs::DECRYPT_OUTPUT, &dir);
                *app.decrypt_output.lock().unwrap_or_else(|e| e.into_inner()) =
                    dir.to_string_lossy().into_owned();
                app.sync_decrypt();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_set_fixed(move |fixed| {
            app.decrypt_fixed
                .store(fixed, std::sync::atomic::Ordering::Relaxed);
            app.sync_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_set_auto_import(move |on| {
            app.decrypt_auto_import
                .store(on, std::sync::atomic::Ordering::Relaxed);
            app.sync_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_set_failed_only(move |on| {
            app.decrypt_failed_only
                .store(on, std::sync::atomic::Ordering::Relaxed);
            *app.decrypt_page.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            app.sync_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_start(move || {
            app.start_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_cancel_task(move || {
            app.decrypt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel();
            app.sync_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_retry(move || {
            let snapshot = app
                .decrypt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot();
            let failed: Vec<PathBuf> = snapshot
                .rows
                .iter()
                .filter(|row| matches!(row.status.as_str(), "failed" | "cancelled"))
                .map(|row| PathBuf::from(&row.source))
                .filter(|path| path.is_file())
                .collect();
            if failed.is_empty() {
                return;
            }
            *app.decrypt_paths.lock().unwrap_or_else(|e| e.into_inner()) = failed;
            app.start_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_reveal_output(move || {
            let snapshot = app
                .decrypt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot();
            let target = if snapshot.output_mode == "source" {
                snapshot
                    .rows
                    .iter()
                    .filter(|row| row.status == "done")
                    .filter_map(|row| row.output.as_deref())
                    .last()
                    .map(PathBuf::from)
            } else {
                let dir = app
                    .decrypt_output
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if dir.trim().is_empty() {
                    None
                } else {
                    Some(PathBuf::from(dir))
                }
            };
            match target {
                Some(target) if !target.as_os_str().is_empty() => app.reveal_path(&target),
                _ => app.notify("完成后才能打开产物所在文件夹"),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_reveal_report(move || {
            let snapshot = app
                .decrypt
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot();
            match snapshot.report_path {
                Some(path) => app.reveal_path(Path::new(&path)),
                None => app.notify("任务完成后才有完整报告"),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_page(move |delta| {
            let mut page = app.decrypt_page.lock().unwrap_or_else(|e| e.into_inner());
            *page = page.saturating_add_signed(delta as isize);
            drop(page);
            app.sync_decrypt();
        });
    }
    {
        let app = app.clone();
        ui.on_decrypt_close(move || {
            app.close_decrypt();
        });
    }

    // ── 工具弹层：标签编辑器 / 片段剪取 / 频谱报告 / 分享图 ─────────────
    {
        let app = app.clone();
        ui.on_tag_edit(move |key, value| app.tag_edit(&key, &value));
    }
    {
        let app = app.clone();
        ui.on_tag_save(move || app.tag_save());
    }
    {
        let app = app.clone();
        ui.on_tag_close(move || {
            app.ui.set_tag_open(false);
            app.tag_draft
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
        });
    }
    {
        let app = app.clone();
        ui.on_clip_set_start(move |ratio| app.clip_set_start(ratio));
    }
    {
        let app = app.clone();
        ui.on_clip_set_end(move |ratio| app.clip_set_end(ratio));
    }
    {
        let app = app.clone();
        ui.on_clip_pick_start(move || app.clip_pick_current(true));
    }
    {
        let app = app.clone();
        ui.on_clip_pick_end(move || app.clip_pick_current(false));
    }
    {
        let app = app.clone();
        ui.on_clip_export(move || app.clip_export());
    }
    {
        let app = app.clone();
        ui.on_clip_close(move || {
            app.ui.set_clip_open(false);
            app.clip_ctx.lock().unwrap_or_else(|e| e.into_inner()).take();
        });
    }
    {
        let app = app.clone();
        ui.on_spectrum_export(move || app.export_spectrum_report());
    }
    {
        let app = app.clone();
        ui.on_spectrum_close(move || app.ui.set_spectrum_open(false));
    }
    {
        let app = app.clone();
        ui.on_share_toggle_watermark(move |on| {
            app.ui.set_share_watermark(on);
            app.refresh_share_preview();
        });
    }
    {
        let app = app.clone();
        ui.on_share_export(move || app.share_export_image());
    }
    {
        let app = app.clone();
        ui.on_share_export_text(move || app.share_export_text());
    }
    // ── 封面选择器 ───────────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_cover_query(move |title, artist, source| {
            app.cover_search(title.as_str(), artist.as_str(), source.as_str())
        });
    }
    {
        let app = app.clone();
        ui.on_cover_select(move |index| app.cover_select(index));
    }
    {
        let app = app.clone();
        ui.on_cover_select_local(move || app.cover_select_local());
    }
    {
        let app = app.clone();
        ui.on_cover_pick_local(move || app.cover_pick_local());
    }
    {
        let app = app.clone();
        ui.on_cover_clear_local(move || app.cover_clear_local());
    }
    {
        let app = app.clone();
        ui.on_cover_apply(move |index| app.cover_apply(index));
    }
    {
        let app = app.clone();
        ui.on_cover_apply_local(move || app.cover_apply_local());
    }
    {
        let app = app.clone();
        ui.on_cover_preview_retry(move |index| app.cover_preview_retry(index));
    }
    {
        let app = app.clone();
        ui.on_cover_sort_change(move |sort| app.cover_set_sort(sort.as_str()));
    }
    {
        let app = app.clone();
        ui.on_cover_preview_load(move |index| app.cover_preview_load(index));
    }
    {
        let app = app.clone();
        ui.on_cover_preview_current_load(move || app.cover_preview_current_load());
    }
    {
        let app = app.clone();
        ui.on_cover_preview_close(move || app.cover_preview_close());
    }
    {
        let app = app.clone();
        ui.on_cover_close(move || app.close_cover_editor());
    }
    {
        let app = app.clone();
        ui.on_share_close(move || {
            app.ui.set_share_open(false);
            app.share_ctx.lock().unwrap_or_else(|e| e.into_inner()).take();
            app.share_text.lock().unwrap_or_else(|e| e.into_inner()).take();
            let preview = std::env::temp_dir()
                .join(format!("sonora-share-preview-{}.png", std::process::id()));
            let _ = std::fs::remove_file(preview);
        });
    }
    // ── 下载歌词弹窗（当前歌词版本 / 搜索 / 预览 / 保存）────────────
    {
        let app = app.clone();
        ui.on_lyric_download_search(move |title, artist| {
            app.lyric_dl_search(title.to_string(), artist.to_string());
        });
    }
    {
        let app = app.clone();
        ui.on_lyric_download_pick(move |index| app.lyric_dl_pick(index));
    }
    {
        let app = app.clone();
        ui.on_lyric_preview_save(move || app.lyric_dl_save());
    }
    {
        let app = app.clone();
        ui.on_lyric_preview_back(move || app.lyric_dl_preview_back());
    }
    {
        let app = app.clone();
        ui.on_lyric_dialog_use_version(move |key| app.lyric_dialog_use_version(&key));
    }
    {
        let app = app.clone();
        ui.on_lyric_dialog_delete_version(move |key| {
            app.lyric_dialog_delete_version(&key)
        });
    }


    // ── toast 队列 ───────────────────────────────────────────────────
    {
        let app = app.clone();
        ui.on_toast_toggle_panel(move || {
            let open = !app.ui.get_toast_panel_open();
            app.ui.set_toast_panel_open(open);
        });
    }
    {
        let app = app.clone();
        ui.on_toast_dismiss(move |seq| {
            app.toasts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .dismiss(seq.max(0) as u64);
        });
    }
    {
        let app = app.clone();
        ui.on_toast_copy_row(move |seq| {
            let text = {
                let state = app.toasts.lock().unwrap_or_else(|e| e.into_inner());
                state
                    .entries
                    .iter()
                    .chain(state.archive.iter())
                    .find(|entry| entry.seq == seq.max(0) as u64)
                    .map(|entry| entry.text.clone())
            };
            if let Some(text) = text {
                if win32::copy(&text) {
                    app.notify("已复制");
                }
            }
        });
    }

    if let Ok(id) = std::env::var("SONORA_SLINT_COLLECTION") {
        app.open_collection(&id);
    }
    if let Ok(id) = std::env::var("SONORA_SLINT_PLAYLIST") {
        let playlist_id = app
            .db
            .playlists()
            .unwrap_or_default()
            .get(id.parse::<usize>().unwrap_or(0))
            .map(|playlist| playlist.id.clone());
        if let Some(playlist_id) = playlist_id {
            app.open_playlist(&playlist_id);
        }
    }

    app.refresh_view(ui.get_current_view());

    {
        let app = app.clone();
        ui.on_toggle_favorite(move || {
            // 视频伪曲目（video:...）不在曲库统计里，视频播放中不写收藏（原版禁用收藏钮）
            if app.video_is_active() {
                return;
            }
            let Some(id) = app.playing_id() else {
                return;
            };
            let favorite = !app
                .db
                .stats(&id)
                .map(|stats| stats.favorite)
                .unwrap_or(false);
            app.set_favorite(&id, favorite);
        });
    }

    {
        let app = app.clone();
        ui.on_toggle_lyric_translation(move || {
            // #37：单一入口，避免与面板语言切换互相覆盖把整块歌词关掉。
            // 二选一：罗马音模式下点「译」切回译文（保持副轨显示），否则普通开关。
            let showing = app.ui.get_lyric_translation() && !app.ui.get_lyric_romaji();
            app.set_lyric_translation(!showing);
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_lyric_romaji(move || {
            // 二选一：译文模式下点「音」切到罗马音（保持副轨显示），否则普通开关。
            let showing = app.ui.get_lyric_translation() && app.ui.get_lyric_romaji();
            app.set_lyric_romaji(!showing);
        });
    }

    // 听歌页背景模式：索引 ↔ 原版 fullscreen_mode 键名，选完立即落盘。
    {
        let app = app.clone();
        ui.on_set_bg_mode(move |index| {
            let key = BG_MODES.get(index as usize).map(|(k, _)| *k).unwrap_or("cover");
            app.ui.set_bg_mode(index);
            app.persist(&[("fullscreen_mode", serde_json::json!(key))]);
        });
    }
    // ── 外观页动作 ────────────────────────────────────────────────
    {
        // 默认听歌背景：与听歌页同一 fullscreen_mode 键，设置页缩略图点击即选。
        let app = app.clone();
        ui.on_pick_bg(move |index| {
            let key = BG_MODES.get(index as usize).map(|(k, _)| *k).unwrap_or("cover");
            app.ui.set_bg_mode(index);
            app.apply_scene(app.ui.get_theme_dark());
            app.persist(&[("fullscreen_mode", serde_json::json!(key))]);
        });
    }
    {
        // set-look.012：勾选/取消一个背景模式。原版口径：最多 6 项、至少 1 项；
        // 取消的若是当前模式，fullscreen_mode 落到剩余第一项。
        let app = app.clone();
        ui.on_toggle_bg_mode(move |key| {
            let settings = Settings::load(&app.db);
            let mut picked: Vec<String> = if settings.background_modes.is_empty() {
                BG_MODES.iter().take(BG_MODE_MAX).map(|(k, _)| k.to_string()).collect()
            } else {
                settings.background_modes.clone()
            };
            if let Some(pos) = picked.iter().position(|k| k == key.as_str()) {
                if picked.len() == 1 {
                    app.notify("至少保留一种背景模式".into());
                    return;
                }
                picked.remove(pos);
            } else {
                if picked.len() >= BG_MODE_MAX {
                    app.notify(&format!("最多启用 {BG_MODE_MAX} 种背景模式"));
                    return;
                }
                picked.push(key.to_string());
            }
            let mut patch = vec![("background_modes", serde_json::json!(picked))];
            if !picked.iter().any(|k| k == &settings.fullscreen_mode) {
                let first = picked.first().cloned().unwrap_or_else(|| "cover".into());
                patch.push(("fullscreen_mode", serde_json::json!(first)));
            }
            app.persist(&patch);
            let fresh = Settings::load(&app.db);
            sync_bg_mode_options(&app.ui, &fresh);
            if !picked.iter().any(|k| k == &settings.fullscreen_mode) {
                // 当前模式被取消：视图切到新的第一项，保持场景一致。
                let first = picked.first().map(String::as_str).unwrap_or("cover");
                if let Some(index) = BG_MODES.iter().position(|(k, _)| *k == first) {
                    app.ui.set_bg_mode(index as i32);
                    app.apply_scene(app.ui.get_theme_dark());
                }
            }
        });
    }
    {
        // set-look.007：隐藏壁纸管理。恢复单条 / 全部 → 改 wallpaper_blocklist 落盘。
        let app_show = app.clone();
        ui.on_show_blocklist(move || {
            let settings = Settings::load(&app_show.db);
            sync_blocklist(&app_show.ui, &settings);
            app_show.ui.set_blocklist_open(true);
        });
        let app_restore = app.clone();
        ui.on_restore_blocked(move |name| {
            let settings = Settings::load(&app_restore.db);
            let next: Vec<String> = settings
                .wallpaper_blocklist
                .iter()
                .filter(|item| item.as_str() != name.as_str())
                .cloned()
                .collect();
            app_restore.persist(&[("wallpaper_blocklist", serde_json::json!(next))]);
            let fresh = Settings::load(&app_restore.db);
            sync_blocklist(&app_restore.ui, &fresh);
        });
        let app_restore_all = app.clone();
        ui.on_restore_all_blocked(move || {
            app_restore_all.persist(&[("wallpaper_blocklist", serde_json::json!([]))]);
            let fresh = Settings::load(&app_restore_all.db);
            sync_blocklist(&app_restore_all.ui, &fresh);
        });
    }
    {
        // set-look.005 / S200–S202：壁纸导入。点「导入壁纸」直接先选文件夹 → 后台扫描 →
        // 弹层逐条预览；「导入并启用」成功给提示条，并把预览图写进 preview_path。
        let app_show_import = app.clone();
        ui.on_show_wallpaper_import(move || {
            pick_wallpaper_folder(&app_show_import);
        });
        let app_choose_folder = app.clone();
        ui.on_wallpaper_choose_folder(move || {
            pick_wallpaper_folder(&app_choose_folder);
        });
        let app_hide = app.clone();
        ui.on_wallpaper_hide_one(move |id| {
            let id = id.to_string();
            let folder = app_hide
                .wallpaper_candidates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .cloned();
            let Some(folder) = folder else {
                app_hide.notify("找不到该候选，请重新扫描");
                return;
            };
            let settings = Settings::load(&app_hide.db);
            let mut blocked = settings.wallpaper_blocklist.clone();
            // 黑名单与扫描过滤同键：文件夹候选 = 文件夹名，单文件候选 = video-<sha>。
            let key = if Path::new(&folder).is_file() {
                id.clone()
            } else {
                Path::new(&folder)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| id.clone())
            };
            if !blocked.contains(&key) {
                blocked.push(key);
            }
            app_hide.persist(&[("wallpaper_blocklist", serde_json::json!(blocked))]);
            let fresh = Settings::load(&app_hide.db);
            sync_blocklist(&app_hide.ui, &fresh);
            // 弹层里立刻移除该行，并用 toast 告知（原版：已隐藏：<标题>）。
            let rows = app_hide.ui.get_wallpaper_rows();
            let mut title = id.clone();
            let mut kept: Vec<WallpaperRow> = Vec::new();
            for index in 0..rows.row_count() {
                if let Some(row) = rows.row_data(index) {
                    if row.id == id {
                        title = row.title.to_string();
                    } else {
                        kept.push(row);
                    }
                }
            }
            app_hide
                .ui
                .set_wallpaper_rows(ModelRc::new(VecModel::from(kept)));
            app_hide.ui.set_wallpaper_status("".into());
            app_hide.notify(&format!("已隐藏：{title}"));
        });
        let app_import = app.clone();
        ui.on_wallpaper_import_one(move |id| {
            let folder = app_import
                .wallpaper_candidates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(id.as_str())
                .cloned();
            let Some(folder) = folder else {
                app_import.notify("找不到该候选，请重新扫描");
                return;
            };
            let db = app_import.db.clone();
            let data_dir = app_import.data_dir.clone();
            let weak = app_import.ui.as_weak();
            let toasts = app_import.toasts.clone();
            std::thread::spawn(move || {
                let result = wallpaper_import::import(Path::new(&folder), &data_dir);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    match result {
                        Ok(w) => {
                            // 落 wallpapers 缓存清单 + 设为当前壁纸；picture 同时写
                            // background_image，走已有的静态背景渲染链路。
                            let settings = Settings::load(&db);
                            let mut list = settings.wallpapers.clone();
                            list.retain(|item| item.id != w.id);
                            let outgoing_picture = settings
                                .wallpaper
                                .as_ref()
                                .is_some_and(|v| v.kind == "picture");
                            let entry = sonora_core::state::WallpaperSettings {
                                id: w.id.clone(),
                                kind: w.kind.clone(),
                                title: w.title.clone(),
                                media_path: w.media_path.clone(),
                                source_folder: Some(folder.clone()),
                                // S199：把候选预览图与修改时间一起存档，重开直接复用。
                                preview_path: w.preview_path.clone(),
                                preview_modified: w.preview_modified,
                            };
                            list.push(entry.clone());
                            let mut patch = vec![
                                ("wallpapers", serde_json::json!(list)),
                                ("wallpaper", serde_json::json!(entry)),
                                ("wallpaper_enabled", serde_json::json!(true)),
                            ];
                            if w.kind == "picture" {
                                patch.push(("background_image", serde_json::json!(w.media_path)));
                            } else if outgoing_picture {
                                patch.push(("background_image", serde_json::Value::Null));
                            }
                            {
                                let patch = serde_json::Value::Object(
                                    patch
                                        .into_iter()
                                        .map(|(key, value)| (key.to_string(), value))
                                        .collect(),
                                );
                                if let Err(error) = db.patch_json_object_setting("app_settings", &patch) {
                                    eprintln!("壁纸设置写入失败：{error}");
                                }
                            }
                            sync_blocklist(&ui, &Settings::load(&db));
                            ui.set_wallpaper_kind(crate::wallpaper::kind_label(&w.kind).into());
                            ui.set_wallpaper_revision(ui.get_wallpaper_revision().wrapping_add(1));
                            ui.set_wallpaper_text("已启用".into());
                            ui.set_wallpaper_name(w.title.as_str().into());
                            ui.set_wallpaper_status("".into());
                            // 导入完成即关弹层（原版 closeModal）
                            ui.set_wallpaper_import_open(false);
                            // S202：成功提示条（原版 toast「已导入并启用：<标题>」）
                            toasts
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push("info", &format!("已导入并启用：{}", w.title));
                        }
                        Err(message) => {
                            ui.set_wallpaper_status(message.into());
                        }
                    }
                });
            });
        });
    }
    {
        // S192：壁纸毛玻璃强度（0..1 → 0..100）。拖动时只更新界面（主内容区玻璃覆盖层
        // 按 blur 实时混合底色透明度，原版 --wallpaper-glass-alpha + backdrop blur），
        // 200ms 防抖后落库；不再等 220ms 重启壁纸解码。
        let app = app.clone();
        let pending: std::sync::Arc<std::sync::Mutex<Option<i32>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        ui.on_set_blur(move |value| {
            let value = value.clamp(0.0, 1.0);
            let percent = (value * 100.0).round() as i32;
            app.ui.set_blur(value);
            app.ui.set_blur_text(format!("{percent}%").into());
            let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
            let schedule = slot.is_none();
            *slot = Some(percent);
            drop(slot);
            if schedule {
                let app = app.clone();
                let pending = pending.clone();
                slint::Timer::single_shot(Duration::from_millis(200), move || {
                    let value = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(percent) = value {
                        app.persist(&[("wallpaper_blur", serde_json::json!(percent))]);
                    }
                });
            }
        });
    }
    {
        // S191：窗口透明强度滑条（0..1 档位）→ 原版曲线 opacity = 1 − 0.5·s²（0.5–1.0）：
        // 拖动时即时应用主窗口原生透明度并刷新百分比；落库防抖 200ms。
        let app = app.clone();
        let pending: std::sync::Arc<std::sync::Mutex<Option<f64>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        ui.on_set_window_opacity(move |value| {
            let strength = value.clamp(0.0, 1.0);
            let opacity = 1.0 - 0.5 * (strength as f64) * (strength as f64);
            app.ui.set_window_opacity_strength(strength);
            app.ui
                .set_opacity_text(format!("{}%", (strength * 100.0).round() as i32).into());
            #[cfg(target_os = "windows")]
            if let Some(hwnd) = window_hwnd(&app.ui.window()) {
                native_win::set_window_opacity(hwnd, opacity as f32);
            }
            let mut slot = pending.lock().unwrap_or_else(|e| e.into_inner());
            let schedule = slot.is_none();
            *slot = Some(opacity);
            drop(slot);
            if schedule {
                let app = app.clone();
                let pending = pending.clone();
                slint::Timer::single_shot(Duration::from_millis(200), move || {
                    let value = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(opacity) = value {
                        app.persist(&[("window_opacity", serde_json::json!(opacity))]);
                    }
                });
            }
        });
    }
    {
        // 随心换背景：选图 → 复制到 data/backgrounds → 落 background_image。
        let app = app.clone();
        ui.on_pick_bg_image(move || {
            // 对话框放后台线程跑（原因同 pick_wallpaper_folder：同步 rfd 阻塞事件循环
            // 会把整窗冻住）。选完图回事件循环落库与刷新界面。
            let db = app.db.clone();
            let data_dir = app.data_dir.clone();
            let weak = app.ui.as_weak();
            let toasts = app.toasts.clone();
            std::thread::spawn(move || {
                // 原版选背景图走独立的「背景图」目录记忆，不是音乐文件夹
                let dialog = dialog_dirs::dialog(&db, dialog_dirs::BACKGROUND)
                    .set_title("选择背景图片")
                    .add_filter("图片", &["png", "jpg", "jpeg", "webp", "bmp"]);
                let Some(path) = dialog.pick_file() else { return };
                let message = {
                    let bg_dir = data_dir.join("backgrounds");
                    std::fs::create_dir_all(&bg_dir).ok();
                    let ext = path
                        .extension()
                        .map(|e| e.to_string_lossy().to_string())
                        .unwrap_or_else(|| "png".into());
                    let dest = bg_dir.join(format!("custom.{ext}"));
                    match std::fs::copy(&path, &dest) {
                        Ok(_) => {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_else(|| "背景图".into());
                            crate::persist_settings(
                                &db,
                                &[
                                    ("background_image", serde_json::json!(dest.to_string_lossy().to_string())),
                                    ("wallpaper_enabled", serde_json::json!(false)),
                                ],
                            );
                            let _ = slint::invoke_from_event_loop(move || {
                                if let Some(ui) = weak.upgrade() {
                                    ui.set_wallpaper_revision(
                                        ui.get_wallpaper_revision().wrapping_add(1),
                                    );
                                    ui.set_bg_image_name(name.as_str().into());
                                }
                            });
                            "背景图片已设置".to_string()
                        }
                        Err(error) => format!("复制图片失败：{error}"),
                    }
                };
                toasts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push("info", &message);
            });
        });
    }
    {
        let app = app.clone();
        ui.on_clear_bg_image(move || {
            let settings = Settings::load(&app.db);
            if settings.wallpaper.as_ref().is_some_and(|w| w.kind == "picture") {
                app.persist(&[("background_image", serde_json::Value::Null), ("wallpaper_enabled", false.into())]);
            } else {
                app.persist(&[("background_image", serde_json::Value::Null)]);
            }
            app.ui.set_wallpaper_revision(app.ui.get_wallpaper_revision().wrapping_add(1));
            app.ui.set_bg_image_name("".into());
            app.notify("已清除背景图");
        });
    }

    // 覆盖全屏：走原生窗口全屏，退出听歌页时务必收回。
    {
        let app = app.clone();
        ui.on_toggle_cover_fullscreen(move || {
            // 统一走 set_cover_fullscreen：进入记几何、退出还原位置/尺寸（#31）。
            let on = !app.ui.get_cover_fullscreen();
            app.set_cover_fullscreen(on);
        });
    }

    // 歌曲右键菜单（SongMenuCtl）：open 在菜单 show 之前同步执行——用 Slint 事件
    // 当下写入的光标位置定位（无则回退系统光标），写回收藏/可用状态、记住「曲目 id + 打开时所在视图的播放顺序」（与
    // 原版 playFrom(tracks, i) 的队列语义一致），然后 invoke show-song-menu 弹出。
    // 注：全局回调不能在 .slint 组件体内实现（解析器不支持限定名回调连接），
    // 必须在这边 on_open 里落地。
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_open(move |id| {
            let menu = app.ui.global::<SongMenuCtl>();
            // 定位：右键菜单开在光标处。不用 Slint 的 absolute-position——
            // 实测 ListView 内它少算了祖先偏移（弹窗左移约 52px），光标最可靠。
            let window = app.ui.window();
            let scale = window.scale_factor();
            let origin = window.position();
            let size = window.size();
            let win_w = size.width as f64 / scale as f64;
            let win_h = size.height as f64 / scale as f64;
            menu.set_available_width(win_w as f32);
            menu.set_available_height((win_h - 16.0).max(80.0) as f32);
            menu.set_playlists(ModelRc::new(VecModel::from(
                app.db.playlists().unwrap_or_default().iter()
                    .map(|playlist| app.playlist_row(playlist, false)).collect::<Vec<_>>()
            )));
            let supported = app
                .tracks()
                .iter()
                .find(|t| t.id == id.as_str())
                .map(|t| t.supported)
                .unwrap_or(false);
            let liked = app.db.stats(&id).map(|s| s.favorite).unwrap_or(false);
            let rating = app.db.stats(&id).map(|s| s.rating).unwrap_or(0);
            menu.set_supported(supported);
            menu.set_liked(liked);
            menu.set_rating(rating as i32);
            // 当前曲目的 MV 绑定：右键「绑定/播放/更换/解除」按此切换显示。
            let bound = app.bound_video_for_track(id.as_str());
            match bound {
                Some(video) => {
                    menu.set_mv_bound(true);
                    menu.set_mv_available(video.available);
                    menu.set_mv_title(video.video.title.clone().into());
                }
                None => {
                    menu.set_mv_bound(false);
                    menu.set_mv_available(false);
                    menu.set_mv_title("".into());
                }
            }
            // 歌单详情页（view 9 且 kind=0）里右键：显示「上移/下移/从歌单移除」。
            let in_playlist = app.ui.get_current_view() == 9
                && app.ui.get_collection_kind() == 0
                && app
                    .current_playlist
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some();
            menu.set_in_playlist(in_playlist);
            // 上移/下移只在普通歌单 + 无搜索 + 歌单顺序下可用（原版 reorderable 条件）；
            // 智能歌单由规则生成，后端也拒绝重排。
            let can_reorder = in_playlist
                && !app.ui.get_collection_smart()
                && app
                    .playlist_query
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .trim()
                    .is_empty()
                && app.playlist_sort.load(std::sync::atomic::Ordering::Relaxed) == 0;
            menu.set_can_reorder(can_reorder);
            // 贴边收进来要按真实内容尺寸（与 song-menu.slint 的 normal-h/playlist-h 对齐）
            let menu_w = 210.0f64;
            let menu_h = if in_playlist { 386.0f64 } else { 266.0f64 };
            // Slint 侧在右键按下的事件里就写入了 TouchArea 的窗口局部坐标；
            // 它比事后 GetCursorPos 更可靠（弹层/滚动/窗口移动时不会漂移）。
            // 队列「更多」等非表格入口没写这个属性，仍走系统光标兜底。
            let px = menu.get_pointer_x();
            let py = menu.get_pointer_y();
            let has_pointer = px >= 0.0 && py >= 0.0;
            menu.set_pointer_x(-1.0);
            menu.set_pointer_y(-1.0);
            let cursor = if has_pointer {
                Some((px as f64, py as f64))
            } else {
                win32::cursor_pos().map(|(cx, cy)| {
                    let scale64 = scale as f64;
                    (((cx - origin.x) as f64) / scale64, ((cy - origin.y) as f64) / scale64)
                })
            };
            if let Some((mut x, mut y)) = cursor {
                if std::env::var_os("SONORA_SLINT_TRACE").is_some() {
                    eprintln!(
                        "trace: menu cursor=({x:.1},{y:.1}) from_slint={has_pointer} origin=({},{}) scale={scale} size=({},{})",
                        origin.x, origin.y, size.width, size.height
                    );
                }
                x = x.clamp(8.0, (win_w - menu_w - 8.0).max(8.0));
                y = y.clamp(8.0, (win_h - menu_h - 8.0).max(8.0));
                menu.set_menu_x(x as f32);
                menu.set_menu_y(y as f32);
            }
            // 批量模式下右键落在未勾选的行：先把它勾上，菜单就作用在整批选中上
            // （原版 oncontextmenu 的 if (!selected.has(t.id)) select(...)）
            let view = app.ui.get_current_view();
            let needs_toggle = {
                let lib = app.lib();
                lib.bulk && !lib.selection.has(id.as_str())
            };
            if needs_toggle {
                app.lib().selection.toggle(id.as_str());
                app.sync_selection_rows(app.library_view(view));
            }
            let order = app.order_for_view(view);
            *app.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((id.to_string(), order));
            // 菜单已统一为 app-window 里的普通组件 + if/实时坐标绑定（同音量弹层）：
            // 直接置显隐即可，x/y 绑定会在 menu-x/menu-y 写入后立即重算，
            // 不再需要 PopupWindow 的 hide→show 重弹。
            app.ui.invoke_hide_song_menu();
            menu.set_menu_open(true);
        });
    }
    {
        // 原版评分磁贴打开的是 openRatingDialog 模态层，不是子菜单。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_open_rating(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let title = app
                .tracks()
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.title.clone())
                .unwrap_or_default();
            let rating = app.db.stats(&id).map(|s| s.rating).unwrap_or(0);
            let menu = app.ui.global::<SongMenuCtl>();
            menu.set_rating_title(title.into());
            menu.set_rating(rating as i32);
            menu.set_rating_open(true);
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_play(move || {
            // 批量多选上右键 →「播放选中的 N 首」，否则播右键那一首所在的列表
            let ids = app.menu_ids();
            if ids.len() > 1 {
                app.play_ids(ids);
                return;
            }
            let Some((id, order)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            if let Some(index) = order.iter().position(|key| *key == id) {
                app.play_from(order, index);
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_play_next(move || {
            // 原版 queueActions(ids)：多选时下一首播放的是整批；完成后给 toast 反馈
            // （S118：「已安排在当前歌曲之后」，有不可播条目时附跳过数）
            let ids = app.menu_ids();
            if !ids.is_empty() {
                let skipped = app.count_unplayable(&ids);
                app.engine.send(EngineCommand::Enqueue { ids, next: true });
                app.notify(&queue_feedback_text("已安排在当前歌曲之后", skipped));
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_enqueue(move || {
            let ids = app.menu_ids();
            if !ids.is_empty() {
                let skipped = app.count_unplayable(&ids);
                app.engine.send(EngineCommand::Enqueue { ids, next: false });
                app.notify(&queue_feedback_text("已加入队列末尾", skipped));
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_toggle_like(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let favorite = !app
                .db
                .stats(&id)
                .map(|stats| stats.favorite)
                .unwrap_or(false);
            app.set_favorite(&id, favorite);
            app.ui
                .global::<SongMenuCtl>()
                .set_liked(app.db.stats(&id).map(|s| s.favorite).unwrap_or(false));
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_copy_path(move || {
            let ctx = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some((id, _)) = ctx {
                match app.tracks().iter().find(|t| t.id == id.as_str()) {
                    Some(track) => {
                        win32::copy(&track.path);
                        // S132：复制要有反馈（详情弹窗/更多菜单/右键共用这一个入口）
                        app.notify("已复制完整路径");
                    }
                    None => app.notify("找不到这首歌的文件路径"),
                }
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_reveal(move || {
            let ctx = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some((id, _)) = ctx {
                if let Some(track) = app.tracks().iter().find(|t| t.id == id.as_str()) {
                    // 原版是 explorer /select 定位文件，但 /select 与带空格路径的
                    // 命令行拼接容易坏，这里退一档只打开所在目录。
                    if let Some(dir) = std::path::Path::new(&track.path).parent() {
                        let _ = std::process::Command::new("explorer").arg(dir).spawn();
                    }
                }
            }
        });
    }
    {
        // 评分：写统计库（0=清除），并回写菜单里的星级。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_set_rating(move |stars| {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let mut stats = app.db.stats(&id).unwrap_or_default();
            stats.rating = stars.clamp(0, 5) as u8;
            if let Err(error) = app.db.upsert_stats(&id, &stats) {
                app.notify(&format!("评分写入失败：{error}"));
                return;
            }
            app.ui.global::<SongMenuCtl>().set_rating(stats.rating as i32);
            app.notify(if stars == 0 { "已清除评分" } else { "已评分" });
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_details(move || app.show_track_details());
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_inspect(move |id| {
            if app.tracks().iter().any(|track| track.id == id.as_str()) {
                *app.menu_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((id.to_string(), vec![id.to_string()]));
                app.show_track_details();
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_open_artist(move |id| {
            if let Some(track) = app.tracks().iter().find(|track| track.id == id.as_str()) {
                // S099：从队列行点歌手名只切换左侧内容到歌手页，不把播放队列收起
                // （原版只换内容区，队列抽屉保持展开）。
                app.open_entity(true, &track.artist);
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_open_album(move |id| {
            if let Some(track) = app.tracks().iter().find(|track| track.id == id.as_str()) {
                app.ui.set_queue_open(false);
                app.open_entity(false, &track.album);
            }
        });
    }
    {
        // 编辑标签：读标签 → 弹层改 → safe_edit 事务写回
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_edit_tags(move || app.open_tag_editor());
    }
    {
        // 剪取片段：选区 + 原生 clip（WAV/MP3/FLAC/AAC）
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_clip_segment(move || app.open_clip_editor());
    }
    {
        // 频谱 / 假无损检测
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_detect_spectrum(move || app.open_spectrum());
    }
    {
        // 分享：当前曲目出一张分享图
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_share_image(move || app.open_share_track());
    }
    {
        // 更换封面：选本地图片 → covers::assign 写入缓存 → 重载曲库。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_complete_cover(move || app.open_cover_editor());
    }
    {
        // 对右键选中的曲目打开独立的歌词下载页（列出候选，点哪条下哪条）。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_download_lyrics(move || {
            app.open_lyrics_download_page();
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_import_lyrics(move || {
            if let Some(track) = app.menu_track() {
                app.import_lyrics_for(track);
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_export_lyrics(move || {
            if let Some(track) = app.menu_track() {
                app.export_lyrics_for(&track);
            }
        });
    }
    {
        // 导出音频诊断（S136）：原版口径 = 用户选目录 → 两个 WAV + JSON 报告。
        // diagnostics::export 离线解码前 10 秒：source-decoded.wav（源解码）
        // + pre-device-48000.wav（输出链处理后的前段）+ report.json + spectrum-analysis.json，
        // 只读源文件、不动 DSP 设置；TXT 摘要保留在同一目录。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_export_diagnostics(move || {
            let Some(track) = app.menu_track() else { return };
            let device = app
                .engine
                .state
                .lock()
                .map(|s| s.output_device.clone())
                .unwrap_or_default();
            // TXT 摘要（保留原文本口径）
            let state = app
                .engine
                .state
                .lock()
                .map(|s| s.clone())
                .unwrap_or_default();
            let text = format!(
                "SONORA 音频诊断\n标题: {}\n歌手: {}\n专辑: {}\n路径: {}\n格式: {} · {}kbps · {}Hz · {}声道 · {}bit\n时长: {}ms · 文件大小: {}\n\n输出模式: {}{}\n实际采样率: {}Hz{}\n卷积校正: {}\n",
                track.title,
                track.artist,
                track.album,
                track.path,
                track.format,
                track.bitrate_kbps.unwrap_or(0),
                track.sample_rate,
                track.channels,
                track.bit_depth.unwrap_or(0),
                track.duration_ms,
                track.file_size,
                if state.output_device.is_some() { "独占/共享" } else { "共享" },
                if state.bit_perfect { "（Bit-Perfect）" } else { "" },
                state.output_rate,
                if state.output_rate > 0 && state.output_rate != track.sample_rate {
                    format!("（源 {}Hz）", track.sample_rate)
                } else {
                    String::new()
                },
                state
                    .fir
                    .as_ref()
                    .map(|f| format!("{} · {}抽头 · 延迟{:.1}ms", f.name, f.taps, f.latency_ms))
                    .unwrap_or_else(|| "未启用".into()),
            );
            // App 不是 Send（带 Slint UI 句柄）：线程只捕获 db 与 toast 队列（同 relocate_popup_run）。
            // 目录选择也放后台线程：rfd 的模态选择框在 UI 线程上打开会占住 Slint 事件循环，
            // 全屏时对话框若被主窗挡住，整个窗口会表现为点不动，直到取消对话框才恢复。
            let db = app.db.clone();
            let toasts = app.toasts.clone();
            std::thread::spawn(move || {
                let push = |kind: &'static str, text: String| {
                    toasts
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(kind, &text);
                };
                let dir = dialog_dirs::dialog(&db, dialog_dirs::AUDIO_DIAGNOSTICS)
                    .set_title("导出音频诊断（两个 WAV + JSON + TXT）")
                    .pick_folder();
                let Some(dir) = dir else { return };
                dialog_dirs::remember_dir(&db, dialog_dirs::AUDIO_DIAGNOSTICS, &dir);
                // 每次导出落到独立子目录，避免 create_new 语义撞上上一次的结果
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let out_dir = dir.join(format!(
                    "diag-{}-{}",
                    safe_file_name(&track.title),
                    stamp
                ));
                match sonora_core::audio::diagnostics::export(
                    Path::new(&track.path),
                    &out_dir,
                    device.as_deref(),
                ) {
                    Ok(report) => {
                        let _ = std::fs::write(out_dir.join("diagnostic.txt"), &text);
                        let _ = report;
                        push("info", format!("音频诊断已导出：{}", out_dir.display()));
                    }
                    Err(error) => {
                        push("error", format!("诊断导出失败：{error}"));
                    }
                }
            });
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_relocate(move || app.relocate_menu_track());
    }
    {
        // 绑定 / 播放 MV：已绑定可用 → 直接播放该 MV；否则弹「为这首歌绑定 MV」
        // 视频索引选择器（S134：不再误走视频→歌曲的反向选择器）。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_bind_mv(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            app.open_mv_for_track(id);
        });
    }
    {
        // 已绑定歌曲：播放其 MV（失效/未绑定给明确错误，不静默）。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_play_mv(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            if app.play_bound_mv(&id) {
                return;
            }
            let message = if app.bound_video_for_track(&id).is_some() {
                "播放失败：绑定的 MV 文件已失效，请重新扫描或更换 MV"
            } else {
                "播放失败：这首歌还没有绑定 MV"
            };
            *app.mv_status.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.into());
        });
    }
    {
        // 已绑定歌曲：直接打开「更换 MV」选择器（不再点一下就直接播放）。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_change_mv(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            app.open_mv_chooser(&id);
        });
    }
    {
        // 已绑定歌曲：解除绑定（保留视频文件、视频索引与观看记录）。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_unbind_mv(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let _ = app.unbind_mv(&id);
        });
    }
    {
        // 从音乐库移除（批量多选一并移除）。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_remove_library(move || {
            let ids = app.menu_ids();
            app.remove_tracks(&ids);
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_move_up(move || app.move_menu_track(-1));
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_move_down(move || app.move_menu_track(1));
    }
    {
        // 用作歌单封面：把当前曲目的封面记到歌单 cover_track_id。
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_use_as_cover(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let Some(pl_id) = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            app.set_playlist_cover_from_track(&pl_id, &id);
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_remove_from_playlist(move || {
            let Some((id, _)) = app
                .menu_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let Some(pl_id) = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            app.remove_from_playlist(&pl_id, &[id]);
        });
    }

    // ---------- 歌单管理：新建 / 右键菜单 / 三个弹层 ----------
    // 弹层的显示走 .slint 里的 show-prompt/show-confirm/show-playlist-pick 回调；
    // 三个 PopupWindow 的内容在 dialog-popups.slint（LineEdit 不能内联进 AppWindow）。
    {
        let app = app.clone();
        ui.on_new_playlist(move || {
            *app
                .prompt_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = PromptKind::NewPlaylist;
            app.ui.set_prompt_title("新建歌单".into());
            app.ui.set_prompt_label("歌单名称".into());
            app.ui.set_prompt_placeholder("例如：深夜循环".into());
            app.ui.set_prompt_value("".into());
            app.ui.set_prompt_error("".into());
            app.ui.invoke_show_prompt();
        });
    }

    // 歌单右键（侧栏歌单行 / 歌单详情页 Hero 封面）：先按光标定位、记住上下文，
    // 再打开页内浮层菜单。入口统一走 AppWindow 的 playlist-menu(id) 回调。
    {
        let app = app.clone();
        ui.on_playlist_menu(move |id| {
            let menu = app.ui.global::<PlaylistMenuCtl>();
            let Some(playlist) = app.db.playlist(id.as_str()).ok().flatten() else {
                return;
            };
            menu.set_smart(playlist.is_smart);
            if let Some((x, y)) = app.cursor_menu_pos(190.0, 192.0) {
                menu.set_menu_x(x);
                menu.set_menu_y(y);
            }
            *app.pl_ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
            menu.set_menu_open(true);
        });
    }
    {
        // 歌单右键「更换歌单封面…」：打开封面编辑二级弹层（右键的歌单 id 在 pl_ctx）
        let app = app.clone();
        ui.global::<PlaylistMenuCtl>().on_change_cover(move || {
            let id = app
                .pl_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(id) = id {
                app.open_playlist_cover_editor(&id);
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<PlaylistMenuCtl>().on_rename(move || {
            let Some(id) = app
                .pl_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let name = app.playlist_name(&id);
            *app
                .prompt_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = PromptKind::Rename(id);
            app.ui.set_prompt_title("重命名歌单".into());
            app.ui.set_prompt_label("新名称".into());
            app.ui.set_prompt_placeholder("".into());
            app.ui.set_prompt_value(name.into());
            app.ui.set_prompt_error("".into());
            app.ui.invoke_show_prompt();
        });
    }
    {
        let app = app.clone();
        ui.global::<PlaylistMenuCtl>().on_export_file(move || {
            let id = app
                .pl_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(id) = id {
                app.export_playlist(&id);
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<PlaylistMenuCtl>().on_refresh_smart(move || {
            let id = app
                .pl_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(id) = id {
                app.refresh_smart_playlist(&id);
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<PlaylistMenuCtl>().on_clear(move || {
            let Some(id) = app
                .pl_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let name = app.playlist_name(&id);
            *app
                .confirm_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(ConfirmKind::Clear(id));
            app.ui.set_confirm_title("清空歌单".into());
            app.ui.set_confirm_message(
                format!("确定清空「{name}」吗？曲目会移出列表，音乐文件保留。").into(),
            );
            app.ui.set_confirm_accept_label("清空".into());
            app.ui.invoke_show_confirm();
        });
    }
    {
        let app = app.clone();
        ui.global::<PlaylistMenuCtl>().on_remove(move || {
            let Some(id) = app
                .pl_ctx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            let name = app.playlist_name(&id);
            *app
                .confirm_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(ConfirmKind::Delete(id));
            app.ui.set_confirm_title("删除歌单".into());
            app.ui.set_confirm_message(
                format!("确定删除「{name}」吗？歌单本身会被移除，音乐文件保留。").into(),
            );
            app.ui.set_confirm_accept_label("删除".into());
            app.ui.invoke_show_confirm();
        });
    }

    // 输入弹层提交：按 prompt_kind 分派（新建 / 重命名 / 新建并加入）
    {
        let app = app.clone();
        ui.on_prompt_submit(move || {
            let name = app.ui.get_prompt_value().trim().to_string();
            let kind = {
                let mut guard = app.prompt_kind.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::replace(&mut *guard, PromptKind::NewPlaylist)
            };
            let is_eq = matches!(kind, PromptKind::EqPreset);
            let device_type = app.ui.get_prompt_kind_index();
            if name.is_empty() {
                app.ui.set_prompt_error(if is_eq { "请输入预设名称".into() } else { "请输入歌单名称".into() });
                *app.prompt_kind.lock().unwrap_or_else(|e| e.into_inner()) = kind;
                return;
            }
            app.ui.invoke_prompt_close();
            app.ui.set_prompt_kind_options(ModelRc::new(VecModel::from(Vec::<slint::SharedString>::new())));
            match kind {
                PromptKind::NewPlaylist => {
                    if let Some(id) = app.create_playlist(&name) {
                        app.open_playlist(&id);
                    }
                }
                PromptKind::Rename(id) => {
                    app.rename_playlist(&id, &name);
                }
                PromptKind::EditArtistBio(artist) => {
                    if app
                        .db
                        .set_artist_meta(&format!("bio:{}", artist.to_lowercase()), &name)
                        .is_ok()
                    {
                        app.ui.set_collection_artist_bio(name.clone().into());
                        app.notify("简介已保存");
                    } else {
                        app.notify_err("简介写入失败");
                    }
                }
                PromptKind::NewPlaylistAndAdd => {
                    let ids = app
                        .pick_ids
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Some(id) = app.create_playlist(&name) {
                        if !ids.is_empty() {
                            app.add_ids_to_playlist(&id, &ids);
                        }
                        app.open_playlist(&id);
                    }
                }
                PromptKind::EqPreset => app.eq_save_preset_commit(&name, device_type),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_prompt_cancel(move || {
            app.ui.invoke_prompt_close();
            app.ui.set_prompt_kind_options(ModelRc::new(VecModel::from(Vec::<slint::SharedString>::new())));
        });
    }
    {
        let app = app.clone();
        ui.on_confirm_accept(move || {
            let kind = app
                .confirm_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            app.ui.invoke_confirm_close();
            match kind {
                Some(ConfirmKind::Clear(id)) => app.clear_playlist(&id),
                Some(ConfirmKind::Delete(id)) => app.delete_playlist(&id),
                Some(ConfirmKind::RemoveTracks(ids)) => app.remove_tracks(&ids),
                Some(ConfirmKind::MvBind(track_id, video_id)) => {
                    let _ = app.mv_bind_commit(&track_id, &video_id);
                }
                None => {}
            }
        });
    }
    {
        let app = app.clone();
        ui.on_confirm_cancel(move || {
            app.ui.invoke_confirm_close();
        });
    }

    // 歌曲右键菜单「添加到歌单」：关闭菜单后弹出歌单选择器（点击即加入）。
    // 批量模式下右键落在已勾选的多选上时，加进去的是整批选中曲目（原版 playlistSubmenu(ids)）。
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_add_to_playlist(move || {
            let ids = app.menu_ids();
            app.pick_playlist_for(ids);
        });
    }
    {
        let app = app.clone();
        ui.global::<SongMenuCtl>().on_choose_playlist(move |playlist_id| {
            let ids = app.menu_ids();
            if !ids.is_empty() {
                app.add_ids_to_playlist(playlist_id.as_str(), &ids);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_pick_choose(move |playlist_id| {
            app.ui.invoke_pick_close_pop();
            let ids = app
                .pick_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !ids.is_empty() {
                app.add_ids_to_playlist(playlist_id.as_str(), &ids);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_pick_create(move || {
            // 关闭选择器，转去输入名称；pick_ids 保留，提交成单后再落库
            app.ui.invoke_pick_close_pop();
            *app
                .prompt_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = PromptKind::NewPlaylistAndAdd;
            app.ui.set_prompt_title("新建歌单".into());
            app.ui.set_prompt_label("歌单名称".into());
            app.ui.set_prompt_placeholder("例如：深夜循环".into());
            app.ui.set_prompt_value("".into());
            app.ui.set_prompt_error("".into());
            app.ui.invoke_show_prompt();
        });
    }
    {
        let app = app.clone();
        ui.on_pick_close(move || {
            app.ui.invoke_pick_close_pop();
        });
    }
    // 歌单详情页的「导出」按钮
    {
        let app = app.clone();
        ui.on_export_current_playlist(move || {
            let id = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(id) = id {
                app.export_playlist(&id);
            }
        });
    }
    // 歌单详情页的「编辑歌单」（原版 playlist-edit-square → editPlaylist）：
    // 720px 模态卡片，可编辑 名称 / 简介 / 标签（侧栏右键的「重命名歌单」仍是单行 prompt）
    {
        let app = app.clone();
        ui.on_edit_current_playlist(move || {
            let Some(id) = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                app.flash("先打开一个歌单");
                return;
            };
            let Some(playlist) = app.db.resolved_playlist(&id).ok().flatten() else {
                app.flash("歌单不存在");
                return;
            };
            app.ui.set_playlist_edit_name(playlist.name.into());
            app.ui
                .set_playlist_edit_desc(playlist.description.into());
            app.ui
                .set_playlist_edit_tags(playlist.tags.join("，").into());
            app.ui.set_playlist_edit_error("".into());
            app.ui.invoke_show_playlist_edit();
        });
    }
    {
        // 保存：校验规则对齐原版 edit_playlist 命令（名称必填 ≤100 字、简介 ≤2000 字、
        // 标签最多 10 个各 ≤30 字，按中英文逗号分隔、去空去重）
        let app = app.clone();
        ui.on_playlist_edit_submit(move || {
            let name = app.ui.get_playlist_edit_name().trim().to_string();
            let description = app.ui.get_playlist_edit_desc().to_string();
            let tags_raw = app.ui.get_playlist_edit_tags().to_string();
            if name.is_empty() {
                app.ui.set_playlist_edit_error("请输入歌单名称".into());
                return;
            }
            let mut seen = std::collections::HashSet::new();
            let tags: Vec<String> = tags_raw
                .split(['，', ','])
                .map(|part| part.trim().to_string())
                .filter(|tag| !tag.is_empty() && seen.insert(tag.clone()))
                .collect();
            if name.chars().count() > 100
                || description.chars().count() > 2000
                || tags.len() > 10
                || tags.iter().any(|tag| tag.chars().count() > 30)
            {
                app.ui.set_playlist_edit_error(
                    "名称最多 100 字，简介最多 2000 字，标签最多 10 个且各不超过 30 字".into(),
                );
                return;
            }
            let Some(id) = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                app.ui.set_playlist_edit_error("歌单不存在".into());
                return;
            };
            let Some(mut playlist) = app.db.playlist(&id).ok().flatten() else {
                app.ui.set_playlist_edit_error("歌单不存在".into());
                return;
            };
            playlist.name = name;
            playlist.description = description.trim().to_string();
            playlist.tags = tags;
            match app.db.upsert_playlist(&playlist) {
                Ok(()) => {
                    app.load_playlists();
                    app.open_playlist(&id);
                    app.ui.set_playlist_edit_open(false);
                    app.ui.set_playlist_edit_error("".into());
                    app.notify("歌单已保存");
                }
                Err(error) => app
                    .ui
                    .set_playlist_edit_error(format!("保存失败：{error}").into()),
            }
        });
    }
    {
        let app = app.clone();
        ui.on_playlist_edit_cancel(move || {
            app.ui.set_playlist_edit_open(false);
            app.ui.set_playlist_edit_error("".into());
        });
    }
    // 歌单详情：添加歌曲（选歌器）+ 歌单内搜索 + 移除
    {
        let app = app.clone();
        ui.on_add_songs_to_playlist(move || {
            let id = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(id) = id {
                app.open_track_picker(PickTarget::AddToPlaylist(id));
            }
        });
    }
    {
        // 歌单内搜索：记录搜索词后按当前排序重算可见行（不动内核歌单本身）。
        let app = app.clone();
        ui.on_collection_search(move |query| {
            *app
                .playlist_query
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = query.to_string();
            app.refresh_playlist_view();
        });
    }
    {
        // 歌单歌曲排序下拉：歌单顺序 / 歌名 / 歌手 / 专辑 / 时长
        let app = app.clone();
        ui.on_collection_sort(move |index| {
            app.playlist_sort
                .store(index, std::sync::atomic::Ordering::Relaxed);
            app.refresh_playlist_view();
        });
    }
    {
        let app = app.clone();
        ui.on_collection_remove(move |track_id| {
            let Some(pl_id) = app
                .current_playlist
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            else {
                return;
            };
            app.remove_from_playlist(&pl_id, &[track_id.to_string()]);
        });
    }
    // ── 歌手页签 / 简介 / 作品集 / 专辑封面画廊 ──────────────────────
    {
        let app = app.clone();
        ui.on_collection_pick_tab(move |tab| {
            app.ui.set_collection_artist_tab(tab);
        });
    }
    {
        // 编辑歌手简介：弹输入框 → 写 artist_meta
        let app = app.clone();
        ui.on_collection_edit_bio(move || {
            let name = app.ui.get_collection_title().to_string();
            if name.trim().is_empty() {
                return;
            }
            let current = app
                .db
                .get_artist_meta(&format!("bio:{}", name.to_lowercase()))
                .ok()
                .flatten()
                .unwrap_or_default();
            *app
                .prompt_kind
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = PromptKind::EditArtistBio(name.clone());
            app.ui.set_prompt_title("编辑歌手简介".into());
            app.ui.set_prompt_label(name.clone().into());
            app.ui.set_prompt_placeholder("写一段这位歌手的介绍".into());
            app.ui.set_prompt_value(current.into());
            app.ui.set_prompt_error("".into());
            app.ui.set_prompt_open(true);
        });
    }
    {
        // 在线获取简介（插件 artist_info）
        let app = app.clone();
        ui.on_collection_fetch_bio(move || {
            let name = app.ui.get_collection_title().to_string();
            if name.trim().is_empty() {
                return;
            }
            app.notify("正在向插件请求歌手简介…");
            let plugins = sonora_core::plugins::enabled_with_capability("artist_info");
            let mut last = String::new();
            for plugin in &plugins {
                match plugin.call::<serde_json::Value>(
                    "artist_info",
                    serde_json::json!({ "name": name }),
                ) {
                    Ok(data) => {
                        let bio = data
                            .get("bio")
                            .or_else(|| data.get("summary"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if bio.is_empty() {
                            last = format!("{}：没有返回简介", plugin.name);
                            continue;
                        }
                        if app
                            .db
                            .set_artist_meta(&format!("bio:{}", name.to_lowercase()), &bio)
                            .is_ok()
                        {
                            app.ui.set_collection_artist_bio(bio.into());
                            app.notify(&format!("简介已从 {} 获取", plugin.name));
                            return;
                        }
                        last = "写入失败".into();
                    }
                    Err(error) => last = format!("{}：{error}", plugin.name),
                }
            }
            if !last.is_empty() {
                app.notify_err(&last);
            }
        });
    }
    {
        // 作品集点专辑卡：跳到该专辑详情
        let app = app.clone();
        ui.on_collection_open_album(move |album_name| {
            let Some(album) = Some(album_name.to_string()) else { return };
            let name = album.strip_prefix("artist-album:").unwrap_or(&album).to_string();
            let target = app.collections
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|(_, (title, _, _, _, _))| title.eq_ignore_ascii_case(&name))
                .map(|(id, _)| id.clone());
            if let Some(id) = target {
                app.open_collection(&id);
            } else {
                app.notify("没有找到这张专辑");
            }
        });
    }
    {
        // 专辑页 / 歌手页点歌手名链接：打开对应歌手详情（原版 entity-link[data-artist]）
        let app = app.clone();
        ui.on_collection_open_artist(move |name| {
            app.ui.set_listening(false);
            app.open_entity(true, &name);
        });
    }
    {
        // 封面画廊切换：换主封面
        let app = app.clone();
        ui.on_collection_pick_gallery(move |index| {
            let gallery = app.ui.get_collection_gallery();
            let Some(item) = gallery.iter().find(|row| row.index == index) else {
                return;
            };
            app.ui.set_collection_cover(item.source.clone());
            app.ui.set_collection_gallery_index(index);
            let mut rows: Vec<GalleryCover> = gallery
                .iter()
                .map(|row| GalleryCover {
                    index: row.index,
                    source: row.source.clone(),
                    active: row.index == index,
                })
                .collect();
            rows.sort_by_key(|r| r.index);
            app.ui
                .set_collection_gallery(ModelRc::new(VecModel::from(rows)));
        });
    }
    // ── 失效检查与修复页（view 11） ─────────────────────────────────
    {
        // 曲库导入面板的「失效检查与修复」入口：切到 view 11 并先跑一次检查。
        let app = app.clone();
        ui.on_open_repair(move || {
            app.ui.set_current_view(11);
            app.repair_recheck();
        });
    }
    {
        let app = app.clone();
        ui.on_repair_back(move || {
            app.ui.set_current_view(0);
        });
    }
    {
        let app = app.clone();
        ui.on_repair_recheck(move || app.repair_recheck());
    }
    {
        // 选择文件夹并批量修复：后台 repair::repair。
        let app = app.clone();
        ui.on_repair_pick_folder(move || {
            let dir = {
                let dialog = dialog_dirs::dialog(&app.db, dialog_dirs::MUSIC_FOLDER)
                    .set_title("选择要重新扫描的文件夹");
                dialog.pick_folder()
            };
            if let Some(dir) = dir {
                app.repair_run(dir);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_repair_toggle_row(move |id| app.repair_toggle_row(&id));
    }
    {
        let app = app.clone();
        ui.on_repair_select_all(move || app.repair_select_all());
    }
    {
        let app = app.clone();
        ui.on_repair_relocate_one(move |id| app.repair_relocate_one(&id));
    }
    // 整理（tidy）：先出报告（dry-run），确认后 execute 把败者文件移入回收站。
    {
        let app = app.clone();
        ui.on_repair_tidy_scan(move || app.tidy_run(false));
    }
    {
        let app = app.clone();
        ui.on_repair_tidy_execute(move || app.tidy_run(true));
    }
    {
        let app = app.clone();
        ui.on_repair_tidy_cancel(move || {
            app.tidy_cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            app.notify("已请求取消整理");
        });
    }

    // 导入：文件夹 / 文件。选择在后台线程做，进度写回 scan_state 由 tick 呈现。
    let spawn_scan = {
        let db = db.clone();
        let covers = dir.join("covers");
        let scan_state = app.scan_state.clone();
        let reload = app.reload_flag.clone();
        let quality_merge = settings.auto_quality_merge;
        Arc::new(move |pick_files: bool| {
            let db = db.clone();
            let covers = covers.clone();
            let scan_state = scan_state.clone();
            let reload = reload.clone();
            std::thread::spawn(move || {
                let mut dialog = dialog_dirs::dialog(&db, dialog_dirs::MUSIC_FOLDER)
                    .set_title("导入音乐");
                let picked = if pick_files {
                    dialog = dialog_dirs::dialog(&db, dialog_dirs::MUSIC_FILES)
                        .set_title("添加音乐文件");
                    dialog.pick_files()
                } else {
                    dialog.pick_folder().map(|dir| vec![dir])
                };
                let Some(paths) = picked else {
                    return;
                };
                for path in &paths {
                    dialog_dirs::remember(&db, dialog_dirs::MUSIC_FOLDER, path);
                }
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let options = library::ScanOptions {
                    quality_merge,
                    owned_dir: None,
                };
                let on_progress = |done: usize, total: usize, name: &str| {
                    if let Ok(mut slot) = scan_state.lock() {
                        *slot = Some((done, total, name.to_string()));
                    }
                };
                let result = if pick_files {
                    library::scan_files(&db, &paths, &covers, options, &on_progress, &cancel)
                } else {
                    library::scan_folder(&db, &paths[0], &covers, options, &on_progress, &cancel)
                };
                if let Ok(mut slot) = scan_state.lock() {
                    *slot = None;
                }
                match result {
                    Ok(report) => eprintln!(
                        "导入完成：新增 {} 更新 {} 失败 {}",
                        report.added, report.updated, report.failed
                    ),
                    Err(error) => eprintln!("导入失败：{error}"),
                }
                reload.store(true, std::sync::atomic::Ordering::Relaxed);
            });
        })
    };
    {
        let spawn_scan = spawn_scan.clone();
        ui.on_import_music(move || spawn_scan(false));
    }
    {
        let spawn_scan = spawn_scan.clone();
        ui.on_import_files(move || spawn_scan(true));
    }
    {
        // 设置 → 音乐库 → 添加文件夹：与侧栏导入同一个扫描流程。
        let spawn_scan = spawn_scan.clone();
        ui.on_add_folder(move || spawn_scan(false));
    }

    // ── 新手引导 / 版本更新说明 ────────────────────────────────────────
    {
        // 引导里的「选择音乐文件夹」= 打开真实导入对话框（与「添加文件夹」同一条路）
        let spawn_scan = spawn_scan.clone();
        ui.on_onboarding_pick_folder(move || {
            spawn_scan(false);
        });
    }
    {
        let app = app.clone();
        ui.on_onboarding_skip(move || {
            app.ui.set_onboarding_open(false);
            app.persist(&[("onboarding_done", serde_json::json!(true))]);
        });
    }
    {
        let app = app.clone();
        ui.on_whatsnew_pick(move |index| app.ui.set_whatsnew_active(index));
    }
    // ── 格式与帮助页：FAQ 搜索 / 重看引导 / 本版更新 / 第三方声明 ────
    {
        let app = app.clone();
        ui.on_show_whats_new(move || {
            push_whats_new(&app);
            app.ui.set_whatsnew_open(true);
        });
    }
    {
        let app = app.clone();
        ui.on_replay_onboarding(move || {
            push_onboarding_points(&app);
            app.ui.set_onboarding_open(true);
        });
    }
    {
        // S224：格式能力搜索过滤（Rust 重建模型）
        let ui_weak = ui.as_weak();
        ui.on_format_query_changed(move |q| {
            if let Some(ui) = ui_weak.upgrade() {
                push_format_items(&ui, &q);
            }
        });
    }
    {
        // S225 兜底：编译期嵌入的第三方许可全文（app/THIRD-PARTY-NOTICES.md 已在版本库内）。
        // 调试构建 / 非完整包没有这个文件时仍能显示完整内容。
        const EMBED_THIRD_PARTY_NOTICES: &str =
            include_str!("../../app/THIRD-PARTY-NOTICES.md");
        // S225：第三方许可改为应用内弹窗——完整 THIRD-PARTY-NOTICES.md + 组件清单。
        // 调试版 exe 目录里没有这两个文件，之前直接弹「未找到…请使用完整便携包」；
        // 现在多目录查找 + 编译期嵌入的 notices 兜底，任何构建都能看到完整许可。
        let app = app.clone();
        ui.on_show_licenses(move || {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
            // 候选目录：exe 同级（便携包）、exe 上级、进程 cwd。
            let mut dirs: Vec<std::path::PathBuf> = Vec::new();
            if let Some(dir) = exe_dir.clone() {
                if let Some(parent) = dir.parent() {
                    dirs.push(parent.to_path_buf());
                }
                dirs.push(dir);
            }
            if let Ok(cwd) = std::env::current_dir() {
                dirs.push(cwd);
            }
            let read = |rel: &str| {
                dirs.iter()
                    .map(|d| d.join(rel))
                    .find_map(|p| std::fs::read_to_string(p).ok())
            };
            let mut text = read("THIRD-PARTY-NOTICES.md")
                .unwrap_or_else(|| EMBED_THIRD_PARTY_NOTICES.to_string());
            // 组件清单（licenses/DEPENDENCIES.json）：拼成「name@version — license」追加在文末
            if let Some(raw) = read("licenses/DEPENDENCIES.json") {
                if let Ok(list) = serde_json::from_slice::<Vec<serde_json::Value>>(raw.as_bytes()) {
                    let mut lines = String::new();
                    lines.push_str("\n\n─── 组件清单（licenses/DEPENDENCIES.json）───\n");
                    for item in &list {
                        let name = item["name"].as_str().unwrap_or("?");
                        let version = item["version"].as_str().unwrap_or("?");
                        let license = item["license"].as_str().unwrap_or("?");
                        lines.push_str(&format!("{name} {version} — {license}\n"));
                    }
                    text.push_str(&lines);
                }
            }
            app.ui.set_licenses_text(text.into());
            app.ui.set_licenses_open(true);
        });
    }
    {
        let app = app.clone();
        ui.on_licenses_close(move || app.ui.set_licenses_open(false));
    }
    {
        let app = app.clone();
        ui.on_toggle_faq(move |index| {
            let current = app.ui.get_help_opened();
            app.ui
                .set_help_opened(if current == index + 1 { 0 } else { index + 1 });
        });
    }
    {
        let app = app.clone();
        ui.on_whatsnew_close(move || {
            app.ui.set_whatsnew_open(false);
            app.persist(&[(
                "last_seen_version",
                serde_json::json!(env!("CARGO_PKG_VERSION")),
            )]);
        });
    }
    {
        // 设置 → 音乐库 → 移除某监控目录；移完刷新嵌套提示。
        let app = app.clone();
        ui.on_remove_folder(move |path| {
            app.remove_music_folder(&path);
            push_nested_hint(&app);
        });
    }
    {
        // 嵌套提示手动关闭：本轮会话不再提示（下次增删目录会再算一次）。
        let app = app.clone();
        ui.on_dismiss_nested_folders(move || {
            app.ui.set_nested_folders_show(false);
        });
    }
    // ── 拖入导入（原版 window drop）───────────────────────────────────────────
    // 在 HWND 上注册 OLE IDropTarget；悬停显示遮罩，松手按类型分派。
    {
        let db = db.clone();
        let covers_dir = dir.join("covers");
        let quality_merge = settings.auto_quality_merge;
        let scan_state = app.scan_state.clone();
        let reload = app.reload_flag.clone();
        let videos_slot = app.videos.clone();
        let video_covers = app.video_covers.clone();
        let video_res = app.video_res.clone();
        let mv_dirty = app.mv_dirty.clone();
        let status_slot = app.mv_status.clone();
        let data_dir = dir.clone();
        install_window_drop(&ui, move |paths| {
            spawn_drop_import(
                paths,
                db.clone(),
                covers_dir.clone(),
                quality_merge,
                scan_state.clone(),
                reload.clone(),
                videos_slot.clone(),
                video_covers.clone(),
                video_res.clone(),
                mv_dirty.clone(),
                status_slot.clone(),
                data_dir.clone(),
            );
        });
    }
    // ── MV 页 ────────────────────────────────────────────────────────────────
    // 收听排行筛选：周期 / 指标切换后重刷视图 1。
    {
        let app = app.clone();
        ui.on_rank_set_period(move |value| {
            // 原版：周期既改高亮也要写数据源；此前只 set 高亮、rank_order 读的
            // 是下面这个原子变量（从未 store），导致本周/累计切换数据纹丝不动（#3）。
            app.rank_period
                .store(value, std::sync::atomic::Ordering::Relaxed);
            app.ui.set_rank_period(value);
            app.refresh_view(1);
        });
    }
    {
        let app = app.clone();
        ui.on_rank_set_metric(move |value| {
            app.rank_metric
                .store(value, std::sync::atomic::Ordering::Relaxed);
            app.ui.set_rank_metric(value);
            app.refresh_view(1);
        });
    }
    {
        let app = app.clone();
        ui.on_rank_refresh(move || {
            app.refresh_view(1);
            app.notify("已刷新收听排行");
        });
    }
    {
        let app = app.clone();
        ui.on_mv_search(move |text| {
            *app.mv_query.lock().unwrap_or_else(|e| e.into_inner()) =
                text.to_string();
            app.mv_page
                .store(0, std::sync::atomic::Ordering::Relaxed);
            app.refresh_mv();
        });
    }
    {
        let app = app.clone();
        ui.on_mv_refresh(move || {
            app.load_videos();
        });
    }
    // 扫描视频文件夹：递归收集 → 指纹索引（原版 scan_videos 同口径）。
    let scan_video_folder = {
        // 只捕获 Arc 化句柄：AppWindow 非 Sync，App 不能跨线程。
        let db = db.clone();
        let videos_slot = app.videos.clone();
        let covers = app.video_covers.clone();
        let resolutions = app.video_res.clone();
        let dirty = app.mv_dirty.clone();
        let status_slot = app.mv_status.clone();
        let data_dir = dir.clone();
        Arc::new(move |path: std::path::PathBuf| {
            let db = db.clone();
            let videos_slot = videos_slot.clone();
            let covers = covers.clone();
            let resolutions = resolutions.clone();
            let dirty = dirty.clone();
            let status_slot = status_slot.clone();
            let data_dir = data_dir.clone();
            std::thread::spawn(move || {
                let mut stack = vec![path];
                let mut videos: Vec<VideoEntry> = Vec::new();
                let mut errors = 0usize;
                let mut found = 0usize;
                while let Some(dir) = stack.pop() {
                    let entries = match std::fs::read_dir(&dir) {
                        Ok(entries) => entries,
                        Err(_) => {
                            errors += 1;
                            continue;
                        }
                    };
                    for entry in entries.flatten() {
                        let kind = match entry.file_type() {
                            Ok(kind) => kind,
                            Err(_) => continue,
                        };
                        let path = entry.path();
                        if kind.is_dir() {
                            stack.push(path);
                        } else if kind.is_file()
                            && sonora_core::video::is_video(&path)
                        {
                            match library::fingerprint(&path) {
                                Ok(hash) => {
                                    found += 1;
                                    let meta = entry.metadata().ok();
                                    videos.push(VideoEntry {
                                        id: format!("video:{hash}"),
                                        title: path
                                            .file_stem()
                                            .unwrap_or_default()
                                            .to_string_lossy()
                                            .into_owned(),
                                        path: path.to_string_lossy().into_owned(),
                                        file_size: meta.as_ref().map_or(0, |m| m.len()),
                                        modified_ms: meta
                                            .and_then(|m| m.modified().ok())
                                            .and_then(|t| {
                                                t.duration_since(std::time::UNIX_EPOCH).ok()
                                            })
                                            .map(|d| d.as_millis() as u64)
                                            .unwrap_or(0),
                                        indexed_at: sonora_core::util::now_unix(),
                                    });
                                }
                                Err(_) => errors += 1,
                            }
                        }
                    }
                }
                // 确定性去重：同一内容的多个副本只收一个（与原版一致）。
                videos.sort_by(|a, b| a.id.cmp(&b.id).then(a.path.cmp(&b.path)));
                videos.dedup_by(|a, b| a.id == b.id);
                // 重复数必须在去重前统计；数据库写入失败单独计数，不能冒充重复。
                let duplicates = found.saturating_sub(videos.len());
                let mut indexed = 0usize;
                let mut write_failed = 0usize;
                for video in &videos {
                    match db.statistics.index_videos(std::slice::from_ref(video)) {
                        Ok(()) => indexed += 1,
                        Err(_) => write_failed += 1,
                    }
                }
                let failed = errors + write_failed;
                *status_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                    "扫描完成：索引 {indexed} · 跳过重复 {duplicates} · 失败 {failed}"
                ));
                let snapshot: Arc<Vec<VideoStatus>> =
                    Arc::new(db.statistics.videos().unwrap_or_default());
                *videos_slot.write().unwrap_or_else(|e| e.into_inner()) = snapshot.clone();
                spawn_video_meta(snapshot, data_dir, covers, resolutions, dirty);
            });
        })
    };
    {
        let app = app.clone();
        let db = db.clone();
        let scan = scan_video_folder.clone();
        ui.on_mv_scan_folder(move || {
            let dialog = dialog_dirs::dialog(&db, dialog_dirs::VIDEO_FOLDER)
                .set_title("选择视频文件夹");
            let Some(dir) = dialog.pick_folder() else {
                return;
            };
            dialog_dirs::remember(&db, dialog_dirs::VIDEO_FOLDER, &dir);
            *app.mv_status.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("正在扫描视频文件夹…".into());
            app.refresh_mv();
            scan(dir);
        });
    }
    {
        // 添加视频文件：逐个指纹索引（id=video:{sha256}，与播放器同口径）。
        // 后台线程只拿 Arc 化句柄（AppWindow 非 Sync）。
        let db = db.clone();
        let videos_slot = app.videos.clone();
        let covers = app.video_covers.clone();
        let resolutions = app.video_res.clone();
        let dirty = app.mv_dirty.clone();
        let status_slot = app.mv_status.clone();
        let data_dir = dir.clone();
        ui.on_mv_add_files(move || {
            let dialog = dialog_dirs::dialog(&db, dialog_dirs::VIDEO_FILES)
                .set_title("添加视频")
                .add_filter("视频", &["mp4", "m4v", "webm", "mkv", "mov", "avi", "wmv", "flv", "f4v", "ts", "mts", "m2ts", "m2v", "mpeg", "mpg", "vob", "ogv", "3gp", "3g2", "asf", "rm", "rmvb", "divx", "mxf"]);
            let Some(paths) = dialog.pick_files() else {
                return;
            };
            let db = db.clone();
            let videos_slot = videos_slot.clone();
            let covers = covers.clone();
            let resolutions = resolutions.clone();
            let dirty = dirty.clone();
            let status_slot = status_slot.clone();
            let data_dir = data_dir.clone();
            std::thread::spawn(move || {
                let mut indexed = 0usize;
                let mut failed = 0usize;
                for path in &paths {
                    dialog_dirs::remember(&db, dialog_dirs::VIDEO_FILES, path);
                    let hash = match library::fingerprint(path) {
                        Ok(hash) => hash,
                        Err(_) => {
                            // 指纹读取失败明确计入失败数，不再静默跳过。
                            failed += 1;
                            continue;
                        }
                    };
                    let meta = path.metadata().ok();
                    let video = VideoEntry {
                        id: format!("video:{hash}"),
                        title: path
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        path: path.to_string_lossy().into_owned(),
                        file_size: meta.as_ref().map_or(0, |m| m.len()),
                        modified_ms: meta
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0),
                        indexed_at: sonora_core::util::now_unix(),
                    };
                    match db.statistics.index_videos(std::slice::from_ref(&video)) {
                        Ok(()) => indexed += 1,
                        Err(_) => failed += 1,
                    }
                }
                *status_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(if failed == 0 {
                    format!("已添加 {indexed} 个视频")
                } else {
                    format!("已添加 {indexed} 个视频 · 失败 {failed} 个")
                });
                let snapshot: Arc<Vec<VideoStatus>> =
                    Arc::new(db.statistics.videos().unwrap_or_default());
                *videos_slot.write().unwrap_or_else(|e| e.into_inner()) = snapshot.clone();
                spawn_video_meta(snapshot, data_dir, covers, resolutions, dirty);
            });
        });
    }
    {
        // Ctrl+O：临时打开视频（可多选）。只播放、不写视频库与索引（MV 页提示
        // 「临时打开的视频不会加入这里」）；指纹由内核工作线程计算，UI 线程不做
        // 整文件哈希；多选时按顺序排队，当前视频播完自动接下一支。
        let app = app.clone();
        let db = db.clone();
        ui.on_open_video_files(move || {
            let dialog = dialog_dirs::dialog(&db, dialog_dirs::VIDEO_FILES)
                .set_title("打开视频（临时播放，不加入视频库）")
                .add_filter("视频", &["mp4", "m4v", "webm", "mkv", "mov", "avi", "wmv", "flv", "f4v", "ts", "mts", "m2ts", "m2v", "mpeg", "mpg", "vob", "ogv", "3gp", "3g2", "asf", "rm", "rmvb", "divx", "mxf"]);
            let Some(paths) = dialog.pick_files() else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            let paths: Vec<PathBuf> = paths
                .into_iter()
                .filter(|path| sonora_core::video::is_video(path))
                .collect();
            if paths.is_empty() {
                app.notify("请选择有效的视频文件");
                return;
            }
            app.play_temp_videos(paths);
        });
    }
    {
        let app = app.clone();
        ui.on_mv_open(move |id| {            *app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(id.to_string());
            app.mv_play();
        });
    }
    {
        // 最近播放「视频」页签的卡片：与 MV 页同一播放入口（含续播）。
        let app = app.clone();
        ui.on_open_video(move |id| {
            *app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(id.to_string());
            app.mv_play();
        });
    }
    {
        // video.011：内嵌页返回 MV / 切小窗 / 播放控制
        let app = app.clone();
        ui.on_video_back(move || {
            app.video_back();
        });
    }
    {
        let app = app.clone();
        ui.on_video_close(move || {
            app.video_close_video();
        });
    }
    {
        let app = app.clone();
        ui.on_video_small_window(move || {
            app.video_small_window();
        });
    }
    {
        let app = app.clone();
        ui.on_video_toggle(move || {
            app.video_toggle();
        });
    }
    {
        let app = app.clone();
        ui.on_video_seek(move |sec| {
            app.video_seek(sec);
        });
    }
    {
        let app = app.clone();
        ui.on_video_report_surface(move |width, height| {
            app.video_report_surface(width, height);
        });
    }
    {
        // video.010：音轨 / 字幕轨切换与加载外挂字幕
        let app = app.clone();
        ui.on_video_select_audio(move |id| {
            app.video_select_audio(id);
        });
    }
    {
        let app = app.clone();
        ui.on_video_select_subtitle(move |id| {
            app.video_select_subtitle(id);
        });
    }
    {
        let app = app.clone();
        ui.on_video_load_subtitle(move || {
            app.video_load_subtitle();
        });
    }
    {
        // video-transport：音量 / 静音 / 倍速 / 旋转 / 切回歌曲
        let app = app.clone();
        ui.on_video_set_volume(move |value| {
            app.video_set_volume(value);
        });
    }
    {
        let app = app.clone();
        ui.on_video_toggle_mute(move || {
            app.video_toggle_mute();
        });
    }
    {
        let app = app.clone();
        ui.on_video_set_speed(move |value| {
            app.video_set_speed(value);
        });
    }
    {
        let app = app.clone();
        ui.on_video_rotate(move || {
            app.video_rotate();
        });
    }
    {
        // S016：字幕 / 画面弹层偏好与动作
        let app = app.clone();
        ui.on_video_toggle_subtitles(move || {
            app.video_toggle_subtitles();
        });
    }
    {
        let app = app.clone();
        ui.on_video_associate_subtitle(move || {
            app.video_associate_subtitle();
        });
    }
    {
        let app = app.clone();
        ui.on_video_set_subtitle_size(move |value| {
            app.video_set_subtitle_size(value);
        });
    }
    {
        let app = app.clone();
        ui.on_video_cycle_subtitle_color(move || {
            app.video_cycle_subtitle_color();
        });
    }
    {
        let app = app.clone();
        ui.on_video_set_fit(move |value| {
            app.video_set_fit(value.as_str());
        });
    }
    {
        let app = app.clone();
        ui.on_video_set_cover(move || {
            app.video_set_cover();
        });
    }
    {
        let app = app.clone();
        ui.on_video_reset_cover(move || {
            app.video_reset_cover();
        });
    }
    {
        let app = app.clone();
        ui.on_video_to_audio(move || {
            app.video_to_audio();
        });
    }
    {
        // 应用内小窗：返回视频页 / 关闭并回 MV 列表
        let app = app.clone();
        ui.on_video_mini_restore(move || {
            app.video_mini_restore();
        });
    }
    {
        let app = app.clone();
        ui.on_video_mini_close(move || {
            app.video_mini_close();
        });
    }
    {
        // 卡片菜单：定位到光标处并记住目标视频（失效视频禁用播放/绑定）。
        let app = app.clone();
        ui.global::<MvMenuCtl>().on_open(move |id| {
            let menu = app.ui.global::<MvMenuCtl>();
            let window = app.ui.window();
            let scale = window.scale_factor();
            let origin = window.position();
            let size = window.size();
            if let Some((cx, cy)) = win32::cursor_pos() {
                let scale64 = scale as f64;
                let mut x = ((cx - origin.x) as f64) / scale64;
                let mut y = ((cy - origin.y) as f64) / scale64;
                // 菜单约 200x190，贴边收进来
                x = x.clamp(8.0, ((size.width as f64) / scale64 - 208.0).max(8.0));
                y = y.clamp(8.0, ((size.height as f64) / scale64 - 214.0).max(8.0));
                menu.set_menu_x(x as f32);
                menu.set_menu_y(y as f32);
            }
            let available = app
                .videos
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .find(|video| video.video.id == id.as_str())
                .map(|video| video.available)
                .unwrap_or(false);
            menu.set_available(available);
            *app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(id.to_string());
            app.ui.invoke_show_mv_menu();
        });
    }
    {
        let app = app.clone();
        ui.global::<MvMenuCtl>().on_play(move || {
            app.mv_play();
        });
    }
    {
        let app = app.clone();
        ui.global::<MvMenuCtl>().on_bind(move || {
            let id = app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(id) = id {
                app.open_bind_picker(&id);
            }
        });
    }
    {
        // 管理绑定歌曲：列出该 MV 当前绑定的歌曲，可逐首解除绑定。
        let app = app.clone();
        ui.global::<MvMenuCtl>().on_manage(move || {
            let id = app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if id.is_some() {
                app.refresh_mv_manage();
                app.ui.invoke_show_mv_manage();
            }
        });
    }
    {
        let app = app.clone();
        ui.global::<MvMenuCtl>().on_details(move || {
            let id = app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(id) = id {
                app.show_mv_details(&id);
            }
        });
    }
    {
        // 移除：仅删索引不删文件（与原版一致）；随后刷新列表。
        let app = app.clone();
        ui.global::<MvMenuCtl>().on_remove(move || {
            let id = app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(id) = id {
                if app.db.statistics.forget_video(&id).is_ok() {
                    *app.mv_status.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some("已从 MV 列表移除".into());
                    app.load_videos();
                }
            }
        });
    }
    {
        let app = app.clone();
        ui.on_mv_prev_page(move || {
            let page = app
                .mv_page
                .load(std::sync::atomic::Ordering::Relaxed);
            if page > 0 {
                app.mv_page
                    .store(page - 1, std::sync::atomic::Ordering::Relaxed);
                app.refresh_mv();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_mv_next_page(move || {
            let page = app
                .mv_page
                .load(std::sync::atomic::Ordering::Relaxed);
            app.mv_page
                .store(page + 1, std::sync::atomic::Ordering::Relaxed);
            app.refresh_mv();
        });
    }
    {
        let app = app.clone();
        ui.on_mv_bind_query(move |text| {
            *app.mv_bind_query.lock().unwrap_or_else(|e| e.into_inner()) =
                text.to_string();
            app.refresh_bind_rows();
        });
    }
    {
        // 点击候选行即绑定（原版 track-pick 同语义）。若该曲目已绑到别的 MV，
        // 先弹「替换 MV 绑定」二次确认（mv.017），再落到 bind。
        let app = app.clone();
        ui.on_mv_bind_pick(move |track_id| {
            let video = app.mv_ctx.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(video) = video else { return };
            let track_id_s = track_id.to_string();
            // 与歌曲→MV 同一套绑定请求：目标视频失效直接报错；曲目已绑其他 MV
            // 先弹「替换 MV 绑定」确认，确认后才落库并关闭选择器。
            app.request_mv_bind(&track_id_s, &video);
        });
    }
    {
        // 绑定选择器排序循环：默认 → 歌名 → 歌手 → 专辑 → 时长 → 默认。
        let app = app.clone();
        ui.on_mv_bind_cycle_sort(move || {
            let cur = app
                .mv_bind_sort
                .load(std::sync::atomic::Ordering::Relaxed);
            let next = (cur + 1) % 5;
            app.mv_bind_sort
                .store(next, std::sync::atomic::Ordering::Relaxed);
            app.refresh_bind_rows();
        });
    }
    {
        let app = app.clone();
        ui.on_mv_bind_close(move || {
            app.ui.set_mv_bind_open(false);
        });
    }
    {
        // 歌曲 → MV 选择器：选中视频即走统一绑定请求（已绑其他 MV 先确认替换，
        // 失败保持弹层并报错，成功由 mv_bind_commit 关闭弹层并提示）。
        let app = app.clone();
        ui.on_mv_choose_pick(move |video_id: slint::SharedString| {
            let track_id = app
                .mv_choose_track
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(track_id) = track_id {
                app.request_mv_bind(&track_id, video_id.as_str());
            }
        });
    }
    {
        let app = app.clone();
        ui.on_mv_choose_close(move || {
            app.ui.set_mv_choose_open(false);
            app.ui.invoke_mv_choose_close();
        });
    }
    {
        // 管理绑定歌曲弹层：逐首解绑后留在弹层里刷新列表（视频/索引/观看记录保留）。
        let app = app.clone();
        ui.on_mv_manage_unbind(move |id| {
            let _ = app.unbind_mv(id.as_str());
            app.refresh_mv_manage();
        });
    }
    {
        let app = app.clone();
        ui.on_mv_manage_close(move || {
            app.ui.invoke_mv_manage_close();
        });
    }
    {
        let app = app.clone();
        ui.on_mv_details_close(move || {
            let _ = app;
        });
    }
    {
        let app = app.clone();
        ui.on_navigate(move |view| {
            app.navigate_view(view);
        });
    }
    {
        let app = app.clone();
        // 专辑 / 歌手详情页返回（S053/S054）：按历史回来源页或上一个详情页。
        ui.on_collection_back(move || {
            app.collection_back();
        });
    }
    {
        let app = app.clone();
        ui.on_list_activate(move |id| {
            let view = app.ui.get_current_view();
            let order = app.order_for_view(view);
            if let Some(index) = order.iter().position(|key| key == id.as_str()) {
                app.play_from(order, index);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_list_play_all(move |view| {
            app.play_all(view);
        });
    }
    {
        let app = app.clone();
        ui.on_cycle_mode(move || {
            let current = app
                .engine
                .state
                .lock()
                .map(|s| s.mode.clone())
                .unwrap_or_else(|_| "sequential".into());
            let index = MODES
                .iter()
                .position(|(key, _, _)| *key == current)
                .unwrap_or(0);
            let (next, icon, label) = MODES[(index + 1) % MODES.len()];
            app.engine.send(EngineCommand::SetMode(next.into()));
            app.ui.set_mode_glyph(icon.into());
            app.ui.set_mode_text(label.into());
            app.ui.set_queue_mode_text(label.into());
            app.persist(&[("mode", serde_json::json!(next))]);
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_queue(move || {
            let open = !app.ui.get_queue_open();
            app.ui.set_queue_open(open);
            if open {
                app.refresh_queue_rows();
            }
        });
    }
    {
        let app = app.clone();
        ui.on_queue_jump(move |pos| {
            if pos >= 0 {
                app.engine.send(EngineCommand::QueueJump(pos as usize));
            }
        });
    }
    {
        let app = app.clone();
        ui.on_queue_remove(move |pos| {
            if pos >= 0 {
                app.engine.send(EngineCommand::QueueRemove(pos as usize));
            }
        });
    }
    {
        let app = app.clone();
        ui.on_queue_clear(move || {
            app.engine.send(EngineCommand::QueueClearUpcoming);
            app.clear_queue_selection();
            app.refresh_queue_rows();
        });
    }
    {
        // 行内「下一首播放」/「加入队列末尾」：与歌曲菜单同一条引擎命令，
        // 取的是队列位置上的曲目 id（而非 key，key 只用于编排）。
        let app = app.clone();
        ui.on_queue_play_next(move |pos| {
            if pos < 0 {
                return;
            }
            let state = app.player_state();
            if let Some(id) = state.queue.get(pos as usize) {
                app.engine.send(EngineCommand::Enqueue {
                    ids: vec![id.clone()],
                    next: true,
                });
                app.flash(&format!("已安排「{}」在当前歌曲之后", {
                    app.tracks()
                        .iter()
                        .find(|t| &t.id == id)
                        .map(|t| t.title.clone())
                        .unwrap_or_else(|| id.clone())
                }));
            }
            app.refresh_queue_rows();
        });
    }
    {
        let app = app.clone();
        ui.on_queue_enqueue(move |pos| {
            if pos < 0 {
                return;
            }
            let state = app.player_state();
            if let Some(id) = state.queue.get(pos as usize) {
                app.engine.send(EngineCommand::Enqueue {
                    ids: vec![id.clone()],
                    next: false,
                });
                app.flash(&format!("已把「{}」加入队列末尾", {
                    app.tracks()
                        .iter()
                        .find(|t| &t.id == id)
                        .map(|t| t.title.clone())
                        .unwrap_or_else(|| id.clone())
                }));
            }
            app.refresh_queue_rows();
        });
    }
    {
        // 拖动编排：UI 给出 from/to 下标，这里翻译 occurrence key 与 before key。
        let app = app.clone();
        ui.on_queue_move(move |from, to| {
            if from < 0 || to < 0 {
                return;
            }
            let state = app.player_state();
            let start = if state.track.is_some() { state.queue_index + 1 } else { 0 };
            if (from as usize) < start || (from as usize) >= state.queue.len()
                || (to as usize) < start || (to as usize) > state.queue.len() {
                app.flash("仅可编排当前歌曲之后的待播区");
                return;
            }
            let selection = app.queue_selection.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let from_key = app.queue_key_at(&state, from as usize);
            let keys: Vec<String> = if from_key.as_ref().is_some_and(|key| selection.contains(key)) {
                state.queue_keys.iter().skip(start).filter(|key| selection.contains(*key)).cloned().collect()
            } else {
                from_key.into_iter().collect()
            };
            if !keys.is_empty() {
                let before = app.queue_key_at(&state, to as usize);
                app.queue_experience("move", keys, before);
            }
            app.refresh_queue_rows();
        });
    }
    {
        // 批量：勾选 / 全选待播 / 移除所选 / 上移下移到下一首。
        let app = app.clone();
        ui.on_queue_select(move |pos| {
            let state = app.player_state();
            // 当前曲目与已播条目不可勾选（与内核 move/remove 的保护一致）
            let start = if state.track.is_some() { state.queue_index + 1 } else { 0 };
            if pos < 0 || (pos as usize) < start { return; }
            let Some(key) = app.queue_key_at(&state, pos as usize) else { return; };
            let mut selection = app
                .queue_selection
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !selection.remove(&key) {
                selection.insert(key);
            }
            drop(selection);
            app.refresh_queue_rows();
        });
    }
    {
        // 行内收藏心：按下标取曲目 id（队列里可能重复出现同一首歌），再翻转收藏。
        // set_favorite 会同步刷新曲库行与「正在播放」心形，这里只需再刷一次队列行。
        let app = app.clone();
        ui.on_queue_toggle_favorite(move |pos| {
            let state = app.player_state();
            let Some(id) = state.queue.get(pos.max(0) as usize).cloned() else {
                return;
            };
            let favorite = !app
                .db
                .stats(&id)
                .map(|stats| stats.favorite)
                .unwrap_or(false);
            app.set_favorite(&id, favorite);
            app.refresh_queue_rows();
        });
    }
    {
        // 行内「更多」：打开该曲目的完整歌曲菜单（原版 queueRowMenu）。
        // SongMenuCtl.open 内部按 id 取状态并用光标定位，曲目不在曲库时忽略。
        let app = app.clone();
        ui.on_queue_open_row_menu(move |pos| {
            let state = app.player_state();
            let Some(id) = state.queue.get(pos.max(0) as usize).cloned() else {
                return;
            };
            app.ui.global::<SongMenuCtl>().invoke_open(id.as_str().into());
        });
    }
    {
        let app = app.clone();
        ui.on_queue_select_upcoming(move || {
            let state = app.player_state();
            let start = if state.track.is_some() {
                state.queue_index + 1
            } else {
                0
            };
            let mut selection = app.queue_selection.lock().unwrap_or_else(|e| e.into_inner());
            let all = state.queue_keys.iter().skip(start).all(|key| selection.contains(key));
            selection.clear();
            if !all {
                selection.extend(state.queue_keys.iter().skip(start).cloned());
            }
            drop(selection);
            app.refresh_queue_rows();
        });
    }
    {
        let app = app.clone();
        ui.on_queue_remove_selected(move || {
            let state = app.player_state();
            let selection = app
                .queue_selection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let start = if state.track.is_some() { state.queue_index + 1 } else { 0 };
            let keys: Vec<String> = state.queue_keys.iter().skip(start)
                .filter(|key| selection.contains(*key)).cloned().collect();
            if !keys.is_empty() {
                app.queue_experience("remove", keys, None);
            }
            app.clear_queue_selection();
            app.refresh_queue_rows();
        });
    }
    {
        let app = app.clone();
        ui.on_queue_move_selected(move |direction| {
            let state = app.player_state();
            let selection = app
                .queue_selection
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let start = if state.track.is_some() { state.queue_index + 1 } else { 0 };
            let indices = queue_selected_indices(&state.queue_keys, start, &selection);
            let before = match queue_move_before(&state.queue_keys, start, &selection, direction.as_str()) {
                Ok(before) => before,
                Err(message) => { app.flash(message); return; }
            };
            let keys: Vec<String> = indices.iter()
                .filter_map(|i| app.queue_key_at(&state, *i)).collect();
            app.queue_experience("move", keys, before);
            app.refresh_queue_rows();
        });
    }
    {
        let app = app.clone();
        ui.on_queue_toggle_edit(move || {
            let editing = !app.ui.get_queue_editing();
            app.ui.set_queue_editing(editing);
            if !editing {
                app.clear_queue_selection();
            }
            app.refresh_queue_rows();
        });
    }
    {
        // 撤销移除：内核 10 秒窗口，倒计时由 tick 写进 UI。
        let app = app.clone();
        ui.on_queue_undo(move || {
            app.queue_experience("undo", vec![], None);
            app.refresh_queue_rows();
        });
    }
    {
        // 更多菜单：定位走光标（与歌曲菜单同机制），状态由 sync_queue_menu 写回。
        let app = app.clone();
        ui.global::<QueueMenuCtl>().on_open(move || {
            let window = app.ui.window();
            let scale = window.scale_factor() as f64;
            let origin = window.position();
            let size = window.size();
            let menu = app.ui.global::<QueueMenuCtl>();
            if let Some((cx, cy)) = win32::cursor_pos() {
                let mut x = ((cx - origin.x) as f64) / scale;
                let mut y = ((cy - origin.y) as f64) / scale;
                x = x.clamp(8.0, ((size.width as f64) / scale - 222.0).max(8.0));
                y = y.clamp(8.0, ((size.height as f64) / scale - 162.0).max(8.0));
                menu.set_menu_x(x as f32);
                menu.set_menu_y(y as f32);
            }
            app.sync_queue_menu(&app.player_state());
            app.ui.invoke_show_queue_menu();
        });
    }
    {
        let app = app.clone();
        ui.global::<QueueMenuCtl>().on_locate(move || {
            app.ui.invoke_queue_locate();
        });
    }
    {
        let app = app.clone();
        ui.global::<QueueMenuCtl>().on_toggle_edit(move || {
            app.ui.invoke_queue_toggle_edit();
        });
    }
    {
        let app = app.clone();
        ui.global::<QueueMenuCtl>().on_undo(move || {
            app.ui.invoke_queue_undo();
        });
    }
    {
        let app = app.clone();
        ui.global::<QueueMenuCtl>().on_clear(move || {
            app.ui.invoke_queue_clear();
        });
    }

    // 验证/截图用：SONORA_SLINT_DEMO=<曲目序号> 静音播放该曲并展开听歌页。
    if let Ok(raw) = std::env::var("SONORA_SLINT_DEMO") {
        if let Ok(index) = raw.parse::<usize>() {
            if let Some(track) = app.tracks().get(index).cloned() {
                let queue: Vec<String> = app.tracks().iter().map(|t| t.id.clone()).collect();
                let engine_for_switch = engine.clone();
                ui.set_listening(true);
                // 正式版多数时间占着独占设备；演示模式先落共享，避免抢不到输出。
                std::thread::spawn(move || {
                    let _ = engine_for_switch.switch_output_mode(false);
                    engine_for_switch.send(EngineCommand::SetMuted(true));
                    engine_for_switch.send(EngineCommand::Play {
                        track: Box::new(track),
                        queue,
                        index,
                        start_ms: 0,
                    });
                });
            }
        }
    }

    if std::env::var("SONORA_SLINT_THEME").as_deref() == Ok("light") {
        ui.set_theme_dark(false);
        ui.global::<Theme>().set_dark(false);
        app.apply_scene(false);
    }

    if let Some(tab) = std::env::var("SONORA_SLINT_TAB")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
    {
        ui.set_library_tab(tab);
    }

    // 验收辅助：启动即进入批量模式（截图核对专辑 / 歌手页签的分组勾选框）
    if std::env::var("SONORA_SLINT_BULK").as_deref() == Ok("1") {
        let view = ui.get_current_view();
        app.toggle_library_bulk(view);
    }

    // 验收辅助：启动即打开收听排行分享弹层（截图核对预览图）
    if std::env::var("SONORA_SLINT_SHARE").as_deref() == Ok("1") {
        app.open_share_ranking();
    }

    if std::env::var("SONORA_SLINT_QUEUE").as_deref() == Ok("1") {
        ui.set_queue_open(true);
    }

    // 以下是「启动即停在某页」的验收开关：事件循环还没跑，转场第二拍的 Timer 不会触发，
    // 必须先置 page-instant 跳过整页转场，否则页面会残留 22px 位移（正常点击进入不受影响）。
    let preset_view = std::env::var("SONORA_SLINT_VIEW")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .is_some()
        || std::env::var("SONORA_SLINT_SETTINGS").is_ok()
        || std::env::var("SONORA_SLINT_VIDEO").is_ok();
    if preset_view {
        ui.set_page_instant(true);
    }

    if let Some(view) = std::env::var("SONORA_SLINT_VIEW")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
    {
        ui.set_current_view(view);
        app.refresh_view(view);
    }

    // 截图/验收用：启动即停在指定设置分页（0..10）。
    if let Some(page) = std::env::var("SONORA_SLINT_SETTINGS")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
    {
        ui.set_settings_page(page);
        ui.set_current_view(8);
        app.refresh_view(8);
    }

    // 截图/验收用：直接打开一个本地视频并停在内嵌视频页（video.010/011）。
    // 走内核真实解码（不入库也能播），用于核对画面、轨道按钮与字幕加载。
    if let Ok(path) = std::env::var("SONORA_SLINT_VIDEO") {
        app.start_video_path(Path::new(&path));
    }
    if preset_view {
        ui.set_page_instant(false);
    }

    // 验收用：没鼠标也能验 video.010 的接线——每 2.5 秒切一次音轨/字幕轨，
    // 把轨道快照写进 data/video-start.log（配合 SONORA_SLINT_TRACE）。
    if std::env::var("SONORA_SLINT_VIDEO_PROBE").as_deref() == Ok("1") {
        let probe = app.clone();
        let phase = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(2500),
            move || {
                let step = phase.get();
                phase.set(step + 1);
                let tracks = probe.video_track_snapshot();
                probe.trace_video(&format!("probe[{step}] {tracks:?}"));
                match step {
                    0 => {
                        // 切到第二条音轨（第一条正在用）
                        if let Some(id) = tracks
                            .iter()
                            .find(|(kind, _, selected)| kind == "audio" && !*selected)
                            .map(|(_, id, _)| *id)
                        {
                            probe.trace_video(&format!("probe select audio {id}"));
                            probe.video_select_audio(id as i32);
                        }
                    }
                    1 => {
                        probe.trace_video("probe subtitle off");
                        probe.video_select_subtitle(0);
                    }
                    2 => {
                        if let Some(id) = tracks
                            .iter()
                            .find(|(kind, _, _)| kind == "sub")
                            .map(|(_, id, _)| *id)
                        {
                            probe.trace_video(&format!("probe subtitle on {id}"));
                            probe.video_select_subtitle(id as i32);
                        }
                    }
                    3 => {
                        // 外挂字幕：走与「加载字幕」相同的内核动作（跳过文件对话框）
                        if let Ok(path) = std::env::var("SONORA_SLINT_SUB") {
                            probe.trace_video(&format!("probe external sub {path}"));
                            probe.vw_control("subtitle-file", serde_json::json!(path));
                        }
                    }
                    _ => {}
                }
            },
        );
        // 验收进程生命周期与窗口一致，Timer 不回收
        std::mem::forget(timer);
    }

    // 无声验证模式：设备被正式版独占时用合成状态驱动界面（对应 Web 端 preview-server 的 fixture）。
    if let Ok(raw) = std::env::var("SONORA_SLINT_MOCK") {
        let index = raw.parse::<usize>().unwrap_or(2);
        if let Some(track) = app.tracks().get(index).cloned() {
            let slot = engine.state.clone();
            let shared = engine.shared.clone();
            let duration = track.duration_ms;
            let queue: Vec<String> = app.tracks().iter().map(|t| t.id.clone()).collect();
            if std::env::var("SONORA_SLINT_LISTEN").as_deref() == Ok("1") {
                ui.set_listening(true);
            }
            std::thread::spawn(move || {
                let started = std::time::Instant::now();
                loop {
                    let position = (started.elapsed().as_millis() as u64) % duration.max(1);
                    let mut state = PlayerState {
                        playing: true,
                        position_ms: position,
                        duration_ms: duration,
                        volume: 0.8,
                        status: "playing".into(),
                        mode: "sequential".into(),
                        queue: queue.clone(),
                        queue_index: index,
                        ..Default::default()
                    };
                    state.track = Some(track.clone());
                    if let Ok(mut guard) = slot.lock() {
                        *guard = state;
                    }
                    // 设备被占用时没有真实 FFT，给频谱喂一条合成能量曲线，
                    // 便于截图核对 128 根显示列的排布（真实播放不走进此分支）。
                    if let Ok(mut bins) = shared.spectrum.lock() {
                        let t = started.elapsed().as_secs_f32();
                        let n = bins.len().max(1) as f32;
                        for (i, value) in bins.iter_mut().enumerate() {
                            let rolloff = (1.0 - i as f32 / n).powf(1.5);
                            let pulse = 0.52 + 0.48 * (t * 2.1 + i as f32 * 0.42).sin().abs();
                            *value = (rolloff * pulse).min(1.0);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
        }
    }

    // 调试开关：SONORA_SLINT_COVER=1 → 自动打开封面选择器并填 24 行假候选（验证网格渲染，不联网）。
    if std::env::var("SONORA_SLINT_COVER").as_deref() == Ok("1") {
        let app_dbg = app.clone();
        let ui_dbg = ui.clone_strong();
        let cover_timer = slint::Timer::default();
        cover_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(1200),
            move || {
                app_dbg.open_cover_editor();
                let mut rows: Vec<CoverGridItem> = Vec::new();
                for i in 0..24i32 {
                    let mut pixels = vec![0u8; 64 * 64 * 4];
                    let (r, g, b) = match i % 3 {
                        0 => (64u8, 140u8, 90u8),
                        1 => (70, 110, 170),
                        _ => (150, 90, 60),
                    };
                    for px in pixels.chunks_mut(4) {
                        px.copy_from_slice(&[r, g, b, 255]);
                    }
                    rows.push(CoverGridItem {
                        index: i,
                        title: format!("候选 {}", i + 1).into(),
                        artist: "测试歌手".into(),
                        provider: if i % 2 == 0 { "Apple Music" } else { "网易云音乐" }.into(),
                        dims: "3000 × 3000".into(),
                        preview: image_from_bits(&ImageBits { w: 64, h: 64, pixels }),
                        preview_failed: false,
                    });
                }
                ui_dbg.set_cover_candidates(ModelRc::new(VecModel::from(rows)));
                ui_dbg.set_cover_status("搜索结果 24 · 调试假数据".into());
                ui_dbg.set_cover_searching(false);
            },
        );
        std::mem::forget(cover_timer);
    }

    // 调试开关：SONORA_SLINT_DECRYPT=1 → 自动打开音乐解密弹窗（验证布局，不真解密）。
    if std::env::var("SONORA_SLINT_DECRYPT").as_deref() == Ok("1") {
        let ui_dbg = ui.clone_strong();
        let decrypt_timer = slint::Timer::default();
        decrypt_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(1200),
            move || {
                ui_dbg.invoke_show_decrypt();
            },
        );
        std::mem::forget(decrypt_timer);
    }

    // 桌面歌词：独立置顶小窗，按需显示。
    let desktop = DesktopLyrics::new()?;
    // 应用持久化的字号 / 布局 / 配色到窗口（首帧就正确）。
    {
        let dl = Settings::load(&db).desktop_lyrics;
        apply_desktop_style(&desktop, &dl, &db);
        sync_desktop_size(&desktop, &dl, &db);
    }
    {
        // 悬停状态由窗内 TouchArea 直接写（in-out），这里只留一条观测点。
        desktop.on_hover_changed(move |hover| {
            if std::env::var("SONORA_SLINT_TRACE").as_deref() == Ok("1") {
                eprintln!("dl hover={hover}");
            }
        });
    }
    {
        // S065：「返回主窗」（原版 show_main）：一次点击就唤起主窗并进入全屏听歌页
        let app = app.clone();
        desktop.on_show_main(move || {
            if let Some(ui) = app.ui.as_weak().upgrade() {
                ui.show().ok();
                ui.window().set_minimized(false);
                app.open_play_details();
                #[cfg(target_os = "windows")]
                if let Some(hwnd) = window_hwnd(&ui.window()) {
                    native_win::set_foreground(hwnd);
                }
            }
        });
    }
    {
        let app = app.clone();
        desktop.on_skip_prev(move || app.transport_step(-1));
    }
    {
        let app = app.clone();
        desktop.on_toggle_play(move || app.transport_toggle());
    }
    {
        let app = app.clone();
        desktop.on_skip_next(move || app.transport_step(1));
    }
    {
        // 双语开关：与主窗/设置页同一个状态源（#37），按钮高亮随之更新
        let app = app.clone();
        let weak = desktop.as_weak();
        desktop.on_toggle_bilingual(move || {
            let on = Settings::load(&app.db).lyric_mode != "original";
            app.set_lyric_translation(!on);
            app.push_desktop_style_window();
            if let Some(window) = weak.upgrade() {
                window.set_bilingual(!on);
                window.set_show_translation(!on);
                let style = Settings::load(&app.db).desktop_lyrics;
                sync_desktop_size(&window, &style, &app.db);
            }
        });
    }
    {
        // S070：样式按钮打开独立「歌词样式」小窗（原版 desktop-lyrics-settings.html），
        // 不再跳回主窗设置页。
        let app = app.clone();
        desktop.on_open_style(move || {
            app.push_desktop_style_window();
            let guard = app
                .desktop_style
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(win) = guard.as_ref() {
                if !win.window().is_visible() {
                    #[cfg(target_os = "windows")]
                    {
                        let (sw, sh) = native_win::screen_size();
                        let scale = app.ui.window().scale_factor().max(0.5);
                        let w = (380.0 * scale).round() as i32;
                        let h = (728.0 * scale).round() as i32;
                        win.window().set_position(slint::PhysicalPosition::new(
                            ((sw - w) / 2).max(0),
                            ((sh - h) / 2).max(0),
                        ));
                    }
                }
                win.show().ok();
                #[cfg(target_os = "windows")]
                if let Some(hwnd) = window_hwnd(&win.window()) {
                    native_win::set_foreground(hwnd);
                }
            }
        });
    }
    {
        // 锁定位置：与设置页 / 样式小窗同一个开关
        let app = app.clone();
        desktop.on_toggle_lock(move || app.toggle_desktop_lock_now());
    }
    {
        // 点击穿透：整窗忽略鼠标 + 工具条悬停唤醒（原版 click_through）
        let app = app.clone();
        desktop.on_toggle_through(move || app.toggle_desktop_click_through_now());
    }
    {
        // 右下角手柄：拖动实时改宽度，松手才落盘（避免每帧写库）
        let app = app.clone();
        let weak = desktop.as_weak();
        desktop.on_resize_to(move |width| {
            let width = (width as f64).clamp(320.0, 1600.0);
            let mut settings = Settings::load(&app.db);
            if (settings.desktop_lyrics.width - width).abs() < 1.0 {
                return;
            }
            settings.desktop_lyrics.width = width;
            if let Some(window) = weak.upgrade() {
                sync_desktop_size(&window, &settings.desktop_lyrics, &app.db);
            }
            app.push_desktop_style_window();
        });
    }
    {
        // 松手落盘（拖动过程只改窗口尺寸）
        let app = app.clone();
        desktop.on_resize_commit(move || {
            let settings = Settings::load(&app.db);
            app.persist(&[(
                "desktop_lyrics",
                serde_json::to_value(&settings.desktop_lyrics).unwrap_or(serde_json::Value::Null),
            )]);
        });
    }
    {
        let app = app.clone();
        let weak = desktop.as_weak();
        desktop.on_close_lyrics(move || {
            if let Some(window) = weak.upgrade() {
                window.invoke_reset_hover();
                window.hide().ok();
            }
            app.desktop_shown
                .store(false, std::sync::atomic::Ordering::Relaxed);
            app.ui.set_desktop_lyrics_on(false);
            // 窗内关闭按钮也落盘 enabled=false（否则重启又冒出来）
            let mut settings = Settings::load(&app.db);
            if settings.desktop_lyrics.enabled {
                settings.desktop_lyrics.enabled = false;
                app.persist(&[(
                    "desktop_lyrics",
                    serde_json::to_value(&settings.desktop_lyrics)
                        .unwrap_or(serde_json::Value::Null),
                )]);
            }
        });
    }
    // S070：桌面歌词「歌词样式」独立小窗（常驻隐藏，工具条样式按钮按需显示）
    let desktop_style = DesktopLyricsStyle::new()?;
    *app.desktop_style.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(desktop_style.clone_strong());
    app.push_desktop_style_window();
    {
        let weak = desktop_style.as_weak();
        desktop_style.on_dismiss(move || {
            if let Some(win) = weak.upgrade() {
                win.hide().ok();
            }
        });
    }
    {
        let app = app.clone();
        desktop_style.on_adjust_font(move |delta| adjust_desktop_font(&app, delta));
    }
    {
        let app = app.clone();
        desktop_style.on_adjust_width(move |delta| app.adjust_desktop_width(delta as f64));
    }
    {
        let app = app.clone();
        desktop_style.on_commit_font(move |text| commit_desktop_font(&app, &text));
    }
    {
        let app = app.clone();
        desktop_style.on_commit_width(move |text| {
            match text.trim().parse::<f64>() {
                Ok(value) if (220.0..=1600.0).contains(&value) => app.set_desktop_width_value(value),
                _ => app.notify("宽度范围为 220–1600"),
            }
            app.push_desktop_style_window();
        });
    }
    {
        let app = app.clone();
        desktop_style.on_set_volume(move |value| app.set_playback_volume(value));
    }
    {
        let app = app.clone();
        desktop_style.on_adjust_offset(move |delta| {
            app.adjust_lyrics_delay(delta as i64);
            app.push_desktop_style_window();
        });
    }
    {
        let app = app.clone();
        desktop_style.on_reset_offset(move || {
            app.reset_lyrics_delay();
            app.push_desktop_style_window();
        });
    }
    {
        let app = app.clone();
        desktop_style.on_cycle_layout(move || app.cycle_desktop_layout());
    }
    {
        let app = app.clone();
        let weak = desktop.as_weak();
        desktop_style.on_toggle_bilingual(move || {
            let on = Settings::load(&app.db).lyric_mode != "original";
            app.set_lyric_translation(!on);
            app.push_desktop_style_window();
            if let Some(window) = weak.upgrade() {
                window.set_bilingual(!on);
                window.set_show_translation(!on);
                let style = Settings::load(&app.db).desktop_lyrics;
                sync_desktop_size(&window, &style, &app.db);
            }
        });
    }
    {
        let app = app.clone();
        desktop_style.on_cycle_sung_mode(move || app.cycle_sung_mode());
    }
    {
        let app = app.clone();
        desktop_style.on_cycle_sung_color(move |slot| app.cycle_sung_color(slot));
    }
    {
        let app = app.clone();
        desktop_style.on_apply_palette(move |index| app.apply_lyric_palette(index));
    }
    {
        let app = app.clone();
        desktop_style.on_cycle_gradient_angle(move || app.cycle_gradient_angle());
    }
    {
        let app = app.clone();
        desktop_style.on_set_translation_follow(move |on| app.set_translation_follow(on));
    }
    {
        let app = app.clone();
        desktop_style.on_set_outline_width(move |value| app.set_outline_width(value));
    }
    {
        let app = app.clone();
        desktop_style.on_set_text_shadow(move |on| app.set_text_shadow(on));
    }
    {
        let app = app.clone();
        desktop_style.on_toggle_lock(move || app.toggle_desktop_lock_now());
    }
    {
        let app = app.clone();
        desktop_style.on_toggle_click_through(move || app.toggle_desktop_click_through_now());
    }
    {
        let app = app.clone();
        desktop_style.on_reset_colors(move || app.reset_lyric_colors());
    }
    *app.desktop.lock().unwrap_or_else(|e| e.into_inner()) = Some(desktop.clone_strong());
    {
        let app = app.clone();
        ui.on_toggle_desktop_lyrics(move || {
            // S060：以桌面歌词窗的**真实可见性**为准（不用独立布尔，避免窗口被外部
            // 隐藏/关闭后状态错位，表现为「有时点得动、有时点了没反应」）。
            let mut shown: Option<bool> = None;
            {
                let guard = app.desktop.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(window) = guard.as_ref() {
                    let show = !window.window().is_visible();
                    if show {
                        window.invoke_reset_hover();
                        window.set_hovered(false);
                        if window.show().is_ok() {
                            // 穿透是窗口级样式，每次显示都要重新套一遍（HWND 换了也会丢）
                            #[cfg(windows)]
                            if window.get_click_through() {
                                apply_desktop_click_through(window, true);
                            }
                        }
                    } else {
                        window.invoke_reset_hover();
                        window.hide().ok();
                    }
                    shown = Some(window.window().is_visible());
                }
            }
            let Some(shown) = shown else { return };
            app.desktop_shown
                .store(shown, std::sync::atomic::Ordering::Relaxed);
            app.ui.set_desktop_lyrics_on(shown);
            // 持久化 enabled（原版 setDesktopLyrics({ enabled })）：重进应用保持开关状态
            let mut settings = Settings::load(&app.db);
            if settings.desktop_lyrics.enabled != shown {
                settings.desktop_lyrics.enabled = shown;
                app.persist(&[(
                    "desktop_lyrics",
                    serde_json::to_value(&settings.desktop_lyrics)
                        .unwrap_or(serde_json::Value::Null),
                )]);
            }
        });
    }
    // 验收辅助：SONORA_SLINT_DESKTOP_LYRICS=1 启动即显示桌面歌词（配合 DEMO 截图）。
    if std::env::var("SONORA_SLINT_DESKTOP_LYRICS").as_deref() == Ok("1") {
        ui.invoke_toggle_desktop_lyrics();
    }

    // ── 视频播放窗：第二 Slint 窗口 + 33ms 帧采样定时器 ────────────────────────
    let video_win = VideoWindow::new()?;
    // 倍速下拉独立菜单窗（放在小窗边界之外，不遮挡视频画面）
    let speed_menu = VideoSpeedMenu::new()?;
    let speed_menu_open = std::rc::Rc::new(std::cell::Cell::new(false));
    let speed_menu_anchor =
        std::rc::Rc::new(std::cell::Cell::new((0i32, 0i32, 0i32, 0i32)));
    let speed_menu_shown = std::rc::Rc::new(std::cell::Cell::new(
        Option::<std::time::Instant>::None,
    ));
    {
        let weak = video_win.as_weak();
        let app = app.clone();
        video_win.on_toggle(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let paused = !window.get_paused();
            window.set_paused(paused);
            app.vw_control("pause", serde_json::json!(paused));
        });
    }
    {
        let app = app.clone();
        video_win.on_seek(move |sec| {
            app.vw_control("seek", serde_json::json!(sec as f64));
        });
    }
    {
        let app = app.clone();
        video_win.on_set_volume(move |volume| {
            app.vw_control("volume", serde_json::json!(volume as f64));
        });
    }
    {
        let app = app.clone();
        video_win.on_toggle_mute(move || {
            let muted = {
                let engine = app
                    .video_engine
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                engine
                    .map(|engine| {
                        engine
                            .snapshot
                            .lock()
                            .map(|snapshot| snapshot.muted)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
            };
            app.vw_control("muted", serde_json::json!(!muted));
        });
    }
    {
        // video.011：小窗里的「收回主窗」
        let app = app.clone();
        video_win.on_back_to_page(move || {
            app.video_back_to_page();
        });
    }
    {
        // 标题条「切回对应歌曲」（原版 #video-to-audio）：结束视频，播放绑定的歌曲
        let app = app.clone();
        video_win.on_to_audio(move || {
            app.video_to_audio();
        });
    }
    {
        // 小窗倍速按钮：在独立菜单窗里选档（菜单弹在小窗边界之外，默认下方）
        let weak_win = video_win.as_weak();
        let weak_menu = speed_menu.as_weak();
        let app = app.clone();
        let open = speed_menu_open.clone();
        let anchor = speed_menu_anchor.clone();
        let shown = speed_menu_shown.clone();
        video_win.on_toggle_speed_menu(move || {
            let Some(vwin) = weak_win.upgrade() else {
                return;
            };
            if open.get() {
                open.set(false);
                shown.set(None);
                vwin.set_menu_open(false);
                if let Some(menu) = weak_menu.upgrade() {
                    menu.hide().ok();
                }
                return;
            }
            let Some(menu) = weak_menu.upgrade() else {
                return;
            };
            let speed = app
                .video_snapshot_now()
                .map(|snapshot| snapshot.speed)
                .unwrap_or(1.0);
            menu.set_speed(speed as f32);
            let scale = vwin.window().scale_factor().max(0.5);
            let pos = vwin.window().position();
            let size = vwin.window().size();
            let (sw, sh) = native_win::screen_size();
            let menu_w = (104.0 * scale).round() as i32;
            let menu_h = (200.0 * scale).round() as i32;
            let gap = (4.0 * scale).round() as i32;
            let margin = (4.0 * scale).round() as i32;
            let (wx, wy, ww, wh) = (pos.x, pos.y, size.width as i32, size.height as i32);
            // 默认弹在小窗正下方（窗口之外，避免遮挡画面）；下方空间不够改到上方；
            // 上下都放不下（极小屏幕）时贴着窗口右侧/左侧外沿。
            let mut x = wx + ww - menu_w;
            let mut y = wy + wh + gap;
            if y + menu_h > sh - margin {
                y = wy - menu_h - gap;
            }
            if y < margin {
                y = (wy + wh - menu_h).clamp(margin, (sh - menu_h - margin).max(margin));
                let right_x = wx + ww + gap;
                x = if right_x + menu_w <= sw - margin {
                    right_x
                } else {
                    wx - menu_w - gap
                };
            }
            x = x.clamp(margin, (sw - menu_w - margin).max(margin));
            y = y.clamp(margin, (sh - menu_h - margin).max(margin));
            menu.window()
                .set_position(slint::PhysicalPosition::new(x, y));
            menu.show().ok();
            #[cfg(target_os = "windows")]
            if let Some(hwnd) = window_hwnd(&menu.window()) {
                native_win::set_foreground(hwnd);
            }
            open.set(true);
            anchor.set((wx, wy, ww, wh));
            shown.set(Some(std::time::Instant::now()));
            vwin.set_menu_open(true);
        });
    }
    {
        // 菜单开着时点小窗任意处：收起菜单（不触发后面的控件）
        let weak_win = video_win.as_weak();
        let weak_menu = speed_menu.as_weak();
        let open = speed_menu_open.clone();
        let shown = speed_menu_shown.clone();
        video_win.on_close_speed_menu(move || {
            open.set(false);
            shown.set(None);
            if let Some(vwin) = weak_win.upgrade() {
                vwin.set_menu_open(false);
            }
            if let Some(menu) = weak_menu.upgrade() {
                menu.hide().ok();
            }
        });
    }
    {
        // 独立倍速菜单选中档位：走同一条 video_set_speed，然后收起菜单窗
        let weak_win = video_win.as_weak();
        let weak_menu = speed_menu.as_weak();
        let app = app.clone();
        let open = speed_menu_open.clone();
        let shown = speed_menu_shown.clone();
        speed_menu.on_pick(move |value| {
            app.video_set_speed(value);
            open.set(false);
            shown.set(None);
            if let Some(vwin) = weak_win.upgrade() {
                vwin.set_menu_open(false);
                vwin.set_speed(value);
                vwin.set_speed_label(
                    App::video_speed_label(value.clamp(0.25, 4.0) as f64).into(),
                );
            }
            if let Some(menu) = weak_menu.upgrade() {
                menu.hide().ok();
            }
        });
    }
    {
        // 置顶切换：直接改原生窗口 always-on-top。
        let weak = video_win.as_weak();
        video_win.on_toggle_top(move || {
            if let Some(window) = weak.upgrade() {
                let next = !window.get_on_top();
                window.set_on_top(next);
            }
        });
    }
    {
        // 画面区尺寸上报：内核按它分配渲染缓冲（16..1920 x 90..1080 内核再钳）。
        let app = app.clone();
        video_win.on_report_surface(move |width, height| {
            // 主窗内嵌页在吃画面时不抢尺寸（两边尺寸不同会来回覆盖内核的渲染缓冲）
            if app
                .video_embedded
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return;
            }
            let mut slot = app
                .video_surface
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let changed = *slot != (width as u32, height as u32);
            *slot = (width as u32, height as u32);
            drop(slot);
            if changed {
                app.vw_control(
                    "surface",
                    serde_json::json!({ "width": width, "height": height }),
                );
            }
        });
    }
    *app
        .video_window
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(video_win.clone_strong());
    let video_timer = slint::Timer::default();
    {
        let weak = video_win.as_weak();
        let weak_menu = speed_menu.as_weak();
        let app = app.clone();
        let menu_open = speed_menu_open.clone();
        let menu_anchor = speed_menu_anchor.clone();
        let menu_shown = speed_menu_shown.clone();
        video_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(33),
            move || {
                // 独立倍速菜单的收起条件：小窗隐藏 / 小窗被移动缩放（菜单不跟手）/ 点到别的应用
                if menu_open.get() {
                    let mut dismiss = !app
                        .video_visible
                        .load(std::sync::atomic::Ordering::Relaxed);
                    if !dismiss {
                        if let (Some(menu), Some(vwin)) =
                            (weak_menu.upgrade(), weak.upgrade())
                        {
                            let pos = vwin.window().position();
                            let size = vwin.window().size();
                            if (pos.x, pos.y, size.width as i32, size.height as i32)
                                != menu_anchor.get()
                            {
                                dismiss = true;
                            } else if menu_shown.get().is_some_and(|at| {
                                at.elapsed() >= Duration::from_millis(260)
                            }) {
                                let menu_hwnd = window_hwnd(&menu.window()).unwrap_or(0);
                                let win_hwnd = window_hwnd(&vwin.window()).unwrap_or(0);
                                let fg = native_win::foreground();
                                if menu_hwnd != 0 && fg != 0 && fg != menu_hwnd && fg != win_hwnd {
                                    dismiss = true;
                                }
                            }
                        }
                    }
                    if dismiss {
                        menu_open.set(false);
                        menu_shown.set(None);
                        if let Some(menu) = weak_menu.upgrade() {
                            menu.hide().ok();
                        }
                        if let Some(vwin) = weak.upgrade() {
                            vwin.set_menu_open(false);
                        }
                    }
                }
                let visible = app
                    .video_visible
                    .load(std::sync::atomic::Ordering::Relaxed);
                let embedded = app
                    .video_embedded
                    .load(std::sync::atomic::Ordering::Relaxed);
                if !visible && !embedded {
                    return;
                }
                let engine = {
                    let slot = app
                        .video_engine
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    slot.as_ref().cloned()
                };
                let Some(engine) = engine else {
                    return;
                };
                // video.011：主窗内嵌页吃帧时，独立小窗那段整个跳过（两个消费者不能同时写）
                if embedded {
                    app.video_paint_embedded(&engine);
                }
                if !visible {
                    return;
                }
                let Some(window) = weak.upgrade() else {
                    return;
                };
                // 帧：16 字节头（宽/高/序号）+ RGBA；按当前旋转角转换（S017）。
                let rotation = engine
                    .snapshot
                    .lock()
                    .map(|s| s.rotation)
                    .unwrap_or(0);
                let frame = engine.surface.frame();
                if frame.len() > 16 {
                    let serial = video_frame_serial(&frame).unwrap_or(0);
                    let key = video_frame_key(serial, rotation);
                    if app
                        .video_serial
                        .swap(key, std::sync::atomic::Ordering::Relaxed)
                        != key
                    {
                        if let Some(image) = video_frame_image(&frame, rotation) {
                            window.set_frame(image);
                        }
                    }
                }
                // 控制状态同步（进度/音量/暂停/倍速/就绪）。
                if let Ok(snapshot) = engine.snapshot.lock() {
                    window.set_paused(snapshot.paused);
                    window.set_muted(snapshot.muted);
                    window.set_position(snapshot.position as f32);
                    window.set_duration(snapshot.duration as f32);
                    window.set_volume(snapshot.volume as f32);
                    window.set_speed(snapshot.speed as f32);
                    window.set_speed_label(App::video_speed_label(snapshot.speed).into());
                    window.set_bound(snapshot.bound_id.is_some());
                    window.set_ready(snapshot.ready && snapshot.error.is_none());
                    if let Some(error) = snapshot.error.as_deref() {
                        window.set_error(error.into());
                    } else {
                        window.set_error("".into());
                    }
                    window.set_time_text(
                        format!(
                            "{} / {}",
                            fmt_ms((snapshot.position.max(0.0) * 1000.0) as u64),
                            fmt_ms((snapshot.duration.max(0.0) * 1000.0) as u64)
                        )
                        .into(),
                    );
                };
            },
        );
    }

    if std::env::var("SONORA_SLINT_DESKTOP").as_deref() == Ok("1") {
        if let Some(window) = app
            .desktop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            window.show().ok();
            app.desktop_shown
                .store(true, std::sync::atomic::Ordering::Relaxed);
            ui.set_desktop_lyrics_on(true);
        }
    }
    // S060/S061：按持久化的 desktop_lyrics.enabled 恢复桌面歌词窗口（原版重启保持开启）
    if Settings::load(&db).desktop_lyrics.enabled {
        let guard = app.desktop.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(window) = guard.as_ref() {
            if !window.window().is_visible() && window.show().is_ok() {
                #[cfg(windows)]
                if window.get_click_through() {
                    apply_desktop_click_through(window, true);
                }
                let shown = window.window().is_visible();
                app.desktop_shown
                    .store(shown, std::sync::atomic::Ordering::Relaxed);
                ui.set_desktop_lyrics_on(shown);
            }
        }
    }

    // ── 托盘（对齐原版）：自绘图标 + 右键快捷控制面板 ────────────────────
    // 原版的右键不是原生菜单，而是一块 168×264 的无边框小窗（曲目 + 圆形播放键 +
    // 系统操作）。Slint 的 SystemTrayIcon 拿不到右键事件，所以用 Win32 挂图标，
    // 菜单交给 TrayPanel；注册失败时退回 Slint 自带托盘，保证关到托盘后不失联。
    let panel = TrayPanel::new()?;
    {
        let app = app.clone();
        panel.on_prev(move || {
            app.hide_tray_panel();
            app.transport_step(-1);
        });
    }
    {
        let app = app.clone();
        panel.on_toggle(move || {
            app.transport_toggle();
            // 播放状态稍后才回落，这里先让面板收掉（原版 act() 里 hide()）
            let panel = app
                .tray_panel
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|panel| panel.clone_strong());
            if let Some(panel) = panel {
                app.paint_tray_panel(&panel);
            }
        });
    }
    {
        let app = app.clone();
        panel.on_next(move || {
            app.hide_tray_panel();
            app.transport_step(1);
        });
    }
    {
        let app = app.clone();
        panel.on_show_main(move || {
            app.hide_tray_panel();
            app.ui.show().ok();
            app.ui.window().set_minimized(false);
        });
    }
    {
        // 恢复歌词点击：显示桌面歌词并关掉穿透（原版 recover_interaction）
        let app = app.clone();
        panel.on_recover_lyrics(move || {
            app.hide_tray_panel();
            let mut settings = Settings::load(&app.db);
            if settings.desktop_lyrics.click_through {
                settings.desktop_lyrics.click_through = false;
                app.persist(&[(
                    "desktop_lyrics",
                    serde_json::to_value(&settings.desktop_lyrics)
                        .unwrap_or(serde_json::Value::Null),
                )]);
            }
            app.ui.set_desktop_click_through(false);
            if let Some(window) = app
                .desktop
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                window.set_click_through(false);
                #[cfg(windows)]
                apply_desktop_click_through(window, false);
                window.show().ok();
            }
            app.desktop_shown
                .store(true, std::sync::atomic::Ordering::Relaxed);
            app.ui.set_desktop_lyrics_on(true);
            app.notify("桌面歌词已恢复点击");
        });
    }
    {
        let app = app.clone();
        panel.on_quit(move || {
            app.hide_tray_panel();
            let _ = slint::quit_event_loop();
        });
    }
    *app.tray_panel.lock().unwrap_or_else(|e| e.into_inner()) = Some(panel.clone_strong());

    let mut native_tray_ok = false;
    #[cfg(target_os = "windows")]
    {
        // 托盘线程只置标志位：App 持 Slint 句柄不是 Send，tick 在 UI 线程里消费。
        let pending = app.tray_pending.clone();
        match tray::Tray::install(move |event| {
            pending.store(
                match event {
                    // 左键：唤出主窗并打开正在播放的歌词页（原版 show_main）
                    tray::TrayEvent::Activate => 1,
                    // 右键：快捷控制面板（开关式）
                    tray::TrayEvent::Context => 2,
                },
                std::sync::atomic::Ordering::Relaxed,
            );
        }) {
            Ok(handle) => {
                *app.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(handle));
                native_tray_ok = true;
            }
            Err(error) => eprintln!("托盘图标注册失败，退回 Slint 托盘：{error}"),
        }
    }

    // 验收辅助：SONORA_SLINT_TRAY_PANEL=1 启动即弹出托盘面板（配合截图）。
    if std::env::var("SONORA_SLINT_TRAY_PANEL").as_deref() == Ok("1") {
        let app = app.clone();
        slint::Timer::single_shot(Duration::from_millis(900), move || {
            app.toggle_tray_panel();
        });
    }

    if !native_tray_ok {
        // 退路：Slint 自带托盘（左键唤出 + 菜单兜底），避免「关到托盘」后没有入口。
        let tray = AppTray::new()?;
        {
            let weak = ui.as_weak();
            tray.on_show_window(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.show().ok();
                    ui.window().set_minimized(false);
                }
            });
        }
        {
            let app = app.clone();
            tray.on_toggle_play(move || app.transport_toggle());
        }
        {
            let app = app.clone();
            tray.on_next_track(move || app.transport_step(1));
        }
        {
            let app = app.clone();
            tray.on_prev_track(move || app.transport_step(-1));
        }
        {
            let app = app.clone();
            tray.on_restore_lyrics(move || {
                if let Some(window) = app
                    .desktop
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                {
                    window.show().ok();
                }
                app.desktop_shown
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                app.ui.set_desktop_lyrics_on(true);
            });
        }
        tray.on_quit_app(|| {
            let _ = slint::quit_event_loop();
        });
    }


    // 系统媒体浮层 + 多媒体键：绑到主窗 HWND（失败就静默跳过，不影响播放）
    #[cfg(target_os = "windows")]
    {
        let engine_cmd = engine.clone();
        let weak_smtc = ui.as_weak();
        let smtc_slot = app.media_controls.clone();
        // HWND 只有 show 之后才存在：用与窗口圆角相同的 with_winit_window 取。
        // 回调里只持 Send 的句柄（engine / weak / Arc），不移动 App。
        slint::invoke_from_event_loop(move || {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            use slint::winit_030::WinitWindowAccessor;
            let Some(ui) = weak_smtc.upgrade() else { return };
            ui.window().with_winit_window(move |w| {
                let Ok(handle) = w.window_handle() else {
                    return;
                };
                let RawWindowHandle::Win32(win32) = handle.as_raw() else {
                    return;
                };
                let hwnd = win32.hwnd.get();
                match media_controls::MediaControls::attach(hwnd, move |command| {
                    engine_cmd.send(command);
                }) {
                    Ok(controls) => {
                        *smtc_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(controls);
                    }
                    Err(error) => eprintln!("SMTC 未启用：{error}"),
                }
            });
        });
    }

    // 关闭到托盘：窗口关掉但进程继续，托盘菜单可唤回。
    // 始终安装回调并读取运行时生效值：设置里开关「关闭窗口时最小化到托盘」保存后立即生效。
    {
        let app_close = app.clone();
        ui.window().on_close_requested(move || {
            if app_close
                .close_to_tray_live
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                app_close.ui.hide().ok();
            } else {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    // 100ms 采样一次引擎状态；Timer 存活到 run() 返回。
    // 原版 poll(readState, () => document.hidden ? 1200 : ...)：窗口隐藏/最小化时
    // 状态采样放宽到 1s，回前台还原。Slint Timer::set_interval 可在运行中改期
    // （1.19.1 timers.rs:190，running 时重排下一次触发），无需重建闭包链。
    let timer = std::rc::Rc::new(slint::Timer::default());
    {
        let app = app.clone();
        let weak_timer = std::rc::Rc::downgrade(&timer);
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
            let idle = !app.ui.window().is_visible() || app.ui.window().is_minimized();
            if let Some(handle) = weak_timer.upgrade() {
                let want = if idle {
                    Duration::from_millis(1000)
                } else {
                    Duration::from_millis(100)
                };
                if handle.interval() != want {
                    handle.set_interval(want);
                }
            }
            app.tick();
        });
    }
    // Sample the audio callback's position, rather than its 250ms state broadcasts.
    // The same clock drives line selection and word highlighting, including seeks.
    let lyric_timer = std::rc::Rc::new(slint::Timer::default());
    {
        let app = app.clone();
        let weak_timer = std::rc::Rc::downgrade(&lyric_timer);
        lyric_timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
            // 原版 startRenderLoop / syncWordAnimation 都在 document.hidden 时停掉
            // 逐帧 rAF，游戏全屏下「靠 250ms 状态推送自然恢复」。这里同口径：
            // 主窗不可见/最小化时把音频帧时钟放宽到 250ms，桌面歌词仍跟随。
            let idle = !app.ui.window().is_visible() || app.ui.window().is_minimized();
            if let Some(handle) = weak_timer.upgrade() {
                let want = if idle {
                    Duration::from_millis(250)
                } else {
                    Duration::from_millis(16)
                };
                if handle.interval() != want {
                    handle.set_interval(want);
                }
            }
            let (rate, speed, duration, has_track, playing, title) = {
                let state = app.engine.state.lock().unwrap_or_else(|e| e.into_inner());
                (
                    state.output_rate,
                    state.speed,
                    state.duration_ms,
                    state.track.is_some(),
                    state.playing,
                    state
                        .track
                        .as_ref()
                        .map(|track| track.title.clone())
                        .unwrap_or_default(),
                )
            };
            let shared = &app.engine.shared;
            let frames = if shared.reset_pending.load(std::sync::atomic::Ordering::Acquire) {
                shared.reset_frames.load(std::sync::atomic::Ordering::Relaxed)
            } else {
                shared.consumed_frames.load(std::sync::atomic::Ordering::Relaxed)
            };
            let position = if has_track && rate > 0 {
                ((frames as f64 / rate as f64 * speed.max(0.01) * 1000.0) as u64).min(duration)
            } else { 0 };
            app.sync_active_line(position);
            // S062：桌面歌词逐字进度走 16ms 音频帧时钟（不再用 100ms tick 的 state.position_ms）
            app.update_desktop_lyrics(position, playing, &title);
            let clock = std::env::var("SONORA_SLINT_CLOCK").ok()
                .and_then(|raw| raw.parse::<i32>().ok())
                .unwrap_or_else(|| app.lyric_clock(position));
            app.ui.set_lyric_clock(clock);
            // S146：频谱按 16ms 帧更新（原先挂在 100ms tick 上逐帧跳变显得粗糙）
            app.tick_spectrum();
        });
    }
    push_help_faqs(&app, "");
    // 首帧之后弹引导 / 版本更新说明（首次安装走引导，升级走 what's new）。
    {
        let settings = Settings::load(&app.db);
        let first_run = !settings.onboarding_done;
        let version_changed = !settings.last_seen_version.trim().is_empty()
            && settings.last_seen_version != env!("CARGO_PKG_VERSION");
        if first_run {
            push_onboarding_points(&app);
            app.ui.set_onboarding_open(true);
        } else if version_changed {
            push_whats_new(&app);
            app.ui.set_whatsnew_open(true);
        } else if settings.last_seen_version.trim().is_empty() {
            // 新安装静默记录版本，不打扰
            app.persist(&[(
                "last_seen_version",
                serde_json::json!(env!("CARGO_PKG_VERSION")),
            )]);
        }
    }
    let wallpaper_timer = wallpaper::install(&ui, app.db.clone(), app.data_dir.clone());
    {
        let app=app.clone();
        ui.on_choose_wall(move |key,remove|{
            let mut s=Settings::load(&app.db);
            let Some(w)=s.wallpapers.iter().find(|w|w.id==key.as_str()).cloned() else{return};
            if remove {
                s.wallpapers.retain(|v|v.id!=w.id);
                if s.wallpaper.as_ref().is_some_and(|v|v.id==w.id){
                    s.wallpaper=None;
                    s.wallpaper_enabled=false;
                    if s.background_image.as_ref()==Some(&w.media_path){s.background_image=None;}
                }
            } else {
                if w.kind=="picture"{s.background_image=Some(w.media_path.clone());}
                else if s.wallpaper.as_ref().is_some_and(|v|v.kind=="picture"){s.background_image=None;}
                s.wallpaper=Some(w);
                s.wallpaper_enabled=true;
            }
            app.persist(&[("wallpaper",serde_json::json!(s.wallpaper)),("wallpapers",serde_json::json!(s.wallpapers)),("wallpaper_enabled",s.wallpaper_enabled.into()),("background_image",serde_json::json!(s.background_image))]);
            app.ui.set_wallpaper_revision(app.ui.get_wallpaper_revision().wrapping_add(1));
        });
    }
    {
        let app = app.clone();
        ui.on_toggle_wallpaper(move || {
            let enabled = !Settings::load(&app.db).wallpaper_enabled;
            app.persist(&[("wallpaper_enabled", enabled.into())]);
            app.ui.set_wallpaper_revision(app.ui.get_wallpaper_revision().wrapping_add(1));
        });
    }
    {
        // S199：单张缩略图重试（重新走预览解析/抽帧/解码）与当前壁纸预览重试
        // （递增 revision 让 Renderer 复位重跑，清掉失败锁）。
        let app_retry_thumb = app.clone();
        ui.on_retry_wall_thumb(move |key| {
            wallpaper::retry_thumb(
                &app_retry_thumb.ui,
                &app_retry_thumb.db,
                &app_retry_thumb.data_dir,
                key.as_str(),
            );
        });
        let app_retry_preview = app.clone();
        ui.on_retry_wall_preview(move || {
            app_retry_preview
                .ui
                .set_wallpaper_revision(app_retry_preview.ui.get_wallpaper_revision().wrapping_add(1));
        });
    }
    // 命令行媒体文件（文件关联 "%1"）：音频立即播放 / 新文件导入后播放 / 视频走 MV 索引。
    let cli_media = collect_cli_media_files();
    if !cli_media.is_empty() {
        app.open_media_paths(cli_media);
    }
    // S191：窗口显示后按当前滑条档位恢复整窗透明度（取实时值，避免覆盖用户刚拖的值）。
    #[cfg(target_os = "windows")]
    {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(350), move || {
            if let Some(ui) = weak.upgrade() {
                if let Some(hwnd) = window_hwnd(&ui.window()) {
                    let strength = ui.get_window_opacity_strength().clamp(0.0, 1.0);
                    let opacity = 1.0 - 0.5 * strength * strength;
                    native_win::set_window_opacity(hwnd, opacity);
                }
            }
        });
    }
    let result = ui.run();
    drop(wallpaper_timer);
    timer.stop();
    lyric_timer.stop();
    video_timer.stop();
    engine.shutdown();
    // 视频引擎：退出前保存续播进度并停掉 mpv 工作线程。
    if let Some(video) = app
        .video_engine
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        video.shutdown();
    }
    result
}

#[cfg(test)]
mod word_tests {
    use super::*;
    use sonora_core::lyrics::word::{LyricWord as CoreWord, WordLine};
    use sonora_core::lyrics::LyricLine;

    #[test]
    fn playback_time_parser_matches_web_behavior() {
        assert_eq!(parse_playback_time("83"), Some(83_000));
        assert_eq!(parse_playback_time("1:23.5"), Some(83_500));
        assert_eq!(parse_playback_time("1:23.456"), Some(83_456));
        assert_eq!(parse_playback_time("1:02:03"), Some(3_723_000));
        assert_eq!(parse_playback_time("0"), Some(0));
        assert_eq!(parse_playback_time(" 1:23.5 "), Some(83_500));
        // 原版正则要求分/秒段恰好两位，且小数最多三位。
        assert_eq!(parse_playback_time("1:2"), None);
        assert_eq!(parse_playback_time("1:60"), None);
        assert_eq!(parse_playback_time("1.2345"), None);
        assert_eq!(parse_playback_time("-1"), None);
        assert_eq!(parse_playback_time("abc"), None);
        assert_eq!(parse_playback_time(""), None);
        assert_eq!(parse_playback_time("9007199254740992"), None);
    }

    #[test]
    fn queue_refresh_preserves_model_and_updates_changed_rows() {
        let rows = vec![
            TrackRow { id: "a".into(), playing: true, ..Default::default() },
            TrackRow { id: "b".into(), ..Default::default() },
        ];
        let model = ModelRc::new(VecModel::from(rows.clone()));
        for _ in 0..40 {
            assert!(reconcile_queue_rows(model.clone(), rows.clone()) == model);
        }
        let mut changed = rows.clone();
        changed[0].playing = false;
        changed[1].playing = true;
        changed[1].liked = true;
        let updated = reconcile_queue_rows(model.clone(), changed.clone());
        assert!(updated == model);
        assert_eq!(updated.row_data(1), Some(changed[1].clone()));
        changed.swap(0, 1);
        let reordered = reconcile_queue_rows(model.clone(), changed.clone());
        assert!(reordered != model);
        assert_eq!(reordered.row_data(0), Some(changed[0].clone()));
    }

    fn lyrics(lines: &[(u64, &str)]) -> Lyrics {
        Lyrics {
            lines: lines
                .iter()
                .map(|(time, text)| LyricLine {
                    time_ms: *time,
                    text: (*text).to_string(),
                })
                .collect(),
            is_synced: true,
            ..Lyrics::default()
        }
    }

    #[test]
    fn simulated_words_follow_weights_and_next_line() {
        // 「沈むよ」3 字素；下一行 6000 → 窗口 3000..6000
        let doc = lyrics(&[(3000, "沈むよ"), (6000, "次")]);
        let words = line_words(&doc, 0);
        assert_eq!(words.len(), 3);
        assert_eq!(words[0].start_ms, 3000);
        // 汉字 1.0 / 假名 0.65：前两字比后两字更慢
        let han_span = words[0].dur_ms;
        let kana_span = words[1].dur_ms;
        assert!(han_span > kana_span, "汉字应比假名占更长时间");
        // 连续：每个字的起点等于上一个字的终点；末字收在下一行起点
        for pair in words.windows(2) {
            assert_eq!(pair[1].start_ms, pair[0].start_ms + pair[0].dur_ms);
        }
        let last = words.last().unwrap();
        assert_eq!(last.start_ms + last.dur_ms, 6000);
    }

    #[test]
    fn long_interlude_is_capped_at_twelve_seconds() {
        let doc = lyrics(&[(0, "长间奏"), (30_000, "后")]);
        let words = line_words(&doc, 0);
        let last = words.last().unwrap();
        assert_eq!(last.start_ms + last.dur_ms, 12_000);
    }

    #[test]
    fn native_word_times_win_when_text_matches() {
        let mut doc = lyrics(&[(1000, "你好！")]);
        doc.word_lines = vec![WordLine {
            time_ms: 1000,
            words: vec![
                CoreWord {
                    text: "你好".into(),
                    time_ms: 1000,
                    duration_ms: 500,
                },
                CoreWord {
                    text: "！".into(),
                    time_ms: 1500,
                    duration_ms: 100,
                },
            ],
        }];
        let words = line_words(&doc, 0);
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].text, "你好");
        assert_eq!(words[1].start_ms, 1500);
    }

    #[test]
    fn broken_native_row_falls_back_to_simulation() {
        let mut doc = lyrics(&[(1000, "你好"), (3000, "再见")]);
        doc.word_lines = vec![WordLine {
            time_ms: 1000,
            // 拼回去是「你」而不是「你好」：残缺行必须走模拟，不能改原文
            words: vec![CoreWord {
                text: "你".into(),
                time_ms: 1000,
                duration_ms: 400,
            }],
        }];
        let words = line_words(&doc, 0);
        assert_eq!(words.len(), 2);
        assert_eq!(words[1].text, "好");
    }

    #[test]
    fn unsynced_lyrics_have_no_words() {
        let mut doc = lyrics(&[(0, "纯文本")]);
        doc.is_synced = false;
        assert!(line_words(&doc, 0).is_empty());
    }
}
