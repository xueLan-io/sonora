//! FIR 卷积校正：把房间/耳机校正的脉冲响应（WAV）作用在输出帧上。
//!
//! 两级结构：
//! - [`FirSource`]：文件原始系数（不改动），可重复按会话采样率导出一份 [`FirCoeffs`]。
//! - [`FirFilter`]：带状态的均匀分块卷积（overlap-save + 频域延迟线），
//!   每个曲目管线各持一份，seek 时清空历史。
//!
//! 设计取舍：
//! - 只在管线里（引擎线程）跑，不进音频回调，因此可以容忍一次性分配；
//! - 系数按会话采样率重采样一次并缓存（窗函数 sinc，16 抽头/侧），不逐帧换算；
//! - 峰值归一：频响最大增益 > 1 时整体缩到 1，只做纯增益缩放，不改变校正形状，
//!   避免卷积本身把后续链路顶到削波。
//! - IR 声道数必须为 1（复制到全部输出声道）或等于输出声道数（逐声道独立）。
//!
//! 延迟：输出固定比输入晚一块（[`BLOCK`]，21 ms @48 kHz）加上线性相位 IR 自身的
//! 群延迟，代价是每首曲目末尾最多丢掉一块（上面两层淡入淡出会遮住这段）。
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::path::Path;
use std::sync::Arc;

/// 单块帧数。分块卷积的块越大单帧成本越低、延迟越高；21 ms 是听感与算力的折中。
const BLOCK: usize = 1024;
/// 支持的抽头上限（48 kHz 下约 2.7 秒，足够覆盖房间校正）。
pub const MAX_TAPS: usize = 131_072;
/// 支持的 IR 声道上限。
const MAX_IR_CHANNELS: usize = 8;
/// 重采样窗半宽（输入样本数）。
const RESAMPLE_HALF: i64 = 16;

/// 文件里的原始系数，采样率与当前会话无关。可克隆给多个管线共用。
#[derive(Debug)]
pub struct FirSource {
    /// 文件名（诊断与界面展示）
    pub name: String,
    /// 文件采样率
    pub rate: u32,
    /// IR 声道数（1 或与输出声道数相同）
    pub channels: usize,
    /// 抽头数
    pub taps: usize,
    /// 逐声道连续的系数，长度 `channels * taps`
    pub data: Vec<f32>,
    /// 峰值归一实际施加的增益（1.0 = 未缩放）
    pub applied_gain: f32,
    /// 归一前的最大频响增益
    pub peak_gain: f32,
}

impl FirSource {
    /// 读取 WAV 脉冲响应：PCM 16/24/32 位与 32 位浮点。
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("无法读取脉冲响应：{e}"))?;
        let (rate, channels, samples) = parse_wav(&bytes)?;
        if channels == 0 || channels > MAX_IR_CHANNELS {
            return Err(format!("脉冲响应声道数 {channels} 不支持"));
        }
        let frames = samples.len() / channels;
        if frames == 0 {
            return Err("脉冲响应为空".into());
        }
        if frames > MAX_TAPS {
            return Err(format!(
                "脉冲响应过长：{frames} 抽头（上限 {MAX_TAPS}，约 2.7 秒 @48 kHz）"
            ));
        }
        let mut data = samples;
        let peak_gain = peak_gain(&data, channels, frames);
        // 只在会削波时收缩：校正形状完全由相对系数决定，纯增益不改变音色。
        let applied_gain = if peak_gain > 1.0 { 1.0 / peak_gain } else { 1.0 };
        if applied_gain != 1.0 {
            for sample in data.iter_mut() {
                *sample *= applied_gain;
            }
        }
        let name = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "fir".into());
        Ok(Self {
            name,
            rate,
            channels,
            taps: frames,
            data,
            applied_gain,
            peak_gain,
        })
    }

    /// 按会话采样率导出可直接引用的系数；采样率相同则整块搬一次，不做插值。
    pub fn to_rate(&self, rate: u32) -> Arc<FirCoeffs> {
        let data = if rate == self.rate || self.taps == 1 {
            self.data.clone()
        } else {
            let mut out = Vec::with_capacity(self.channels * self.taps);
            for channel in 0..self.channels {
                let slice = &self.data[channel * self.taps..(channel + 1) * self.taps];
                out.extend(resample(slice, self.rate, rate));
            }
            out
        };
        let taps = data.len() / self.channels.max(1);
        Arc::new(FirCoeffs {
            name: self.name.clone(),
            rate,
            channels: self.channels,
            taps,
            data,
            // 一块缓冲（分块卷积必须凑满整块才能出数）+ 线性相位 IR 自身的群延迟
            latency_frames: BLOCK + taps.saturating_sub(1) / 2,
        })
    }
}

