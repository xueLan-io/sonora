//! 播放列表命令：普通歌单 CRUD/排序/增删曲目，智能歌单创建与规则预览。

use std::collections::HashMap;

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::models::{Playlist, SmartRule, TrackStats};
use crate::smart;
use crate::state::AppState;
use crate::util;

#[tauri::command]
pub async fn get_playlists(state: State<'_, AppState>) -> AppResult<Vec<Playlist>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.resolved_playlists())
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn get_playlist(state: State<'_, AppState>, id: String) -> AppResult<Option<Playlist>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.resolved_playlist(&id))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn create_playlist(state: State<'_, AppState>, name: String) -> AppResult<Playlist> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::Invalid("歌单名不能为空".into()));
    }
    let pl = Playlist {
        id: util::new_id(),
        name,
        description: String::new(),
        tags: Vec::new(),
        pinned_track_ids: Vec::new(),
        excluded_track_ids: Vec::new(),
        track_ids: Vec::new(),
        created: util::now_unix(),
        is_smart: false,
        rule: None,
        cover_path: None,
        cover_track_id: None,
    };
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        db.upsert_playlist(&pl)?;
        db.resolve_playlist(pl)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn create_smart_playlist(
    state: State<'_, AppState>,
    name: String,
    rule: SmartRule,
) -> AppResult<Playlist> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::Invalid("歌单名不能为空".into()));
    }
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let tracks = db.all_tracks()?;
        let stats = db.all_stats()?;
        let ids = smart::evaluate(&rule, &tracks, &stats);
        let pl = Playlist {
            id: util::new_id(),
            name,
            description: String::new(),
            tags: Vec::new(),
            pinned_track_ids: Vec::new(),
            excluded_track_ids: Vec::new(),
            track_ids: ids,
            created: util::now_unix(),
            is_smart: true,
            rule: Some(rule),
            cover_path: None,
            cover_track_id: None,
        };
        db.upsert_playlist(&pl)?;
        db.resolve_playlist(pl)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 重新计算智能歌单内容
#[tauri::command]
pub async fn refresh_smart_playlist(state: State<'_, AppState>, id: String) -> AppResult<Playlist> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(pl) = db.playlist(&id)? else {
            return Err(AppError::NotFound(format!("歌单不存在: {id}")));
        };
        if !pl.is_smart || pl.rule.is_none() {
            return Err(AppError::Invalid("不是智能歌单".into()));
        }
        db.resolve_playlist(pl)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 规则预览：返回匹配的曲目 ID
#[tauri::command]
pub async fn preview_smart_rule(
    state: State<'_, AppState>,
    rule: SmartRule,
) -> AppResult<Vec<String>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let tracks = db.all_tracks()?;
        let stats: HashMap<String, TrackStats> = db.all_stats()?;
        Ok(smart::evaluate(&rule, &tracks, &stats))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 规则的人类可读描述（歌单卡片展示）
#[tauri::command]
pub fn describe_smart_rule(rule: SmartRule) -> String {
    smart::describe(&rule)
}

#[tauri::command]
pub async fn rename_playlist(
    state: State<'_, AppState>,
    id: String,
    name: String,
) -> AppResult<Playlist> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::Invalid("歌单名不能为空".into()));
    }
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(mut pl) = db.playlist(&id)? else {
            return Err(AppError::NotFound(format!("歌单不存在: {id}")));
        };
        pl.name = name;
        db.upsert_playlist(&pl)?;
        db.resolve_playlist(pl)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn delete_playlist(state: State<'_, AppState>, id: String) -> AppResult<()> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.delete_playlist(&id))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn edit_playlist(
    state: State<'_, AppState>,
    id: String,
    name: String,
    description: String,
    tags: Vec<String>,
) -> AppResult<Playlist> {
    let name = name.trim().to_string();
    if name.is_empty()
        || name.chars().count() > 100
        || description.chars().count() > 2000
        || tags.len() > 10
        || tags.iter().any(|t| t.chars().count() > 30)
    {
        return Err(AppError::Invalid(
            "名称最多 100 字，简介最多 2000 字，标签最多 10 个且各不超过 30 字".into(),
        ));
    }
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut pl = db
            .playlist(&id)?
            .ok_or_else(|| AppError::NotFound("歌单不存在".into()))?;
        pl.name = name;
        pl.description = description.trim().into();
        let mut seen = std::collections::HashSet::new();
        pl.tags = tags
            .into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty() && seen.insert(t.clone()))
            .collect();
        db.upsert_playlist(&pl)?;
        db.resolve_playlist(pl)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 添加曲目到歌单末尾
#[tauri::command]
pub async fn add_to_playlist(
    state: State<'_, AppState>,
    id: String,
    track_ids: Vec<String>,
) -> AppResult<Playlist> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.edit_playlist_members(&id, &track_ids, true))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 从歌单移除指定曲目
#[tauri::command]
pub async fn remove_from_playlist(
    state: State<'_, AppState>,
    id: String,
    track_ids: Vec<String>,
) -> AppResult<Playlist> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.edit_playlist_members(&id, &track_ids, false))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 拖拽排序：把 from 位置的曲目移到 to 位置
#[tauri::command]
pub async fn reorder_playlist(
    state: State<'_, AppState>,
    id: String,
    from: usize,
    to: usize,
) -> AppResult<Playlist> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(mut pl) = db.playlist(&id)? else {
            return Err(AppError::NotFound(format!("歌单不存在: {id}")));
        };
        if pl.is_smart {
            return Err(AppError::Invalid("智能歌单不可手动编辑".into()));
        }
        let len = pl.track_ids.len();
        if from >= len || to >= len {
            return Err(AppError::Invalid("排序索引越界".into()));
        }
        let item = pl.track_ids.remove(from);
        pl.track_ids.insert(to, item);
        db.upsert_playlist(&pl)?;
        db.resolve_playlist(pl)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 清空歌单（保留歌单本身）
#[tauri::command]
pub async fn clear_playlist(state: State<'_, AppState>, id: String) -> AppResult<Playlist> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(mut pl) = db.playlist(&id)? else {
            return Err(AppError::NotFound(format!("歌单不存在: {id}")));
        };
        if pl.is_smart {
            return Err(AppError::Invalid("智能歌单不可手动编辑".into()));
        }
        pl.track_ids.clear();
        db.upsert_playlist(&pl)?;
        db.resolve_playlist(pl)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
