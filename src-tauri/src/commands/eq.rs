//! EQ 曲线文件导入导出：v2 使用统一的 EqProfile 列表，兼容读取 v1 的两个 map。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::eq_profiles::{
    infer_device_kind, legacy_id, EqProfile, EqScope, EqSource, MAX_PROFILE_NAME,
};
use crate::error::{AppError, AppResult};

const APP_ID: &str = "sonora";
const FILE_KIND: &str = "eq-presets";
const FILE_VERSION: u32 = 2;
const MAX_PRESETS: usize = 200;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// v1 格式：预设名 → 十段增益。
type GainMap = HashMap<String, [f64; 10]>;

#[derive(Serialize, Deserialize)]
struct EqPresetFile {
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    version: Option<u32>,
    /// v2：统一的玩家曲线列表
    #[serde(default)]
    profiles: Vec<EqProfile>,
    /// v1 兼容字段
    #[serde(default)]
    presets: GainMap,
    /// v1 兼容字段
    #[serde(default)]
    device_profiles: GainMap,
    #[serde(default)]
    exported_at: Option<u64>,
}

/// 导入结果：调用方按 id 与现有玩家曲线合并，避免后端直接改设置造成回滚竞态。
#[derive(Serialize)]
pub struct ImportedEqPresets {
    pub profiles: Vec<EqProfile>,
}

/// 内置曲线随版本提供，不随文件走：非玩家来源或占用内置 id 的条目直接忽略，不让整份文件失败。
fn user_only(profiles: Vec<EqProfile>) -> Vec<EqProfile> {
    profiles
        .into_iter()
        .filter(|profile| profile.source == EqSource::User && !profile.id.starts_with("builtin:"))
        .collect()
}

fn validate_profiles(profiles: &[EqProfile]) -> AppResult<()> {
    if profiles.len() > MAX_PRESETS {
        return Err(AppError::Invalid(format!(
            "EQ 曲线过多（最多 {MAX_PRESETS} 条）"
        )));
    }
    let mut ids = std::collections::HashSet::new();
    for profile in profiles {
        profile.validate()?;
        if profile.name.chars().count() > MAX_PROFILE_NAME {
            return Err(AppError::Invalid(format!(
                "曲线名称不能超过 {MAX_PROFILE_NAME} 个字符"
            )));
        }
        if !ids.insert(profile.id.as_str()) {
            return Err(AppError::Invalid(format!("曲线标识重复：{}", profile.id)));
        }
    }
    Ok(())
}

