//! Per-device-session counters. The render path updates atomics only.
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Instant;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static CURRENT: Mutex<Option<Arc<OutputStats>>> = Mutex::new(None);

#[derive(Debug)]
pub struct OutputError {
    pub session_id: u64,
    pub message: String,
}

pub struct OutputStats {
    pub id: u64,
    started: Instant,
    pub callbacks: AtomicU64,
    pub last_callback_us: AtomicU64,
    pub max_interval_us: AtomicU64,
    pub max_render_us: AtomicU64,
    pub max_pack_us: AtomicU64,
    pub max_buffer_hold_us: AtomicU64,
    pub max_event_interval_us: AtomicU64,
    pub late_events: AtomicU64,
    pub device_frames: AtomicU64,
    pub data_frames: AtomicU64,
    pub missing_frames: AtomicU64,
    pub underrun_blocks: AtomicU64,
    pub min_available_frames: AtomicU64,
    details: Mutex<Value>,
}
impl OutputStats {
    pub fn new(device: Option<&str>, exclusive: bool) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            started: Instant::now(),
            callbacks: AtomicU64::new(0),
            last_callback_us: AtomicU64::new(0),
            max_interval_us: AtomicU64::new(0),
            max_render_us: AtomicU64::new(0),
            max_pack_us: AtomicU64::new(0),
            max_buffer_hold_us: AtomicU64::new(0),
            max_event_interval_us: AtomicU64::new(0),
            late_events: AtomicU64::new(0),
            device_frames: AtomicU64::new(0),
            data_frames: AtomicU64::new(0),
            missing_frames: AtomicU64::new(0),
            underrun_blocks: AtomicU64::new(0),
            min_available_frames: AtomicU64::new(u64::MAX),
            details: Mutex::new(
                json!({"device":device,"requested_mode":if exclusive {"wasapi-exclusive"} else {"shared"},"mode":null,"state":"opening","error":null,"sample_rate":48000,"channels":2}),
            ),
        })
    }
    pub fn publish(self: &Arc<Self>) {
        *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.clone());
    }
    pub fn update(&self, patch: Value) {
        let mut details = self.details.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(fields) = patch.as_object() {
            for (key, value) in fields {
                details[key] = value.clone();
            }
        }
    }
    pub fn fail(&self, error: &str) {
        self.update(json!({"state":"unavailable","mode":null,"error":error}));
    }
    pub fn callback(&self, frames: usize, render_us: u64, expected_us: u64) {
        let now = self.started.elapsed().as_micros() as u64;
        let previous = self.last_callback_us.swap(now, Ordering::Relaxed);
        if previous > 0 {
            let interval = now.saturating_sub(previous);
            self.max_interval_us.fetch_max(interval, Ordering::Relaxed);
            // A scheduling observation, not a hardware-underrun measurement.
            if expected_us > 0 && interval > expected_us * 3 / 2 {
                self.late_events.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.max_render_us.fetch_max(render_us, Ordering::Relaxed);
        self.device_frames
            .fetch_add(frames as u64, Ordering::Relaxed);
        self.callbacks.fetch_add(1, Ordering::Relaxed);
    }
    pub fn snapshot(&self) -> Value {
        let mut out = self
            .details
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let age = if self.callbacks.load(Ordering::Relaxed) == 0 {
            None
        } else {
            Some(
                (self.started.elapsed().as_micros() as u64)
                    .saturating_sub(self.last_callback_us.load(Ordering::Relaxed))
                    / 1000,
            )
        };
        out["session_id"] = json!(self.id);
        out["callback_age_ms"] = json!(age);
        out["callback_recent"] = json!(age.is_some_and(|age| age < 1000));
        for (name, counter) in [
            ("callbacks", &self.callbacks),
            ("max_interval_us", &self.max_interval_us),
            ("max_render_us", &self.max_render_us),
            ("max_pack_us", &self.max_pack_us),
            ("max_buffer_hold_us", &self.max_buffer_hold_us),
            ("max_event_interval_us", &self.max_event_interval_us),
            ("late_events", &self.late_events),
            ("device_frames", &self.device_frames),
            ("data_frames", &self.data_frames),
            ("missing_frames", &self.missing_frames),
            ("underrun_blocks", &self.underrun_blocks),
        ] {
            out[name] = json!(counter.load(Ordering::Relaxed));
        }
        let min = self.min_available_frames.load(Ordering::Relaxed);
        out["min_available_frames"] = if min == u64::MAX {
            Value::Null
        } else {
            json!(min)
        };
        out
    }
}
pub fn diagnostics() -> Value {
    CURRENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|s| s.snapshot())
        .unwrap_or_else(
            // 引擎开始打开设备前还没有任何会话发布：这是“正在连接”，不是“不可用”。
            || json!({"state":"opening","mode":null,"callbacks":0,"callback_recent":false}),
        )
}
pub fn suspend() {
    if let Some(stats) = CURRENT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        stats.update(json!({"state":"suspended","mode":null}));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retired_workers_cannot_change_new_session_and_callback_age_is_finite() {
        let old = OutputStats::new(Some("old"), true);
        let next = OutputStats::new(Some("next"), false);
        next.publish();
        old.fail("late old driver error");
        old.callback(480, 1, 10_000);
        let snapshot = diagnostics();
        assert_eq!(snapshot["session_id"], next.id);
        assert_eq!(snapshot["callbacks"], 0);
        assert!(snapshot["error"].is_null());
        next.callback(960, 50, 20_000);
        let snapshot = next.snapshot();
        assert_eq!(snapshot["callbacks"], 1);
        assert_eq!(snapshot["device_frames"], 960);
        assert_eq!(snapshot["callback_recent"], true);
        assert_eq!(snapshot["requested_mode"], "shared");
        assert!(snapshot["mode"].is_null()); // opening != connected
    }
}
