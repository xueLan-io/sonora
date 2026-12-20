//! 智能歌单规则引擎：按字段/运算符/值过滤曲目并排序。

use std::collections::HashMap;

use crate::models::{Playlist, SmartRule, Track, TrackStats};
use crate::util;

/// Rule members stay live. Explicit additions survive future sync; removals stay excluded.
pub fn resolve(playlist: &mut Playlist, tracks: &[Track], stats: &HashMap<String, TrackStats>) {
    if !playlist.is_smart {
        return;
    }
    let Some(rule) = &playlist.rule else {
        return;
    };
    let available: std::collections::HashSet<_> = tracks.iter().map(|t| &t.id).collect();
    let excluded: std::collections::HashSet<_> = playlist.excluded_track_ids.iter().collect();
    let eligible: Vec<_> = tracks
        .iter()
        .filter(|t| !excluded.contains(&t.id))
        .cloned()
        .collect();
    let mut ids = evaluate(rule, &eligible, stats);
    let mut seen: std::collections::HashSet<_> = ids.iter().cloned().collect();
    for id in &playlist.pinned_track_ids {
        if available.contains(id) && !excluded.contains(id) && seen.insert(id.clone()) {
            ids.push(id.clone());
        }
    }
    playlist.track_ids = ids;
}

/// 评估规则，返回曲目 ID 列表（已排序并截断到 limit）
pub fn evaluate(
    rule: &SmartRule,
    tracks: &[Track],
    stats: &HashMap<String, TrackStats>,
) -> Vec<String> {
    let now = util::now_unix();
    let mut matched: Vec<&Track> = tracks
        .iter()
        .filter(|t| matches_rule(t, rule, stats, now))
        .collect();

    let desc = rule.order.eq_ignore_ascii_case("desc");
    match rule.sort_by.as_str() {
        "title" => matched.sort_by_key(|a| a.title.to_lowercase()),
        "artist" => matched.sort_by_key(|a| a.artist.to_lowercase()),
        "album" => matched.sort_by_key(|a| a.album.to_lowercase()),
        "added" => matched.sort_by_key(|t| t.date_added),
        "year" => matched.sort_by_key(|t| t.year.unwrap_or(0)),
        "playCount" => matched.sort_by_key(|t| stats.get(&t.id).map(|s| s.play_count).unwrap_or(0)),
        "rating" => matched.sort_by_key(|t| stats.get(&t.id).map(|s| s.rating).unwrap_or(0)),
        "duration" => matched.sort_by_key(|t| t.duration_ms),
        _ => matched.sort_by_key(|a| a.title.to_lowercase()),
    }
    if desc {
        matched.reverse();
    }
    if rule.limit > 0 {
        matched.truncate(rule.limit as usize);
    }
    matched.into_iter().map(|t| t.id.clone()).collect()
}

fn text_op(actual: &str, op: &str, value: &str) -> bool {
    let a = actual.to_lowercase();
    let v = value.to_lowercase();
    match op {
        "contains" => a.contains(&v),
        "notContains" => !a.contains(&v),
        "equals" => a == v,
        "notEquals" => a != v,
        "startsWith" => a.starts_with(&v),
        "isEmpty" => a.trim().is_empty(),
        _ => a.contains(&v),
    }
}

fn num_op(actual: Option<f64>, op: &str, value: &str) -> bool {
    let Some(a) = actual else { return false };
    let Ok(v) = value.trim().parse::<f64>() else {
        return false;
    };
    match op {
        "equals" | "gte" | "lte" | "gt" | "lt" => match op {
            "equals" => (a - v).abs() < f64::EPSILON,
            "gt" => a > v,
            "lt" => a < v,
            "gte" => a >= v,
            "lte" => a <= v,
            _ => false,
        },
        _ => a >= v,
    }
}

fn matches_rule(
    t: &Track,
    rule: &SmartRule,
    stats: &HashMap<String, TrackStats>,
    now: i64,
) -> bool {
    let op = rule.op.as_str();
    let value = rule.value.trim();
    match rule.field.as_str() {
        "artist" => match op {
            "equals" => crate::library::artists::credits(&t.artist)
                .iter()
                .any(|a| text_op(a, "equals", value)),
            "notEquals" => crate::library::artists::credits(&t.artist)
                .iter()
                .all(|a| text_op(a, "notEquals", value)),
            _ => text_op(&t.artist, op, value),
        },
        "album" => text_op(&t.album, op, value),
        "albumArtist" => text_op(&t.album_artist, op, value),
        "genre" => text_op(&t.genre, op, value),
        "title" => text_op(&t.title, op, value),
        "format" => text_op(&t.format, op, value),
        "year" => num_op(t.year.map(|y| y as f64), op, value),
        "duration" => num_op(Some(t.duration_ms as f64 / 60000.0), op, value),
        "rating" => num_op(
            Some(stats.get(&t.id).map(|s| s.rating).unwrap_or(0) as f64),
            op,
            value,
        ),
        "playCount" => num_op(
            Some(stats.get(&t.id).map(|s| s.play_count).unwrap_or(0) as f64),
            op,
            value,
        ),
        "added" => {
            let days: i64 = value.parse().unwrap_or(0);
            let within = now.saturating_sub(t.date_added) <= days.saturating_mul(86400);
            match op {
                "notInLastDays" => !within,
                _ => within,
            }
        }
        _ => false,
    }
}

