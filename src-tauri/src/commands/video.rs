use crate::{
    error::{AppError, AppResult},
    state::AppState,
    video::{self, Control, Open, Snapshot, VideoEngine, VideoService},
};
use std::sync::Arc;
use tauri::{Emitter, Manager, State};

fn engine(
    app: &tauri::AppHandle,
    state: &AppState,
    service: &VideoService,
) -> AppResult<Arc<VideoEngine>> {
    let mut slot = service
        .0
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    if let Some(engine) = slot.as_ref() {
        return Ok(engine.clone());
    }
    let handle = app.clone();
    let engine = Arc::new(
        VideoEngine::start(
            state.db.clone(),
            Arc::new(move |snapshot| {
                let _ = handle.emit("video-snapshot", snapshot);
            }),
            true,
        )
        .map_err(AppError::Other)?,
    );
    *slot = Some(engine.clone());
    Ok(engine)
}

#[tauri::command]
pub async fn open_video(app: tauri::AppHandle, open: Open) -> AppResult<Snapshot> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let service = app.state::<VideoService>();
        engine(&app, &state, &service)?
            .open(open)
            .map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
#[tauri::command]
pub async fn control_video(app: tauri::AppHandle, control: Control) -> AppResult<Snapshot> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let service = app.state::<VideoService>();
        engine(&app, &state, &service)?
            .control(control)
            .map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
#[tauri::command]
pub fn video_snapshot(service: State<'_, VideoService>) -> AppResult<Snapshot> {
    let engine = service
        .0
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(engine
        .as_ref()
        .and_then(|e| e.snapshot.lock().ok().map(|s| s.clone()))
        .unwrap_or_default())
}
#[tauri::command]
pub async fn video_history(
    state: State<'_, AppState>,
) -> AppResult<Vec<crate::db::statistics::VideoResume>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.statistics.video_history())
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}
#[tauri::command]
pub fn bind_video_subtitle(
    state: State<'_, AppState>,
    video_id: String,
    track_id: String,
    path: Option<String>,
) -> AppResult<()> {
    if let Some(path) = &path {
        video::check_subtitle(path).map_err(AppError::Invalid)?;
    }
    state
        .db
        .statistics
        .bind_video_subtitle(&video_id, &track_id, path.as_deref())
}
#[tauri::command]
pub async fn pick_subtitle(
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let db = state.db.clone();
    let purpose =
        crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::VIDEO_SUBTITLE);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("选择视频字幕")
            .add_filter("字幕", &["srt", "ass"])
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
pub async fn pick_video_files(
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<Vec<String>> {
    let db = state.db.clone();
    let purpose =
        crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::VIDEO_FILES);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(files) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("添加视频到媒体库")
            .add_filter("视频", super::media::VIDEO_EXTENSIONS)
            .pick_files()
        else {
            return Vec::new();
        };
        if let Some(first) = files.first() {
            crate::dialog_dirs::remember(&db, &purpose, first);
        }
        files
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}
#[tauri::command]
pub async fn index_video_files(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> AppResult<super::media::VideoScanReport> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut report = super::media::VideoScanReport::default();
        for path in paths {
            report.scanned += 1;
            let result = (|| -> AppResult<()> {
                let file = std::path::Path::new(&path);
                if !file.is_absolute() || !file.is_file() || !super::media::is_video(file) {
                    return Err(AppError::Invalid(format!("不是可用视频：{path}")));
                }
                let metadata = file.metadata()?;
                let entry = crate::db::statistics::VideoEntry {
                    id: format!("video:{}", crate::library::fingerprint(file)?),
                    title: file
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    path: path.clone(),
                    file_size: metadata.len(),
                    modified_ms: metadata
                        .modified()?
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64,
                    indexed_at: crate::util::now_unix(),
                };
                db.statistics.index_videos(&[entry])
            })();
            match result {
                Ok(()) => report.indexed += 1,
                Err(e) => report.errors.push(e.to_string()),
            }
        }
        Ok(report)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
