//! CUE 分轨描述解析：把整轨音频按 INDEX 时间偏移虚拟切分为多首曲目。
//!
//! 支持的语句：REM、PERFORMER、TITLE、FILE、TRACK、INDEX（01 为分轨起点，
//! 00 为前置间隙）。多 FILE 结构按段落归属；编码按 UTF-8 → GBK → 丢损回退。
//! 时间格式 `mm:ss:ff`（ff 为 1/75 秒），容忍省略帧的 `mm:ss`。

use crate::models::Track;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct CueTrack {
    pub number: u32,
    pub title: String,
    pub performer: String,
    /// INDEX 01 起点（毫秒）
    pub start_ms: u64,
    /// INDEX 00（前置间隙）起点，若声明
    pub pregap_ms: Option<u64>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct CueSheet {
    pub album: String,
    pub performer: String,
    /// FILE 段落：目标音频与归属曲目
    pub files: Vec<(String, Vec<CueTrack>)>,
}

fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => {
            let (decoded, _, had_errors) = encoding_rs::GBK.decode(bytes);
            if had_errors {
                String::from_utf8_lossy(bytes).to_string()
            } else {
                decoded.to_string()
            }
        }
    }
}

/// 解析 `mm:ss:ff`（ff = 1/75 秒）或 `mm:ss` 为毫秒。
fn parse_time(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.split(':').collect();
    let (minutes, seconds, frames) = match parts.as_slice() {
        [m, s, f] => (m, s, Some(f)),
        [m, s] => (m, s, None),
        _ => return None,
    };
    let minutes: u64 = minutes.trim().parse().ok()?;
    let seconds: u64 = seconds.trim().parse().ok()?;
    let frames: u64 = frames.map(|f| f.trim().parse().ok()).unwrap_or(Some(0))?;
    Some(minutes * 60_000 + seconds * 1_000 + frames * 1000 / 75)
}

/// 去掉行首 BOM/空白与首尾引号。
fn clean_field(rest: &str) -> String {
    rest.trim()
        .trim_start_matches('\u{feff}')
        .trim()
        .trim_matches('"')
        .trim()
        .to_string()
}

/// 拆出 CUE 语句的第一个词（关键字）与余下部分。
fn split_statement(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start().trim_start_matches('\u{feff}').trim_start();
    let (head, rest) = trimmed.split_once(char::is_whitespace)?;
    Some((head, rest.trim()))
}

