//! Native stream-copy clipping. Source files are read-only; destinations use create_new.
mod adts;
mod flac;
mod mp3;
mod wav;

use sha2::{Digest, Sha256};
use std::{io::Write, path::Path};

#[derive(serde::Serialize, Clone, Debug)]
pub struct ClipReport {
    pub output: String,
    pub format: String,
    pub requested_start_ms: u64,
    pub requested_end_ms: u64,
    pub actual_start_ms: f64,
    pub actual_end_ms: f64,
    pub duration_ms: f64,
    pub source_sha256: String,
    pub output_sha256: String,
    pub selected_data_sha256: String,
    pub verification: String,
    pub warnings: Vec<String>,
}
pub(super) struct Prepared {
    pub bytes: Vec<u8>,
    pub rate: u32,
    pub start: u64,
    pub end: u64,
    pub data_hash: String,
    pub warnings: Vec<String>,
}
pub(super) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub(super) fn range(start: u64, end: u64, rate: u32, total: u64) -> Result<(u64, u64), String> {
    let start = (start as u128 * rate as u128 / 1000).min(u64::MAX as u128) as u64;
    let end = (end as u128 * rate as u128)
        .div_ceil(1000)
        .min(u64::MAX as u128) as u64;
    if start >= total || end <= start {
        return Err("剪辑范围超出音频或为空".into());
    }
    Ok((start, end.min(total)))
}

#[derive(serde::Serialize)]
pub struct ClipBounds {
    pub actual_start_ms: f64,
    pub actual_end_ms: f64,
    pub warnings: Vec<String>,
}

fn prepare(source: &Path, bytes: &[u8], start: u64, end: u64) -> Result<Prepared, String> {
    if start >= end {
        return Err("结束时间必须大于开始时间".into());
    }
    match source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "wav" => wav::prepare(bytes, start, end),
        "mp3" => mp3::prepare(bytes, start, end),
        "flac" => flac::prepare(source, bytes, start, end),
        "aac" => adts::prepare(bytes, start, end),
        "m4a" | "mp4" => {
            Err("AAC 原生剪辑支持 ADTS（.aac）；本期不支持 MP4/M4A 容器，不能仅改扩展名".into())
        }
        _ => Err("原生剪辑支持 WAV PCM/浮点、MP3、FLAC、AAC ADTS".into()),
    }
}

pub fn inspect(source: &Path, start: u64, end: u64) -> Result<ClipBounds, String> {
    if std::fs::metadata(source).map_err(|e| e.to_string())?.len() > 1024 * 1024 * 1024 {
        return Err("原生剪辑单个输入暂限 1 GiB".into());
    }
    let prepared = prepare(
        source,
        &std::fs::read(source).map_err(|e| e.to_string())?,
        start,
        end,
    )?;
    Ok(ClipBounds {
        actual_start_ms: prepared.start as f64 * 1000.0 / prepared.rate as f64,
        actual_end_ms: prepared.end as f64 * 1000.0 / prepared.rate as f64,
        warnings: prepared.warnings,
    })
}

pub fn clip(
    source: &Path,
    destination: &Path,
    start_ms: u64,
    end_ms: u64,
) -> Result<ClipReport, String> {
    if start_ms >= end_ms {
        return Err("结束时间必须大于开始时间".into());
    }
    if !source.is_file() {
        return Err("源文件不存在".into());
    }
    if destination.exists() {
        return Err("输出文件已存在，请选择新文件；不会覆盖源文件或任何已有文件".into());
    }
    if std::fs::metadata(source).map_err(|e| e.to_string())?.len() > 1024 * 1024 * 1024 {
        return Err("原生剪辑单个输入暂限 1 GiB".into());
    }
    let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
    let before = hash(&bytes);
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let prepared = prepare(source, &bytes, start_ms, end_ms)?;
    if destination
        .extension()
        .and_then(|e| e.to_str())
        .is_none_or(|e| !e.eq_ignore_ascii_case(&ext))
    {
        return Err(format!("输出扩展名必须为 .{ext}"));
    }
    // An internal format-specific check proves the compressed/sample payload survived.
    let output_hash = hash(&prepared.bytes);
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| e.to_string())?;
    let write = (|| {
        output.write_all(&prepared.bytes)?;
        output.sync_all()
    })();
    drop(output);
    if let Err(e) = write {
        let _ = std::fs::remove_file(destination);
        return Err(e.to_string());
    }
    let verify = (|| -> Result<(), String> {
        if super::diagnostics::file_hash(source)? != before {
            return Err("剪辑期间源文件被外部修改；已取消输出".into());
        }
        let mut decoder = super::decoder::SourceDecoder::open(destination)?;
        let mut decoded = Vec::new();
        let mut frames = 0u64;
        while !decoder.is_finished() {
            decoded.clear();
            decoder.decode(&mut decoded, 1)?;
            frames += decoded.len() as u64 / decoder.channels() as u64;
        }
        if frames == 0 || decoder.skipped_packets() != 0 {
            return Err("输出存在损坏帧，未通过可播放性校验".into());
        }
        if decoder.sample_rate() != prepared.rate {
            return Err("输出采样率校验失败".into());
        }
        if matches!(ext.as_str(), "wav" | "flac") && frames != prepared.end - prepared.start {
            return Err(format!(
                "输出采样数校验失败：{frames}，预期 {}",
                prepared.end - prepared.start
            ));
        }
        Ok(())
    })();
    if let Err(e) = verify {
        let _ = std::fs::remove_file(destination);
        return Err(e);
    }
    Ok(ClipReport {
        output: destination.to_string_lossy().into_owned(),
        format: ext,
        requested_start_ms: start_ms,
        requested_end_ms: end_ms,
        actual_start_ms: prepared.start as f64 * 1000.0 / prepared.rate as f64,
        actual_end_ms: prepared.end as f64 * 1000.0 / prepared.rate as f64,
        duration_ms: (prepared.end - prepared.start) as f64 * 1000.0 / prepared.rate as f64,
        source_sha256: before,
        output_sha256: output_hash,
        selected_data_sha256: prepared.data_hash,
        verification: "源文件哈希不变；输出完整解码无坏帧；选中 PCM 字节或压缩帧负载逐字节一致"
            .into(),
        warnings: prepared.warnings,
    })
}
