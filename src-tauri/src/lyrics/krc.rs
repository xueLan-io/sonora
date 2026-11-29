//! KRC（酷狗逐字歌词）解密与解析。
//!
//! 文件结构：`krc1` 魔数 + XOR 循环密钥 + zlib 压缩的 UTF-8 文本。
//! 行格式：`[起始ms,时长ms]<相对ms,时长,0>字...`，词偏移相对行首。
//! 旧版含 `content=`/`translation=` 行；新版无，翻译在 `[language:<base64
//! JSON>]` 标签内（真实样本中该标签尚为空，解析尽力而为、失败即放弃）。
//!
//! 密钥：2024 起为 16 字节新版（旧版前 12 字节 + GBK「我」+ "ni"），
//! 旧 20 字节密钥仅作兼容回退。
//!
//! 与 YRC 校验的差异：真实 KRC 中约 28% 的词为零时长（标点/占位）、少量
//! 重叠与越界，全部判死会毁掉大量行的逐字时轴。因此解析保持忠实，仅在
//! 产出前做一次清洗以符合前端契约（时长 > 0、无重叠、拼接等于行文本）：
//! 零时长词并入相邻词、重叠词起点钳到前词结束。

use super::word::{LyricWord, WordLine};
use super::{LyricLine, Lyrics};

const MAGIC: &[u8; 4] = b"krc1";
/// 2024 起新版 16 字节密钥。
const KEY_V2: &[u8; 16] = b"@Gaw^2tGQ61-\xce\xd2ni";
/// 旧版 20 字节密钥，仅作兼容回退。
const KEY_V1: &[u8; 20] = b"@Gaw^2tGQ61-\\^-QV51T";

/// 解密并解析 KRC 文件字节；格式不符或解压失败返回 `None`。
pub fn parse_krc_bytes(data: &[u8]) -> Option<Lyrics> {
    if data.len() <= MAGIC.len() || &data[..MAGIC.len()] != MAGIC {
        return None;
    }
    let body = &data[MAGIC.len()..];
    let raw = inflate_xor(body, KEY_V2).or_else(|| inflate_xor(body, KEY_V1))?;
    parse_krc_text(&String::from_utf8_lossy(&raw))
}

fn inflate_xor(body: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    let dec: Vec<u8> = body
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ key[i % key.len()])
        .collect();
    miniz_oxide::inflate::decompress_to_vec_zlib(&dec).ok()
}

/// 解析解密后的 KRC 文本；没有有效歌词行时返回 `None`。
pub(crate) fn parse_krc_text(text: &str) -> Option<Lyrics> {
    let mut lyrics = Lyrics::default();
    // 旧版 translation= 无独立时间戳，配对最近一条 timed 行
    let mut last_line_ms: Option<u64> = None;

    for raw in text.strip_prefix('\u{feff}').unwrap_or(text).lines().take(20_000) {
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with("content=") {
            continue;
        }
        if let Some(value) = raw.strip_prefix("translation=") {
            let value = value.trim();
            if !value.is_empty() {
                if let Some(time_ms) = last_line_ms {
                    lyrics
                        .translations
                        .push(LyricLine { time_ms, text: value.to_string() });
                }
            }
            continue;
        }
        let Some((header, rest)) = raw.strip_prefix('[').and_then(|s| s.split_once(']')) else {
            continue;
        };
        if let Some((line, word_line)) = parse_timed_line(header, rest) {
            last_line_ms = Some(line.time_ms);
            lyrics.lines.push(line);
            if let Some(word_line) = word_line {
                lyrics.word_lines.push(word_line);
            }
            continue;
        }
        let Some((key, value)) = header.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "ti" => lyrics.title = non_empty(value),
            "ar" => lyrics.artist = non_empty(value),
            "al" => lyrics.album = non_empty(value),
            "by" => lyrics.by = non_empty(value),
            "offset" => {
                if let Ok(offset) = value.parse::<i64>() {
                    lyrics.offset_ms = offset;
                }
            }
            "language" => lyrics.translations.extend(language_translations(value)),
            _ => {}
        }
    }

    lyrics.lines.sort_by_key(|line| line.time_ms);
    lyrics.word_lines.sort_by_key(|line| line.time_ms);
    lyrics.source = Some("krc".into());
    lyrics.is_synced = !lyrics.lines.is_empty();
    lyrics.is_synced.then_some(lyrics)
}

