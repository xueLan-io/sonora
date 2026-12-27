//! AutoEq 内置十段曲线（只读）：数据由 `scripts/fetch-autoeq-data.py` 与
//! `scripts/build-autoeq-data.py` 生成，来源为 AutoEq（MIT，Jaakko Pasanen）的
//! `results/**/FixedBandEQ.txt`；底层频响测量来自 oratory1990、crinacle、Rtings 等第三方，
//! 每条记录保留测量来源名。许可文本见 `assets/AutoEq-LICENSE.txt`。
//!
//! 这些曲线进设备曲线命名空间（`builtin:d:ae-*`），但匹配关键词为空：
//! 不参与输出设备自动匹配，只供搜索、手动套用或另存为我的设备曲线。

use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;

use crate::eq_profiles::{DeviceKind, EqProfile, EqScope, EqSource, MAX_PROFILE_NAME};

pub const ID_PREFIX: &str = "builtin:d:ae-";
const MAX_LIMIT: usize = 100;
const DEFAULT_LIMIT: usize = 30;

static DATA: &[u8] = include_bytes!("../assets/autoeq-fixedband.tsv.gz");

#[derive(Debug)]
pub struct AutoEqEntry {
    pub id: String,
    pub model: String,
    pub source: String,
    pub kind: DeviceKind,
    pub gains: [f64; 10],
    /// 小写检索串：型号 + 来源 + 形态中文词。
    haystack: String,
}

struct Catalog {
    entries: Vec<AutoEqEntry>,
    by_id: HashMap<String, usize>,
}

fn kind_label(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Earbuds => "入耳 耳塞 耳豆 耳机",
        DeviceKind::Headphones => "头戴 包耳 耳机",
        DeviceKind::Speaker => "音箱 音响 扬声器",
        DeviceKind::Dac => "解码 耳放 声卡",
    }
}

fn parse_kind(text: &str) -> DeviceKind {
    match text {
        "earbuds" => DeviceKind::Earbuds,
        _ => DeviceKind::Headphones,
    }
}

fn parse_gz(bytes: &[u8]) -> Vec<AutoEqEntry> {
    let mut text = String::new();
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    if let Err(error) = decoder.read_to_string(&mut text) {
        eprintln!("AutoEq 内置数据解压失败：{error}");
        return Vec::new();
    }
    let mut entries = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 14 || !cols[0].starts_with(ID_PREFIX) {
            continue;
        }
        let mut gains = [0.0f64; 10];
        let mut ok = true;
        for (slot, raw) in gains.iter_mut().zip(cols[4..].iter()) {
            match raw.parse::<f64>() {
                Ok(value) if value.is_finite() && value.abs() <= crate::eq_profiles::EQ_GAIN_LIMIT => {
                    *slot = value;
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        let (id, model, source) = (cols[0].to_string(), cols[1].to_string(), cols[2].to_string());
        if model.trim().is_empty() || source.trim().is_empty() {
            continue;
        }
        let kind = parse_kind(cols[3]);
        let haystack = format!(
            "{}\u{1}{}\u{1}{}",
            model.to_lowercase(),
            source.to_lowercase(),
            kind_label(kind)
        );
        entries.push(AutoEqEntry {
            id,
            model,
            source,
            kind,
            gains,
            haystack,
        });
    }
    entries
}

fn catalog() -> &'static Catalog {
    static CELL: OnceLock<Catalog> = OnceLock::new();
    CELL.get_or_init(|| {
        let entries = parse_gz(DATA);
        let mut by_id: HashMap<String, usize> = HashMap::with_capacity(entries.len());
        let mut duplicates = 0usize;
        for (index, entry) in entries.iter().enumerate() {
            if by_id.insert(entry.id.clone(), index).is_some() {
                duplicates += 1;
            }
        }
        if duplicates > 0 {
            eprintln!("AutoEq 内置数据存在重复 id：{duplicates} 条");
        }
        Catalog { entries, by_id }
    })
}

/// 同一型号多来源时靠前的测量来源（与生成脚本的排序一致）。
fn source_rank(source: &str) -> u8 {
    match source {
        "oratory1990" => 0,
        "crinacle" => 1,
        "Rtings" => 2,
        "Innerfidelity" => 3,
        "Super Review" => 4,
        "Headphone.com Legacy" => 5,
        _ => 50,
    }
}

/// 内置条目的展示名：型号 + 来源，截到曲线名称上限。
pub fn display_name(entry: &AutoEqEntry) -> String {
    let suffix = format!(" · {}", entry.source);
    let full = format!("{}{suffix}", entry.model);
    if full.chars().count() <= MAX_PROFILE_NAME {
        return full;
    }
    let room = MAX_PROFILE_NAME.saturating_sub(suffix.chars().count() + 1);
    let short: String = entry.model.chars().take(room).collect();
    format!("{short}…{suffix}")
}

pub fn note(entry: &AutoEqEntry) -> String {
    format!(
        "AutoEq 内置十段曲线 · 测量来源：{}。按目标曲线生成；本机频段带宽与 AutoEq 略有差异，可另存微调。",
        entry.source
    )
}

pub fn to_profile(entry: &AutoEqEntry) -> EqProfile {
    EqProfile {
        id: entry.id.clone(),
        name: display_name(entry),
        scope: EqScope::Device,
        source: EqSource::Builtin,
        gains: entry.gains,
        device_kind: Some(entry.kind),
        match_names: Vec::new(),
        note: note(entry),
    }
}

/// 按 id 解析内置 AutoEq 曲线。
pub fn resolve(id: &str) -> Option<EqProfile> {
    if !id.starts_with(ID_PREFIX) {
        return None;
    }
    let catalog = catalog();
    let index = *catalog.by_id.get(id)?;
    Some(to_profile(&catalog.entries[index]))
}

pub struct SearchResult<'a> {
    pub total: usize,
    pub items: Vec<&'a AutoEqEntry>,
}

