//! Playback policy and occurrence-based queue/session bookkeeping.
use super::*;
use crate::audio::queue;
use std::sync::atomic::Ordering;
use std::time::Instant;
use crate::models::Track;
use std::collections::HashSet;

pub(super) struct Experience {
    pub book: queue::Book,
    pub incoming_key: Option<String>,
    pub incoming_frames: u64,
    pub status: String,
    pub pending_a: Option<u64>,
    pub stop: String,
    pub stop_key: Option<String>,
    pub owners: HashSet<String>,
    pub last_volume: f64,
    pub saved_at: Instant,
    pub session_ready: bool,
}
impl Default for Experience {
    fn default() -> Self {
        Self {
            book: Default::default(),
            incoming_key: None,
            incoming_frames: 0,
            status: "idle".into(),
            pending_a: None,
            stop: "off".into(),
            stop_key: None,
            owners: HashSet::new(),
            last_volume: 0.8,
            saved_at: Instant::now(),
            session_ready: false,
        }
    }
}
impl Engine {
    pub(super) fn invalidate_incoming(&mut self) {
        if self.incoming.is_some() {
            let position = self.build_state().position_ms;
            let _ = self.do_seek(position);
        }
        self.incoming = None;
    }
    pub(super) fn clear_ab(&mut self) {
        self.ab_loop = None;
        self.experience.pending_a = None;
        self.shared.ab_a.store(0, Ordering::Relaxed);
        self.shared.ab_b.store(0, Ordering::Relaxed);
        self.shared.ab_seek.store(0, Ordering::Relaxed);
    }
    pub(super) fn navigate(&mut self, index: usize, play: bool, remember: bool) {
        self.experience.book.sync(&self.queue);
        if index >= self.queue.len() {
            return;
        }
        if remember {
            self.experience.book.remember(self.queue_index);
        }
        let cancelled = self.experience.stop == "current";
        if cancelled {
            self.experience.stop = "off".into();
            self.experience.stop_key = None;
            self.notice = Some("手动换曲，已取消播完当前暂停".into());
        }
        self.clear_ab();
        self.queue_index = index;
        let track = self
            .track_by_id(&self.queue[index])
            .unwrap_or_else(|| Track {
                id: self.queue[index].clone(),
                title: "曲目已从音乐库移除".into(),
                ..Default::default()
            });
        self.load_track(track, 0);
        if cancelled {
            self.notice = Some("手动换曲，已取消播完当前暂停".into());
        }
        self.playing = play && self.pipeline.is_some() && self.device_name.is_some();
        self.shared.playing.store(self.playing, Ordering::Release);
        self.state_dirty = true;
    }
    pub(super) fn finish(&mut self) {
        self.playing = false;
        self.shared.playing.store(false, Ordering::Release);
        self.incoming = None;
        self.pipeline = None;
        self.request_reset(self.ms_to_frames(self.duration_ms));
        self.experience.status = "ended".into();
        self.experience.stop = "off".into();
        self.experience.stop_key = None;
        self.state_dirty = true;
    }
    pub(super) fn stop_here(&self) -> bool {
        (self.experience.stop == "current"
            && self.experience.stop_key.as_ref() == self.experience.book.keys.get(self.queue_index))
            || (self.experience.stop == "queue" && self.queue_index + 1 >= self.queue.len())
    }
    pub(super) fn output_lost(&mut self, message: String) {
        // 2 秒巡检每次失败都会走到这里；同一条提示重复设置只会被前端反复弹窗。
        if self.experience.status == "output-unavailable"
            && self.notice.as_deref() == Some(message.as_str())
        {
            return;
        }
        let position = self.build_state().position_ms;
        self.playing = false;
        self.shared.playing.store(false, Ordering::Release);
        self.request_reset(self.ms_to_frames(position));
        self.experience.status = "output-unavailable".into();
        self.notice = Some(message);
        self.state_dirty = true;
    }
    pub(super) fn save_session(&mut self) {
        if !self.experience.session_ready {
            return;
        }
        self.experience.book.sync(&self.queue);
        let session = queue::Session {
            version: 1,
            current: self.current.clone(),
            queue: self.queue.clone(),
            keys: self.experience.book.keys.clone(),
            index: self.queue_index,
            position_ms: self.build_state().position_ms,
            mode: self.mode.clone(),
            history: self.experience.book.history.clone(),
            last_volume: self.experience.last_volume,
        };
        let result = serde_json::to_string(&session)
            .map_err(|e| e.to_string())
            .and_then(|json| {
                self.db
                    .set_setting("playback_session_v1", &json)
                    .map_err(|e| e.to_string())
            });
        if let Err(e) = result {
            self.notice = Some(format!("播放记录未保存：{e}"));
        }
        self.experience.saved_at = Instant::now();
    }
    pub(super) fn restore_session(&mut self) {
        self.experience.session_ready = true;
        let Ok(Some(json)) = self.db.get_setting("playback_session_v1") else {
            return;
        };
        let session = serde_json::from_str::<queue::Session>(&json)
            .map_err(|e| e.to_string())
            .and_then(|s| {
                s.validate()?;
                Ok(s)
            });
        let session = match session {
            Ok(s) => s,
            Err(_) => {
                // Preserve corrupt data before future valid sessions replace it.
                if self
                    .db
                    .set_setting("playback_session_recovery", &json)
                    .is_err()
                {
                    self.experience.session_ready = false;
                }
                self.notice = Some("上次播放记录无效，原记录已保留；请重新选择歌曲".into());
                return;
            }
        };
        self.queue = session.queue;
        self.queue_index = session.index;
        self.experience.book.keys = session.keys;
        self.experience.book.history = session.history;
        self.experience.last_volume = session.last_volume;
        self.mode = session.mode;
        self.current = self.queue.get(self.queue_index).map(|id| {
            self.track_by_id(id)
                .or_else(|| session.current.clone().filter(|t| &t.id == id))
                .unwrap_or_else(|| Track {
                    id: id.clone(),
                    title: "曲目已从音乐库移除".into(),
                    ..Default::default()
                })
        });
        self.duration_ms = self.current.as_ref().map(|t| t.duration_ms).unwrap_or(0);
        self.request_reset(self.ms_to_frames(session.position_ms.min(self.duration_ms)));
        self.playing = false;
        self.current_needs_count = false;
        self.shared.playing.store(false, Ordering::Release);
        self.experience.status = if self.current.is_some() {
            "paused"
        } else {
            "idle"
        }
        .into();
        if self
            .current
            .as_ref()
            .is_some_and(|t| !std::path::Path::new(&t.path).is_file())
        {
            self.experience.status = "track-error".into();
            self.notice = Some("上次歌曲文件不可用，已保留队列；可重试或下一首".into());
        }
        self.state_dirty = true;
    }
    pub(super) fn experience_action(
        &mut self,
        action: &str,
        keys: Vec<String>,
        before: Option<String>,
        number: Option<u64>,
    ) -> Result<(), String> {
        self.experience.book.sync(&self.queue);
        match action {
            "remove" => {
                self.experience.book.remove(
                    &mut self.queue,
                    &mut self.queue_index,
                    &keys,
                    self.current.is_some(),
                )?;
                self.invalidate_incoming();
            }
            "clear" => {
                let keys = self
                    .experience
                    .book
                    .keys
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| self.current.is_none() || *index != self.queue_index)
                    .map(|(_, key)| key.clone())
                    .collect::<Vec<_>>();
                self.experience.book.remove(
                    &mut self.queue,
                    &mut self.queue_index,
                    &keys,
                    self.current.is_some(),
                )?;
                self.invalidate_incoming();
            }
            "undo" => {
                self.experience
                    .book
                    .restore(&mut self.queue, &mut self.queue_index)?;
                self.invalidate_incoming();
                self.notice = Some("已恢复被移除条目，保留当前播放与新加歌曲".into());
            }
            "move" => {
                self.experience.book.move_before(
                    &mut self.queue,
                    &mut self.queue_index,
                    &keys,
                    before.as_deref(),
                )?;
                self.invalidate_incoming();
            }
            "jump" => {
                let index = keys
                    .first()
                    .and_then(|k| self.experience.book.keys.iter().position(|x| x == k))
                    .ok_or("条目已变化，请重新选择")?;
                self.navigate(index, true, true);
            }
            "mark-a" => {
                if self.current.is_none() {
                    return Err("请先选择歌曲".into());
                }
                self.clear_ab();
                self.experience.pending_a = Some(self.build_state().position_ms);
                self.invalidate_incoming();
            }
            "mark-b" => {
                let a = self
                    .experience
                    .pending_a
                    .or(self.ab_loop.map(|ab| ab.0))
                    .ok_or("请先标记 A 点")?;
                let b = self.build_state().position_ms;
                if b <= a {
                    return Err("B 点必须晚于 A 点，请继续播放或向后定位".into());
                }
                self.handle_command(EngineCommand::SetAbLoop(Some((a, b))));
            }
            "stop-off" | "stop-current" | "stop-queue" => {
                let stop = action.trim_start_matches("stop-");
                if stop != "off" && self.current.is_none() {
                    return Err("请先选择歌曲".into());
                }
                self.sleep_deadline = None;
                self.sleep_pause_at = None;
                self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
                self.experience.stop = stop.into();
                self.experience.stop_key = self.experience.book.keys.get(self.queue_index).cloned();
                if stop != "off" {
                    if self.ab_loop.is_some() || self.experience.pending_a.is_some() {
                        self.notice = Some("已退出 AB，按所选条件播完暂停".into());
                    }
                    self.clear_ab();
                    self.invalidate_incoming();
                }
            }
            "owner-on" => {
                let owner = before.ok_or("缺少播放来源")?;
                let video = owner.starts_with("MV:");
                self.experience.owners.insert(owner);
                self.handle_command(EngineCommand::Pause);
                if video {
                    // Pausing alone keeps a WASAPI exclusive endpoint occupied.
                    // Drop the device lease before acknowledging video ownership.
                    self.output_session.take();
                    output_stats::suspend();
                }
            }
            "owner-off" => {
                let video = before.as_deref().is_some_and(|s| s.starts_with("MV:"));
                self.experience
                    .owners
                    .remove(&before.ok_or("缺少播放来源")?);
                if video
                    && !self.experience.owners.iter().any(|s| s.starts_with("MV:"))
                    && self.output_session.is_none()
                {
                    self.reconnect_output();
                }
                if self.experience.owners.is_empty()
                    && self.notice.as_deref().is_some_and(|message| {
                        message == "请先结束 MV、投送或试听，再恢复本地音频"
                            || message == "MV、投送或试听期间，系统播放控制暂不可用"
                    })
                {
                    self.notice = None;
                }
            }
            "seek" => {
                self.handle_command(EngineCommand::Seek(number.ok_or("请输入跳转时间")?));
            }
            _ => return Err("未知播放操作".into()),
        }
        self.experience.session_ready = true;
        self.state_dirty = true;
        Ok(())
    }
}
