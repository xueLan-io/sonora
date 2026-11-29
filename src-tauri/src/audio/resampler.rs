//! 多相 FIR 重采样器（自实现，避免 rubato 5 新 API 的缓冲适配层开销）。
//! 支持流式调用：输入输出均为交错 f32；相位间用线性插值系数保证音质。

// ratio/set_rates 为预留 API（变速链路当前通过 stretch 实现）
#![allow(dead_code)]

pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    channels: usize,
    taps: usize,
    phases: usize,
    /// phases × taps，每行已归一化到单位直流增益
    coeffs: Vec<f32>,
    /// 输入缓冲（交错，含前置零）
    buf: Vec<f32>,
    /// buf 第 0 帧对应的绝对输入帧号
    base: i64,
    /// 下一个输出帧对应的绝对输入位置（浮点帧）
    pos: f64,
    /// 已放入前置零
    primed: bool,
    /// 已输入的绝对帧数
    next_abs: i64,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> Self {
        let mut r = Self {
            in_rate: in_rate.max(1),
            out_rate: out_rate.max(1),
            channels: channels.max(1),
            taps: 48,
            phases: 1024,
            coeffs: Vec::new(),
            buf: Vec::new(),
            base: 0,
            pos: 0.0,
            primed: false,
            next_abs: 0,
        };
        r.build_coeffs();
        r.reset();
        r
    }

    /// 同采样比时是否为直通（无滤波）
    pub fn is_passthrough(&self) -> bool {
        self.in_rate == self.out_rate
    }

    pub fn ratio(&self) -> f64 {
        self.out_rate as f64 / self.in_rate as f64
    }

    pub fn set_rates(&mut self, in_rate: u32, out_rate: u32) {
        if in_rate != self.in_rate || out_rate != self.out_rate {
            self.in_rate = in_rate.max(1);
            self.out_rate = out_rate.max(1);
            self.build_coeffs();
            self.reset();
        }
    }

    fn lead(&self) -> i64 {
        (self.taps / 2) as i64
    }

    fn build_coeffs(&mut self) {
        let ratio = self.out_rate as f64 / self.in_rate as f64;
        // 截止频率（输入 Nyquist 归一化，1.0 = 输入 Nyquist）：
        // 下采样时取输出 Nyquist，上采样时取输入 Nyquist；0.98 为过渡带保护
        let fc = ratio.min(1.0) * 0.98;
        let lead = self.taps / 2;
        self.coeffs = vec![0.0; self.phases * self.taps];
        for p in 0..self.phases {
            let d = p as f64 / self.phases as f64;
            let mut sum = 0.0f64;
            for k in 0..self.taps {
                let x = fc * (k as f64 - lead as f64 - d);
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let n = k as f64 / (self.taps - 1) as f64;
                let w = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * n).cos()
                    + 0.08 * (4.0 * std::f64::consts::PI * n).cos();
                let c = fc * sinc * w;
                self.coeffs[p * self.taps + k] = c as f32;
                sum += c;
            }
            if sum.abs() > 1e-12 {
                for k in 0..self.taps {
                    self.coeffs[p * self.taps + k] =
                        (self.coeffs[p * self.taps + k] as f64 / sum) as f32;
                }
            }
        }
    }

    pub fn reset(&mut self) {
        let lead = self.lead() as usize;
        self.buf = vec![0.0; lead * self.channels];
        self.base = -(lead as i64);
        self.pos = 0.0;
        self.primed = true;
        self.next_abs = 0;
    }

    /// 处理一段输入（交错），输出追加到 `output`。输入被完整消费。
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        // 同采样比直通（无滤波、无延迟）
        if self.is_passthrough() {
            output.extend_from_slice(input);
            self.next_abs += (input.len() / self.channels) as i64;
            return;
        }
        self.buf.extend_from_slice(input);
        self.next_abs += (input.len() / self.channels) as i64;
        self.pump(output, false);
    }

    /// 冲刷：补零并产出滤波器尾部（覆盖剩余输出帧）
    pub fn flush(&mut self, output: &mut Vec<f32>) {
        if self.is_passthrough() {
            return;
        }
        let inv_ratio = self.in_rate as f64 / self.out_rate as f64;
        let remaining = ((self.next_abs as f64 - self.pos) / inv_ratio)
            .ceil()
            .max(0.0);
        let pad_frames = remaining as usize + self.taps + 2;
        self.buf
            .extend(std::iter::repeat_n(0.0f32, pad_frames * self.channels));
        self.pump(output, true);
    }

    fn pump(&mut self, output: &mut Vec<f32>, flushing: bool) {
        let ch = self.channels;
        let taps = self.taps;
        let lead = self.lead();
        let inv_ratio = self.in_rate as f64 / self.out_rate as f64;
        loop {
            let i = self.pos.floor() as i64;
            let j0 = i - lead - self.base; // tap k=0 在 buf 中的帧索引
            if j0 < 0 {
                // 理论上不会发生（base 足够小）；防御性跳过
                self.pos += inv_ratio;
                continue;
            }
            if (j0 as usize + taps) * ch > self.buf.len() {
                break;
            }
            if flushing && self.pos >= self.next_abs as f64 {
                break;
            }
            let d = (self.pos - i as f64) as f32;
            let pf = d * self.phases as f32;
            let p0 = (pf.floor() as usize).min(self.phases - 1);
            let p1 = (p0 + 1).min(self.phases - 1);
            let t = pf - p0 as f32;
            let row0 = &self.coeffs[p0 * taps..p0 * taps + taps];
            let row1 = &self.coeffs[p1 * taps..p1 * taps + taps];
            let start = j0 as usize * ch;
            for c in 0..ch {
                let mut acc = 0.0f32;
                for k in 0..taps {
                    let coeff = row0[k] * (1.0 - t) + row1[k] * t;
                    acc += coeff * self.buf[start + k * ch + c];
                }
                output.push(acc);
            }
            self.pos += inv_ratio;
        }
        // 收缩缓冲：保留下一个输出所需的最小前缀
        let next_i = self.pos.floor() as i64;
        let new_base = next_i - lead;
        let drop = (new_base - self.base).max(0) as usize;
        if drop > 0 && drop * ch <= self.buf.len() {
            self.buf.drain(0..drop * ch);
            self.base += drop as i64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: f64, n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                ((amp as f64) * (2.0 * std::f64::consts::PI * freq * i as f64 / rate).sin()) as f32
            })
            .collect()
    }

    fn dominant_freq(samples: &[f32], rate: f64) -> f64 {
        // Goertzel 扫描估计主频
        let n = samples.len();
        let mut best_f = 0.0;
        let mut best_mag = 0.0f64;
        let mut f = 20.0;
        while f < rate / 2.0 {
            let w = 2.0 * std::f64::consts::PI * f / rate;
            let coeff = 2.0 * w.cos();
            let mut s1 = 0.0;
            let mut s2 = 0.0;
            for &x in samples {
                let s0 = x as f64 + coeff * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let mag = s1 * s1 + s2 * s2 - coeff * s1 * s2;
            if mag > best_mag {
                best_mag = mag;
                best_f = f;
            }
            f += rate / n as f64 / 4.0;
        }
        best_f
    }

    #[test]
    fn same_rate_is_identity() {
        let mut r = Resampler::new(48000, 48000, 2);
        let input = sine(440.0, 48000.0, 4800, 0.5);
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert_eq!(out.len(), input.len());
        for (a, b) in input.iter().zip(out.iter()).skip(100) {
            assert!(
                (a - b).abs() < 1e-3,
                "identity resample must be lossless: {a} vs {b}"
            );
        }
    }

    #[test]
    fn constant_preserved_upsampling() {
        let mut r = Resampler::new(44100, 48000, 2);
        let input = vec![0.7f32; 4410 * 2];
        let mut out = Vec::new();
        r.process(&input, &mut out);
        r.flush(&mut out);
        // 稳态段应为 0.7（排除末尾约 taps/2 帧的零填充拖尾）
        let end = out.len().saturating_sub(48);
        for &s in &out[out.len() / 2..end] {
            assert!(
                (s - 0.7).abs() < 1e-3,
                "constant must stay constant, got {s}"
            );
        }
    }

    #[test]
    fn upsample_preserves_frequency() {
        let mut r = Resampler::new(44100, 48000, 1);
        let input = sine(1000.0, 44100.0, 44100, 0.5);
        let mut out = Vec::new();
        r.process(&input, &mut out);
        r.flush(&mut out);
        let expected_len = (44100.0 * 48000.0 / 44100.0) as usize;
        assert!(
            (out.len() as isize - expected_len as isize).abs() < 200,
            "length {} vs {expected_len}",
            out.len()
        );
        let f = dominant_freq(&out[4800..out.len() - 4800], 48000.0);
        assert!((f - 1000.0).abs() < 30.0, "dominant freq {f}");
    }

    #[test]
    fn downsample_anti_aliases() {
        let mut r = Resampler::new(48000, 44100, 1);
        // 23kHz：高于输出 Nyquist(22050) 但低于输入 Nyquist(24000)，必须被衰减
        let input = sine(23000.0, 48000.0, 48000, 0.5);
        let mut out = Vec::new();
        r.process(&input, &mut out);
        r.flush(&mut out);
        let steady: Vec<f32> = out[4800..out.len().saturating_sub(4800)].to_vec();
        let rms_in: f64 = (input.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>()
            / input.len() as f64)
            .sqrt();
        let rms_out: f64 = (steady
            .iter()
            .map(|s| (*s as f64) * (*s as f64))
            .sum::<f64>()
            / steady.len() as f64)
            .sqrt();
        assert!(
            rms_out < rms_in * 0.25,
            "alias must be attenuated: {rms_out} vs {rms_in}"
        );
    }

    #[test]
    fn streaming_matches_batch() {
        let input = sine(300.0, 44100.0, 44100, 0.5);
        let mut r1 = Resampler::new(44100, 48000, 1);
        let mut batch = Vec::new();
        r1.process(&input, &mut batch);
        r1.flush(&mut batch);

        let mut r2 = Resampler::new(44100, 48000, 1);
        let mut streamed = Vec::new();
        for chunk in input.chunks(1024) {
            let mut tmp = Vec::new();
            r2.process(chunk, &mut tmp);
            streamed.extend_from_slice(&tmp);
        }
        r2.flush(&mut streamed);
        assert_eq!(batch.len(), streamed.len());
        let n = batch.len().min(streamed.len());
        for i in 1000..n - 1000 {
            assert!((batch[i] - streamed[i]).abs() < 1e-3, "mismatch at {i}");
        }
    }

    #[test]
    fn stereo_interleaved() {
        let mut r = Resampler::new(44100, 48000, 2);
        let mut input = Vec::new();
        for i in 0..4410 {
            input.push((0.3 * (i as f64 * 0.01).sin()) as f32); // L
            input.push((0.6 * (i as f64 * 0.02).cos()) as f32); // R
        }
        let mut out = Vec::new();
        r.process(&input, &mut out);
        assert_eq!(out.len() % 2, 0);
        assert!(out.len() > 4000);
    }
}
