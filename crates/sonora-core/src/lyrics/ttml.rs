//! TTML clocks, parent-relative offsets, frames/ticks, namespaces and translations.
use super::{
    word::{LyricWord, WordLine},
    xml::Node,
    LyricLine, Lyrics,
};

#[derive(Clone, Copy)]
struct Clock {
    frame: f64,
    subframe: f64,
    tick: f64,
}

impl Clock {
    fn resolve(self, text: &str, parent: u64) -> Result<u64, String> {
        let value = self.time(text).ok_or("TTML 时间无效")?;
        if text.contains(':') {
            Ok(value)
        } else {
            parent.checked_add(value).ok_or("TTML 时间溢出".into())
        }
    }
    fn time(self, text: &str) -> Option<u64> {
        let text = text.trim();
        let seconds = if text.contains(':') {
            let parts: Vec<&str> = text.split(':').collect();
            match parts.as_slice() {
                [h, m, s] => {
                    h.parse::<f64>().ok()? * 3600.0
                        + m.parse::<f64>().ok()? * 60.0
                        + s.parse::<f64>().ok()?
                }
                [h, m, s, f] => {
                    let (frames, sub) = f.split_once('.').unwrap_or((f, "0"));
                    h.parse::<f64>().ok()? * 3600.0
                        + m.parse::<f64>().ok()? * 60.0
                        + s.parse::<f64>().ok()?
                        + (frames.parse::<f64>().ok()? + sub.parse::<f64>().ok()? / self.subframe)
                            / self.frame
                }
                _ => return None,
            }
        } else {
            let units = [
                ("ms", 0.001),
                ("h", 3600.0),
                ("m", 60.0),
                ("s", 1.0),
                ("f", 1.0 / self.frame),
                ("t", 1.0 / self.tick),
            ];
            let (number, multiplier) = units
                .iter()
                .find_map(|(suffix, m)| text.strip_suffix(suffix).map(|v| (v, *m)))?;
            number.parse::<f64>().ok()? * multiplier
        };
        (seconds.is_finite() && seconds >= 0.0 && seconds <= u64::MAX as f64 / 1000.0)
            .then(|| (seconds * 1000.0).round() as u64)
    }
}

fn translation(node: &Node) -> bool {
    node.attr("role")
        .is_some_and(|r| r.to_ascii_lowercase().contains("translation"))
        || node
            .attr("type")
            .is_some_and(|r| r.eq_ignore_ascii_case("translation"))
}
fn original_text(node: &Node) -> String {
    if translation(node) {
        return String::new();
    }
    if node.name == "#text" {
        return if node.text.trim().is_empty() && node.text.contains(['\n', '\r']) {
            String::new()
        } else {
            node.text.clone()
        };
    }
    if node.name == "br" {
        return "\n".into();
    }
    node.children.iter().map(original_text).collect()
}

