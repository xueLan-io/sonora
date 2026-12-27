//! 声纹指纹（内容感知）：基于 `rusty-chromaprint`（MIT）的 Chromaprint 端口。
//!
//! 与 `fingerprint`（整文件 SHA-256，比特级逐字节校对）分工：
//! - SHA-256：文件字节完全一致（重定位、解密产物校验、字节相同副本判定）。
//! - 声纹：同一录音跨编码/封装/标签修改仍能认出（同曲去重、库整理）。
//!
//! 指纹以 Chromaprint Test2 配置计算，压缩存储为 zlib + base64 字符串。

use std::io::{Read, Write};
use std::path::Path;

use base64::Engine as _;
use rusty_chromaprint::{match_fingerprints, Configuration, Fingerprinter};

use crate::audio::decoder::SourceDecoder;

/// 对齐片段至少覆盖较短指纹的一半长度，才认为是同一录音。
pub const MIN_COVERAGE: f32 = 0.5;
/// 对齐片段的平均位错误上限（每个子指纹 32 位；8 ≈ 25% 位错误）。
pub const MAX_AVG_ERROR: f64 = 8.0;
/// 单文件最长参与指纹的样本数上限（约 6 小时 48 kHz 立体声），防止异常文件拖死扫描。
const MAX_SAMPLES: usize = 48_000 * 2 * 6 * 3600;
pub const MIN_FP_ITEMS: usize = 8;

fn config() -> Configuration {
    Configuration::preset_test2()
}

/// 对已解码的交错 16 位 PCM 计算 Chromaprint 指纹（raw u32 序列）。
pub fn fingerprint_pcm(
    sample_rate: u32,
    channels: u32,
    pcm: &[i16],
) -> Result<Vec<u32>, String> {
    let mut printer = Fingerprinter::new(&config());
    printer
        .start(sample_rate, channels.max(1))
        .map_err(|e| format!("声纹初始化失败：{e}"))?;
    printer.consume(pcm);
    printer.finish();
    Ok(printer.fingerprint().to_vec())
}

/// 解码音频文件并计算声纹指纹（使用播放同一套解码器，含 DSD / FFmpeg 回退）。
pub fn fingerprint_file(path: &Path) -> Result<Vec<u32>, String> {
    let mut decoder = SourceDecoder::open(path)?;
    let rate = decoder.sample_rate();
    let channels = decoder.channels().max(1) as u32;
    let mut printer = Fingerprinter::new(&config());
    printer
        .start(rate, channels)
        .map_err(|e| format!("声纹初始化失败：{e}"))?;
    let mut raw: Vec<f32> = Vec::new();
    let mut pcm: Vec<i16> = Vec::new();
    let mut consumed = 0usize;
    let mut rounds = 0usize;
    while !decoder.is_finished() && consumed < MAX_SAMPLES {
        rounds += 1;
        if rounds > 2_000_000 {
            return Err("解码轮次异常，已中止声纹计算".into());
        }
        raw.clear();
        decoder.decode(&mut raw, 16)?;
        if raw.is_empty() {
            continue;
        }
        pcm.clear();
        pcm.extend(
            raw.iter()
                .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16),
        );
        printer.consume(&pcm);
        consumed += pcm.len();
    }
    printer.finish();
    Ok(printer.fingerprint().to_vec())
}

