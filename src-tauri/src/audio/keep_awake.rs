//! 播放期间阻止系统休眠与息屏（`SetThreadExecutionState`）。
//!
//! 引擎在状态广播时同步：播放（含 MV/试听占用音频）置
//! `ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED`；暂停与退出恢复
//! `ES_CONTINUOUS`。状态闸只在变化时调用平台 API，250ms 心跳不产生系统调用。
//! 要求绑定在调用线程上，引擎线程随应用退出终止时会自动失效，此处仍显式恢复。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// 平台无关的状态闸：仅在状态变化时调用钩子（幂等）。
pub struct KeepAwakeGate {
    current: bool,
}
impl KeepAwakeGate {
    pub fn new() -> Self {
        Self { current: false }
    }
    pub fn current(&self) -> bool {
        self.current
    }
    pub fn sync(&mut self, keep: bool, apply: &mut dyn FnMut(bool)) {
        if self.current == keep {
            return;
        }
        self.current = keep;
        apply(keep);
    }
}

static GATE: Mutex<KeepAwakeGate> = Mutex::new(KeepAwakeGate { current: false });
static LAST_ERROR: AtomicBool = AtomicBool::new(false);

/// 播放状态变化时调用；重复同步同一状态不会触发系统调用。
pub fn set_keep_awake(keep: bool) {
    let mut gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
    gate.sync(keep, &mut platform_apply);
}

/// 当前是否处于阻止休眠状态（诊断用）。
pub fn keeping_awake() -> bool {
    GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .current()
}

#[cfg(windows)]
fn platform_apply(keep: bool) {
    use windows::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };
    let flags = if keep {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // 返回 0 表示调用失败；记录标志供诊断，不影响播放。
    let result = unsafe { SetThreadExecutionState(flags) };
    LAST_ERROR.store(result.0 == 0, Ordering::Release);
}

#[cfg(not(windows))]
fn platform_apply(_keep: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_awake_gate_syncs_platform_only_on_transitions() {
        let mut gate = KeepAwakeGate::new();
        assert!(!gate.current());
        let mut calls = Vec::new();
        gate.sync(true, &mut |keep| calls.push(keep));
        assert!(gate.current());
        gate.sync(true, &mut |keep| calls.push(keep));
        assert_eq!(calls, vec![true], "重复同步不得触发平台调用");
        gate.sync(false, &mut |keep| calls.push(keep));
        gate.sync(false, &mut |keep| calls.push(keep));
        assert_eq!(calls, vec![true, false], "恢复同样只在变化时调用");
        assert!(!gate.current());
    }

    #[cfg(windows)]
    #[test]
    fn platform_keep_awake_roundtrip_through_real_api() {
        // 引擎测试并行触发 set_keep_awake，读取必须在同一把锁内完成才无竞态
        let set_and_read = |keep: bool| {
            let mut gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
            gate.sync(keep, &mut platform_apply);
            gate.current()
        };
        assert!(set_and_read(true));
        assert!(!set_and_read(false));
        assert!(!LAST_ERROR.load(Ordering::Acquire), "SetThreadExecutionState 不应失败");
    }
}
