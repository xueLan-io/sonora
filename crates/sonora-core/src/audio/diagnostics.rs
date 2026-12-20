//! Offline, bounded source/pre-device measurements. Never captures speakers or changes DSP settings.
use super::{decoder::SourceDecoder, io_bridge::OUT_RATE, pipeline::TrackPipeline};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

#[derive(Debug, Serialize)]
pub struct SignalStats {
    pub sample_rate: u32,
    pub channels: usize,
    pub frames: usize,
    pub duration_ms: f64,
    pub rms_per_channel: Vec<f64>,
    pub peak_per_channel: Vec<f64>,
    pub lr_correlation: Option<f64>,
    pub mid_rms: Option<f64>,
    pub side_rms: Option<f64>,
}
pub fn measure(samples: &[f32], rate: u32, channels: usize) -> SignalStats {
    let frames = samples.len() / channels;
    let mut sum = vec![0.0; channels];
    let mut power = vec![0.0; channels];
    let mut peak = vec![0.0f64; channels];
    let (mut product, mut mid, mut side) = (0.0, 0.0, 0.0);
    for frame in samples.chunks_exact(channels) {
        for (i, &value) in frame.iter().enumerate() {
            let v = value as f64;
            sum[i] += v;
            power[i] += v * v;
            peak[i] = peak[i].max(v.abs());
        }
        if channels == 2 {
            let (l, r) = (frame[0] as f64, frame[1] as f64);
            product += l * r;
            mid += ((l + r) * 0.5).powi(2);
            side += ((l - r) * 0.5).powi(2);
        }
    }
    let n = frames.max(1) as f64;
    let correlation = if channels == 2 {
        let denom = ((power[0] - sum[0] * sum[0] / n).max(0.0)
            * (power[1] - sum[1] * sum[1] / n).max(0.0))
        .sqrt();
        (denom > 1e-15).then(|| ((product - sum[0] * sum[1] / n) / denom).clamp(-1.0, 1.0))
    } else {
        None
    };
    SignalStats {
        sample_rate: rate,
        channels,
        frames,
        duration_ms: frames as f64 * 1000.0 / rate as f64,
        rms_per_channel: power.iter().map(|v| (v / n).sqrt()).collect(),
        peak_per_channel: peak,
        lr_correlation: correlation,
        mid_rms: (channels == 2).then(|| (mid / n).sqrt()),
        side_rms: (channels == 2).then(|| (side / n).sqrt()),
    }
}

pub fn file_hash(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn write_wav(path: &Path, samples: &[f32], rate: u32, channels: usize) -> Result<(), String> {
    let bytes = (samples.len() * 4) as u32;
    let mut file = File::create_new(path).map_err(|e| e.to_string())?;
    let mut header = b"RIFF".to_vec();
    header.extend_from_slice(&(48 + bytes).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&3u16.to_le_bytes());
    header.extend_from_slice(&(channels as u16).to_le_bytes());
    header.extend_from_slice(&rate.to_le_bytes());
    header.extend_from_slice(&(rate * channels as u32 * 4).to_le_bytes());
    header.extend_from_slice(&(channels as u16 * 4).to_le_bytes());
    header.extend_from_slice(&32u16.to_le_bytes());
    header.extend_from_slice(b"fact");
    header.extend_from_slice(&4u32.to_le_bytes());
    header.extend_from_slice(&((samples.len() / channels) as u32).to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&bytes.to_le_bytes());
    file.write_all(&header).map_err(|e| e.to_string())?;
    let mut writer = std::io::BufWriter::new(file);
    for sample in samples {
        writer
            .write_all(&sample.to_le_bytes())
            .map_err(|e| e.to_string())?;
    }
    writer.flush().map_err(|e| e.to_string())
}

/// Creates a new directory and exports at most the first 10 seconds. Existing files are never replaced.
pub fn export(
    path: &Path,
    directory: &Path,
    output_device: Option<&str>,
) -> Result<serde_json::Value, String> {
    let hash_before = file_hash(path)?;
    let mut source = SourceDecoder::open(path)?;
    let (rate, channels) = (source.sample_rate(), source.channels());
    let limit = rate as usize * channels * 10;
    let mut raw = Vec::new();
    while !source.is_finished() && raw.len() < limit {
        source.decode(&mut raw, 1)?;
    }
    raw.truncate(limit);
    if raw.is_empty() {
        return Err("音频没有可分析的采样".into());
    }
    let mut output = Vec::new();
    let output_error = match TrackPipeline::open(path, OUT_RATE, 2, 1.0) {
        Ok(mut pipeline) => {
            while !pipeline.is_drained() && output.len() < (OUT_RATE as usize * 2 * 10) {
                pipeline.pull(&mut output, 8192)?;
            }
            output.truncate(OUT_RATE as usize * 2 * 10);
            None
        }
        Err(e) => Some(e),
    };
    let hash_after = file_hash(path)?;
    if hash_before != hash_after {
        return Err("分析期间源文件发生变化，请停止编辑后重试".into());
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let spectrum = super::lossless::analyze_pcm(&raw, channels, rate)
        .ok()
        .map(|analysis| {
            let (verdict, confidence, summary) =
                super::lossless::classify(&extension, &analysis);
            serde_json::json!({
                "verdict": verdict, "verdict_text": verdict.label(), "confidence": confidence,
                "summary": summary, "nyquist_hz": analysis.nyquist_hz,
                "reference_db": analysis.reference_db,
                "effective_cutoff_hz": analysis.effective_cutoff_hz,
                "cutoff_ratio": analysis.cutoff_ratio, "wall_drop_db": analysis.wall_drop_db,
                "high_band_db": analysis.high_band_db, "frames": analysis.frames,
                "bands": analysis.bands,
                "window": "source_decoded_first_at_most_10_seconds"
            })
        });
    let report = serde_json::json!({
        "schema":1,"input":path.to_string_lossy(),"input_sha256":hash_before,"input_unchanged":true,
        "window":"first_at_most_10_seconds", "output_device":output_device,
        "configured_output":{"sample_rate":OUT_RATE,"channels":2,"device_capture":false},
        "live_output_session":super::output::diagnostics(),
        "measurement_stage":"decoded source and pre-device pipeline; not speaker/Windows loopback capture",
        "processing":{"eq":false,"volume":false,"speed":1.0,"crossfade":false},
        "source":measure(&raw,rate,channels),"source_skipped_corrupt_packets":source.skipped_packets(),
        "spectrum":spectrum.clone(),
        "pre_device":if output.is_empty(){None}else{Some(measure(&output,OUT_RATE,2))},
        "output_error":output_error,"system_audio_effects":"not_measured",
        "acceptance":"Correlation and energy describe the test window. They do not prove subjective soundstage or device behavior."
    });
    std::fs::create_dir(directory).map_err(|e| e.to_string())?;
    write_wav(&directory.join("source-decoded.wav"), &raw, rate, channels)?;
    if !output.is_empty() {
        write_wav(
            &directory.join("pre-device-48000.wav"),
            &output,
            OUT_RATE,
            2,
        )?;
    }
    let bytes = serde_json::to_vec_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(directory.join("report.json"), bytes).map_err(|e| e.to_string())?;
    if let Some(spectrum) = &spectrum {
        let bytes = serde_json::to_vec_pretty(spectrum).map_err(|e| e.to_string())?;
        std::fs::write(directory.join("spectrum-analysis.json"), bytes)
            .map_err(|e| e.to_string())?;
    }
    Ok(report)
}