pub fn parse(text: &str) -> Result<Lyrics, String> {
    let root = super::xml::parse(text)?;
    let mut roots = Vec::new();
    root.visit("tt", &mut roots);
    let tt = roots.first().ok_or("不是 TTML 文档")?;
    let frame = tt
        .attr("frameRate")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(30.0);
    let multiplier = tt
        .attr("frameRateMultiplier")
        .and_then(|s| s.split_once(' '))
        .and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?))
        .unwrap_or(1.0);
    let subframe = tt
        .attr("subFrameRate")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(1.0);
    let frame = frame * multiplier;
    let tick = tt
        .attr("tickRate")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(if tt.attr("frameRate").is_some() {
            frame * subframe
        } else {
            1.0
        });
    if [frame, subframe, tick]
        .iter()
        .any(|n| !n.is_finite() || *n <= 0.0)
    {
        return Err("TTML 帧率或时钟频率无效".into());
    }
    let clock = Clock {
        frame,
        subframe,
        tick,
    };
    let mut result = Lyrics::default();
    let mut ids = std::collections::HashMap::new();
    walk(tt, 0, None, false, clock, &mut result, &mut ids)?;
    // Apple TTML stores translations separately, keyed by the original paragraph ID.
    let mut translations = Vec::new();
    tt.visit("translation", &mut translations);
    for section in translations {
        let mut lines = Vec::new();
        section.visit("text", &mut lines);
        for line in lines {
            if let Some(at) = line.attr("for").and_then(|id| ids.get(id)) {
                let value = line.content();
                if !value.trim().is_empty() {
                    result.translations.push(LyricLine {
                        time_ms: *at,
                        text: value,
                    });
                }
            }
        }
    }
    result.lines.sort_by_key(|l| l.time_ms);
    result.word_lines.sort_by_key(|l| l.time_ms);
    result.translations.sort_by_key(|l| l.time_ms);
    if result.lines.is_empty() {
        return Err("TTML 没有有效歌词段落".into());
    }
    result.is_synced = true;
    result.source = Some("TTML".into());
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    node: &Node,
    parent: u64,
    parent_end: Option<u64>,
    translated: bool,
    clock: Clock,
    result: &mut Lyrics,
    ids: &mut std::collections::HashMap<String, u64>,
) -> Result<(), String> {
    let begin = match node.attr("begin") {
        Some(value) => clock.resolve(value, parent)?,
        None => parent,
    };
    let end = if let Some(value) = node.attr("end") {
        Some(clock.resolve(value, parent)?)
    } else if let Some(value) = node.attr("dur") {
        Some(begin.saturating_add(clock.time(value).ok_or("TTML dur 时间无效")?))
    } else {
        parent_end
    };
    let end = end.map(|end| parent_end.map_or(end, |p| p.min(end)));
    if end.is_some_and(|end| end < begin) {
        return Err("TTML 结束时间早于开始时间".into());
    }
    let translated = translated || translation(node);
    if node.name == "p" {
        let text = if translated {
            node.content()
        } else {
            original_text(node)
        };
        if !text.trim().is_empty() {
            let line = LyricLine {
                time_ms: begin,
                text: text.clone(),
            };
            if translated {
                result.translations.push(line);
            } else {
                result.lines.push(line);
                if let Some(id) = node.attr("id") {
                    ids.insert(id.to_string(), begin);
                }
                let mut words = Vec::new();
                collect_words(node, begin, end, clock, &mut words)?;
                if !words.is_empty()
                    && words.iter().map(|w| w.text.as_str()).collect::<String>() == text
                    && words.iter().enumerate().all(|(i, w)| {
                        w.duration_ms > 0
                            && (i == 0
                                || w.time_ms
                                    >= words[i - 1]
                                        .time_ms
                                        .saturating_add(words[i - 1].duration_ms))
                    })
                {
                    result.word_lines.push(WordLine {
                        time_ms: begin,
                        words,
                    });
                }
            }
        }
        if !translated {
            let mut nodes = Vec::new();
            for child in &node.children {
                find_translations(child, &mut nodes);
            }
            for child in nodes {
                let text = child.content();
                if !text.trim().is_empty() {
                    result.translations.push(LyricLine {
                        time_ms: begin,
                        text,
                    });
                }
            }
        }
        return Ok(());
    }
    if node.name == "metadata" {
        return Ok(());
    }
    let mut cursor = begin;
    for child in &node.children {
        let base = if node.attr("timeContainer") == Some("seq") {
            cursor
        } else {
            begin
        };
        walk(child, base, end, translated, clock, result, ids)?;
        if node.attr("timeContainer") == Some("seq") {
            let start = child
                .attr("begin")
                .map(|v| clock.resolve(v, base))
                .transpose()?
                .unwrap_or(base);
            cursor = child
                .attr("end")
                .map(|v| clock.resolve(v, base))
                .transpose()?
                .or_else(|| {
                    child
                        .attr("dur")
                        .and_then(|v| clock.time(v))
                        .map(|v| start.saturating_add(v))
                })
                .unwrap_or(start);
        }
    }
    Ok(())
}
fn find_translations<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
    if translation(node) {
        out.push(node);
        return;
    }
    for child in &node.children {
        find_translations(child, out);
    }
}
fn collect_words(
    node: &Node,
    begin: u64,
    end: Option<u64>,
    clock: Clock,
    out: &mut Vec<LyricWord>,
) -> Result<(), String> {
    fn has_timing(node: &Node) -> bool {
        node.children.iter().any(|child| {
            child.attr("begin").is_some()
                || child.attr("end").is_some()
                || child.attr("dur").is_some()
                || has_timing(child)
        })
    }
    if node.name == "span"
        && (node.attr("begin").is_some()
            || node.attr("end").is_some()
            || node.attr("dur").is_some())
        && !has_timing(node)
    {
        let text = original_text(node);
        if !text.is_empty() {
            out.push(LyricWord {
                text,
                time_ms: begin,
                duration_ms: end.unwrap_or(begin).saturating_sub(begin),
            });
        }
        return Ok(());
    }

    for child in &node.children {
        if translation(child) {
            continue;
        }
        if child.name == "#text" || child.name == "br" {
            let text = original_text(child);
            if text.trim().is_empty() {
                if let Some(last) = out.last_mut() {
                    last.text.push_str(&text);
                }
            } else {
                out.push(LyricWord {
                    text,
                    time_ms: begin,
                    duration_ms: 0,
                });
            }
            continue;
        }
        let start = child
            .attr("begin")
            .map(|v| clock.resolve(v, begin))
            .transpose()?
            .unwrap_or(begin);
        let stop = child
            .attr("end")
            .map(|v| clock.resolve(v, begin))
            .transpose()?
            .or_else(|| {
                child
                    .attr("dur")
                    .and_then(|v| clock.time(v))
                    .map(|v| start.saturating_add(v))
            })
            .or(end);
        if stop.is_some_and(|stop| stop < start) {
            return Err("TTML 逐字时间逆序".into());
        }
        collect_words(child, start, stop, clock, out)?;
    }
    Ok(())
}
