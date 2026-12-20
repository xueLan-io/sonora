//! LRC 歌词解析模块（仅依赖 std 与 serde）。
//!
//! 功能：解析 LRC 文本、查找/保存外挂 `.lrc`、按播放位置计算高亮行、序列化回 LRC。

/// 歌词读改写序列化锁：导入/下载/改时间轴都走这把锁（命令层引用同一个静态）。
pub static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
pub mod krc;
pub mod online;
mod persistence;
pub mod versions;
pub mod word;
#[cfg(test)]
use persistence::{cache_path, load_cached, portable_path, save_cached};
pub use persistence::{load_for_record, save_for_record, SaveResult};
pub use versions::LyricVersion;
#[cfg(test)]
mod format_tests;
mod qrc;
mod ttml;
mod xml;

pub fn parse_format(text: &str, format: &str) -> Result<Lyrics, String> {
    if text.len() > 4 * 1024 * 1024 {
        return Err("歌词文件超过 4 MB".into());
    }
    let result = match format.to_ascii_lowercase().as_str() {
        "qrc" => qrc::parse(text)?,
        "ttml" | "xml" => ttml::parse(text)?,
        "yrc" => word::parse_yrc(text),
        "lrc" | "txt" => split_bilingual(parse_lrc(text)),
        _ => return Err("支持 LRC、YRC、解密 QRC、TTML 歌词".into()),
    };
    if result.lines.is_empty() {
        return Err("歌词文件没有有效内容；已保留原歌词".into());
    }
    Ok(result)
}

/// 单行歌词：时间戳（毫秒）+ 文本。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
}

/// 解析后的歌词集合。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Default)]
pub struct Lyrics {
    /// 行按时间升序排列（纯文本歌词全部为 0 且保持原顺序）
    pub lines: Vec<LyricLine>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub word_lines: Vec<word::WordLine>,
    /// User adjustment: positive means the lyric appears later. LRC offset is retained separately.
    #[serde(default)]
    pub user_delay_ms: i64,
    /// Translation has its own timeline; original text is never concatenated with it.
    #[serde(default)]
    pub translations: Vec<LyricLine>,
    /// Romanization lane, independent of translation. The UI picks one secondary lane
    /// (translation XOR romaji); keeping both lets the user switch without reloading.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub romaji: Vec<LyricLine>,
    #[serde(default)]
    pub source: Option<String>,
    /// `[offset:±xxx]`，毫秒；正数表示歌词整体延后，负数表示提前
    pub offset_ms: i64,
    /// `[ti:]` 标题
    pub title: Option<String>,
    /// `[ar:]` 艺术家
    pub artist: Option<String>,
    /// `[al:]` 专辑
    pub album: Option<String>,
    /// `[by:]` 制作
    pub by: Option<String>,
    /// 是否含时间戳（纯文本歌词为 false）
    pub is_synced: bool,
}

/// 解析 LRC 文本。
///
/// - 支持 `[mm:ss.xx]`、`[mm:ss:xx]`、`[mm:ss]`，小数位任意长度，分钟可超过 99
/// - 一行多个时间戳展开为多行；无时间戳的纯文本行以 `time_ms = 0` 保留
/// - 元数据 `[ti:] [ar:] [al:] [by:] [offset:]`（键大小写不敏感）
/// - 时间戳无序时稳定排序；坏行跳过；处理 BOM 与 CRLF
/// 行首角色标记：译文/罗马音都归入 `translations` 一条副轨（罗马音不新增独立轨）。
/// 与 `tag_tools::source` 的 sidecar/row 角色口径保持一致，绝不按文本内容猜语言。
fn row_role_tag(content: &str) -> Option<&'static str> {
    let lower = content.trim().to_ascii_lowercase();
    let value = lower
        .strip_prefix("role:")
        .or_else(|| lower.strip_prefix("lang:"))
        .or_else(|| lower.strip_prefix("language:"))
        .unwrap_or(&lower);
    match value {
        "romaji" | "romanized" | "romanised" | "romanization" | "romanisation" => Some("romaji"),
        "translation" | "translated" | "trans" | "zh" | "zh-cn" | "zh-tw" | "zh-hans"
        | "zh-hant" | "zh-hans-cn" | "zh-hant-tw" | "chs" | "cht" | "cn" => Some("translation"),
        "original" | "orig" | "ja" | "ja-jp" | "jp" | "jpn" | "en" | "en-us" | "en-gb"
        | "ko" | "ko-kr" | "kor" => Some("original"),
        _ => None,
    }
}

pub fn parse_lrc(text: &str) -> Lyrics {
    // 统一换行符并去掉 BOM
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut lyrics = Lyrics::default();
    let mut saw_timestamp = false;
    let mut romaji_rows: Vec<LyricLine> = Vec::new();

    for raw in text.split('\n') {
        let mut rest = raw;
        let mut times: Vec<u64> = Vec::new();
        let mut has_tag = false;
        let mut row_role: Option<&'static str> = None;

        // 逐组解析行首方括号：时间戳收集、元数据与角色标记记录，遇无法识别的内容停止
        while let Some(after_open) = rest.strip_prefix('[') {
            let Some(close) = after_open.find(']') else {
                break;
            };
            let content = &after_open[..close];
            let tail = &after_open[close + 1..];
            if let Some(ms) = parse_timestamp(content) {
                times.push(ms);
                saw_timestamp = true;
            } else if let Some((key, value)) = parse_meta_tag(content) {
                apply_meta_tag(&mut lyrics, key, value);
                has_tag = true;
            } else if let Some(role) = row_role_tag(content) {
                row_role = Some(role);
                has_tag = true;
            } else {
                break;
            }
            rest = tail;
        }

        if !times.is_empty() {
            // 每个时间戳展开成独立行
            for ms in times {
                let line = LyricLine {
                    time_ms: ms,
                    text: rest.trim().to_string(),
                };
                match row_role {
                    Some("translation") => lyrics.translations.push(line),
                    Some("romaji") => romaji_rows.push(line),
                    _ => lyrics.lines.push(line),
                }
            }
        } else if has_tag {
            // 纯元数据行，不产生歌词行
        } else if rest.starts_with('[') {
            // 以无法识别的方括号开头：坏行，跳过
        } else if !rest.trim().is_empty() {
            // 纯文本行：time_ms = 0
            lyrics.lines.push(LyricLine {
                time_ms: 0,
                text: rest.trim().to_string(),
            });
        }
    }

    // 罗马音独立成轨，与译文并存；UI 二选一显示，互不覆盖。
    if !romaji_rows.is_empty() {
        lyrics.romaji = romaji_rows;
        lyrics.romaji.sort_by_key(|line| line.time_ms);
    }

    lyrics.is_synced = saw_timestamp;
    // 稳定排序：时间戳无序时按时间排列，相同时间保持原有顺序
    lyrics.lines.sort_by_key(|a| a.time_ms);
    lyrics
}