/// 规则的人类可读描述（前端展示用）
pub fn describe(rule: &SmartRule) -> String {
    let field = match rule.field.as_str() {
        "artist" => "艺术家",
        "album" => "专辑",
        "albumArtist" => "专辑艺术家",
        "genre" => "流派",
        "title" => "标题",
        "format" => "格式",
        "year" => "年份",
        "duration" => "时长(分钟)",
        "rating" => "评分",
        "playCount" => "播放次数",
        "added" => "加入天数",
        other => other,
    };
    let op = match rule.op.as_str() {
        "contains" => "包含",
        "notContains" => "不包含",
        "equals" => "等于",
        "notEquals" => "不等于",
        "startsWith" => "开头是",
        "gt" => "大于",
        "lt" => "小于",
        "gte" => "不小于",
        "lte" => "不大于",
        "inLastDays" => "在最近",
        "notInLastDays" => "不在最近",
        _ => "匹配",
    };
    let unit = if rule.field == "added" { " 天内" } else { "" };
    format!("{field} {op} {}{unit}", rule.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_track(id: &str, title: &str, artist: &str, album: &str, genre: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genre: genre.into(),
            year: Some(2020),
            date_added: 1_700_000_000,
            duration_ms: 200_000,
            ..Track::default()
        }
    }

    fn rule(field: &str, op: &str, value: &str) -> SmartRule {
        SmartRule {
            field: field.into(),
            op: op.into(),
            value: value.into(),
            limit: 0,
            sort_by: "title".into(),
            order: "asc".into(),
        }
    }

    fn stats_map(entries: &[(&str, u64, u8)]) -> HashMap<String, TrackStats> {
        entries
            .iter()
            .map(|(id, plays, rating)| {
                (
                    id.to_string(),
                    TrackStats {
                        play_count: *plays,
                        rating: *rating,
                        ..TrackStats::default()
                    },
                )
            })
            .collect()
    }

    #[test]
    fn text_matching() {
        let tracks = vec![
            base_track("a", "Song A", "Jay", "Album", "Pop"),
            base_track("b", "Song B", "Mayday", "Album", "Rock"),
        ];
        let stats = stats_map(&[]);
        assert_eq!(
            evaluate(&rule("artist", "equals", "jay"), &tracks, &stats),
            vec!["a"]
        );
        assert_eq!(
            evaluate(&rule("genre", "contains", "ro"), &tracks, &stats),
            vec!["b"]
        );
        assert_eq!(
            evaluate(&rule("artist", "notContains", "jay"), &tracks, &stats),
            vec!["b"]
        );
    }

    #[test]
    fn exact_artist_rule_includes_credits_but_not_similarly_named_bands() {
        let tracks = vec![
            base_track("a", "Song", "A、B", "Album", "Pop"),
            base_track("b", "Song", "AB", "Album", "Pop"),
        ];
        assert_eq!(
            evaluate(&rule("artist", "equals", "A"), &tracks, &HashMap::new()),
            ["a"]
        );
        assert_eq!(
            evaluate(&rule("artist", "notEquals", "A"), &tracks, &HashMap::new()),
            ["b"]
        );
    }

    #[test]
    fn numeric_matching() {
        let tracks = vec![
            base_track("a", "A", "X", "Y", "Z"),
            base_track("b", "B", "X", "Y", "Z"),
        ];
        let stats = stats_map(&[("a", 5, 4), ("b", 1, 2)]);
        assert_eq!(
            evaluate(&rule("playCount", "gte", "3"), &tracks, &stats),
            vec!["a"]
        );
        assert_eq!(
            evaluate(&rule("rating", "lt", "3"), &tracks, &stats),
            vec!["b"]
        );
        assert_eq!(
            evaluate(&rule("year", "equals", "2020"), &tracks, &stats),
            vec!["a", "b"]
        );
    }

    #[test]
    fn sort_and_limit() {
        let tracks = vec![
            base_track("c", "C", "X", "Y", "Z"),
            base_track("a", "A", "X", "Y", "Z"),
            base_track("b", "B", "X", "Y", "Z"),
        ];
        let stats = stats_map(&[("a", 9, 0), ("b", 5, 0), ("c", 1, 0)]);
        // 按播放次数降序
        let mut r = rule("title", "contains", "");
        r.sort_by = "playCount".into();
        r.order = "desc".into();
        assert_eq!(evaluate(&r, &tracks, &stats), vec!["a", "b", "c"]);
        // 限制数量
        r.limit = 2;
        assert_eq!(evaluate(&r, &tracks, &stats), vec!["a", "b"]);
    }

    #[test]
    fn added_within_days() {
        let mut t = base_track("a", "A", "X", "Y", "Z");
        t.date_added = util::now_unix() - 86400 * 3; // 3 天前
        let tracks = vec![t];
        let stats = stats_map(&[]);
        assert_eq!(
            evaluate(&rule("added", "inLastDays", "7"), &tracks, &stats),
            vec!["a"]
        );
        assert!(evaluate(&rule("added", "inLastDays", "2"), &tracks, &stats).is_empty());
        assert_eq!(
            evaluate(&rule("added", "notInLastDays", "2"), &tracks, &stats),
            vec!["a"]
        );
    }

    #[test]
    fn describe_rule() {
        let r = rule("artist", "contains", "Jay");
        assert!(describe(&r).contains("Jay"));
        assert!(describe(&r).contains("艺术家"));
    }
}
