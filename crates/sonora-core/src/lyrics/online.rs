//! User-triggered lyric lookup; only public lyric endpoints are used.
use super::{parse_lrc, with_translation, Lyrics};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub provider: String,
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    /// 来源侧的检索凭证，随候选原样带回下载请求：酷狗 accesskey、
    /// QQ 音乐 songmid；不需要的来源留空。
    #[serde(default)]
    pub token: String,
    /// 提供该候选的插件名：多插件时用于下载路由；单插件/旧数据留空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SearchResult {
    pub candidates: Vec<Candidate>,
    pub warnings: Vec<String>,
}

/// 候选与检索条件的本机估算匹配度（0–100 分 / 1–5 星）。
/// 权重与原版 `lyric-quality.js` 一致：歌名 60、歌手 25、时长 15（缺失项不参与分母）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateRating {
    pub score: u8,
    pub stars: u8,
}

fn match_normalize(text: &str) -> Vec<char> {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn match_similarity(a: &str, b: &str) -> f64 {
    let left = match_normalize(a);
    let right = match_normalize(b);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    if left == right {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=right.len()).collect();
    let mut cur = vec![0usize; right.len() + 1];
    for (i, lc) in left.iter().enumerate() {
        cur[0] = i + 1;
        for (j, rc) in right.iter().enumerate() {
            let cost = usize::from(lc != rc);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    1.0 - prev[right.len()] as f64 / left.len().max(right.len()) as f64
}

pub fn candidate_rating(
    title: &str,
    artist: &str,
    duration_ms: u64,
    candidate: &Candidate,
) -> CandidateRating {
    let mut parts: Vec<(f64, f64)> = vec![(match_similarity(title, &candidate.title), 60.0)];
    if !artist.trim().is_empty() {
        parts.push((match_similarity(artist, &candidate.artist), 25.0));
    }
    if duration_ms > 0 && candidate.duration_ms > 0 {
        let delta = duration_ms.abs_diff(candidate.duration_ms);
        let value = if delta <= 2_000 {
            1.0
        } else if delta <= 5_000 {
            0.8
        } else if delta <= 15_000 {
            0.4
        } else {
            0.0
        };
        parts.push((value, 15.0));
    }
    let total_weight: f64 = parts.iter().map(|(_, weight)| weight).sum();
    let score = if total_weight > 0.0 {
        (100.0 * parts.iter().map(|(value, weight)| value * weight).sum::<f64>() / total_weight)
            .round() as u8
    } else {
        0
    };
    CandidateRating {
        score,
        stars: ((score as f64 / 20.0).round() as u8).max(1).min(5),
    }
}

/// 多插件/多来源可能返回同一候选：按来源 + 候选 id 去重（id 缺失时按元数据），
/// 保留首次出现的项，避免列表里重复计数与重复下载。
fn dedup_candidates(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let key = if candidate.id != 0 {
            format!("{}\u{1f}{}", candidate.provider, candidate.id)
        } else {
            format!(
                "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
                candidate.provider, candidate.title, candidate.artist, candidate.album, candidate.duration_ms
            )
        };
        if seen.insert(key) {
            unique.push(candidate);
        }
    }
    unique
}

/// 插件返回 `{candidates, warnings}`。整体反序列化失败时不再整批丢弃：
/// 逐条解析能识别的候选，并把错误写入 warnings（与来源失败同列展示）。
fn decode_search_payload(raw: serde_json::Value) -> SearchResult {
    match serde_json::from_value::<SearchResult>(raw.clone()) {
        Ok(result) => result,
        Err(error) => {
            let candidates = raw
                .get("candidates")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| serde_json::from_value::<Candidate>(item.clone()).ok())
                        .collect()
                })
                .unwrap_or_default();
            let mut warnings: Vec<String> = raw
                .get("warnings")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            warnings.push(format!("部分搜索结果解析失败：{error}"));
            SearchResult {
                candidates,
                warnings,
            }
        }
    }
}

