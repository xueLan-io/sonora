//! Conservative matching shared by online artwork and bulk lyric lookup.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct MatchQuality {
    #[serde(default)]
    pub score: u32,
    #[serde(default)]
    pub automatic: bool,
    #[serde(default)]
    pub reason: String,
}

pub fn normalized(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if ('\u{ff01}'..='\u{ff5e}').contains(&c) {
                char::from_u32(c as u32 - 0xfee0).unwrap_or(c)
            } else {
                c
            }
        })
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn versions(value: &str) -> Vec<&'static str> {
    let value = value.to_lowercase();
    [
        ("live", &["live", "现场", "演唱会", "ライブ"][..]),
        ("remix", &["remix", "混音"][..]),
        (
            "instrumental",
            &["instrumental", "off vocal", "伴奏", "纯音乐", "カラオケ"][..],
        ),
        ("acoustic", &["acoustic", "unplugged", "不插电"][..]),
        ("cover", &["cover", "翻唱"][..]),
        ("demo", &["demo"][..]),
        (
            "sped",
            &["sped up", "speed up", "slowed", "加速", "慢速"][..],
        ),
    ]
    .into_iter()
    .filter_map(|(label, words)| {
        words
            .iter()
            .any(|w| {
                if w.chars().all(|c| c.is_ascii_alphabetic()) {
                    value
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|part| part == *w)
                } else {
                    value.contains(w)
                }
            })
            .then_some(label)
    })
    .collect()
}

/// Remove trailing aliases/translations for retrieval, retaining version information.
pub fn search_title(value: &str) -> String {
    let value = value.trim();
    if value.ends_with([')', '）']) {
        if let Some(start) = value.rfind(['(', '（']) {
            if start > 0 && versions(&value[start..]).is_empty() {
                return value[..start].trim().to_string();
            }
        }
    }
    value.to_string()
}

pub fn primary_artist(value: &str) -> String {
    super::artists::credits(value)
        .into_iter()
        .next()
        .unwrap_or_default()
}

fn artist_key(value: &str) -> String {
    let key = normalized(value);
    // Explicit bilingual stage names. Never infer identity from a partial name.
    for aliases in [
        &["周杰伦", "周杰倫", "Jay Chou"][..],
        &["陈奕迅", "陳奕迅", "Eason Chan"][..],
        &["王菲", "Faye Wong"][..],
        &["林俊杰", "林俊傑", "JJ Lin"][..],
        &["孙燕姿", "孫燕姿", "Stefanie Sun"][..],
        &["椎名林檎", "Sheena Ringo", "Ringo Sheena"][..],
        &["ずっと真夜中でいいのに。", "ZUTOMAYO"][..],
    ] {
        if aliases.iter().any(|alias| normalized(alias) == key) {
            return normalized(aliases[0]);
        }
    }
    key
}

pub fn quality(query: (&str, &str, &str, u64), candidate: (&str, &str, &str, u64)) -> MatchQuality {
    let (title, artist, album, duration) = query;
    let (other_title, other_artist, other_album, other_duration) = candidate;
    let title_match = !normalized(title).is_empty()
        && (normalized(title) == normalized(other_title)
            || normalized(&search_title(title)) == normalized(&search_title(other_title)));
    let artists = super::artists::credits(artist);
    let others = super::artists::credits(other_artist);
    let artist_match = !normalized(artist).is_empty()
        && artists
            .iter()
            .all(|a| others.iter().any(|b| artist_key(a) == artist_key(b)));
    let album_match = !normalized(album).is_empty() && normalized(album) == normalized(other_album);
    let duration_match =
        duration > 0 && other_duration > 0 && duration.abs_diff(other_duration) <= 5_000;
    let version_match = versions(title) == versions(other_title);
    let score = u32::from(title_match) * 55
        + u32::from(artist_match) * 25
        + u32::from(album_match) * 10
        + u32::from(duration_match) * 10;
    let mut reasons = Vec::new();
    if title_match {
        reasons.push("歌名一致");
    }
    if artist_match {
        reasons.push("歌手一致");
    }
    if album_match {
        reasons.push("专辑一致");
    }
    if duration_match {
        reasons.push("时长接近");
    }
    if !version_match {
        reasons.push("版本不一致，需核对");
    }
    if reasons.is_empty() {
        reasons.push("匹配依据不足");
    }
    MatchQuality {
        score: if version_match { score } else { score.min(40) },
        automatic: title_match && artist_match && duration_match && version_match,
        reason: reasons.join(" · "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translations_collaborators_and_versions() {
        assert!(
            quality(
                (
                    "綺羅キラー (绮罗杀手)",
                    "ずっと真夜中でいいのに。",
                    "",
                    200000
                ),
                (
                    "綺羅キラー",
                    "ずっと真夜中でいいのに。 / 森カリオペ",
                    "",
                    201000
                )
            )
            .automatic
        );
        for other in [
            "Song (Live)",
            "Song (Remix)",
            "Song (Instrumental)",
            "Song (Cover)",
        ] {
            assert!(
                !quality(
                    ("Song", "Artist", "", 200000),
                    (other, "Artist", "", 200000)
                )
                .automatic
            );
        }
        assert!(
            !quality(
                ("Song", "Artist", "", 200000),
                ("Song", "Tribute Artist", "", 200000)
            )
            .automatic
        );
        assert!(
            !quality(
                ("Song", "Artist", "", 200000),
                ("Song", "Artist", "", 218000)
            )
            .automatic
        );
        assert!(!quality(("Song", "Artist", "", 0), ("Song", "Artist", "", 0)).automatic);
        assert_eq!(normalized("ＳＯＮＧ！"), "song");
        assert_eq!(search_title("Song (Live)"), "Song (Live)");
        assert!(versions("Alive / Discovered").is_empty());
        assert!(
            quality(
                ("晴天", "周杰伦", "叶惠美", 269000),
                ("晴天", "Jay Chou", "葉惠美", 269400)
            )
            .automatic
        );
    }
}