fn non_empty(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

/// 解析 `[start,dur]<off,dur,0>文本...` 行；非 timed 行返回 `None`。
/// 词标签中途损坏时整行降级为纯文本（保留行，不带逐字时轴）。
fn parse_timed_line(header: &str, rest: &str) -> Option<(LyricLine, Option<WordLine>)> {
    let (start, duration) = header.split_once(',')?;
    let (Ok(start), Ok(duration)) = (
        start.trim().parse::<u64>(),
        duration.trim().parse::<u64>(),
    ) else {
        return None;
    };
    if duration == 0 {
        return None;
    }

    let mut words: Vec<LyricWord> = Vec::new();
    let mut line_text = String::new();
    let mut rest = rest;
    while let Some((stamp, tail)) = rest.strip_prefix('<').and_then(|s| s.split_once('>')) {
        rest = tail;
        let mut fields = stamp.split(',');
        let parsed = (
            fields.next().and_then(|f| f.trim().parse::<u64>().ok()),
            fields.next().and_then(|f| f.trim().parse::<u64>().ok()),
        );
        let (Some(off), Some(dur)) = parsed else {
            break; // 词标签损坏：残余文本并入行文本，丢弃词轴
        };
        let end = rest.find('<').unwrap_or(rest.len());
        let word_text = &rest[..end];
        rest = &rest[end..];
        line_text.push_str(word_text);
        words.push(LyricWord {
            text: word_text.to_string(),
            time_ms: start.saturating_add(off),
            duration_ms: dur,
        });
    }
    if !rest.is_empty() {
        line_text.push_str(rest);
        words.clear();
    }
    if line_text.is_empty() {
        return None;
    }
    let word_line = sanitize_words(words).map(|words| WordLine { time_ms: start, words });
    Some((LyricLine { time_ms: start, text: line_text }, word_line))
}

/// 清洗词轴以符合前端契约（时长 > 0、无重叠、拼接等于行文本）：
/// 零时长词的文本并入前词（行首则并入后词），重叠词起点钳到前词结束，
/// 空文本词剔除。
fn sanitize_words(words: Vec<LyricWord>) -> Option<Vec<LyricWord>> {
    let mut cleaned: Vec<LyricWord> = Vec::with_capacity(words.len());
    let mut pending = String::new();
    for word in words {
        if word.duration_ms == 0 {
            match cleaned.last_mut() {
                Some(prev) => prev.text.push_str(&word.text),
                None => pending.push_str(&word.text),
            }
            continue;
        }
        if word.text.is_empty() {
            continue;
        }
        let mut word = word;
        if !pending.is_empty() {
            word.text.insert_str(0, &pending);
            pending.clear();
        }
        if let Some(prev) = cleaned.last_mut() {
            let prev_end = prev.time_ms.saturating_add(prev.duration_ms);
            if word.time_ms < prev_end {
                word.time_ms = prev_end;
            }
        }
        cleaned.push(word);
    }
    if !pending.is_empty() {
        if let Some(prev) = cleaned.last_mut() {
            prev.text.push_str(&pending);
        }
    }
    (!cleaned.is_empty() && cleaned.iter().all(|w| w.duration_ms > 0)).then_some(cleaned)
}

/// `[language:<base64 JSON>]` 翻译标签，尽力而为：取每个条目的
/// `translate` 字段，按 `[start,dur]文本` 行展开，词标签与 `type:N`
/// 标记剔除。真实样本中该标签尚为空；结构不符时静默放弃。
fn language_translations(value: &str) -> Vec<LyricLine> {
    use base64::Engine as _;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(value.trim()) else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let Some(entries) = json.get("content").and_then(|c| c.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries {
        let Some(text) = entry.get("translate").and_then(|t| t.as_str()) else {
            continue;
        };
        for raw in text.lines() {
            let Some((header, rest)) = raw
                .trim()
                .strip_prefix('[')
                .and_then(|s| s.split_once(']'))
            else {
                continue;
            };
            let Some((start, _)) = header.split_once(',') else {
                continue;
            };
            let Ok(start) = start.trim().parse::<u64>() else {
                continue;
            };
            let mut text = rest;
            while let Some((_, tail)) = text.strip_prefix('<').and_then(|s| s.split_once('>')) {
                text = tail;
            }
            let text = strip_type_marker(text.trim());
            if !text.is_empty() {
                out.push(LyricLine { time_ms: start, text: text.to_string() });
            }
        }
    }
    out
}

/// 语言标签行内文的 `type:N` 标记（紧贴文本，如 `type:1译文`）。
fn strip_type_marker(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("type:") else {
        return text;
    };
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    rest[digits..].trim_start()
}

/// 测试用：把 KRC 文本按指定密钥封装为加密文件字节。
#[cfg(test)]
pub(crate) fn build_krc_fixture(text: &str, key: &[u8]) -> Vec<u8> {
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 6);
    let mut out = MAGIC.to_vec();
    out.extend(compressed.iter().enumerate().map(|(i, b)| b ^ key[i % key.len()]));
    out
}

/// 测试用：新版密钥别名，供其他模块的测试构造 KRC 夹具。
#[cfg(test)]
pub(crate) const KEY_V2_TEST: &[u8; 16] = KEY_V2;

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "[ti:敢当]\n[ar:瞳乐团]\n[offset:0]\n[0,3018]<0,780,0>敢<780,192,0>当\n\
                          [3018,561]<0,120,0>词：<120,169,0>刘\ntranslation=歌词：Liu\n";

    #[test]
    fn v2_key_roundtrip() {
        let lyrics = parse_krc_bytes(&build_krc_fixture(SAMPLE, KEY_V2)).expect("应解析成功");
        assert!(lyrics.is_synced);
        assert_eq!(lyrics.source.as_deref(), Some("krc"));
        assert_eq!(lyrics.title.as_deref(), Some("敢当"));
        assert_eq!(lyrics.artist.as_deref(), Some("瞳乐团"));
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text, "敢当");
        let words = &lyrics.word_lines[0].words;
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].text, "敢");
        assert_eq!(words[0].time_ms, 0);
        assert_eq!(words[0].duration_ms, 780);
        assert_eq!(words[1].time_ms, 780);
        assert_eq!(lyrics.translations.len(), 1);
        assert_eq!(lyrics.translations[0].time_ms, 3018);
        assert_eq!(lyrics.translations[0].text, "歌词：Liu");
    }

    #[test]
    fn v1_key_fallback() {
        let lyrics = parse_krc_bytes(&build_krc_fixture(SAMPLE, KEY_V1)).expect("旧密钥应兼容");
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.word_lines.len(), 2);
    }

    #[test]
    fn zero_duration_words_merge_into_neighbor() {
        let text = "[1000,2000]<0,300,0>你<300,0,0>，<300,400,0>好\n\
                    [5000,1000]<0,0,0>引<0,500,0>子\n";
        let lyrics = parse_krc_text(text).expect("应解析成功");
        let first = &lyrics.word_lines[0].words;
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].text, "你，");
        assert_eq!(first[0].duration_ms, 300);
        assert_eq!(first[1].text, "好");
        assert_eq!(first[1].time_ms, 1300);
        // 行首零时长词并入后词，且行文本拼接保持一致
        let second = &lyrics.word_lines[1].words;
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].text, "引子");
        assert_eq!(second[0].duration_ms, 500);
        assert_eq!(lyrics.lines[0].text, "你，好");
        assert_eq!(lyrics.lines[1].text, "引子");
    }

    #[test]
    fn overlapping_word_starts_clamp_to_previous_end() {
        let text = "[1000,2000]<0,500,0>你<300,500,0>好\n";
        let lyrics = parse_krc_text(text).expect("应解析成功");
        let words = &lyrics.word_lines[0].words;
        assert_eq!(words[0].time_ms, 1000);
        assert_eq!(words[1].time_ms, 1500);
        assert_eq!(words[1].duration_ms, 500);
    }

    #[test]
    fn broken_word_tags_degrade_to_plain_line() {
        let text = "[1000,2000]<0,300,0>你<x,300,0>好\n";
        let lyrics = parse_krc_text(text).expect("应解析成功");
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "你好");
        assert!(lyrics.word_lines.is_empty());
    }

    #[test]
    fn language_tag_translations_best_effort() {
        let payload = r#"{"content":[{"language":"中文","lyric":"","translate":"[1000,2000]<0,0,0>type:1译文行"}],"version":1}"#;
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
        let text = format!("[language:{encoded}]\n[1000,2000]<0,1000,0>正文\n");
        let lyrics = parse_krc_text(&text).expect("应解析成功");
        assert_eq!(lyrics.translations.len(), 1);
        assert_eq!(lyrics.translations[0].time_ms, 1000);
        assert_eq!(lyrics.translations[0].text, "译文行");
    }

    #[test]
    fn malformed_language_tag_is_ignored() {
        let text = "[language:!!!not-base64!!!]\n[1000,2000]<0,1000,0>正文\n";
        let lyrics = parse_krc_text(text).expect("应解析成功");
        assert!(lyrics.translations.is_empty());
        assert_eq!(lyrics.lines.len(), 1);
    }

    #[test]
    fn bom_and_metadata_are_handled() {
        let text = "\u{feff}[id:$03B6B402]\n[offset:-500]\n[total:0]\n[3000,500]<0,500,0>嘿\n";
        let lyrics = parse_krc_text(text).expect("应解析成功");
        assert_eq!(lyrics.offset_ms, -500);
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].time_ms, 3000);
    }

    #[test]
    fn garbage_bytes_return_none() {
        assert!(parse_krc_bytes(b"").is_none());
        assert!(parse_krc_bytes(b"krc1").is_none());
        assert!(parse_krc_bytes(b"lrc1\x00\x01\x02").is_none());
        assert!(parse_krc_bytes(b"krc1\x00\x01\x02\x03").is_none());
        // 乱码魔数 + 不可解压的正文
        assert!(parse_krc_bytes(b"krc1\xff\xff\xff\xff\xff\xff\xff\xff").is_none());
    }

    #[test]
    fn metadata_only_returns_none() {
        assert!(parse_krc_text("[ti:标题]\n[ar:歌手]\n").is_none());
    }

    /// 真实样本回归：本机酷狗客户端下载的 KRC（需存在；可用
    /// `SONORA_KRC_SAMPLE` 指定其他样本）。真实歌词不入仓库。
    #[test]
    #[ignore = "需要本机真实 KRC 样本"]
    fn real_sample_decodes() {
        let path = std::env::var("SONORA_KRC_SAMPLE")
            .unwrap_or_else(|_| r"D:\备份\音乐\瞳乐团\瞳乐团 - 敢当.krc".into());
        let data = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("样本不可读：{path}（{e}）"));
        let lyrics = parse_krc_bytes(&data).expect("解析失败");
        assert!(lyrics.is_synced);
        assert_eq!(lyrics.source.as_deref(), Some("krc"));
        assert_eq!(lyrics.artist.as_deref(), Some("瞳乐团"));
        assert_eq!(lyrics.title.as_deref(), Some("敢当"));
        assert_eq!(lyrics.lines.len(), 28);
        assert!(lyrics.translations.is_empty());
        let first = &lyrics.word_lines[0].words;
        assert_eq!(first[0].text, "敢");
        assert_eq!(first[0].time_ms, 0);
        assert_eq!(first[0].duration_ms, 780);
        assert_eq!(first[1].text, "当 ");
        // 前端契约：词时长非零且互不重叠
        for line in &lyrics.word_lines {
            let mut prev_end = 0;
            for word in &line.words {
                assert!(word.duration_ms > 0);
                assert!(word.time_ms >= prev_end);
                prev_end = word.time_ms + word.duration_ms;
            }
        }
    }
}
