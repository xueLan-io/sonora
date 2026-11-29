//! WSOLA（Waveform Similarity Overlap-Add）变速不变调模块。
//!
//! 在时域做“分析 -> 相似性搜索 -> 加权重叠相加”，保持音高不变、只改变时长。
//! 输入输出均为交错 f32 PCM，声道数任意（按帧处理，互相关对各声道求和）。
//!
//! # 算法参数（单位：帧）
//! - `HS = 1024`：合成跳距（synthesis hop），每个合成周期输出前进的帧数。
//! - `WIN = 2048`：分析/合成窗长。采用半采样偏移的周期 Hann 窗
//!   `w[i] = 0.5 - 0.5*cos(2*PI*(i+0.5)/WIN)`，与 HS 构成 50% 重叠；
//!   相邻两窗相加恒为 1（完美重建条件），且窗系数处处严格非零。
//! - `DELTA = 256`：互相关搜索半径，在标称分析位置 ±DELTA 帧内搜索最佳对齐。
//! - `HA = round(rate * HS)`：分析跳距（analysis hop）。rate > 1 变快时分析
//!   帧跳得更远（跳过素材），rate < 1 变慢时跳得更近（重复素材）。
//!
//! # 每个合成周期
//! 1. 标称分析位置 `nominal = k * HA`；
//! 2. 在 `[nominal - DELTA, nominal + DELTA]` 内计算归一化互相关（NCC），
//!    参考信号是上一段合成输出的尾部（即新旧两段实际重叠的那一段），
//!    相关系数按各声道求和，取最大者作为真实分析位置 `p`；
//! 3. 取出 `WIN` 帧加 Hann 窗，重叠相加进输出累加缓冲；
//! 4. 输出已定稿的 `HS` 帧（按窗和归一化，常数信号无振铃、无边界过冲）。
//!
//! `rate == 1.0` 时走直通路径：不经过 WSOLA，零延迟、逐样本相等。
#![allow(dead_code)]

use std::f64::consts::PI;

/// 合成跳距（帧）：每个合成周期输出前进的帧数
const HS: usize = 1024;
/// 分析/合成窗长（帧）
const WIN: usize = 2048;
/// 互相关搜索半径（帧）
const DELTA: usize = 256;
/// 互相关比较长度（帧）= 两段实际重叠区长度 = WIN - HS
const OVERLAP: usize = WIN - HS;
/// 归一化分母的极小窗和（防御性下限；正常流程中窗和恒 > 0）
const NORM_EPS: f32 = 1e-12;
/// NCC 分母的极小能量（低于此认为信号无起伏，NCC 退化为 0）
const ENERGY_EPS: f64 = 1e-20;

/// 流式 WSOLA 变速器（保持音高，改变时长）。输入输出都是交错 f32 PCM。
pub struct TimeStretch {
    /// 声道数（1 或 2，构造时非法值收敛为 1）
    channels: usize,
    /// 当前变速倍率（已收敛到 [0.25, 4.0]）
    rate: f64,
    /// 残留 WSOLA 状态收尾时使用的倍率（从非 1.0 切到 1.0 时记忆）
    drain_rate: f64,
    /// 分析跳距 = round(rate * HS)
    ha: usize,
    /// Hann 窗（长度 WIN）
    hann: Vec<f32>,
    /// 输入缓冲（交错），持有绝对帧区间 [consumed, total_in) 及之后的补零
    in_buf: Vec<f32>,
    /// in_buf[0] 对应的绝对输入帧号
    consumed: usize,
    /// 下一个合成周期的标称分析位置（绝对帧号）
    next_a: usize,
    /// 输出重叠相加累加缓冲（交错）
    out_acc: Vec<f32>,
    /// 每个输出帧的窗和（用于归一化）
    out_norm: Vec<f32>,
    /// out_acc[0] 对应的绝对输出帧号
    out_start: usize,
    /// 下一段写入的绝对输出帧位置
    head: usize,
    /// 已输出的绝对输出帧数（输出区间 [0, emit) 已交付）
    emit: usize,
    /// 上一段加窗后的合成段（长度 WIN 帧，交错），互相关参考信号
    prev_seg: Vec<f32>,
    /// 是否已产出过段（首段没有参考信号）
    prev_valid: bool,
    /// 复用的段缓冲，避免每段分配
    seg_buf: Vec<f32>,
    /// 累计输入帧数（flush 时作为输入总长 N）
    total_in: usize,
    /// 已产出的合成段数量
    seg_count: usize,
}

