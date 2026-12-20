//! 缓存治理命令：实现已下沉到 `sonora_core::cache`（Slint 壳复用同一口径），
//! 这里只保留 Tauri 命令签名与启动回收入口。

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::state::{AppState, Settings};
pub use sonora_core::cache::sweep_covers;

#[tauri::command]
pub async fn cache_report(state: State<'_, AppState>) -> AppResult<sonora_core::cache::CacheReport> {
    let db = state.db.clone();
    let data_dir = state.data_dir.clone();
    let covers = state.covers_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let settings = Settings::load(&db);
        sonora_core::cache::build_report(&data_dir, &covers, &db, &settings)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

/// 清理指定项。按项独立执行，单项失败不影响其它项，失败原因回传给界面。
#[tauri::command]
pub async fn clean_cache(
    state: State<'_, AppState>,
    jobs: State<'_, crate::commands::video_compat::VideoJobs>,
    items: Vec<String>,
) -> AppResult<sonora_core::cache::CleanResult> {
    if items.is_empty() {
        return Err(AppError::Invalid("请先选择要清理的缓存".into()));
    }
    let db = state.db.clone();
    let data_dir = state.data_dir.clone();
    let covers = state.covers_dir.clone();
    let video_busy = jobs.active();
    tauri::async_runtime::spawn_blocking(move || {
        let settings = Settings::load(&db);
        sonora_core::cache::clean_items(&data_dir, &covers, &db, &settings, &items, video_busy)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}
