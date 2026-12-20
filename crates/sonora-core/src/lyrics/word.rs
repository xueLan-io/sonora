//! Native YRC timestamps. The shared representation also accepts future QRC/TTML imports.
use super::{LyricLine, Lyrics};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LyricWord {
    pub text: String,
    pub time_ms: u64,
    pub duration_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WordLine {
    pub time_ms: u64,
    pub words: Vec<LyricWord>,
}

pub fn parse_yrc(text: &str) -> Lyrics {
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
        if duration == 0 {
            continue;
        }
        let mut words = Vec::new();
        let mut line_text = String::new();
        let mut valid = true;
        while !rest.is_empty() {
            let Some((stamp, tail)) = rest.strip_prefix('(').and_then(|s| s.split_once(')')) else {
                valid = false;
                break;
            };
            let mut stamp = stamp.split(',');
            let (Some(Ok(time_ms)), Some(Ok(duration_ms))) = (
                stamp.next().map(str::parse::<u64>),
                stamp.next().map(str::parse::<u64>),
            ) else {
                valid = false;
                break;
            };
            let end = tail.find('(').unwrap_or(tail.len());
            let word = &tail[..end];
            line_text.push_str(word);
            if duration_ms == 0
                || time_ms < start
                || time_ms.saturating_add(duration_ms)
                    > start.saturating_add(duration).saturating_add(5)
                || words.last().is_some_and(|prev: &LyricWord| {
                    time_ms < prev.time_ms.saturating_add(prev.duration_ms)
                })
            {
                valid = false;
            }
            words.push(LyricWord {
                text: word.into(),
                time_ms,
                duration_ms,
            });
            rest = &tail[end..];
        }
        if !line_text.is_empty() && rest.is_empty() {
            lyrics.lines.push(LyricLine {
                time_ms: start,
                text: line_text,
            });
            if valid {
                lyrics.word_lines.push(WordLine {
                    time_ms: start,
                    words,
                });
            }
        }
    }
    lyrics.lines.sort_by_key(|line| line.time_ms);
    lyrics.word_lines.sort_by_key(|line| line.time_ms);
    lyrics.is_synced = !lyrics.lines.is_empty();
    lyrics
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yrc_preserves_native_word_time_and_unicode() {
        let lyrics =
            parse_yrc("[1000,1600](1000,600,0)你(1600,1000,0)好！\n[0,1000](0,1000,0)Intro");
        assert_eq!(lyrics.lines[1].text, "你好！");
        assert_eq!(lyrics.word_lines[1].words[1].time_ms, 1600);
        assert_eq!(lyrics.word_lines[1].words[1].duration_ms, 1000);
        assert_eq!(lyrics.lines[0].text, "Intro");
    }

    #[test]
    fn malformed_word_times_keep_line_fallback_without_panics() {
        let lyrics =
            parse_yrc("[1000,1000](1000,0,0)零(500,200,0)乱\n[bad](bad)坏\n[0,3](0,3,0)👍");
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.word_lines.len(), 1);
        assert_eq!(lyrics.lines[1].text, "零乱");
    }
}
