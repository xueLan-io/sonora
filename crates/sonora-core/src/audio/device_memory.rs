//! 输出设备记忆：按设备友好名记录用户的手动选择，供新设备接入时智能切换。
//!
//! 蓝牙端点跨重连会更换端点 ID，设备友好名是唯一稳定的身份。记忆规则：
//! - 用户在设置里手动选中某设备（显式切换）→ `chosen = true`；
//! - 自动切换/恢复落到某设备只刷新 `last_used`，不改变 `chosen`。
//! 新端点接入时，`chosen` 的设备自动接管；陌生设备不切，仅提示。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 单台设备的记忆条目。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct DeviceRecord {
    /// 用户是否曾在设置里手动选中该设备。
    #[serde(default)]
    pub chosen: bool,
    /// 最近一次成为实际输出的 Unix 毫秒时间戳（0 表示从未生效）。
    #[serde(default)]
    pub last_used_ms: u64,
}

/// 设备名 → 记忆。持久化在设置库的 `device_memory` 键下。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DeviceMemory(HashMap<String, DeviceRecord>);

const SETTING_KEY: &str = "device_memory";
/// 记忆条目上限：设备数量有限，但防止枚举到噪声端点时无限增长。
const MAX_ENTRIES: usize = 32;

/// 当前 Unix 毫秒时间戳；系统时钟异常时回退 0（仅影响记忆新鲜度排序）。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

impl DeviceMemory {
    pub fn load(db: &crate::db::Db) -> Self {
        db.get_setting(SETTING_KEY)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, db: &crate::db::Db) {
        if let Ok(json) = serde_json::to_string(self) {
            let _ = db.set_setting(SETTING_KEY, &json);
        }
    }

    /// 该设备名是否曾被用户手动选中。
    pub fn is_chosen(&self, name: &str) -> bool {
        self.0
            .get(name)
            .is_some_and(|record| record.chosen)
    }

    /// 读取单台设备的记忆条目（测试断言用）。
    #[cfg(test)]
    pub fn record(&self, name: &str) -> Option<&DeviceRecord> {
        self.0.get(name)
    }

    /// 当前记忆条目数（测试断言用）。
    #[cfg(test)]
    pub(crate) fn entry_count(&self) -> usize {
        self.0.len()
    }

    /// 用户手动选中设备：置 `chosen` 并刷新使用时间。
    pub fn mark_chosen(&mut self, name: &str, now_ms: u64) {
        self.touch(name, now_ms).chosen = true;
        self.trim();
    }

    /// 设备成为实际输出（自动切换/恢复）：只刷新使用时间。
    pub fn mark_used(&mut self, name: &str, now_ms: u64) {
        if name.is_empty() {
            return;
        }
        self.touch(name, now_ms);
        self.trim();
    }

    fn touch(&mut self, name: &str, now_ms: u64) -> &mut DeviceRecord {
        let record = self
            .0
            .entry(name.to_string())
            .or_insert(DeviceRecord {
                chosen: false,
                last_used_ms: 0,
            });
        // 使用时间只前进不后退：自动恢复与手动切换交替发生时保持单调。
        record.last_used_ms = record.last_used_ms.max(now_ms);
        record
    }

    /// 超限时优先淘汰从未被选中的最旧条目。
    fn trim(&mut self) {
        while self.0.len() > MAX_ENTRIES {
            let victim = self
                .0
                .iter()
                .min_by_key(|(_, record)| (record.chosen, record.last_used_ms))
                .map(|(name, _)| name.clone());
            match victim {
                Some(name) => self.0.remove(&name),
                None => break,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory(entries: &[(&str, bool, u64)]) -> DeviceMemory {
        let mut memory = DeviceMemory::default();
        for (name, chosen, used) in entries {
            memory.0.insert(
                (*name).into(),
                DeviceRecord {
                    chosen: *chosen,
                    last_used_ms: *used,
                },
            );
        }
        memory
    }

    #[test]
    fn chosen_devices_are_recognized_by_name() {
        let memory = memory(&[("WH-1000XM5", true, 10), (" speakers ", false, 20)]);
        assert!(memory.is_chosen("WH-1000XM5"));
        assert!(!memory.is_chosen(" speakers "));
        assert!(!memory.is_chosen("未知设备"));
    }

    #[test]
    fn mark_used_never_promotes_to_chosen() {
        let mut memory = memory(&[("dac", false, 0)]);
        memory.mark_used("dac", 100);
        assert!(!memory.is_chosen("dac"));
        assert_eq!(memory.0["dac"].last_used_ms, 100);
    }

    #[test]
    fn mark_chosen_persists_choice_and_updates_time() {
        let mut memory = memory(&[("dac", false, 0)]);
        memory.mark_chosen("dac", 200);
        assert!(memory.is_chosen("dac"));
        assert_eq!(memory.0["dac"].last_used_ms, 200);
    }

    #[test]
    fn trim_drops_oldest_unchosen_first() {
        let mut memory = memory(&[
            ("kept-chosen", true, 100),
            ("old-unused", false, 10),
            // 时间戳晚于全部噪声条目：淘汰 oldest 时必须存活
            ("new-unused", false, 900),
        ]);
        for index in 0..32usize {
            memory.mark_used(&format!("noise-{index}"), 600 + index as u64);
        }
        assert!(memory.0.len() <= 33, "超出上限后必须淘汰");
        assert!(memory.is_chosen("kept-chosen"), "被选中的设备不得淘汰");
        assert!(!memory.0.contains_key("old-unused"), "最旧的未选设备先淘汰");
        assert!(memory.0.contains_key("new-unused"));
    }

    #[test]
    fn roundtrip_preserves_records() {
        let mut memory = memory(&[("耳机", true, 42)]);
        memory.mark_used("音箱", 7);
        let json = serde_json::to_string(&memory).unwrap();
        let restored: DeviceMemory = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.0["耳机"], DeviceRecord { chosen: true, last_used_ms: 42 });
        assert_eq!(restored.0["音箱"], DeviceRecord { chosen: false, last_used_ms: 7 });
    }
}
