//! 十段图形均衡器（RBJ peaking biquad），在音频输出回调中按帧处理。
//! 频点按 ISO 1/1 倍频程中心频率取整：31.25 ~ 16k Hz。

// 预设与部分设置方法预留给前端/后续功能
#![allow(dead_code)]

/// 单个双二阶滤波器（Direct Form I，f64 状态）
#[derive(Clone, Copy, Debug)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    /// RBJ 音频 EQ Cookbook：peaking filter
    fn set_peaking(freq: f64, gain_db: f64, q: f64, sample_rate: f64) -> Self {
        let mut f = Self::identity();
        if !(freq > 0.0 && freq < sample_rate / 2.0) || gain_db.abs() < 1e-6 {
            return f;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * freq / sample_rate;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;
        f.b0 = b0 / a0;
        f.b1 = b1 / a0;
        f.b2 = b2 / a0;
        f.a1 = a1 / a0;
        f.a2 = a2 / a0;
        f
    }

    #[inline]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    fn reset(&mut self) {
        self.x1 = 0.0;
        self.x2 = 0.0;
        self.y1 = 0.0;
        self.y2 = 0.0;
    }
}

/// 十段均衡器：每声道独立 10 个滤波器
pub struct Equalizer {
    channels: usize,
    sample_rate: f64,
    /// [channel][band]
    filters: Vec<Vec<Biquad>>,
    gains_db: [f64; 10],
    enabled: bool,
    headroom: f64,
}

