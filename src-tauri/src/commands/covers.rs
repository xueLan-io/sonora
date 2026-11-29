use tauri::State;

use crate::{
    error::{AppError, AppResult},
    library::covers::{self, CoverSearch, SavedCover},
    state::AppState,
};

#[tauri::command]
pub async fn search_covers(
    title: String,
    artist: String,
    album: Option<String>,
    duration_ms: Option<u64>,
    source: Option<String>,
) -> AppResult<CoverSearch> {
    tauri::async_runtime::spawn_blocking(move || {
        covers::search(
            &title,
            &artist,
            album.as_deref().unwrap_or(""),
            duration_ms.unwrap_or(0),
            source.as_deref().unwrap_or("all"),
        )
        .map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

fn refresh_player(state: &AppState, cover: &SavedCover) {
    state.engine.send(crate::audio::EngineCommand::UpdateCover {
        id: cover.track.id.clone(),
        path: cover.track.cover_path.clone(),
    });
}

#[tauri::command]
pub async fn set_track_cover(
    state: State<'_, AppState>,
    id: String,
    url: String,
) -> AppResult<SavedCover> {
    // Verify the track before making any network request.
    state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    let db = state.db.clone();
    let directory = state.covers_dir.clone();
    let saved = tauri::async_runtime::spawn_blocking(move || {
        let bytes = covers::download(&url).map_err(AppError::Other)?;
        covers::assign(&db, &directory, &id, &bytes)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    refresh_player(&state, &saved);
    Ok(saved)
}

#[tauri::command]
pub async fn import_track_cover(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<Option<SavedCover>> {
    state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    let db = state.db.clone();
    let directory = state.covers_dir.clone();
    let saved = tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择歌曲封面")
            .add_filter("封面图片", &["jpg", "jpeg", "png"])
            .pick_file()
        else {
            return Ok(None);
        };
        let bytes = covers::read_image(&path).map_err(AppError::Other)?;
        covers::assign(&db, &directory, &id, &bytes).map(Some)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    if let Some(cover) = saved.as_ref() {
        refresh_player(&state, cover);
    }
    Ok(saved)
}