/// 在线歌词的检索与获取由扩展插件承担（`lyrics_search` / `lyrics_fetch`）；
/// 解析（LRC/YRC/翻译合并）保留在核心。多插件时逐个检索合并候选，
/// 候选记录来源插件供下载路由；全部缺席时返回带提示的空结果。
pub fn search(title: &str, artist: &str, duration_ms: u64) -> SearchResult {
    let mut candidates = Vec::new();
    let mut warnings = Vec::new();
    let plugins = crate::plugins::enabled_with_capability("lyrics_search");
    for plugin in &plugins {
        let raw = match plugin.call::<serde_json::Value>(
            "lyrics_search",
            serde_json::json!({"title": title, "artist": artist}),
        ) {
            Ok(raw) => raw,
            Err(error) => {
                warnings.push(format!("{}：{error}", plugin.name));
                continue;
            }
        };
        let result = decode_search_payload(raw);
        warnings.extend(result.warnings.into_iter().map(|w| format!("{}：{w}", plugin.name)));
        candidates.extend(result.candidates.into_iter().map(|mut c| {
            c.plugin = plugin.name.clone();
            c
        }));
    }
    if plugins.is_empty() {
        warnings.push("在线歌词由扩展插件提供：请将插件 dll 放入程序的 plugins 目录".into());
    }
    let mut candidates = dedup_candidates(candidates);
    candidates.sort_by(|a, b| {
        candidate_rating(title, artist, duration_ms, b)
            .score
            .cmp(&candidate_rating(title, artist, duration_ms, a).score)
            .then_with(|| a.duration_ms.abs_diff(duration_ms).cmp(&b.duration_ms.abs_diff(duration_ms)))
    });
    SearchResult { candidates, warnings }
}

pub fn download(provider: &str, id: u64, token: &str, plugin_hint: Option<&str>) -> Result<Lyrics, String> {
    let request = serde_json::json!({"provider": provider, "id": id, "token": token});
    let mut last_error = String::new();
    let mut raw = None;
    // 指定插件优先（多插件来源同名时），否则逐个启用插件尝试。
    let mut targets: Vec<_> = crate::plugins::enabled_with_capability("lyrics_fetch");
    if let Some(hint) = plugin_hint {
        targets.sort_by_key(|p| if p.name == hint { 0 } else { 1 });
    }
    for plugin in &targets {
        match plugin.call::<serde_json::Value>("lyrics_fetch", request.clone()) {
            Ok(data) => {
                raw = Some(data);
                break;
            }
            Err(error) => last_error = format!("{}：{error}", plugin.name),
        }
    }
    let raw = raw.ok_or_else(|| {
        if last_error.is_empty() {
            "此功能由扩展插件提供：请将插件 dll 放入程序的 plugins 目录后重启".to_string()
        } else {
            last_error
        }
    })?;
    let mut lyrics = parse_provider(provider, &raw)?;
    if lyrics.lines.is_empty() {
        return Err("该版本没有可用歌词".into());
    }
    lyrics.source = Some(format!("{provider} / {id}"));
    Ok(lyrics)
}