/// 十段频点（Hz）
pub const EQ_FREQS: [f64; 10] = [
    31.25, 62.5, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// 内置预设（名称, 各段增益 dB）
pub const EQ_PRESETS: &[(&str, [f64; 10])] = &[
    ("平直", [0.0; 10]),
    ("流行", [2.0, 3.0, 1.0, -2.0, -1.0, 3.0, 2.0, 4.0, 2.0, 1.0]),
    ("摇滚", [4.0, 5.0, 2.0, -3.0, -2.0, 2.5, 4.0, 5.0, 3.0, 2.0]),
    ("爵士", [2.0, 3.0, 1.0, -1.0, 0.0, 2.0, 1.0, -1.0, 3.0, 2.0]),
    ("古典", [3.0, 2.0, 0.0, -2.0, -1.0, 0.0, 1.0, 2.0, 4.0, 3.0]),
    (
        "人声",
        [-2.0, -1.0, 0.0, 2.0, 4.0, 4.0, 3.0, 1.0, 0.0, -1.0],
    ),
    (
        "低音增强",
        [2.0, 5.5, 5.0, -2.5, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    ),
    (
        "高音增强",
        [0.0, 0.0, 0.0, -0.5, -0.5, 0.0, 1.0, 2.0, 4.5, 5.0],
    ),
    ("耳机", [3.0, 2.0, 0.0, -2.0, -1.0, 1.0, 2.0, 3.0, 2.0, 1.0]),
];

impl Equalizer {
    pub fn new(channels: usize, sample_rate: u32) -> Self {
        let mut eq = Self {
            channels: channels.max(1),
            sample_rate: sample_rate as f64,
            filters: Vec::new(),
            gains_db: [0.0; 10],
            enabled: true,
            headroom: 1.0,
        };
        eq.rebuild();
        eq
    }

    /// 全平直时跳过处理
    pub fn is_flat(&self) -> bool {
        self.gains_db.iter().all(|g| g.abs() < 1e-6)
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate as f64;
        if (sr - self.sample_rate).abs() > 0.5 {
            self.sample_rate = sr;
            self.rebuild();
        }
    }

    /// 设置十段增益（dB，范围 [-12, 12]）
    pub fn set_gains(&mut self, gains_db: &[f64; 10]) {
        let changed = self
            .gains_db
            .iter()
            .zip(gains_db.iter())
            .any(|(a, b)| (a - b).abs() > 1e-6);
        self.gains_db = *gains_db;
        if changed {
            self.rebuild();
        }
    }

    fn rebuild(&mut self) {
        let q = 0.9; // Broad musical bands, with neighbouring controls overlapping smoothly.
        self.filters = (0..self.channels)
            .map(|_| {
                EQ_FREQS
                    .iter()
                    .zip(self.gains_db.iter())
                    .map(|(f, g)| Biquad::set_peaking(*f, *g, q, self.sample_rate))
                    .collect()
            })
            .collect();
        // Estimate the peak of the complete cascade, including overlap between
        // bands, rather than treating the largest slider as the peak response.
        let peak = (0..256)
            .map(|i| {
                let freq = 20.0 * (self.sample_rate * 0.49 / 20.0).powf(i as f64 / 255.0);
                let w = 2.0 * std::f64::consts::PI * freq / self.sample_rate;
                self.filters[0]
                    .iter()
                    .map(|f| {
                        let nr = f.b0 + f.b1 * w.cos() + f.b2 * (2.0 * w).cos();
                        let ni = -f.b1 * w.sin() - f.b2 * (2.0 * w).sin();
                        let dr = 1.0 + f.a1 * w.cos() + f.a2 * (2.0 * w).cos();
                        let di = -f.a1 * w.sin() - f.a2 * (2.0 * w).sin();
                        ((nr * nr + ni * ni) / (dr * dr + di * di)).sqrt()
                    })
                    .product::<f64>()
            })
            .fold(1.0f64, f64::max);
        self.headroom = 1.0 / peak;
    }

    pub fn headroom_gain(&self) -> f32 {
        if self.enabled {
            self.headroom as f32
        } else {
            1.0
        }
    }

    /// 处理一帧（length == channels），就地修改
    #[inline]
    pub fn process_frame(&mut self, frame: &mut [f32]) {
        if !self.enabled || self.is_flat() {
            return;
        }
        let n = frame.len().min(self.channels);
        for (ch, sample) in frame[..n].iter_mut().enumerate() {
            let mut v = *sample as f64;
            for f in &mut self.filters[ch] {
                v = f.process(v);
            }
            *sample = v as f32;
        }
    }

    pub fn reset(&mut self) {
        for ch in &mut self.filters {
            for f in ch.iter_mut() {
                f.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_distinct_measurable_frequency_response_and_headroom() {
        let response = |preset: &str, freq: f64| {
            let mut eq = Equalizer::new(1, 48000);
            eq.set_gains(&EQ_PRESETS.iter().find(|p| p.0 == preset).unwrap().1);
            let input = sine(freq, 48000.0, 48000, 0.02);
            let mut output = input.clone();
            for sample in &mut output {
                eq.process_frame(std::slice::from_mut(sample));
            }
            (
                rms(&output[4800..]) / rms(&input[4800..]),
                eq.headroom_gain(),
            )
        };
        let (bass, headroom) = response("低音增强", 80.0);
        let (middle, _) = response("低音增强", 1000.0);
        assert!(bass / middle > 1.7);
        assert!(headroom > 0.0 && headroom < 0.7);
        let (treble, _) = response("高音增强", 12000.0);
        let (middle, _) = response("高音增强", 1000.0);
        assert!(treble / middle > 1.6, "treble/middle = {}", treble / middle);
        let (presence, _) = response("摇滚", 4000.0);
        let (lowmid, _) = response("摇滚", 300.0);
        assert!(presence / lowmid > 2.0);
    }

    fn sine(freq: f64, rate: f64, n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                (amp as f64 * (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin()) as f32
            })
            .collect()
    }

    fn rms(v: &[f32]) -> f64 {
        (v.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / v.len() as f64).sqrt()
    }

    #[test]
    fn unity_is_transparent() {
        let mut eq = Equalizer::new(2, 48000);
        let input = sine(1000.0, 48000.0, 4800, 0.5);
        let mut out = input.clone();
        for frame in out.chunks_mut(2) {
            eq.process_frame(frame);
        }
        for (a, b) in input.iter().zip(out.iter()) {
            assert!((a - b).abs() < 1e-5, "unity gain must pass through");
        }
    }

    #[test]
    fn boost_at_1k_raises_amplitude() {
        let mut eq = Equalizer::new(1, 48000);
        let mut gains = [0.0; 10];
        gains[5] = 12.0; // 1 kHz 段 +12dB
        eq.set_gains(&gains);
        let input = sine(1000.0, 48000.0, 48000, 0.1);
        let mut out = input.clone();
        for s in out.iter_mut() {
            let mut frame = [*s];
            eq.process_frame(&mut frame);
            *s = frame[0];
        }
        // 稳态增益应接近 +12dB（Q=1.414 的 peaking 在中心频率处即标称增益）
        let ratio = rms(&out[4800..]) / rms(&input[4800..]);
        assert!((ratio - 3.98).abs() < 0.5, "expected ~4x, got {ratio}");
    }

    #[test]
    fn boost_does_not_affect_distant_band() {
        let mut eq = Equalizer::new(1, 48000);
        let mut gains = [0.0; 10];
        gains[0] = 12.0; // 31.25 Hz 段拉满
        eq.set_gains(&gains);
        let input = sine(8000.0, 48000.0, 48000, 0.1);
        let mut out = input.clone();
        for s in out.iter_mut() {
            let mut frame = [*s];
            eq.process_frame(&mut frame);
            *s = frame[0];
        }
        let ratio = rms(&out[4800..]) / rms(&input[4800..]);
        assert!(ratio < 1.2, "8kHz should be nearly untouched, got {ratio}");
    }

    #[test]
    fn constant_signal_preserved() {
        let mut eq = Equalizer::new(2, 48000);
        let mut gains = [6.0; 10];
        gains[3] = -6.0;
        eq.set_gains(&gains);
        // 真实用法：每帧都是新鲜的外部输入（不是把输出反馈回输入）
        let mut last = [0.5f32, 0.5f32];
        for _ in 0..10000 {
            let mut frame = [0.5f32, 0.5f32];
            eq.process_frame(&mut frame);
            last = frame;
        }
        // 常数信号下 peaking EQ 的稳态增益为 1（DC 增益归一）
        assert!((last[0] - 0.5).abs() < 1e-4, "got {}", last[0]);
        assert!((last[1] - 0.5).abs() < 1e-4, "got {}", last[1]);
    }
}
