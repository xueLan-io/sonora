//! FFT 频谱分析（rustfft）：从输出 PCM 计算对数分频的频谱条，供可视化使用。

use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::sync::Arc;

pub const SPECTRUM_BARS: usize = 64;

pub struct SpectrumAnalyzer {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buffer: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    magnitudes: Vec<f32>,
    size: usize,
}

impl SpectrumAnalyzer {
    pub fn new(size: usize) -> Self {
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(size);
        let window: Vec<f32> = (0..size)
            .map(|i| {
                0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / (size - 1) as f64).cos())
                    as f32
            })
            .collect();
        Self {
            fft,
            window,
            buffer: vec![Complex::new(0.0, 0.0); size],
            scratch: vec![Complex::new(0.0, 0.0); size],
            magnitudes: vec![0.0; size / 2],
            size,
        }
    }

    /// 分析一段交错 PCM（取各声道平均为单声道），输出 `SPECTRUM_BARS` 个 0..1 幅度。
    /// `sample_rate` 用于对数分频映射。
    pub fn analyze(&mut self, samples: &[f32], channels: usize, sample_rate: u32) -> Vec<f32> {
        let n = self.size;
        let ch = channels.max(1);
        let frames = samples.len() / ch;
        if frames < n {
            return vec![0.0; SPECTRUM_BARS];
        }
        // 取最后 n 帧，混成单声道并加 Hann 窗
        let start = (frames - n) * ch;
        for (i, slot) in self.buffer.iter_mut().enumerate() {
            let mut sum = 0.0f32;
            for c in 0..ch {
                sum += samples[start + i * ch + c];
            }
            *slot = Complex::new(sum / ch as f32 * self.window[i], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
        // 幅度归一化：单位幅度正弦的峰值 bin 归一化到 1.0
        let scale = 2.0 / self.window.iter().sum::<f32>();
        for (i, m) in self.magnitudes.iter_mut().enumerate() {
            let bin = self.buffer[i];
            *m = (bin.norm() * scale).min(1.0);
        }

        // 对数分频：30Hz ~ min(16kHz, Nyquist)
        let nyquist = sample_rate as f64 / 2.0;
        let f_min = 30.0f64;
        let f_max = nyquist.min(16000.0);
        let bin_hz = sample_rate as f64 / n as f64;
        let mut bars = vec![0.0f32; SPECTRUM_BARS];
        for (i, bar) in bars.iter_mut().enumerate() {
            let f0 = f_min * (f_max / f_min).powf(i as f64 / SPECTRUM_BARS as f64);
            let f1 = f_min * (f_max / f_min).powf((i + 1) as f64 / SPECTRUM_BARS as f64);
            let b0 = (f0 / bin_hz).floor() as usize;
            let b1 = ((f1 / bin_hz).ceil() as usize).max(b0 + 1);
            let end = b1.min(self.magnitudes.len());
            let begin = b0.min(end.saturating_sub(1));
            let mut peak = 0.0f32;
            for m in &self.magnitudes[begin..end.max(begin + 1)] {
                peak = peak.max(*m);
            }
            // 低频能量通常更高，做轻微补偿让视觉更均匀
            let comp = 1.0 + 0.6 * (1.0 - i as f32 / SPECTRUM_BARS as f32);
            *bar = (peak * comp).min(1.0);
        }
        bars
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_is_flat_zero() {
        let mut a = SpectrumAnalyzer::new(2048);
        let bars = a.analyze(&vec![0.0f32; 2048 * 2], 2, 48000);
        assert_eq!(bars.len(), SPECTRUM_BARS);
        assert!(bars.iter().all(|b| *b == 0.0));
    }

    #[test]
    fn tone_energy_lands_in_right_bar() {
        let mut a = SpectrumAnalyzer::new(2048);
        let n = 2048 * 8;
        let samples: Vec<f32> = (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48000.0).sin() as f32)
            .collect();
        let bars = a.analyze(&samples, 1, 48000);
        let max_idx = bars
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .map(|(i, _)| i)
            .unwrap();
        // 1kHz 在 64 条对数刻度（30Hz-16kHz）中约落在第 38 条附近
        let f_min = 30.0f64;
        let f_max = 16000.0f64;
        let expected = (64.0 * (1000.0 / f_min).ln() / (f_max / f_min).ln()) as usize;
        assert!(
            (max_idx as isize - expected as isize).abs() <= 2,
            "max bar {max_idx}, expected ~{expected}"
        );
        assert!(bars[max_idx] > 0.1);
    }

    #[test]
    fn short_input_is_zero() {
        let mut a = SpectrumAnalyzer::new(2048);
        let bars = a.analyze(&[0.5f32; 100], 1, 48000);
        assert!(bars.iter().all(|b| *b == 0.0));
    }
}