impl TimeStretch {
    /// channels: 声道数（1 或 2）
    pub fn new(channels: usize) -> Self {
        // 声道数非法时收敛为 1，避免除零
        let channels = if channels == 0 { 1 } else { channels };
        // 半采样偏移的周期 Hann 窗：50% 重叠相加后窗和恒为 1，且无零系数
        let hann: Vec<f32> = (0..WIN)
            .map(|i| (0.5 - 0.5 * (2.0 * PI * (i as f64 + 0.5) / WIN as f64).cos()) as f32)
            .collect();
        TimeStretch {
            channels,
            rate: 1.0,
            drain_rate: 1.0,
            ha: HS,
            hann,
            in_buf: Vec::new(),
            consumed: 0,
            next_a: 0,
            out_acc: Vec::new(),
            out_norm: Vec::new(),
            out_start: 0,
            head: 0,
            emit: 0,
            prev_seg: vec![0.0; WIN * channels],
            prev_valid: false,
            seg_buf: vec![0.0; WIN * channels],
            total_in: 0,
            seg_count: 0,
        }
    }

    /// 设置变速倍率：1.0=原速直通；>1 变快（时长变短）；<1 变慢（时长变长）。范围 [0.25, 4.0]
    pub fn set_rate(&mut self, rate: f64) {
        // NaN/Inf 收敛为 1.0，其余收敛到 [0.25, 4.0]
        let r = if rate.is_finite() { rate } else { 1.0 };
        self.rate = r.clamp(0.25, 4.0);
        self.ha = ((self.rate * HS as f64).round() as usize).max(1);
    }

    /// 当前变速倍率
    pub fn rate(&self) -> f64 {
        self.rate
    }

    /// 处理一段输入，追加输出到 output（交错）。可反复调用（流式）
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        let ch = self.channels;
        if ch == 0 || input.is_empty() {
            return;
        }
        // 输入长度不是 channels 整数倍时取整到帧，余数丢弃
        let frames = input.len() / ch;
        if frames == 0 {
            return;
        }
        let usable = frames * ch;

        if self.rate == 1.0 {
            // ---------- 直通路径：零延迟、逐样本相等 ----------
            if self.seg_count > 0 || self.emit < self.head {
                // 之前处于 WSOLA 模式：先用旧倍率把残留内容冲刷收尾
                let r = self.drain_rate;
                self.run_flush(output, r);
                self.clear_state();
            } else if !self.in_buf.is_empty() {
                // 还一段都没产出过：缓冲的原始输入直接透传，避免间隙
                output.extend_from_slice(&self.in_buf);
                self.clear_state();
            }
            output.extend_from_slice(&input[..usable]);
            return;
        }

