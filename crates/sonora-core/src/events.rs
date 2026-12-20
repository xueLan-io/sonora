//! 事件投递层：把内核与具体 UI 框架解耦。
//!
//! Tauri 版由 `AppHandle` 实现（`emit` / `emit_to`），Slint 版由 UI 线程队列实现。
//! 内核模块只认 [`Sink`]，绝不直接依赖任何窗口/事件循环类型。

use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

/// 事件接收器：可克隆、可跨线程。
#[derive(Clone)]
pub struct Sink(Arc<dyn Fn(&str, Option<&str>, Value) + Send + Sync>);

impl Sink {
    /// `f(event, target, payload)`；`target` 为 None 表示全局广播。
    pub fn new(f: impl Fn(&str, Option<&str>, Value) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }

    /// 丢弃所有事件（测试 / 无头场景）。
    pub fn null() -> Self {
        Self(Arc::new(|_, _, _| {}))
    }

    pub fn emit(&self, event: &str, payload: impl Serialize) {
        let value = serde_json::to_value(payload).unwrap_or(Value::Null);
        (self.0)(event, None, value);
    }

    pub fn emit_to(&self, target: &str, event: &str, payload: impl Serialize) {
        let value = serde_json::to_value(payload).unwrap_or(Value::Null);
        (self.0)(event, Some(target), value);
    }
}

impl std::fmt::Debug for Sink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sink")
    }
}