/// 根据音频文件路径查找外挂歌词：
/// 1. 同目录同主名 `.lrc`（大小写不敏感）
/// 2. `<dir>/lyrics/<stem>.lrc`
pub fn find_external(audio_path: &Path) -> Option<PathBuf> {
    let stem = audio_path.file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }
    let dir = audio_path.parent()?;
    // 相对文件名（无目录部分）时按当前目录处理
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    find_lrc_in_dir(dir, stem).or_else(|| find_lrc_in_dir(&dir.join("lyrics"), stem))
}

/// 罗马音旁车文件名：与 `tag_tools::source::sidecar_role` 的罗马音后缀一致。
const ROMAJI_SUFFIXES: [&str; 5] =
    ["romaji", "romanized", "romanised", "romanization", "romanisation"];

/// 补副轨：译文 `.translated.lrc` 填 `translations`，罗马音旁车填 `romaji`，
/// 两条轨独立并存，UI 二选一显示。已有内容的轨不再覆盖（内嵌 role 标记优先）。
fn with_secondary_sidecar(audio_path: &Path, mut lyrics: Lyrics) -> Lyrics {
    if lyrics.translations.is_empty() {
        if let Some(text) = read_lrc_file(&audio_path.with_extension("translated.lrc")) {
            let translated = parse_lrc(&text);
            if !translated.lines.is_empty() {
                lyrics = with_translation(lyrics, translated);
            }
        }
    }
    if lyrics.romaji.is_empty() {
        let stem = audio_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        for suffix in ROMAJI_SUFFIXES {
            // `.romaji.lrc` 是复合扩展名：with_extension 只换最后一段，需显式拼主名。
            let path = audio_path.with_file_name(format!("{stem}.{suffix}.lrc"));
            if let Some(text) = read_lrc_file(&path) {
                let romaji = parse_lrc(&text);
                if !romaji.lines.is_empty() {
                    lyrics = with_romaji(lyrics, romaji);
                    break;
                }
            }
        }
    }
    lyrics
}

/// 把罗马音文本的时间轴对齐后写入 `romaji` 轨（与 [`with_translation`] 同口径）。
pub fn with_romaji(mut original: Lyrics, romaji: Lyrics) -> Lyrics {
    let delta = original.offset_ms.saturating_sub(romaji.offset_ms);
    original.romaji = romaji
        .lines
        .into_iter()
        .map(|mut line| {
            line.time_ms = (line.time_ms as i64).saturating_add(delta).max(0) as u64;
            line
        })
        .collect();
    original
}

/// 综合加载：优先内嵌歌词文本（含时间戳时），否则外挂 `.lrc`；都没有返回 `None`。
pub fn load_for_track(audio_path: &Path, embedded_text: Option<&str>) -> Option<Lyrics> {
    for format in ["ttml", "qrc"] {
        if let Some(text) = read_lrc_file(&audio_path.with_extension(format)) {
            if let Ok(lyrics) = parse_format(&text, format) {
                if lyrics.is_synced {
                    return Some(with_secondary_sidecar(audio_path, lyrics));
                }
            }
        }
    }
    // KRC（酷狗逐字歌词）：二进制加密格式，按字节读入解密解析。
    if let Ok(bytes) = std::fs::read(&audio_path.with_extension("krc")) {
        if let Some(lyrics) = krc::parse_krc_bytes(&bytes) {
            if lyrics.is_synced {
                // krc 自带翻译时保留，否则沿用外挂 translated/romaji
                return Some(with_secondary_sidecar(audio_path, lyrics));
            }
        }
    }
    if let Some(text) = read_lrc_file(&audio_path.with_extension("yrc")) {
        let lyrics = word::parse_yrc(&text);
        if lyrics.is_synced {
            return Some(with_secondary_sidecar(audio_path, lyrics));
        }
    }
    if let Some(text) = embedded_text {
        let lyrics = parse_lrc(text);
        if lyrics.is_synced {
            return Some(split_bilingual(lyrics));
        }
    }
    let path = find_external(audio_path)?;
    let text = read_lrc_file(&path)?;
    let lyrics = split_bilingual(parse_lrc(&text));
    Some(with_secondary_sidecar(audio_path, lyrics))
}

pub fn with_translation(mut original: Lyrics, translated: Lyrics) -> Lyrics {
    let delta = original.offset_ms.saturating_sub(translated.offset_ms);
    original.translations = translated
        .lines
        .into_iter()
        .map(|mut line| {
            line.time_ms = (line.time_ms as i64).saturating_add(delta).max(0) as u64;
            line
        })
        .collect();
    original
}

/// Common bilingual LRC convention: original, translation at an identical timestamp.
/// Plain lyrics and more than two distinct simultaneous lines are left intact.
pub fn split_bilingual(mut lyrics: Lyrics) -> Lyrics {
    if !lyrics.is_synced || !lyrics.translations.is_empty() {
        return lyrics;
    }
    let mut original = Vec::new();
    let mut translations = Vec::new();
    let mut i = 0;
    while i < lyrics.lines.len() {
        let mut end = i + 1;
        while end < lyrics.lines.len() && lyrics.lines[end].time_ms == lyrics.lines[i].time_ms {
            end += 1;
        }
        if end - i == 2
            && !lyrics.lines[i].text.is_empty()
            && !lyrics.lines[i + 1].text.is_empty()
            && lyrics.lines[i].text != lyrics.lines[i + 1].text
        {
            original.push(lyrics.lines[i].clone());
            translations.push(lyrics.lines[i + 1].clone());
        } else {
            original.extend_from_slice(&lyrics.lines[i..end]);
        }
        i = end;
    }
    lyrics.lines = original;
    lyrics.translations = translations;
    lyrics
}

/// 一行的译文配对容差：不超过自身时长的一半（最多 2s，最少 0.3s）。
///
/// 译文是**独立时间轴**，同一句常比原文早/晚几十到几百毫秒，所以不能按下标硬配；
/// 但也不该越过半句去抢下一句的译文。
fn pair_tolerance(lines: &[LyricLine], index: usize) -> u64 {
    let start = lines[index].time_ms;
    let end = lines
        .get(index + 1)
        .map(|line| line.time_ms)
        .unwrap_or(start.saturating_add(4000));
    (end.saturating_sub(start) / 2).clamp(300, 2000)
}

/// 原文行 → 译文行下标的配对；`None` 表示这一句没有对应译文（显示留空）。
///
/// 双语歌词的两份时间轴行数经常不同（制作人员信息、未翻译的副歌、间奏、缺行都会错位），
/// 所以这里**不按下标配对**，而是：
/// 1. 时间戳相同的配对得分最高（双语 LRC 常见同一时间戳两行），永远优先；
/// 2. 其余按「顺序不交叉 + 一条译文只用一次 + 半句内就近」做加权对齐，容差见
///    [`pair_tolerance`]：偏差越小得分越高，宁可留空也不跨句乱配；
/// 3. 没有时间戳的纯文本歌词才退回按行序对应。
pub fn translation_pairs(lyrics: &Lyrics) -> Vec<Option<usize>> {
    lane_pairs(&lyrics.lines, &lyrics.translations, lyrics.is_synced)
}