pub fn parse_cue(bytes: &[u8]) -> CueSheet {
    let text = decode_text(bytes);
    let mut sheet = CueSheet::default();
    let mut current_file: Option<usize> = None;
    let mut in_track = false;
    let mut track = CueTrack::default();
    for line in text.lines() {
        let Some((keyword, rest)) = split_statement(line) else {
            continue;
        };
        let keyword = keyword.to_ascii_uppercase();
        match keyword.as_str() {
            "REM" => {}
            "PERFORMER" => {
                let value = clean_field(rest);
                if in_track {
                    track.performer = value;
                } else {
                    sheet.performer = value;
                }
            }
            "TITLE" => {
                let value = clean_field(rest);
                if in_track {
                    track.title = value;
                } else {
                    sheet.album = value;
                }
            }
            "FILE" => {
                // FILE "带 空格.flac" WAVE —— 引号优先于空白分词
                let rest = rest.trim();
                let name = if let Some(stripped) = rest.strip_prefix('"') {
                    stripped.split('"').next().unwrap_or("").to_string()
                } else {
                    rest.split_whitespace().next().unwrap_or("").to_string()
                };
                sheet.files.push((name, Vec::new()));
                current_file = Some(sheet.files.len() - 1);
                in_track = false;
            }
            "TRACK" => {
                let fields: Vec<&str> = rest.split_whitespace().collect();
                let Some(number) = fields.first().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                track = CueTrack {
                    number,
                    ..CueTrack::default()
                };
                in_track = true;
            }
            "INDEX" => {
                let fields: Vec<&str> = rest.split_whitespace().collect();
                let [index_no, time] = fields.as_slice() else {
                    continue;
                };
                let Some(ms) = parse_time(time) else { continue };
                if !in_track {
                    continue;
                }
                match *index_no {
                    "00" => track.pregap_ms = Some(ms),
                    "01" => {
                        track.start_ms = ms;
                        if let Some(index) = current_file {
                            sheet.files[index].1.push(track.clone());
                            in_track = false;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    sheet
}

/// 解析 CUE 文件并展开为虚拟曲目：`duration_of` 提供音频文件时长（毫秒），
/// 用于计算末轨时长；引用不存在的音频或缺失 INDEX 01 的轨会被跳过。
pub fn expand_virtual_tracks(
    cue_path: &Path,
    sheet: &CueSheet,
    duration_of: &dyn Fn(&Path) -> Option<u64>,
) -> Vec<(PathBuf, CueTrack, u64)> {
    let dir = cue_path.parent().unwrap_or(Path::new("."));
    let mut out = Vec::new();
    for (file, tracks) in &sheet.files {
        let audio = resolve_audio(dir, file);
        let Some(audio) = audio else { continue };
        let file_duration = duration_of(&audio);
        for (position, track) in tracks.iter().enumerate() {
            let end = tracks
                .get(position + 1)
                .map(|next| next.start_ms)
                .or(file_duration)
                .unwrap_or(track.start_ms);
            if end <= track.start_ms {
                continue;
            }
            out.push((audio.clone(), track.clone(), end - track.start_ms));
        }
    }
    out
}

/// 解析 FILE 目标：相对路径基于 CUE 所在目录；仅接受存在的音频文件。
fn resolve_audio(dir: &Path, file: &str) -> Option<PathBuf> {
    let raw = Path::new(file);
    let path = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        dir.join(raw)
    };
    if path.is_file() && crate::util::is_audio_file(&path) {
        Some(path)
    } else {
        None
    }
}

/// 生成一条虚拟曲目记录（audio：整轨音频；track：CUE 轨；duration：虚拟时长）。
pub fn virtual_track(
    audio: &Path,
    audio_fingerprint: &str,
    sheet: &CueSheet,
    track: &CueTrack,
    duration_ms: u64,
    tech: &crate::library::tags::ParsedTrack,
    existing: Option<&Track>,
    audio_mtime: Option<u64>,
) -> Track {
    let id = format!(
        "cue-{:016x}-{:02x}",
        crate::util::fnv1a(audio_fingerprint),
        track.number
    );
    let performer = if track.performer.is_empty() {
        sheet.performer.clone()
    } else {
        track.performer.clone()
    };
    Track {
        id,
        path: audio.to_string_lossy().to_string(),
        fingerprint: Some(audio_fingerprint.to_string()),
        file_modified_ms: audio_mtime,
        title: if track.title.is_empty() {
            format!("第 {} 轨", track.number)
        } else {
            track.title.clone()
        },
        artist: if performer.is_empty() {
            tech.artist.clone()
        } else {
            performer
        },
        album: if sheet.album.is_empty() {
            tech.album.clone()
        } else {
            sheet.album.clone()
        },
        album_artist: if sheet.performer.is_empty() {
            tech.album_artist.clone()
        } else {
            sheet.performer.clone()
        },
        genre: tech.genre.clone(),
        year: tech.year,
        track_no: Some(i64::from(track.number)),
        disc_no: tech.disc_no,
        duration_ms,
        sample_rate: tech.sample_rate,
        channels: tech.channels.max(1),
        bit_depth: tech.bit_depth,
        bitrate_kbps: tech.bitrate_kbps,
        format: crate::util::format_name(audio),
        cover_path: None,
        file_size: std::fs::metadata(audio).map(|m| m.len()).unwrap_or(0),
        date_added: existing.map(|t| t.date_added).unwrap_or_else(crate::util::now_unix),
        supported: crate::util::is_supported_format(audio),
        cue_start_ms: track.start_ms,
        replay_gain_db: tech.replay_gain_db,
        replay_gain_peak: tech.replay_gain_peak,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
REM GENRE Post-rock
PERFORMER \" MONO \"
TITLE \"Hymn to the Immortal Wind\"
FILE \"mono hymn.flac\" WAVE
  TRACK 01 AUDIO
    TITLE \"Ashes in the Snow\"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    PERFORMER \"MONO feat. Guest\"
    TITLE \"Pure as Snow\"
    INDEX 00 04:30:74
    INDEX 01 04:33:20
  TRACK 03 AUDIO
    TITLE \"A Heart Has Ask\"
    INDEX 01 11:08:37
FILE \"bonus.wav\" WAVE
  TRACK 01 AUDIO
    TITLE \"Encore\"
    INDEX 01 01:00:00
";

    #[test]
    fn cue_sheet_parses_files_tracks_and_index_offsets() {
        let sheet = parse_cue(SAMPLE.as_bytes());
        assert_eq!(sheet.album, "Hymn to the Immortal Wind");
        assert_eq!(sheet.performer, "MONO");
        assert_eq!(sheet.files.len(), 2);
        let (file, tracks) = &sheet.files[0];
        assert_eq!(file, "mono hymn.flac");
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].title, "Ashes in the Snow");
        assert_eq!(tracks[0].start_ms, 0);
        assert_eq!(tracks[1].start_ms, 4 * 60_000 + 33 * 1000 + 20 * 1000 / 75);
        assert_eq!(tracks[1].pregap_ms, Some(4 * 60_000 + 30 * 1000 + 74 * 1000 / 75));
        assert_eq!(tracks[1].performer, "MONO feat. Guest");
        assert_eq!(tracks[2].start_ms, 11 * 60_000 + 8 * 1000 + 37 * 1000 / 75);
        assert_eq!(tracks[2].performer, "", "轨级缺省留给 virtual_track 回退继承");
        let (bonus, bonus_tracks) = &sheet.files[1];
        assert_eq!(bonus, "bonus.wav");
        assert_eq!(bonus_tracks.len(), 1);
        assert_eq!(bonus_tracks[0].start_ms, 60_000);
    }

    #[test]
    fn cue_time_accepts_short_form_and_rejects_garbage() {
        assert_eq!(parse_time("01:30"), Some(90_000));
        assert_eq!(
            parse_time("02:03:37"),
            Some(2 * 60_000 + 3 * 1000 + 37 * 1000 / 75)
        );
        assert_eq!(parse_time("x:y:z"), None);
        assert_eq!(parse_time("12"), None);
    }

    #[test]
    fn gbk_bytes_fall_back_beyond_utf8() {
        // “夜曲”的 GBK 编码
        let gbk = encoding_rs::GBK
            .encode("PERFORMER \"周杰伦\"\nTITLE \"夜曲\"\nFILE \"a.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n")
            .0
            .to_vec();
        let sheet = parse_cue(&gbk);
        assert_eq!(sheet.performer, "周杰伦");
        assert_eq!(sheet.album, "夜曲");
    }

    #[test]
    fn expansion_skips_missing_audio_and_uses_next_index_as_duration() {
        let dir = std::env::temp_dir().join(format!("sonora-cue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mono hymn.flac"), b"stub").unwrap();
        let sheet = parse_cue(SAMPLE.as_bytes());
        // CUE 位于该目录：相对 FILE 引用按其父目录解析
        let cue_path = dir.join("album.cue");
        let expanded = expand_virtual_tracks(&cue_path, &sheet, &|path| {
            path.file_name()
                .is_some_and(|n| n == "mono hymn.flac")
                .then_some(900_000)
        });
        // mono hymn.flac 存在：三轨全部展开；bonus.wav 缺失被跳过
        assert_eq!(expanded.len(), 3);
        assert_eq!(
            expanded[1].2,
            expanded[2].1.start_ms - expanded[1].1.start_ms,
            "非末轨时长=下一 INDEX"
        );
        assert_eq!(
            expanded[2].2,
            900_000 - expanded[2].1.start_ms,
            "末轨取文件时长收尾"
        );
        assert!(expanded.iter().all(|(path, _, _)| path.file_name().unwrap() == "mono hymn.flac"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn virtual_track_fills_defaults_and_keeps_offsets() {
        let sheet = parse_cue(SAMPLE.as_bytes());
        let (_, tracks) = &sheet.files[0];
        let tech = crate::library::tags::ParsedTrack {
            artist: "文件歌手".into(),
            album: "文件专辑".into(),
            album_artist: "文件专辑歌手".into(),
            ..Default::default()
        };
        let track = virtual_track(
            Path::new("D:/音乐/mono hymn.flac"),
            "hash",
            &sheet,
            &tracks[1],
            300_000,
            &tech,
            None,
            Some(111),
        );
        assert_eq!(track.cue_start_ms, tracks[1].start_ms);
        assert_eq!(track.duration_ms, 300_000);
        assert_eq!(track.artist, "MONO feat. Guest");
        assert_eq!(track.album, "Hymn to the Immortal Wind");
        assert_eq!(track.album_artist, "MONO");
        assert_eq!(track.track_no, Some(2));
        assert_eq!(track.id, format!("cue-{:016x}-02", crate::util::fnv1a("hash")));
        assert_eq!(track.file_modified_ms, Some(111));
        // 无轨级演出者时回退 CUE 级演出者（层级：轨 → CUE → 文件标签）
        let plain = virtual_track(
            Path::new("D:/音乐/mono hymn.flac"),
            "hash",
            &sheet,
            &tracks[0],
            100_000,
            &tech,
            None,
            None,
        );
        assert_eq!(plain.artist, "MONO");
        assert_eq!(plain.title, "Ashes in the Snow");
        // CUE 无演出者与专辑时回退文件标签
        let bare_sheet = parse_cue(b"FILE \"a.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 01:00:00\n");
        let bare_tracks = &bare_sheet.files[0].1;
        let bare = virtual_track(
            Path::new("D:/音乐/a.flac"),
            "hash2",
            &bare_sheet,
            &bare_tracks[0],
            100_000,
            &tech,
            None,
            None,
        );
        assert_eq!(bare.artist, "文件歌手");
        assert_eq!(bare.album, "文件专辑");
        assert_eq!(bare.title, "第 1 轨", "缺 TITLE 用序号命名");
    }
}
