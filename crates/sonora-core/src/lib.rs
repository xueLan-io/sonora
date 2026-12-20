//! 声屿 Sonora 业务内核。
//!
//! 这里只放与 UI 框架无关的逻辑：音频引擎、曲库/数据库、歌词、投送、标签工具……
//! 旧 Tauri 壳与新的 Slint 壳都依赖本 crate，绝不反向依赖。

pub mod audio;
pub mod cache;
pub mod db;
pub mod decrypt;
pub mod dialog_dirs;
pub mod dlnacast;
pub mod eq_profiles;
pub mod error;
pub mod events;
pub mod library;
pub mod lyrics;
pub mod media_compat;
pub mod scene;
pub mod metadata_jobs;
pub mod models;
pub mod plugins;
pub mod smart;
pub mod state;
pub mod tag_tools;
pub mod util;
pub mod video;
pub mod video_settings;

pub use events::Sink;
