//! Split explicit artist credits without splitting names such as AC/DC or Earth, Wind & Fire.
pub fn credits(value: &str) -> Vec<String> {
    let mut normalized = value.to_string();
    for separator in [
        "、",
        "；",
        ";",
        " / ",
        " × ",
        " feat. ",
        " feat ",
        " ft. ",
        " featuring ",
    ] {
        // ASCII credit markers may be capitalized in tags.
        loop {
            let mut lower = normalized.clone();
            lower.make_ascii_lowercase();
            let Some(offset) = lower.find(separator) else {
                break;
            };
            normalized.replace_range(offset..offset + separator.len(), "\u{1f}");
        }
    }
    split_bare_slashes(&mut normalized);
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for credit in normalized
        .split('\u{1f}')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if seen.insert(credit.to_lowercase()) {
            result.push(credit.to_string());
        }
    }
    if result.is_empty() {
        result.push(value.trim().to_string());
    }
    result
}

/// 裸斜杠（无空格）：`张杰/HOYO-Mix` 这类“个人歌手/音乐厂牌”组合按两个歌手拆分；
/// 但两侧都是 ≤3 字符全大写 ASCII 的乐队缩写（AC/DC）保持整段。
/// 判定基于原始串中相邻斜杠间的段，多段缩写（A/DC/X）同样保持不拆。
fn split_bare_slashes(normalized: &mut String) {
    let slash_offsets: Vec<usize> = normalized
        .char_indices()
        .filter(|(_, c)| *c == '/')
        .map(|(i, _)| i)
        .collect();
    if slash_offsets.is_empty() {
        return;
    }
    let split = |normalized: &str, offset: usize| {
        let previous = slash_offsets
            .iter()
            .rev()
            .find(|&&start| start < offset)
            .map(|&start| start + 1)
            .unwrap_or(0);
        let next = slash_offsets
            .iter()
            .find(|&&end| end > offset)
            .map(|&end| end)
            .unwrap_or(normalized.len());
        let left = normalized[previous..offset].trim();
        let right = normalized[offset + 1..next].trim();
        !(short_caps(left) && short_caps(right))
    };
    for offset in slash_offsets.iter().rev() {
        if split(normalized, *offset) {
            normalized.replace_range(*offset..*offset + 1, "\u{1f}");
        }
    }
}

fn short_caps(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 3
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() && !c.is_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_collaborators_and_band_names() {
        assert_eq!(
            credits("ずっと真夜中でいいのに。、森カリオペ"),
            ["ずっと真夜中でいいのに。", "森カリオペ"]
        );
        assert_eq!(credits("A Feat. B; a"), ["A", "B"]);
        assert_eq!(credits("AC/DC"), ["AC/DC"]);
        assert_eq!(credits("Earth, Wind & Fire"), ["Earth, Wind & Fire"]);
        // Ampersands can be part of a band name; don't split those without independent evidence.
        assert_eq!(credits("Simon&Garfunkel"), ["Simon&Garfunkel"]);
    }

    #[test]
    fn bare_slash_splits_names_but_not_band_initialisms() {
        assert_eq!(credits("张杰/HOYO-Mix"), ["张杰", "HOYO-Mix"]);
        assert_eq!(credits("YOASOBI/アイロニ"), ["YOASOBI", "アイロニ"]);
        assert_eq!(credits("AC/DC"), ["AC/DC"]);
        assert_eq!(credits("A/DC/X"), ["A/DC/X"]);
        assert_eq!(credits("林俊杰 / 蔡依林"), ["林俊杰", "蔡依林"]);
    }
}
