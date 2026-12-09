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
    /// 当前会话可用的卷积系数：按 `out_rate` 缓存，采样率变化后重新导出。
    pub(super) fn fir_for_session(&mut self) -> Option<Arc<crate::audio::fir::FirCoeffs>> {
        let source = self.fir_source.clone()?;
        if let Some((rate, coefficients)) = &self.fir_coeffs {
            if *rate == self.out_rate {
                return Some(Arc::clone(coefficients));
            }
        }
        let coefficients = source.to_rate(self.out_rate);
        self.fir_coeffs = Some((self.out_rate, Arc::clone(&coefficients)));
        Some(coefficients)
    }

    /// 给刚打开/重建的管线挂上当前卷积系数（声道不匹配时只提示并旁路）。
    pub(super) fn attach_fir(&mut self) {
        let coefficients = self.fir_for_session();
        let Some(pipeline) = self.pipeline.as_mut() else {
            return;
        };
        if let Err(error) = pipeline.set_fir(coefficients) {
            self.notice = Some(format!("卷积校正未生效：{error}"));
        }
    }

    /// 切换/清除卷积校正：同一位置重开管线，保证当前曲目立刻生效且不残留旧状态。
    pub(super) fn apply_fir(&mut self, source: Option<Arc<crate::audio::fir::FirSource>>) {
        self.notice = match &source {
            Some(entry) => Some(format!(
                "卷积校正已启用：{}（{} 抽头，{} Hz）",
                entry.name, entry.taps, entry.rate
            )),
            None => Some("卷积校正已关闭".into()),
        };
        self.fir_source = source;
        self.fir_coeffs = None;
        self.state_dirty = true;
        // 诊断导出要能看出当前链路里有没有卷积（含抽头、延迟、归一增益）。
        if let Some(session) = &self.output_session {
            session.stats.update(serde_json::json!({
                "fir": self.fir_source.as_ref().map(|entry| entry.summary(self.out_rate)),
            }));
        }
        if self.pipeline.is_none() {
            return;
        }
        let Some(track) = self.current.clone() else {
            return;
        };
        let position = self.build_state().position_ms;
        let coefficients = self.fir_for_session();
        match TrackPipeline::open_at(
            &PathBuf::from(&track.path),
            self.out_rate,
            self.out_channels(),
            self.speed,
            track.cue_start_ms,
        ) {
            Ok(mut pipeline) => {
                if let Err(error) = pipeline.set_fir(coefficients) {
                    self.notice = Some(format!("卷积校正未生效：{error}"));
                }
                self.pipeline = Some(pipeline);
                let _ = self.do_seek(position);
            }
            Err(error) => {
                self.pipeline = None;
                self.playing = false;
                self.notice = Some(format!("无法重建输出管线：{error}"));
            }
        }
    }

    /// 当前输出会话的交错声道数（管线、环形缓冲、交叉淡入的帧长口径）。
    pub(super) fn out_channels(&self) -> usize {
        self.out_layout.channels() as usize
    }

    pub(super) fn build_state(&self) -> PlayerState {
        let consumed = if self.shared.reset_pending.load(Ordering::Acquire) {
            self.shared.reset_frames.load(Ordering::Relaxed)
        } else {
            self.shared.consumed_frames.load(Ordering::Relaxed)
        };
        let position = self.frames_to_ms(consumed);
        let mut eq = [0.0f64; 10];
        for (slot, g) in self.shared.eq_gains.iter().zip(eq.iter_mut()) {
            *g = f32::from_bits(slot.load(Ordering::Relaxed)) as f64;
        }
        let sleep_remaining = self
            .sleep_deadline
            .map(|d| d.saturating_duration_since(Instant::now()).as_secs());
        PlayerState {
            revision: self.state_revision,
            queue_keys: self.experience.book.keys.clone(),
            queue_history: self.experience.book.history.clone(),
            undo_seconds: self.experience.book.remaining_undo(),
            pending_a: self.experience.pending_a,
            stop_condition: self.experience.stop.clone(),
            control_owner: self
                .experience
                .owners
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("、"),
            status: if self.experience.status == "loading"
                || self.experience.status == "track-error"
                || self.experience.status == "ended"
            {
                self.experience.status.clone()
            } else if self.current.is_none() {
                "idle".into()
            } else if self.device_name.is_none() {
                "output-unavailable".into()
            } else if self.playing {
                "playing".into()
            } else {
                "paused".into()
            },
            track: self.current.clone(),
            playing: self.playing,
            position_ms: if self.current.is_some() {
                position.min(self.duration_ms)
            } else {
                0
            },
            duration_ms: self.duration_ms,
            volume: self.volume,
            muted: self.muted,
            mode: self.mode.clone(),
            speed: self.speed,
            eq,
            eq_enabled: self.eq_enabled,
            crossfade_ms: self.crossfade_ms,
            gapless: self.gapless,
            ab_loop: self.ab_loop,
            sleep_timer: sleep_remaining,
            queue: self.queue.clone(),
            queue_index: self.queue_index,
            output_device: self.device_name.clone(),
            output_rate: self.out_rate,
            bit_perfect: self.bit_perfect_active(),
            fir: self.fir_source.as_ref().map(|entry| entry.summary(self.out_rate)),
            notice: self.notice.clone(),
        }
    }


    /// 播放（音频或 MV/试听占用）期间阻止系统休眠与息屏；暂停/退出恢复系统默认。
    pub(super) fn keep_awake_wanted(&self) -> bool {
        self.playing || !self.experience.owners.is_empty()
    }

    pub(super) fn sync_keep_awake(&self) {
        keep_awake::set_keep_awake(self.keep_awake_wanted());
    }


    pub(super) fn emit_state(&mut self) {
        if let Some(session) = &self.output_session {
            let phase = if !self.playing {
                "paused"
            } else if self.shared.flush.load(Ordering::Acquire)
                || self.shared.reset_pending.load(Ordering::Acquire)
            {
                "resetting"
            } else if self.shared.audio_expected.load(Ordering::Acquire) {
                "continuous"
            } else {
                "tail-or-startup"
            };
            session.stats.update(serde_json::json!({"playback_phase":phase,"music_position_frames":self.shared.consumed_frames.load(Ordering::Relaxed)}));
        }
        self.state_revision += 1;
        self.sync_keep_awake();
        let state = self.build_state();
        if let Ok(mut guard) = self.state_ref.lock() {
            *guard = state.clone();
        }
        if let Some(events) = &self.state_events {
            events.publish(state);
        }
    }
}
