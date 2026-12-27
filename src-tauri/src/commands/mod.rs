//! Tauri 命令层：按领域拆分为 library / playback / playlists / lyrics / metadata / network / settings。

pub mod appearance;
pub mod cache;
pub mod clipping;
pub mod covers;
pub mod decrypt;
pub mod desktop_lyrics;
pub mod eq;
pub mod exports;
pub mod fir;
pub mod library;
pub mod lyrics;
pub mod loudness;
pub mod media;
pub mod metadata;
pub mod metadata_batch;
pub mod network;
pub mod playback;
pub mod playlists;
pub mod scene;
pub mod settings;

use crate::error::AppError;

/// 从设置里读取 SMB 凭据的环境变量名（不在代码中保存任何凭据字面量）
pub fn credential_from_env(var_name: &str) -> Option<String> {
    let v = std::env::var(var_name).ok()?;
    if v.trim().is_empty() {
        None
    } else {
        Some(v)
    }
}

/// 统一的参数校验错误
#[allow(dead_code)]
pub fn invalid(msg: impl Into<String>) -> AppError {
    AppError::Invalid(msg.into())
}
pub mod integration;
pub mod video;
pub mod video_compat;
pub mod video_shell;
pub mod wallpaper;