/// 原文行 → 罗马音行下标的配对，与 [`translation_pairs`] 同一套时间轴对齐口径。
pub fn romaji_pairs(lyrics: &Lyrics) -> Vec<Option<usize>> {
    lane_pairs(&lyrics.lines, &lyrics.romaji, lyrics.is_synced)
}

/// 通用副轨配对：原文 `lines` → 副轨 `lane`（译文或罗马音）。不按下标，按时间轴对齐。
fn lane_pairs(lines: &[LyricLine], lane: &[LyricLine], synced: bool) -> Vec<Option<usize>> {
    let translations = lane;
    let mut pairs = vec![None; lines.len()];
    if lines.is_empty() || translations.is_empty() {
        return pairs;
    }
    if !synced {
        for (index, slot) in pairs.iter_mut().enumerate() {
            if index < translations.len() {
                *slot = Some(index);
            }
        }
        return pairs;
    }

    // 保序加权对齐：得分 = 容差 - 偏差 + 1（跳过任一侧得 0 分，只跳过不罚分）。
    let (rows, cols) = (lines.len(), translations.len());
    let stride = cols + 1;
    // back[i * stride + j]：0 跳过原文行 / 1 跳过译文行 / 2 配对
    let mut back = vec![0u8; (rows + 1) * stride];
    let mut prev = vec![0u64; stride];
    let mut cur = vec![0u64; stride];
    for i in 1..=rows {
        cur[0] = 0;
        let line_ms = lines[i - 1].time_ms;
        let tolerance = pair_tolerance(lines, i - 1);
        for j in 1..=cols {
            let mut best = prev[j];
            let mut step = 0u8;
            if cur[j - 1] > best {
                best = cur[j - 1];
                step = 1;
            }
            let delta = line_ms.abs_diff(translations[j - 1].time_ms);
            if delta <= tolerance {
                let score = prev[j - 1] + (tolerance - delta) + 1;
                if score > best {
                    best = score;
                    step = 2;
                }
            }
            cur[j] = best;
            back[i * stride + j] = step;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    let (mut i, mut j) = (rows, cols);
    while i > 0 && j > 0 {
        match back[i * stride + j] {
            2 => {
                pairs[i - 1] = Some(j - 1);
                i -= 1;
                j -= 1;
            }
            1 => j -= 1,
            _ => i -= 1,
        }
    }
    pairs
}

/// 取某一句的译文；没有对应译文（或译文与原文相同）时返回空串。
pub fn translation_for<'a>(lyrics: &'a Lyrics, pairs: &[Option<usize>], index: usize) -> &'a str {
    lane_for(lyrics, &lyrics.translations, pairs, index)
}

/// 取某一句的罗马音；没有对应行（或与原文相同）时返回空串。
pub fn romaji_for<'a>(lyrics: &'a Lyrics, pairs: &[Option<usize>], index: usize) -> &'a str {
    lane_for(lyrics, &lyrics.romaji, pairs, index)
}

/// 通用副轨取行：从 `lane` 里按 `pairs` 取第 `index` 句，空串或与原文相同视为无。
fn lane_for<'a>(
    lyrics: &'a Lyrics,
    lane: &'a [LyricLine],
    pairs: &[Option<usize>],
    index: usize,
) -> &'a str {
    let Some(text) = pairs
        .get(index)
        .copied()
        .flatten()
        .and_then(|slot| lane.get(slot))
        .map(|line| line.text.trim())
    else {
        return "";
    };
    let original = lines_text(lyrics, index);
    if text.is_empty() || text == original {
        ""
    } else {
        text
    }
}

fn lines_text<'a>(lyrics: &'a Lyrics, index: usize) -> &'a str {
    lyrics
        .lines
        .get(index)
        .map(|line| line.text.trim())
        .unwrap_or("")
}

pub fn translation_lrc(lyrics: &Lyrics) -> String {
    let mut translated = lyrics.clone();
    translated.lines = lyrics.translations.clone();
    translated.translations.clear();
    to_lrc(&translated)
}

/// 给定播放位置（毫秒）返回当前应高亮的行索引。
///
/// 未同步歌词或早于第一行时返回 `None`；
/// 比较位置为 `position_ms + offset_ms`（`offset` 为负表示歌词提前）。
/// 前端在本地按 position 事件计算高亮行；此处保留供测试与复用。
#[allow(dead_code)]
pub fn active_line_index(lyrics: &Lyrics, position_ms: u64) -> Option<usize> {
    if !lyrics.is_synced || lyrics.lines.is_empty() {
        return None;
    }
    let effective = i64::try_from(position_ms)
        .unwrap_or(i64::MAX)
        .saturating_add(lyrics.offset_ms)
        .saturating_sub(lyrics.user_delay_ms);
    if effective < 0 {
        return None;
    }
    let effective = effective as u64;
    // 行已按时间排序：取最后一个 time_ms <= effective 的行
    let mut active: Option<usize> = None;
    for (i, line) in lyrics.lines.iter().enumerate() {
        if line.time_ms <= effective {
            active = Some(i);
        }
    }
    active
}

/// 保存外挂 `.lrc` 到音频同目录（文件名 = 音频主名 + `.lrc`），返回写入路径。
pub fn save_external(audio_path: &Path, lyrics: &Lyrics) -> Result<PathBuf, String> {
    let stem = audio_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "音频路径不含有效文件主名".to_string())?;
    let target = audio_path.with_extension("lrc");
    // 目标目录必须存在（音频所在目录）
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(format!("目录不存在: {}", parent.display()));
        }
    }
    crate::tag_tools::storage::with_path_lock(audio_path, || {
        std::fs::write(&target, to_lrc(lyrics))
            .map_err(|e| format!("写入歌词文件 {} 失败: {e}", target.display()))
    })?;
    let _ = stem;
    Ok(target)
}

/// 把 `Lyrics` 序列化为 LRC 文本。
pub fn to_lrc(lyrics: &Lyrics) -> String {
    let mut out = String::new();
    if let Some(v) = &lyrics.title {
        out.push_str("[ti:");
        out.push_str(v);
        out.push_str("]\n");
    }
    if let Some(v) = &lyrics.artist {
        out.push_str("[ar:");
        out.push_str(v);
        out.push_str("]\n");
    }
    if let Some(v) = &lyrics.album {
        out.push_str("[al:");
        out.push_str(v);
        out.push_str("]\n");
    }
    if let Some(v) = &lyrics.by {
        out.push_str("[by:");
        out.push_str(v);
        out.push_str("]\n");
    }
    let export_offset = lyrics.offset_ms.saturating_sub(lyrics.user_delay_ms);
    if export_offset != 0 {
        if export_offset > 0 {
            out.push_str("[offset:+");
        } else {
            out.push_str("[offset:");
        }
        out.push_str(&export_offset.to_string());
        out.push_str("]\n");
    }
    if lyrics.is_synced {
        for line in &lyrics.lines {
            out.push_str(&format_timestamp(line.time_ms));
            out.push_str(&line.text);
            out.push('\n');
        }
    } else {
        // 纯文本歌词：不带时间戳输出
        for line in &lyrics.lines {
            out.push_str(&line.text);
            out.push('\n');
        }
    }
    out
}

