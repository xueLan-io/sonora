//! 响度测量（EBU R128 / ReplayGain 2.0）：为缺少 ReplayGain/R128 标签的曲目补算播放增益。
//!
//! 依赖 `ebur128`（MIT，纯 Rust）。结果写独立表 `loudness`（键为曲目 id），
//! 不改动音频文件，也不改曲目记录；播放时仅当标签缺失才回退到这里的实测值。
//! CUE 虚拟分轨不在此测量。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use ebur128::{EbuR128, Mode};

use crate::audio::decoder::SourceDecoder;
use crate::db::Db;
use crate::error::AppResult;
use crate::models::{LoudnessMeasurement, Track};

/// 单文件参与测量的样本上限（约 6 小时 48 kHz 立体声），防止异常文件拖死扫描。
const MAX_SAMPLES: usize = 48_000 * 2 * 6 * 3600;
/// 每次从解码器取出的最大数据包数。
const DECODE_PACKETS: usize = 64;
/// 每累计多少首测量结果提交一次，长任务被取消时已算部分仍可复用。
const COMMIT_BATCH: usize = 16;
/// EBU R128 绝对门限；低于它的综合响度来自静音或过短音频，给不出有意义的增益。
const MIN_LUFS: f64 = -70.0;
/// 误差明细上限（给诊断和提示用，完整计数看 failed）。
const MAX_ERRORS: usize = 20;

fn new_meter(rate: u32, channels: u32) -> Result<EbuR128, String> {
    if channels == 0 || channels > 64 {
        return Err(format!("声道数超出响度测量范围（{channels}）"));
    }
    if !(16..=2_822_400).contains(&rate) {
        return Err(format!("采样率超出响度测量范围（{rate} Hz）"));
    }
    EbuR128::new(channels, rate, Mode::I | Mode::TRUE_PEAK)
        .map_err(|e| format!("响度计初始化失败：{e}"))
}

fn finish(meter: &EbuR128, channels: u32) -> Result<LoudnessMeasurement, String> {
    let lufs = meter
        .loudness_global()
        .map_err(|e| format!("响度读取失败：{e}"))?;
    if !lufs.is_finite() || lufs < MIN_LUFS {
        return Err("音频过短或近乎静音，无法测得响度".into());
    }
    // 真峰值按声道取最大（过采样插值，线性幅度 1.0 = 0 dBTP）
    let mut peak = 0.0f64;
    for channel in 0..channels {
        let value = meter
            .true_peak(channel)
            .map_err(|e| format!("峰值读取失败：{e}"))?;
        if value.is_finite() {
            peak = peak.max(value);
        }
    }
    Ok(LoudnessMeasurement {
        lufs,
        true_peak: peak.max(0.0),
        file_modified_ms: None,
    })
}

/// 对一段交错 f32 PCM 测量综合响度与真峰值。
pub fn measure_interleaved(
    rate: u32,
    channels: u32,
    samples: &[f32],
) -> Result<LoudnessMeasurement, String> {
    let channels = channels.max(1);
    let mut meter = new_meter(rate, channels)?;
    let frames = samples.len() / channels as usize;
    if frames == 0 {
        return Err("音频过短或近乎静音，无法测得响度".into());
    }
    meter
        .add_frames_f32(&samples[..frames * channels as usize])
        .map_err(|e| format!("响度测量失败：{e}"))?;
    finish(&meter, channels)
}

/// 解码音频文件并测量综合响度与真峰值（与播放、声纹共用同一解码器，含 DSD / FFmpeg 回退）。
pub fn measure_file(path: &Path) -> Result<LoudnessMeasurement, String> {
    let mut decoder = SourceDecoder::open(path)?;
    let rate = decoder.sample_rate();
    let channels = decoder.channels().max(1) as u32;
    let mut meter = new_meter(rate, channels)?;
    let mut raw: Vec<f32> = Vec::new();
    let mut consumed = 0usize;
    let mut rounds = 0usize;
    while !decoder.is_finished() && consumed < MAX_SAMPLES {
        rounds += 1;
        if rounds > 2_000_000 {
            return Err("解码轮次异常，已中止响度分析".into());
        }
        raw.clear();
        decoder.decode(&mut raw, DECODE_PACKETS)?;
        if raw.is_empty() {
            continue;
        }
        let frame_len = channels as usize;
        let frames = raw.len() / frame_len;
        if frames == 0 {
            continue;
        }
        meter
            .add_frames_f32(&raw[..frames * frame_len])
            .map_err(|e| format!("响度测量失败：{e}"))?;
        consumed += frames * frame_len;
    }
    if consumed == 0 {
        return Err("没有可解码的音频数据".into());
    }
    finish(&meter, channels)
}

#[derive(serde::Serialize, Clone, Debug, Default, PartialEq)]
pub struct LoudnessStatus {
    /// 可参与分析的整轨曲目数（文件存在、非 CUE 虚拟分轨）
    pub total: usize,
    /// 文件标签已带 ReplayGain/R128 增益
    pub tagged: usize,
    /// 无标签但已有实测结果
    pub measured: usize,
    /// 无标签且尚未实测（扫描对象）
    pub missing: usize,
}

