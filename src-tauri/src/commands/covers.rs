use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{
    db::Db,
    error::{AppError, AppResult},
    library::covers::{self, CoverSearch, SavedCover},
    models::Track,
    state::AppState,
};

#[derive(Deserialize)]
pub struct CoverSource {
    pub url: Option<String>,
    pub image: Option<String>,
}

#[derive(Serialize)]
pub struct PlaylistCoverResult {
    pub status: String,
    pub track: Option<Track>,
    pub sidecar_saved: bool,
    pub duplicate_track_id: Option<String>,
    pub duplicate_title: Option<String>,
}

fn cover_bytes(path: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    (bytes.len() as u64 <= 8 * 1024 * 1024).then_some(bytes)
}

fn duplicate_in_playlist(
    db: &Db,
    playlist: &crate::models::Playlist,
    track_id: &str,
    hash: &[u8],
) -> AppResult<Option<(String, String)>> {
    use sha2::Digest;
    for other in &playlist.track_ids {
        if other == track_id {
            continue;
        }
        let Some(track) = db.track(other)? else { continue };
        let Some(bytes) = track.cover_path.as_deref().and_then(cover_bytes) else { continue };
        if sha2::Sha256::digest(&bytes).as_slice() == hash {
            return Ok(Some((track.id, track.title)));
        }
    }
    Ok(None)
}

/// 歌单内换封面：默认拒绝与歌单里其它曲目逐字节相同的图片，force 时允许覆盖。
fn apply_playlist_cover(
    db: &Db,
    covers_dir: &std::path::Path,
    playlist_id: &str,
    track_id: &str,
    source: CoverSource,
    force: bool,
) -> AppResult<PlaylistCoverResult> {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let playlist = db
        .playlist(playlist_id)?
        .ok_or_else(|| AppError::NotFound("歌单不存在".into()))?;
    if !playlist.track_ids.iter().any(|id| id == track_id) {
        return Err(AppError::Invalid("歌曲不在此歌单中".into()));
    }
    let bytes = if let Some(url) = source.url.as_deref() {
        covers::download(url).map_err(AppError::Other)?
    } else if let Some(image) = source.image.as_deref() {
        base64::engine::general_purpose::STANDARD
            .decode(image.trim())
            .map_err(|e| AppError::Invalid(format!("封面数据无效：{e}")))?
    } else {
        return Err(AppError::Invalid("未提供封面来源".into()));
    };
    if bytes.len() as u64 > 8 * 1024 * 1024
        || !(bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"\xff\xd8\xff"))
    {
        return Err(AppError::Invalid(
            "封面必须是小于 8 MiB 的 JPEG / PNG 图片".into(),
        ));
    }
    let hash = Sha256::digest(&bytes);
    if !force {
        if let Some((id, title)) = duplicate_in_playlist(db, &playlist, track_id, &hash)? {
            return Ok(PlaylistCoverResult {
                status: "duplicate".into(),
                track: None,
                sidecar_saved: false,
                duplicate_track_id: Some(id),
                duplicate_title: Some(title),
            });
        }
    }
    let saved = covers::assign(db, covers_dir, track_id, &bytes)?;
    Ok(PlaylistCoverResult {
        status: "saved".into(),
        sidecar_saved: saved.sidecar_saved,
        track: Some(saved.track),
        duplicate_track_id: None,
        duplicate_title: None,
    })
}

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

/// 只读取本地图片，不立即写库；歌单内换封面要先做重复检测。
#[tauri::command]
pub async fn pick_cover_image() -> AppResult<Option<String>> {
    use base64::Engine;
    tauri::async_runtime::spawn_blocking(|| {
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择歌曲封面")
            .add_filter("封面图片", &["jpg", "jpeg", "png"])
            .pick_file()
        else {
            return Ok(None);
        };
        let bytes = covers::read_image(&path).map_err(AppError::Other)?;
        Ok(Some(
            base64::engine::general_purpose::STANDARD.encode(bytes),
        ))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn set_playlist_track_cover(
    state: State<'_, AppState>,
    playlist_id: String,
    track_id: String,
    source: CoverSource,
    force: bool,
) -> AppResult<PlaylistCoverResult> {
    state.db.track(&track_id)?.ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    let db = state.db.clone();
    let directory = state.covers_dir.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        apply_playlist_cover(&db, &directory, &playlist_id, &track_id, source, force)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    if result.status == "saved" {
        if let Some(track) = &result.track {
            state.engine.send(crate::audio::EngineCommand::UpdateCover {
                id: track.id.clone(),
                path: track.cover_path.clone(),
            });
        }
    }
    Ok(result)
}
