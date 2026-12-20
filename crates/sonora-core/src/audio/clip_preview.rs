//! Disposable source-rate previews. Export always uses the original compressed/sample payload.
use super::decoder::SourceDecoder;
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, serde::Serialize)]
pub struct Waveform {
    pub peaks: Vec<f32>,
    pub frames_per_peak: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub duration_ms: f64,
}

fn cancelled(flag: &AtomicBool) -> Result<(), String> {
    if flag.load(Ordering::Relaxed) {
        Err("预览已关闭".into())
    } else {
        Ok(())
    }
}

fn header(rate: u32, channels: u16, frames: u64) -> Result<Vec<u8>, String> {
    let size = frames
        .checked_mul(channels as u64 * 2)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v <= u32::MAX - 36)
        .ok_or("试听文件超过 WAV 长度限制")?;
    let mut out = b"RIFF".to_vec();
    out.extend((size + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(channels.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * channels as u32 * 2).to_le_bytes());
    out.extend((channels * 2).to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    Ok(out)
}

/// Stream decoding keeps PCM out of IPC and bounds peak memory even with incorrect duration tags.
pub fn prepare(
    source: &Path,
    destination: &Path,
    duration_hint: u64,
    cancel: &AtomicBool,
) -> Result<Waveform, String> {
    let mut decoder = SourceDecoder::open(source)?;
    let rate = decoder.sample_rate();
    let channels = u16::try_from(decoder.channels()).map_err(|_| "声道数量无效")?;
    if channels == 0 || channels > 2 {
        return Err("剪辑试听目前支持单声道或双声道音频".into());
    }
    let mut bucket_size = (duration_hint as u128 * rate as u128 / 1000)
        .div_ceil(32768)
        .clamp(1, u64::MAX as u128) as u64;
    let mut peaks = Vec::new();
    let mut peak = 0.0f32;
    let mut in_bucket = 0;
    let mut frames = 0u64;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(file);
    let job = (|| -> Result<Waveform, String> {
        writer
            .write_all(&header(rate, channels, 0)?)
            .map_err(|e| e.to_string())?;
        let mut decoded = Vec::new();
        while !decoder.is_finished() {
            cancelled(cancel)?;
            decoded.clear();
            decoder.decode(&mut decoded, 4)?;
            let mut pcm = Vec::with_capacity(decoded.len() * 2);
            for samples in decoded.chunks_exact(channels as usize) {
                for &sample in samples {
                    if !sample.is_finite() {
                        return Err("音频包含无效采样".into());
                    }
                    peak = peak.max(sample.abs().min(1.0));
                    pcm.extend(((sample.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
                }
                frames += 1;
                in_bucket += 1;
                if in_bucket == bucket_size {
                    peaks.push(peak);
                    peak = 0.0;
                    in_bucket = 0;
                    if peaks.len() == 65536 {
                        peaks = peaks.chunks_exact(2).map(|p| p[0].max(p[1])).collect();
                        bucket_size *= 2;
                    }
                }
            }
            header(rate, channels, frames)?;
            writer.write_all(&pcm).map_err(|e| e.to_string())?;
        }
        if frames == 0 || decoder.skipped_packets() > 0 {
            return Err("音频为空或存在损坏帧，无法生成可靠波形".into());
        }
        if in_bucket > 0 {
            peaks.push(peak);
        }
        cancelled(cancel)?;
        writer.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        writer
            .write_all(&header(rate, channels, frames)?)
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        Ok(Waveform {
            peaks,
            frames_per_peak: bucket_size,
            sample_rate: rate,
            channels,
            frames,
            duration_ms: frames as f64 * 1000.0 / rate as f64,
        })
    })();
    drop(writer);
    if job.is_err() {
        let _ = std::fs::remove_file(destination);
    }
    job
}

/// Cut the decoded proxy at sample boundaries, so native media ending/looping is exact.
pub fn segment(
    source: &Path,
    destination: &Path,
    wave: &Waveform,
    start_ms: u64,
    end_ms: u64,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let a = (start_ms as u128 * wave.sample_rate as u128 / 1000).min(wave.frames as u128) as u64;
    let b = (end_ms as u128 * wave.sample_rate as u128)
        .div_ceil(1000)
        .min(wave.frames as u128) as u64;
    if a >= b {
        return Err("试听范围为空".into());
    }
    let mut input = File::open(source).map_err(|e| e.to_string())?;
    input
        .seek(SeekFrom::Start(44 + a * wave.channels as u64 * 2))
        .map_err(|e| e.to_string())?;
    let output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(output);
    let result = (|| -> Result<(), String> {
        writer
            .write_all(&header(wave.sample_rate, wave.channels, b - a)?)
            .map_err(|e| e.to_string())?;
        let mut remaining = (b - a) * wave.channels as u64 * 2;
        let mut buffer = vec![0u8; 64 * 1024];
        while remaining > 0 {
            cancelled(cancel)?;
            let count = remaining.min(buffer.len() as u64) as usize;
            input
                .read_exact(&mut buffer[..count])
                .map_err(|e| e.to_string())?;
            writer
                .write_all(&buffer[..count])
                .map_err(|e| e.to_string())?;
            remaining -= count as u64;
        }
        writer.flush().map_err(|e| e.to_string())
    })();
    drop(writer);
    if result.is_err() {
        let _ = std::fs::remove_file(destination);
    }
    result
}
