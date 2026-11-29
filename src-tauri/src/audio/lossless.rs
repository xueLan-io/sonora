//! 假无损检测：抽样解码 → 平均功率谱 → 高频截止与“断崖”判定。
//!
//! 只读取源文件并做离线分析，不改变播放状态、DSP 设置或源文件。分析使用随包
//! FFmpeg 解码（`media_compat::AudioReader`），缺少兼容组件时回退内置解码器。
//! 结论仅描述抽样窗口的频谱形态，不能替代盲听或编码器取证。

use rustfft::{num_complex::Complex, FftPlanner};
use serde::Serialize;
use std::path::Path;

use super::decoder::SourceDecoder;

pub const FFT_SIZE: usize = 16384;
const MAX_WINDOW_MS: u64 = 6_000;
const MAX_WINDOW_FRAMES: usize = 2_000_000;
const REFERENCE_LOW_HZ: f64 = 1_000.0;
const REFERENCE_HIGH_HZ: f64 = 4_000.0;
/// 相对 1–4 kHz 中位电平的“仍有内容”阈值；低于该值视为数字静音/噪声底。
const CONTENT_THRESHOLD_DB: f64 = -55.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// 高频能量延伸到奈奎斯特附近，符合无损特征。
    LosslessPlausible,
    /// 高频出现明显提前截止与陡降，疑似有损转码或升频。
    SuspiciousLossy,
    /// 截止位置/过渡不足以判定。
    Inconclusive,
    /// 源容器本身有损或无法确认，不做假无损判定。
    LossySource,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::LosslessPlausible => "符合无损特征",
            Self::SuspiciousLossy => "疑似有损转码",
            Self::Inconclusive => "无法确定",
            Self::LossySource => "有损/未知源",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BandLevel {
    /// 1/6 倍频程中心频率（Hz）。
    pub center_hz: f64,
    /// 相对 1–4 kHz 参考电平的 dB 值（参考点为 0 dB）。
    pub level_db: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpectralAnalysis {
    pub nyquist_hz: f64,
    /// 1–4 kHz 中位电平（绝对 dBFS 近似值，仅用于报告对照）。
    pub reference_db: f64,
    pub effective_cutoff_hz: f64,
    pub cutoff_ratio: f64,
    /// 截止点之后 1.05–1.25 倍截止频率处的落差（dB）。
    pub wall_drop_db: f64,
    /// 截止点以上到奈奎斯特的平均电平（相对参考电平，dB）。
    pub high_band_db: f64,
    pub frames: usize,
    pub bands: Vec<BandLevel>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SpectralReport {
    pub schema: u32,
    pub input: String,
    pub container: String,
    pub lossless_container: bool,
    pub decoder: String,
    pub nominal_sample_rate: u32,
    pub channels: usize,
    pub duration_ms: u64,
    pub windows: usize,
    pub frames_analyzed: usize,
    pub analyzed_ms: f64,
    pub nyquist_hz: f64,
    pub reference_db: f64,
    pub effective_cutoff_hz: f64,
    pub cutoff_ratio: f64,
    pub wall_drop_db: f64,
    pub high_band_db: f64,
    pub confidence: f64,
    pub verdict: Verdict,
    pub verdict_text: String,
    pub summary: String,
    pub bands: Vec<BandLevel>,
    pub notes: Vec<String>,
}

/// 容器后缀是否应被视为无损（无法从后缀确认的容器返回 false）。
pub fn lossless_container(extension: &str) -> bool {
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "flac" | "wav" | "wave" | "aif" | "aiff" | "ape" | "wv" | "tta" | "tak" | "shn" | "dsf"
            | "dff" | "alac"
    )
}

fn hann(size: usize) -> Vec<f32> {
    (0..size)
        .map(|i| {
            0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / (size - 1) as f64).cos()) as f32
        })
        .collect()
}