#[derive(serde::Serialize, Clone, Debug, Default, PartialEq)]
pub struct LoudnessScanReport {
    /// 本次新测得并落盘的曲目数
    pub measured: usize,
    /// 标签已带增益、无需测量的曲目数
    pub tagged: usize,
    /// 之前已测过、跳过的曲目数
    pub cached: usize,
    /// 无法测量（损坏、过短、近乎静音等）的曲目数
    pub failed: usize,
    /// 用户请求取消后提前结束；已测得部分保留
    #[serde(default)]
    pub cancelled: bool,
    /// 部分失败原因（最多 `MAX_ERRORS` 条）
    #[serde(default)]
    pub errors: Vec<String>,
}

fn measurable(track: &Track) -> bool {
    !track.id.starts_with("cue-")
        && track.cue_start_ms == 0
        && Path::new(&track.path).is_file()
}

/// 取该曲目仍然有效的实测值：文件修改时间对不上说明文件被替换过，按未测量处理。
fn cached_for<'a>(
    cached: &'a std::collections::HashMap<String, LoudnessMeasurement>,
    track: &Track,
) -> Option<&'a LoudnessMeasurement> {
    cached
        .get(&track.id)
        .filter(|m| m.file_modified_ms == track.file_modified_ms)
}

/// 当前响度数据覆盖情况（不触发测量）。
pub fn status(db: &Db) -> AppResult<LoudnessStatus> {
    let cached = db.all_loudness()?;
    let mut result = LoudnessStatus::default();
    for track in db.all_tracks()?.into_iter().filter(|t| measurable(t)) {
        result.total += 1;
        if track.replay_gain_db.is_some() {
            result.tagged += 1;
        } else if cached_for(&cached, &track).is_some() {
            result.measured += 1;
        } else {
            result.missing += 1;
        }
    }
    Ok(result)
}

