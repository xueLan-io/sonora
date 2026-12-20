use crate::{error::{AppError, AppResult}, state::AppState};
use tauri::State;
use sonora_core::scene::{prepare_scene_sync, remove_scene_dir, SceneManifest};

/// 为一个 scene 壁纸准备运行时资源：解包到 data_dir/scenes/<id>/，写出 manifest.json 与纹理文件。
#[tauri::command]
pub async fn prepare_scene_wallpaper(
    folder: String,
    state: State<'_, AppState>,
) -> AppResult<SceneManifest> {
    let data_dir = state.data_dir.clone();
    // scenes 目录在 lib.rs 启动时已整体授权，这里无需逐文件 allow_file。
    tauri::async_runtime::spawn_blocking(move || prepare_scene_sync(&folder, &data_dir.to_string_lossy()))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 删除一个场景壁纸的解包目录；只允许删 `data/scenes` 下的**一级目录**。
/// 目录整体移入回收站（不可用时退回 data/.trash），源包仍在创意工坊，可重新导入。
#[tauri::command]
pub fn remove_scene_wallpaper(state: State<'_, AppState>, id: String) -> AppResult<()> {
    remove_scene_dir(&state.data_dir, &id).map_err(AppError::Other)
}