/// 压缩存储：u32 小端字节 → zlib → 标准 base64（无填充）。
pub fn encode(fingerprint: &[u32]) -> String {
    let mut bytes = Vec::with_capacity(fingerprint.len() * 4);
    for value in fingerprint {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    if encoder.write_all(&bytes).is_err() {
        return String::new();
    }
    match encoder.finish() {
        Ok(packed) => base64::engine::general_purpose::STANDARD_NO_PAD.encode(packed),
        Err(_) => String::new(),
    }
}

/// 解码 `encode` 的输出；数据损坏或长度不对返回 None。
pub fn decode(text: &str) -> Option<Vec<u32>> {
    if text.is_empty() {
        return None;
    }
    let packed = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(text)
        .ok()?;
    let mut decoder = flate2::read::ZlibDecoder::new(packed.as_slice());
    let mut bytes = Vec::new();
    decoder.read_to_end(&mut bytes).ok()?;
    if bytes.len() % 4 != 0 {
        return None;
    }
    Some(
        bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect(),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct MatchReport {
    /// 对齐片段占较短指纹的比例（0..1）。
    pub coverage: f32,
    /// 对齐片段的平均位错误（越小越像）。
    pub avg_error: f64,
    /// 对齐片段时长（毫秒）。
    pub matched_ms: u64,
}

/// 对齐两段指纹并返回最佳对齐片段；太短或无法对齐返回 None。
pub fn compare(a: &[u32], b: &[u32]) -> Option<MatchReport> {
    if a.len() < MIN_FP_ITEMS || b.len() < MIN_FP_ITEMS {
        return None;
    }
    let config = config();
    let segments = match_fingerprints(a, b, &config).ok()?;
    let best = segments
        .into_iter()
        .max_by(|x, y| {
            x.items_count
                .cmp(&y.items_count)
                .then_with(|| y.score.total_cmp(&x.score))
        })?;
    let shortest = a.len().min(b.len()) as f32;
    Some(MatchReport {
        coverage: (best.items_count as f32 / shortest).clamp(0.0, 1.0),
        avg_error: best.score,
        matched_ms: (best.duration(&config) * 1000.0).max(0.0) as u64,
    })
}

/// 是否为同一录音（跨编码可认出；噪音/剪辑过短可能判否）。
pub fn is_same_recording(a: &[u32], b: &[u32]) -> bool {
    compare(a, b).is_some_and(|r| r.coverage >= MIN_COVERAGE && r.avg_error <= MAX_AVG_ERROR)
}

/// 是否可确信为**不同**录音（无对齐片段，或覆盖/位错误明显低于同一录音门槛）。
/// 用于拆开标签相同但内容不同的版本（例如同名 Live / 录音室）；指纹缺失或过短时
/// 返回 false（无法判断，调用方应沿用元数据分组，避免误拆）。
pub fn clearly_different(a: &[u32], b: &[u32]) -> bool {
    if a.len() < MIN_FP_ITEMS || b.len() < MIN_FP_ITEMS {
        return false;
    }
    match compare(a, b) {
        None => true,
        Some(report) => {
            report.coverage < MIN_COVERAGE * 0.6 || report.avg_error > MAX_AVG_ERROR * 1.5
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生成一段确定性的伪随机“音乐”：多正弦叠加 + 缓变包络，避免纯静音/单音。
    fn synth(seconds: usize, seed: u32) -> Vec<i16> {
        let rate = 44_100u32;
        let total = rate as usize * seconds;
        let mut state = seed | 1;
        let base = 160.0 + (seed % 9) as f32 * 43.0;
        let wobble = 0.4 + (seed % 5) as f32 * 0.37;
        (0..total)
            .map(|i| {
                let t = i as f32 / rate as f32;
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = ((state >> 9) as f32 / 8_388_608.0 - 1.0) * 0.12;
                let env = 0.55 + 0.45 * (t * wobble).sin();
                let note = (t * (0.8 + (seed % 4) as f32 * 0.45)).floor();
                let freq = base * (1.0 + 0.35 * (note * 1.7).sin().abs());
                let tone = 0.35 * (2.0 * std::f32::consts::PI * freq * t).sin()
                    + 0.25 * (2.0 * std::f32::consts::PI * freq * 2.01 * t).sin()
                    + 0.2 * (2.0 * std::f32::consts::PI * freq * 3.5 * t + (t * 2.3).sin()).sin();
                ((tone * env + noise) * 18_000.0).clamp(-32_767.0, 32_767.0) as i16
            })
            .collect()
    }

    #[test]
    fn encode_decode_roundtrip_and_corruption() {
        let fp = vec![0u32, 1, 0xdead_beef, 42, u32::MAX];
        let text = encode(&fp);
        assert!(!text.is_empty());
        assert_eq!(decode(&text).as_deref(), Some(fp.as_slice()));
        assert_eq!(decode(""), None);
        assert_eq!(decode("!!!not-base64!!!"), None);
        let garbage = base64::engine::general_purpose::STANDARD_NO_PAD.encode(b"short");
        assert_eq!(decode(&garbage), None);
    }

    #[test]
    fn same_pcm_matches_and_different_pcm_does_not() {
        let a = synth(20, 1);
        let b = synth(20, 2);
        let fa = fingerprint_pcm(44_100, 1, &a).unwrap();
        let fb = fingerprint_pcm(44_100, 1, &b).unwrap();
        assert!(fa.len() > 100);
        assert!(is_same_recording(&fa, &fa), "同一指纹应判为同一录音");
        let report = compare(&fa, &fa).unwrap();
        assert!(report.coverage > 0.9 && report.avg_error < 1.0);
        assert!(!is_same_recording(&fa, &fb), "不同音频不应判为同一录音");
        // 截取后半段（模拟剪辑/试听片段）仍应认出。
        let tail = &a[a.len() / 2..];
        let ftail = fingerprint_pcm(44_100, 1, tail).unwrap();
        let part = compare(&fa, &ftail).unwrap();
        assert!(part.coverage > 0.75, "coverage={}", part.coverage);
        assert!(is_same_recording(&fa, &ftail));
        assert!(!clearly_different(&fa, &fa), "同一指纹不能判为不同");
        assert!(clearly_different(&fa, &fb), "不同合成音频应可确信为不同");
        assert!(!clearly_different(&fa, &fa[..4]), "过短指纹无法判断");
        assert!(compare(&fa[..4], &fa).is_none());
    }

    #[test]
    fn chained_roundtrip_matches_after_storage() {
        let a = synth(12, 7);
        let fp = fingerprint_pcm(44_100, 1, &a).unwrap();
        let restored = decode(&encode(&fp)).unwrap();
        assert_eq!(fp, restored);
        assert!(is_same_recording(&fp, &restored));
    }
}