/// 为所有「无标签且尚未实测」的曲目测量响度并写入 `loudness` 表。
pub fn scan_missing(
    db: &Db,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(usize, usize, &str),
) -> AppResult<LoudnessScanReport> {
    let cached = db.all_loudness()?;
    let tracks: Vec<Track> = db.all_tracks()?.into_iter().filter(measurable).collect();
    let total = tracks.len();
    let mut report = LoudnessScanReport::default();
    let mut pending: Vec<(String, LoudnessMeasurement)> = Vec::new();
    for (index, track) in tracks.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        on_progress(index + 1, total, &track.title);
        if track.replay_gain_db.is_some() {
            report.tagged += 1;
            continue;
        }
        if cached_for(&cached, track).is_some() {
            report.cached += 1;
            continue;
        }
        match measure_file(Path::new(&track.path)) {
            Ok(mut measurement) => {
                measurement.file_modified_ms = track.file_modified_ms;
                pending.push((track.id.clone(), measurement));
                report.measured += 1;
                if pending.len() >= COMMIT_BATCH {
                    db.set_loudness_measurements(&pending)?;
                    pending.clear();
                }
            }
            Err(error) => {
                report.failed += 1;
                if report.errors.len() < MAX_ERRORS {
                    report.errors.push(format!("{}：{error}", track.title));
                }
            }
        }
    }
    db.set_loudness_measurements(&pending)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Track;

    /// 生成 `seconds` 秒交错立体声正弦（f32，幅度 `amplitude`）。
    fn sine(rate: u32, amplitude: f32, seconds: usize) -> Vec<f32> {
        let frames = rate as usize * seconds;
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let phase = 2.0 * std::f32::consts::PI * 1000.0 * i as f32 / rate as f32;
            let value = amplitude * phase.sin();
            out.push(value);
            out.push(value);
        }
        out
    }

    /// 写一个 16 位 PCM 立体声 WAV 文件（44 字节头 + PCM 数据）。
    fn write_wav(path: &Path, samples: &[f32], rate: u32) {
        let data: Vec<u8> = samples
            .iter()
            .flat_map(|s| {
                ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
                    .to_le_bytes()
                    .to_vec()
            })
            .collect();
        let mut bytes = Vec::with_capacity(44 + data.len());
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&2u16.to_le_bytes()); // 立体声
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&data);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn loudness_tracks_level_and_peak() {
        let rate = 48_000;
        let quiet = measure_interleaved(rate, 2, &sine(rate, 0.1, 3)).unwrap();
        let loud = measure_interleaved(rate, 2, &sine(rate, 0.2, 3)).unwrap();
        // 幅度翻倍 = +6.02 LU
        let delta = loud.lufs - quiet.lufs;
        assert!((delta - 6.02).abs() < 0.1, "delta={delta}");
        // 1 kHz 正弦的真峰值≈幅度（过采样插值允许小误差）
        assert!((quiet.true_peak - 0.1).abs() < 0.01, "peak={}", quiet.true_peak);
        // 目标 −18 LUFS 的增益与响度相反
        assert!((quiet.replay_gain_db() - (-18.0 - quiet.lufs)).abs() < 1e-9);
        assert!(quiet.replay_gain_db() > loud.replay_gain_db());
        assert_eq!(LoudnessMeasurement::TARGET_LUFS, -18.0);
    }

    #[test]
    fn silence_and_short_input_are_rejected() {
        let rate = 44_100;
        let silence = vec![0.0f32; rate as usize * 2 * 2];
        assert!(measure_interleaved(rate, 2, &silence).is_err());
        let too_short = sine(rate, 0.5, 1);
        let fifth_second = &too_short[..(rate as usize) / 5 * 2]; // 0.2 秒，不足 400ms 分析块
        assert!(measure_interleaved(rate, 2, fifth_second).is_err());
        assert!(measure_interleaved(rate, 2, &[]).is_err());
        assert!(measure_interleaved(2, 2, &sine(2, 0.5, 2)).is_err()); // 低于 16 Hz 的非法采样率
    }

    #[test]
    fn measure_file_decodes_wav_streaming() {
        let dir = std::env::temp_dir().join("sonora-test-loudness-file");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        write_wav(&path, &sine(44_100, 0.25, 2), 44_100);
        let measured = measure_file(&path).expect("测量 WAV");
        let reference = measure_interleaved(44_100, 2, &sine(44_100, 0.25, 2)).unwrap();
        assert!((measured.lufs - reference.lufs).abs() < 0.1);
        assert!(measured.true_peak > 0.2 && measured.true_peak < 0.3);
        assert!(measured.lufs < 0.0 && measured.lufs > -30.0);

        let silent = dir.join("silent.wav");
        write_wav(&silent, &vec![0.0f32; 44_100 * 2 * 2], 44_100);
        assert!(measure_file(&silent).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_skips_tagged_and_cached_and_status_counts() {
        let dir = std::env::temp_dir().join("sonora-test-loudness-scan");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("library.redb")).unwrap();
        let audio = dir.join("song.wav");
        write_wav(&audio, &sine(44_100, 0.2, 2), 44_100);

        let mut measured_track = Track {
            id: "untagged".into(),
            path: audio.to_string_lossy().into(),
            title: "Untagged".into(),
            ..Track::default()
        };
        measured_track.replay_gain_db = None;
        let mut tagged = Track {
            id: "tagged".into(),
            path: audio.to_string_lossy().into(),
            title: "Tagged".into(),
            ..Track::default()
        };
        tagged.replay_gain_db = Some(-5.0);
        let missing_file = Track {
            id: "missing".into(),
            path: dir.join("nope.flac").to_string_lossy().into(),
            title: "Missing".into(),
            ..Track::default()
        };
        for track in [&measured_track, &tagged, &missing_file] {
            db.upsert_track(track).unwrap();
        }

        let before = status(&db).unwrap();
        assert_eq!(
            before,
            LoudnessStatus {
                total: 2,
                tagged: 1,
                measured: 0,
                missing: 1
            }
        );

        let cancel = AtomicBool::new(false);
        let report = scan_missing(&db, &cancel, &|_, _, _| {}).unwrap();
        assert_eq!(report.measured, 1);
        assert_eq!(report.tagged, 1);
        assert_eq!(report.cached, 0);
        assert_eq!(report.failed, 0);
        assert!(!report.cancelled);

        let stored = db.loudness_measurement("untagged").unwrap().expect("应落盘");
        assert!(stored.lufs < 0.0 && stored.true_peak > 0.1);
        assert!(db.loudness_measurement("tagged").unwrap().is_none());
        assert!(db.loudness_measurement("missing").unwrap().is_none());

        let after = status(&db).unwrap();
        assert_eq!(after.missing, 0);
        assert_eq!(after.measured, 1);
        assert_eq!(after.tagged, 1);

        // 再扫一次不再重复测量
        let again = scan_missing(&db, &cancel, &|_, _, _| {}).unwrap();
        assert_eq!(again.measured, 0);
        assert_eq!(again.cached, 1);
        assert_eq!(again.tagged, 1);

        // 文件被替换（修改时间变化）后旧测量失效：状态回到待分析，重扫会覆盖旧值
        let mut modified = measured_track.clone();
        modified.file_modified_ms = Some(42);
        db.upsert_track(&modified).unwrap();
        assert_eq!(status(&db).unwrap().missing, 1);
        let refreshed = scan_missing(&db, &cancel, &|_, _, _| {}).unwrap();
        assert_eq!(refreshed.measured, 1);
        assert_eq!(
            db.loudness_measurement("untagged")
                .unwrap()
                .unwrap()
                .file_modified_ms,
            Some(42)
        );
        assert_eq!(status(&db).unwrap().missing, 0);

        // 取消后不再继续（已测部分保留）
        let cancelled = AtomicBool::new(true);
        let stop = scan_missing(&db, &cancelled, &|_, _, _| {}).unwrap();
        assert!(stop.cancelled);
        assert_eq!(stop.measured, 0);

        // 移除曲目时清理实测缓存
        db.remove_tracks(&["untagged".to_string()]).unwrap();
        assert!(db.loudness_measurement("untagged").unwrap().is_none());
        assert!(db.all_loudness().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
