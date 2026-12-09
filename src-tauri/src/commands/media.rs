//! Explicit video indexing and bindings. Temporary playback never inserts a row.
use crate::{
    db::statistics::{VideoEntry, VideoStatus},
    error::{AppError, AppResult},
    state::AppState,
};
use std::path::{Path, PathBuf};
use tauri::{Manager, State};
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "webm", "mkv", "mov", "avi", "wmv", "flv", "f4v", "ts", "mts", "m2ts", "m2v",
    "mpeg", "mpg", "vob", "ogv", "3gp", "3g2", "asf", "rm", "rmvb", "divx", "mxf",
];

pub fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

#[derive(serde::Serialize, Default)]
pub struct VideoScanReport {
    pub scanned: usize,
    pub indexed: usize,
    pub errors: Vec<String>,
}

#[tauri::command]
pub async fn scan_videos(state: State<'_, AppState>, path: String) -> AppResult<VideoScanReport> {
    let root = PathBuf::from(path);
    if !root.is_dir() {
        return Err(AppError::NotFound("视频文件夹不存在".into()));
    }
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut report = VideoScanReport::default();
        let mut stack = vec![root];
        let mut videos = Vec::new();
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(e) => {
                    report.errors.push(format!("{}：{e}", dir.display()));
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        report.errors.push(e.to_string());
                        continue;
                    }
                };
                let kind = entry.file_type()?;
                let path = entry.path();
                if kind.is_dir() {
                    stack.push(path);
                } else if kind.is_file() && is_video(&path) {
                    report.scanned += 1;
                    match crate::library::fingerprint(&path) {
                        Ok(hash) => videos.push(VideoEntry {
                            id: format!("video:{hash}"),
                            title: path
                                .file_stem()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                            path: path.to_string_lossy().into_owned(),
                            file_size: entry.metadata()?.len(),
                            modified_ms: entry
                                .metadata()?
                                .modified()?
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_err(|e| AppError::Other(e.to_string()))?
                                .as_millis() as u64,
                            indexed_at: crate::util::now_unix(),
                        }),
                        Err(e) => report.errors.push(format!("{}：{e}", path.display())),
                    }
                }
            }
        }
        // Deterministic copy selection; rescanning moved content preserves its ID.
        videos.sort_by(|a, b| a.id.cmp(&b.id).then(a.path.cmp(&b.path)));
        videos.dedup_by(|a, b| a.id == b.id);
        for video in videos {
            match db.statistics.index_videos(&[video]) {
                Ok(()) => report.indexed += 1,
                Err(e) => report.errors.push(e.to_string()),
            }
        }
        Ok(report)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn get_videos(state: State<'_, AppState>) -> AppResult<Vec<VideoStatus>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.statistics.videos())
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub fn bind_mv(
    state: State<'_, AppState>,
    track_id: String,
    video_id: Option<String>,
) -> AppResult<()> {
    if state.db.track(&track_id)?.is_none() {
        return Err(AppError::NotFound("歌曲不存在".into()));
    }
    state.db.statistics.bind(&track_id, video_id.as_deref())
}
#[tauri::command]
pub fn forget_video(state: State<'_, AppState>, id: String) -> AppResult<()> {
    state.db.statistics.forget_video(&id)
}

#[tauri::command]
pub async fn pick_video(
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::VIDEO);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("打开视频")
            .add_filter("视频", VIDEO_EXTENSIONS)
            .pick_file()
        else {
            return None;
        };
        crate::dialog_dirs::remember(&db, &purpose, &path);
        Some(path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

#[tauri::command]
pub fn prepare_video(app: tauri::AppHandle, path: String) -> AppResult<String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() || !path.is_file() || !is_video(&path) {
        return Err(AppError::NotFound("视频不存在或格式不支持".into()));
    }
    app.asset_protocol_scope()
        .allow_file(&path)
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn get_ranking(
    state: State<'_, AppState>,
    period: String,
) -> AppResult<serde_json::Value> {
    let since = match period.as_str() {
        "total" => None,
        "week" => {
            // Calendar week, Monday 00:00 Asia/Shanghai, independent of host timezone.
            let local = crate::util::now_unix() + 8 * 3600;
            let day = local.div_euclid(86400);
            let monday = day - (day + 3).rem_euclid(7);
            Some(monday * 86400 - 8 * 3600)
        }
        _ => return Err(AppError::Invalid("榜单范围无效".into())),
    };
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move||Ok(serde_json::json!({"rows":db.statistics.ranking(since)?,"history_since":db.statistics.history_since()?,"since":since}))).await.map_err(|e|AppError::Other(e.to_string()))?
}