/// 按关键词检索型号：空格分隔的每个词都要命中（型号 / 来源 / 形态词，不分大小写）。
/// 空查询按来源优先级列出；非空时前缀命中排在前面，同分按来源优先级与名称排序。
pub fn search(query: &str, limit: Option<usize>) -> SearchResult<'static> {
    let term = query.trim().to_lowercase();
    let tokens: Vec<&str> = term.split_whitespace().filter(|t| !t.is_empty()).collect();
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let entries = &catalog().entries;
    if tokens.is_empty() {
        return SearchResult {
            total: entries.len(),
            items: entries.iter().take(limit).collect(),
        };
    }
    let mut matched: Vec<(u8, u8, &str, &AutoEqEntry)> = entries
        .iter()
        .filter(|entry| tokens.iter().all(|token| entry.haystack.contains(token)))
        .map(|entry| {
            let model = entry.model.to_lowercase();
            let rank = if model == term || model.starts_with(&term) { 0 } else { 1 };
            (rank, source_rank(&entry.source), entry.model.as_str(), entry)
        })
        .collect();
    let total = matched.len();
    matched.sort_by(|a, b| {
        (a.0, a.1, a.2.to_lowercase(), a.2)
            .cmp(&(b.0, b.1, b.2.to_lowercase(), b.2))
            .then_with(|| a.3.source.cmp(&b.3.source))
    });
    SearchResult {
        total,
        items: matched.into_iter().take(limit).map(|(_, _, _, entry)| entry).collect(),
    }
}

/// 内置 AutoEq 条目总数。
pub fn count() -> usize {
    catalog().entries.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_dataset_loads_with_unique_ids_and_valid_gains() {
        let catalog = catalog();
        assert!(catalog.entries.len() > 5000, "条目数 {}", catalog.entries.len());
        for entry in &catalog.entries {
            assert!(entry.id.starts_with(ID_PREFIX));
            assert!(entry.id.chars().count() <= 120, "id 过长 {}", entry.id);
            assert!(entry.model.chars().count() > 0);
            assert!(entry.gains.iter().all(|g| g.is_finite() && g.abs() <= 12.0));
            let profile = to_profile(entry);
            profile.validate().unwrap();
        }
        assert_eq!(catalog.by_id.len(), catalog.entries.len(), "id 必须唯一");
        assert_eq!(catalog.by_id.len(), count());
    }

    #[test]
    fn resolve_returns_device_curve_without_auto_match_keywords() {
        let profile = resolve("builtin:d:ae-oratory1990-1more-quad-driver-e9a9fb34").expect("样本条目");
        assert_eq!(profile.scope, EqScope::Device);
        assert_eq!(profile.source, EqSource::Builtin);
        assert_eq!(profile.device_kind, Some(DeviceKind::Earbuds));
        assert!(profile.match_names.is_empty());
        assert_eq!(profile.gains[0], 6.7);
        assert!(profile.note.contains("oratory1990"));
        assert!(resolve("builtin:d:ae-missing").is_none());
        assert!(resolve("builtin:d:realme-buds-t310").is_none());
        // 不参与输出设备自动匹配。
        assert!(crate::eq_profiles::match_device(&[], "1MORE Quad Driver").is_none());
    }

    #[test]
    fn search_matches_tokens_case_insensitively_and_ranks_prefix_first() {
        let result = search("hd 600", Some(10));
        assert!(result.total > 0);
        let first = result.items[0];
        assert!(first.model.to_lowercase().contains("hd 600"));
        assert!(result.items.iter().all(|e| {
            let hay = e.haystack.clone();
            hay.contains("hd") && hay.contains("600")
        }));
        // 同一型号的 oratory1990 版本应排在其他来源前面（前缀同分时靠来源优先级）。
        let all = search("sennheiser hd 650", Some(30));
        let oratory = all
            .items
            .iter()
            .position(|e| e.source == "oratory1990")
            .expect("应含 oratory1990 测量");
        assert_eq!(oratory, 0);
        // 形态词也可搜。
        assert!(search("入耳", Some(5)).total > 0);
        assert!(search("头戴", Some(5)).total > 0);
        // 限制条数生效。
        let capped = search("", Some(7));
        assert_eq!(capped.items.len(), 7);
        assert_eq!(capped.total, count());
        assert_eq!(search("", None).items.len(), DEFAULT_LIMIT);
        assert_eq!(search("", Some(9999)).items.len(), MAX_LIMIT);
        assert_eq!(search("completely-absent-xyz", None).total, 0);
    }

    #[test]
    fn dataset_is_ordered_by_source_priority() {
        let result = search("", Some(MAX_LIMIT));
        let ranks: Vec<u8> = result.items.iter().map(|e| source_rank(&e.source)).collect();
        assert!(ranks.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(result.items[0].source, "oratory1990");
    }
}
