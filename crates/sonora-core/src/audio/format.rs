//! 输出计划：把「固定立体声 48k」收成一处。
//!
//! 0.6.0-c 之前，输出形状散落在 `output.rs` 的 `OUT_CHANNELS=2` /
//! `OUT_SAMPLE_RATE=48000`、`pcm_format.rs` 的 `block_align()=bits/8*2` 与恒为 3
//! 的 channel mask、`pipeline.rs` 的「>2 声道直接报错」里。这里给出唯一的
//! 事实来源，后续多声道直达、卷积 FIR 的延迟补偿、DoP 直通都挂在这上面。
//!
//! 只定义形状与转换，不碰设备枚举：设备能力如何协商仍由 `output.rs` 决定。

use crate::audio::pcm_format::PcmFormat;

/// WAVEFORMATEXTENSIBLE 的通道顺序是固定的，UI 与下混矩阵都依赖它。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeakerLayout {
    Mono,
    Stereo,
    Surround51,
    Surround71,
}

impl SpeakerLayout {
    pub const fn channels(self) -> u16 {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
            Self::Surround51 => 6,
            Self::Surround71 => 8,
        }
    }

    /// `dwChannelMask`，位定义见 WAVE 规范（FL=0x1、FR=0x2、FC=0x4、LFE=0x8、
    /// BL=0x10、BR=0x20、SL=0x200、SR=0x400）。
    pub const fn mask(self) -> u32 {
        match self {
            Self::Mono => 0x4,
            Self::Stereo => 0x3,
            Self::Surround51 => 0x3f,
            Self::Surround71 => 0x63f,
        }
    }

    pub fn from_channels(channels: u16) -> Option<Self> {
        match channels {
            1 => Some(Self::Mono),
            2 => Some(Self::Stereo),
            6 => Some(Self::Surround51),
            8 => Some(Self::Surround71),
            _ => None,
        }
    }

    /// 设备只报 mask 但通道数缺失时用。
    pub fn from_mask(mask: u32) -> Option<Self> {
        match mask {
            0x4 => Some(Self::Mono),
            0x3 => Some(Self::Stereo),
            0x3f => Some(Self::Surround51),
            0x63f => Some(Self::Surround71),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mono => "单声道",
            Self::Stereo => "立体声",
            Self::Surround51 => "5.1",
            Self::Surround71 => "7.1",
        }
    }
}

/// 一次输出协商的结果。引擎按它产出交错帧，后端按它开流。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputPlan {
    pub layout: SpeakerLayout,
    /// 实际输出采样率。独占时可以是源采样率，共享时由混音器决定。
    pub rate: u32,
    pub format: PcmFormat,
    /// 多声道直达只在独占下成立：共享模式会被 Windows 混音器折成立体声。
    pub exclusive: bool,
    /// FIR / DoP 引入的额外延迟（帧）。播放时钟与歌词回跟都要减掉它。
    pub latency_frames: u32,
    /// DSD 直通：绕过 EQ / 音量 / 淡入淡出，最低 8 位是 DoP 标记。
    pub passthrough: bool,
}

impl OutputPlan {
    pub const fn channels(&self) -> u16 {
        self.layout.channels()
    }

    /// 一帧（所有声道的全部样本）占多少字节。
    pub const fn block_align(&self) -> usize {
        self.format.container_bits as usize / 8 * self.channels() as usize
    }

    pub fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "layout": self.layout.label(),
            "channels": self.channels(),
            "channel_mask": self.layout.mask(),
            "rate": self.rate,
            "exclusive": self.exclusive,
            "latency_frames": self.latency_frames,
            "passthrough": self.passthrough,
            "format": self.format.description(self.layout),
        })
    }

    /// 共享模式的默认计划：立体声、floating point、无附加延迟。
    pub const fn shared_stereo(rate: u32) -> Self {
        Self {
            layout: SpeakerLayout::Stereo,
            rate,
            format: PcmFormat {
                float: true,
                container_bits: 32,
                valid_bits: 32,
                extensible: false,
            },
            exclusive: false,
            latency_frames: 0,
            passthrough: false,
        }
    }
}

/// 判定源与设备声道关系的三档策略（对应设置里的「声道映射」）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MappingPolicy {
    /// 源与设备同布局直达；源多则下混，源单声道则复制。
    Auto,
    /// 一律折到立体声。
    Stereo,
}

impl MappingPolicy {
    pub fn from_setting(value: &str) -> Self {
        match value {
            "stereo" => Self::Stereo,
            _ => Self::Auto,
        }
    }

    /// 运行时镜像（`Shared.channel_mapping`）：0 = auto，1 = stereo。
    pub fn as_u8(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Stereo => 1,
        }
    }

    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Stereo,
            _ => Self::Auto,
        }
    }
}

