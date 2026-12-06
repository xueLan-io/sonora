//! 元数据命令：标签读取/写回、评分与播放统计。

use std::collections::HashMap;

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::library::tags::{ParsedTrack, TagEdit};
use crate::library::{self, tags};
use crate::models::{ArtistMeta, Track, TrackStats};
use crate::state::AppState;

/// 读取曲目的完整标签（编辑对话框用）
#[tauri::command]
pub async fn get_tags(state: State<'_, AppState>, id: String) -> AppResult<ParsedTrack> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound(format!("曲目不存在: {id}")))?;
        tags::parse_file(&PathBuf::from(&track.path)).map_err(AppError::Decode)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 写回标签并刷新资料库记录
#[tauri::command]
pub async fn write_tags(state: State<'_, AppState>, id: String, edit: TagEdit) -> AppResult<Track> {
    let db = state.db.clone();
    let covers = state.covers_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound(format!("曲目不存在: {id}")))?;
        tags::write_tags(&PathBuf::from(&track.path), &edit).map_err(AppError::Decode)?;
        library::rescan_track(&db, &id, &covers)?
            .ok_or_else(|| AppError::NotFound(format!("曲目不存在: {id}")))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 设置评分（0-5）
#[tauri::command]
pub async fn set_rating(
    state: State<'_, AppState>,
    id: String,
    rating: u8,
) -> AppResult<TrackStats> {
    if rating > 5 {
        return Err(AppError::Invalid("评分范围 0~5".into()));
    }
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.update_stats(&id, |s| s.rating = rating))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

// ---------- 歌手资料 ----------

fn artist_key(name: &str) -> String {
    name.trim().to_lowercase()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 读取歌手简介等附加资料（键为小写歌手名）。
#[tauri::command]
pub async fn get_artist_meta(
    state: State<'_, AppState>,
    name: String,
) -> AppResult<Option<ArtistMeta>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(json) = db.get_artist_meta(&artist_key(&name))? else {
            return Ok(None);
        };
        Ok(serde_json::from_str(&json).ok())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 保存歌手简介（手动编辑）。
#[tauri::command]
pub async fn set_artist_meta(
    state: State<'_, AppState>,
    name: String,
    bio: String,
) -> AppResult<ArtistMeta> {
    let key = artist_key(&name);
    if key.is_empty() || key.chars().count() > 120 {
        return Err(AppError::Invalid("歌手名无效".into()));
    }
    if bio.chars().count() > 20_000 {
        return Err(AppError::Invalid("简介过长（上限 2 万字）".into()));
    }
    let db = state.db.clone();
    let meta = ArtistMeta {
        bio: bio.trim().to_string(),
        source: Some("手动编辑".into()),
        updated_at: now_ms(),
    };
    tauri::async_runtime::spawn_blocking(move || {
        db.set_artist_meta(
            &key,
            &serde_json::to_string(&meta).map_err(|e| AppError::Other(e.to_string()))?,
        )?;
        Ok(meta)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 在线获取歌手简介：需要具备 artist_info 能力的扩展插件；
/// 资料同样落库，与手动编辑共用存储。
#[tauri::command]
pub async fn fetch_artist_info(
    state: State<'_, AppState>,
    name: String,
) -> AppResult<ArtistMeta> {
    let key = artist_key(&name);
    if key.is_empty() {
        return Err(AppError::Invalid("歌手名无效".into()));
    }
    let db = state.db.clone();
    // 插件内部是带超时的阻塞网络调用；放到工作线程，避免占用 tokio worker 卡住界面。
    let plugin_name = name.clone();
    let fetched = tauri::async_runtime::spawn_blocking(move || {
        crate::plugins::artist_info(&plugin_name)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
    .map_err(AppError::Other)?
    .ok_or_else(|| AppError::NotFound("当前没有插件支持歌手信息查询".into()))?;
    let meta = ArtistMeta {
        bio: fetched.bio.trim().to_string(),
        source: fetched.source.or_else(|| Some("在线获取".into())),
        updated_at: now_ms(),
    };
    tauri::async_runtime::spawn_blocking(move || {
        db.set_artist_meta(
            &key,
            &serde_json::to_string(&meta).map_err(|e| AppError::Other(e.to_string()))?,
        )?;
        Ok(meta)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 单曲统计
#[tauri::command]
pub async fn set_favorite(
    state: State<'_, AppState>,
    id: String,
    favorite: bool,
) -> AppResult<TrackStats> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.update_stats(&id, |s| s.favorite = favorite))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 批量收藏/取消收藏结果：成功项带最新统计，失败项带原因
#[derive(serde::Serialize, Clone, Debug)]
pub struct BatchFavoriteOk {
    pub id: String,
    pub stats: TrackStats,
}
#[derive(serde::Serialize, Clone, Debug)]
pub struct BatchFavoriteFailed {
    pub id: String,
    pub error: String,
}
#[derive(serde::Serialize, Clone, Debug)]
pub struct BatchFavoriteResult {
    pub succeeded: Vec<BatchFavoriteOk>,
    pub failed: Vec<BatchFavoriteFailed>,
}

/// 批量写入核心逻辑（命令与测试共用）：单项失败不中断剩余项
pub fn set_favorites_batch_inner(
    db: &crate::db::Db,
    ids: &[String],
    favorite: bool,
) -> BatchFavoriteResult {
    let mut succeeded = Vec::new();
    let mut failed = Vec::new();
    for id in ids {
        match db.update_stats(id, |s| s.favorite = favorite) {
            Ok(stats) => succeeded.push(BatchFavoriteOk { id: id.clone(), stats }),
            Err(e) => failed.push(BatchFavoriteFailed {
                id: id.clone(),
                error: e.to_string(),
            }),
        }
    }
    BatchFavoriteResult { succeeded, failed }
}

/// 批量收藏/取消收藏：一次命令完成全部写入，前端据结果做部分失败汇总
#[tauri::command]
pub async fn set_favorites_batch(
    state: State<'_, AppState>,
    ids: Vec<String>,
    favorite: bool,
) -> AppResult<BatchFavoriteResult> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || set_favorites_batch_inner(&db, &ids, favorite))
        .await
        .map_err(|e| AppError::Other(e.to_string()))
}

/// 单曲统计
#[tauri::command]
pub async fn get_stats(state: State<'_, AppState>, id: String) -> AppResult<TrackStats> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.stats(&id))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 全部统计（智能歌单与列表展示用）
#[tauri::command]
pub async fn get_all_stats(state: State<'_, AppState>) -> AppResult<HashMap<String, TrackStats>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.all_stats())
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::set_favorites_batch_inner;

    #[test]
    fn batch_favorites_writes_all_and_aggregates_results() {
        let dir =
            std::env::temp_dir().join(format!("sonora-batch-fav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Db::open(&dir.join("lib.redb")).unwrap();
        // 写入两条曲目记录，使统计有对应的曲目
        for (id, title) in [("t1", "第一首"), ("t2", "第二首")] {
            let mut track = crate::models::Track::default();
            track.id = id.into();
            track.title = title.into();
            track.path = format!("C:/fixture/{id}.flac");
            track.supported = true;
            db.upsert_track(&track).unwrap();
        }
        let result = set_favorites_batch_inner(
            &db,
            &["t1".into(), "t2".into()],
            true,
        );
        assert_eq!(result.succeeded.len(), 2);
        assert!(result.failed.is_empty());
        assert!(result.succeeded.iter().all(|ok| ok.stats.favorite));
        let stats = db.all_stats().unwrap();
        assert!(stats.get("t1").unwrap().favorite && stats.get("t2").unwrap().favorite);
        // 取消收藏同样批量生效
        let result = set_favorites_batch_inner(
            &db,
            &["t1".into(), "t2".into()],
            false,
        );
        assert_eq!(result.succeeded.len(), 2);
        assert!(result.succeeded.iter().all(|ok| !ok.stats.favorite));
        std::fs::remove_dir_all(&dir).ok();
    }
}

use std::path::PathBuf;
