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
    pub(super) fn run(
        &mut self,
        cmd_rx: Receiver<EngineCommand>,
        output_errors: Receiver<output::OutputError>,
    ) {
        let mut next_device_check = Instant::now() + Duration::from_secs(2);
        loop {
            self.cancel_expired_output();
            // 系统端点事件（插拔/默认切换）即时唤醒巡检，无需等满轮询间隔。
            if self.device_signal.take() {
                // 设备事件立即唤醒巡检：重连的设备会在这里重新协商输出模式。
                next_device_check = Instant::now();
            }
            while let Ok(error) = output_errors.try_recv() {
                if !self
                    .output_session
                    .as_ref()
                    .is_some_and(|s| s.stats.id == error.session_id)
                {
                    continue;
                }
                let was_playing = self.playing;
                self.output_lost(error.message);
                self.resume_after_reconnect |= was_playing;
                self.device_name = None;
                self.shared.playing.store(false, Ordering::Relaxed);
                self.state_dirty = true;
                next_device_check = Instant::now();
            }
            if Instant::now() >= next_device_check
                && !self.experience.owners.iter().any(|s| s.starts_with("MV:"))
            {
                // 不再在暂停期间探测其他应用并让出独占：反复让出/重开是蓝牙抖动的
                // 主因。模式只在用户拨开关、播放前、设备事件或启动时决定。
                // 热插拔恢复：用户原设备重新可用时切回原设备与独占设置。
                // 规避期内的端点不算“可用”——端点仍在枚举里但流打不开时，
                // 反复恢复只会造成周期性输出中断。
                self.try_hotplug_restore(&|name| {
                    // 必须解析到同名设备才算“原设备回来了”；规避期落到别的端点
                    // 只是临时可用，不能借此提前恢复原配置。
                    resolve_device(Some(name))
                        .is_some_and(|(_, resolved_name)| resolved_name == name)
                });
                // 端点 diff：识别新接入的设备，按策略（smart 记忆/always）武装接管。
                self.handle_endpoint_changes();
                let resolved = resolve_device(self.preferred_device.as_deref());
                let preferred_missing = self.preferred_device.is_some() && resolved.is_none();
                let endpoint_id = resolved
                    .as_ref()
                    .and_then(|(device, _)| output::device_id(device));
                let available = resolved.map(|(_, name)| name);
                // device_name 为 None 表示当前没有可用输出（同端点流死/打开失败），
                // 也必须重试，否则死会话永远不会被替换。
                if self.device_name.is_none()
                    || (self.device_name.is_some() && available != self.device_name)
                    || self
                        .output_session
                        .as_ref()
                        .is_some_and(|s| s.endpoint_id != endpoint_id)
                {
                    let old_exists = self
                        .output_session
                        .as_ref()
                        .and_then(|session| session.endpoint_id.as_deref())
                        // S203：仍被枚举但插孔已空置（耳机拔掉）也算设备不存在，触发兜底。
                        .map(|id| output::endpoint_present(id) && output::endpoint_available(id))
                        .unwrap_or_else(|| {
                            self.device_name
                                .as_ref()
                                .is_none_or(|name| output::list_devices().contains(name))
                        });
                    // 设备真的不在枚举里时就要武装兜底，不能因为旧会话对象仍在
                    // （device_name 为 None 时 old_exists 恒为 true）而永远不触发。
                    if !old_exists || preferred_missing {
                        self.arm_hotplug_fallback_if_needed(preferred_missing);
                    }
                    if !old_exists {
                        // 用户选定的设备被拔掉：记住原配置并切回系统默认设备兜底
                        let was_playing = self.playing;
                        self.output_lost("输出设备已断开，已暂停并保留位置".into());
                        self.resume_after_reconnect |= was_playing;
                        // 刚断开的端点在本次重连中必须避开（默认指针可能仍指向它）。
                        self.reconnect_exclude = self
                            .output_session
                            .as_ref()
                            .and_then(|session| session.endpoint_id.clone());
                    }
                    self.reconnect_output();
                    // 兜底落地后的提示（覆盖 reconnect 的通用文案）
                    if (!old_exists || preferred_missing) && self.hotplug_fallback.is_some() && self.device_name.is_some()
                    {
                        self.notice = Some(format!(
                            "输出设备已断开，已切换到系统默认输出（{}）；重新连接后将自动恢复原设置",
                            self.device_name.clone().unwrap_or_default()
                        ));
                        self.state_dirty = true;
                    }
                }
                // 新设备接管：宽限期内每拍重试（蓝牙端点刚上电常打不开），超时放弃。
                self.attempt_new_device_takeover();
                // 独占切换只在边界发生（用户拨开关 / 播放开始前 / 设备重连 / 启动），
                // 不再用计时器在播放中途把共享流拆掉换独占——那会造成可闻中断，
                // 且蓝牙驱动里刚拆掉的共享流未放干净时重开会失败并来回抖动。
                next_device_check = Instant::now() + Duration::from_secs(2);
            }
            while let Ok(cmd) = cmd_rx.try_recv() {
                if let EngineCommand::Shutdown(done) = cmd {
                    self.save_session();
                    self.shared.playing.store(false, Ordering::Relaxed);
                    if let Some(writer) = self.listening.take() {
                        let (sender, receiver) = channel();
                        if writer.send(listening::Message::Flush(sender)).is_ok() {
                            let _ = receiver.recv_timeout(Duration::from_secs(14));
                        }
                    }
                    let _ = done.send(());
                    return;
                }
                self.handle_command(cmd);
            }
            // 设备切换（上面的巡检或刚处理的命令）落定后，再判断要不要换 EQ 曲线。
            self.sync_device_eq();
            // 暂停不再让出独占、恢复不再补切：模式在会话打开时一次定好，
            // 一首歌内不再来回切，蓝牙驱动不会遇到“刚拆的共享流还没放干净”的重开。
            self.observed_playing = self.playing;
            // AB 循环 seek
            let ab_seek = self.shared.ab_seek.swap(0, Ordering::Relaxed);
            if ab_seek > 0 {
                let _ = self.do_seek(ab_seek - 1);
            }
            // 填充环形缓冲
            if self.playing
                && self.pipeline.is_some()
                && !self.shared.flush.load(Ordering::Acquire)
                && !self.shared.flushing.load(Ordering::Acquire)
            {
                self.fill_ring();
                self.check_track_end();
            }
            // 睡眠定时
            self.check_sleep_timer();
            if self.experience.saved_at.elapsed() >= Duration::from_secs(2) {
                self.save_session();
            }
            // 状态广播
            if self.state_dirty || self.last_state_emit.elapsed() >= STATE_INTERVAL {
                self.emit_state();
                self.last_state_emit = Instant::now();
                self.state_dirty = false;
            }
            // 播放中保持 3ms 细粒度填充；空闲（暂停/无曲目）时降频，
            // 设备事件与命令的响应上限从 3ms 放宽到 15ms（不可感知），
            // 显著减少空闲唤醒功耗。
            let idle = !self.playing && self.pipeline.is_none();
            std::thread::sleep(Duration::from_millis(if idle { 15 } else { 3 }));
        }
    }

    // ---------- 命令 ----------


    pub(super) fn handle_command(&mut self, cmd: EngineCommand) {
        // 用户/系统的任何播放指令都优先于断流自动续播，避免打断手动暂停。
        if !matches!(
            cmd,
            EngineCommand::ConfigureOutput { .. }
                | EngineCommand::SwitchOutputMode { .. }
                | EngineCommand::ConfirmOutput(_)
        ) {
            self.resume_after_reconnect = false;
        }
        self.experience.book.sync(&self.queue);
        match cmd {
            EngineCommand::RestoreSession => self.restore_session(),
            EngineCommand::System(command) => {
                if self.experience.owners.is_empty() {
                    self.handle_command(*command);
                } else {
                    self.notice = Some("MV、投送或试听期间，系统播放控制暂不可用".into());
                    self.state_dirty = true;
                }
            }
            EngineCommand::Experience {
                action,
                keys,
                before,
                number,
                reply,
            } => {
                let result = self
                    .experience_action(&action, keys, before, number)
                    .map(|()| self.build_state());
                self.emit_state();
                let _ = reply.send(result);
            }
            EngineCommand::UpdateCover { id, path } => {
                if let Some((track, _)) = self.incoming.as_mut().filter(|(track, _)| track.id == id)
                {
                    track.cover_path = path.clone();
                }
                if let Some(track) = self.current.as_mut().filter(|track| track.id == id) {
                    track.cover_path = path;
                    self.state_dirty = true;
                }
            }
            EngineCommand::StatisticsNotice(message) => {
                self.notice = Some(message);
                self.state_dirty = true;
            }
            EngineCommand::ExternalPlay(id) => self.record_play(&id),
            EngineCommand::ConfigureOutput {
                device,
                exclusive,
                rollback_on_failure,
                cancelled,
                reply,
            } => {
                self.cancel_expired_output();
                let old = OutputConfig {
                    device: self.preferred_device.clone(),
                    exclusive: self.exclusive,
                };
                let result = self
                    .change_output(device.clone(), exclusive, &cancelled, rollback_on_failure)
                    .map(|landed| {
                        // 意图跟随用户请求而不是落地值：独占失败避让到共享只降级
                        // 运行态，自动恢复仍按用户意图推进，不再被 landed 覆盖。
                        self.exclusive_preferred = exclusive;
                        if landed.exclusive {
                            // 用户显式拿到独占：清除陈旧的失败记录。
                            self.exclusive_failure = None;
                        }
                        self.record_device_choice(&device, &old.device);
                        OutputSwitch {
                            rollback: old.clone(),
                            landed,
                        }
                    });
                if result.is_ok() {
                    self.pending_output = Some((cancelled, old));
                }
                self.emit_state();
                let _ = reply.send(result);
            }
            EngineCommand::SwitchOutputMode {
                exclusive,
                rollback_on_failure,
                cancelled,
                reply,
            } => {
                self.cancel_expired_output();
                let old = OutputConfig {
                    device: self.preferred_device.clone(),
                    exclusive: self.exclusive,
                };
                let result = self
                    .change_output(
                        self.preferred_device.clone(),
                        exclusive,
                        &cancelled,
                        rollback_on_failure,
                    )
                    .map(|landed| {
                        // 同 ConfigureOutput：意图跟随请求值，失败避让不清除恢复路径。
                        self.exclusive_preferred = exclusive;
                        if landed.exclusive {
                            self.exclusive_failure = None;
                        }
                        OutputSwitch {
                            rollback: old.clone(),
                            landed,
                        }
                    });
                if result.is_ok() {
                    self.pending_output = Some((cancelled, old));
                }
                self.emit_state();
                let _ = reply.send(result);
            }
            EngineCommand::ConfirmOutput(token) => {
                if self
                    .pending_output
                    .as_ref()
                    .is_some_and(|(pending, _)| Arc::ptr_eq(pending, &token))
                {
                    self.pending_output = None;
                }
            }
            EngineCommand::PlayEphemeral { track } => {
                let id = track.id.clone();
                {
                    let mut map = super::playlist::ephemeral_tracks()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    map.clear();
                    map.insert(id.clone(), *track.clone());
                }
                self.handle_command(EngineCommand::Play {
                    track,
                    queue: vec![id],
                    index: 0,
                    start_ms: 0,
                });
            }
            EngineCommand::Play {
                track,
                queue,
                index,
                start_ms,
            } => {
                self.queue = queue;
                self.experience.session_ready = true;
                self.clear_ab();
                self.experience.stop = "off".into();
                self.experience.book.reset(&self.queue);
                self.queue_index = index.min(self.queue.len().saturating_sub(1));
                // 随机播放不重排队列：原列表顺序保留，每步再随机抽下一首。
                self.load_track(*track, start_ms);
                self.playing = self.pipeline.is_some()
                    && self.device_name.is_some()
                    && self.experience.owners.is_empty();
                self.shared.playing.store(self.playing, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::Pause => {
                self.playing = false;
                self.shared.playing.store(false, Ordering::Relaxed);
                // 挂起淡出：回调先把残余数据拉到静音再停止供数，防止暂停爆音；
                // 无残余时回调会立即清除标记。
                self.shared.pause_fade.store(true, Ordering::Release);
                self.state_dirty = true;
            }
            EngineCommand::Resume => {
                // 取消未完成的暂停淡出：快速暂停恢复时增益从中途平滑回升
                self.shared.pause_fade.store(false, Ordering::Release);
                if !self.experience.owners.is_empty() {
                    self.notice = Some("请先结束 MV、投送或试听，再恢复本地音频".into());
                    self.state_dirty = true;
                    return;
                }
                if self.device_name.is_none() {
                    self.output_lost("输出设备不可用，请先连接或重新选择设备".into());
                    return;
                }
                let position = self.build_state().position_ms;
                if self.current.is_none() {
                    if let Some(track) = self
                        .queue
                        .get(self.queue_index)
                        .and_then(|id| self.db.track(id).ok().flatten())
                    {
                        self.load_track(track, 0);
                    }
                }
                if self.pipeline.is_none() {
                    if let Some(t) = self.current.clone() {
                        self.load_track(
                            t,
                            if position >= self.duration_ms {
                                0
                            } else {
                                position
                            },
                        );
                    }
                }
                self.playing = self.pipeline.is_some();
                self.shared.playing.store(self.playing, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::Toggle => {
                if self.playing {
                    self.handle_command(EngineCommand::Pause);
                } else {
                    self.handle_command(EngineCommand::Resume);
                }
            }
            EngineCommand::Next => self.manual_next(),
            EngineCommand::Prev => self.manual_prev(),
            EngineCommand::Enqueue { ids, next } => {
                self.experience
                    .book
                    .append(&mut self.queue, self.queue_index, ids, next);
                self.experience.session_ready = true;
                self.invalidate_incoming();
                self.state_dirty = true;
            }
            EngineCommand::QueueJump(index) => {
                self.navigate(index, true, true);
            }
            EngineCommand::QueueRemove(index) => {
                if index < self.queue.len()
                    && !(self.current.is_some() && index == self.queue_index)
                {
                    let keys = vec![self.experience.book.keys[index].clone()];
                    let _ = self.experience_action("remove", keys, None, None);
                    self.state_dirty = true;
                }
            }
            EngineCommand::QueueClearUpcoming => {
                let _ = self.experience_action("clear", vec![], None, None);
            }
            EngineCommand::Seek(ms) => {
                if self.ab_loop.is_some_and(|(a, b)| ms < a || ms > b) {
                    self.clear_ab();
                    self.notice = Some("已退出 AB 循环".into());
                }
                if self.pipeline.is_none() {
                    self.request_reset(self.ms_to_frames(ms.min(self.duration_ms)));
                } else {
                    let _ = self.do_seek(ms);
                }
                self.state_dirty = true;
            }
            EngineCommand::Stop => {
                self.clear_ab();
                self.experience.status = "idle".into();
                self.playing = false;
                self.shared.playing.store(false, Ordering::Relaxed);
                self.pipeline = None;
                self.incoming = None;
                self.current = None;
                self.frames_played = 0;
                self.duration_ms = 0;
                self.request_reset(0);
                self.state_dirty = true;
            }
            EngineCommand::SetVolume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                if self.volume > 0.0 {
                    self.experience.last_volume = self.volume;
                    self.muted = false;
                    self.shared.muted.store(false, Ordering::Relaxed);
                }
                self.shared
                    .volume
                    .store((self.volume as f32).to_bits(), Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::SetMuted(m) => {
                if !m && self.volume == 0.0 {
                    self.volume = self.experience.last_volume.max(0.01);
                    self.shared
                        .volume
                        .store((self.volume as f32).to_bits(), Ordering::Relaxed);
                }
                self.muted = m;
                self.shared.muted.store(m, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::SetMode(m) => {
                if m != self.mode {
                    // 模式改变“下一首”的取法：作废已按旧模式预取的交叉淡入缓冲。
                    self.invalidate_incoming();
                }
                self.mode = m;
                self.state_dirty = true;
            }
            EngineCommand::SetSpeed(s) => {
                let position = self.build_state().position_ms;
                self.speed = s.clamp(0.25, 4.0);
                self.shared
                    .speed
                    .store(self.speed.to_bits(), Ordering::Relaxed);
                if let Some(p) = self.pipeline.as_mut() {
                    p.set_speed(self.speed);
                }
                if self.pipeline.is_some() {
                    let _ = self.do_seek(position);
                } else {
                    self.request_reset(self.ms_to_frames(position));
                }
                self.state_dirty = true;
            }
            EngineCommand::SetEq(gains, enabled) => self.apply_eq(gains, enabled),
            EngineCommand::SetFir(source) => self.apply_fir(source),
            EngineCommand::SetCrossfade(ms) => {
                self.crossfade_ms = ms.min(12000);
                self.state_dirty = true;
            }
            EngineCommand::SetGapless(g) => {
                self.gapless = g;
                self.state_dirty = true;
            }
            EngineCommand::SetAbLoop(ab) => {
                if let Some((a, b)) = ab {
                    if b <= a || b > self.duration_ms {
                        self.notice = Some("AB 区间需在当前歌曲时长内，且 B 晚于 A".into());
                        self.state_dirty = true;
                        return;
                    }
                self.experience.pending_a = Some(a);
                self.experience.stop = "off".into();
                self.sleep_deadline = None;
                self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
                self.invalidate_incoming();
                } else {
                    self.clear_ab();
                }
                self.ab_loop = ab;
                let (a, b) = ab.unwrap_or((0, 0));
                self.shared.ab_a.store(a, Ordering::Relaxed);
                self.shared.ab_b.store(b, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::SetSleepTimer(secs) => {
                self.experience.stop = if secs.is_some() { "countdown" } else { "off" }.into();
                match secs {
                    Some(s) if s > 0 => {
                        self.sleep_deadline = Some(Instant::now() + Duration::from_secs(s));
                        self.sleep_pause_at = None;
                        self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
                    }
                    _ => {
                        self.sleep_deadline = None;
                        self.sleep_pause_at = None;
                        self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
                    }
                }
                self.state_dirty = true;
            }
            EngineCommand::Shutdown(_) => {}
        }
    }

    // ---------- 曲目装载与队列 ----------

}