/// 目标布局：按策略推导，不做上混（计划里明确不做）。
pub fn target_layout(source: SpeakerLayout, device: SpeakerLayout, policy: MappingPolicy) -> SpeakerLayout {
    match policy {
        MappingPolicy::Stereo => SpeakerLayout::Stereo,
        MappingPolicy::Auto => {
            if device.channels() <= source.channels() {
                device
            } else {
                source
            }
        }
    }
}

/// LFE 并入前置时的线性增益：−15 dB。
pub const LFE_TO_FRONT_GAIN: f32 = 0.177_827_94;
/// 中置/环绕到前置的 ITU-R BS.775 系数。
const BS775_SIDE: f32 = 0.707_106_77;

/// 把一帧从 `source` 折到 `target`，写进 `out`（长度必须等于目标声道数）。
///
/// - 同布局：原样拷贝（直达，不乘任何系数）；
/// - 单声道源：复制到每个目标声道，不做 −3 dB，否则「只有左声道有声」的
///   老问题会换成「比原来小 3 dB」；
/// - 多声道源 → 更少声道：按 BS.775 下混，再按系数平方和的平方根归一，
///   避免各声道相关时叠加削波；
/// - 不做上混：目标声道更多时只填前置两个，其余留 0。
pub fn downmix(frame: &[f32], source: SpeakerLayout, target: SpeakerLayout, lfe_to_front: bool, out: &mut [f32]) {
    let dst = target.channels() as usize;
    debug_assert_eq!(out.len(), dst);
    let src = source.channels() as usize;
    debug_assert!(frame.len() >= src);

    if source == target {
        out[..dst].copy_from_slice(&frame[..src]);
        return;
    }

    if source == SpeakerLayout::Mono {
        out[..dst].fill(frame[0]);
        return;
    }

    // 只有「降到立体声 / 单声道」这一路需要矩阵；其余按前置抽取。
    match (source, target) {
        (SpeakerLayout::Surround51, SpeakerLayout::Stereo) | (SpeakerLayout::Surround71, SpeakerLayout::Stereo) => {
            let (l, r, c) = (frame[0], frame[1], frame[2]);
            let lfe = if lfe_to_front { frame[3] * LFE_TO_FRONT_GAIN } else { 0.0 };
            // 5.1: FL FR FC LFE BL BR；7.1 再跟 SL SR
            let (bl, br) = (frame[4], frame[5]);
            let (sl, sr) = if source == SpeakerLayout::Surround71 { (frame[6], frame[7]) } else { (0.0, 0.0) };
            let left = l + BS775_SIDE * c + BS775_SIDE * bl + BS775_SIDE * sl + lfe;
            let right = r + BS775_SIDE * c + BS775_SIDE * br + BS775_SIDE * sr + lfe;
            // 相关信号最坏叠加是系数和；按平方和归一保守但不改变单声道听感。
            let norm = normalization(source, target);
            out[0] = left * norm;
            out[1] = right * norm;
        }
        (_, SpeakerLayout::Stereo) => {
            out[0] = frame[0];
            out[1] = frame[1];
        }
        (_, SpeakerLayout::Mono) => {
            out[0] = (frame[0] + frame[1]) * 0.5;
        }
        _ => {
            out.fill(0.0);
            out[0] = frame[0];
            if dst > 1 {
                out[1] = frame[1];
            }
        }
    }
}