/// 界面与诊断用的卷积校正摘要（跟随 `PlayerState` 广播）。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FirSummary {
    pub name: String,
    pub taps: usize,
    pub rate: u32,
    pub channels: usize,
    pub peak_gain: f32,
    pub applied_gain: f32,
    /// 会话采样率下的算法延迟（毫秒）
    pub latency_ms: f32,
}

impl FirSource {
    /// 按当前会话采样率估算抽头数与延迟，供界面展示（不复制系数）。
    pub fn summary(&self, out_rate: u32) -> FirSummary {
        let out_rate = out_rate.max(8_000);
        let taps = if out_rate == self.rate {
            self.taps
        } else {
            (self.taps as f64 * out_rate as f64 / self.rate as f64)
                .round()
                .max(1.0) as usize
        };
        let latency = BLOCK + taps.saturating_sub(1) / 2;
        FirSummary {
            name: self.name.clone(),
            taps: self.taps,
            rate: self.rate,
            channels: self.channels,
            peak_gain: self.peak_gain,
            applied_gain: self.applied_gain,
            latency_ms: latency as f32 * 1000.0 / out_rate as f32,
        }
    }
}

/// 已在会话采样率上的系数，按 `Arc` 共享给各个管线。
#[derive(Debug)]
pub struct FirCoeffs {
    pub name: String,
    pub rate: u32,
    pub channels: usize,
    pub taps: usize,
    /// 逐声道连续，长度 `channels * taps`
    pub data: Vec<f32>,
    /// 可分块卷积引入的算法延迟（帧）：一块 + 线性相位 IR 的群延迟
    pub latency_frames: usize,
}

impl FirCoeffs {
    pub fn latency_ms(&self) -> f32 {
        self.latency_frames as f32 * 1000.0 / self.rate.max(1) as f32
    }
}

/// 带状态的均匀分块卷积。`process` 与输入等长输出，前若干帧是延迟补的静音。
pub struct FirFilter {
    channels: usize,
    block: usize,
    fft_size: usize,
    partitions: usize,
    /// 频域系数：每声道 `partitions * fft_size`；单声道 IR 时多声道共用同一份
    h: Vec<Arc<Vec<Complex<f32>>>>,
    /// 频域延迟线：每声道 `partitions * fft_size`
    fdl: Vec<Vec<Complex<f32>>>,
    /// 下一块写入的延迟线槽位
    pos: usize,
    /// 上一块输入（overlap 部分）
    hist: Vec<Vec<f32>>,
    /// 待处理输入（交错）
    inbox: Vec<f32>,
    /// 已产出、尚未取走的输出（交错）
    outbox: Vec<f32>,
    /// 单块输出的平面暂存（按声道写入后统一交错入 outbox）
    planar: Vec<f32>,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    window: Vec<Complex<f32>>,
    acc: Vec<Complex<f32>>,
    coefficients: Arc<FirCoeffs>,
}