        // ---------- WSOLA 路径 ----------
        self.drain_rate = self.rate;
        self.in_buf.extend_from_slice(&input[..usable]);
        self.total_in += frames;
        loop {
            let nominal = self.next_a;
            // 数据足够（标称位置 + 搜索半径 + 窗长都已有真实样本）才产出段
            if nominal + DELTA + WIN > self.total_in {
                break;
            }
            self.produce_segment(output, false, self.ha);
            self.trim_input();
        }
    }

    /// 冲刷内部缓冲（曲目结束/seek 时调用），把剩余样本输出
    pub fn flush(&mut self, output: &mut Vec<f32>) {
        if self.rate == 1.0 {
            // 直通模式下只可能存在残留的 WSOLA 内容需要收尾
            if self.seg_count > 0 || self.emit < self.head {
                let r = self.drain_rate;
                self.run_flush(output, r);
            }
            self.clear_state();
            return;
        }
        self.drain_rate = self.rate;
        self.run_flush(output, self.rate);
        // 冲刷后内部状态清空，后续输入视为新的一段流
        self.clear_state();
    }

    /// 清空所有内部状态（seek/切歌时调用）
    pub fn reset(&mut self) {
        self.clear_state();
    }

    // ------------------------------------------------------------------
    // 内部实现
    // ------------------------------------------------------------------

    /// 清空所有缓冲区与游标（倍率、声道数等设置保留）
    fn clear_state(&mut self) {
        self.in_buf.clear();
        self.consumed = 0;
        self.next_a = 0;
        self.out_acc.clear();
        self.out_norm.clear();
        self.out_start = 0;
        self.head = 0;
        self.emit = 0;
        for v in self.prev_seg.iter_mut() {
            *v = 0.0;
        }
        self.prev_valid = false;
        self.total_in = 0;
        self.seg_count = 0;
    }

    /// 产出一个合成段：搜索最佳分析位置 -> 加窗 -> 重叠相加 -> 输出已定稿帧
    ///
    /// - `flushing`: 是否为冲刷阶段（需要补零，且上界要压到 total_in - HS）
    /// - `ha`: 本段使用的分析跳距（冲刷时可能是旧的 drain 倍率）
    fn produce_segment(&mut self, output: &mut Vec<f32>, flushing: bool, ha: usize) {
        let ch = self.channels;
        let nominal = self.next_a;

        // ---- 1. 确定搜索范围 ----
        let lo = nominal.saturating_sub(DELTA);
        let mut hi = nominal + DELTA;
        if flushing {
            // 冲刷阶段用零填充补齐，因此把上界压到 total_in - HS：
            // 保证本段真正输出的前 HS 帧全部落在真实输入内，补零不会漏进输出。
            let upper = self.total_in.saturating_sub(HS);
            if hi > upper {
                hi = upper;
            }
        }
        // 范围为空（结尾处网格越界）时被迫取上界；首段无参考信号时取下界。
        let p_raw = if lo > hi {
            hi
        } else if !self.prev_valid {
            lo
        } else {
            self.search_best(lo, hi)
        };
        // 防御：不早于已消费边界，避免偏移下溢
        let p = p_raw.max(self.consumed);

        // ---- 2. 提取 WIN 帧并加 Hann 窗（补零部分留 0）----
        let real_end = self.total_in;
        let off = (p - self.consumed) * ch;
        for v in self.seg_buf.iter_mut() {
            *v = 0.0;
        }
        for i in 0..WIN {
            if p + i >= real_end {
                break; // 之后全部是零填充
            }
            let w = self.hann[i];
            let src = self.in_buf.get(off + i * ch..off + (i + 1) * ch);
            let dst = self.seg_buf.get_mut(i * ch..(i + 1) * ch);
            if let (Some(src), Some(dst)) = (src, dst) {
                for c in 0..ch {
                    dst[c] = src[c] * w;
                }
            } else {
                break;
            }
        }

        // ---- 3. 重叠相加到输出累加缓冲 ----
        // 零填充部分既不加分子也不加窗和，保持归一化分母干净
        // （常数信号因此能精确重构，尾部补零不会造成比例失真）。
        let base = self.head - self.out_start;
        let need = base + WIN;
        if self.out_acc.len() < need * ch {
            self.out_acc.resize(need * ch, 0.0);
        }
        if self.out_norm.len() < need {
            self.out_norm.resize(need, 0.0);
        }
        for i in 0..WIN {
            if p + i >= real_end {
                break;
            }
            let w = self.hann[i];
            let idx = (base + i) * ch;
            let dst = self.out_acc.get_mut(idx..idx + ch);
            let src = self.seg_buf.get(i * ch..(i + 1) * ch);
            if let (Some(dst), Some(src)) = (dst, src) {
                for c in 0..ch {
                    dst[c] += src[c];
                }
            }
            if let Some(n) = self.out_norm.get_mut(base + i) {
                *n += w;
            }
        }

        // ---- 4. 更新状态 ----
        self.prev_seg.copy_from_slice(&self.seg_buf);
        self.prev_valid = true;
        self.head += HS;
        self.next_a += ha;
        self.seg_count += 1;

        // ---- 5. 输出已定稿帧 ----
        self.emit_ready(output);
    }

    /// 在 [lo, hi] 帧范围内搜索 NCC 最大的分析位置。
    /// 参考信号为上一段合成输出的尾部（prev_seg[HS..WIN)），与候选段头部
    /// （in_buf[p..p+OVERLAP)）逐样本对应——这两部分正是将要重叠相加的区域。
    /// 各声道的相关系数合并求和，等价于多声道联合归一化互相关。
    fn search_best(&self, lo: usize, hi: usize) -> usize {
        let ch = self.channels;
        let l_samples = OVERLAP * ch;
        let ref_off = HS * ch;
        if self.prev_seg.len() < ref_off + l_samples {
            return lo;
        }
        // 参考信号统计量（对候选位置不变，预先算好）
        let mut sum_r = 0f64;
        let mut sum_rr = 0f64;
        for s in 0..l_samples {
            let v = self.prev_seg[ref_off + s] as f64;
            sum_r += v;
            sum_rr += v * v;
        }
        let n = l_samples as f64;
        let mr = sum_r / n;
        let syy = sum_rr - sum_r * sum_r / n;

        let mut best_p = lo;
        let mut best = f64::NEG_INFINITY;
        for p in lo..=hi {
            let off = (p - self.consumed) * ch;
            let src = match self.in_buf.get(off..off + l_samples) {
                Some(s) => s,
                None => continue,
            };
            let mut sx = 0f64;
            let mut sxx = 0f64;
            let mut sxr = 0f64;
            for (s, sample) in src.iter().enumerate().take(l_samples) {
                let x = *sample as f64;
                let r = self.prev_seg[ref_off + s] as f64;
                sx += x;
                sxx += x * x;
                sxr += x * r;
            }
            let sxx = sxx - sx * sx / n;
            let sxy = sxr - sx * mr;
            // 归一化互相关；任一侧无起伏（静音/常数）时退化为 0
            let ncc = if sxx > ENERGY_EPS && syy > ENERGY_EPS {
                sxy / (sxx * syy).sqrt()
            } else {
                0.0
            };
            if ncc > best {
                best = ncc;
                best_p = p;
            }
        }
        best_p
    }

    /// 输出已定稿帧（绝对帧号 < head 的部分不会再被修改），并裁剪缓冲区
    fn emit_ready(&mut self, output: &mut Vec<f32>) {
        let ch = self.channels;
        while self.emit < self.head {
            let f = self.emit - self.out_start;
            let norm = self.out_norm.get(f).copied().unwrap_or(0.0);
            // 窗和归一化：常数/平稳信号在重叠区比例恒为 1，输出无振铃
            let denom = if norm > NORM_EPS { norm } else { 1.0 };
            let base = f * ch;
            for c in 0..ch {
                let v = self.out_acc.get(base + c).copied().unwrap_or(0.0) / denom;
                output.push(v);
            }
            self.emit += 1;
        }
        // 裁剪已输出部分，把内存占用控制在 O(WIN + 2*DELTA) 帧
        let drop = self.emit - self.out_start;
        if drop > 0 {
            let n = (drop * ch).min(self.out_acc.len());
            self.out_acc.drain(0..n);
            let m = drop.min(self.out_norm.len());
            self.out_norm.drain(0..m);
            self.out_start = self.emit;
        }
    }

    /// 丢弃已经不会被再次引用的输入帧（保留 next_a - DELTA 之后的部分）
    fn trim_input(&mut self) {
        let keep_from = self.next_a.saturating_sub(DELTA);
        let drop = keep_from.saturating_sub(self.consumed);
        if drop == 0 {
            return;
        }
        let have = self.in_buf.len() / self.channels;
        // 惰性裁剪：积累够量或占比过半时才搬迁，避免反复移动成为 O(n^2)
        if drop >= 4096 || drop * 2 >= have {
            let n = (drop * self.channels).min(self.in_buf.len());
            self.in_buf.drain(0..n);
            self.consumed += n / self.channels;
        }
    }

    /// WSOLA 冲刷：补零补齐窗口，产出剩余段并输出所有已定稿样本
    fn run_flush(&mut self, output: &mut Vec<f32>, rate: f64) {
        let ha = ((rate * HS as f64).round() as usize).max(1);
        let n = self.total_in;
        loop {
            let nominal = self.next_a;
            // 产出条件：标称位置距输入末端还有半个分析跳距以上；
            // 若整段输入太短、一段都没产出过，则至少补零产出一段。
            let go = nominal + ha / 2 < n || (self.seg_count == 0 && n > 0);
            if !go {
                break;
            }
            // 补零到 标称 + 搜索半径 + 窗长
            let need_end = nominal + DELTA + WIN;
            let have_end = self.consumed + self.in_buf.len() / self.channels;
            if have_end < need_end {
                let pad = (need_end - have_end) * self.channels;
                self.in_buf.resize(self.in_buf.len() + pad, 0.0);
            }
            self.produce_segment(output, true, ha);
            // 冲刷阶段不做输入裁剪：段数很少，且被迫位置可能回看更早的数据
        }
        self.emit_ready(output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI as FPI;

    /// 生成测试用双声道正弦（交错），两声道可为不同频率
    fn sine_stereo(freq_l: f32, freq_r: f32, fs: f32, frames: usize, amp: f32) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            v.push((2.0 * FPI * freq_l * i as f32 / fs).sin() * amp);
            v.push((2.0 * FPI * freq_r * i as f32 / fs).sin() * amp);
        }
        v
    }

    fn sine(freq: f32, fs: f32, frames: usize, amp: f32) -> Vec<f32> {
        (0..frames)
            .map(|i| (2.0 * FPI * freq * i as f32 / fs).sin() * amp)
            .collect()
    }

    fn rms(s: &[f32]) -> f64 {
        if s.is_empty() {
            return 0.0;
        }
        (s.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / s.len() as f64).sqrt()
    }

    fn rms_diff(a: &[f32], b: &[f32]) -> f64 {
        let n = a.len().min(b.len());
        if n == 0 {
            return 0.0;
        }
        let acc = a[..n]
            .iter()
            .zip(&b[..n])
            .map(|(&x, &y)| {
                let d = x as f64 - y as f64;
                d * d
            })
            .sum::<f64>();
        (acc / n as f64).sqrt()
    }

    /// Goertzel 算法估计主频：在 [f_lo, f_hi] 内以 step 扫描，再于峰值附近 1Hz 细化
    fn dominant_frequency(samples: &[f32], fs: f32, f_lo: f32, f_hi: f32, step: f32) -> f32 {
        let n = samples.len();
        assert!(n > 1);
        // Hann 窗减少频谱泄漏
        let win: Vec<f64> = (0..n)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (n - 1) as f64).cos())
            .collect();
        let x: Vec<f64> = samples
            .iter()
            .zip(win.iter())
            .map(|(&s, &w)| s as f64 * w)
            .collect();
        let mag = |f: f32| -> f64 {
            let w = 2.0 * PI * f as f64 / fs as f64;
            let coeff = 2.0 * w.cos();
            let (mut s1, mut s2) = (0f64, 0f64);
            for &v in &x {
                let s = v + coeff * s1 - s2;
                s2 = s1;
                s1 = s;
            }
            (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0).sqrt()
        };
        let mut best_f = f_lo;
        let mut best_m = -1.0;
        let mut f = f_lo;
        while f <= f_hi {
            let m = mag(f);
            if m > best_m {
                best_m = m;
                best_f = f;
            }
            f += step;
        }
        // 峰值附近 1 Hz 细化
        let lo = (best_f - step).max(f_lo);
        let hi = (best_f + step).min(f_hi);
        let mut f = lo;
        while f <= hi {
            let m = mag(f);
            if m > best_m {
                best_m = m;
                best_f = f;
            }
            f += 1.0;
        }
        best_f
    }

    // ----------------------------------------------------------------
    // 1. 长度测试
    // ----------------------------------------------------------------
    #[test]
    fn length_halves_at_rate_2() {
        let input = sine(440.0, 44100.0, 44100, 0.5);
        let mut ts = TimeStretch::new(1);
        ts.set_rate(2.0);
        let mut out = Vec::new();
        ts.process(&input, &mut out);
        ts.flush(&mut out);
        let ideal = 44100.0 / 2.0;
        let diff = out.len() as f64 - ideal;
        println!("rate=2.0: out={} ideal={} diff={}", out.len(), ideal, diff);
        assert!(diff.abs() <= HS as f64, "diff={}", diff);
    }

    #[test]
    fn length_doubles_at_rate_half() {
        let input = sine(440.0, 44100.0, 44100, 0.5);
        let mut ts = TimeStretch::new(1);
        ts.set_rate(0.5);
        let mut out = Vec::new();
        ts.process(&input, &mut out);
        ts.flush(&mut out);
        let ideal = 44100.0 * 2.0;
        let diff = out.len() as f64 - ideal;
        println!("rate=0.5: out={} ideal={} diff={}", out.len(), ideal, diff);
        assert!(diff.abs() <= HS as f64, "diff={}", diff);
    }

    // ----------------------------------------------------------------
    // 2. 音高保持测试
    // ----------------------------------------------------------------
    #[test]
    fn pitch_preserved_when_stretched() {
        let fs = 44100.0f32;
        let input = sine_stereo(1000.0, 1000.0, fs, 44100, 0.5);
        let mut ts = TimeStretch::new(2);
        ts.set_rate(0.5);
        let mut out = Vec::new();
        ts.process(&input, &mut out);
        ts.flush(&mut out);
        let frames = out.len() / 2;
        let mid = frames / 2;
        let mono: Vec<f32> = (mid - 4096..mid + 4096)
            .map(|f| 0.5 * (out[f * 2] + out[f * 2 + 1]))
            .collect();
        let peak = dominant_frequency(&mono, fs, 400.0, 2000.0, 5.0);
        println!("rate=0.5 stretched 1000Hz -> measured {:.1} Hz", peak);
        assert!(
            (peak - 1000.0).abs() <= 50.0,
            "dominant frequency drifted: {:.1} Hz",
            peak
        );
    }

    // ----------------------------------------------------------------
    // 3. 直通测试
    // ----------------------------------------------------------------
    #[test]
    fn passthrough_is_bit_exact() {
        let input = sine_stereo(440.0, 445.0, 44100.0, 20000, 0.5);
        let mut ts = TimeStretch::new(2);
        // 默认 rate = 1.0
        let mut out = Vec::new();
        ts.process(&input, &mut out);
        ts.flush(&mut out);
        assert_eq!(out.len(), input.len());
        assert_eq!(out, input);
    }

    #[test]
    fn passthrough_after_rate_change() {
        let input = sine(440.0, 44100.0, 44100, 0.5);
        let mut ts = TimeStretch::new(1);
        ts.set_rate(0.5);
        let mut stretched = Vec::new();
        ts.process(&input, &mut stretched);
        ts.flush(&mut stretched);
        // 切到 1.0 后续输入必须逐样本直通
        ts.set_rate(1.0);
        let tail = sine(880.0, 44100.0, 5000, 0.4);
        let mut out = Vec::new();
        ts.process(&tail, &mut out);
        ts.flush(&mut out);
        assert_eq!(out, tail);
        // 拉伸部分长度仍应约为 2 倍
        assert!((stretched.len() as f64 - 88200.0).abs() <= HS as f64);
    }

    // ----------------------------------------------------------------
    // 4. 常数信号测试
    // ----------------------------------------------------------------
    #[test]
    fn constant_signal_stays_constant() {
        for &rate in &[0.25, 0.5, 0.75, 1.5, 2.0, 4.0] {
            for &ch in &[1usize, 2] {
                let frames = 44100;
                let input = vec![0.5f32; frames * ch];
                let mut ts = TimeStretch::new(ch);
                ts.set_rate(rate);
                let mut out = Vec::new();
                ts.process(&input, &mut out);
                ts.flush(&mut out);
                let bad = out
                    .iter()
                    .enumerate()
                    .find(|(_, &v)| (v - 0.5).abs() > 1e-4);
                if let Some((i, v)) = bad {
                    panic!(
                        "rate={} ch={}: sample {} = {} (expected 0.5), len={}",
                        rate,
                        ch,
                        i,
                        v,
                        out.len()
                    );
                }
            }
        }
    }

    // ----------------------------------------------------------------
    // 5. 流式一致性测试
    // ----------------------------------------------------------------
    #[test]
    fn streaming_matches_single_shot() {
        let fs = 44100.0f32;
        let input = sine_stereo(440.0, 660.0, fs, 44100, 0.5);

        let mut a = TimeStretch::new(2);
        a.set_rate(0.8);
        let mut out_a = Vec::new();
        a.process(&input, &mut out_a);
        a.flush(&mut out_a);

        let mut b = TimeStretch::new(2);
        b.set_rate(0.8);
        let mut out_b = Vec::new();
        let chunk = 1000 * 2;
        let mut i = 0;
        while i < input.len() {
            let end = (i + chunk).min(input.len());
            b.process(&input[i..end], &mut out_b);
            i = end;
        }
        b.flush(&mut out_b);

        assert_eq!(out_a.len(), out_b.len(), "length mismatch");
        let total = out_a.len();
        let mid = total / 2;
        let seg = (44100usize).min(total / 4);
        let ra = rms(&out_a[mid - seg..mid + seg]);
        let rb = rms(&out_b[mid - seg..mid + seg]);
        let rd = rms_diff(&out_a[mid - seg..mid + seg], &out_b[mid - seg..mid + seg]);
        println!(
            "streaming: rms_a={:.6} rms_b={:.6} diff={:.8} rel={:.6}",
            ra,
            rb,
            rd,
            rd / ra.max(1e-12)
        );
        assert!(rd / ra.max(1e-12) < 0.05, "relative diff too large");
    }

    // ----------------------------------------------------------------
    // 6. reset 测试
    // ----------------------------------------------------------------
    #[test]
    fn reset_restarts_identically() {
        let input = sine_stereo(440.0, 441.0, 44100.0, 44100, 0.5);
        let mut ts = TimeStretch::new(2);
        ts.set_rate(0.5);
        let mut out1 = Vec::new();
        ts.process(&input, &mut out1);
        ts.flush(&mut out1);

        ts.reset();
        assert_eq!(ts.rate(), 0.5, "reset 不应清除倍率设置");
        let mut out2 = Vec::new();
        ts.process(&input, &mut out2);
        ts.flush(&mut out2);
        assert_eq!(out1.len(), out2.len());
        assert_eq!(out1, out2, "reset 后输出应与首次一致");
    }

    // ----------------------------------------------------------------
    // 7. 立体声 / 单声道
    // ----------------------------------------------------------------
    #[test]
    fn stereo_channels_stay_separate() {
        let fs = 44100.0f32;
        let input = sine_stereo(1000.0, 1500.0, fs, 44100, 0.5);
        let mut ts = TimeStretch::new(2);
        ts.set_rate(0.5);
        let mut out = Vec::new();
        ts.process(&input, &mut out);
        ts.flush(&mut out);
        assert_eq!(out.len() % 2, 0, "交错输出样本数必须是声道数整数倍");
        let frames = out.len() / 2;
        let mid = frames / 2;
        let l: Vec<f32> = (mid - 4096..mid + 4096).map(|f| out[f * 2]).collect();
        let r: Vec<f32> = (mid - 4096..mid + 4096).map(|f| out[f * 2 + 1]).collect();
        let fl = dominant_frequency(&l, fs, 400.0, 2500.0, 5.0);
        let fr = dominant_frequency(&r, fs, 400.0, 2500.0, 5.0);
        println!("stereo WSOLA: L peak={:.1} Hz, R peak={:.1} Hz", fl, fr);
        assert!((fl - 1000.0).abs() <= 50.0, "L channel drifted: {}", fl);
        assert!((fr - 1500.0).abs() <= 75.0, "R channel drifted: {}", fr);
    }

    #[test]
    fn mono_works() {
        // 单声道 rate=1 直通验证声道处理
        let input = sine(440.0, 44100.0, 20000, 0.5);
        let mut ts = TimeStretch::new(1);
        let mut out = Vec::new();
        ts.process(&input, &mut out);
        ts.flush(&mut out);
        assert_eq!(out, input);

        // 单声道 WSOLA 长度
        let mut ts2 = TimeStretch::new(1);
        ts2.set_rate(2.0);
        let mut out2 = Vec::new();
        ts2.process(&input, &mut out2);
        ts2.flush(&mut out2);
        let diff = out2.len() as f64 - 10000.0;
        println!("mono rate=2.0: out={} diff={}", out2.len(), diff);
        assert!(diff.abs() <= HS as f64, "diff={}", diff);
    }

    // ----------------------------------------------------------------
    // 8. 边界与鲁棒性（不允许 panic）
    // ----------------------------------------------------------------
    #[test]
    fn edge_cases_do_not_panic() {
        let mut ts = TimeStretch::new(2);
        let mut out = Vec::new();
        // 空输入
        ts.process(&[], &mut out);
        assert!(out.is_empty());
        ts.flush(&mut out);
        assert!(out.is_empty());

        // 非整数帧（立体声 1001 样本 -> 取整 500 帧）
        let odd = vec![0.25f32; 1001];
        ts.set_rate(0.5);
        ts.process(&odd, &mut out);
        ts.flush(&mut out);
        assert_eq!(out.len() % 2, 0);

        // 极端速率收敛
        ts.set_rate(100.0);
        assert_eq!(ts.rate(), 4.0);
        ts.set_rate(0.001);
        assert_eq!(ts.rate(), 0.25);
        ts.set_rate(f64::NAN);
        assert_eq!(ts.rate(), 1.0);
        ts.set_rate(0.5);

        // 一段极短的输入
        let tiny = vec![0.1f32, 0.2f32, 0.3f32];
        ts.process(&tiny, &mut out);
        ts.flush(&mut out);
        assert_eq!(out.len() % 2, 0);

        // 声道数 0 收敛为 1
        let mut ts0 = TimeStretch::new(0);
        let mono = vec![0.5f32; 100];
        let mut out0 = Vec::new();
        ts0.process(&mono, &mut out0);
        ts0.flush(&mut out0);
        assert!(!out0.is_empty());
        assert!(out0.iter().all(|sample| sample.is_finite()));

        // 速率中途切换不 panic、不爆音
        let input = sine(440.0, 44100.0, 44100, 0.5);
        let mut ts2 = TimeStretch::new(1);
        let mut out2 = Vec::new();
        ts2.set_rate(0.5);
        ts2.process(&input[..20000], &mut out2);
        ts2.set_rate(3.0);
        ts2.process(&input[20000..], &mut out2);
        ts2.flush(&mut out2);
        let peak = out2.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        println!("rate-switch peak abs = {}", peak);
        assert!(peak <= 1.5, "output blew up: {}", peak);
        assert!(out2.iter().all(|v| v.is_finite()), "non-finite output");
    }
}
