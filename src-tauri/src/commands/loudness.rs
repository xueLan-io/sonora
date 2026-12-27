//! 响度分析命令：为缺少 ReplayGain/R128 标签的曲目补算 EBU R128 实测响度。
//! 复用扫描进度（`kind = "loudness"`）与 `cancel_scan` 取消通道。

use std::sync::atomic::Ordering;

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::library::loudness::{self, LoudnessScanReport, LoudnessStatus};
use crate::state::AppState;

/// 响度数据覆盖情况（不触发测量）；读库与文件状态放后台线程，避免设置页卡顿。
#[tauri::command]
pub async fn get_loudness_status(state: State<'_, AppState>) -> AppResult<LoudnessStatus> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || loudness::status(&db))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 扫描并测量缺失响度的曲目；可在进度浮层取消，已测得部分保留。
#[tauri::command]
pub async fn scan_loudness(state: State<'_, AppState>) -> AppResult<LoudnessScanReport> {
    {
        let mut progress = state
            .scan_progress
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        if progress.active {
            return Err(AppError::Invalid(
                "已有扫描任务正在进行，请等待其结束".into(),
            ));
        }
        if state.scan_cancel.load(Ordering::Relaxed) {
            return Err(AppError::Invalid("正在取消上一个任务，请稍后再试".into()));
        }
        progress.active = true;
        progress.kind = "loudness".into();
        progress.done = 0;
        progress.total = 0;
        progress.current = "准备响度分析…".into();
        progress.cancelling = false;
    }
    let db = state.db.clone();
    let progress = state.scan_progress.clone();
    let cancel = state.scan_cancel.clone();
    let cancel_task = cancel.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let on_progress = |done: usize, total: usize, current: &str| {
            if let Ok(mut p) = progress.lock() {
                p.active = true;
                p.kind = "loudness".into();
                p.done = done;
                p.total = total;
                p.current = current.to_string();
            }
        };
        loudness::scan_missing(&db, &cancel_task, &on_progress)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()));
    // 无论成功、失败还是任务异常，都复位取消标志与进度，下一次任务从干净状态开始
    cancel.store(false, Ordering::Relaxed);
    if let Ok(mut p) = state.scan_progress.lock() {
        p.active = false;
        p.cancelling = false;
    }
    outcome?
}