/// 把 v1 的两个 map 转成玩家曲线。
fn legacy_profiles(file: &EqPresetFile) -> Vec<EqProfile> {
    let mut result = Vec::new();
    for (name, gains) in &file.presets {
        result.push(EqProfile {
            id: legacy_id(EqScope::Universal, name),
            name: name.clone(),
            scope: EqScope::Universal,
            source: EqSource::User,
            gains: *gains,
            device_kind: None,
            match_names: Vec::new(),
            note: String::new(),
        });
    }
    for (name, gains) in &file.device_profiles {
        result.push(EqProfile {
            id: legacy_id(EqScope::Device, name),
            name: name.clone(),
            scope: EqScope::Device,
            source: EqSource::User,
            gains: *gains,
            device_kind: Some(infer_device_kind(name)),
            match_names: Vec::new(),
            note: String::new(),
        });
    }
    result
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

/// AutoEq 搜索命中：一次搜索只回名称/来源/类型/十段增益，不把全量型号塞进目录。
#[derive(Serialize)]
pub struct AutoEqHit {
    pub id: String,
    /// 展示名（型号 · 来源），与套用后的曲线名称一致。
    pub name: String,
    pub model: String,
    pub source: String,
    pub kind: crate::eq_profiles::DeviceKind,
    pub gains: [f64; 10],
    pub note: String,
}

#[derive(Serialize)]
pub struct AutoEqSearchResult {
    /// 命中总数（不受 limit 截断）。
    pub total: usize,
    pub items: Vec<AutoEqHit>,
}

/// 搜索内置 AutoEq 十段曲线；空查询返回按来源优先级的起始列表。
#[tauri::command]
pub fn eq_autoeq_search(query: Option<String>, limit: Option<usize>) -> AutoEqSearchResult {
    let result = crate::eq_autoeq::search(query.as_deref().unwrap_or_default(), limit);
    AutoEqSearchResult {
        total: result.total,
        items: result
            .items
            .into_iter()
            .map(|entry| AutoEqHit {
                id: entry.id.clone(),
                name: crate::eq_autoeq::display_name(entry),
                model: entry.model.clone(),
                source: entry.source.clone(),
                kind: entry.kind,
                gains: entry.gains,
                note: crate::eq_autoeq::note(entry),
            })
            .collect(),
    }
}

/// 按 id 取内置 AutoEq 曲线（用于下拉里显示当前生效的 AutoEq 曲线）。
#[tauri::command]
pub fn eq_autoeq_profile(id: String) -> Option<EqProfile> {
    crate::eq_autoeq::resolve(&id)
}

#[tauri::command]
pub async fn export_eq_presets(
    state: State<'_, crate::state::AppState>,
    profiles: Vec<EqProfile>,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let profiles = user_only(profiles);
    validate_profiles(&profiles)?;
    if profiles.is_empty() {
        return Err(AppError::Invalid("没有可导出的自定义曲线".into()));
    }
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::EQ_PRESETS);
    tauri::async_runtime::spawn_blocking(move || {
        let file = EqPresetFile {
            app: Some(APP_ID.into()),
            kind: Some(FILE_KIND.into()),
            version: Some(FILE_VERSION),
            profiles,
            presets: HashMap::new(),
            device_profiles: HashMap::new(),
            exported_at: Some(now_ms()),
        };
        let bytes = serde_json::to_vec_pretty(&file).map_err(|e| AppError::Other(e.to_string()))?;
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("导出 EQ 曲线")
            .set_file_name("sonora-eq-profiles.json")
            .add_filter("EQ 曲线", &["json"])
            .save_file()
        else {
            return Ok(None);
        };
        std::fs::write(&path, bytes)?;
        crate::dialog_dirs::remember(&db, &purpose, &path);
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn import_eq_presets(
    state: State<'_, crate::state::AppState>,
    purpose: Option<String>,
) -> AppResult<Option<ImportedEqPresets>> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::EQ_PRESETS);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("导入 EQ 曲线")
            .add_filter("EQ 曲线", &["json"])
            .pick_file()
        else {
            return Ok(None);
        };
        crate::dialog_dirs::remember(&db, &purpose, &path);
        if std::fs::metadata(&path)?.len() > MAX_FILE_BYTES {
            return Err(AppError::Invalid("预设文件过大（最多 2 MB）".into()));
        }
        let bytes = std::fs::read(&path)?;
        let file: EqPresetFile = serde_json::from_slice(&bytes)
            .map_err(|e| AppError::Invalid(format!("预设文件格式错误：{e}")))?;
        if file.app.as_deref().is_some_and(|app| app != APP_ID)
            || file.kind.as_deref().is_some_and(|kind| kind != FILE_KIND)
        {
            return Err(AppError::Invalid("不是声屿 EQ 曲线文件".into()));
        }
        if file.version.is_some_and(|version| version > FILE_VERSION) {
            return Err(AppError::Invalid(
                "预设文件版本过新，请升级声屿后重试".into(),
            ));
        }
        let mut profiles = user_only(file.profiles.clone());
        profiles.extend(legacy_profiles(&file));
        validate_profiles(&profiles)?;
        if profiles.is_empty() {
            return Err(AppError::Invalid("预设文件里没有可导入的内容".into()));
        }
        Ok(Some(ImportedEqPresets { profiles }))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_profile(id: &str, name: &str, scope: EqScope) -> EqProfile {
        EqProfile {
            id: id.into(),
            name: name.into(),
            scope,
            source: EqSource::User,
            gains: [0.0, 3.0, 4.0, 1.0, 0.0, 0.0, -1.0, -2.0, -2.0, -3.0],
            device_kind: if scope == EqScope::Device {
                Some(crate::eq_profiles::DeviceKind::Headphones)
            } else {
                None
            },
            match_names: Vec::new(),
            note: String::new(),
        }
    }

    #[test]
    fn v2_roundtrip_and_validation() {
        let profiles = vec![
            user_profile("user:u:1", "我的低音", EqScope::Universal),
            user_profile("user:d:2", "我的耳机", EqScope::Device),
        ];
        let file = EqPresetFile {
            app: Some(APP_ID.into()),
            kind: Some(FILE_KIND.into()),
            version: Some(FILE_VERSION),
            profiles: profiles.clone(),
            presets: HashMap::new(),
            device_profiles: HashMap::new(),
            exported_at: Some(123),
        };
        let json = serde_json::to_vec_pretty(&file).unwrap();
        let restored: EqPresetFile = serde_json::from_slice(&json).unwrap();
        assert_eq!(restored.profiles, profiles);
        validate_profiles(&restored.profiles).unwrap();

        let mut bad = profiles.clone();
        bad[0].gains[0] = 99.0;
        assert!(validate_profiles(&bad).is_err());
    }

    #[test]
    fn builtin_entries_are_ignored_instead_of_failing_the_whole_file() {
        let mut builtin = user_profile("builtin:d:0", "内置设备曲线", EqScope::Device);
        builtin.source = EqSource::Builtin;
        // 来源标成玩家、却占用内置 id 的条目同样不收：解析时会被内置曲线遮住，存了也用不上。
        let impostor = user_profile("builtin:u:pop", "冒名", EqScope::Universal);
        let mine = user_profile("user:u:1", "我的低音", EqScope::Universal);
        assert_eq!(user_only(vec![builtin, impostor, mine.clone()]), vec![mine]);
        assert!(user_only(Vec::new()).is_empty());
    }

    #[test]
    fn v1_maps_are_converted_to_user_profiles() {
        let mut file = EqPresetFile {
            app: Some(APP_ID.into()),
            kind: Some(FILE_KIND.into()),
            version: Some(1),
            profiles: Vec::new(),
            presets: HashMap::new(),
            device_profiles: HashMap::new(),
            exported_at: None,
        };
        file.presets.insert("我的预设".into(), [1.0; 10]);
        file.device_profiles.insert("AirPods Pro".into(), [2.0; 10]);
        let profiles = legacy_profiles(&file);
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].id, "user:u:我的预设");
        assert_eq!(profiles[1].id, "user:d:AirPods Pro");
        assert_eq!(
            profiles[1].device_kind,
            Some(crate::eq_profiles::DeviceKind::Earbuds)
        );
        validate_profiles(&profiles).unwrap();
    }
}