impl FirFilter {
    /// `out_channels` 是管线实际输出的声道数。
    pub fn new(coefficients: Arc<FirCoeffs>, out_channels: usize) -> Result<Self, String> {
        let out_channels = out_channels.max(1);
        let ir_channels = coefficients.channels.max(1);
        if ir_channels != 1 && ir_channels != out_channels {
            return Err(format!(
                "脉冲响应有 {ir_channels} 个声道，与当前输出 {out_channels} 声道不匹配（需为 1 或与输出相同）"
            ));
        }
        let block = BLOCK;
        let fft_size = block * 2;
        let partitions = coefficients.taps.div_ceil(block).max(1);
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(fft_size);
        let ifft = planner.plan_fft_inverse(fft_size);
        // 频域系数：每声道每分区把 B 个抽头补零到 2B 后做一次正向变换。
        let mut h_by_channel = Vec::with_capacity(ir_channels);
        for channel in 0..ir_channels {
            let mut plane = vec![Complex::new(0.0, 0.0); partitions * fft_size];
            for partition in 0..partitions {
                let start = channel * coefficients.taps + partition * block;
                let end = (start + block).min((channel + 1) * coefficients.taps);
                let mut buffer = vec![Complex::new(0.0, 0.0); fft_size];
                for (offset, sample) in coefficients.data[start..end].iter().enumerate() {
                    buffer[offset] = Complex::new(*sample, 0.0);
                }
                fft.process(&mut buffer);
                plane[partition * fft_size..(partition + 1) * fft_size].copy_from_slice(&buffer);
            }
            h_by_channel.push(Arc::new(plane));
        }
        // 单声道 IR 让所有输出声道共用同一份频域系数，省一半内存。
        let h: Vec<Arc<Vec<Complex<f32>>>> = (0..out_channels)
            .map(|channel| {
                if ir_channels == 1 {
                    Arc::clone(&h_by_channel[0])
                } else {
                    Arc::clone(&h_by_channel[channel])
                }
            })
            .collect();
        // 输出侧预置一整块静音：分块卷积凑满才出数，预置一块可以把这段等待
        // 固定成「整段信号的固定延迟」，之后任意长度调用都不会中途插零而错位。
        let mut outbox = vec![0.0f32; block * out_channels];
        outbox.reserve(block * out_channels * 4);
        Ok(Self {
            channels: out_channels,
            block,
            fft_size,
            partitions,
            h,
            fdl: (0..out_channels)
                .map(|_| vec![Complex::new(0.0, 0.0); partitions * fft_size])
                .collect(),
            pos: 0,
            hist: vec![vec![0.0; block]; out_channels],
            inbox: Vec::with_capacity(block * out_channels * 2),
            outbox,
            planar: vec![0.0; block * out_channels],
            fft,
            ifft,
            window: vec![Complex::new(0.0, 0.0); fft_size],
            acc: vec![Complex::new(0.0, 0.0); fft_size],
            coefficients,
        })
    }

    pub fn coefficients(&self) -> &Arc<FirCoeffs> {
        &self.coefficients
    }

    pub fn latency_frames(&self) -> usize {
        self.coefficients.latency_frames
    }

    /// 丢弃历史（seek / 换曲）：延迟线、overlap 与未取走的数据全部清零，
    /// 输出侧重新预置一块静音，保证延迟与首播时一致。
    pub fn reset(&mut self) {
        for plane in self.fdl.iter_mut() {
            plane.fill(Complex::new(0.0, 0.0));
        }
        for history in self.hist.iter_mut() {
            history.fill(0.0);
        }
        self.pos = 0;
        self.inbox.clear();
        self.outbox.clear();
        self.outbox.resize(self.block * self.channels, 0.0);
    }

    /// 就地过滤交错帧，长度保持不变（不足的尾部按延迟补零）。
    pub fn process(&mut self, data: &mut [f32]) {
        if data.is_empty() {
            return;
        }
        self.inbox.extend_from_slice(data);
        while self.inbox.len() >= self.block * self.channels {
            self.process_block();
            self.inbox.drain(..self.block * self.channels);
        }
        let wanted = data.len().min(self.outbox.len());
        data[..wanted].copy_from_slice(&self.outbox[..wanted]);
        for sample in data[wanted..].iter_mut() {
            *sample = 0.0;
        }
        self.outbox.drain(..wanted);
    }

    fn process_block(&mut self) {
        let block = self.block;
        let channels = self.channels;
        let fft_size = self.fft_size;
        let partitions = self.partitions;
        // 借用拆分：把两块 scratch 取出来，避免同时借用多个 self 字段。
        let mut window = std::mem::take(&mut self.window);
        let mut acc = std::mem::take(&mut self.acc);
        let mut planar = std::mem::take(&mut self.planar);
        for channel in 0..channels {
            for k in 0..block {
                window[k] = Complex::new(self.hist[channel][k], 0.0);
                window[block + k] = Complex::new(self.inbox[k * channels + channel], 0.0);
            }
            self.fft.process(&mut window);
            let plane = &mut self.fdl[channel];
            plane[self.pos * fft_size..(self.pos + 1) * fft_size].copy_from_slice(&window);
            let h = Arc::clone(&self.h[channel]);
            acc.fill(Complex::new(0.0, 0.0));
            for partition in 0..partitions {
                // 频域延迟线：当前块与第 p 个分区之间隔着 p 块。
                let slot = (self.pos + partitions - partition) % partitions;
                let delayed = &plane[slot * fft_size..(slot + 1) * fft_size];
                let coefficients = &h[partition * fft_size..(partition + 1) * fft_size];
                for (sum, (x, y)) in acc.iter_mut().zip(delayed.iter().zip(coefficients)) {
                    *sum += *x * *y;
                }
            }
            self.ifft.process(&mut acc);
            // overlap-save：只有后 B 个样本是有效的线性卷积结果。
            let scale = 1.0 / fft_size as f32;
            for k in 0..block {
                planar[k * channels + channel] = acc[block + k].re * scale;
            }
            for k in 0..block {
                self.hist[channel][k] = self.inbox[k * channels + channel];
            }
        }
        self.outbox.extend_from_slice(&planar);
        self.planar = planar;
        self.window = window;
        self.acc = acc;
        self.pos = (self.pos + 1) % partitions;
    }
}

