//! 引擎与音频回调共享的实时参数（全部原子操作，音频回调中无锁读取）。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8};
use std::sync::Mutex;

/// 频谱条数（与 fft 模块一致）
pub const SPECTRUM_LEN: usize = crate::audio::fft::SPECTRUM_BARS;

/// 设备接入策略（设置 `device_switch_policy` 的运行时镜像）：
/// 0 = smart（记忆中的设备自动接管）、1 = always（新设备即插即用）、2 = manual。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceSwitchPolicy {
    Smart,
    Always,
    Manual,
}
impl DeviceSwitchPolicy {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Always,
            2 => Self::Manual,
            _ => Self::Smart,
        }
    }
    /// 设置里的字符串值 → 运行时枚举（未知值回退 smart）。
    pub fn parse(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "manual" => Self::Manual,
            _ => Self::Smart,
        }
    }
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Smart => 0,
            Self::Always => 1,
            Self::Manual => 2,
        }
    }
}

pub struct Shared {
    pub volume: AtomicU32, // f32 位
    pub muted: AtomicBool,
    pub playing: AtomicBool,
    /// Producer expects further music data; false during reset and normal EOF.
    pub audio_expected: AtomicBool,
    pub speed: AtomicU64,          // f64 位
    pub eq_gains: [AtomicU32; 10], // f32 位（dB）
    pub eq_enabled: AtomicBool,
    /// 回调收到后：排空环形缓冲（并按需重置 consumed_frames）
    pub flush: AtomicBool,
    pub flushing: AtomicBool,
    pub reset_pending: AtomicBool,
    pub reset_frames: AtomicU64,
    /// 淡出挂起：回调先把残余数据按斜坡拉到静音，再处理 flush/停止供数
    /// （切歌、暂停、seek、停止时由引擎置位，防爆音）
    pub pause_fade: AtomicBool,
    /// ReplayGain 线性增益系数（f32 位；1.0 = 不调整），由引擎按曲目换算
    pub replay_gain: AtomicU32,
    /// 响度均衡开关（设置同步；关闭时增益链跳过 RG 系数）
    pub replay_gain_enabled: AtomicBool,
    /// 当前曲目已播放帧数（输出域，由回调维护）
    pub consumed_frames: AtomicU64,
    /// AB 循环（毫秒，0 表示未设置）
    pub ab_a: AtomicU64,
    pub ab_b: AtomicU64,
    /// AB 循环触发的 seek 目标（毫秒，0 = 无）
    pub ab_seek: AtomicU64,
    /// 睡眠淡出起始时间（unix 毫秒，0 = 无）
    pub sleep_fade_start: AtomicU64,
    pub viz_enabled: AtomicBool,
    /// 设备接入策略（命令层在设置变更时更新，引擎巡检时读取）
    pub device_switch_policy: AtomicU8,
    /// 声道映射策略（设置 `channel_mapping` 的运行时镜像，见 `format::MappingPolicy`）
    pub channel_mapping: AtomicU8,
    /// 禁止独占自动降级/让出到共享模式（命令层实时写入，引擎所有自动切换路径读取）
    pub exclusive_auto_switch_disabled: AtomicBool,
    /// 最新频谱（可视化线程写入，前端轮询读取）
    pub spectrum: Mutex<Vec<f32>>,
}

impl Shared {
    pub fn new() -> Self {
        Self {
            volume: AtomicU32::new(0.8f32.to_bits()),
            muted: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            audio_expected: AtomicBool::new(false),
            speed: AtomicU64::new(1.0f64.to_bits()),
            eq_gains: std::array::from_fn(|_| AtomicU32::new(0.0f32.to_bits())),
            eq_enabled: AtomicBool::new(true),
            flush: AtomicBool::new(false),
            flushing: AtomicBool::new(false),
            reset_pending: AtomicBool::new(false),
            reset_frames: AtomicU64::new(0),
            pause_fade: AtomicBool::new(false),
            replay_gain: AtomicU32::new(1.0f32.to_bits()),
            replay_gain_enabled: AtomicBool::new(true),
            consumed_frames: AtomicU64::new(0),
            ab_a: AtomicU64::new(0),
            ab_b: AtomicU64::new(0),
            ab_seek: AtomicU64::new(0),
            sleep_fade_start: AtomicU64::new(0),
            viz_enabled: AtomicBool::new(true),
            device_switch_policy: AtomicU8::new(DeviceSwitchPolicy::Smart.as_u8()),
            channel_mapping: AtomicU8::new(crate::audio::format::MappingPolicy::Auto.as_u8()),
            exclusive_auto_switch_disabled: AtomicBool::new(false),
            spectrum: Mutex::new(vec![0.0; SPECTRUM_LEN]),
        }
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}
