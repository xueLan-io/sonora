//! 基于 lofty 的音频元数据标签读写：解析、封面提取、内嵌歌词、写回文件。

use std::path::Path;

use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{Picture, PictureType};
use lofty::read_from_path;
use lofty::tag::ItemKey;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ParsedTrack {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub composer: String,
    pub year: Option<i64>,
    pub track_no: Option<i64>,
    pub disc_no: Option<i64>,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub cover: Option<Vec<u8>>,
    pub lyrics: Option<String>,
    /// ReplayGain 轨道增益（dB，来自标签）
    pub replay_gain_db: Option<f64>,
    /// ReplayGain 轨道峰值（线性幅度 0..2，用于防削波上限）
    pub replay_gain_peak: Option<f64>,
}

/// 解析 ReplayGain 增益文本（"-7.20 dB" / "+3.1db" / "-3.0"）为分贝值；
/// 超出 ±60 dB 视为无效数据。
fn parse_gain_db(text: &str) -> Option<f64> {
    let cleaned = text
        .trim()
        .trim_end_matches(|c: char| {
            c.is_whitespace() || c.to_ascii_lowercase() == 'b' || c.to_ascii_lowercase() == 'd'
        })
        .trim();
    let value: f64 = cleaned.parse().ok()?;
    (-60.0..=60.0).contains(&value).then_some(value)
}

/// 解析 Opus R128 轨道增益：Q7.8 定点整数（-256 = -1 dB）。
fn parse_r128_gain(text: &str) -> Option<f64> {
    let raw: i64 = text.trim().parse().ok()?;
    let db = raw as f64 / 256.0;
    (-60.0..=60.0).contains(&db).then_some(db)
}