/// 下混归一系数：二维到立体声时系数和 = 1 + 0.707*3 ≈ 3.12，平方和 ≈ 2，
/// 取 1/sqrt(2) 让不相关内容能量守恒。7.1 多两路环绕，平方和 3，取 1/sqrt(3)。
fn normalization(source: SpeakerLayout, target: SpeakerLayout) -> f32 {
    if target != SpeakerLayout::Stereo {
        return 1.0;
    }
    match source {
        SpeakerLayout::Surround51 => 1.0 / 2f32.sqrt(),
        SpeakerLayout::Surround71 => 1.0 / 3f32.sqrt(),
        _ => 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_counts_and_masks_match_wave_spec() {
        for layout in [SpeakerLayout::Mono, SpeakerLayout::Stereo, SpeakerLayout::Surround51, SpeakerLayout::Surround71] {
            assert_eq!(SpeakerLayout::from_channels(layout.channels()), Some(layout));
            assert_eq!(SpeakerLayout::from_mask(layout.mask()), Some(layout));
        }
        assert_eq!(SpeakerLayout::from_channels(4), None);
        assert_eq!(SpeakerLayout::from_mask(0), None);
    }

    #[test]
    fn plan_block_align_scales_with_channels() {
        let base = OutputPlan {
            layout: SpeakerLayout::Stereo,
            rate: 48_000,
            format: PcmFormat::pcm(16, 16, false),
            exclusive: false,
            latency_frames: 0,
            passthrough: false,
        };
        assert_eq!(base.block_align(), 4);
        let surround = OutputPlan { layout: SpeakerLayout::Surround51, ..base };
        assert_eq!(surround.block_align(), 12);
        assert_eq!(surround.channels(), 6);
    }

    #[test]
    fn same_layout_is_bit_exact_passthrough() {
        let frame = [0.1, -0.2, 0.3, -0.4, 0.5, -0.6];
        let mut out = [9.0f32; 6];
        downmix(&frame, SpeakerLayout::Surround51, SpeakerLayout::Surround51, true, &mut out);
        assert_eq!(out, frame, "直达不能乘任何系数");
    }

    #[test]
    fn mono_source_fills_every_target_channel_without_attenuation() {
        for target in [SpeakerLayout::Stereo, SpeakerLayout::Surround51, SpeakerLayout::Surround71] {
            let mut out = vec![0.0f32; target.channels() as usize];
            downmix(&[0.5], SpeakerLayout::Mono, target, false, &mut out);
            assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6), "{target:?} 应全通道复制且不衰减");
        }
    }

    #[test]
    fn center_only_source_is_equal_in_both_stereo_channels() {
        // 只有中置有声：左右必须相等，这是「只有一边有声」的回归测试。
        let frame = [0.0, 0.0, 0.8, 0.0, 0.0, 0.0];
        let mut out = [0.0f32; 2];
        downmix(&frame, SpeakerLayout::Surround51, SpeakerLayout::Stereo, false, &mut out);
        assert!((out[0] - out[1]).abs() < 1e-6, "左 {} 右 {}", out[0], out[1]);
        assert!(out[0] > 0.0);
    }

    #[test]
    fn downmix_uses_bs775_coefficients_and_energy_normalization() {
        // 直接验证矩阵系数，避免用统计近似掩盖错误：
        // norm = 1/√2 ≈ 0.7071
        // FL → L = 1·norm，R = 0
        // FC → L = R = 0.7071·norm ≈ 0.5
        // BL → L = 0.7071·norm ≈ 0.5
        let norm = 1.0f32 / 2f32.sqrt();
        let cases: [(usize, f32, f32); 3] = [(0, norm, 0.0), (2, 0.5, 0.5), (4, 0.5, 0.0)];
        for (channel, expect_l, expect_r) in cases {
            let mut frame = [0.0f32; 6];
            frame[channel] = 1.0;
            let mut out = [0.0f32; 2];
            downmix(&frame, SpeakerLayout::Surround51, SpeakerLayout::Stereo, false, &mut out);
            assert!((out[0] - expect_l).abs() < 1e-5, "声道 {channel} 左 {:.4} 期望 {expect_l:.4}", out[0]);
            assert!((out[1] - expect_r).abs() < 1e-5, "声道 {channel} 右 {:.4} 期望 {expect_r:.4}", out[1]);
        }
    }

    #[test]
    fn correlated_surround_downmix_is_bounded_and_left_to_headroom() {
        // 全部声道同相满幅：系数和为 1+0.707*2≈2.41，乘以能量归一后约 1.7 倍。
        // 下混本身不钳制（钳制会把能量归一抵消、听感变小），峰值由末端 headroom 处理，
        // 这里只保证有界、不产生 NaN 或失控放大。
        let frame = [1.0f32; 6];
        let mut out = [0.0f32; 2];
        downmix(&frame, SpeakerLayout::Surround51, SpeakerLayout::Stereo, false, &mut out);
        assert!(out.iter().all(|s| s.is_finite() && s.abs() < 2.0), "同相叠加应有界，实际 {out:?}");
        assert!((out[0] - out[1]).abs() < 1e-6);
    }

    #[test]
    fn lfe_is_dropped_by_default_and_optional() {
        let frame = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let mut dropped = [0.0f32; 2];
        downmix(&frame, SpeakerLayout::Surround51, SpeakerLayout::Stereo, false, &mut dropped);
        assert_eq!(dropped, [0.0, 0.0], "LFE 默认丢弃");

        let mut merged = [0.0f32; 2];
        downmix(&frame, SpeakerLayout::Surround51, SpeakerLayout::Stereo, true, &mut merged);
        assert!(merged[0] > 0.0 && (merged[0] - merged[1]).abs() < 1e-6, "并入时左右等量");
    }

    #[test]
    fn policy_never_upmixes() {
        assert_eq!(
            target_layout(SpeakerLayout::Stereo, SpeakerLayout::Surround51, MappingPolicy::Auto),
            SpeakerLayout::Stereo,
            "设备 5.1 但源是立体声：不做上混"
        );
        assert_eq!(
            target_layout(SpeakerLayout::Surround51, SpeakerLayout::Stereo, MappingPolicy::Auto),
            SpeakerLayout::Stereo
        );
        assert_eq!(
            target_layout(SpeakerLayout::Surround51, SpeakerLayout::Surround51, MappingPolicy::Auto),
            SpeakerLayout::Surround51
        );
        assert_eq!(
            target_layout(SpeakerLayout::Surround51, SpeakerLayout::Surround71, MappingPolicy::Stereo),
            SpeakerLayout::Stereo
        );
    }
}