/// 按来源解析插件返回的信封数据（LRC/YRC/翻译合并规则随来源不同）。
fn parse_provider(provider: &str, raw: &serde_json::Value) -> Result<Lyrics, String> {
    let lyrics = match provider {
        "LRCLIB" | "酷狗歌词" => {
            let text = raw["text"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("该版本没有歌词")?;
            parse_lrc(text)
        }
        "网易云歌词" => {
            let native = raw["yrc"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(super::word::parse_yrc);
            let original = native
                .filter(|lyric| !lyric.lines.is_empty())
                .unwrap_or_else(|| parse_lrc(raw["lrc"].as_str().unwrap_or("")));
            match raw["tlyric"].as_str().filter(|s| !s.is_empty()) {
                Some(translated) => with_translation(original, parse_lrc(translated)),
                None => original,
            }
        }
        "QQ 音乐" => {
            let original = parse_lrc(
                raw["text"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("该版本没有歌词")?,
            );
            match raw["trans"].as_str().filter(|s| !s.is_empty()) {
                Some(translated) => with_translation(original, parse_lrc(translated)),
                None => original,
            }
        }
        _ => return Err("未知歌词来源".into()),
    };
    Ok(lyrics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_rating_matches_reference_weights() {
        let candidate = Candidate {
            provider: "LRCLIB".into(),
            id: 7,
            title: "Yellow".into(),
            artist: "Coldplay".into(),
            album: "Parachutes".into(),
            duration_ms: 267_000,
            token: String::new(),
            plugin: String::new(),
        };
        let exact = candidate_rating("Yellow", "Coldplay", 267_000, &candidate);
        assert_eq!(exact.score, 100);
        assert_eq!(exact.stars, 5);
        let near = candidate_rating("Yelow", "Coldplay", 268_000, &candidate);
        assert!(near.score > 80 && near.score < 100, "score={}", near.score);
        let off = candidate_rating("稻香", "", 200_000, &candidate);
        assert!(off.score < 50 && off.stars >= 1, "score={} stars={}", off.score, off.stars);
    }

    #[test]
    fn duplicate_candidates_are_removed_and_sorted_by_match() {
        let make = |provider: &str, id: u64, title: &str, duration_ms: u64| Candidate {
            provider: provider.into(),
            id,
            title: title.into(),
            artist: "Coldplay".into(),
            album: String::new(),
            duration_ms,
            token: String::new(),
            plugin: "p".into(),
        };
        let unique = dedup_candidates(vec![
            make("LRCLIB", 1, "Yellow", 267_000),
            make("LRCLIB", 1, "Yellow", 267_000),
            make("Z", 9, "Yellow Live", 300_000),
        ]);
        assert_eq!(unique.len(), 2);
        let mut list = vec![make("Z", 9, "Yellow Live", 300_000), make("LRCLIB", 1, "Yellow", 267_000)];
        list.sort_by(|a, b| candidate_rating("Yellow", "Coldplay", 267_000, b).score.cmp(&candidate_rating("Yellow", "Coldplay", 267_000, a).score));
        assert_eq!(list[0].provider, "LRCLIB");
    }
    #[test]
    fn decode_search_keeps_valid_candidates_when_one_is_malformed() {
        let raw = serde_json::json!({
            "candidates": [
                {"provider":"网易云歌词","id":1,"title":"A","artist":"B","album":"","duration_ms":1000},
                {"provider":"酷狗歌词","id":"bad","title":"坏","artist":"","album":"","duration_ms":0},
                {"provider":"QQ 音乐","id":2,"title":"C","artist":"D","album":"","duration_ms":2000}
            ],
            "warnings": ["LRCLIB：超时"]
        });
        let result = decode_search_payload(raw);
        assert_eq!(result.candidates.len(), 2);
        assert_eq!(result.candidates[0].title, "A");
        assert_eq!(result.candidates[1].provider, "QQ 音乐");
        assert!(result.warnings.iter().any(|w| w.contains("LRCLIB")));
        assert!(result.warnings.iter().any(|w| w.contains("解析失败")));
    }

    #[test]
    #[ignore = "Requires live public lyric services"]
    fn live_lyric_search_and_download() {
        let result = search("Yellow", "Coldplay", 267000);
        assert!(!result.candidates.is_empty(), "{:?}", result.warnings);
        let candidate = result
            .candidates
            .iter()
            .find(|c| c.provider == "LRCLIB")
            .unwrap_or(&result.candidates[0]);
        let lyric = download(&candidate.provider, candidate.id, &candidate.token, Some(&candidate.plugin)).unwrap();
        assert!(!lyric.lines.is_empty());
        eprintln!(
            "Live lyric download: {} / {} original lines / {} translation lines",
            candidate.provider,
            lyric.lines.len(),
            lyric.translations.len()
        );
        if let Some(candidate) = result.candidates.iter().find(|c| {
            c.provider == "网易云歌词"
                && c.artist.to_lowercase().contains("coldplay")
                && c.title.to_lowercase() == "yellow"
        }) {
            let bilingual = download(&candidate.provider, candidate.id, &candidate.token, Some(&candidate.plugin)).unwrap();
            assert!(!bilingual.lines.is_empty());
            assert!(
                !bilingual.translations.is_empty(),
                "Yellow version has no translation"
            );
            eprintln!(
                "Live bilingual download: {} original / {} translation lines",
                bilingual.lines.len(),
                bilingual.translations.len()
            );
        } else {
            eprintln!("No exact bilingual Yellow candidate available");
        }
        let result = search("稻香", "周杰伦", 223000);
        if let Some(candidate) = result
            .candidates
            .iter()
            .find(|c| c.provider == "网易云歌词")
        {
            let lyric = download(&candidate.provider, candidate.id, &candidate.token, Some(&candidate.plugin)).unwrap();
            assert!(!lyric.lines.is_empty());
            eprintln!(
                "Live Chinese lyric download: {} original lines",
                lyric.lines.len()
            );
        } else {
            eprintln!("Chinese provider unavailable: {:?}", result.warnings);
        }
        // 酷狗源：小众中文曲目（网易云/LRCLIB 搜不到的）依赖此来源
        let result = search("敢当", "瞳乐团", 202000);
        match result
            .candidates
            .iter()
            .find(|c| c.provider == "酷狗歌词")
        {
            Some(candidate) => {
                let lyric = download(&candidate.provider, candidate.id, &candidate.token, Some(&candidate.plugin)).unwrap();
                assert!(!lyric.lines.is_empty());
                eprintln!(
                    "Live KuGou lyric download: {} original lines",
                    lyric.lines.len()
                );
            }
            None => eprintln!("KuGou provider unavailable: {:?}", result.warnings),
        }
    }

    #[test]
    #[ignore = "Requires live QQ Music endpoints"]
    fn live_qq_lyric_for_tencent_donghua_ost() {
        // 腾讯系动漫 OST（一念永恒）只在 QQ 音乐有官方歌词，其他源全缺。
        let result = search("破晓", "陈雪燃", 229000);
        let candidate = result
            .candidates
            .iter()
            .find(|c| c.provider == "QQ 音乐")
            .unwrap_or_else(|| {
                panic!(
                    "QQ 音乐源应返回破晓候选，all={} warnings={:?}",
                    result.candidates.len(),
                    result.warnings
                )
            });
        assert_eq!(candidate.token, "003ctlM23ZXsje", "token 应携带 songmid");
        let lyric = download(&candidate.provider, candidate.id, &candidate.token, Some(&candidate.plugin))
            .expect("QQ 音乐明文 LRC 下载应成功");
        assert!(!lyric.lines.is_empty());
        // 全长版时间轴应覆盖到 3 分钟以上（短版只到 2:18）
        let last = lyric.lines.last().map(|l| l.time_ms).unwrap_or_default();
        assert!(last > 200_000, "全长版末行应超过 200s，实际 {last}");
        eprintln!(
            "QQ Music 破晓: mid={} / {} 行歌词 / 末行 {:.1}s",
            candidate.token,
            lyric.lines.len(),
            last as f64 / 1000.0
        );
    }

    #[test]
    #[ignore = "Requires live KuGou lyric endpoints"]
    fn live_kugou_lyric_for_minor_catalog_track() {
        // 小众曲目：敢当（瞳乐团）只在酷狗有歌词，网易云/LRCLIB 均搜不到。
        let result = search("敢当", "瞳乐团", 202000);
        let candidate = result
            .candidates
            .iter()
            .find(|c| c.provider == "酷狗歌词")
            .expect("酷狗源应返回敢当候选");
        assert!(!candidate.token.is_empty(), "酷狗候选必须携带 accesskey");
        let lyric = download(&candidate.provider, candidate.id, &candidate.token, Some(&candidate.plugin))
            .expect("酷狗明文 LRC 下载应成功");
        assert!(!lyric.lines.is_empty(), "敢当歌词不应为空");
        eprintln!(
            "KuGou 敢当: id={} / {} 行歌词 / 首行 {:?}",
            candidate.id,
            lyric.lines.len(),
            lyric.lines.first().map(|l| &l.text)
        );
    }
}