/// 解析轨道峰值（线性幅度，0..2）。
fn parse_peak(text: &str) -> Option<f64> {
    let value: f64 = text.trim().parse().ok()?;
    (0.0..=2.0).contains(&value).then_some(value)
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct TagEdit {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    #[serde(alias = "albumArtist")]
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub composer: Option<String>,
    pub year: Option<i64>,
    #[serde(alias = "trackNo")]
    pub track_no: Option<i64>,
    #[serde(alias = "discNo")]
    pub disc_no: Option<i64>,
    pub lyrics: Option<String>,
}

#[cfg(test)]
mod edit_contract_tests {
    use super::TagEdit;
    #[test]
    fn edit_fields_survive_frontend_payload() {
        for payload in [
            serde_json::json!({"album_artist":"artist","track_no":7,"disc_no":2}),
            serde_json::json!({"albumArtist":"artist","trackNo":7,"discNo":2}),
        ] {
            let edit: TagEdit = serde_json::from_value(payload).unwrap();
            assert_eq!(edit.album_artist.as_deref(), Some("artist"));
            assert_eq!(edit.track_no, Some(7));
            assert_eq!(edit.disc_no, Some(2));
        }
    }
}

/// 从文件中读取字符串标签：优先主标签，其次任意标签
fn get_str(file: &lofty::file::TaggedFile, key: ItemKey) -> Option<String> {
    if let Some(t) = file.primary_tag() {
        if let Some(v) = t.get_string(key) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    for t in file.tags() {
        if let Some(v) = t.get_string(key) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 解析 "3" / "3/12" / "03" 形式的编号字段
fn parse_number(s: &str) -> Option<i64> {
    let s = s.trim();
    let head = s.split('/').next().unwrap_or(s).trim();
    if head.is_empty() {
        return None;
    }
    head.parse::<i64>().ok().or_else(|| {
        // 处理前导零与非数字混合
        head.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<i64>()
            .ok()
    })
}

/// 解析 "2024" / "2024-05-01" 形式的年份
fn parse_year(s: &str) -> Option<i64> {
    let digits: String = s.trim().chars().take(4).collect();
    if digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()) {
        return digits.parse().ok();
    }
    parse_number(s)
}

/// symphonia 兜底探测（lofty 对部分格式拿不到时长/采样率）
fn probe_with_symphonia(path: &Path) -> Option<(u64, u32, u16)> {
    use symphonia::core::codecs::CodecParameters;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::formats::TrackType as STrackType;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let file = std::fs::File::open(path).ok()?;
    let mss = MediaSourceStream::new(
        Box::new(file),
        symphonia::core::io::MediaSourceStreamOptions::default(),
    );
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .ok()?;
    let track = format.default_track(STrackType::Audio)?;
    let params = track.codec_params.as_ref()?;
    let CodecParameters::Audio(ap) = params else {
        return None;
    };
    let rate = ap.sample_rate.unwrap_or(44100);
    let chans = ap.channels.as_ref().map(|c| c.count() as u16).unwrap_or(2);
    let dur_ms = track
        .duration
        .and_then(|d| track.time_base.as_ref().and_then(|tb| tb.calc_duration(d)))
        .map(|t| (t.as_secs_f64() * 1000.0) as u64)
        .unwrap_or(0);
    Some((dur_ms, rate, chans))
}

pub fn parse_file(path: &Path) -> Result<ParsedTrack, String> {
    match parse_native(path) {
        Ok(parsed) => Ok(parsed),
        Err(error) if crate::media_compat::executable().is_some() => {
            crate::media_compat::probe(path).map_err(|compat| format!("{error}；{compat}"))
        }
        Err(error) => Err(error),
    }
}

fn parse_native(path: &Path) -> Result<ParsedTrack, String> {
    let file = read_from_path(path).map_err(|e| format!("读取标签失败 {}: {e}", path.display()))?;
    let props = file.properties();

    let title = get_str(&file, ItemKey::TrackTitle);
    let artist =
        get_str(&file, ItemKey::TrackArtist).or_else(|| get_str(&file, ItemKey::AlbumArtist));
    let album = get_str(&file, ItemKey::AlbumTitle);
    let album_artist =
        get_str(&file, ItemKey::AlbumArtist).or_else(|| get_str(&file, ItemKey::TrackArtist));
    let genre = get_str(&file, ItemKey::Genre);
    let composer = get_str(&file, ItemKey::Composer);
    let year = get_str(&file, ItemKey::Year)
        .or_else(|| get_str(&file, ItemKey::RecordingDate))
        .and_then(|s| parse_year(&s));
    let track_no = get_str(&file, ItemKey::TrackNumber).and_then(|s| parse_number(&s));
    let disc_no = get_str(&file, ItemKey::DiscNumber).and_then(|s| parse_number(&s));
    // ReplayGain：REPLAYGAIN_TRACK_GAIN/PEAK，Opus 用 R128_TRACK_GAIN（Q7.8）
    let replay_gain_db = get_str(&file, ItemKey::ReplayGainTrackGain)
        .and_then(|s| parse_gain_db(&s))
        .or_else(|| get_str(&file, ItemKey::R128TrackGain).and_then(|s| parse_r128_gain(&s)));
    let replay_gain_peak = get_str(&file, ItemKey::ReplayGainTrackPeak).and_then(|s| parse_peak(&s));
    let lyrics = read_lyrics(path);

    // 封面
    let cover = extract_cover(path);

    let mut duration_ms = props.duration().as_millis() as u64;
    let mut sample_rate = props.sample_rate().unwrap_or(0);
    let mut channels = props.channels().map(|c| c as u16).unwrap_or(0);
    let bit_depth = props.bit_depth().map(|b| b as u32);
    let bitrate_kbps = props.audio_bitrate().or_else(|| props.overall_bitrate());

    // 时长/采样率缺失时用 symphonia 兜底
    if duration_ms == 0 || sample_rate == 0 || channels == 0 {
        if let Some((dur, rate, ch)) = probe_with_symphonia(path) {
            if duration_ms == 0 {
                duration_ms = dur;
            }
            if sample_rate == 0 {
                sample_rate = rate;
            }
            if channels == 0 {
                channels = ch;
            }
        }
    }

    // 标题回退到文件名
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let title = title.filter(|t| !t.is_empty()).unwrap_or(stem);
    let artist = artist.unwrap_or_else(|| "未知艺术家".into());
    let album = album.unwrap_or_else(|| "未知专辑".into());

    Ok(ParsedTrack {
        title,
        artist,
        album,
        album_artist: album_artist.unwrap_or_default(),
        genre: genre.unwrap_or_default(),
        composer: composer.unwrap_or_default(),
        year,
        track_no,
        disc_no,
        duration_ms,
        sample_rate,
        channels: channels.max(1),
        bit_depth,
        bitrate_kbps,
        cover,
        lyrics,
        replay_gain_db,
        replay_gain_peak,
    })
}

pub fn read_lyrics(path: &Path) -> Option<String> {
    let file = read_from_path(path).ok()?;
    for key in [ItemKey::Lyrics, ItemKey::UnsyncLyrics] {
        if let Some(t) = file.primary_tag() {
            if let Some(v) = t.get_string(key) {
                if !v.trim().is_empty() {
                    return Some(v.to_string());
                }
            }
        }
        for t in file.tags() {
            if let Some(v) = t.get_string(key) {
                if !v.trim().is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

pub fn extract_cover(path: &Path) -> Option<Vec<u8>> {
    if let Some(bytes) = super::covers::read_sidecar(path) {
        return Some(bytes);
    }
    let file = read_from_path(path).ok()?;
    let pictures: Vec<&Picture> = file.tags().iter().flat_map(|tag| tag.pictures()).collect();
    let pic = pictures
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures.first())?;
    Some(pic.data().to_vec())
}

pub fn write_tags(path: &Path, edit: &TagEdit) -> Result<(), String> {
    use crate::tag_tools::storage::{safe_edit, set_lyrics};

    safe_edit(path, |tag| {
        macro_rules! set_text {
            ($key:expr, $val:expr) => {
                if let Some(v) = &$val {
                    let v = v.trim().to_string();
                    if v.is_empty() {
                        tag.remove_key($key);
                    } else if !tag.insert_text($key, v) {
                        return Err(format!("{:?} 不支持字段 {:?}", tag.tag_type(), $key));
                    }
                }
            };
        }
        set_text!(ItemKey::TrackTitle, edit.title);
        set_text!(ItemKey::TrackArtist, edit.artist);
        set_text!(ItemKey::AlbumTitle, edit.album);
        set_text!(ItemKey::AlbumArtist, edit.album_artist);
        set_text!(ItemKey::Genre, edit.genre);
        set_text!(ItemKey::Composer, edit.composer);
        if let Some(lyrics) = &edit.lyrics {
            set_lyrics(tag, lyrics)?;
        }
        if let Some(year) = edit.year {
            if !(1..=9999).contains(&year) {
                return Err("年份必须在 1–9999 之间".into());
            }
            // ID3v2 and MP4 map the year to RecordingDate, not ItemKey::Year.
            let key = if ItemKey::Year.map_key(tag.tag_type()).is_some() {
                ItemKey::Year
            } else {
                ItemKey::RecordingDate
            };
            if !tag.insert_text(key, year.to_string()) {
                return Err(format!("{:?} 不支持年份字段", tag.tag_type()));
            }
        }
        for (key, number) in [(ItemKey::TrackNumber, edit.track_no), (ItemKey::DiscNumber, edit.disc_no)] {
            if let Some(number) = number {
                if number < 0 || number > u32::MAX as i64 {
                    return Err(format!("{key:?} 超出有效范围"));
                }
                if !tag.insert_text(key, number.to_string()) {
                    return Err(format!("{:?} 不支持字段 {key:?}", tag.tag_type()));
                }
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手工构造最小 FLAC：fLaC + STREAMINFO + VORBIS_COMMENT (+ PICTURE)
    fn make_flac(
        path: &Path,
        comments: &[(&str, &str)],
        picture: Option<(&[u8], &str)>,
    ) -> std::io::Result<()> {
        use std::io::Write;
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(b"fLaC");

        // STREAMINFO (type 0), 34 字节
        let mut si = [0u8; 34];
        // min/max block size 4096
        si[0] = 0x10;
        si[1] = 0x00;
        si[2] = 0x10;
        si[3] = 0x00;
        // min/max frame size 0（si[4..10]）
        // 打包字段位于 si[10..18]：sample_rate 20b | (channels-1) 3b | (bits-1) 5b | total_samples 36b
        let sr: u32 = 44100;
        let packed: u64 = ((sr as u64) << 44)
            | ((1u64) << 41) // 声道数 2 -> 存 2-1
            | ((15u64) << 36) // 位深 16 -> 存 16-1
            | (44100u64);
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        // md5 全零
        let header = [0x00u8, 0x00, 0x00, 0x22]; // 非最后块, type 0, length 34
        buf.extend_from_slice(&header);
        buf.extend_from_slice(&si);

        // VORBIS_COMMENT (type 4)
        let mut vc: Vec<u8> = Vec::new();
        let vendor = b"sonora-test";
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
        for (k, v) in comments {
            let s = format!("{k}={v}");
            vc.extend_from_slice(&(s.len() as u32).to_le_bytes());
            vc.extend_from_slice(s.as_bytes());
        }
        let mut header = vec![0x84u8]; // 非最后块(高位 0? 0x84 = 1000_0100 -> last=0? 0x80 是 last)
        header[0] = 0x04; // type 4, 非最后
        let len = vc.len() as u32;
        header.extend_from_slice(&len.to_be_bytes()[1..]);
        buf.extend_from_slice(&header);
        buf.extend_from_slice(&vc);

        // PICTURE (type 6) 可选
        if let Some((data, mime)) = picture {
            let mut pic: Vec<u8> = Vec::new();
            pic.extend_from_slice(&3u32.to_be_bytes()); // CoverFront
            let m = mime.as_bytes();
            pic.extend_from_slice(&(m.len() as u32).to_be_bytes());
            pic.extend_from_slice(m);
            let desc = b"";
            pic.extend_from_slice(&(desc.len() as u32).to_be_bytes());
            pic.extend_from_slice(desc);
            pic.extend_from_slice(&1u32.to_be_bytes()); // width
            pic.extend_from_slice(&1u32.to_be_bytes()); // height
            pic.extend_from_slice(&24u32.to_be_bytes()); // depth
            pic.extend_from_slice(&0u32.to_be_bytes()); // colors
            pic.extend_from_slice(&(data.len() as u32).to_be_bytes());
            pic.extend_from_slice(data);
            buf.push(0x86); // type 6 + last 标志
            let len = pic.len() as u32;
            buf.extend_from_slice(&len.to_be_bytes()[1..]);
            buf.extend_from_slice(&pic);
        } else {
            // 把 VORBIS_COMMENT 标记为最后一块
            let idx = 4 + 4 + si.len(); // 到 vc header
            buf[idx] |= 0x80;
        }

        // 一个假帧（仅占位）
        buf.extend_from_slice(&[0xff, 0xf8, 0x00, 0x00]);

        let mut f = std::fs::File::create(path)?;
        f.write_all(&buf)?;
        Ok(())
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sonora-tags-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("test.flac")
    }

    #[test]
    fn parse_basic_tags() {
        let p = tmp("basic");
        make_flac(
            &p,
            &[
                ("TITLE", "测试歌曲"),
                ("ARTIST", "测试艺术家"),
                ("ALBUM", "测试专辑"),
                ("ALBUMARTIST", "专辑艺术家"),
                ("GENRE", "Pop"),
                ("DATE", "2024-05-01"),
                ("TRACKNUMBER", "3/12"),
                ("DISCNUMBER", "1"),
                ("COMPOSER", "作曲家"),
            ],
            None,
        )
        .unwrap();
        let t = parse_file(&p).unwrap();
        assert_eq!(t.title, "测试歌曲");
        assert_eq!(t.artist, "测试艺术家");
        assert_eq!(t.album, "测试专辑");
        assert_eq!(t.album_artist, "专辑艺术家");
        assert_eq!(t.genre, "Pop");
        assert_eq!(t.year, Some(2024));
        assert_eq!(t.track_no, Some(3));
        assert_eq!(t.disc_no, Some(1));
        assert_eq!(t.composer, "作曲家");
        assert_eq!(t.sample_rate, 44100);
        assert_eq!(t.channels, 2);
        assert_eq!(t.bit_depth, Some(16));
    }

    #[test]
    fn extract_picture() {
        let p = tmp("pic");
        let fake_jpeg = [0xff, 0xd8, 0xff, 0xe0];
        make_flac(&p, &[("TITLE", "有封面")], Some((&fake_jpeg, "image/jpeg"))).unwrap();
        let t = parse_file(&p).unwrap();
        let cover = t.cover.expect("cover must be extracted");
        assert_eq!(cover, fake_jpeg);
        assert_eq!(extract_cover(&p).unwrap(), fake_jpeg);
    }

    #[test]
    fn replaygain_tags_are_parsed_from_flac_comments() {
        let p = tmp("rg");
        make_flac(
            &p,
            &[
                ("TITLE", "RG 曲目"),
                ("REPLAYGAIN_TRACK_GAIN", "-7.20 dB"),
                ("REPLAYGAIN_TRACK_PEAK", "0.500977"),
            ],
            None,
        )
        .unwrap();
        let parsed = parse_file(&p).unwrap();
        assert_eq!(parsed.replay_gain_db, Some(-7.2));
        assert_eq!(parsed.replay_gain_peak, Some(0.500977));
        // Opus/网易风格 R128（Q7.8 定点）：-856/256 ≈ -3.34 dB
        let p2 = tmp("r128");
        make_flac(&p2, &[("R128_TRACK_GAIN", "-856")], None).unwrap();
        let parsed = parse_file(&p2).unwrap();
        assert_eq!(parsed.replay_gain_db, Some(-856.0 / 256.0));
        assert_eq!(parsed.replay_gain_peak, None);
        // 无标签：不均衡
        let p3 = tmp("plain");
        make_flac(&p3, &[("TITLE", "无 RG")], None).unwrap();
        let parsed = parse_file(&p3).unwrap();
        assert_eq!(parsed.replay_gain_db, None);
    }

    #[test]
    fn replaygain_text_parsers_validate_ranges() {
        assert_eq!(parse_gain_db("-7.20 dB"), Some(-7.2));
        assert_eq!(parse_gain_db("+3.1db"), Some(3.1));
        assert_eq!(parse_gain_db(" -2.5 "), Some(-2.5));
        assert_eq!(parse_gain_db("0.00 dB"), Some(0.0));
        assert_eq!(parse_gain_db("80.0 dB"), None, "超出 ±60 dB 视为无效");
        assert_eq!(parse_gain_db("loud"), None);
        assert_eq!(parse_r128_gain("-856"), Some(-856.0 / 256.0));
        assert_eq!(parse_r128_gain("0"), Some(0.0));
        assert_eq!(parse_r128_gain("-999999"), None);
        assert_eq!(parse_peak("0.500977"), Some(0.500977));
        assert_eq!(parse_peak("2.5"), None);
    }

    #[test]
    fn read_lyrics_comment() {
        let p = tmp("lyrics");
        make_flac(
            &p,
            &[
                ("TITLE", "歌词歌"),
                ("LYRICS", "[00:01.00]第一行\n[00:02.00]第二行"),
            ],
            None,
        )
        .unwrap();
        let lyr = read_lyrics(&p).expect("lyrics");
        assert!(lyr.contains("第一行"));
        let t = parse_file(&p).unwrap();
        assert!(t.lyrics.unwrap().contains("第二行"));
    }

    #[test]
    fn write_tags_round_trip() {
        let p = tmp("write");
        make_flac(
            &p,
            &[
                ("TITLE", "旧标题"),
                ("ARTIST", "旧艺术家"),
                ("ALBUM", "旧专辑"),
            ],
            None,
        )
        .unwrap();
        let edit = TagEdit {
            title: Some("新标题".into()),
            year: Some(2025),
            track_no: Some(7),
            artist: Some(String::new()), // 空字符串 = 清除
            ..Default::default()
        };
        write_tags(&p, &edit).unwrap();
        let t = parse_file(&p).unwrap();
        assert_eq!(t.title, "新标题");
        assert_eq!(t.year, Some(2025));
        assert_eq!(t.track_no, Some(7));
        assert_eq!(t.artist, "未知艺术家"); // 已清除后回退
        assert_eq!(t.album, "旧专辑"); // 未编辑字段保留
    }

    #[test]
    fn empty_tags_fallback_to_filename() {
        let p = tmp("empty");
        make_flac(&p, &[], None).unwrap();
        let t = parse_file(&p).unwrap();
        assert_eq!(t.title, "test"); // 文件名去扩展名
        assert_eq!(t.artist, "未知艺术家");
        assert_eq!(t.album, "未知专辑");
        assert!(t.cover.is_none());
    }

    #[test]
    fn missing_file_errors() {
        let p = std::env::temp_dir().join("sonora-tags-missing/nope.flac");
        assert!(parse_file(&p).is_err());
        assert!(write_tags(&p, &TagEdit::default()).is_err());
    }
}