/// 解析 WAV：返回 (采样率, 声道数, 交错 f32 样本)。
fn parse_wav(bytes: &[u8]) -> Result<(u32, usize, Vec<f32>), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("不是 WAV 文件（需要 RIFF/WAVE 头）".into());
    }
    let mut offset = 12usize;
    let mut format: Option<(u16, usize, u32, u16, u16)> = None;
    let mut data: Option<Vec<f32>> = None;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let body = offset + 8;
        let end = (body + size).min(bytes.len());
        match id {
            b"fmt " if end >= body + 16 => {
                let tag = u16::from_le_bytes(bytes[body..body + 2].try_into().unwrap());
                let channels = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().unwrap());
                let rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().unwrap());
                let align = u16::from_le_bytes(bytes[body + 12..body + 14].try_into().unwrap());
                let bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().unwrap());
                // WAVE_FORMAT_EXTENSIBLE 的真实编码在 SubFormat GUID 头两字节。
                let effective = if tag == 0xfffe && end >= body + 26 {
                    u16::from_le_bytes(bytes[body + 24..body + 26].try_into().unwrap())
                } else {
                    tag
                };
                format = Some((effective, channels.max(1) as usize, rate, bits, align.max(1)));
            }
            b"data" => {
                let Some((tag, channels, _, bits, align)) = format else {
                    return Err("WAV 的 data 块出现在 fmt 之前".into());
                };
                let float = tag == 3;
                if !float && tag != 1 {
                    return Err(format!("WAV 编码 {tag} 不支持（需要 PCM 或 32 位浮点）"));
                }
                let width = bits as usize / 8;
                if width == 0 || align as usize > width.saturating_mul(channels) {
                    return Err("WAV 的块对齐不合法".into());
                }
                let frames = (end - body) / align as usize;
                let mut samples = Vec::with_capacity(frames * channels);
                for frame in 0..frames {
                    for channel in 0..channels {
                        let at = body + frame * align as usize + channel * width;
                        samples.push(read_sample(bytes, at, bits, float)?);
                    }
                }
                data = Some(samples);
            }
            _ => {}
        }
        offset = body + size + (size & 1);
    }
    let Some((_, channels, rate, _, _)) = format else {
        return Err("WAV 缺少 fmt 块".into());
    };
    let Some(samples) = data else {
        return Err("WAV 缺少 data 块".into());
    };
    Ok((rate, channels, samples))
}

fn read_sample(bytes: &[u8], at: usize, bits: u16, float: bool) -> Result<f32, String> {
    if at + bits as usize / 8 > bytes.len() {
        return Err("WAV 数据块长度不足".into());
    }
    if float {
        if bits != 32 {
            return Err(format!("{bits} 位浮点 WAV 不支持"));
        }
        let raw = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        return Ok(f32::from_bits(raw));
    }
    Ok(match bits {
        16 => i16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()) as f32 / 32768.0,
        24 => {
            // 24 位小端：最低字节在前，最高字节做符号扩展
            let high = if bytes[at + 2] & 0x80 != 0 { 0xff } else { 0x00 };
            let raw = i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], high]);
            raw as f32 / 8_388_608.0
        }
        32 => i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as f32 / 2_147_483_648.0,
        other => return Err(format!("{other} 位 PCM 不支持")),
    })
}

