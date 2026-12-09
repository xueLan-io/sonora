use std::path::Path;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{
    db::Db,
    error::{AppError, AppResult},
    library::covers::{self, CoverSearch, SavedCover},
    models::{Playlist, Track},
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

/// 两种封面来源共用同一套校验：在线图片字节或本地图片 base64。
fn source_bytes(source: CoverSource) -> AppResult<Vec<u8>> {
    use base64::Engine;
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
    Ok(bytes)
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
    use sha2::{Digest, Sha256};
    let playlist = db
        .playlist(playlist_id)?
        .ok_or_else(|| AppError::NotFound("歌单不存在".into()))?;
    if !playlist.track_ids.iter().any(|id| id == track_id) {
        return Err(AppError::Invalid("歌曲不在此歌单中".into()));
    }
    let bytes = source_bytes(source)?;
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
    purpose: Option<String>,
) -> AppResult<Option<SavedCover>> {
    state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    let db = state.db.clone();
    let directory = state.covers_dir.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::COVER);
    let saved = tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("选择歌曲封面")
            .add_filter("封面图片", &["jpg", "jpeg", "png"])
            .pick_file()
        else {
            return Ok(None);
        };
        crate::dialog_dirs::remember(&db, &purpose, &path);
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
pub async fn pick_cover_image(
    state: State<'_, AppState>,
    purpose: Option<String>,
    title: Option<String>,
) -> AppResult<Option<String>> {
    use base64::Engine;
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::COVER);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title(title.as_deref().unwrap_or("选择歌曲封面"))
            .add_filter("封面图片", &["jpg", "jpeg", "png"])
            .pick_file()
        else {
            return Ok(None);
        };
        crate::dialog_dirs::remember(&db, &purpose, &path);
        let bytes = covers::read_image(&path).map_err(AppError::Other)?;
        Ok(Some(
            base64::engine::general_purpose::STANDARD.encode(bytes),
        ))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 设置歌单自己的封面：只写 data/covers 与歌单记录，不碰曲目封面、不写音频旁车。
fn set_playlist_cover_inner(
    db: &Db,
    covers_dir: &Path,
    id: &str,
    source: CoverSource,
) -> AppResult<Playlist> {
    let mut playlist = db
        .playlist(id)?
        .ok_or_else(|| AppError::NotFound("歌单不存在".into()))?;
    let bytes = source_bytes(source)?;
    playlist.cover_path =
        Some(crate::library::save_cover(covers_dir, &bytes)
            .ok_or_else(|| AppError::Other("封面缓存写入失败".into()))?);
    // 独立封面与「引用某首歌」互斥：两者同时存在会让人猜不出哪个生效。
    playlist.cover_track_id = None;
    db.upsert_playlist(&playlist)?;
    db.resolve_playlist(playlist)
}

/// 引用歌单内某首歌的封面：只记 track_id，不复制文件、不改歌曲、不写旁车。
fn set_playlist_cover_from_track_inner(
    db: &Db,
    id: &str,
    track_id: &str,
) -> AppResult<Playlist> {
    let mut playlist = db
        .playlist(id)?
        .ok_or_else(|| AppError::NotFound("歌单不存在".into()))?;
    // 智能歌单的 track_ids 是规则现算的，库里只存 pinned/excluded——直接查存储字段
    // 会把规则收进来的每一首都判成"不在该歌单里"（用户 2026-12-08 报的现象）。
    // 先按规则解析一次再校验成员关系。
    let members = if playlist.is_smart {
        db.resolve_playlist(playlist.clone())?.track_ids
    } else {
        playlist.track_ids.clone()
    };
    if !members.iter().any(|t| t == track_id) {
        return Err(AppError::Invalid("这首歌不在该歌单里".into()));
    }
    let track = db
        .track(track_id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    if track
        .cover_path
        .as_deref()
        .is_none_or(|path| !Path::new(path).is_file())
    {
        return Err(AppError::Invalid("这首歌没有可用封面".into()));
    }
    playlist.cover_path = None;
    playlist.cover_track_id = Some(track_id.to_string());
    db.upsert_playlist(&playlist)?;
    db.resolve_playlist(playlist)
}

fn clear_playlist_cover_inner(db: &Db, id: &str) -> AppResult<Playlist> {
    let mut playlist = db
        .playlist(id)?
        .ok_or_else(|| AppError::NotFound("歌单不存在".into()))?;
    playlist.cover_path = None;
    playlist.cover_track_id = None;
    db.upsert_playlist(&playlist)?;
    db.resolve_playlist(playlist)
}

#[tauri::command]
pub async fn set_playlist_cover(
    state: State<'_, AppState>,
    id: String,
    source: CoverSource,
) -> AppResult<Playlist> {
    let db = state.db.clone();
    let directory = state.covers_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        set_playlist_cover_inner(&db, &directory, &id, source)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn set_playlist_cover_from_track(
    state: State<'_, AppState>,
    id: String,
    track_id: String,
) -> AppResult<Playlist> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        set_playlist_cover_from_track_inner(&db, &id, &track_id)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn clear_playlist_cover(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<Playlist> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || clear_playlist_cover_inner(&db, &id))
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

#[cfg(test)]
mod playlist_cover_tests {
    use super::*;

    fn png_bytes() -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend(vec![7u8; 64]);
        bytes
    }

    #[test]
    fn playlist_cover_is_content_addressed_and_leaves_track_and_sidecar_alone() {
        use base64::Engine;
        let root = std::env::temp_dir().join(format!(
            "sonora-playlist-cover-{}",
            crate::util::new_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = Db::open(&root.join("library.redb")).unwrap();
        let audio = root.join("song.flac");
        std::fs::write(&audio, b"audio").unwrap();
        db.upsert_track(&crate::models::Track {
            id: "t".into(),
            path: audio.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
        db.upsert_playlist(&Playlist {
            id: "p".into(),
            track_ids: vec!["t".into()],
            ..Default::default()
        })
        .unwrap();
        let covers = root.join("covers");
        let source = CoverSource {
            url: None,
            image: Some(base64::engine::general_purpose::STANDARD.encode(png_bytes())),
        };
        let saved = set_playlist_cover_inner(&db, &covers, "p", source).unwrap();
        let path = Path::new(saved.cover_path.as_deref().unwrap());
        assert!(path.is_file());
        assert_eq!(db.playlist("p").unwrap().unwrap().cover_path, saved.cover_path);
        assert_eq!(db.track("t").unwrap().unwrap().cover_path, None);
        assert!(!covers::sidecar_path(&audio).is_file());

        // 同一张图重复设置不会多落一份文件。
        let source = CoverSource {
            url: None,
            image: Some(base64::engine::general_purpose::STANDARD.encode(png_bytes())),
        };
        let again = set_playlist_cover_inner(&db, &covers, "p", source).unwrap();
        assert_eq!(again.cover_path, saved.cover_path);
        assert_eq!(std::fs::read_dir(&covers).unwrap().count(), 1);

        let cleared = clear_playlist_cover_inner(&db, "p").unwrap();
        assert_eq!(cleared.cover_path, None);
        assert_eq!(db.playlist("p").unwrap().unwrap().cover_path, None);
        assert_eq!(db.track("t").unwrap().unwrap().cover_path, None);
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn playlist_cover_rejects_non_images_and_missing_playlists() {
        use base64::Engine;
        let root = std::env::temp_dir().join(format!(
            "sonora-playlist-cover-invalid-{}",
            crate::util::new_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = Db::open(&root.join("library.redb")).unwrap();
        let source = CoverSource {
            url: None,
            image: Some(base64::engine::general_purpose::STANDARD.encode(b"not an image")),
        };
        assert!(set_playlist_cover_inner(&db, &root.join("covers"), "missing", source).is_err());
        let source = CoverSource {
            url: None,
            image: Some(base64::engine::general_purpose::STANDARD.encode(png_bytes())),
        };
        assert!(set_playlist_cover_inner(&db, &root.join("covers"), "missing", source).is_err());
        assert!(clear_playlist_cover_inner(&db, "missing").is_err());
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }
}
