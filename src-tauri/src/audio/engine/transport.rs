#![allow(unused_imports)]
use crate::audio::OUT_RATE;
use super::normalize_source_rate;
use super::{RING_SECONDS, FILL_CHUNK, STATE_INTERVAL, FADE_MS, BLUETOOTH_SHARED_FALLBACK, OTHER_STREAMS_FALLBACK, EngineCommand, OutputConfig, OutputSwitch, ExclusiveFailure, PendingNewDevice, NEW_DEVICE_GRACE, added_endpoint_names, takeover_candidates, AudioEngine, Engine, SessionOpener, EngineServices, engine_thread};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use rtrb::{Producer, RingBuffer};
use tauri::{AppHandle, Emitter};
use crate::audio::device_session::DeviceSession;
use crate::audio::eq::Equalizer;
use crate::audio::io_bridge::{CallbackIo, RingIo};
use crate::audio::output::resolve_device;
use crate::audio::pipeline::TrackPipeline;
use crate::audio::{device_memory, device_notify, io_bridge, keep_awake, listening, output, output_stats, shared, state_delivery};
use crate::db::Db;
use crate::models::{PlayerState, Track};
use crate::util;
impl Engine {
    pub(super) fn request_reset(&self, frames: u64) {
        self.shared.audio_expected.store(false, Ordering::Release);
        self.shared.reset_frames.store(frames, Ordering::Relaxed);
        self.shared.reset_pending.store(true, Ordering::Relaxed);
        self.shared.flush.store(true, Ordering::Release);
        // 淡出挂起：回调先把残余数据拉到静音再排空，消除切歌/seek/停止的爆音
        self.shared.pause_fade.store(true, Ordering::Release);
    }


    pub(super) fn ms_to_frames(&self, ms: u64) -> u64 {
        (ms as f64 * self.out_rate as f64 / (1000.0 * self.speed.max(0.01))) as u64
    }


    pub(super) fn frames_to_ms(&self, frames: u64) -> u64 {
        (frames as f64 / self.out_rate as f64 * self.speed.max(0.01) * 1000.0) as u64
    }


    pub(super) fn position_ms(&self) -> u64 {
        let consumed = if self.shared.reset_pending.load(Ordering::Acquire) {
            self.shared.reset_frames.load(Ordering::Relaxed)
        } else {
            self.shared.consumed_frames.load(Ordering::Relaxed)
        };
        self.frames_to_ms(consumed)
    }


    pub(super) fn do_seek(&mut self, ms: u64) -> Result<(), String> {
        if self.pipeline.is_none() {
            return Err("没有正在播放的歌曲".into());
        }
        let ms = ms.min(self.duration_ms.saturating_sub(200));
        if let Some(p) = self.pipeline.as_mut() {
            if let Err(e) = p.seek_ms(ms) {
                self.notice = Some(e);
                self.state_dirty = true;
                return Err(self.notice.clone().unwrap_or_default());
            }
        }
        self.frames_played = self.ms_to_frames(ms);
        self.incoming = None;
        self.fade_done = 0;
        self.fade_total = 0;
        self.request_reset(self.frames_played);
        self.state_dirty = true;
        Ok(())
    }


    pub(super) fn check_sleep_timer(&mut self) {
        // 到点前 3 秒启动淡出：io_bridge 依据 sleep_fade_start 时间戳线性衰减
        // 音量。只打一次点，避免每个 tick 重新锚定导致淡出永不推进。
        if self.playing
            && self.shared.sleep_fade_start.load(Ordering::Relaxed) == 0
            && self.sleep_deadline.is_some_and(|d| {
                d.saturating_duration_since(Instant::now()) <= Duration::from_secs(3)
            })
        {
            self.shared
                .sleep_fade_start
                .store(io_bridge::now_millis(), Ordering::Relaxed);
        }
        if self.sleep_deadline.is_some_and(|d| Instant::now() >= d) {
            self.handle_command(EngineCommand::Pause);
            self.sleep_deadline = None;
            self.sleep_pause_at = None;
            self.experience.stop = "off".into();
            self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
            self.notice = Some("睡眠定时已到，播放已暂停".into());
            self.state_dirty = true;
        }
    }

}