/// 窗函数 sinc 重采样：降采样时收窄截止频率并乘回 `cutoff` 保持直流增益。
fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let ratio = to as f64 / from as f64;
    let length = (input.len() as f64 * ratio).round().max(1.0) as usize;
    let cutoff = ratio.min(1.0);
    let mut out = vec![0.0f32; length];
    for (index, slot) in out.iter_mut().enumerate() {
        let center = index as f64 / ratio;
        let base = center.floor() as i64;
        let frac = center - base as f64;
        let mut acc = 0.0f64;
        for tap in -RESAMPLE_HALF + 2..=RESAMPLE_HALF {
            let source = base + tap;
            if source < 0 || source as usize >= input.len() {
                continue;
            }
            let distance = tap as f64 - frac;
            let angle = std::f64::consts::PI * distance * cutoff;
            let sinc = if angle.abs() < 1e-9 {
                1.0
            } else {
                angle.sin() / angle
            };
            let x = distance / RESAMPLE_HALF as f64;
            let window = 0.42 + 0.5 * (std::f64::consts::PI * x).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * x).cos();
            acc += f64::from(input[source as usize]) * sinc * cutoff * window;
        }
        *slot = acc as f32;
    }
    out
}

/// 逐声道频响的最大增益（用于判断卷积本身会不会把信号顶过 0 dBFS）。
fn peak_gain(data: &[f32], channels: usize, taps: usize) -> f32 {
    let size = (taps * 2).next_power_of_two().max(1024);
    let mut planner = FftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(size);
    let mut peak = 0.0f32;
    let mut buffer = vec![Complex::new(0.0, 0.0); size];
    for channel in 0..channels {
        buffer.fill(Complex::new(0.0, 0.0));
        for (offset, sample) in data[channel * taps..(channel + 1) * taps].iter().enumerate() {
            buffer[offset] = Complex::new(*sample, 0.0);
        }
        fft.process(&mut buffer);
        for value in buffer.iter() {
            peak = peak.max(value.norm());
        }
    }
    peak
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_wav(path: &Path, rate: u32, channels: u16, bits: u16, samples: &[f32]) {
        let float = bits == 32 && samples.iter().any(|s| s.fract() != 0.0);
        let (tag, bits) = if float { (3u16, 32u16) } else { (1u16, bits) };
        let width = bits as usize / 8;
        let align = width as u16 * channels;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(align)).to_le_bytes());
        bytes.extend_from_slice(&align.to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        let body = (samples.len() / channels as usize) as u32 * u32::from(align);
        bytes.extend_from_slice(&body.to_le_bytes());
        for sample in samples {
            match (tag, bits) {
                (3, _) => bytes.extend_from_slice(&sample.to_le_bytes()),
                (_, 16) => bytes.extend_from_slice(&((sample * 32767.0) as i16).to_le_bytes()),
                (_, 32) => bytes.extend_from_slice(&((sample * 2_147_483_647.0) as i32).to_le_bytes()),
                (_, 24) => {
                    let raw = (sample * 8_388_607.0) as i32;
                    bytes.extend_from_slice(&raw.to_le_bytes()[..3]);
                }
                _ => unreachable!(),
            }
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    fn source(taps: &[f32], rate: u32, channels: usize) -> FirSource {
        FirSource::load(&{
            let path = std::env::temp_dir().join(format!(
                "sonora-fir-{}-{:?}.wav",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            write_wav(&path, rate, channels as u16, 16, taps);
            path
        })
        .unwrap()
    }

    #[test]
    fn wav_loader_reads_all_supported_widths() {
        let dir = std::env::temp_dir().join(format!("sonora-fir-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for bits in [16u16, 24, 32] {
            let path = dir.join(format!("ir{bits}.wav"));
            write_wav(&path, 48_000, 1, bits, &[0.5, -0.25, 0.125]);
            let source = FirSource::load(&path).unwrap();
            assert_eq!(source.taps, 3, "{bits} 位抽头数");
            assert_eq!(source.rate, 48_000);
            for (got, want) in source.data.iter().zip([0.5f32, -0.25, 0.125]) {
                assert!((got - want).abs() < 1e-3, "{bits} 位：{got} vs {want}");
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn identity_ir_delivers_the_signal_after_block_latency() {
        let source = source(&[1.0], 48_000, 1);
        let coefficients = source.to_rate(48_000);
        let mut filter = FirFilter::new(coefficients, 2).unwrap();
        let frames = BLOCK * 3;
        let mut data: Vec<f32> = (0..frames).flat_map(|i| [i as f32 * 0.001, 0.25]).collect();
        let original = data.clone();
        filter.process(&mut data);
        // 首块还没凑满：整块静音
        assert!(data[..BLOCK * 2].iter().all(|s| *s == 0.0));
        // 之后的块逐帧还原（考虑线性相位 0 抽头群延迟 + 一块缓冲）
        for frame in 0..BLOCK {
            let index = (BLOCK + frame) * 2;
            assert!((data[index] - original[frame * 2]).abs() < 1e-4, "帧 {frame}");
            assert!((data[index + 1] - 0.25).abs() < 1e-4);
        }
    }

    #[test]
    fn three_tap_ir_delays_programme_by_one_sample() {
        // [0, 1, 0]：纯延迟一个样本的线性相位 IR
        let source = source(&[0.0, 1.0, 0.0], 48_000, 1);
        let mut filter = FirFilter::new(source.to_rate(48_000), 1).unwrap();
        let frames = BLOCK * 2;
        let mut data: Vec<f32> = (0..frames).map(|i| (i % 7) as f32 * 0.1).collect();
        let original = data.clone();
        filter.process(&mut data);
        assert!(data[BLOCK].abs() < 1e-4, "首帧没有前一个样本，应为静音");
        for frame in 1..BLOCK {
            let index = BLOCK + frame;
            assert!((data[index] - original[frame - 1]).abs() < 1e-4, "帧 {frame}");
        }
    }

    #[test]
    fn greater_than_unity_response_is_scaled_to_avoid_clipping() {
        // 两抽头相加的直流增益 1.5 > 1，需要整体缩到 1.0
        let source = source(&[0.75, 0.75], 48_000, 1);
        assert!((source.peak_gain - 1.5).abs() < 1e-2, "{}", source.peak_gain);
        assert!((source.applied_gain - 1.0 / 1.5).abs() < 1e-2, "{}", source.applied_gain);
        let mut filter = FirFilter::new(source.to_rate(48_000), 1).unwrap();
        let mut data = vec![0.9f32; BLOCK * 2];
        filter.process(&mut data);
        assert!(data.iter().all(|s| s.abs() <= 1.0), "归一后不应超过满量程");
        // 两抽头有两帧的建立过程，稳态应原样通过
        assert!((data[BLOCK + 8] - 0.9).abs() < 1e-3, "归一后应原样通过：{}", data[BLOCK + 8]);
    }

    #[test]
    fn per_channel_irs_stay_independent() {
        // 左声道 ×1，右声道 ×0.5
        let source = source(&[1.0, 0.5], 48_000, 2);
        let mut filter = FirFilter::new(source.to_rate(48_000), 2).unwrap();
        let mut data = vec![0.0f32; BLOCK * 4];
        for frame in 0..BLOCK * 2 {
            data[frame * 2] = 0.8;
            data[frame * 2 + 1] = 0.8;
        }
        filter.process(&mut data);
        assert!((data[BLOCK * 2] - 0.8).abs() < 1e-3, "左 {data:?}");
        assert!((data[BLOCK * 2 + 1] - 0.4).abs() < 1e-3, "右");
    }

    #[test]
    fn mismatched_ir_channels_are_rejected() {
        let source = source(&[1.0, 1.0, 1.0, 1.0], 48_000, 2);
        let error = FirFilter::new(source.to_rate(48_000), 6).err().expect("应拒绝");
        assert!(error.contains("声道"), "{error}");
    }

    #[test]
    fn resampling_keeps_dc_gain_and_length() {
        // 常量 IR 且直流增益为 1，避免峰值归一参与进来
        let source = source(&[1.0 / 64.0; 64], 44_100, 1);
        let coefficients = source.to_rate(48_000);
        assert!((coefficients.taps as i64 - 70).abs() <= 1, "{}", coefficients.taps);
        let expected = 1.0 / 64.0;
        assert!(
            (coefficients.data[32] - expected).abs() < expected * 0.05,
            "直流增益 {} 应接近 {expected}",
            coefficients.data[32]
        );
    }

    #[test]
    fn reset_clears_history_between_seeks() {
        let source = source(&[1.0], 48_000, 1);
        let mut filter = FirFilter::new(source.to_rate(48_000), 1).unwrap();
        let mut data = vec![0.5f32; BLOCK * 2];
        filter.process(&mut data);
        filter.reset();
        let mut again = vec![0.5f32; BLOCK * 2];
        filter.process(&mut again);
        assert!(again[..BLOCK].iter().all(|s| *s == 0.0), "重置后应重新等一块");
    }
}
