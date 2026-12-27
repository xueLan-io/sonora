//! EQ 曲线的数据模型：通用/设备 × 内置/玩家 四类曲线共用同一结构。
//! 内置曲线由代码提供，玩家曲线存在设置里；两者用稳定的 id 区分。

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};

/// 所有增益的唯一下限/上限：UI、校验、DSP 入口都引用这里。
pub const EQ_GAIN_LIMIT: f64 = 12.0;
pub const MAX_PROFILE_NAME: usize = 80;
const MAX_MATCH_NAMES: usize = 16;
const MAX_NOTE_LEN: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EqScope {
    Universal,
    Device,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EqSource {
    Builtin,
    User,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Earbuds,
    Headphones,
    Speaker,
    Dac,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqProfile {
    /// 稳定标识，不用名称做键：重命名不会破坏 active_eq 引用。
    /// 形如 builtin:u:pop / builtin:d:xxx / user:u:<uuid> / user:d:<uuid>
    pub id: String,
    pub name: String,
    pub scope: EqScope,
    pub source: EqSource,
    pub gains: [f64; 10],
    /// 设备曲线外形；通用曲线为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<DeviceKind>,
    /// 输出设备名关键词（大小写不敏感）；为空表示不参与自动匹配。
    #[serde(default)]
    pub match_names: Vec<String>,
    #[serde(default)]
    pub note: String,
}

impl EqProfile {
    pub fn validate(&self) -> AppResult<()> {
        if self.id.trim().is_empty() || self.id.chars().count() > 120 {
            return Err(AppError::Invalid("EQ 曲线标识无效".into()));
        }
        let name = self.name.trim();
        if name.is_empty() || name.chars().count() > MAX_PROFILE_NAME {
            return Err(AppError::Invalid(format!(
                "EQ 曲线名称不能为空且不超过 {MAX_PROFILE_NAME} 个字符"
            )));
        }
        if self.gains.iter().any(|g| {
            !g.is_finite() || !(-EQ_GAIN_LIMIT..=EQ_GAIN_LIMIT).contains(g)
        }) {
            return Err(AppError::Invalid(format!(
                "EQ 曲线「{}」的增益必须在 −{EQ_GAIN_LIMIT:.0} 到 +{EQ_GAIN_LIMIT:.0} dB 之间",
                self.name
            )));
        }
        if self.match_names.len() > MAX_MATCH_NAMES {
            return Err(AppError::Invalid("设备匹配关键词过多".into()));
        }
        if self.match_names.iter().any(|item| {
            item.trim().is_empty() || item.chars().count() > MAX_PROFILE_NAME
        }) {
            return Err(AppError::Invalid("设备匹配关键词不能为空且过长".into()));
        }
        if self.note.chars().count() > MAX_NOTE_LEN {
            return Err(AppError::Invalid("EQ 曲线备注过长".into()));
        }
        Ok(())
    }
}

/// 内置曲线目录。设备曲线见 `BUILTIN_DEVICE_SPECS`。
#[derive(Serialize)]
pub struct EqCatalog {
    pub universal: Vec<EqProfile>,
    pub device: Vec<EqProfile>,
}

/// 内置设备曲线：按机型出的校正曲线在前，通用起点在后。
///
/// 依据是公开的听感评价与该类器件的常见倾向——这几款都没有公开的实验室实测，
/// 所以只做中等幅度的校正，备注里写明要按听感微调。通用起点曲线的匹配关键词为空：
/// 不参与自动匹配，只供手动选用或另存。
///
/// (id 片段, 名称, 外形, 匹配关键词（输出设备名包含即命中）, 十段增益 dB, 备注)
const BUILTIN_DEVICE_SPECS: &[(&str, &str, DeviceKind, &[&str], [f64; 10], &str)] = &[
    (
        "realme-buds-t310",
        "realme Buds T310",
        DeviceKind::Earbuds,
        &["T310"],
        [-1.0, -3.0, -4.0, -2.0, 0.5, 1.5, 2.0, 1.5, 0.0, 1.5],
        "按公开评价的低频偏多走向校正：收敛 60–250 Hz 的浑厚，补回人声与清晰度。没有实验室实测，请按听感微调。",
    ),
    (
        "sennheiser-hd-400u",
        "森海塞尔 HD 400U",
        DeviceKind::Headphones,
        // USB-C 声卡的名字有带空格、不带空格、带连字符三种写法
        &["HD 400U", "HD400U", "HD-400U"],
        [-0.5, -2.0, -2.5, -1.5, 0.0, 0.5, 1.0, 1.5, 1.5, 2.5],
        "按公开评价的偏暖、中低频偏厚、高频偏保守走向校正：减轻厚度与拥挤，补足高频。没有实验室实测，请按听感微调。",
    ),
    (
        "earbuds",
        "入耳式耳机 · 起点",
        DeviceKind::Earbuds,
        &[],
        [-1.0, -2.0, -2.5, -1.0, 0.5, 1.0, 1.5, 1.5, 1.0, 1.5],
        "通用起点，仅供参考：按听感微调后另存为我的曲线。",
    ),
    (
        "headphones",
        "头戴式耳机 · 起点",
        DeviceKind::Headphones,
        &[],
        [-0.5, -1.5, -1.5, -0.5, 0.5, 1.0, 1.0, 1.0, 1.5, 2.0],
        "通用起点，仅供参考：按听感微调后另存为我的曲线。",
    ),
    (
        "speaker",
        "音箱 · 起点",
        DeviceKind::Speaker,
        &[],
        [-1.0, -1.5, -2.0, -1.0, 0.0, 0.5, 1.0, 1.0, 0.5, 0.0],
        "通用起点，仅供参考：按听感微调后另存为我的曲线。",
    ),
    (
        "dac",
        "解码 / 耳放 · 起点",
        DeviceKind::Dac,
        &[],
        [0.0, 0.0, 0.0, 0.0, 0.5, 0.5, 1.0, 1.0, 0.5, 0.0],
        "通用起点，仅供参考：按听感微调后另存为我的曲线。",
    ),
];

/// 内置通用曲线的 id 片段，与 `EQ_PRESETS` 顺序一一对应。
const BUILTIN_UNIVERSAL_SLUGS: &[&str] = &[
    "flat",
    "pop",
    "rock",
    "jazz",
    "classical",
    "vocal",
    "bass-boost",
    "treble-boost",
    "headphones",
];

pub fn builtin_catalog() -> EqCatalog {
    let universal = crate::audio::eq::EQ_PRESETS
        .iter()
        .zip(BUILTIN_UNIVERSAL_SLUGS.iter())
        .map(|((name, gains), slug)| EqProfile {
            id: format!("builtin:u:{slug}"),
            name: (*name).to_string(),
            scope: EqScope::Universal,
            source: EqSource::Builtin,
            gains: *gains,
            device_kind: None,
            match_names: Vec::new(),
            note: String::new(),
        })
        .collect();
    // id 用机型的稳定片段而不是序号：以后增删曲线时，已保存的 active_eq 引用不会指到别的曲线上。
    let device = BUILTIN_DEVICE_SPECS
        .iter()
        .map(|(slug, name, kind, matches, gains, note)| EqProfile {
            id: format!("builtin:d:{slug}"),
            name: (*name).to_string(),
            scope: EqScope::Device,
            source: EqSource::Builtin,
            gains: *gains,
            device_kind: Some(*kind),
            match_names: matches.iter().map(|m| (*m).to_string()).collect(),
            note: (*note).to_string(),
        })
        .collect();
    EqCatalog { universal, device }
}

/// 按 id 解析曲线：内置在前，玩家曲线在后，玩家同名 id 不会被内置覆盖（id 命名空间隔离）。
pub fn resolve(id: &str, user_profiles: &[EqProfile]) -> Option<EqProfile> {
    let catalog = builtin_catalog();
    catalog
        .universal
        .into_iter()
        .chain(catalog.device)
        .find(|p| p.id == id)
        .or_else(|| crate::eq_autoeq::resolve(id))
        .or_else(|| user_profiles.iter().find(|p| p.id == id).cloned())
}

/// 一组生效中的 EQ 选择：十段增益 + 当前曲线 id（None = 手动自定义）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqSelection {
    pub gains: [f64; 10],
    #[serde(default)]
    pub active_eq: Option<String>,
}

/// 为输出设备挑选曲线：只看带关键词的设备曲线，玩家优先于内置，同级取命中关键词最长者。
/// 并列时先出现的胜出；没有命中返回 None。
pub fn match_device(user_profiles: &[EqProfile], device: &str) -> Option<EqProfile> {
    let builtin = builtin_catalog()
        .device
        .into_iter()
        .map(|profile| (0u8, profile));
    let user = user_profiles
        .iter()
        .filter(|profile| profile.scope == EqScope::Device)
        .cloned()
        .map(|profile| (1u8, profile));
    pick_device_curve(builtin.chain(user), device)
}

/// `rank` 越大优先级越高（玩家 1 > 内置 0）；同级比较命中关键词的长度。
fn pick_device_curve(candidates: impl Iterator<Item = (u8, EqProfile)>, device: &str) -> Option<EqProfile> {
    let haystack = device.trim().to_lowercase();
    if haystack.is_empty() {
        return None;
    }
    let best_keyword = |profile: &EqProfile| -> Option<usize> {
        profile
            .match_names
            .iter()
            .filter_map(|keyword| {
                let keyword = keyword.trim().to_lowercase();
                haystack
                    .contains(&keyword)
                    .then(|| keyword.chars().count())
            })
            .max()
    };
    let mut best: Option<(u8, usize, EqProfile)> = None;
    for (rank, profile) in candidates {
        let Some(len) = best_keyword(&profile) else {
            continue;
        };
        let better = best
            .as_ref()
            .is_none_or(|(best_rank, best_len, _)| rank > *best_rank || len > *best_len);
        if better {
            best = Some((rank, len, profile));
        }
    }
    best.map(|(_, _, profile)| profile)
}

/// 输出设备变化后的 EQ 决策。纯函数：引擎与测试共用，不读不写设置。
#[derive(Clone, Debug, PartialEq)]
pub enum DeviceEqDecision {
    /// 不改动：自动匹配关闭、没有命中，或命中的曲线已经生效。
    Keep,
    /// 命中设备曲线：写入 eq + active_eq。
    Apply(EqProfile),
    /// 没有命中，而当前生效的是设备曲线：恢复套用前的通用选择。
    Restore(EqSelection),
}

/// 设备曲线只在匹配的设备上生效：未命中时把之前被它顶掉的通用选择换回来。
/// 用户在设备曲线上手动改选了通用曲线后，当前生效的不再是设备曲线，就不会被恢复覆盖。
pub fn decide_device_eq(
    auto_match: bool,
    current_gains: [f64; 10],
    current_eq: Option<&str>,
    restore: Option<&EqSelection>,
    user_profiles: &[EqProfile],
    device: &str,
) -> DeviceEqDecision {
    if !auto_match {
        return DeviceEqDecision::Keep;
    }
    let on_device_curve = current_eq
        .and_then(|id| resolve(id, user_profiles))
        .is_some_and(|profile| profile.scope == EqScope::Device);
    match match_device(user_profiles, device) {
        Some(profile) => {
            let already_applied =
                current_eq == Some(profile.id.as_str()) && profile.gains == current_gains;
            if already_applied {
                DeviceEqDecision::Keep
            } else {
                DeviceEqDecision::Apply(profile)
            }
        }
        None => match (on_device_curve, restore) {
            (true, Some(selection))
                if selection.gains != current_gains
                    || selection.active_eq.as_deref() != current_eq =>
            {
                DeviceEqDecision::Restore(selection.clone())
            }
            _ => DeviceEqDecision::Keep,
        },
    }
}

/// 旧配置里没有类型字段，从名称推断（与前端 deviceKind 的规则保持一致）。
pub fn infer_device_kind(name: &str) -> DeviceKind {
    let s = name.to_lowercase();
    if ["airpod", "tws", "bud", "耳塞", "耳机套"]
        .iter()
        .any(|k| s.contains(k))
    {
        return DeviceKind::Earbuds;
    }
    if ["headphone", "耳机", "耳麦"].iter().any(|k| s.contains(k)) {
        return DeviceKind::Headphones;
    }
    if ["speaker", "soundbar", "音箱", "音响", "扬声器"]
        .iter()
        .any(|k| s.contains(k))
    {
        return DeviceKind::Speaker;
    }
    if ["dac", "解码", "耳放", "声卡", "interface"]
        .iter()
        .any(|k| s.contains(k))
    {
        return DeviceKind::Dac;
    }
    DeviceKind::Headphones
}

/// 旧 map 迁移时使用的 id：名称在旧 map 里唯一。
pub fn legacy_id(scope: EqScope, name: &str) -> String {
    let kind = match scope {
        EqScope::Universal => "u",
        EqScope::Device => "d",
    };
    format!("user:{kind}:{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_universal_ids_are_stable_and_unique() {
        let catalog = builtin_catalog();
        assert_eq!(catalog.universal.len(), crate::audio::eq::EQ_PRESETS.len());
        let ids: std::collections::HashSet<_> = catalog.universal.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids.len(), catalog.universal.len());
        assert!(resolve("builtin:u:pop", &[]).is_some());
        assert!(resolve("builtin:u:missing", &[]).is_none());
    }

    #[test]
    fn profile_validation_covers_gain_and_text_limits() {
        let mut profile = EqProfile {
            id: "user:u:1".into(),
            name: "我的曲线".into(),
            scope: EqScope::Universal,
            source: EqSource::User,
            gains: [0.0; 10],
            device_kind: None,
            match_names: vec![],
            note: String::new(),
        };
        profile.validate().unwrap();
        profile.gains[3] = EQ_GAIN_LIMIT + 0.1;
        assert!(profile.validate().is_err());
        profile.gains[3] = f64::NAN;
        assert!(profile.validate().is_err());
        profile.gains[3] = 0.0;
        profile.name.clear();
        assert!(profile.validate().is_err());
    }

    fn profile_of(id: &str, name: &str, scope: EqScope, keywords: &[&str], source: EqSource) -> EqProfile {
        EqProfile {
            id: id.into(),
            name: name.into(),
            scope,
            source,
            gains: [1.0; 10],
            device_kind: Some(DeviceKind::Earbuds),
            match_names: keywords.iter().map(|k| k.to_string()).collect(),
            note: String::new(),
        }
    }

    fn device_profile(id: &str, name: &str, keywords: &[&str], source: EqSource) -> EqProfile {
        profile_of(id, name, EqScope::Device, keywords, source)
    }

    #[test]
    fn device_matching_prefers_user_then_longest_keyword_case_insensitively() {
        let profiles = vec![
            device_profile("user:d:1", "耳机", &["耳机"], EqSource::User),
            device_profile("user:d:2", "索尼耳机", &["SONY", "耳机"], EqSource::User),
            profile_of("user:u:3", "通用曲线", EqScope::Universal, &["speaker"], EqSource::User),
        ];
        // 同级取命中关键词最长者："sony" 比 "耳机" 更具体（比较不分大小写）。
        assert_eq!(
            match_device(&profiles, "WH-1000XM5 Sony Headphones 耳机")
                .map(|p| p.id)
                .as_deref(),
            Some("user:d:2")
        );
        // 只命中"耳机"时取带该关键词的玩家曲线（并列时先出现者胜出）。
        assert_eq!(
            match_device(&profiles, "蓝牙耳机").map(|p| p.id).as_deref(),
            Some("user:d:1")
        );
        // 通用曲线不参与设备匹配；空设备名不匹配。
        assert!(match_device(&profiles, "Bluetooth Speaker").is_none());
        assert!(match_device(&profiles, "  ").is_none());
    }

    #[test]
    fn user_device_curves_outrank_builtin_ones_even_with_shorter_keywords() {
        let builtin = device_profile("builtin:d:0", "内置耳机曲线", &["pro", "耳机"], EqSource::Builtin);
        let user = device_profile("user:d:9", "我的 AirPods", &["airpods"], EqSource::User);
        let pick = |device: &str| {
            pick_device_curve(
                [(0u8, builtin.clone()), (1u8, user.clone())].into_iter(),
                device,
            )
            .map(|p| p.id)
        };
        // 两条都命中：玩家曲线优先，哪怕内置的关键词更长。
        assert_eq!(pick("AirPods Pro 耳机").as_deref(), Some("user:d:9"));
        // 玩家曲线没命中时才轮到内置。
        assert_eq!(pick("某款 Pro 耳机").as_deref(), Some("builtin:d:0"));
        assert!(pick("显示器").is_none());
    }

    #[test]
    fn builtin_device_curves_use_stable_ids_and_named_models_match_their_devices() {
        let catalog = builtin_catalog();
        assert_eq!(catalog.device.len(), BUILTIN_DEVICE_SPECS.len());
        let mut ids = std::collections::HashSet::new();
        for profile in &catalog.device {
            profile.validate().unwrap();
            assert!(ids.insert(profile.id.as_str()), "曲线 id 重复：{}", profile.id);
            // 不能是纯序号：增删曲线后已保存的引用会指到别的曲线上。
            assert!(!profile.id["builtin:d:".len()..].chars().all(|c| c.is_ascii_digit()));
            // 与界面的 0.5 dB 步长对齐，滑杆才能原样显示。
            assert!(profile.gains.iter().all(|g| (g * 2.0 - (g * 2.0).round()).abs() < 1e-9));
            assert!(!profile.note.is_empty(), "内置设备曲线要写明依据：{}", profile.name);
        }

        let no_user_curves: Vec<EqProfile> = Vec::new();
        let t310 = match_device(&no_user_curves, "耳机 (realme Buds T310 Stereo)")
            .expect("T310 应按输出设备名命中自己的曲线");
        assert_eq!(t310.id, "builtin:d:realme-buds-t310");
        assert_eq!(t310.device_kind, Some(DeviceKind::Earbuds));
        for name in ["扬声器 (Sennheiser HD 400U)", "HD400U", "HD-400U"] {
            assert_eq!(
                match_device(&no_user_curves, name).map(|p| p.id).as_deref(),
                Some("builtin:d:sennheiser-hd-400u"),
                "{name}"
            );
        }
        // 通用起点曲线不参与自动匹配。
        for name in ["Generic Speakers", "显示器", "解码器"] {
            assert!(match_device(&no_user_curves, name).is_none(), "{name}");
        }

        // 玩家为同一台设备另存了曲线后，自动套用的是玩家那条。
        let mine = device_profile("user:d:mine", "我的 T310", &["T310"], EqSource::User);
        assert_eq!(
            match_device(&[mine], "耳机 (realme Buds T310 Stereo)").map(|p| p.id).as_deref(),
            Some("user:d:mine")
        );
    }

    #[test]
    fn device_decision_applies_restores_or_keeps() {
        let airpods = device_profile("user:d:1", "AirPods 曲线", &["airpods"], EqSource::User);
        let speaker = device_profile("user:d:2", "音箱曲线", &["speaker"], EqSource::User);
        let universal = EqProfile {
            id: "user:u:0".into(),
            name: "我的通用".into(),
            scope: EqScope::Universal,
            source: EqSource::User,
            gains: [2.0; 10],
            device_kind: None,
            match_names: Vec::new(),
            note: String::new(),
        };
        let profiles = vec![airpods.clone(), speaker.clone(), universal.clone()];
        let custom = EqSelection {
            gains: [3.0; 10],
            active_eq: None,
        };

        // 关闭自动匹配：任何设备都不改动。
        assert_eq!(
            decide_device_eq(false, custom.gains, None, None, &profiles, "AirPods Pro"),
            DeviceEqDecision::Keep
        );
        // 命中：当前是通用/自定义时套用设备曲线。
        assert_eq!(
            decide_device_eq(true, custom.gains, None, None, &profiles, "AirPods Pro"),
            DeviceEqDecision::Apply(airpods.clone())
        );
        // 命中且已生效：不重复写入。
        assert_eq!(
            decide_device_eq(true, airpods.gains, Some(&airpods.id), Some(&custom), &profiles, "AirPods Pro"),
            DeviceEqDecision::Keep
        );
        // 命中但手动拖过滑杆：下次换设备仍允许自动套用。
        let mut tweaked = airpods.gains;
        tweaked[0] = 4.0;
        assert_eq!(
            decide_device_eq(true, tweaked, Some(&airpods.id), Some(&custom), &profiles, "AirPods Pro"),
            DeviceEqDecision::Apply(airpods.clone())
        );
        // 未命中：当前生效的是设备曲线且留有通用选择 → 恢复。
        assert_eq!(
            decide_device_eq(true, airpods.gains, Some(&airpods.id), Some(&custom), &profiles, "显示器"),
            DeviceEqDecision::Restore(custom.clone())
        );
        // 设备 → 设备：换成另一条设备曲线，而不是恢复通用选择。
        assert_eq!(
            decide_device_eq(true, airpods.gains, Some(&airpods.id), Some(&custom), &profiles, "USB Speaker"),
            DeviceEqDecision::Apply(speaker.clone())
        );
        // 未命中且用户已手动改选通用曲线：尊重手动选择。
        assert_eq!(
            decide_device_eq(true, universal.gains, Some(&universal.id), None, &profiles, "显示器"),
            DeviceEqDecision::Keep
        );
        // 未命中、在设备曲线上但没有可恢复的通用选择（手动"连接并应用"）：保持。
        assert_eq!(
            decide_device_eq(true, airpods.gains, Some(&airpods.id), None, &profiles, "显示器"),
            DeviceEqDecision::Keep
        );
    }

    #[test]
    fn legacy_migration_infers_device_kind() {
        assert_eq!(infer_device_kind("AirPods Pro"), DeviceKind::Earbuds);
        assert_eq!(infer_device_kind("我的 DAC"), DeviceKind::Dac);
        assert_eq!(infer_device_kind("未知设备"), DeviceKind::Headphones);
        assert_eq!(legacy_id(EqScope::Device, "客厅音箱"), "user:d:客厅音箱");
    }
}
