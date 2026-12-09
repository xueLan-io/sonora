use crate::{
    error::{AppError, AppResult},
    metadata_jobs::{Context, MetadataJobs, Progress},
    state::AppState,
};
use tauri::{Emitter, State};

#[tauri::command]
pub fn metadata_batch_progress(
    state: State<'_, AppState>,
    jobs: State<'_, MetadataJobs>,
) -> Progress {
    jobs.snapshot(&state.data_dir)
}
#[tauri::command]
pub fn cancel_metadata_batch(jobs: State<'_, MetadataJobs>, id: String) {
    jobs.cancel(&id);
}
#[tauri::command]
pub async fn start_metadata_batch(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    jobs: State<'_, MetadataJobs>,
    ids: Vec<String>,
    kind: String,
    embed: Option<bool>,
) -> AppResult<Progress> {
    if let Err(message) = crate::data_package::ensure_not_packaging(&app) {
        return Err(AppError::Invalid(message));
    }
    let engine = state.engine.clone();
    let ctx = Context {
        db: state.db.clone(),
        data: state.data_dir.clone(),
        covers: state.covers_dir.clone(),
        embed: embed.unwrap_or(false),
        on_saved: Box::new(move |track| {
            engine.send(crate::audio::EngineCommand::UpdateCover {
                id: track.id.clone(),
                path: track.cover_path.clone(),
            });
            let _ = app.emit("lyrics-changed", &track.id);
        }),
    };
    let jobs = jobs.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        jobs.start(ids, kind, ctx).map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