/// 解析方括号内的时间戳：`mm:ss.xx` / `mm:ss:xx` / `mm:ss`。
/// 非法内容返回 `None`；分钟位数不限（> 99 合法），小数位任意长度。
fn parse_timestamp(content: &str) -> Option<u64> {
    let (mm_str, rest) = content.trim().split_once(':')?;
    if !is_all_digits(mm_str) {
        return None;
    }
    let mm: u64 = mm_str.parse().ok()?;
    let (ss_str, frac) = match rest.split_once(['.', ':']) {
        Some((ss, frac)) => (ss, Some(frac)),
        None => (rest, None),
    };
    if !is_all_digits(ss_str) {
        return None;
    }
    let ss: u64 = ss_str.parse().ok()?;
    let frac_ms = match frac {
        Some(f) => {
            if !is_all_digits(f) {
                return None;
            }
            // 小数位任意长度：取前三位，不足补零，超出截断
            let digits: String = f.chars().take(3).collect();
            let mut ms: u64 = digits.parse().unwrap_or(0);
            for _ in digits.len()..3 {
                ms = ms.saturating_mul(10);
            }
            ms
        }
        None => 0,
    };
    Some(
        mm.saturating_mul(60_000)
            .saturating_add(ss.saturating_mul(1_000))
            .saturating_add(frac_ms),
    )
}

/// 识别元数据标签 `ti / ar / al / by / offset`（大小写不敏感），
/// 返回规范化键与去空白值。
fn parse_meta_tag(content: &str) -> Option<(&'static str, &str)> {
    let (key, value) = content.trim().split_once(':')?;
    let key = match key.trim().to_ascii_lowercase().as_str() {
        "ti" => "ti",
        "ar" => "ar",
        "al" => "al",
        "by" => "by",
        "offset" => "offset",
        _ => return None,
    };
    Some((key, value.trim()))
}

/// 应用元数据标签；`offset` 值非法时忽略该标签。
fn apply_meta_tag(lyrics: &mut Lyrics, key: &str, value: &str) {
    match key {
        "ti" => lyrics.title = Some(value.to_string()),
        "ar" => lyrics.artist = Some(value.to_string()),
        "al" => lyrics.album = Some(value.to_string()),
        "by" => lyrics.by = Some(value.to_string()),
        "offset" => {
            if let Ok(v) = value.parse::<i64>() {
                lyrics.offset_ms = v;
            }
        }
        _ => {}
    }
}

/// 毫秒格式化为 `[mm:ss.xx]`；不足整厘秒时输出三位毫秒以保证往返一致。
fn format_timestamp(ms: u64) -> String {
    let total_secs = ms / 1_000;
    let minutes = total_secs / 60;
    let seconds = total_secs % 60;
    let remainder = ms % 1_000;
    if remainder % 10 == 0 {
        format!("[{minutes:02}:{seconds:02}.{:02}]", remainder / 10)
    } else {
        format!("[{minutes:02}:{seconds:02}.{remainder:03}]")
    }
}

/// 非空且全部为 ASCII 数字。
fn is_all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// 在目录中查找主名与 `stem` 相同（大小写不敏感）、扩展名为 `.lrc` 的文件。
fn find_lrc_in_dir(dir: &Path, stem: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let stem_lower = stem.to_lowercase();
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path_name = Path::new(name);
        let is_lrc = path_name
            .extension()
            .map(|e| e.eq_ignore_ascii_case("lrc"))
            .unwrap_or(false);
        if !is_lrc {
            continue;
        }
        let file_stem = path_name.file_stem().and_then(|s| s.to_str());
        if let Some(file_stem) = file_stem {
            if file_stem.to_lowercase() == stem_lower {
                return Some(entry.path());
            }
        }
    }
    None
}

