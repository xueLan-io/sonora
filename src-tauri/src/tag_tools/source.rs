//! Local sidecars, strict text decoding, and lossless LRC version selection.
//!
//! This module deliberately does not use `lyrics::to_lrc`: selecting a track
//! retains the source's spelling, timestamps, word markers, and line endings.

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, BIG5, GB18030, GBK, SHIFT_JIS, UTF_16BE, UTF_16LE, UTF_8};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_LRC_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceCandidate {
    pub path: String,
    pub role: String,
    pub label: String,
    pub priority: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalSources {
    pub lyrics: Vec<SourceCandidate>,
    pub covers: Vec<SourceCandidate>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecodedLrc {
    pub text: String,
    pub encoding: String,
    pub guessed: bool,
    pub warnings: Vec<String>,
}

/// Inspect regular files in the audio's immediate directory, without opening
/// the audio, following symlinks, or recursively looking in `lyrics/`.
/// Language suffixes follow the sidecar convention ja/en/ko = original and
/// zh = translation; explicit `.original`/`.translation` work for any language.
pub fn discover(audio: &Path) -> Result<LocalSources, String> {
    let stem = audio
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "音频路径不含有效 UTF-8 文件主名".to_string())?
        .to_lowercase();
    let directory = audio
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("读取同目录来源 {} 失败：{error}", directory.display()))?;
    let mut result = LocalSources {
        lyrics: Vec::new(),
        covers: Vec::new(),
        warnings: Vec::new(),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                result.warnings.push(format!("有目录项无法读取：{error}"));
                continue;
            }
        };
        match entry.file_type() {
            Ok(kind) if kind.is_file() => {}
            Ok(_) => continue,
            Err(error) => {
                result.warnings.push(format!(
                    "无法检查同目录文件 {}：{error}",
                    entry.path().display()
                ));
                continue;
            }
        }
        let file_name = entry.file_name();
        let Some(label) = file_name.to_str() else {
            result
                .warnings
                .push("已跳过无法表示为 UTF-8 的同目录文件名".into());
            continue;
        };
        let lower = label.to_lowercase();
        let name = Path::new(&lower);
        let Some(extension) = name.extension().and_then(|value| value.to_str()) else {
            continue;
        };
        let Some(candidate_stem) = name.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let classification = if extension == "lrc" {
            if candidate_stem == stem {
                Some((false, "all", 0))
            } else {
                candidate_stem
                    .strip_prefix(&stem)
                    .and_then(|suffix| suffix.strip_prefix('.'))
                    .and_then(sidecar_role)
                    .map(|role| (false, role.name(), 1))
            }
        } else if matches!(extension, "jpg" | "jpeg" | "png") {
            let priority = if candidate_stem == stem {
                Some(0)
            } else {
                match candidate_stem {
                    "cover" => Some(1),
                    "folder" => Some(2),
                    "front" => Some(3),
                    _ => None,
                }
            };
            priority.map(|priority| (true, "cover", priority))
        } else {
            None
        };
        let Some((cover, role, priority)) = classification else {
            continue;
        };
        let path = entry.path();
        let Some(path_string) = path.to_str() else {
            result
                .warnings
                .push(format!("候选路径不能表示为 UTF-8：{label}"));
            continue;
        };
        let candidate = SourceCandidate {
            path: path_string.to_string(),
            role: role.to_string(),
            label: label.to_string(),
            priority,
        };
        if cover {
            result.covers.push(candidate);
        } else {
            result.lyrics.push(candidate);
        }
    }
    for candidates in [&mut result.lyrics, &mut result.covers] {
        candidates.sort_by_cached_key(|candidate| {
            (
                candidate.priority,
                candidate.path.to_lowercase(),
                candidate.path.clone(),
            )
        });
        let mut counts = BTreeMap::new();
        for candidate in candidates.iter() {
            *counts
                .entry((candidate.priority, candidate.role.as_str()))
                .or_insert(0) += 1;
        }
        for ((priority, role), count) in counts {
            if count > 1 {
                result.warnings.push(format!(
                    "待核对：{role} 角色在优先级 {priority} 有 {count} 个候选，已全部保留"
                ));
            }
        }
    }
    result.warnings.sort();
    Ok(result)
}

