//! Already-decrypted QRC XML or text; no proprietary decryption or retrieval.
use super::{
    word::{LyricWord, WordLine},
    LyricLine, Lyrics,
};

pub fn parse(text: &str) -> Result<Lyrics, String> {
    let mut source = Vec::new();
    if text
        .trim_start_matches(['\u{feff}', ' ', '\n', '\r', '\t'])
        .starts_with('<')
    {
        let root = super::xml::parse(text)?;
        let mut nodes = Vec::new();
        root.visit("Lyric_1", &mut nodes);
        root.visit("Lyric_2", &mut nodes);
        for node in nodes {
            if let Some(value) = node.attr("LyricContent") {
                source.push(value.to_string());
            }
        }
        if source.is_empty() {
            let mut nodes = Vec::new();
            root.visit("LyricInfo", &mut nodes);
            for node in nodes {
                let value = node.content();
                if !value.trim().is_empty() {
                    source.push(value);
                }
            }
        }
    } else {
        source.push(text.to_string());
    }
    let mut result = Lyrics::default();
    for (index, text) in source.iter().enumerate() {
        let parsed = parse_text(text);
        if index == 0 {
            result = parsed;
        } else {
            result.translations.extend(parsed.lines);
        }
    }
    if result.lines.is_empty() || !result.is_synced {
        return Err("未找到解密后的 QRC 歌词文本；不支持专有加密 QRC".into());
    }
    result.source = Some("QRC（解密文本）".into());
    Ok(result)
}

fn parse_text(text: &str) -> Lyrics {
    let mut lyrics = Lyrics::default();
    for raw in text.lines().take(20_000) {
        let Some((header, mut rest)) = raw.trim().strip_prefix('[').and_then(|s| s.split_once(']'))
        else {
            continue;
        };
        let Some((start, duration)) = header.split_once(',') else {
            continue;
        };
        let (Ok(start), Ok(duration)) = (start.parse::<u64>(), duration.parse::<u64>()) else {
            continue;
        };
        let mut words = Vec::new();
        let mut line = String::new();
        let mut valid = true;
        while !rest.is_empty() {
            let Some(open) = rest.find('(') else {
                line.push_str(rest);
                break;
            };
            let word = &rest[..open];
            let Some(close) = rest[open + 1..].find(')') else {
                line.push_str(rest);
                valid = false;
                break;
            };
            let close = open + 1 + close;
            let stamp = &rest[open + 1..close];
            let values = stamp
                .split(',')
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>();
            let Ok(values) = values else {
                line.push_str(&rest[..close + 1]);
                rest = &rest[close + 1..];
                valid = false;
                continue;
            };
            if values.len() < 2 {
                line.push_str(&rest[..close + 1]);
                rest = &rest[close + 1..];
                valid = false;
                continue;
            }
            line.push_str(word);
            let time_ms = values[0];
            let duration_ms = values[1];
            if word.is_empty()
                || duration_ms == 0
                || time_ms < start
                || time_ms.saturating_add(duration_ms)
                    > start.saturating_add(duration).saturating_add(5)
                || words.last().is_some_and(|previous: &LyricWord| {
                    time_ms < previous.time_ms.saturating_add(previous.duration_ms)
                })
            {
                valid = false;
            }
            words.push(LyricWord {
                text: word.into(),
                time_ms,
                duration_ms,
            });
            rest = &rest[close + 1..];
        }
        if !line.is_empty() {
            lyrics.lines.push(LyricLine {
                time_ms: start,
                text: line.clone(),
            });
            if valid
                && !words.is_empty()
                && words.iter().map(|w| w.text.as_str()).collect::<String>() == line
            {
                lyrics.word_lines.push(WordLine {
                    time_ms: start,
                    words,
                });
            }
        }
    }
    if lyrics.lines.is_empty() {
        return super::split_bilingual(super::parse_lrc(text));
    }
    lyrics.lines.sort_by_key(|l| l.time_ms);
    lyrics.word_lines.sort_by_key(|l| l.time_ms);
    lyrics.is_synced = true;
    lyrics
}