/// 读取歌词文件：UTF-8 优先，非 UTF-8（如 GBK）按字节损耗转换以尽量展示。
fn read_lrc_file(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    match String::from_utf8(bytes) {
        Ok(s) => Some(s),
        Err(e) => Some(String::from_utf8_lossy(e.as_bytes()).into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_words_delay_and_translation_survive_local_restart() {
        let dir = temp_dir("v6-word-cache");
        let mut lyric = word::parse_yrc("[1000,2000](1000,1000,0)你(2000,1000,0)好");
        lyric.offset_ms = 250;
        lyric.user_delay_ms = 1000;
        lyric.translations.push(LyricLine {
            time_ms: 1000,
            text: "Hello".into(),
        });
        save_cached(&dir, "song", &lyric).unwrap();
        let restored = load_cached(&dir, "song").unwrap();
        assert_eq!(restored, lyric);
        assert_eq!(active_line_index(&restored, 1749), None);
        assert_eq!(active_line_index(&restored, 1750), Some(0));
        let exported = parse_lrc(&to_lrc(&restored));
        assert_eq!(exported.offset_ms, -750);
        assert_eq!(active_line_index(&exported, 1750), Some(0));
        assert!(translation_lrc(&restored).contains("Hello"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_cached_json_defaults_new_timing_fields() {
        let legacy = r#"{"lines":[{"time_ms":1000,"text":"旧歌词"}],"offset_ms":0,"title":null,"artist":null,"album":null,"by":null,"is_synced":true}"#;
        let lyric: Lyrics = serde_json::from_str(legacy).unwrap();
        assert!(lyric.word_lines.is_empty());
        assert_eq!(lyric.user_delay_ms, 0);
        assert_eq!(active_line_index(&lyric, 1000), Some(0));
    }

    #[test]
    fn external_yrc_translation_and_invalid_yrc_lrc_fallback() {
        let dir = temp_dir("v6-external-word");
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("song.wav");
        std::fs::write(
            audio.with_extension("yrc"),
            "[1000,2000](1000,1000,0)你(2000,1000,0)好",
        )
        .unwrap();
        std::fs::write(audio.with_extension("translated.lrc"), "[00:01.000]Hello").unwrap();
        let loaded = load_for_track(&audio, None).unwrap();
        assert_eq!(loaded.word_lines.len(), 1);
        assert_eq!(loaded.translations[0].text, "Hello");
        std::fs::write(audio.with_extension("yrc"), "corrupt data").unwrap();
        std::fs::write(audio.with_extension("lrc"), "[00:01.000]原文").unwrap();
        let fallback = load_for_track(&audio, None).unwrap();
        assert!(fallback.word_lines.is_empty());
        assert_eq!(fallback.lines[0].text, "原文");
        assert_eq!(fallback.translations[0].text, "Hello");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn external_krc_sidecar_loads_words_and_translated_lrc() {
        let dir = temp_dir("v6-external-krc");
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("song.wav");
        let krc_text = "[0,3018]<0,780,0>敢<780,192,0>当\n[3018,561]<0,120,0>词\n";
        std::fs::write(
            audio.with_extension("krc"),
            krc::build_krc_fixture(krc_text, krc::KEY_V2_TEST),
        )
        .unwrap();
        std::fs::write(audio.with_extension("translated.lrc"), "[00:03.018]Lyrics").unwrap();
        let loaded = load_for_track(&audio, None).unwrap();
        assert_eq!(loaded.source.as_deref(), Some("krc"));
        assert_eq!(loaded.lines.len(), 2);
        assert_eq!(loaded.word_lines.len(), 2);
        assert_eq!(loaded.word_lines[0].words[0].text, "敢");
        assert_eq!(loaded.translations[0].text, "Lyrics");
        // krc 损坏时回退到外挂 lrc
        std::fs::write(audio.with_extension("krc"), b"krc1\x00\x01\x02\x03").unwrap();
        std::fs::write(audio.with_extension("lrc"), "[00:00.000]敢当").unwrap();
        let fallback = load_for_track(&audio, None).unwrap();
        assert!(fallback.word_lines.is_empty());
        assert_eq!(fallback.lines[0].text, "敢当");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_word_lyrics_beat_downloaded_cache_with_fallback() {
        let dir = temp_dir("krc-beats-download");
        let audio = dir.join("song.wav");
        std::fs::write(&audio, b"audio fixture").unwrap();
        let krc_text = "[1000,2000]<0,1000,0>敢<1000,1000,0>当\n";
        std::fs::write(
            audio.with_extension("krc"),
            krc::build_krc_fixture(krc_text, krc::KEY_V2_TEST),
        )
        .unwrap();
        let track = crate::models::Track {
            id: "row".into(),
            path: audio.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let mut downloaded_lyrics = downloaded();
        downloaded_lyrics.user_delay_ms = 700;
        let profile = dir.join("profile");
        save_for_record(&profile, &track, &downloaded_lyrics).unwrap();
        // 本地逐字 sidecar 优先于下载缓存，并回填已保存的延迟微调
        let loaded = load_for_record(&profile, &track).unwrap();
        assert_eq!(loaded.source.as_deref(), Some("krc"));
        assert_eq!(loaded.lines[0].text, "敢当");
        assert_eq!(loaded.word_lines.len(), 1);
        assert_eq!(loaded.user_delay_ms, 700);
        // krc 损坏时回退到下载缓存
        std::fs::write(audio.with_extension("krc"), b"krc1\x00\x01\x02\x03").unwrap();
        let fallback = load_for_record(&profile, &track).unwrap();
        assert_eq!(fallback.lines, downloaded().lines);
        assert_eq!(fallback.user_delay_ms, 700);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn downloaded() -> Lyrics {
        let mut lyric =
            with_translation(parse_lrc("[00:01.00]Original"), parse_lrc("[00:01.00]译文"));
        lyric.source = Some("download fixture".into());
        lyric
    }

    #[test]
    fn downloaded_lyrics_survive_restart_reimport_and_profile_change() {
        let dir = temp_dir("persistent-download");
        let audio = dir.join("music").join("song.wav");
        std::fs::create_dir_all(audio.parent().unwrap()).unwrap();
        std::fs::write(&audio, b"stable audio fixture").unwrap();
        let first_profile = dir.join("first-profile");
        let original_track = crate::models::Track {
            id: "legacy-row".into(),
            path: audio.to_string_lossy().into_owned(),
            title: "Song".into(),
            artist: "Artist".into(),
            ..Default::default()
        };
        let saved = save_for_record(&first_profile, &original_track, &downloaded()).unwrap();
        assert!(saved.portable_path.is_some());
        assert!(saved.warning.is_none());
        // No in-memory lyric is retained. Reopen the persisted files.
        let reread = load_for_record(&first_profile, &original_track).unwrap();
        assert_eq!(reread.lines, downloaded().lines);
        assert_eq!(reread.translations, downloaded().translations);
        assert_eq!(reread.title.as_deref(), Some("Song"));
        // The old database row and the portable file disappear: the content
        // identity still recovers both timelines after reimport/rename.
        std::fs::remove_file(cache_path(&first_profile, &original_track.id)).unwrap();
        std::fs::remove_file(portable_path(&audio)).unwrap();
        let renamed = dir.join("music").join("renamed.wav");
        std::fs::rename(&audio, &renamed).unwrap();
        let mut new_track = original_track.clone();
        new_track.id = "different-row".into();
        new_track.path = renamed.to_string_lossy().into_owned();
        assert_eq!(
            load_for_record(&first_profile, &new_track)
                .unwrap()
                .translations,
            downloaded().translations
        );
        save_for_record(&first_profile, &new_track, &downloaded()).unwrap();
        // A different empty profile uses the sidecar in the moved music folder.
        let moved = dir.join("moved");
        std::fs::rename(dir.join("music"), &moved).unwrap();
        new_track.path = moved.join("renamed.wav").to_string_lossy().into_owned();
        let reread = load_for_record(&dir.join("empty-profile"), &new_track).unwrap();
        assert_eq!(reread.lines, downloaded().lines);
        assert_eq!(reread.translations, downloaded().translations);
    }

    #[test]
    fn portable_backup_failure_keeps_download_and_existing_lrc() {
        let dir = temp_dir("portable-fallback");
        let audio = dir.join("song.wav");
        std::fs::write(&audio, b"audio fixture").unwrap();
        let external = audio.with_extension("lrc");
        std::fs::write(&external, "[00:01.00]Hand edited").unwrap();
        // A directory at the sidecar path consistently simulates an unwritable
        // sidecar on every OS, including Administrator/root test runs.
        std::fs::create_dir(portable_path(&audio)).unwrap();
        let track = crate::models::Track {
            id: "row".into(),
            path: audio.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let profile = dir.join("profile");
        let saved = save_for_record(&profile, &track, &downloaded()).unwrap();
        assert!(saved.warning.is_some());
        assert!(saved.portable_path.is_none());
        assert_eq!(
            load_for_record(&profile, &track).unwrap().translations,
            downloaded().translations
        );
        assert_eq!(
            std::fs::read_to_string(&external).unwrap(),
            "[00:01.00]Hand edited"
        );
        let newer = parse_lrc("[00:02.00]New version");
        save_for_record(&profile, &track, &newer).unwrap();
        assert_eq!(
            load_for_record(&profile, &track).unwrap().lines,
            newer.lines
        );
    }

    #[test]
    fn old_cached_downloads_load_and_invalid_cache_does_not_hide_local_lyrics() {
        let dir = temp_dir("legacy-lyric-cache");
        let audio = dir.join("song.wav");
        std::fs::write(&audio, b"audio fixture").unwrap();
        let track = crate::models::Track {
            id: "old-row".into(),
            path: audio.to_string_lossy().into_owned(),
            ..Default::default()
        };
        save_cached(&dir, &track.id, &downloaded()).unwrap();
        assert_eq!(load_for_record(&dir, &track).unwrap(), downloaded());
        std::fs::write(audio.with_extension("lrc"), "[00:01.00]Local lyric").unwrap();
        save_cached(&dir, &track.id, &Lyrics::default()).unwrap();
        assert_eq!(
            load_for_record(&dir, &track).unwrap().lines[0].text,
            "Local lyric"
        );
        std::fs::write(cache_path(&dir, &track.id), b"invalid json").unwrap();
        assert_eq!(
            load_for_record(&dir, &track).unwrap().lines[0].text,
            "Local lyric"
        );
    }

    #[test]
    fn bilingual_timelines_cache_and_export_round_trip() {
        let dir = temp_dir("bilingual-cache");
        let original = parse_lrc("[offset:100]\n[00:01.000]Hello\n[00:02.000]World");
        let translated = parse_lrc("[offset:-200]\n[00:00.700]你好\n[00:01.700]世界");
        let bilingual = with_translation(original, translated);
        assert_eq!(bilingual.lines[0].text, "Hello");
        assert_eq!(bilingual.translations[0].text, "你好");
        assert_eq!(bilingual.translations[0].time_ms, 1000);
        save_cached(&dir, "stable-id", &bilingual).unwrap();
        assert_eq!(load_cached(&dir, "stable-id").unwrap(), bilingual);
        assert!(!to_lrc(&bilingual).contains("你好"));
        assert!(!translation_lrc(&bilingual).contains("Hello"));
        assert_eq!(
            parse_lrc(&translation_lrc(&bilingual)).lines,
            bilingual.translations
        );
        // Saving a new version must replace the existing cache on Windows too.
        let changed = parse_lrc("[00:00.00]Updated");
        save_cached(&dir, "stable-id", &changed).unwrap();
        assert_eq!(load_cached(&dir, "stable-id").unwrap(), changed);
    }

    #[test]
    fn paired_lrc_lines_become_separate_translation_records() {
        let lyrics = split_bilingual(parse_lrc(
            "[00:01.00]Hello\n[00:01.00]你好\n[00:02.00]World\n[00:02.00]世界",
        ));
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.translations.len(), 2);
        assert_eq!(lyrics.lines[1].text, "World");
        assert_eq!(lyrics.translations[1].text, "世界");
        assert_eq!(split_bilingual(parse_lrc("plain\ntext")).lines.len(), 2);
    }

    /// 制作人员信息在前面、译文从第一句歌词开始的错位（YOASOBI《群青》式）。
    fn staff_rows_before_lyrics() -> Lyrics {
        let mut lyrics = parse_lrc(
            "[00:00.000]作词: 某某\n[00:00.322]作曲: 某某\n[00:00.644]编曲: 某某\n\
             [00:00.966]第一句\n[00:03.516]第二句\n[00:07.049]第三句",
        );
        lyrics.translations = parse_lrc("[00:00.966]第一句译文\n[00:03.516]第二句译文\n[00:07.049]第三句译文")
            .lines;
        lyrics
    }

    #[test]
    fn translation_pairs_follow_timestamps_not_row_index() {
        let lyrics = staff_rows_before_lyrics();
        let pairs = translation_pairs(&lyrics);
        // 前三行是制作人员信息，译文里没有对应行 → 留空（不是提前三行错位）
        assert_eq!(pairs[..3], [None, None, None]);
        assert_eq!(pairs[3], Some(0));
        assert_eq!(translation_for(&lyrics, &pairs, 3), "第一句译文");
        assert_eq!(translation_for(&lyrics, &pairs, 0), "");
    }

    #[test]
    fn translation_pairs_tolerate_drift_and_never_reuse_a_row() {
        // 译文比原文整体早 250ms（换源常见），仍应逐句对上
        let mut lyrics = parse_lrc("[00:01.000]甲\n[00:03.000]乙\n[00:05.000]丙");
        lyrics.translations =
            parse_lrc("[00:00.750]A\n[00:02.760]B\n[00:04.700]C\n[00:20.000]多余译文").lines;
        let pairs = translation_pairs(&lyrics);
        assert_eq!(pairs, [Some(0), Some(1), Some(2)]);
        // 一条译文只配一次：多余的那行没有被复用
        assert_eq!(pairs.iter().filter(|slot| **slot == Some(3)).count(), 0);
        assert_eq!(translation_for(&lyrics, &pairs, 2), "C");
    }

    #[test]
    fn translation_pairs_leave_gaps_where_translation_is_missing() {
        // 副歌没翻译、间奏少一行：缺失处留空，后面的句子不受影响
        let mut lyrics = parse_lrc("[00:01.000]甲\n[00:03.000]乙\n[00:05.000]丙\n[00:07.000]丁");
        lyrics.translations = parse_lrc("[00:00.980]A\n[00:07.020]D").lines;
        let pairs = translation_pairs(&lyrics);
        assert_eq!(pairs, [Some(0), None, None, Some(1)]);
        // 相邻句的译文不会被抢过来
        assert!(pair_tolerance(&lyrics.lines, 1) <= 1000);
    }

    #[test]
    fn translation_pairs_keep_plain_text_order_and_skip_duplicate_text() {
        let mut plain = parse_lrc("Hello\nWorld");
        plain.translations = parse_lrc("你好\n世界").lines;
        assert!(!plain.is_synced);
        let pairs = translation_pairs(&plain);
        assert_eq!(pairs, [Some(0), Some(1)]);
        assert_eq!(translation_for(&plain, &pairs, 1), "世界");
        // 双语 LRC 同一时间戳两行：译文与原文一字不差就不重复显示
        let mut same = parse_lrc("[00:01.000]Hello");
        same.translations = parse_lrc("[00:01.000]Hello").lines;
        assert_eq!(same.translations[0].time_ms, 1_000);
        assert_eq!(translation_for(&same, &translation_pairs(&same), 0), "");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("scratch_lyrics_{}_{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    // 罗马音：行内角色标记归入独立 romaji 轨，不污染原文、不挤占译文轨
    #[test]
    fn inline_role_romaji_lands_in_own_lane_without_polluting_original() {
        let lrc = "[00:01.00]漢字かな\n[00:01.00][role:romaji]kanji kana\n[00:02.00]ありがとう\n[00:02.00][romaji]arigatou\n";
        let parsed = parse_lrc(lrc);
        assert_eq!(parsed.lines.len(), 2, "原文行不应被角色标记行污染");
        assert_eq!(parsed.lines[0].text, "漢字かな");
        assert_eq!(parsed.lines[1].text, "ありがとう");
        assert_eq!(parsed.romaji.len(), 2);
        assert_eq!(parsed.romaji[0].text, "kanji kana");
        assert_eq!(parsed.romaji[1].text, "arigatou");
        assert!(parsed.translations.is_empty(), "罗马音不应挤占译文轨");
    }

    // 同一时间戳译文与罗马音并存，互不覆盖
    #[test]
    fn translation_and_romaji_coexist_at_same_timestamp() {
        let lrc = "[00:01.00]漢字\n[00:01.00][role:translation]汉字\n[00:01.00][role:romaji]kanji\n";
        let parsed = parse_lrc(lrc);
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.translations.len(), 1);
        assert_eq!(parsed.translations[0].text, "汉字");
        assert_eq!(parsed.romaji.len(), 1);
        assert_eq!(parsed.romaji[0].text, "kanji");
        let tp = translation_pairs(&parsed);
        let rp = romaji_pairs(&parsed);
        assert_eq!(translation_for(&parsed, &tp, 0), "汉字");
        assert_eq!(romaji_for(&parsed, &rp, 0), "kanji");
    }

    // 罗马音旁车填进独立 romaji 轨
    #[test]
    fn romaji_sidecar_fills_romaji_lane() {
        let dir = temp_dir("romaji-sidecar");
        let audio = dir.join("song.wav");
        std::fs::write(audio.with_extension("lrc"), "[00:01.00]日本語\n").unwrap();
        std::fs::write(audio.with_file_name("song.romaji.lrc"), "[00:01.00]nihongo\n").unwrap();
        let loaded = load_for_track(&audio, None).unwrap();
        assert_eq!(loaded.lines[0].text, "日本語");
        assert_eq!(loaded.romaji.len(), 1);
        assert_eq!(loaded.romaji[0].text, "nihongo");
        assert!(loaded.translations.is_empty());
    }

    // 译文旁车与罗马音旁车并存，两条轨都填上
    #[test]
    fn translation_and_romaji_sidecars_both_fill_own_lanes() {
        let dir = temp_dir("romaji-priority");
        let audio = dir.join("song.wav");
        std::fs::write(audio.with_extension("lrc"), "[00:01.00]日本語\n").unwrap();
        std::fs::write(audio.with_file_name("song.romaji.lrc"), "[00:01.00]nihongo\n").unwrap();
        std::fs::write(audio.with_file_name("song.translated.lrc"), "[00:01.00]中文\n").unwrap();
        let loaded = load_for_track(&audio, None).unwrap();
        assert_eq!(loaded.translations.len(), 1);
        assert_eq!(loaded.translations[0].text, "中文");
        assert_eq!(loaded.romaji.len(), 1);
        assert_eq!(loaded.romaji[0].text, "nihongo");
    }

    // 1. 基本单时间戳解析 + 乱序排序 + 高亮行
    #[test]
    fn basic_parse_and_sort() {
        let lrc = "[00:03.00]第三行\r\n[00:01.00]第一行\n[00:02.00]第二行";
        let lyrics = parse_lrc(lrc);
        assert!(lyrics.is_synced);
        assert_eq!(lyrics.offset_ms, 0);
        assert_eq!(
            lyrics.lines,
            vec![
                LyricLine {
                    time_ms: 1_000,
                    text: "第一行".to_string()
                },
                LyricLine {
                    time_ms: 2_000,
                    text: "第二行".to_string()
                },
                LyricLine {
                    time_ms: 3_000,
                    text: "第三行".to_string()
                },
            ]
        );
        // 早于第一行 → None
        assert_eq!(active_line_index(&lyrics, 0), None);
        assert_eq!(active_line_index(&lyrics, 999), None);
        assert_eq!(active_line_index(&lyrics, 1_000), Some(0));
        assert_eq!(active_line_index(&lyrics, 2_500), Some(1));
        assert_eq!(active_line_index(&lyrics, 999_999), Some(2));
    }

    // 2. 一行多时间戳展开（含行内混合元数据）
    #[test]
    fn multiple_timestamps_expand() {
        let lyrics = parse_lrc("[00:12.00][01:30.50]副歌");
        assert_eq!(
            lyrics.lines,
            vec![
                LyricLine {
                    time_ms: 12_000,
                    text: "副歌".to_string()
                },
                LyricLine {
                    time_ms: 90_500,
                    text: "副歌".to_string()
                },
            ]
        );
        let l2 = parse_lrc("[ti:歌名][00:01.00][00:02.00]文本");
        assert_eq!(l2.title.as_deref(), Some("歌名"));
        assert_eq!(l2.lines.len(), 2);
        assert!(l2.lines.iter().all(|l| l.text == "文本"));
    }

    // 3. offset 正/负值对 active_line_index 的影响
    #[test]
    fn offset_affects_active_line() {
        let mut lyrics = parse_lrc("[00:10.00]A\n[00:20.00]B");
        assert_eq!(active_line_index(&lyrics, 15_000), Some(0));
        // offset +5000：effective = 15s + 5s = 20s → B
        lyrics.offset_ms = 5_000;
        assert_eq!(active_line_index(&lyrics, 15_000), Some(1));
        // offset -5000：effective = 15s - 5s = 10s → A
        lyrics.offset_ms = -5_000;
        assert_eq!(active_line_index(&lyrics, 15_000), Some(0));
        // 9s - 5s = 4s，早于第一行 → None
        assert_eq!(active_line_index(&lyrics, 9_000), None);
        // 从标签解析 offset
        let neg = parse_lrc("[offset:-500][00:10.00]A");
        assert_eq!(neg.offset_ms, -500);
        assert_eq!(active_line_index(&neg, 10_400), None);
        assert_eq!(active_line_index(&neg, 10_500), Some(0));
        let pos = parse_lrc("[offset:+250][00:10.00]A");
        assert_eq!(pos.offset_ms, 250);
        assert_eq!(active_line_index(&pos, 9_800), Some(0));
    }

    // 4. 元数据标签 ti/ar/al/by/offset
    #[test]
    fn metadata_tags() {
        let lrc =
            "[ti:歌曲名]\n[ar:艺术家]\n[al:专辑名]\n[by:制作人]\n[offset:+500]\n[00:01.00]歌词";
        let lyrics = parse_lrc(lrc);
        assert_eq!(lyrics.title.as_deref(), Some("歌曲名"));
        assert_eq!(lyrics.artist.as_deref(), Some("艺术家"));
        assert_eq!(lyrics.album.as_deref(), Some("专辑名"));
        assert_eq!(lyrics.by.as_deref(), Some("制作人"));
        assert_eq!(lyrics.offset_ms, 500);
        assert_eq!(lyrics.lines.len(), 1);
        // 键大小写不敏感
        let upper = parse_lrc("[TI:X][AR:Y][OFFSET:-100]");
        assert_eq!(upper.title.as_deref(), Some("X"));
        assert_eq!(upper.artist.as_deref(), Some("Y"));
        assert_eq!(upper.offset_ms, -100);
        // offset 值非法时忽略
        let bad = parse_lrc("[offset:abc][00:01.00]x");
        assert_eq!(bad.offset_ms, 0);
        assert_eq!(bad.lines.len(), 1);
    }

    // 5. [mm:ss:xx] 冒号格式与 [mm:ss] 简写
    #[test]
    fn colon_and_short_timestamp() {
        let lyrics = parse_lrc("[01:02:50]x\n[02:03]y");
        assert_eq!(lyrics.lines[0].time_ms, 62_500); // 1min + 2s + 50cs
        assert_eq!(lyrics.lines[1].time_ms, 123_000); // 2min + 3s
                                                      // 小数位任意长度 + 分钟超过 99
        let l2 = parse_lrc("[00:00.5]a\n[00:00.05]b\n[00:01.234]c\n[100:00.00]d");
        assert_eq!(
            l2.lines.iter().map(|l| l.time_ms).collect::<Vec<_>>(),
            vec![50, 500, 1_234, 6_000_000]
        );
    }

    // 6. 纯文本无时间戳 → is_synced = false
    #[test]
    fn plain_text_unsynced() {
        let lyrics = parse_lrc("第一行\n第二行\n\n   \n第三行");
        assert!(!lyrics.is_synced);
        assert_eq!(
            lyrics.lines,
            vec![
                LyricLine {
                    time_ms: 0,
                    text: "第一行".to_string()
                },
                LyricLine {
                    time_ms: 0,
                    text: "第二行".to_string()
                },
                LyricLine {
                    time_ms: 0,
                    text: "第三行".to_string()
                },
            ]
        );
        assert_eq!(active_line_index(&lyrics, 5_000), None);
        // 默认值
        let d = Lyrics::default();
        assert!(d.lines.is_empty() && d.offset_ms == 0 && !d.is_synced);
        assert!(d.title.is_none() && d.artist.is_none());
    }

    // 7. 空行/空白行/坏行不 panic
    #[test]
    fn bad_lines_do_not_panic() {
        let lrc = concat!(
            "[abc]def\n",
            "[-5:00]neg\n",
            "[99:99:99]huge\n",
            "[99999999999999999999:99]ovf\n",
            "[1:2:3:4]junk\n",
            "[00:01.00]good\n",
            "[00:0x.00]bad\n",
            "[ti:no_close_bracket\n",
            "[00:12.00]\n", // 空文本行保留
            "   \n",
            "\t\n",
        );
        let lyrics = parse_lrc(lrc);
        let texts: Vec<&str> = lyrics.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(lyrics.lines.len(), 3, "texts = {texts:?}");
        assert_eq!(
            lyrics.lines[0],
            LyricLine {
                time_ms: 1_000,
                text: "good".to_string()
            }
        );
        assert_eq!(
            lyrics.lines[1],
            LyricLine {
                time_ms: 12_000,
                text: String::new()
            }
        );
        assert_eq!(
            lyrics.lines[2],
            LyricLine {
                time_ms: 6_039_990,
                text: "huge".to_string()
            }
        );
        for bad in ["def", "neg", "ovf", "junk", "bad"] {
            assert!(!texts.contains(&bad), "坏行 {bad} 不应保留");
        }
        // BOM + CRLF
        let l2 = parse_lrc("\u{feff}[ti:T]\r\n[00:01.00]a\r\n[00:02.00]b\r\n");
        assert_eq!(l2.title.as_deref(), Some("T"));
        assert_eq!(l2.lines.len(), 2);
        assert_eq!(l2.lines[0].text, "a");
        assert_eq!(l2.lines[1].text, "b");
    }

    // 8. save_external + load_for_track round-trip（temp_dir）
    #[test]
    fn save_external_and_load_round_trip() {
        let dir = temp_dir("save_load");
        let audio = dir.join("song.mp3");
        std::fs::write(&audio, b"fake-audio").unwrap();
        let lyrics = parse_lrc("[ti:T]\n[ar:A]\n[00:01.00]一\n[00:02.00]二");
        let path = save_external(&audio, &lyrics).unwrap();
        assert_eq!(path, dir.join("song.lrc"));
        assert!(path.exists());
        // 外挂加载应与原解析结果一致
        let loaded = load_for_track(&audio, None).unwrap();
        assert_eq!(loaded, lyrics);
        // 内嵌优先（含时间戳）
        let embedded = load_for_track(&audio, Some("[00:05.00]内嵌")).unwrap();
        assert_eq!(embedded.lines[0].text, "内嵌");
        assert_eq!(embedded.lines.len(), 1);
        // 内嵌无时间戳 → 回退外挂
        let fallback = load_for_track(&audio, Some("纯文本内嵌")).unwrap();
        assert_eq!(fallback, lyrics);
        // 内嵌空串同样回退
        let empty_embedded = load_for_track(&audio, Some("")).unwrap();
        assert_eq!(empty_embedded, lyrics);
        // 都没有 → None
        assert!(load_for_track(&dir.join("missing.mp3"), None).is_none());
        assert!(load_for_track(&dir.join("missing.mp3"), Some("纯文本")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 9. find_external：同目录大小写变体（.LRC）与 lyrics 子目录
    #[test]
    fn find_external_variants() {
        // 同目录、扩展名大小写变体
        let dir = temp_dir("find_same");
        let audio = dir.join("MySong.FLAC");
        std::fs::write(&audio, b"x").unwrap();
        std::fs::write(dir.join("mysong.LRC"), "[00:01.00]x").unwrap();
        let found = find_external(&audio).unwrap();
        assert_eq!(
            found.file_name().unwrap().to_str().unwrap().to_lowercase(),
            "mysong.lrc"
        );
        // lyrics 子目录
        let dir2 = temp_dir("find_sub");
        let audio2 = dir2.join("track.mp3");
        std::fs::write(&audio2, b"x").unwrap();
        std::fs::create_dir_all(dir2.join("lyrics")).unwrap();
        std::fs::write(dir2.join("lyrics").join("TRACK.lrc"), "[00:01.00]y").unwrap();
        assert_eq!(
            find_external(&audio2).unwrap(),
            dir2.join("lyrics").join("TRACK.lrc")
        );
        // 无任何歌词 → None
        let dir3 = temp_dir("find_none");
        let audio3 = dir3.join("none.mp3");
        std::fs::write(&audio3, b"x").unwrap();
        assert!(find_external(&audio3).is_none());
        // 无文件主名 → None
        assert!(find_external(Path::new("/")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
        let _ = std::fs::remove_dir_all(&dir3);
    }

    // 10. to_lrc 序列化后再 parse_lrc 得到等价结果
    #[test]
    fn to_lrc_round_trip() {
        let lyrics = parse_lrc(
            "[ti:标题][ar:歌手][al:专辑][by:我][offset:+250]\n[00:00.00]\n[00:12.34]a\n[01:30.50][00:12.34]b\n",
        );
        assert_eq!(parse_lrc(&to_lrc(&lyrics)), lyrics);
        // 纯文本往返
        let plain = parse_lrc("line1\nline2");
        assert!(!plain.is_synced);
        assert_eq!(parse_lrc(&to_lrc(&plain)), plain);
        // 毫秒级精度往返（非整厘秒）
        let precise = Lyrics {
            is_synced: true,
            lines: vec![
                LyricLine {
                    time_ms: 1_234,
                    text: "x".to_string(),
                },
                LyricLine {
                    time_ms: 6_000_000,
                    text: "y".to_string(),
                },
            ],
            ..Lyrics::default()
        };
        assert_eq!(parse_lrc(&to_lrc(&precise)), precise);
        // offset 为负的往返
        let neg = parse_lrc("[offset:-750][00:01.00]a");
        assert_eq!(parse_lrc(&to_lrc(&neg)), neg);
    }
}
