//! 音频引擎：解码线程（生产者）+ cpal 输出回调（消费者）。
//!
//! 数据流：TrackPipeline（解码/重采样/变速） -> SPSC 环形缓冲 -> 输出回调（EQ/音量/AB 循环）
//! 引擎线程负责：命令处理、曲目队列与播放模式、交叉淡入混音、睡眠定时、状态广播。
//! 无输出设备时暂停并保留位置；虚拟消费线程只用于释放待重置的缓冲。
//!
//! 引擎实现按职责拆在 engine/ 下（session/queue/transport/state/run/render），
//! 本文件只保留模块声明与对外导出，crate::audio::X 的既有路径保持不变。

pub mod clip;
pub mod clip_preview;
pub mod decoder;
mod device_memory;
mod device_notify;
mod device_session;
pub mod diagnostics;
pub mod dsd;
pub mod eq;
pub mod fft;
pub mod fir;
pub mod format;
pub mod io_bridge;
pub mod keep_awake;
pub mod lossless;
mod listening;
#[cfg(windows)]
mod asio;
pub mod output;
pub mod output_stats;
pub mod pcm_format;
pub mod pipeline;
pub mod queue;
pub mod resampler;
pub mod shared;
mod state_delivery;
pub mod stretch;
pub mod workers;

pub use state_delivery::{desktop_interval_ms, DesktopRateGate};


mod engine;
pub use engine::{AudioEngine, EngineCommand, OutputConfig, OutputSwitch};
// 兄弟模块（experience / transition / device_session）原本直接依赖同模块内的 Engine
// 与 render 辅助函数；拆分后仍按 audio 层路径取，避免它们跟着改。
pub(in crate::audio) use engine::{build_renderer, make_rings};
pub(in crate::audio) use io_bridge::RingIo;

pub use io_bridge::OUT_RATE;
pub use shared::Shared;

