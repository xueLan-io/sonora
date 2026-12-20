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
use crate::audio::device_session::DeviceSession;
use crate::audio::format::SpeakerLayout;
use crate::audio::eq::Equalizer;
use crate::audio::io_bridge::{CallbackIo, RingIo};
use crate::audio::output::resolve_device;
use crate::audio::pipeline::TrackPipeline;
use crate::audio::{device_memory, device_notify, io_bridge, keep_awake, listening, output, output_stats, shared, state_delivery};
use crate::db::Db;
use crate::models::{PlayerState, Track};
use crate::util;
impl Engine {
    /// 本次打开输出时希望协商的采样率：独占跟随源，共享交给 Windows 混音器。
    pub(super) fn desired_session_rate(&self) -> u32 {
        if self.exclusive {
            normalize_source_rate(self.source_rate)
        } else {
            OUT_RATE
        }
    }


    /// 当前曲目的源布局：多声道直达的上限。未知声道数（0）按立体声处理。
    pub(super) fn source_layout(&self) -> SpeakerLayout {
        self.current
            .as_ref()
            .and_then(|track| SpeakerLayout::from_channels(track.channels))
            .unwrap_or(SpeakerLayout::Stereo)
    }

    /// 按当前策略与设备能力推导的目标布局（与 `DeviceSession::open` 同一套推导，
    /// 用于判断是否需要为声道变化重开会话）。
    ///
    /// 返回 `None` 表示当前没有会话、设备原生布局未知：这时不能假设设备只有
    /// 立体声，否则「首曲就是 5.1」会被判成布局没变而不重开，永远停在立体声。
    pub(super) fn wanted_layout(&self) -> Option<SpeakerLayout> {
        if !self.exclusive {
            return Some(SpeakerLayout::Stereo);
        }
        let device = self.output_session.as_ref()?.device_layout;
        let policy = crate::audio::format::MappingPolicy::from_u8(
            self.shared
                .channel_mapping
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        Some(crate::audio::device_session::select_layout(
            true,
            policy,
            self.source_layout(),
            device,
        ))
    }

    /// 独占会话是否处于无重采样的 Bit-Perfect 状态：设备协商率必须同时等于
    /// 会话供数率和当前源采样率，否则管线或独占线程至少有一处在做重采样。
    /// 卷积校正会改写每一个样本，开着就不再是 Bit-Perfect。
    pub(super) fn bit_perfect_active(&self) -> bool {
        self.exclusive
            && self.fir_source.is_none()
            && self.out_rate == normalize_source_rate(self.source_rate)
            && self
                .output_session
                .as_ref()
                .is_some_and(|session| session.bit_perfect)
    }


    /// 曲目切换时按源采样率重建独占会话。共享模式或目标不受支持时保持默认
    /// 48 kHz，由既有重采样链继续工作。失败会尝试以旧采样率重开，避免把
    /// 输出留在不可用状态。
    pub(super) fn reopen_session_for_rate(&mut self, desired: u32) {
        let desired = normalize_source_rate(desired);
        if !self.exclusive || self.device_name.is_none() {
            return;
        }
        let same_rate = desired == self.out_rate;
        let same_layout = self
            .wanted_layout()
            .map_or(false, |layout| layout == self.out_layout);
        if same_rate && same_layout {
            return;
        }
        // 设备不支持该采样率时会回退到其他可用采样率；同一请求已协商过一次就
        // 不再重开会话，避免每首同采样率曲目都中断一次输出。声道变化不受此限。
        if same_layout
            && self
                .output_session
                .as_ref()
                .is_some_and(|session| session.requested_rate == desired)
        {
            return;
        }
        let old_rate = self.out_rate;
        let position = self.build_state().position_ms;
        self.shared.playing.store(false, Ordering::Release);
        self.output_session.take();
        #[cfg(test)]
        let open = self.output_opener.unwrap_or(DeviceSession::open);
        #[cfg(not(test))]
        let open = DeviceSession::open;
        let (producer, session, notice) = open(
            self.shared.clone(),
            self.preferred_device.as_deref(),
            true,
            self.output_error_tx.clone(),
            desired,
            None,
            self.source_layout(),
        );
        self.producer = producer;
        self.device_name = session.name.clone();
        self.out_rate = session.rate;
        self.out_layout = session.layout;
        self.notice = notice;
        let opened = self.device_name.is_some();
        self.output_session = Some(session);
        if !opened {
            let (producer, session, notice) = open(
                self.shared.clone(),
                self.preferred_device.as_deref(),
                true,
                self.output_error_tx.clone(),
                old_rate,
                None,
                self.source_layout(),
            );
            self.producer = producer;
            self.device_name = session.name.clone();
            self.out_rate = session.rate;
        self.out_layout = session.layout;
            self.notice = notice;
            self.output_session = Some(session);
        }
        if self.output_session.as_ref().is_some_and(|s| s.other_streams || s.bluetooth)
            && self.device_name.is_none()
            && !self.auto_switch_disabled()
        {
            #[cfg(test)]
            let reopen = self.output_opener.unwrap_or(DeviceSession::open);
            #[cfg(not(test))]
            let reopen = DeviceSession::open;
            let _ = self.fallback_exclusive_to_shared(reopen);
        } else if self.device_name.is_none() && self.auto_switch_disabled() {
            self.notice = Some("独占输出不可用；已禁止自动切换到共享模式，请手动处理设备占用".into());
        }
        // 旧管线仍按旧采样率构造，必须重建后再按原位置继续。
        self.rebuild_pipeline_for_rate(position);
        self.state_dirty = true;
    }


    /// 输出会话采样率变化后重建当前曲目的解码/重采样管线。
    pub(super) fn rebuild_pipeline_for_rate(&mut self, position_ms: u64) {
        if self.pipeline.is_none() {
            return;
        }
        let Some(track) = self.current.clone() else {
            return;
        };
        if self.pipeline.as_ref().is_some_and(|pipeline| {
            pipeline.out_rate() == self.out_rate && pipeline.channels() == self.out_channels()
        }) {
            let _ = self.do_seek(position_ms);
            return;
        }
        match TrackPipeline::open_at(
            &PathBuf::from(&track.path),
            self.out_rate,
            self.out_channels(),
            self.speed,
            track.cue_start_ms,
        ) {
            Ok(pipeline) => {
                self.pipeline = Some(pipeline);
                self.attach_fir();
                let _ = self.do_seek(position_ms);
            }
            Err(error) => {
                self.pipeline = None;
                self.playing = false;
                self.notice = Some(format!("无法按 {} Hz 重建输出：{error}", self.out_rate));
            }
        }
    }


    /// 同端点打开失败的宽限期判定：连续 3 次且持续 5 秒以上才规避，
    /// 给蓝牙接入过渡期留出重试窗口。
    pub(super) fn reconnect_failures_due(&self) -> bool {
        matches!(
            &self.open_failure,
            Some((_, since, count)) if *count >= 3 && since.elapsed() >= Duration::from_secs(5)
        )
    }


    /// 重连后记录打开结果：成功清空失败追踪与规避；失败按端点聚合。
    pub(super) fn track_open_failure(&mut self) {
        if self.device_name.is_some() {
            self.open_failure = None;
            self.shunned_endpoint = None;
            return;
        }
        let current = self
            .output_session
            .as_ref()
            .and_then(|session| session.endpoint_id.clone());
        match current {
            Some(id) => match &mut self.open_failure {
                Some((endpoint, _, count)) if *endpoint == id => {
                    *count += 1;
                }
                _ => self.open_failure = Some((id, Instant::now(), 1)),
            },
            None => self.open_failure = None,
        }
    }


    /// 用户主动点「重新连接 / 切换设备」时解除自动规避：规避只服务于无人值守的
    /// 周期重试，不能把显式操作也锁在 30 秒封锁期里。
    pub(super) fn clear_output_failure_guard(&mut self) {
        self.shunned_endpoint = None;
        self.open_failure = None;
        self.reconnect_exclude = None;
    }


    pub(super) fn reconnect_output(&mut self) {
        if self.experience.owners.iter().any(|s| s.starts_with("MV:")) {
            self.output_session.take();
            output_stats::suspend();
            return;
        }
        // 死端点规避：同一端点连续打开失败且超过宽限期后临时避开，让输出落到
        // 其余可用设备（蓝牙待机端点仍在枚举里、默认指针仍指向它时会无限重开）。
        let mut exclude = self.reconnect_exclude.take();
        if let Some((endpoint, _, _)) = &self.open_failure {
            if self.shunned_endpoint.is_none() && self.reconnect_failures_due() {
                self.shunned_endpoint = Some((endpoint.clone(), Instant::now()));
            }
        }
        if let Some((endpoint, armed_at)) = &self.shunned_endpoint {
            // 规避一段时间后放行一次重试；仍失败会在下一轮重新进入规避。
            if armed_at.elapsed() <= Duration::from_secs(30) {
                exclude = Some(endpoint.clone());
            } else {
                self.shunned_endpoint = None;
                self.open_failure = None;
            }
        }
        let position = self.build_state().position_ms;
        self.shared.playing.store(false, Ordering::Release);
        self.output_session.take();
        #[cfg(test)]
        let open = self.output_opener.unwrap_or(DeviceSession::open);
        #[cfg(not(test))]
        let open = DeviceSession::open;
        let (producer, session, notice) = open(
            self.shared.clone(),
            self.preferred_device.as_deref(),
            self.exclusive,
            self.output_error_tx.clone(),
            self.desired_session_rate(),
            exclude.as_deref(),
            self.source_layout(),
        );
        self.producer = producer;
        self.device_name = session.name.clone();
        self.out_rate = session.rate;
        self.out_layout = session.layout;
        self.output_session = Some(session);
        self.notice = notice;
        self.track_open_failure();
        // 蓝牙设备常拒绝独占模式；设备被其他应用的活跃会话占用时同样避让：
        // 失败时自动落地共享并持久化，而不是停在“输出不可用”。
        if self.device_name.is_none()
            && !self.preferred_device.as_deref().is_some_and(output::direct_device)
            && self.exclusive
            && self
                .output_session
                .as_ref()
                .is_some_and(|session| session.bluetooth || session.other_streams)
        {
            self.fallback_exclusive_to_shared(open);
        }
        if self.device_name.is_none() {
            self.output_lost(
                self.notice
                    .clone()
                    .unwrap_or_else(|| "输出设备不可用，已暂停；连接后请手动继续".into()),
            );
        } else {
            if self.experience.status == "output-unavailable" {
                self.experience.status = "paused".into();
                self.notice = Some(if self.resume_after_reconnect {
                    "输出设备已切换，继续播放".into()
                } else {
                    "输出已连接，可以继续播放".into()
                });
            }
            if self.resume_after_reconnect && self.pipeline.is_some() {
                self.playing = true;
            }
            // 只在成功时清除；失败重试期间保留，蓝牙接入过渡期常需多次重试，
            // 最终连上仍应自动续播。用户操作会另行清除（见 handle_command）。
            self.resume_after_reconnect = false;
        }
        if self.pipeline.is_some() {
            if self
                .pipeline
                .as_ref()
                .is_some_and(|pipeline| {
                    pipeline.out_rate() != self.out_rate
                        || pipeline.channels() != self.out_channels()
                })
            {
                self.rebuild_pipeline_for_rate(position);
            } else {
                let _ = self.do_seek(position);
            }
        }
        self.shared.playing.store(self.playing, Ordering::Release);
        self.state_dirty = true;
    }


    /// 用户开启“禁止自动切换”后，所有独占↔共享的自动动作都必须跳过。
    /// 显式切换命令（ConfigureOutput / SwitchOutputMode）不受此限制。
    pub(super) fn auto_switch_disabled(&self) -> bool {
        self.shared
            .exclusive_auto_switch_disabled
            .load(Ordering::Relaxed)
    }


    /// 独占失败时自动落地共享模式并持久化设置。
    /// 返回 false 表示共享也不可用（保留原会话）。
    pub(super) fn fallback_exclusive_to_shared(&mut self, open: SessionOpener) -> bool {
        // 强制独占：禁止一切自动降级到系统共享通道；保留当前会话不动。
        if self.preferred_device.as_deref().is_some_and(output::direct_device) {
            return false;
        }
        if self.auto_switch_disabled() {
            self.notice = Some("独占输出异常；已禁止自动切换到共享模式，保持独占配置".into());
            self.state_dirty = true;
            return false;
        }
        let Some(previous) = self.output_session.take() else {
            return false;
        };
        let failed_session = previous.stats.snapshot();
        let cause = if previous.other_streams
            || failed_session["other_active_sessions"].is_array()
        {
            "other-streams"
        } else {
            "bluetooth"
        };
        let notice_text = if cause == "other-streams" {
            OTHER_STREAMS_FALLBACK
        } else {
            BLUETOOTH_SHARED_FALLBACK
        };
        let reason = self
            .notice
            .clone()
            .or_else(|| failed_session["error"].as_str().map(str::to_string))
            .unwrap_or_else(|| "独占设备不可用".into());
        let (producer, session, notice) = open(
            self.shared.clone(),
            self.preferred_device.as_deref(),
            false,
            self.output_error_tx.clone(),
            OUT_RATE,
            None,
            SpeakerLayout::Stereo,
        );
        self.producer = producer;
        self.notice = notice;
        self.device_name = session.name.clone();
        self.out_rate = session.rate;
        self.out_layout = session.layout;
        self.output_session = Some(session);
        if self.device_name.is_none() {
            // 共享也不可用：恢复原会话（避让路径下它仍可正常独占）。
            self.device_name = previous.name.clone();
            self.out_rate = previous.rate;
            self.out_layout = previous.layout;
            self.output_session = Some(previous);
            if let Some(session) = &self.output_session {
                session.stats.update(serde_json::json!({
                    "exclusive_fallback":{"transport":cause,"reason":reason,"shared_fallback_failed":true,"failed_session":failed_session},
                    "exclusive_failure_reason":reason,
                }));
            }
            self.notice = Some(if cause == "other-streams" {
                format!("{reason}；共享模式也不可用，已保留原独占输出")
            } else {
                format!("{reason}；蓝牙独占与共享模式均不可用，已暂停并保留位置")
            });
            self.state_dirty = true;
            return false;
        }
        self.exclusive = false;
        self.notice = Some(notice_text.into());
        self.state_dirty = true;
        if let Some(session) = &self.output_session {
            session.stats.update(serde_json::json!({
                "exclusive_fallback":{"transport":cause,"reason":reason,"notice":notice_text,"failed_session":failed_session,"transient":cause=="other-streams"},
                "exclusive_failure_reason":reason,
            }));
        }
        // 独占失败只降级运行态，不动用户意图（exclusive_preferred）也不写设置。
        // 不再用计时器在播放中途反复重试——那会拆掉正常出声的共享流，蓝牙驱动
        // 里刚拆的流未放干净时重开又失败，形成来回抖动。重试只在下一个边界
        // （用户拨开关 / 设备重连 / 重启）发生。
        self.exclusive_failure = Some(ExclusiveFailure {
            transport: cause,
            reason: reason.clone(),
        });
        if let Some(session) = &self.output_session {
            session.stats.update(serde_json::json!(
                {"exclusive_recovery":{"armed":false,"reason":reason},
                 "exclusive_recovery_state":{"transport":cause,"reason":reason,"armed":false}}
            ));
        }
        true
    }


    /// 用户显式切换输出设备成功：记入设备记忆（chosen），供智能策略下次自动接管。
    pub(super) fn record_device_choice(&mut self, device: &Option<String>, previous: &Option<String>) {
        let Some(name) = device else {
            return;
        };
        if device == previous || name.is_empty() {
            return;
        }
        self.device_memory.mark_chosen(name, device_memory::now_ms());
        self.device_memory.save(&self.db);
    }


    /// 巡检渲染端点集合，识别新接入的设备并按策略武装自动接管。
    /// 首轮只建立基线；"manual" 策略不接管；smart 只接管记忆中被用户选过的设备。
    /// S203：插孔空置（驱动仍枚举、实际未接入）的端点不算基线里的可用设备，
    /// 重新插上时按"新接入"处理；它们也不会触发自动切换，偏好仍保留在设置里。
    pub(super) fn handle_endpoint_changes(&mut self) {
        let endpoints = output::list_endpoints_with_state();
        let ids: std::collections::HashSet<String> = endpoints
            .iter()
            .filter(|(_, _, live)| *live)
            .filter_map(|(id, _, _)| id.clone())
            .collect();
        let Some(baseline) = self.known_endpoints.replace(ids) else {
            return;
        };
        let policy =
            shared::DeviceSwitchPolicy::from_u8(self.shared.device_switch_policy.load(Ordering::Relaxed));
        if self.pending_new_device.is_some() {
            return;
        }
        let current_device = self.device_name.clone();
        let excluded = |id: &str| self.currently_excluded(id);
        let endpoints: Vec<(Option<String>, String)> = endpoints
            .into_iter()
            .filter(|(_, _, live)| *live)
            .map(|(id, name, _)| (id, name))
            .collect();
        let added = added_endpoint_names(
            &baseline,
            &endpoints,
            current_device.as_deref(),
            &excluded,
        );
        let taken = takeover_candidates(&added, policy, &self.device_memory);
        if let Some(name) = taken.into_iter().next() {
            self.pending_new_device = Some(PendingNewDevice {
                name,
                deadline: Instant::now() + NEW_DEVICE_GRACE,
            });
        } else if let Some(name) = added.first() {
            // 陌生设备不自动切，但要让用户知道有新设备可切。
            self.notice = Some(format!("新输出设备已连接：{name}（可在设置中切换）"));
            self.state_dirty = true;
        }
    }


    /// 端点是否处于规避期（死端点闪断重连时不当作“新设备”）。
    pub(super) fn currently_excluded(&self, endpoint_id: &str) -> bool {
        self.reconnect_exclude.as_deref() == Some(endpoint_id)
            || self
                .shunned_endpoint
                .as_ref()
                .is_some_and(|(id, _)| id == endpoint_id)
    }


    /// 执行/重试新设备接管：沿用当前独占意图切换，宽限期内失败重试，超时放弃。
    /// 自动动作不退出热插拔兜底；成功后把设备写回设置，保证下次启动一致。
    pub(super) fn attempt_new_device_takeover(&mut self) {
        let Some(pending) = self.pending_new_device.as_ref() else {
            return;
        };
        let name = pending.name.clone();
        let deadline = pending.deadline;
        if self.experience.owners.iter().any(|s| s.starts_with("MV:")) {
            return;
        }
        let expired = Instant::now() > deadline;
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let result = self.auto_switch_device(
            Some(name.clone()),
            self.exclusive_preferred,
            &cancelled,
        );
        match result {
            Ok(_) => {
                self.pending_new_device = None;
                self.device_memory.mark_used(&name, device_memory::now_ms());
                self.device_memory.save(&self.db);
                self.notice = Some(format!("已自动切换到新输出设备：{name}"));
                self.state_dirty = true;
                self.persist_output_device(&name);
            }
            Err(_) if !expired => {
                // 端点刚上电常打不开（蓝牙服务初始化）：留在当前输出，
                // 下一拍巡检重试，直到宽限期结束。
            }
            Err(_) => {
                self.pending_new_device = None;
                self.notice = Some(format!("新输出设备 {name} 暂不可用，已保持当前输出"));
                self.state_dirty = true;
            }
        }
    }


    /// 自动设备切换（新设备接管/恢复重取共用）：沿用当前设备或指定设备，
    /// 失败回滚；与用户显式切换不同，不退出热插拔兜底模式。
    pub(super) fn auto_switch_device(
        &mut self,
        device: Option<String>,
        exclusive: bool,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<OutputConfig, String> {
        let fallback = self.hotplug_fallback.clone();
        let result = self.change_output(device, exclusive, cancelled, true);
        if self.hotplug_fallback.is_none() {
            self.hotplug_fallback = fallback;
        }
        result
    }


    /// 自动接管成功后把实际设备写回设置并广播（与手动切换语义一致）。
    /// 测试注入 None 时跳过持久化。
    pub(super) fn persist_output_device(&self, device: &str) {
        if let Some(persist) = &self.persist_output_device {
            let _ = persist(Some(device.to_string()));
        }
    }


    /// 写入 DSP 实际使用的十段增益与总开关。
    pub(super) fn apply_eq(&mut self, gains: [f64; 10], enabled: bool) {
        self.eq = gains;
        self.eq_enabled = enabled;
        for (slot, g) in self.shared.eq_gains.iter().zip(gains.iter()) {
            slot.store((*g as f32).to_bits(), Ordering::Relaxed);
        }
        self.shared.eq_enabled.store(enabled, Ordering::Relaxed);
        self.state_dirty = true;
    }


    /// 输出设备真正变化后，按设置自动套用匹配的设备曲线；没有匹配时恢复被它顶掉的通用选择。
    /// 先落盘再进 DSP：写盘失败时两端都保持原状，不会出现界面与声音不一致。
    pub(super) fn sync_device_eq(&mut self) {
        let Some(device) = self.device_name.clone() else {
            return;
        };
        if self.eq_device.as_deref() == Some(device.as_str()) {
            return;
        }
        self.eq_device = Some(device.clone());
        let settings = crate::state::Settings::load(&self.db);
        let (gains, active_eq) = match crate::eq_profiles::decide_device_eq(
            settings.eq_auto_match,
            settings.eq,
            settings.active_eq.as_deref(),
            settings.eq_restore.as_ref(),
            &settings.eq_profiles,
            &device,
        ) {
            crate::eq_profiles::DeviceEqDecision::Keep => return,
            crate::eq_profiles::DeviceEqDecision::Apply(profile) => (profile.gains, Some(profile.id)),
            crate::eq_profiles::DeviceEqDecision::Restore(selection) => {
                (selection.gains, selection.active_eq)
            }
        };
        if self
            .persist_eq
            .as_ref()
            .is_some_and(|persist| persist(&device, gains, active_eq).is_err())
        {
            return;
        }
        self.apply_eq(gains, self.eq_enabled);
    }


    /// 用户选定的设备被拔掉时记住原配置（含独占），切回系统默认设备继续播放。
    /// 不写设置——用户偏好原样保留，设备插回后自动恢复。
    pub(super) fn arm_hotplug_fallback_if_needed(&mut self, preferred_missing: bool) {
        if self.preferred_device.as_deref().is_some_and(output::direct_device) {
            return;
        }
        if !preferred_missing || self.hotplug_fallback.is_some() || self.preferred_device.is_none()
        {
            return;
        }
        self.hotplug_fallback = Some(OutputConfig {
            device: self.preferred_device.clone(),
            exclusive: self.exclusive,
        });
        self.preferred_device = None;
        self.exclusive = false;
    }


    /// 热插拔恢复：用户原设备重新可用时切回原设备与独占设置并续播。
    /// `device_available` 由调用方注入（生产路径为按名解析设备）。
    pub(super) fn try_hotplug_restore(&mut self, device_available: &dyn Fn(&str) -> bool) -> bool {
        let Some(original) = self.hotplug_fallback.clone() else {
            return false;
        };
        let Some(name) = original.device.as_deref() else {
            return false;
        };
        if !device_available(name) {
            return false;
        }
        let was_playing = self.playing;
        self.preferred_device = original.device.clone();
        self.exclusive = original.exclusive;
        self.hotplug_fallback = None;
        self.resume_after_reconnect |= was_playing;
        self.notice = Some(format!("检测到原输出设备 {name} 重新连接，正在恢复原设置"));
        self.reconnect_output();
        if self.device_name.is_some() {
            self.notice = Some(format!("已恢复原输出设备：{name}"));
        }
        self.device_name.is_some()
    }


    #[cfg(test)]
    pub(super) fn apply_output_config(
        &mut self,
        device: Option<String>,
        exclusive: bool,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String> {
        self.change_output(device, exclusive, cancelled, true)
            .map(|_| ())
    }

    pub(super) fn change_output(
        &mut self,
        device: Option<String>,
        exclusive: bool,
        cancelled: &std::sync::atomic::AtomicBool,
        rollback_on_failure: bool,
    ) -> Result<OutputConfig, String> {
        if cancelled.load(Ordering::Acquire) {
            return Err("输出切换已取消".into());
        }
        // 用户显式切换/重新连接输出即退出热插拔兜底与自动规避，以新配置为准
        self.hotplug_fallback = None;
        self.clear_output_failure_guard();
        if self.experience.owners.iter().any(|s| s.starts_with("MV:")) {
            return Err("请结束 MV 播放后再切换音频输出".into());
        }
        if device.as_deref().is_some_and(output::direct_device) && !exclusive {
            return Err("请先选择普通输出设备再使用共享模式".into());
        }
        let old_device = self.preferred_device.clone();
        let old_exclusive = self.exclusive;
        let was_playing = self.playing;
        let position = self.build_state().position_ms;
        self.preferred_device = device;
        self.exclusive = exclusive;
        self.reconnect_output();
        if self.device_name.is_some() && !cancelled.load(Ordering::Acquire) {
            // 蓝牙独占回退共享后 exclusive 已被改回 false，返回实际生效的配置。
            return Ok(OutputConfig {
                device: self.preferred_device.clone(),
                exclusive: self.exclusive,
            });
        }
        let error = if cancelled.load(Ordering::Acquire) {
            "输出切换已取消".into()
        } else {
            self.notice
                .clone()
                .unwrap_or_else(|| "所选输出不可用".into())
        };
        if !rollback_on_failure {
            self.output_lost(error.clone());
            return Err(error);
        }
        let failed_session = self
            .output_session
            .as_ref()
            .map(|session| session.stats.snapshot());
        self.preferred_device = old_device;
        self.exclusive = old_exclusive;
        self.reconnect_output();
        let restored = self.device_name.is_some();
        if let Some(session) = &self.output_session {
            session.stats.update(serde_json::json!({"last_failed_switch":failed_session,"last_switch_error":error,"switch_rollback_succeeded":restored}));
        }
        if restored {
            if self.pipeline.is_some() {
                let _ = self.do_seek(position);
            }
            self.playing = was_playing && self.pipeline.is_some();
            self.shared.playing.store(self.playing, Ordering::Release);
        }
        let message = format!(
            "{error}；{}",
            if restored {
                "已恢复原输出设置"
            } else {
                "原输出也不可用，已暂停并保留位置"
            }
        );
        self.notice = Some(message.clone());
        self.state_dirty = true;
        Err(message)
    }


    pub(super) fn cancel_expired_output(&mut self) {
        if self
            .pending_output
            .as_ref()
            .is_some_and(|(cancelled, _)| cancelled.load(Ordering::Acquire))
        {
            let (_, config) = self.pending_output.take().unwrap();
            let exclusive = config.exclusive;
            let result = self.change_output(
                config.device,
                exclusive,
                &std::sync::atomic::AtomicBool::new(false),
                false,
            );
            if result.is_ok() {
                self.exclusive_preferred = exclusive;
            }
            self.notice = Some(match result {
                Ok(_) => "切换输出超时，已恢复原配置".into(),
                Err(error) => format!("切换输出超时，原配置不可用：{error}"),
            });
            self.state_dirty = true;
        }
    }

}