/// Decode at most 4 MiB of bytes, never using replacement-character recovery.
/// A BOM is authoritative: a conflicting manual override is an error. With no
/// override/BOM, try strict UTF-8 before a detector guess (with no confidence
/// claims). Newlines and all decoded characters except the leading BOM survive.
pub fn read_document(path: &Path, override_encoding: Option<&str>) -> Result<DecodedLrc, String> {
    let file =
        File::open(path).map_err(|error| format!("打开歌词 {} 失败：{error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("读取歌词文件信息失败：{error}"))?;
    if !metadata.is_file() {
        return Err("歌词来源必须是普通文件".into());
    }
    if metadata.len() > MAX_LRC_BYTES as u64 {
        return Err("歌词文件超过 4 MiB 上限".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_LRC_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取歌词 {} 失败：{error}", path.display()))?;
    if bytes.len() > MAX_LRC_BYTES {
        return Err("歌词文件超过 4 MiB 上限".into());
    }
    decode_bytes(&bytes, override_encoding)
}

fn decode_bytes(bytes: &[u8], override_encoding: Option<&str>) -> Result<DecodedLrc, String> {
    if bytes.starts_with(&[0xff, 0xfe, 0, 0]) || bytes.starts_with(&[0, 0, 0xfe, 0xff]) {
        return Err("暂不支持 UTF-32 BOM，请先转换为 UTF-8 或 UTF-16".into());
    }
    let requested = override_encoding.map(override_codec).transpose()?;
    let bom = Encoding::for_bom(bytes);
    if let (Some(requested), Some((detected, _))) = (requested, bom) {
        if !std::ptr::eq(requested, detected) {
            return Err(format!(
                "BOM 指示 {}，与手动编码 {} 冲突；请核对编码",
                detected.name(),
                requested.name()
            ));
        }
    }
    let (codec, skip, guessed) = if let Some((codec, skip)) = bom {
        (codec, skip, false)
    } else if let Some(codec) = requested {
        (codec, 0, false)
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(DecodedLrc {
            text: text.to_string(),
            encoding: UTF_8.name().to_string(),
            guessed: false,
            warnings: Vec::new(),
        });
    } else {
        let mut detector = EncodingDetector::new(Iso2022JpDetection::Allow);
        detector.feed(bytes, true);
        (detector.guess(None, Utf8Detection::Deny), 0, true)
    };
    let text = codec
        .decode_without_bom_handling_and_without_replacement(&bytes[skip..])
        .ok_or_else(|| {
            format!(
                "按 {} 严格解码失败，未用替换字符修复；请核对或手动选择编码",
                codec.name()
            )
        })?
        .into_owned();
    let warnings = if guessed {
        vec![format!(
            "编码 {} 来自自动猜测，请预览核对；可手动覆盖编码",
            codec.name()
        )]
    } else {
        Vec::new()
    };
    Ok(DecodedLrc {
        text,
        encoding: codec.name().to_string(),
        guessed,
        warnings,
    })
}

fn override_codec(label: &str) -> Result<&'static Encoding, String> {
    let normalized: String = label
        .trim()
        .chars()
        .filter(|character| !matches!(character, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect();
    match normalized.as_str() {
        "utf8" => Ok(UTF_8),
        "utf16le" => Ok(UTF_16LE),
        "utf16be" => Ok(UTF_16BE),
        "gb18030" => Ok(GB18030),
        "gbk" | "cp936" => Ok(GBK),
        "big5" => Ok(BIG5),
        "shiftjis" | "sjis" | "cp932" | "windows31j" => Ok(SHIFT_JIS),
        _ => Err(format!(
            "不支持的歌词编码 {label:?}；请选择 UTF-8、UTF-16LE/BE、GB18030、GBK、Big5 或 Shift_JIS"
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Original,
    Translation,
    Romaji,
    Ignore,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Translation => "translation",
            Self::Romaji => "romaji",
            Self::Ignore => "ignore",
        }
    }
}

fn sidecar_role(suffix: &str) -> Option<Role> {
    match suffix {
        "original" | "orig" | "ja" | "ja-jp" | "jp" | "jpn" | "en" | "en-us" | "en-gb" | "ko"
        | "ko-kr" | "kor" => Some(Role::Original),
        "translation" | "translated" | "trans" | "zh" | "zh-cn" | "zh-tw" | "zh-hans"
        | "zh-hant" | "zh-hans-cn" | "zh-hant-tw" | "chs" | "cht" | "cn" => Some(Role::Translation),
        "romaji" | "romanized" | "romanised" | "romanization" | "romanisation" => {
            Some(Role::Romaji)
        }
        _ => None,
    }
}

fn explicit_role(value: &str) -> Option<Role> {
    match value.trim().to_ascii_lowercase().as_str() {
        "original" => Some(Role::Original),
        "translation" => Some(Role::Translation),
        "romaji" => Some(Role::Romaji),
        "ignore" => Some(Role::Ignore),
        _ => None,
    }
}

/// Supported explicit row tags: `[original]`, `[translation]`, `[romaji]`,
/// `[ja]`, `[zh-CN]`, `[lang:ja]`, `[language:zh-CN]`, `[role:translation]`.
/// The tags themselves are retained. Text characters never determine a role.
fn row_role(tag: &str) -> Result<Option<Role>, String> {
    let lower = tag.trim().to_ascii_lowercase();
    if let Some((key, value)) = lower.split_once(':') {
        if matches!(key.trim(), "lang" | "language" | "role") {
            return explicit_role(value)
                .or_else(|| sidecar_role(&value.trim().replace('_', "-")))
                .map(Some)
                .ok_or_else(|| format!("待核对：无法识别行语言/角色标记 [{tag}]"));
        }
        Ok(None)
    } else {
        Ok(explicit_role(&lower).or_else(|| sidecar_role(&lower.replace('_', "-"))))
    }
}

#[derive(Clone, Copy, Debug)]
struct Timestamp {
    ms: i64,
}

struct RawLine<'a> {
    raw: &'a str,
    body: &'a str,
    ending: &'a str,
    text_start: usize,
    times: Vec<Timestamp>,
    metadata: Vec<(usize, usize)>,
    offsets: Vec<&'a str>,
    role: Option<Role>,
    lyric: bool,
}

fn digit_string(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

// Match the existing parser's mm:ss[.fraction|:fraction] convention, including
// long minutes and sub-millisecond fractions, without overflowing integers.
fn timestamp_ms(tag: &str) -> Option<i64> {
    let (minutes, rest) = tag.trim().split_once(':')?;
    let (seconds, fraction) = match rest.split_once(['.', ':']) {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (rest, None),
    };
    if !digit_string(minutes) || !digit_string(seconds) {
        return None;
    }
    let fraction_ms = if let Some(fraction) = fraction {
        if !digit_string(fraction) {
            return None;
        }
        let kept = &fraction[..fraction.len().min(3)];
        kept.parse::<i64>().ok()? * 10_i64.pow((3 - kept.len()) as u32)
    } else {
        0
    };
    minutes
        .parse::<i64>()
        .ok()?
        .checked_mul(60_000)?
        .checked_add(seconds.parse::<i64>().ok()?.checked_mul(1_000)?)?
        .checked_add(fraction_ms)
}

fn looks_like_timestamp(tag: &str) -> bool {
    let tag = tag.trim();
    tag.as_bytes().first().is_some_and(u8::is_ascii_digit) && tag.contains(':')
}

fn metadata_value(tag: &str) -> Option<(&str, &str)> {
    let (key, value) = tag.split_once(':')?;
    let key = key.trim();
    if key.as_bytes().first()?.is_ascii_alphabetic()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        Some((key, value.trim()))
    } else {
        None
    }
}

fn raw_lines(text: &str) -> Result<Vec<RawLine<'_>>, String> {
    let mut result = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    while start < bytes.len() {
        let mut end = start;
        while end < bytes.len() && !matches!(bytes[end], b'\n' | b'\r') {
            end += 1;
        }
        let mut next = end;
        if next < bytes.len() {
            next += 1;
            if bytes[end] == b'\r' && next < bytes.len() && bytes[next] == b'\n' {
                next += 1;
            }
        }
        let body = &text[start..end];
        let mut line = RawLine {
            raw: &text[start..next],
            body,
            ending: &text[end..next],
            text_start: 0,
            times: Vec::new(),
            metadata: Vec::new(),
            offsets: Vec::new(),
            role: None,
            lyric: false,
        };
        let mut cursor = if start == 0 && body.starts_with('\u{feff}') {
            3
        } else {
            0
        };
        loop {
            while body
                .as_bytes()
                .get(cursor)
                .is_some_and(|byte| matches!(byte, b' ' | b'\t'))
            {
                cursor += 1;
            }
            let rest = &body[cursor..];
            let Some(after_open) = rest.strip_prefix('[') else {
                break;
            };
            let Some(close) = after_open.find(']') else {
                if looks_like_timestamp(after_open) {
                    return Err(format!(
                        "待核对：第 {} 行时间戳缺少右括号",
                        result.len() + 1
                    ));
                }
                break;
            };
            let tag = &after_open[..close];
            let tag_end = cursor + close + 2;
            if let Some(ms) = timestamp_ms(tag) {
                line.times.push(Timestamp { ms });
            } else if looks_like_timestamp(tag) {
                return Err(format!(
                    "待核对：第 {} 行时间戳无效或超出范围",
                    result.len() + 1
                ));
            } else if let Some(role) = row_role(tag)? {
                if line.role.is_some_and(|existing| existing != role) {
                    return Err(format!("待核对：第 {} 行含冲突角色标记", result.len() + 1));
                }
                line.role = Some(role);
            } else if let Some((key, value)) = metadata_value(tag) {
                if key.eq_ignore_ascii_case("offset") {
                    line.offsets.push(value);
                }
                line.metadata.push((cursor, tag_end));
            } else {
                break;
            }
            cursor = tag_end;
        }
        line.text_start = cursor;
        line.lyric = !line.times.is_empty() || !body[cursor..].trim().is_empty();
        result.push(line);
        start = next;
    }
    Ok(result)
}

fn timestamp_groups(lines: &[RawLine<'_>]) -> BTreeMap<i64, Vec<usize>> {
    let mut groups: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        for time in &line.times {
            let group = groups.entry(time.ms).or_default();
            // A duplicate timestamp on one physical line is still one lane.
            if group.last() != Some(&index) {
                group.push(index);
            }
        }
    }
    groups
}

fn missing_track(role: &str) -> String {
    format!("待核对：未找到明确的 {role} 轨道；请核对来源或指定同时间戳内各轨角色")
}

/// `all` is always verbatim. Explicit filename roles identify a single track.
/// For an unclassified source, a track must have a row marker or a user-supplied
/// nth-lane role at every timestamp. An entirely unmarked single lane may be
/// selected as original, but never inferred as translation/romaji/bilingual.
/// `ignore` is an explicit user decision; `unknown` requires review.
pub fn select_lyrics(
    document: &DecodedLrc,
    version: &str,
    source_role: &str,
    lane_roles: &[String],
) -> Result<String, String> {
    let version = version.trim().to_ascii_lowercase();
    if version == "all" {
        return Ok(document.text.clone());
    }
    let wanted: &[Role] = match version.as_str() {
        "original" => &[Role::Original],
        "translation" => &[Role::Translation],
        "romaji" => &[Role::Romaji],
        "bilingual" => &[Role::Original, Role::Translation],
        _ => return Err(format!("不支持的歌词版本：{version}")),
    };
    let source_role = source_role.trim().to_ascii_lowercase();
    if let Some(role) = explicit_role(&source_role) {
        if role != Role::Ignore && wanted == [role] {
            return Ok(document.text.clone());
        }
        return Err(missing_track(&version));
    }
    if !matches!(source_role.as_str(), "all" | "unknown" | "") {
        return Err(format!("待核对：不是歌词来源角色：{source_role}"));
    }
    let lines = raw_lines(&document.text)?;
    if !lines.iter().any(|line| line.lyric) {
        return Err(missing_track(&version));
    }
    let groups = timestamp_groups(&lines);
    let mut assigned: Vec<Option<Role>> = lines.iter().map(|line| line.role).collect();
    if !lane_roles.is_empty() {
        let lanes: Vec<Role> = lane_roles
            .iter()
            .map(|role| {
                explicit_role(role)
                    .ok_or_else(|| format!("待核对：轨道角色 {role:?} 未明确，请指定角色"))
            })
            .collect::<Result<_, _>>()?;
        for (timestamp, indices) in &groups {
            if indices.len() != lanes.len() {
                return Err(format!(
                    "待核对：时间戳 {timestamp}ms 有 {} 行，与指定的 {} 轨不一致，无法安全选择版本",
                    indices.len(),
                    lanes.len()
                ));
            }
            for (&index, &role) in indices.iter().zip(&lanes) {
                if assigned[index].is_some_and(|previous| previous != role) {
                    return Err(format!(
                        "待核对：第 {} 行的语言标记或多时间戳分组与指定轨道角色冲突",
                        index + 1
                    ));
                }
                assigned[index] = Some(role);
            }
        }
    } else if !lines.iter().any(|line| line.lyric && line.role.is_some()) {
        if wanted == [Role::Original] && groups.values().all(|indices| indices.len() == 1) {
            return Ok(document.text.clone());
        }
        return Err(missing_track(&version));
    }
    if let Some(index) = lines
        .iter()
        .enumerate()
        .find_map(|(index, line)| (line.lyric && assigned[index].is_none()).then_some(index))
    {
        return Err(format!(
            "待核对：第 {} 行没有明确角色，不能静默丢弃原文；请补充语言标记或轨道映射",
            index + 1
        ));
    }
    for role in wanted {
        if !lines
            .iter()
            .enumerate()
            .any(|(index, line)| line.lyric && assigned[index] == Some(*role))
        {
            return Err(missing_track(role.name()));
        }
    }
    let mut selected = String::new();
    for (index, line) in lines.iter().enumerate() {
        if !line.lyric || assigned[index].is_some_and(|role| wanted.contains(&role)) {
            selected.push_str(line.raw);
        } else if !line.metadata.is_empty() {
            // Inline global metadata belongs to the document even if that
            // physical row's lyric belongs to an unselected track.
            for &(start, end) in &line.metadata {
                selected.push_str(&line.body[start..end]);
            }
            selected.push_str(line.ending);
        }
    }
    Ok(selected)
}

fn document_offset(lines: &[RawLine<'_>]) -> Result<i64, String> {
    let mut found = None;
    for line in lines {
        for value in &line.offsets {
            let offset = value
                .parse::<i64>()
                .map_err(|_| format!("无法组合：offset {value:?} 无效或超出范围"))?;
            if found.is_some_and(|previous| previous != offset) {
                return Err("无法组合：同一文档包含多个不同 offset，请先核对".into());
            }
            found = Some(offset);
        }
    }
    Ok(found.unwrap_or(0))
}

fn shifted_ms(ms: i64, delta: i128) -> Result<i64, String> {
    let shifted = i128::from(ms) + delta;
    i64::try_from(shifted)
        .ok()
        .filter(|value| *value >= 0)
        .ok_or_else(|| "无法组合：偏移换算后时间戳为负或超出范围，未截断时间轴".into())
}

fn shift_timecode(tag: &str, delta: i128) -> Result<Option<String>, String> {
    let Some(ms) = timestamp_ms(tag) else {
        if looks_like_timestamp(tag) {
            return Err(format!("无法组合：不能安全调整时间标记 {tag:?}"));
        }
        return Ok(None);
    };
    let shifted = shifted_ms(ms, delta)?;
    let core = tag.trim();
    let (minutes, rest) = core.split_once(':').expect("validated timestamp");
    let fraction = rest
        .find(['.', ':'])
        .map(|index| (&rest[index..index + 1], &rest[index + 1..]));
    let remainder = shifted % 1_000;
    let mut formatted = format!(
        "{:0width$}:{:02}",
        shifted / 60_000,
        (shifted / 1_000) % 60,
        width = minutes.len()
    );
    if let Some((separator, digits)) = fraction {
        let precision = if digits.len() >= 3 {
            3
        } else if remainder % 10_i64.pow((3 - digits.len()) as u32) == 0 {
            digits.len()
        } else {
            3
        };
        formatted.push_str(separator);
        formatted.push_str(&format!(
            "{:0width$}",
            remainder / 10_i64.pow((3 - precision) as u32),
            width = precision
        ));
        // Millisecond offsets leave the finer fractional digits unchanged.
        if digits.len() > 3 {
            formatted.push_str(&digits[3..]);
        }
    } else if remainder != 0 {
        formatted.push_str(&format!(".{remainder:03}"));
    }
    let leading = tag.len() - tag.trim_start().len();
    let trailing = tag.trim_end().len();
    Ok(Some(format!(
        "{}{}{}",
        &tag[..leading],
        formatted,
        &tag[trailing..]
    )))
}

/// Shift both line stamps and enhanced-LRC word stamps, keeping all other
/// bytes, including word text, spacing, tag delimiters, and newline styles.
fn shift_markers(text: &str, delta: i128) -> Result<String, String> {
    if delta == 0 {
        return Ok(text.to_string());
    }
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find(['[', '<']) {
        let open = cursor + relative;
        output.push_str(&text[cursor..open]);
        let close_character = if text.as_bytes()[open] == b'[' {
            ']'
        } else {
            '>'
        };
        let Some(relative_close) = text[open + 1..].find(close_character) else {
            if looks_like_timestamp(&text[open + 1..]) {
                return Err("无法组合：逐字时间标记缺少结束括号".into());
            }
            // A literal unmatched opener must not hide later word stamps.
            output.push_str(&text[open..open + 1]);
            cursor = open + 1;
            continue;
        };
        let close = open + 1 + relative_close;
        if let Some(shifted) = shift_timecode(&text[open + 1..close], delta)? {
            output.push_str(&text[open..open + 1]);
            output.push_str(&shifted);
            output.push(close_character);
        } else {
            output.push_str(&text[open..close + 1]);
        }
        cursor = close + 1;
    }
    output.push_str(&text[cursor..]);
    Ok(output)
}

fn without_metadata(line: &RawLine<'_>) -> String {
    let mut result = String::new();
    let mut cursor = 0;
    for &(start, end) in &line.metadata {
        result.push_str(&line.body[cursor..start]);
        cursor = end;
    }
    result.push_str(&line.body[cursor..]);
    result.push_str(line.ending);
    result
}

struct Cue {
    text: String,
    times: Vec<i64>,
    first: i64,
    translated: bool,
}

fn append_chunk(output: &mut String, chunk: &str, newline: &str) {
    if !output.is_empty() && !output.ends_with(['\r', '\n']) {
        output.push_str(newline);
    }
    output.push_str(chunk);
}

/// Combine two synced documents in the original's offset coordinate system.
/// Playback uses `timestamp - offset`, so translation stamps (including word
/// stamps) move by `original_offset - translation_offset`. Negative/overflowing
/// stamps and untimed lyric rows are errors, rather than silently discarded.
/// Original metadata survives; translation metadata cannot override it.
pub fn combine_lyrics(original: &str, translation: &str) -> Result<String, String> {
    let original_lines = raw_lines(original)?;
    let translated_lines = raw_lines(translation)?;
    let delta = i128::from(document_offset(&original_lines)?)
        - i128::from(document_offset(&translated_lines)?);
    let newline = original_lines
        .iter()
        .find_map(|line| (!line.ending.is_empty()).then_some(line.ending))
        .unwrap_or("\n");
    let mut header = String::new();
    let mut cues = Vec::new();
    for (translated, lines) in [(false, &original_lines), (true, &translated_lines)] {
        let mut meaningful_timed_line = false;
        for line in lines {
            if !line.lyric {
                if !translated {
                    header.push_str(line.raw);
                }
                continue;
            }
            if line.times.is_empty() {
                return Err(format!(
                    "无法组合：{}含没有时间轴的歌词行，请先补齐时间戳",
                    if translated { "译文" } else { "原文" }
                ));
            }
            meaningful_timed_line |= !line.body[line.text_start..].trim().is_empty();
            let times: Vec<i64> = line
                .times
                .iter()
                .map(|time| shifted_ms(time.ms, if translated { delta } else { 0 }))
                .collect::<Result<_, _>>()?;
            let first = *times.iter().min().expect("nonempty timestamps");
            let text = if translated {
                shift_markers(&without_metadata(line), delta)?
            } else {
                line.raw.to_string()
            };
            cues.push(Cue {
                text,
                times,
                first,
                translated,
            });
        }
        if !meaningful_timed_line {
            return Err(format!(
                "无法组合：{}缺少带时间轴的有效歌词",
                if translated { "译文" } else { "原文" }
            ));
        }
    }
    let mut originals_at: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (index, cue) in cues.iter().enumerate().filter(|(_, cue)| !cue.translated) {
        for time in &cue.times {
            let indices = originals_at.entry(*time).or_default();
            if indices.last() != Some(&index) {
                indices.push(index);
            }
        }
    }
    let mut order: Vec<usize> = (0..cues.len()).collect();
    order.sort_by_key(|&index| (cues[index].first, cues[index].translated, index));
    let mut emitted = vec![false; cues.len()];
    let mut output = header;
    for index in order {
        if cues[index].translated {
            // Whole multi-stamp rows cannot always be physically sorted by
            // every stamp. Emit shared original rows first so every equal-time
            // group still has original before translation, without expansion.
            let mut prerequisites = Vec::new();
            for time in &cues[index].times {
                if let Some(indices) = originals_at.remove(time) {
                    prerequisites.extend(indices);
                }
            }
            prerequisites.sort_unstable_by_key(|&other| (cues[other].first, other));
            prerequisites.dedup();
            for other in prerequisites {
                if !emitted[other] {
                    append_chunk(&mut output, &cues[other].text, newline);
                    emitted[other] = true;
                }
            }
        }
        if !emitted[index] {
            append_chunk(&mut output, &cues[index].text, newline);
            emitted[index] = true;
        }
    }
    Ok(output)
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