fn band_level_db(db: &[f64], bin_hz: f64, from_hz: f64, to_hz: f64) -> f64 {
    if db.is_empty() || bin_hz <= 0.0 {
        return f64::NEG_INFINITY;
    }
    let b0 = (from_hz / bin_hz).floor() as usize;
    let b1 = ((to_hz / bin_hz).ceil() as usize).max(b0 + 1);
    let end = b1.min(db.len());
    if end == 0 {
        return f64::NEG_INFINITY;
    }
    let begin = b0.min(end - 1);
    let mut values = db[begin..end].to_vec();
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // 75 分位：取“有内容”的一侧，避免单个泄漏 bin 抬高整段。
    values[((values.len() - 1) as f64 * 0.75).round() as usize]
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return f64::NEG_INFINITY;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    values[values.len() / 2]
}

/// 对已解码的 PCM 段做平均功率谱分析。`segments` 中各段必须是相同采样率/声道数，
/// 段与段之间不连续（避免拼接爆音污染频谱）。
pub fn analyze_segments(
    segments: &[Vec<f32>],
    channels: usize,
    sample_rate: u32,
) -> Result<SpectralAnalysis, String> {
    if sample_rate < 8_000 {
        return Err("采样率过低，无法做频谱分析".into());
    }
    let channels = channels.max(1);
    let window = hann(FFT_SIZE);
    let window_sum: f64 = window.iter().map(|w| *w as f64).sum();
    if window_sum <= 0.0 {
        return Err("分析窗无效".into());
    }
    let mut planner = FftPlanner::new();
    let fft = planner.plan_fft_forward(FFT_SIZE);
    let mut power = vec![0f64; FFT_SIZE / 2];
    let mut frames = 0usize;
    let mut buffer = vec![Complex::new(0f32, 0.0); FFT_SIZE];
    for segment in segments {
        let total_frames = segment.len() / channels;
        if total_frames < FFT_SIZE {
            continue;
        }
        let hop = FFT_SIZE / 2;
        let mut start = 0usize;
        while start + FFT_SIZE <= total_frames {
            for (i, slot) in buffer.iter_mut().enumerate() {
                let frame = start + i;
                let mut mono = 0.0f32;
                for c in 0..channels {
                    mono += segment[frame * channels + c];
                }
                *slot = Complex::new(mono / channels as f32 * window[i], 0.0);
            }
            fft.process(&mut buffer);
            for (k, value) in power.iter_mut().enumerate() {
                *value += buffer[k].norm_sqr() as f64;
            }
            frames += 1;
            start += hop;
        }
    }
    if frames == 0 {
        return Err("可分析音频不足（需要至少约 0.2 秒）".into());
    }
    let denominator = frames as f64 * window_sum * window_sum;
    for value in &mut power {
        *value = (*value / denominator).max(1e-30);
    }
    let bin_hz = sample_rate as f64 / FFT_SIZE as f64;
    let db: Vec<f64> = power.iter().map(|p| 10.0 * p.log10()).collect();
    let nyquist = sample_rate as f64 / 2.0;

    let mut reference_bins: Vec<f64> = db
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            let f = *i as f64 * bin_hz;
            (REFERENCE_LOW_HZ..=REFERENCE_HIGH_HZ.min(nyquist)).contains(&f)
        })
        .map(|(_, v)| *v)
        .collect();
    if reference_bins.is_empty() {
        reference_bins = db.iter().copied().filter(|v| v.is_finite()).collect();
    }
    let reference = median(&mut reference_bins);
    if !reference.is_finite() || reference < -120.0 {
        return Err("音频接近数字静音，无法分析".into());
    }

    let threshold = reference + CONTENT_THRESHOLD_DB;
    let mut cutoff = 0.0f64;
    let mut probe = nyquist.min(bin_hz * (db.len() - 1) as f64);
    while probe > 500.0 {
        let from = probe * 0.98;
        let to = (probe * 1.02).min(nyquist);
        if band_level_db(&db, bin_hz, from, to) >= threshold {
            cutoff = probe;
            break;
        }
        probe -= 50.0;
    }

    let cutoff_ratio = if nyquist > 0.0 { cutoff / nyquist } else { 0.0 };
    let wall_drop = if cutoff > 0.0 {
        let from = (cutoff * 1.05).min(nyquist);
        let to = (cutoff * 1.25).min(nyquist);
        if to > from + bin_hz {
            reference - band_level_db(&db, bin_hz, from, to)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let high_from = if cutoff > 0.0 {
        (cutoff * 1.05).min(nyquist * 0.98)
    } else {
        nyquist * 0.9
    };
    let high_band = reference - band_level_db(&db, bin_hz, high_from.max(bin_hz), nyquist);

    let mut bands = Vec::new();
    let mut center = REFERENCE_LOW_HZ;
    while center < nyquist * 0.995 {
        let half = 2f64.powf(1.0 / 12.0);
        let level = band_level_db(&db, bin_hz, center / half, (center * half).min(nyquist));
        bands.push(BandLevel {
            center_hz: (center * 10.0).round() / 10.0,
            level_db: if level.is_finite() {
                ((level - reference) * 10.0).round() / 10.0
            } else {
                -120.0
            },
        });
        center *= 2f64.powf(1.0 / 6.0);
    }

    Ok(SpectralAnalysis {
        nyquist_hz: nyquist,
        reference_db: (reference * 10.0).round() / 10.0,
        effective_cutoff_hz: cutoff,
        cutoff_ratio: (cutoff_ratio * 1000.0).round() / 1000.0,
        wall_drop_db: (wall_drop.min(120.0) * 10.0).round() / 10.0,
        high_band_db: (high_band * 10.0).round() / 10.0,
        frames,
        bands,
    })
}

/// 单段便捷入口（测试与离线导出复用）。
pub fn analyze_pcm(
    samples: &[f32],
    channels: usize,
    sample_rate: u32,
) -> Result<SpectralAnalysis, String> {
    analyze_segments(&[samples.to_vec()], channels, sample_rate)
}

/// 根据容器后缀与频谱形态给出判定、置信度与中文说明。
pub fn classify(
    extension: &str,
    analysis: &SpectralAnalysis,
) -> (Verdict, f64, String) {
    if !lossless_container(extension) {
        return (
            Verdict::LossySource,
            0.0,
            "源文件本身是有损或无法确认的容器，频谱仅作参考，不做假无损判定。".into(),
        );
    }
    if analysis.effective_cutoff_hz <= 0.0 {
        return (
            Verdict::Inconclusive,
            0.3,
            "抽样窗口内没有检测到可用的高频内容，无法判断。".into(),
        );
    }
    let ratio = analysis.cutoff_ratio;
    let wall = analysis.wall_drop_db;
    let cutoff_khz = analysis.effective_cutoff_hz / 1000.0;
    let nyquist_khz = analysis.nyquist_hz / 1000.0;
    let percent = ratio * 100.0;
    if ratio >= 0.95 {
        let confidence = (0.55 + (ratio - 0.95) * 8.0).min(0.95);
        (
            Verdict::LosslessPlausible,
            (confidence * 100.0).round() / 100.0,
            format!(
                "高频能量延伸至 {cutoff_khz:.1} kHz（奈奎斯特 {nyquist_khz:.1} kHz 的 {percent:.0}%），未发现明显提前截断，符合无损特征。"
            ),
        )
    } else if wall >= 35.0 {
        let confidence =
            (0.55 + (0.95 - ratio) * 1.5 + (wall / 200.0)).clamp(0.0, 0.97);
        (
            Verdict::SuspiciousLossy,
            (confidence * 100.0).round() / 100.0,
            format!(
                "高频在 {cutoff_khz:.1} kHz 出现约 {wall:.0} dB 的陡降，仅达奈奎斯特的 {percent:.0}%，疑似由有损音源转码或升频而来。"
            ),
        )
    } else {
        (
            Verdict::Inconclusive,
            0.4,
            format!(
                "高频截止约 {cutoff_khz:.1} kHz（奈奎斯特的 {percent:.0}%），但过渡不够陡峭，仅凭频谱无法确认。"
            ),
        )
    }
}

fn decode_window(
    path: &Path,
    start_ms: u64,
) -> Result<(Vec<f32>, u32, usize, &'static str), String> {
    let ffmpeg_error = if crate::media_compat::executable().is_some() {
        match decode_with_ffmpeg(path, start_ms) {
            Ok(value) => return Ok(value),
            Err(error) => Some(error),
        }
    } else {
        None
    };
    match decode_with_native(path, start_ms) {
        Ok(value) => Ok(value),
        Err(native) => Err(match ffmpeg_error {
            Some(media) => format!("FFmpeg 解码失败：{media}；内置解码失败：{native}"),
            None => native,
        }),
    }
}

fn decode_with_ffmpeg(
    path: &Path,
    start_ms: u64,
) -> Result<(Vec<f32>, u32, usize, &'static str), String> {
    let mut reader = crate::media_compat::AudioReader::open(path, start_ms)?;
    let sample_rate = reader.rate;
    let channels = reader.channels;
    let limit = ((sample_rate as u64 * MAX_WINDOW_MS / 1000) as usize)
        .min(MAX_WINDOW_FRAMES / channels.max(1))
        .max(1);
    let mut pcm = Vec::new();
    loop {
        let done = reader.decode(&mut pcm, 16)?;
        if done || pcm.len() / channels >= limit {
            break;
        }
    }
    pcm.truncate(limit * channels);
    Ok((pcm, sample_rate, channels, "ffmpeg"))
}

fn decode_with_native(
    path: &Path,
    start_ms: u64,
) -> Result<(Vec<f32>, u32, usize, &'static str), String> {
    let mut source = SourceDecoder::open(path)?;
    let sample_rate = source.sample_rate();
    let channels = source.channels();
    if start_ms > 0 {
        // 定位失败时从起点继续，仍能给出可用窗口。
        let _ = source.seek_ms(start_ms);
    }
    let limit = ((sample_rate as u64 * MAX_WINDOW_MS / 1000) as usize)
        .min(MAX_WINDOW_FRAMES / channels.max(1))
        .max(1);
    let mut pcm = Vec::new();
    while !source.is_finished() && pcm.len() / channels < limit {
        source.decode(&mut pcm, 4)?;
    }
    pcm.truncate(limit * channels);
    Ok((pcm, sample_rate, channels, "native"))
}

/// 分析一个本地音频文件；优先使用随包 FFmpeg 解码。
pub fn analyze_file(path: &Path) -> Result<SpectralReport, String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let duration_ms = crate::library::tags::parse_file(path)
        .map(|track| track.duration_ms)
        .unwrap_or(0);
    let positions: Vec<u64> = if duration_ms > 20_000 {
        vec![
            duration_ms * 10 / 100,
            duration_ms * 45 / 100,
            duration_ms * 80 / 100,
        ]
    } else {
        vec![0]
    };
    let mut segments: Vec<Vec<f32>> = Vec::new();
    let mut sample_rate = 0u32;
    let mut channels = 0usize;
    let mut decoder = "ffmpeg";
    let mut errors: Vec<String> = Vec::new();
    for position in &positions {
        match decode_window(path, *position) {
            Ok((pcm, rate, ch, used)) => {
                if pcm.is_empty() {
                    continue;
                }
                if sample_rate == 0 {
                    sample_rate = rate;
                    channels = ch;
                    decoder = used;
                }
                if rate == sample_rate && ch == channels {
                    segments.push(pcm);
                }
            }
            Err(error) => errors.push(error),
        }
    }
    if segments.is_empty() {
        return Err(errors
            .into_iter()
            .next()
            .unwrap_or_else(|| "无法解码音频用于频谱分析".into()));
    }
    let analysis = analyze_segments(&segments, channels, sample_rate)?;
    let (verdict, confidence, summary) = classify(&extension, &analysis);
    let is_lossless = lossless_container(&extension);
    let analyzed_ms = segments.iter().map(Vec::len).sum::<usize>() as f64
        / channels.max(1) as f64
        * 1000.0
        / sample_rate as f64;
    let mut notes = vec![
        "仅分析抽样窗口的频谱统计，不能证明母带来源；升频、EQ 重制或无损重编码可能影响结论。".into(),
        "参考电平取 1–4 kHz 的中位能量（0 dB），截止点按“高于参考电平 55 dB 以内”计。".into(),
    ];
    if !lossless_container(&extension) {
        notes.push("容器后缀为有损或未知格式，假无损判定不适用，仅展示频谱分布。".into());
    }
    if decoder == "native" {
        notes.push("未找到随包 FFmpeg，已使用内置解码器完成抽样。".into());
    }
    Ok(SpectralReport {
        schema: 1,
        input: path.to_string_lossy().into_owned(),
        container: extension,
        lossless_container: is_lossless,
        decoder: decoder.into(),
        nominal_sample_rate: sample_rate,
        channels,
        duration_ms,
        windows: segments.len(),
        frames_analyzed: analysis.frames,
        analyzed_ms: (analyzed_ms * 10.0).round() / 10.0,
        nyquist_hz: analysis.nyquist_hz,
        reference_db: analysis.reference_db,
        effective_cutoff_hz: analysis.effective_cutoff_hz,
        cutoff_ratio: analysis.cutoff_ratio,
        wall_drop_db: analysis.wall_drop_db,
        high_band_db: analysis.high_band_db,
        confidence,
        verdict,
        verdict_text: verdict.label().into(),
        summary,
        bands: analysis.bands,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(frames: usize, seed: u64) -> Vec<f32> {
        let mut state = seed.max(1);
        (0..frames)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                ((state >> 40) as f32 / (1u32 << 24) as f32 - 0.5) * 0.5
            })
            .collect()
    }

    /// Blackman 窗 sinc 低通，模拟有损编码器的高频硬截止。
    fn lowpass(samples: &[f32], sample_rate: u32, cutoff: f64) -> Vec<f32> {
        let taps = 511usize;
        let mid = (taps / 2) as f64;
        let mut kernel = Vec::with_capacity(taps);
        for i in 0..taps {
            let n = i as f64 - mid;
            let sinc = if n.abs() < 1e-9 {
                2.0 * cutoff / sample_rate as f64
            } else {
                (2.0 * std::f64::consts::PI * cutoff / sample_rate as f64 * n).sin()
                    / (std::f64::consts::PI * n)
            };
            let w = 0.42
                - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos()
                + 0.08 * (4.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos();
            kernel.push((sinc * w) as f32);
        }
        let sum: f32 = kernel.iter().sum();
        kernel.iter_mut().for_each(|value| *value /= sum);
        let mut out = vec![0f32; samples.len()];
        for i in 0..samples.len() {
            let mut acc = 0.0f32;
            for (j, weight) in kernel.iter().enumerate() {
                let source = i as isize + j as isize - mid as isize;
                if source >= 0 && (source as usize) < samples.len() {
                    acc += samples[source as usize] * weight;
                }
            }
            out[i] = acc;
        }
        out
    }

    #[test]
    fn full_band_noise_is_plausible_lossless() {
        let pcm = noise(44_100 * 4, 7);
        let analysis = analyze_segments(&[pcm], 1, 44_100).unwrap();
        assert!(analysis.cutoff_ratio > 0.9, "{analysis:?}");
        let (verdict, confidence, summary) = classify("flac", &analysis);
        assert_eq!(verdict, Verdict::LosslessPlausible, "{summary}");
        assert!(confidence > 0.5);
        assert!(!analysis.bands.is_empty());
        assert!(analysis.bands.iter().all(|band| band.level_db <= 1.0));
    }

    #[test]
    fn lowpassed_noise_is_flagged_as_lossy_transcode() {
        let pcm = lowpass(&noise(44_100 * 4, 11), 44_100, 16_000.0);
        let analysis = analyze_segments(&[pcm], 1, 44_100).unwrap();
        assert!(
            (analysis.effective_cutoff_hz - 16_000.0).abs() < 1_500.0,
            "cutoff {}",
            analysis.effective_cutoff_hz
        );
        assert!(analysis.wall_drop_db >= 35.0, "wall {}", analysis.wall_drop_db);
        let (verdict, _, summary) = classify("wav", &analysis);
        assert_eq!(verdict, Verdict::SuspiciousLossy, "{summary}");
    }

    #[test]
    fn lossy_container_is_not_judged() {
        let pcm = noise(44_100 * 2, 3);
        let analysis = analyze_segments(&[pcm], 1, 44_100).unwrap();
        let (verdict, confidence, _) = classify("mp3", &analysis);
        assert_eq!(verdict, Verdict::LossySource);
        assert_eq!(confidence, 0.0);
    }

    #[test]
    fn short_input_is_rejected() {
        assert!(analyze_segments(&[vec![0.0; 100]], 1, 44_100).is_err());
    }

    #[test]
    fn silence_is_rejected() {
        let analysis = analyze_segments(&[vec![0.0; 44_100]], 1, 44_100);
        assert!(analysis.is_err());
    }

    fn write_wav(path: &Path, samples: &[f32], rate: u32) {
        let bytes = (samples.len() * 2) as u32;
        let mut data = Vec::with_capacity(44 + bytes as usize);
        data.extend_from_slice(b"RIFF");
        data.extend_from_slice(&(36 + bytes).to_le_bytes());
        data.extend_from_slice(b"WAVEfmt ");
        data.extend_from_slice(&16u32.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&rate.to_le_bytes());
        data.extend_from_slice(&(rate * 2).to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes());
        data.extend_from_slice(&16u16.to_le_bytes());
        data.extend_from_slice(b"data");
        data.extend_from_slice(&bytes.to_le_bytes());
        for sample in samples {
            data.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
        }
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn ffmpeg_decode_detects_fake_flac_end_to_end() {
        if crate::media_compat::executable().is_none() {
            eprintln!("skip: bundled media component missing");
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "sonora-lossless-test-{}",
            crate::util::new_id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let full = noise(44_100 * 4, 21);
        let cut = lowpass(&noise(44_100 * 4, 23), 44_100, 16_000.0);
        let full_wav = dir.join("full.wav");
        let cut_wav = dir.join("cut.wav");
        write_wav(&full_wav, &full, 44_100);
        write_wav(&cut_wav, &cut, 44_100);
        for (source, target) in [(&full_wav, dir.join("full.flac")), (&cut_wav, dir.join("cut.flac"))] {
            let status = crate::media_compat::command()
                .unwrap()
                .args(["-v", "error", "-i"])
                .arg(source)
                .args(["-c:a", "flac"])
                .arg(&target)
                .status()
                .unwrap();
            assert!(status.success(), "encode {}", target.display());
        }
        let full_report = analyze_file(&dir.join("full.flac")).unwrap();
        let cut_report = analyze_file(&dir.join("cut.flac")).unwrap();
        assert_eq!(full_report.decoder, "ffmpeg");
        assert_ne!(full_report.verdict, Verdict::SuspiciousLossy, "{}", full_report.summary);
        assert_eq!(cut_report.verdict, Verdict::SuspiciousLossy, "{}", cut_report.summary);
        assert!(!cut_report.bands.is_empty());
        let json = serde_json::to_string(&cut_report).unwrap();
        assert!(json.contains("suspicious_lossy"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
