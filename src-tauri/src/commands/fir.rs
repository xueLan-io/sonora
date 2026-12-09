//! 卷积校正（FIR）命令：选择脉冲响应、启用与关闭。
//!
//! 文件解析与重采样在阻塞线程完成；引擎侧的挂载/换系数走 `EngineCommand::SetFir`，
//! 设置持久化复用设置页的 `commit_patch`（同一把设置锁、同一条广播）。
use std::path::PathBuf;
use std::sync::Arc;

use tauri::{Manager, State};

use crate::audio::fir::FirSource;
use crate::audio::EngineCommand;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

/// 单个脉冲响应文件上限：131072 抽头 × 8 声道 32 位浮点约 4 MB，留足余量。
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// 选择脉冲响应文件并立即启用；用户取消返回 None。
#[tauri::command]
pub async fn pick_fir_correction(
    app: tauri::AppHandle,
    purpose: Option<String>,
) -> AppResult<Option<serde_json::Value>> {
    let db = app.state::<AppState>().db.clone();
    let purpose =
        crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::FIR_CORRECTION);
    let Some(path) = rfd_pick(&db, &purpose) else {
        return Ok(None);
    };
    let path = path.to_string_lossy().to_string();
    tauri::async_runtime::spawn_blocking(move || enable(&app, path))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
        .map(Some)
}

fn rfd_pick(db: &crate::db::Db, purpose: &str) -> Option<std::path::PathBuf> {
    let path = crate::dialog_dirs::dialog(db, purpose)
        .set_title("选择卷积校正脉冲响应")
        .add_filter("脉冲响应 WAV", &["wav"])
        .pick_file()?;
    crate::dialog_dirs::remember(db, purpose, &path);
    Some(path)
}

/// 按路径启用卷积校正（设置页恢复上次选择时也走这里）。
#[tauri::command]
pub async fn apply_fir_correction(
    app: tauri::AppHandle,
    path: String,
) -> AppResult<serde_json::Value> {
    tauri::async_runtime::spawn_blocking(move || enable(&app, path))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 关闭卷积校正：引擎重建管线并回到直通，设置里保留文件路径方便下次再开。
#[tauri::command]
pub async fn clear_fir_correction(app: tauri::AppHandle) -> AppResult<()> {
    let state = app.state::<AppState>();
    state.engine.send(EngineCommand::SetFir(None));
    crate::commands::settings::commit_patch(
        &app,
        serde_json::json!({"fir_enabled": false}),
    )
    .map(|_| ())
}

fn enable(app: &tauri::AppHandle, path: String) -> AppResult<serde_json::Value> {
    let metadata = std::fs::metadata(&path)
        .map_err(|e| AppError::Invalid(format!("无法读取脉冲响应：{e}")))?;
    if metadata.len() > MAX_BYTES {
        return Err(AppError::Invalid("脉冲响应文件过大（最多 64 MB）".into()));
    }
    let source = FirSource::load(&PathBuf::from(&path)).map_err(AppError::Invalid)?;
    let out_rate = app
        .state::<AppState>()
        .engine
        .state
        .lock()
        .map(|state| state.output_rate)
        .unwrap_or(48_000)
        .max(8_000);
    let summary = serde_json::to_value(source.summary(out_rate))
        .map_err(|e| AppError::Other(e.to_string()))?;
    app.state::<AppState>()
        .engine
        .send(EngineCommand::SetFir(Some(Arc::new(source))));
    crate::commands::settings::commit_patch(
        app,
        serde_json::json!({"fir_enabled": true, "fir_path": path}),
    )?;
    Ok(summary)
}

/// 当前启用状态（供设置页首次渲染，不必等播放状态广播）。
#[tauri::command]
pub async fn fir_correction_status(
    state: State<'_, AppState>,
) -> AppResult<Option<serde_json::Value>> {
    let current = state
        .engine
        .state
        .lock()
        .map(|state| (state.output_rate, state.fir.clone()))
        .unwrap_or((48_000, None));
    match current.1 {
        Some(summary) => Ok(serde_json::to_value(summary).ok()),
        None => Ok(None),
    }
}
