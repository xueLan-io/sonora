#![allow(unused_imports)]
use crate::audio::OUT_RATE;
use super::normalize_source_rate;
use super::{RING_SECONDS, FILL_CHUNK, STATE_INTERVAL, FADE_MS, BLUETOOTH_SHARED_FALLBACK, OTHER_STREAMS_FALLBACK, EngineCommand, OutputConfig, OutputSwitch, ExclusiveFailure, PendingNewDevice, NEW_DEVICE_GRACE, added_endpoint_names, takeover_candidates, AudioEngine, Engine, SessionOpener, EngineServices, engine_thread};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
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
    pub(super) fn load_track(&mut self, track: Track, start_ms: u64) {
        self.playing = false;
        self.shared.playing.store(false, Ordering::Release);
        self.experience.status = "loading".into();
        self.current_needs_count = true;
        self.incoming_counted = false;
        self.fade_done = 0;
        self.current = Some(track.clone());
        self.duration_ms = track.duration_ms;
        self.emit_state();
        // Loading the next song must not hide a still-failing output connection.
        self.notice = if self.device_name.is_none() {
            output::diagnostics()["error"].as_str().map(str::to_string)
        } else {
            None
        };
        if !std::path::Path::new(&track.path).is_file() {
            self.notice = Some(format!("文件已移动，请重新定位：{}", track.title));
            self.pipeline = None;
            self.incoming = None;
            self.playing = false;
            self.frames_played = 0;
            self.request_reset(0);
            self.consecutive_failures += 1;
            self.experience.status = "track-error".into();
            self.state_dirty = true;
            return;
        }
        let start = start_ms.min(track.duration_ms.saturating_sub(500));
        // ReplayGain：标签增益优先；缺少标签（或缺少峰值）时回退到实测响度（EBU R128）
        let mut gain_db = track.replay_gain_db;
        let mut peak = track.replay_gain_peak;
        if gain_db.is_none() || peak.is_none() {
            if let Ok(Some(measured)) = self.db.loudness_measurement(&track.id) {
                // 文件被替换过（修改时间对不上）的测量过期，不参与增益计算
                if measured.file_modified_ms == track.file_modified_ms {
                    if gain_db.is_none() {
                        gain_db = Some(measured.replay_gain_db());
                    }
                    if peak.is_none() {
                        peak = Some(measured.true_peak);
                    }
                }
            }
        }
        // 已知峰值时收紧上限防削波
        let replay_factor = if self.shared.replay_gain_enabled.load(Ordering::Acquire) {
            let mut db = gain_db.unwrap_or(0.0);
            if let Some(peak) = peak.filter(|p| *p > 0.0) {
                db = db.min(-20.0 * (peak as f64).log10());
            }
            10f64.powf(db / 20.0).clamp(0.0, 4.0) as f32
        } else {
            1.0
        };
        self.shared
            .replay_gain
            .store(replay_factor.to_bits(), Ordering::Relaxed);
        // Bit-Perfect：独占模式下按源采样率重建输出会话，使管线无需重采样。
        self.source_rate = normalize_source_rate(track.sample_rate);
        // 旧曲目管线马上会被新曲目替换，避免按新采样率重复打开旧文件。
        self.pipeline = None;
        self.reopen_session_for_rate(self.source_rate);
        match TrackPipeline::open_at(
            &PathBuf::from(&track.path),
            self.out_rate,
            self.out_channels(),
            self.speed,
            track.cue_start_ms,
        ) {
            Ok(mut p) => {
                if start > 0 {
                    if let Err(e) = p.seek_ms(start) {
                        self.notice = Some(e);
                    }
                }
                self.pipeline = Some(p);
                // 卷积校正跟着会话采样率走：新曲目管线开好后立即挂上
                self.attach_fir();
                self.consecutive_failures = 0;
            }
            Err(e) => {
                self.notice = Some(format!("无法播放 {}：{e}；可重试或下一首", track.title));
                self.pipeline = None;
                self.consecutive_failures += 1;
            }
        }
        self.experience.status = if self.pipeline.is_some() {
            "paused"
        } else {
            "track-error"
        }
        .into();
        self.frames_played = self.ms_to_frames(start);
        self.incoming = None;
        self.request_reset(self.frames_played);
        self.state_dirty = true;
    }


    pub(super) fn record_play(&mut self, id: &str) {
        if is_ephemeral(id) {
            return;
        }
        let event = util::new_id();
        let at = util::now_unix();
        if let Some(writer) = &self.listening {
            if writer
                .send(listening::Message::Play(listening::Receipt {
                    id: id.into(),
                    event,
                    at,
                }))
                .is_err()
            {
                self.notice = Some("收听统计后台线程不可用，未保存本次播放".into());
                self.state_dirty = true;
            }
            return;
        }
        // Same event ID across retries: a committed first attempt cannot count twice.
        let result = self
            .db
            .record_play(id, &event, at)
            .or_else(|_| self.db.record_play(id, &event, at));
        if let Err(error) = result {
            self.notice = Some(format!("播放正常，但收听统计未保存：{error}"));
            self.state_dirty = true;
        }
    }


    pub(super) fn track_by_id(&self, id: &str) -> Option<Track> {
        if let Ok(map) = ephemeral_tracks().lock() {
            if let Some(track) = map.get(id) {
                return Some(track.clone());
            }
        }
        self.db.track(id).ok().flatten()
    }


    /// 预取下一首索引（不改变队列状态）
    pub(super) fn peek_next_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        match self.mode.as_str() {
            "repeat-one" if self.experience.stop != "queue" => Some(self.queue_index),
            "shuffle" => self
                .shuffle_pick()
                .or_else(|| Some(self.shuffle_start())),
            "repeat-list" => Some((self.queue_index + 1) % self.queue.len()),
            _ => {
                let next = self.queue_index + 1;
                if next < self.queue.len() {
                    Some(next)
                } else {
                    None
                }
            }
        }
    }


    /// 随机播放的下一首：从当前曲之后的待播条目里抽一个索引。
    /// 这里只“抽签”，不改列表；advance 真正切歌时才把抽到的条目换到下一首位置。
    pub(super) fn shuffle_pick(&self) -> Option<usize> {
        let from = self.queue_index + 1;
        if from >= self.queue.len() {
            return None;
        }
        let mut seed = self
            .experience
            .book
            .keys
            .get(self.queue_index)
            .map(|key| {
                key.bytes().fold(0x9E37_79B9_7F4A_7C15u64, |a, b| {
                    (a ^ b as u64).wrapping_mul(0x0100_0000_01B3)
                })
            })
            .unwrap_or(1);
        seed ^= self.queue.len() as u64;
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        Some(from + seed as usize % (self.queue.len() - from))
    }


    /// 随机播放一轮播完后的下一首：随机再起一头，避免每轮都回到第一首。
    pub(super) fn shuffle_start(&self) -> usize {
        if self.queue.len() <= 1 {
            return 0;
        }
        let mut seed = self
            .experience
            .book
            .keys
            .get(self.queue_index)
            .map(|key| {
                key.bytes().fold(0x9E37_79B9_7F4A_7C15u64, |a, b| {
                    (a ^ b as u64).wrapping_mul(0x0100_0000_01B3)
                })
            })
            .unwrap_or(1)
            ^ (self.queue.len() as u64).rotate_left(29);
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let pick = seed as usize % self.queue.len();
        if pick == self.queue_index {
            (pick + 1) % self.queue.len()
        } else {
            pick
        }
    }


    pub(super) fn advance(&mut self, auto: bool) {
        self.experience.book.sync(&self.queue);
        if self.queue.is_empty() {
            return;
        }
        if auto && self.stop_here() {
            self.finish();
            return;
        }
        let play = true;
        let mut visited = std::collections::HashSet::new();
        let mut failures = Vec::new();
        loop {
            let next = if auto
                && self.mode == "repeat-one"
                && self.experience.stop != "queue"
                && visited.is_empty()
            {
                Some(self.queue_index)
            } else if self.queue_index + 1 < self.queue.len() {
                // 随机播放不预先打乱整张列表：每步只把抽到的待播曲换到“下一首”，
                // 队列可见顺序保持原样，播放顺序依然不可预测。
                if self.mode == "shuffle" {
                    if let Some(pick) = self.shuffle_pick() {
                        if pick != self.queue_index + 1 {
                            self.queue.swap(self.queue_index + 1, pick);
                            self.experience.book.keys.swap(self.queue_index + 1, pick);
                        }
                    }
                }
                Some(self.queue_index + 1)
            } else if self.mode == "shuffle" {
                Some(self.shuffle_start())
            } else if self.mode == "repeat-list" || (!auto && self.mode == "repeat-one") {
                Some(0)
            } else {
                None
            };
            let Some(mut next) = next else {
                self.finish();
                if !failures.is_empty() {
                    self.experience.status = "track-error".into();
                    self.notice =
                        Some(format!("已暂停，没有更多可用曲目：{}", failures.join("；")));
                }
                return;
            };
            if visited.contains(&self.experience.book.keys[next]) {
                if let Some(index) = self
                    .experience
                    .book
                    .keys
                    .iter()
                    .position(|key| !visited.contains(key))
                {
                    next = index;
                } else {
                    self.playing = false;
                    self.shared.playing.store(false, Ordering::Release);
                    self.experience.status = "track-error".into();
                    self.notice =
                        Some(format!("本轮曲目均不可用，已暂停：{}", failures.join("；")));
                    self.state_dirty = true;
                    return;
                }
            }
            visited.insert(self.experience.book.keys[next].clone());
            self.experience.book.remember(self.queue_index);
            self.clear_ab();
            self.queue_index = next;
            let track = self
                .track_by_id(&self.queue[next])
                .unwrap_or_else(|| Track {
                    id: self.queue[next].clone(),
                    title: "曲目已从音乐库移除".into(),
                    ..Default::default()
                });
            self.load_track(track, 0);
            if self.pipeline.is_some() {
                self.playing = play && self.device_name.is_some();
                self.shared.playing.store(self.playing, Ordering::Release);
                if !failures.is_empty() {
                    self.notice = Some(format!("已跳过不可用曲目：{}", failures.join("；")));
                }
                self.state_dirty = true;
                return;
            }
            failures.push(self.notice.clone().unwrap_or_else(|| "曲目不可用".into()));
            if !auto {
                return;
            }
        }
    }

    pub(super) fn manual_next(&mut self) {
        let cancel = self.experience.stop == "current";
        if cancel {
            self.experience.stop = "off".into();
        }
        self.advance(false);
        if cancel {
            self.notice = Some("手动换曲，已取消播完当前暂停".into());
        }
    }

    pub(super) fn manual_prev(&mut self) {
        if self.position_ms() > 3000 {
            self.handle_command(EngineCommand::Seek(0));
            self.handle_command(EngineCommand::Resume);
            return;
        }
        let prev = if self.mode == "shuffle" {
            self.experience.book.previous(self.queue_index)
        } else if self.queue_index > 0 {
            Some(self.queue_index - 1)
        } else if self.mode == "repeat-list" && !self.queue.is_empty() {
            Some(self.queue.len() - 1)
        } else {
            None
        };
        if let Some(index) = prev {
            self.navigate(index, true, false);
        } else {
            self.handle_command(EngineCommand::Seek(0));
            self.handle_command(EngineCommand::Resume);
        }
    }

}

/// 默认应用直开的临时曲目缓存（只存当前一首，切到库内曲目即清掉）。
pub(super) fn ephemeral_tracks() -> &'static Mutex<std::collections::HashMap<String, Track>> {
    static MAP: OnceLock<Mutex<std::collections::HashMap<String, Track>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub(super) fn is_ephemeral(id: &str) -> bool {
    id.starts_with("__tmp_")
}
