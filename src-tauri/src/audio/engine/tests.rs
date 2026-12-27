#![allow(unused_imports)]
use crate::audio::state_delivery::{DesktopRateGate, Publisher, DESKTOP_LYRICS_INTERVAL_MS, DESKTOP_LYRICS_SLOW_INTERVAL_MS};
use super::render::FadeGate;
use crate::audio::OUT_RATE;
use super::normalize_source_rate;
use crate::audio::fir::FirSource;
use crate::audio::format::SpeakerLayout;
use super::{RING_SECONDS, FILL_CHUNK, STATE_INTERVAL, FADE_MS, BLUETOOTH_SHARED_FALLBACK, OTHER_STREAMS_FALLBACK, EngineCommand, OutputConfig, OutputSwitch, ExclusiveFailure, PendingNewDevice, NEW_DEVICE_GRACE, added_endpoint_names, takeover_candidates, AudioEngine, Engine, OutputOpener, SessionOpener, EngineServices, engine_thread};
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
    use super::*;
    #[test]
    fn late_cancel_rolls_back_and_stale_confirmation_cannot_confirm_another_request() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        engine.preferred_device = Some("new output".into());
        let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
        engine.pending_output = Some((
            token.clone(),
            OutputConfig {
                device: None,
                exclusive: false,
            },
        ));
        engine.handle_command(EngineCommand::ConfirmOutput(Arc::new(
            std::sync::atomic::AtomicBool::new(false),
        )));
        assert!(engine.pending_output.is_some());
        token.store(true, Ordering::Release);
        engine.cancel_expired_output();
        assert!(engine.pending_output.is_none());
        assert_eq!(engine.preferred_device, None);
        assert_eq!(engine.device_name.as_deref(), Some("shared test"));
        assert!(engine.notice.as_deref().unwrap().contains("超时"));
    }
    fn simulated_output(
        _: Arc<Shared>,
        device: Option<&str>,
        exclusive: bool,
        _: Sender<output::OutputError>,
        rate: u32,
        _: Option<&str>,
        _: SpeakerLayout,
    ) -> (Producer<f32>, DeviceSession, Option<String>) {
        let resolved = match device {
            Some("missing") => None,
            other => other.or(Some("shared test")),
        };
        DeviceSession::simulated(resolved, exclusive, false, rate)
    }
    /// 健康会话：独占/共享都能打开，名称固定，采样率按协商值返回。
    fn simulated_open_ok(
        _: Arc<Shared>,
        device: Option<&str>,
        _: bool,
        _: Sender<output::OutputError>,
        rate: u32,
        _: Option<&str>,
        _: SpeakerLayout,
    ) -> (Producer<f32>, DeviceSession, Option<String>) {
        let name = device.unwrap_or("dac");
        let (producer, mut session, _) =
            DeviceSession::simulated(Some(name), false, false, rate);
        session.name = Some(name.to_string());
        session.endpoint_id = Some(format!("endpoint-{name}"));
        session.bit_perfect = true;
        (producer, session, None)
    }

    fn track_at(name: &str, rate: u32) -> Track {
        let mut track = playable_wav_duration(name, 10_000);
        track.sample_rate = rate;
        track
    }

    #[test]
    fn source_rate_normalization_handles_dsd_and_invalid_tags() {
        assert_eq!(normalize_source_rate(44_100), 44_100);
        assert_eq!(normalize_source_rate(2_822_400), 44_100);
        assert_eq!(normalize_source_rate(5_644_800), 88_200);
        assert_eq!(normalize_source_rate(11_289_600), 176_400);
        assert_eq!(normalize_source_rate(0), OUT_RATE);
        assert_eq!(normalize_source_rate(7_000), OUT_RATE);
    }

    #[test]
    fn exclusive_follows_source_rate_and_reports_bit_perfect() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        engine.exclusive = true;
        let track = track_at("bit-perfect-441", 44_100);
        engine.load_track(track.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        let state = engine.build_state();
        assert_eq!(state.output_rate, 44_100);
        assert!(state.bit_perfect);
        assert_eq!(engine.ms_to_frames(1_000), 44_100);
        assert_eq!(engine.frames_to_ms(44_100), 1_000);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn shared_mode_keeps_default_rate_regardless_of_source() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        engine.exclusive = false;
        let track = track_at("shared-96k", 96_000);
        engine.load_track(track.clone(), 0);
        assert_eq!(engine.out_rate, 48_000);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 48_000);
        let state = engine.build_state();
        assert_eq!(state.output_rate, 48_000);
        assert!(!state.bit_perfect);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn unsupported_exclusive_rate_falls_back_to_a_supported_rate() {
        let mut engine = engine();
        engine.exclusive = true;
        // 设备只接受 44.1 kHz：请求 192 kHz 时应落到 44.1 kHz 并标记非 Bit-Perfect。
        engine.output_opener = Some(|_, device, exclusive, _, rate, _, _| {
            let chosen = if exclusive && rate == 192_000 { 44_100 } else { rate };
            let name = device.unwrap_or("dac");
            let (producer, mut session, _) =
                DeviceSession::simulated(Some(name), false, false, chosen);
            session.name = Some(name.to_string());
            session.requested_rate = rate;
            (producer, session, None)
        });
        let track = track_at("unsupported-192k", 192_000);
        engine.load_track(track.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        assert!(!engine.build_state().bit_perfect);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn bit_perfect_requires_session_rate_to_match_source_rate() {
        let mut engine = engine();
        engine.exclusive = true;
        // 模拟已打开的设备会话：设备只有 44.1 kHz（会话内部无二次转换），
        // 但本轮启动请求的是 48 kHz。
        let (_, mut session, _) =
            DeviceSession::simulated(Some("dac"), false, false, 44_100);
        session.name = Some("dac".into());
        session.bit_perfect = true;
        session.requested_rate = 48_000;
        engine.device_name = Some("dac".into());
        engine.out_rate = 44_100;
        engine.output_session = Some(session);
        let high = track_at("bit-perfect-48-on-441", 48_000);
        engine.load_track(high.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        assert!(
            !engine.build_state().bit_perfect,
            "48 kHz 源在 44.1 kHz 会话上仍有重采样，不能报 Bit-Perfect"
        );
        let native = track_at("bit-perfect-441", 44_100);
        engine.load_track(native.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert!(engine.build_state().bit_perfect);
        std::fs::remove_file(high.path).unwrap();
        std::fs::remove_file(native.path).unwrap();
    }

    #[test]
    fn repeated_unsupported_request_does_not_reopen_the_session() {
        static OPENS: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        OPENS.store(0, Ordering::SeqCst);
        let mut engine = engine();
        engine.exclusive = true;
        engine.output_opener = Some(|_, device, exclusive, _, rate, _, _| {
            OPENS.fetch_add(1, Ordering::SeqCst);
            let chosen = if exclusive && rate == 192_000 { 44_100 } else { rate };
            let name = device.unwrap_or("dac");
            let (producer, mut session, _) =
                DeviceSession::simulated(Some(name), false, false, chosen);
            session.name = Some(name.to_string());
            session.requested_rate = rate;
            (producer, session, None)
        });
        let first = track_at("same-request-a", 192_000);
        engine.load_track(first.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        let opens = OPENS.load(Ordering::SeqCst);
        // 设备仍只支持 44.1 kHz：同一 192 kHz 请求不应再次断开/重开输出。
        let second = track_at("same-request-b", 192_000);
        engine.load_track(second.clone(), 0);
        assert_eq!(OPENS.load(Ordering::SeqCst), opens);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        std::fs::remove_file(first.path).unwrap();
        std::fs::remove_file(second.path).unwrap();
    }

    #[test]
    fn runtime_hot_switch_preserves_track_position_and_follows_rate() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        engine.exclusive = false;
        let track = track_at("hot-switch", 44_100);
        engine.load_track(track.clone(), 2_000);
        engine.playing = true;
        let before = engine.build_state().position_ms;
        let (reply, received) = channel();
        engine.handle_command(EngineCommand::SwitchOutputMode {
            exclusive: true,
            rollback_on_failure: true,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reply,
        });
        let landed = received.recv().unwrap().unwrap();
        assert!(landed.landed.exclusive);
        assert_eq!(engine.preferred_device, None);
        assert!(engine.exclusive);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        assert!(engine.build_state().bit_perfect);
        assert_eq!(engine.current.as_ref().unwrap().id, track.id);
        assert!((engine.build_state().position_ms as i64 - before as i64).abs() < 200);
        // 切回共享：设备不变，采样率回到默认，位置保持
        let (reply, received) = channel();
        engine.handle_command(EngineCommand::SwitchOutputMode {
            exclusive: false,
            rollback_on_failure: true,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reply,
        });
        let landed = received.recv().unwrap().unwrap();
        assert!(!landed.landed.exclusive);
        assert!(!engine.exclusive);
        assert_eq!(engine.out_rate, 48_000);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 48_000);
        assert_eq!(engine.device_name.as_deref(), Some("dac"));
        assert!((engine.build_state().position_ms as i64 - before as i64).abs() < 200);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn failed_hot_switch_rolls_back_to_previous_mode_and_keeps_playing() {
        let mut engine = engine();
        engine.exclusive = false;
        engine.output_opener = Some(|_, device, exclusive, _, rate, _, _| {
            if exclusive {
                return DeviceSession::simulated(None, false, false, rate);
            }
            let name = device.unwrap_or("dac");
            let (producer, mut session, _) =
                DeviceSession::simulated(Some(name), false, false, rate);
            session.name = Some(name.to_string());
            (producer, session, None)
        });
        let track = track_at("hot-switch-fail", 44_100);
        engine.load_track(track.clone(), 1_500);
        engine.playing = true;
        let before = engine.build_state().position_ms;
        let (reply, received) = channel();
        engine.handle_command(EngineCommand::SwitchOutputMode {
            exclusive: true,
            rollback_on_failure: true,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reply,
        });
        let error = received.recv().unwrap().unwrap_err();
        assert!(error.contains("已恢复原输出"), "{error}");
        assert!(!engine.exclusive);
        assert_eq!(engine.out_rate, 48_000);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 48_000);
        assert!(engine.playing);
        assert!((engine.build_state().position_ms as i64 - before as i64).abs() < 200);
        std::fs::remove_file(track.path).unwrap();
    }
    #[test]
    fn failed_exclusive_switch_restores_track_position_playing_and_preference() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        let track = playable_wav_duration("output-rollback", 10_000);
        engine.load_track(track.clone(), 2500);
        engine.playing = true;
        let before = engine.build_state();
        let result =
            engine.apply_output_config(None, true, &std::sync::atomic::AtomicBool::new(false));
        assert!(result.unwrap_err().contains("已恢复原输出"));
        assert!(!engine.exclusive);
        assert_eq!(engine.preferred_device, None);
        assert_eq!(engine.device_name.as_deref(), Some("shared test"));
        assert!(engine.playing);
        assert_eq!(engine.build_state().position_ms, before.position_ms);
        assert_eq!(engine.current.as_ref().unwrap().id, track.id);
        assert_eq!(engine.volume, before.volume);
        assert!(!crate::state::Settings::load(&engine.db).wasapi_exclusive);
        std::fs::remove_file(track.path).unwrap();
    }
    #[test]
    fn failed_rollback_pauses_at_same_position_and_cancelled_or_mv_requests_do_not_open() {
        let mut engine = engine();
        let track = playable_wav_duration("output-failed-rollback", 10_000);
        engine.load_track(track.clone(), 3000);
        engine.playing = true;
        engine.preferred_device = Some("missing".into());
        engine.output_opener = Some(simulated_output);
        let position = engine.build_state().position_ms;
        assert!(engine
            .apply_output_config(None, true, &std::sync::atomic::AtomicBool::new(false))
            .unwrap_err()
            .contains("原输出也不可用"));
        assert!(!engine.playing);
        assert_eq!(engine.build_state().position_ms, position);
        engine.output_opener =
            Some(|_, _, _, _, _, _, _| panic!("cancelled/MV request must not open a device"));
        assert!(engine
            .apply_output_config(None, false, &std::sync::atomic::AtomicBool::new(true))
            .is_err());
        engine.experience.owners.insert("MV:test".into());
        assert!(engine
            .apply_output_config(None, false, &std::sync::atomic::AtomicBool::new(false))
            .unwrap_err()
            .contains("MV"));
        assert_eq!(engine.preferred_device.as_deref(), Some("missing"));
        std::fs::remove_file(track.path).unwrap();
    }
    /// 测试引擎的临时库中 app_settings 的独占标志（断言“不写回设置”用）。
    fn stored_exclusive_flag(db: &Db) -> bool {
        crate::state::Settings::load(db).wasapi_exclusive
    }

    fn seed_exclusive_flag(db: &Db, enabled: bool) {
        let mut settings = crate::state::Settings::load(db);
        settings.wasapi_exclusive = enabled;
        db.set_setting("app_settings", &serde_json::to_string(&settings).unwrap())
            .unwrap();
    }

    #[test]
    fn bluetooth_exclusive_failure_lands_shared_and_keeps_preference() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        // 用户设置里开着独占：蓝牙失败回退共享后，设置与意图都必须原样保留，
        // 但不再武装计时重试——只有下一个边界（用户切换/设备重连/重启）才重试。
        seed_exclusive_flag(&engine.db, true);
        // apply_output_config 直连 change_output（绕过 handler）：handler 会把
        // 用户请求写入意图，这里手动对齐该前置状态。
        engine.exclusive_preferred = true;
        let track = playable_wav_duration("bt-fallback", 10_000);
        engine.load_track(track.clone(), 2500);
        engine.playing = true;
        let before = engine.build_state().position_ms;
        let landed = engine.apply_output_config(
            Some("蓝牙耳机".into()),
            true,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(landed.is_ok(), "蓝牙独占失败应自动落地共享而不是报错");
        assert!(!engine.exclusive);
        assert!(engine.exclusive_preferred, "蓝牙硬失败不得清除用户意图");
        assert_eq!(
            engine.exclusive_failure.as_ref().map(|f| f.transport),
            Some("bluetooth")
        );
        assert_eq!(engine.device_name.as_deref(), Some("蓝牙耳机"));
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("蓝牙"), "提示需说明蓝牙原因：{notice}");
        assert!(notice.contains("已自动切换至共享模式"), "提示需说明已回退：{notice}");
        assert!(
            stored_exclusive_flag(&engine.db),
            "回退只影响运行态，绝不写回设置"
        );
        let snapshot = engine.output_session.as_ref().unwrap().stats.snapshot();
        assert_eq!(snapshot["device_transport"], "bluetooth");
        assert_eq!(
            snapshot["exclusive_fallback"]["notice"],
            BLUETOOTH_SHARED_FALLBACK
        );
        assert!(snapshot["exclusive_fallback"]["reason"].is_string());
        assert_eq!(snapshot["exclusive_recovery"]["armed"], false, "不做计时自动重试");
        // 回退后位置不丢，恢复播放从原位继续。
        assert_eq!(engine.build_state().position_ms, before);
        engine.playing = false;
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn bluetooth_exclusive_failure_with_dead_shared_output_reports_specific_error() {
        let mut engine = engine();
        // 独占与共享都打不开：设备彻底不可用。独占尝试携带蓝牙标记以触发回退。
        engine.output_opener = Some(|shared, device, exclusive, errors, rate, _exclude, _layout| {
            let _ = (shared, device, errors, rate);
            DeviceSession::simulated(
                if exclusive { Some("蓝牙音箱") } else { None },
                exclusive,
                false,
                rate,
            )
        });
        let result = engine.apply_output_config(
            Some("蓝牙音箱".into()),
            true,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(result.unwrap_err().contains("均不可用"));
        assert!(engine.device_name.is_none());
    }

    #[test]
    fn other_streams_yield_exclusive_to_shared_on_switch_keeps_preference() {
        let mut engine = engine();
        // 独占尝试因其他进程的活跃会话避让失败（other_streams 标记），共享可开。
        engine.output_opener = Some(|shared, device, exclusive, errors, rate, _exclude, _layout| {
            let _ = (shared, errors, rate);
            let resolved = match device {
                Some("missing") => None,
                other => other.or(Some("shared test")),
            };
            DeviceSession::simulated(resolved, exclusive, exclusive, rate)
        });
        seed_exclusive_flag(&engine.db, true);
        // apply_output_config 直连 change_output：意图前置为用户请求的独占。
        engine.exclusive_preferred = true;
        let landed = engine.apply_output_config(
            Some("speakers".into()),
            true,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(landed.is_ok(), "避让失败应自动落地共享而不是报错");
        assert!(!engine.exclusive);
        assert!(engine.exclusive_preferred, "避让是运行态降级，意图必须保留");
        assert_eq!(engine.device_name.as_deref(), Some("speakers"));
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("其他应用正在播放"), "{notice}");
        assert!(notice.contains("共享模式"), "{notice}");
        // 引擎与命令层都不再写回设置：避让只降级运行态。
        assert!(stored_exclusive_flag(&engine.db), "避让让出不写回设置");
        let snapshot = engine.output_session.as_ref().unwrap().stats.snapshot();
        assert_eq!(snapshot["exclusive_fallback"]["transport"], "other-streams");
        assert_eq!(snapshot["exclusive_fallback"]["transient"], true);
        assert!(snapshot["exclusive_fallback"]["reason"].as_str().unwrap().contains("其他应用"));
    }

    #[test]
    fn added_endpoint_and_takeover_policy_decisions() {
        let baseline = std::collections::HashSet::from(["ep-old".to_string()]);
        let endpoints = vec![
            (Some("ep-old".into()), "扬声器".into()),
            (Some("ep-new".into()), "WH-1000XM5".into()),
            (Some("ep-flash".into()), "USB DAC".into()),
            (None, "无名端点".into()),
        ];
        let excluded = |id: &str| id == "ep-flash";
        let added = added_endpoint_names(&baseline, &endpoints, Some("扬声器"), &excluded);
        assert_eq!(
            added,
            vec!["WH-1000XM5".to_string()],
            "只报新增、非当前、未规避的端点；无 ID 端点不参与判断"
        );
        // smart：只接管记忆中被手动选过的设备
        let mut memory = device_memory::DeviceMemory::default();
        memory.mark_chosen("USB DAC", 1);
        assert_eq!(
            takeover_candidates(&added, shared::DeviceSwitchPolicy::Smart, &memory),
            Vec::<String>::new(),
            "陌生设备不得自动接管"
        );
        let mut added_dac = added.clone();
        added_dac.push("USB DAC".into());
        assert_eq!(
            takeover_candidates(&added_dac, shared::DeviceSwitchPolicy::Smart, &memory),
            vec!["USB DAC".to_string()],
            "记忆中被选过的设备应被接管"
        );
        assert_eq!(
            takeover_candidates(&added_dac, shared::DeviceSwitchPolicy::Manual, &memory),
            Vec::<String>::new(),
            "manual 策略完全不自动接管"
        );
        assert_eq!(
            takeover_candidates(&added_dac, shared::DeviceSwitchPolicy::Always, &memory),
            vec!["WH-1000XM5".to_string(), "USB DAC".to_string()],
            "always 策略接管全部新设备"
        );
    }

    #[test]
    fn manual_device_choice_is_remembered_for_smart_takeover() {
        let mut engine = engine();
        // 用户从系统默认切到指定设备：记入记忆
        engine.record_device_choice(&Some("WH-1000XM5".into()), &None);
        assert!(engine.device_memory.is_chosen("WH-1000XM5"));
        // 再次选中同一设备不重复计时；切回系统默认不产生记忆
        engine.record_device_choice(&Some("WH-1000XM5".into()), &Some("WH-1000XM5".into()));
        engine.record_device_choice(&None, &Some("WH-1000XM5".into()));
        assert!(engine.device_memory.is_chosen("WH-1000XM5"));
        assert!(engine.device_memory.entry_count() == 1, "系统默认与重复选择不写入记忆");
    }

    #[test]
    fn new_device_takeover_switches_within_grace_then_gives_up() {
        let mut engine = engine();
        // simulated_output：按名解析设备（"missing" 解析失败），接管/放弃路径可验证
        engine.output_opener = Some(simulated_output);
        let (_, session, _) = DeviceSession::simulated(Some("speakers"), false, false, OUT_RATE);
        engine.output_session = Some(session);
        engine.device_name = Some("speakers".into());
        engine.preferred_device = Some("speakers".into());
        // 宽限期内：切到新设备，位置语义由 change_output 保证，记忆与提示就位
        engine.pending_new_device = Some(PendingNewDevice {
            name: "WH-1000XM5".into(),
            deadline: Instant::now() + NEW_DEVICE_GRACE,
        });
        engine.exclusive_preferred = false;
        engine.attempt_new_device_takeover();
        assert!(engine.pending_new_device.is_none());
        assert_eq!(engine.device_name.as_deref(), Some("WH-1000XM5"));
        assert_eq!(engine.preferred_device.as_deref(), Some("WH-1000XM5"));
        assert!(engine.device_memory.record("WH-1000XM5").is_some(), "接管后应刷新记忆");
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("已自动切换到新输出设备"), "{notice}");
        // 超时且打不开：放弃接管，保持当前输出并给出提示
        engine.pending_new_device = Some(PendingNewDevice {
            name: "missing".into(),
            deadline: Instant::now() - Duration::from_secs(1),
        });
        let before_device = engine.device_name.clone();
        engine.attempt_new_device_takeover();
        assert!(engine.pending_new_device.is_none(), "过期任务必须清除");
        assert_eq!(engine.device_name, before_device, "放弃后不得丢失当前输出");
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("暂不可用"), "{notice}");
    }

    #[test]
    fn fade_gate_ramps_in_reaches_full_then_ramps_out_to_silence() {
        // 1 kHz 采样率下 10ms = 10 帧，斜坡逐帧可控
        let mut gate = FadeGate::new(1000);
        assert!(gate.silent());
        let mut data = vec![1.0; 24];
        gate.apply(&mut data, 1);
        let expected = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9];
        for (actual, expect) in data[..10].iter().zip(expected.iter()) {
            assert!((actual - expect).abs() < 1e-5, "{actual} vs {expect}");
        }
        assert_eq!(data[10..], [1.0; 14], "到达满增益后本块内直通");
        // 满增益后 apply 直通（不再改变样本），零开销
        let snapshot = data.clone();
        gate.apply(&mut data, 1);
        assert_eq!(data, snapshot);
        // 满增益后从单位信号淡出
        for sample in data.iter_mut() {
            *sample = 1.0;
        }
        gate.fade_out(&mut data, 1);
        let fade = [0.9, 0.8, 0.7, 0.6, 0.5, 0.4];
        for (actual, expect) in data[..6].iter().zip(fade.iter()) {
            assert!((actual - expect).abs() < 1e-5, "{actual} vs {expect}");
        }
        assert!(gate.silent());
        assert_eq!(data[10..], [0.0; 14], "淡出末段必须归零");
        gate.reset();
        assert!(gate.silent());
    }

    #[test]
    fn pause_fade_pulls_residual_data_to_silence_before_muting() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        for _ in 0..80_000 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960]; // 20ms 块（独占典型值）
        // 预热 40 块使淡入闸达到满增益（480 样本后即满）
        for _ in 0..40 {
            render(&mut samples);
        }
        assert!((samples[959] - 0.4).abs() < 1e-6, "满增益后应直通：{}", samples[959]);
        // 暂停（真实 Pause 同时置 playing=false）：挂起淡出
        shared.pause_fade.store(true, Ordering::Release);
        shared.playing.store(false, Ordering::Release);
        render(&mut samples);
        assert!(samples[0] < 0.4, "淡出块起样本应低于满增益：{}", samples[0]);
        assert_eq!(*samples.last().unwrap(), 0.0, "淡出块末样本必须归零");
        assert!(!shared.pause_fade.load(Ordering::Acquire), "淡出完成后应清除挂起");
        // 暂停后的块全零
        render(&mut samples);
        assert_eq!(samples, [0.0; 960]);
    }

    #[test]
    fn track_switch_fades_out_residual_then_fades_in_new_data() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        for _ in 0..80_000 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960];
        for _ in 0..40 {
            render(&mut samples);
        }
        // 切歌（load_track 序列）：挂起淡出 + flush 一起到达
        shared.pause_fade.store(true, Ordering::Release);
        shared.reset_frames.store(0, Ordering::Relaxed);
        shared.reset_pending.store(true, Ordering::Relaxed);
        shared.flush.store(true, Ordering::Release);
        render(&mut samples);
        assert_eq!(*samples.last().unwrap(), 0.0, "旧曲目末块必须淡出到零");
        render(&mut samples);
        assert_eq!(samples, [0.0; 960], "flush 块为静音");
        assert_eq!(shared.consumed_frames.load(Ordering::Relaxed), 0, "位置已重置");
        // 新曲目数据流入：从静音淡入，无爆音
        for _ in 0..4096 {
            producer.push(0.5).unwrap();
        }
        render(&mut samples);
        assert_eq!(samples[0], 0.0, "新曲目首帧必须从静音开始");
        assert_eq!(samples[1], 0.0, "同一帧的左右声道共用增益");
        assert!(samples[2] > 0.0 && samples[2] < 0.4, "第二帧开始按斜坡爬升：{}", samples[2]);
    }

    #[test]
    fn underrun_gap_resumes_with_fade_in() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        // 恰好供满 40 块（每块 480 帧）：第 41 块数据耗尽
        for _ in 0..38_400 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960];
        for _ in 0..40 {
            render(&mut samples);
        }
        // 数据耗尽：欠载块静音并重置增益
        render(&mut samples);
        assert_eq!(samples, [0.0; 960]);
        // 数据恢复：从静音淡入而非幅度跳变
        for _ in 0..4096 {
            producer.push(0.5).unwrap();
        }
        render(&mut samples);
        assert_eq!(samples[0], 0.0, "欠载恢复必须从静音淡入");
        assert_eq!(samples[1], 0.0, "同一帧的左右声道共用增益");
        assert!(samples[2] > 0.0 && samples[2] < 0.4, "第二帧开始按斜坡爬升：{}", samples[2]);
    }

    #[test]
    fn pause_arms_fade_and_resume_cancels_it() {
        let mut engine = engine();
        let track = playable_wav("fade");
        engine.load_track(track.clone(), 0);
        engine.playing = true;
        assert!(engine.shared.pause_fade.load(Ordering::Acquire), "load_track 应挂起淡出");
        engine.handle_command(EngineCommand::Pause);
        assert!(engine.shared.pause_fade.load(Ordering::Acquire));
        assert!(!engine.shared.playing.load(Ordering::Relaxed));
        engine.handle_command(EngineCommand::Resume);
        assert!(!engine.shared.pause_fade.load(Ordering::Acquire), "快速恢复应取消淡出");
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn keep_awake_follows_playback_and_experience_owners() {
        let mut e = engine();
        assert!(!e.keep_awake_wanted(), "空闲不阻止休眠");
        let track = playable_wav("awake");
        e.load_track(track.clone(), 0);
        e.playing = true;
        assert!(e.keep_awake_wanted(), "播放时阻止休眠");
        e.playing = false;
        assert!(!e.keep_awake_wanted());
        // MV/试听占用音频期间即使引擎暂停也保持唤醒
        e.experience.owners.insert("MV:test".into());
        assert!(e.keep_awake_wanted(), "MV 播放时阻止休眠");
        std::fs::remove_file(track.path).unwrap();
    }

    /// 往测试库里写入一条匹配 AirPods 的玩家设备曲线；当前生效一条自定义曲线。
    fn seed_device_eq(engine: &Engine, auto_match: bool) {
        let mut settings = crate::state::Settings::default();
        settings.eq = [3.0; 10];
        settings.eq_auto_match = auto_match;
        settings.eq_profiles = vec![crate::eq_profiles::EqProfile {
            id: "user:d:airpods".into(),
            name: "AirPods 曲线".into(),
            scope: crate::eq_profiles::EqScope::Device,
            source: crate::eq_profiles::EqSource::User,
            gains: [1.0; 10],
            device_kind: Some(crate::eq_profiles::DeviceKind::Earbuds),
            match_names: vec!["airpods".into()],
            note: String::new(),
        }];
        engine
            .db
            .set_setting("app_settings", &serde_json::to_string(&settings).unwrap())
            .unwrap();
    }

    /// 记录引擎请求落盘的 EQ 选择：(设备, 增益, 曲线 id)。
    type EqWrites = Arc<Mutex<Vec<(String, [f64; 10], Option<String>)>>>;

    /// 与生产闭包同语义的落盘（写回设置，含 eq_restore 迁移），并记下每次请求。
    fn record_eq_writes(engine: &mut Engine) -> EqWrites {
        let writes = EqWrites::default();
        let sink = writes.clone();
        let db = engine.db.clone();
        engine.persist_eq = Some(Arc::new(move |device, gains, active_eq| {
            sink.lock()
                .unwrap()
                .push((device.to_string(), gains, active_eq.clone()));
            let mut latest = crate::state::Settings::load(&db);
            latest.select_eq(gains, active_eq);
            let json = serde_json::to_string(&latest).map_err(|e| e.to_string())?;
            db.set_setting("app_settings", &json).map_err(|e| e.to_string())
        }));
        writes
    }

    /// 模拟前端拖滑杆：只改 eq，不解除 active_eq。
    fn tweak_eq(engine: &Engine, gains: [f64; 10]) {
        let mut settings = crate::state::Settings::load(&engine.db);
        settings.eq = gains;
        let json = serde_json::to_string(&settings).unwrap();
        engine.db.set_setting("app_settings", &json).unwrap();
    }

    #[test]
    fn device_change_auto_applies_and_restores_device_curves() {
        let mut engine = engine();
        seed_device_eq(&engine, true);
        let writes = record_eq_writes(&mut engine);
        engine.eq = [3.0; 10];
        // 切到匹配的设备：设备曲线落盘并写进 DSP，被顶掉的自定义曲线记为可恢复。
        engine.device_name = Some("AirPods Pro".into());
        engine.sync_device_eq();
        assert_eq!(engine.eq, [1.0; 10]);
        let saved = crate::state::Settings::load(&engine.db);
        assert_eq!(saved.active_eq.as_deref(), Some("user:d:airpods"));
        assert_eq!(saved.eq_restore.as_ref().map(|s| s.gains), Some([3.0; 10]));
        // 拖过滑杆后临时丢流、再连回同一设备：不算换设备，不重复判断，手动调整得以保留。
        let mut tweaked = [1.0; 10];
        tweaked[0] = 1.5;
        tweak_eq(&engine, tweaked);
        engine.eq = tweaked;
        engine.device_name = None;
        engine.sync_device_eq();
        engine.device_name = Some("AirPods Pro".into());
        engine.sync_device_eq();
        assert_eq!(engine.eq, tweaked);
        // 切到没有匹配曲线的设备：恢复被顶掉的自定义曲线。
        engine.device_name = Some("显示器".into());
        engine.sync_device_eq();
        assert_eq!(engine.eq, [3.0; 10]);
        let saved = crate::state::Settings::load(&engine.db);
        assert_eq!(saved.active_eq, None);
        assert!(saved.eq_restore.is_none());
        // 全程只落盘两次（套用、恢复）；丢流与重连回同一设备不产生写入。
        assert_eq!(
            *writes.lock().unwrap(),
            vec![
                ("AirPods Pro".to_string(), [1.0; 10], Some("user:d:airpods".to_string())),
                ("显示器".to_string(), [3.0; 10], None),
            ]
        );
    }

    #[test]
    fn device_change_eq_follows_the_auto_match_switch_and_survives_failed_writes() {
        let mut engine = engine();
        seed_device_eq(&engine, false);
        let writes = record_eq_writes(&mut engine);
        engine.eq = [3.0; 10];
        engine.device_name = Some("AirPods Pro".into());
        engine.sync_device_eq();
        assert_eq!(engine.eq, [3.0; 10], "关闭自动匹配时不改动");
        assert!(writes.lock().unwrap().is_empty(), "关闭自动匹配时不落盘");

        // 打开自动匹配但写盘失败：DSP 保持原状，两端不会不一致。
        seed_device_eq(&engine, true);
        engine.persist_eq = Some(Arc::new(|_, _, _| Err("disk full".into())));
        engine.eq_device = None;
        engine.sync_device_eq();
        assert_eq!(engine.eq, [3.0; 10], "落盘失败时不进 DSP");
        assert_eq!(
            crate::state::Settings::load(&engine.db).active_eq,
            None,
            "落盘失败时设置保持原状"
        );
    }

    #[test]
    fn hotplug_unplug_arms_fallback_and_replug_restores_original_config() {
        let mut engine = engine();
        // 打开语义：默认设备共享可开；用户耳机独占/共享均可开；其他设备独占失败
        engine.output_opener = Some(|_, device, exclusive, _, rate, _, _| {
            let resolved = match device {
                Some("missing") => None,
                other => other.or(Some("default out")),
            };
            let fail = exclusive && device != Some("蓝牙耳机");
            DeviceSession::simulated(resolved, fail, false, rate)
        });
        engine.preferred_device = Some("蓝牙耳机".into());
        engine.exclusive = true;
        // 拔掉用户设备：记住原配置并切回系统默认（共享）
        engine.arm_hotplug_fallback_if_needed(true);
        assert_eq!(
            engine.hotplug_fallback.clone().map(|c| c.device),
            Some(Some("蓝牙耳机".into()))
        );
        assert!(engine.hotplug_fallback.as_ref().is_some_and(|c| c.exclusive));
        assert_eq!(engine.preferred_device, None);
        assert!(!engine.exclusive);
        // 兜底已挂起时重复触发不覆盖
        engine.arm_hotplug_fallback_if_needed(true);
        assert!(engine.hotplug_fallback.is_some());
        // 设备未插回：不恢复
        assert!(!engine.try_hotplug_restore(&|name| name != "蓝牙耳机"));
        assert_eq!(engine.preferred_device, None);
        // 插回：恢复原设备与独占设置
        assert!(engine.try_hotplug_restore(&|name| name == "蓝牙耳机"));
        assert_eq!(engine.preferred_device.as_deref(), Some("蓝牙耳机"));
        assert!(engine.exclusive);
        assert!(engine.hotplug_fallback.is_none());
        assert_eq!(engine.device_name.as_deref(), Some("蓝牙耳机"));
        assert!(engine
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("已恢复原输出设备")));
    }

    #[test]
    fn manual_output_switch_exits_hotplug_fallback_mode() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        engine.hotplug_fallback = Some(OutputConfig {
            device: Some("蓝牙耳机".into()),
            exclusive: true,
        });
        engine.preferred_device = None;
        engine.exclusive = false;
        engine
            .apply_output_config(
                Some("speakers".into()),
                false,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap();
        assert!(engine.hotplug_fallback.is_none(), "手动切换应退出兜底模式");
        assert_eq!(engine.preferred_device.as_deref(), Some("speakers"));
    }

    #[test]
    fn replay_gain_scales_output_gain_and_respects_toggle() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        for _ in 0..16_384 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960];
        for _ in 0..3 {
            render(&mut samples);
        }
        assert!((samples[959] - 0.4).abs() < 1e-6, "无 RG 时原始增益：{}", samples[959]);
        // RG 系数 0.5（约 -6 dB）
        shared.replay_gain.store(0.5f32.to_bits(), Ordering::Relaxed);
        render(&mut samples);
        assert!((samples[959] - 0.2).abs() < 1e-6, "RG 应缩放输出：{}", samples[959]);
        // 关闭响度均衡：恢复原始增益
        shared.replay_gain_enabled.store(false, Ordering::Release);
        render(&mut samples);
        assert!((samples[959] - 0.4).abs() < 1e-6, "关闭 RG 后应直通：{}", samples[959]);
    }

    #[test]
    fn replay_gain_factor_combines_tag_gain_and_peak_ceiling() {
        let mut engine = engine();
        let track = playable_wav("rg");
        let mut tagged = track.clone();
        tagged.replay_gain_db = Some(-6.0);
        tagged.replay_gain_peak = Some(0.5);
        engine.load_track(tagged, 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        let expected = 10f64.powf(-6.0 / 20.0) as f32;
        assert!(
            (factor - expected).abs() < 1e-4,
            "峰值上限 +6dB 不收紧 -6dB 增益：{factor} vs {expected}"
        );
        // +9 dB 增益、峰值 0.5（防削波上限 ≈ +6.02 dB）：取较小者
        let mut loud = track.clone();
        loud.replay_gain_db = Some(9.0);
        loud.replay_gain_peak = Some(0.5);
        engine.load_track(loud, 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        assert!((factor - 2.0).abs() < 1e-3, "峰值上限应生效：{factor}");
        // 开关关闭：不再均衡
        engine
            .shared
            .replay_gain_enabled
            .store(false, Ordering::Release);
        let mut plain = track.clone();
        plain.replay_gain_db = Some(-6.0);
        engine.load_track(plain, 0);
        assert_eq!(
            f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed)),
            1.0
        );
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn replay_gain_falls_back_to_measured_loudness_and_tag_wins() {
        let mut engine = engine();
        let track = playable_wav("rg-measured");
        let measured = |lufs: f64, true_peak: f64| crate::models::LoudnessMeasurement {
            lufs,
            true_peak,
            file_modified_ms: track.file_modified_ms,
        };
        engine
            .db
            .set_loudness_measurements(&[(track.id.clone(), measured(-12.0, 0.5))])
            .unwrap();

        // 无标签：回退实测 −12 LUFS → 目标 −18 LUFS = −6 dB；真峰值 0.5 的上限 +6.02 dB 不收紧
        let untagged = track.clone();
        assert!(untagged.replay_gain_db.is_none());
        engine.load_track(untagged, 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        let expected = 10f64.powf(-6.0 / 20.0) as f32;
        assert!((factor - expected).abs() < 1e-4, "实测回退增益：{factor} vs {expected}");

        // 实测 −26 LUFS → +8 dB，真峰值 0.5（上限 ≈ +6.02 dB）：取峰值上限
        engine
            .db
            .set_loudness_measurements(&[(track.id.clone(), measured(-26.0, 0.5))])
            .unwrap();
        engine.load_track(track.clone(), 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        assert!((factor - 2.0).abs() < 1e-3, "实测峰值上限应生效：{factor}");

        // 标签优先：标签 −3 dB 覆盖实测 +8 dB，缺失的峰值仍回退实测值（上限 +6.02 不收紧）
        let mut tagged = track.clone();
        tagged.replay_gain_db = Some(-3.0);
        engine.load_track(tagged, 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        let expected = 10f64.powf(-3.0 / 20.0) as f32;
        assert!((factor - expected).abs() < 1e-4, "标签应优先于实测：{factor} vs {expected}");

        // 测量按旧修改时间记录：文件被替换后不再套用过期的实测增益
        let mut stale_track = track.clone();
        stale_track.file_modified_ms = Some(123);
        engine
            .db
            .set_loudness_measurements(&[(track.id.clone(), measured(-12.0, 0.5))])
            .unwrap();
        engine.load_track(stale_track.clone(), 0);
        assert_eq!(
            f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed)),
            1.0
        );
        // 但标签自身仍生效
        let mut stale_tagged = stale_track;
        stale_tagged.replay_gain_db = Some(-6.0);
        engine.load_track(stale_tagged, 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        assert!((factor - 10f64.powf(-6.0 / 20.0) as f32).abs() < 1e-4);

        // 未测且无标签：不调整
        let unknown = playable_wav("rg-unknown");
        engine.load_track(unknown, 0);
        assert_eq!(
            f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed)),
            1.0
        );
        std::fs::remove_file(track.path).unwrap();
    }

    pub(super) fn engine() -> Engine {
        let db = Db::open(
            &std::env::temp_dir().join(format!("sonora-engine-{}.redb", util::new_id())),
        )
        .unwrap();
        let (producer, _consumer, _spec_producer, _spec_consumer) = make_rings(OUT_RATE, 2);
        Engine {
            experience: Default::default(),
            listening: None,
            current_needs_count: false,
            incoming_counted: false,
            state_events: None,
            state_revision: 0,
            db: Arc::new(db),
            shared: Arc::new(Shared::new()),
            state_ref: Arc::new(Mutex::new(PlayerState::default())),
            producer,
            device_name: Some("test output".into()),
            current: None,
            pipeline: None,
            incoming: None,
            fade_total: 0,
            fade_done: 0,
            queue: vec![],
            queue_index: 0,
            mode: "sequential".into(),
            volume: 0.8,
            muted: false,
            speed: 1.0,
            eq: [0.0; 10],
            eq_enabled: true,
            crossfade_ms: 0,
            gapless: true,
            ab_loop: None,
            sleep_deadline: None,
            sleep_pause_at: None,
            duration_ms: 0,
            notice: None,
            playing: false,
            frames_played: 0,
            consecutive_failures: 0,
            last_state_emit: Instant::now(),
            state_dirty: true,
            output_session: None,
            preferred_device: None,
            exclusive: false,
            exclusive_preferred: false,
            observed_playing: false,
            out_rate: OUT_RATE,
            out_layout: SpeakerLayout::Stereo,
            fir_source: None,
            fir_coeffs: None,
            source_rate: OUT_RATE,
            hotplug_fallback: None,
            output_error_tx: channel().0,
            pending_output: None,
            exclusive_failure: None,
            known_endpoints: None,
            pending_new_device: None,
            device_memory: Default::default(),
            persist_output_device: None,
            persist_eq: None,
            eq_device: Some("test output".into()),
            resume_after_reconnect: false,
            device_signal: Default::default(),
            reconnect_exclude: None,
            open_failure: None,
            shunned_endpoint: None,
            output_opener: None,
        }
    }
    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }
    #[test]
    fn cover_change_survives_state_publication_without_restarting_playback() {
        let mut engine = engine();
        engine.current = Some(Track {
            id: "artwork".into(),
            ..Default::default()
        });
        engine.queue = ids(&["artwork", "other"]);
        engine.duration_ms = 30_000;
        engine
            .shared
            .consumed_frames
            .store(48_000, Ordering::Relaxed);
        let before = engine.build_state();
        engine.handle_command(EngineCommand::UpdateCover {
            id: "other".into(),
            path: Some("wrong.jpg".into()),
        });
        assert!(engine.current.as_ref().unwrap().cover_path.is_none());
        engine.handle_command(EngineCommand::UpdateCover {
            id: "artwork".into(),
            path: Some("chosen.jpg".into()),
        });
        for _ in 0..2 {
            engine.emit_state();
            let state = engine.state_ref.lock().unwrap();
            assert_eq!(
                state.track.as_ref().unwrap().cover_path.as_deref(),
                Some("chosen.jpg")
            );
            assert_eq!(state.position_ms, before.position_ms);
            assert_eq!(state.playing, before.playing);
            assert_eq!(state.queue, before.queue);
        }
    }
    #[test]
    fn paused_callback_applies_latest_seek_before_resume_and_discards_old_samples() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(64);
        let (spectrum, _receiver) = RingBuffer::new(64);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        producer.push(0.9).unwrap();
        producer.push(-0.9).unwrap();
        for target in [48_000, 96_000] {
            shared.reset_frames.store(target, Ordering::Relaxed);
            shared.reset_pending.store(true, Ordering::Relaxed);
            shared.flush.store(true, Ordering::Release);
        }
        let mut samples = [1.0; 4];
        render(&mut samples);
        assert_eq!(samples, [0.0; 4]);
        assert_eq!(shared.consumed_frames.load(Ordering::Relaxed), 96_000);
        assert!(!shared.reset_pending.load(Ordering::Relaxed));
        assert!(!shared.flushing.load(Ordering::Relaxed));
        producer.push(0.2).unwrap();
        producer.push(0.4).unwrap();
        shared.playing.store(true, Ordering::Release);
        render(&mut samples);
        // 恢复播放的首块从静音淡入：首帧增益为 0，缺帧同样补零
        assert_eq!(samples, [0.0; 4]);
        // The missing frame is rendered as silence, not counted as music progress.
        assert_eq!(shared.consumed_frames.load(Ordering::Relaxed), 96_001);
        // 补足两整帧：首帧仍从静音起，第二帧按斜坡爬升（缺帧会重置斜坡，
        // 所以必须供满一整块才能看到爬升）
        for value in [0.2, 0.4, 0.2, 0.4] {
            producer.push(value).unwrap();
        }
        render(&mut samples);
        assert_eq!(samples[0], 0.0);
        assert_eq!(samples[1], 0.0);
        assert!(samples[2] > 0.0 && samples[2] < 0.4, "{}", samples[2]);
        assert_eq!(shared.consumed_frames.load(Ordering::Relaxed), 96_003);
    }
    #[test]
    fn pending_seek_snapshot_reports_target_even_before_output_callback() {
        let mut engine = engine();
        engine.current = Some(Track::default());
        engine.duration_ms = 100_000;
        engine
            .shared
            .consumed_frames
            .store(48_000, Ordering::Relaxed);
        engine.request_reset(480_000);
        assert_eq!(engine.build_state().position_ms, 10_000);
        engine.shared.reset_pending.store(false, Ordering::Release);
        engine
            .shared
            .consumed_frames
            .store(480_000, Ordering::Relaxed);
        assert_eq!(engine.build_state().position_ms, 10_000);
    }
    #[test]
    fn enqueue_survives_successive_engine_state_publications() {
        let mut engine = engine();
        engine.queue = ids(&["a", "b"]);
        engine.handle_command(EngineCommand::Enqueue {
            ids: ids(&["c"]),
            next: false,
        });
        engine.emit_state();
        engine.emit_state();
        assert_eq!(
            engine.state_ref.lock().unwrap().queue,
            ids(&["a", "b", "c"])
        );
        engine.handle_command(EngineCommand::Enqueue {
            ids: ids(&["x", "y"]),
            next: true,
        });
        engine.emit_state();
        assert_eq!(
            engine.state_ref.lock().unwrap().queue,
            ids(&["a", "x", "y", "b", "c"])
        );
    }
    #[test]
    fn removing_duplicate_occurrence_preserves_current_then_clear_keeps_it() {
        let mut engine = engine();
        engine.queue = ids(&["a", "a", "b"]);
        engine.queue_index = 1;
        engine.current = Some(Track {
            id: "a".into(),
            ..Track::default()
        });
        engine.handle_command(EngineCommand::QueueRemove(1));
        assert_eq!(engine.queue.len(), 3);
        engine.handle_command(EngineCommand::QueueRemove(0));
        assert_eq!(engine.queue, ids(&["a", "b"]));
        assert_eq!(engine.queue_index, 0);
        engine.handle_command(EngineCommand::QueueClearUpcoming);
        assert_eq!(engine.queue, ids(&["a"]));
    }
    #[test]
    fn failed_load_never_publishes_playing_or_records_a_play() {
        let mut engine = engine();
        let track = Track {
            id: "missing".into(),
            path: "Z:/nonexistent-sonora-test.wav".into(),
            supported: true,
            ..Track::default()
        };
        engine.handle_command(EngineCommand::Play {
            track: Box::new(track),
            queue: ids(&["missing"]),
            index: 0,
            start_ms: 0,
        });
        engine.emit_state();
        let state = engine.state_ref.lock().unwrap();
        assert!(!state.playing);
        assert!(state.notice.is_some());
        assert_eq!(engine.db.stats("missing").unwrap().play_count, 0);
    }
    fn playable_wav(name: &str) -> Track {
        playable_wav_duration(name, 1000)
    }
    pub(super) fn playable_wav_duration(name: &str, duration_ms: u64) -> Track {
        let path = std::env::temp_dir().join(format!("sonora-count-{}-{name}.wav", util::new_id()));
        let frames = (duration_ms * 48) as usize;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&48000u32.to_le_bytes());
        bytes.extend_from_slice(&192000u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
        for i in 0..frames {
            let sample =
                ((i as f64 / 48000.0 * 440.0 * std::f64::consts::TAU).sin() * 10000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        Track {
            id: name.into(),
            path: path.to_string_lossy().into_owned(),
            duration_ms,
            supported: true,
            ..Default::default()
        }
    }
    /// 固定「5.1 设备」的会话模拟：布局按设置策略与源布局推导，采样率照旧返回。
    fn simulated_open_51(
        shared: Arc<Shared>,
        device: Option<&str>,
        exclusive: bool,
        _: Sender<output::OutputError>,
        rate: u32,
        _: Option<&str>,
        source_layout: SpeakerLayout,
    ) -> (Producer<f32>, DeviceSession, Option<String>) {
        let name = device.unwrap_or("dac");
        let (producer, mut session, _) =
            DeviceSession::simulated(Some(name), exclusive, false, rate);
        let policy = crate::audio::format::MappingPolicy::from_u8(
            shared.channel_mapping.load(Ordering::Relaxed),
        );
        session.name = Some(name.to_string());
        session.endpoint_id = Some(format!("endpoint-{name}"));
        session.device_layout = SpeakerLayout::Surround51;
        session.layout =
            crate::audio::device_session::select_layout(exclusive, policy, source_layout, SpeakerLayout::Surround51);
        (producer, session, None)
    }

    /// 六声道 WAV：每声道一个不同的正弦幅度，便于核对直通与下混。
    fn six_channel_wav(name: &str, duration_ms: u64) -> Track {
        let path = std::env::temp_dir().join(format!("sonora-51-{}-{name}.wav", util::new_id()));
        let frames = (duration_ms * 48) as usize;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&6u16.to_le_bytes());
        bytes.extend_from_slice(&48000u32.to_le_bytes());
        bytes.extend_from_slice(&(48000u32 * 12).to_le_bytes());
        bytes.extend_from_slice(&12u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames as u32 * 12).to_le_bytes());
        let gains = [0.5, 0.5, 0.25, 0.1, 0.3, 0.3];
        for i in 0..frames {
            let wave = ((i as f64 / 48000.0 * 440.0 * std::f64::consts::TAU).sin()) as f32;
            for gain in gains {
                let sample = (wave * gain * 32767.0) as i16;
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        Track {
            id: name.into(),
            path: path.to_string_lossy().into_owned(),
            duration_ms,
            channels: 6,
            supported: true,
            ..Default::default()
        }
    }

    #[test]
    fn surround_track_reopens_output_for_direct_multichannel() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_51);
        engine.exclusive = true;
        engine
            .shared
            .channel_mapping
            .store(crate::audio::format::MappingPolicy::Auto.as_u8(), Ordering::Relaxed);
        let track = six_channel_wav("direct", 2_000);
        engine.load_track(track.clone(), 0);
        // 源 5.1 + 设备 5.1：会话与管线都按六声道重建
        assert_eq!(engine.out_layout, SpeakerLayout::Surround51);
        assert_eq!(engine.out_channels(), 6);
        let pipeline = engine.pipeline.as_ref().expect("管线应已打开");
        assert_eq!(pipeline.channels(), 6);
        assert_eq!(pipeline.source_channels(), 6);
        std::fs::remove_file(track.path).ok();
    }

    #[test]
    fn stereo_policy_downmixes_a_surround_track_to_two_channels() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_51);
        engine.exclusive = true;
        engine
            .shared
            .channel_mapping
            .store(crate::audio::format::MappingPolicy::Stereo.as_u8(), Ordering::Relaxed);
        let track = six_channel_wav("down", 2_000);
        engine.load_track(track.clone(), 0);
        assert_eq!(engine.out_layout, SpeakerLayout::Stereo);
        let pipeline = engine.pipeline.as_ref().expect("管线应已打开");
        assert_eq!(pipeline.channels(), 2);
        assert_eq!(pipeline.source_channels(), 6, "源仍是六声道，靠下混折成立体声");
        std::fs::remove_file(track.path).ok();
    }

    #[test]
    fn enabling_fir_rebuilds_the_pipeline_and_reports_its_summary() {
        let mut engine = engine();
        let track = playable_wav("fir-apply");
        engine.load_track(track.clone(), 0);
        assert_eq!(
            engine.pipeline.as_ref().unwrap().fir_latency_frames(),
            0,
            "默认应直通"
        );
        engine.apply_fir(Some(Arc::new(FirSource {
            name: "demo".into(),
            rate: 48_000,
            channels: 1,
            taps: 3,
            data: vec![0.5, 0.25, 0.25],
            applied_gain: 1.0,
            peak_gain: 1.0,
        })));
        let pipeline = engine.pipeline.as_ref().expect("管线应已重建");
        assert!(
            pipeline.fir_latency_frames() >= 1024,
            "挂上卷积后应至少有一块缓冲的延迟"
        );
        let state = engine.build_state();
        let fir = state.fir.expect("播放状态应带卷积摘要");
        assert_eq!(fir.name, "demo");
        assert_eq!(fir.taps, 3);
        assert!(fir.latency_ms > 0.0, "{}", fir.latency_ms);
        // 关闭后回到直通，状态里的摘要清空
        engine.apply_fir(None);
        assert_eq!(
            engine.pipeline.as_ref().unwrap().fir_latency_frames(),
            0
        );
        assert!(engine.build_state().fir.is_none());
        std::fs::remove_file(&track.path).ok();
    }

    #[test]
    fn fir_keeps_following_the_session_sample_rate() {
        let mut engine = engine();
        engine.fir_source = Some(Arc::new(FirSource {
            name: "demo".into(),
            rate: 44_100,
            channels: 1,
            taps: 64,
            data: vec![0.01; 64],
            applied_gain: 1.0,
            peak_gain: 1.0,
        }));
        let at_48 = engine.fir_for_session().expect("48 kHz 应有系数");
        assert_eq!(at_48.rate, OUT_RATE);
        assert!((at_48.taps as i64 - 70).abs() <= 1, "{}", at_48.taps);
        // 换成 96 kHz 会话：系数按新采样率重新导出，缓存随之更新
        engine.out_rate = 96_000;
        let at_96 = engine.fir_for_session().expect("96 kHz 应有系数");
        assert_eq!(at_96.rate, 96_000);
        assert!((at_96.taps as i64 - 139).abs() <= 2, "{}", at_96.taps);
        assert!(Arc::ptr_eq(&at_96, &engine.fir_coeffs.as_ref().unwrap().1));
    }

    #[test]
    fn decoded_play_counts_once_and_pause_seek_resume_do_not_count_again() {
        let mut engine = engine();
        let track = playable_wav("first");
        engine.db.upsert_track(&track).unwrap();
        engine.load_track(track, 0);
        assert_eq!(engine.db.stats("first").unwrap().play_count, 0);
        engine.fill_ring();
        assert_eq!(engine.db.stats("first").unwrap().play_count, 1);
        engine.handle_command(EngineCommand::Pause);
        engine.handle_command(EngineCommand::Resume);
        engine.do_seek(200).unwrap();
        engine.fill_ring();
        assert_eq!(engine.db.stats("first").unwrap().play_count, 1);
    }
    #[test]
    fn crossfade_incoming_counts_only_when_decoded_data_enters_buffer() {
        let mut engine = engine();
        let first = playable_wav("outgoing");
        let next = playable_wav("incoming");
        engine.load_track(first, 0);
        engine.incoming = Some((
            next.clone(),
            TrackPipeline::open(PathBuf::from(&next.path).as_path(), OUT_RATE, 2, 1.0).unwrap(),
        ));
        engine.fade_total = 4800;
        assert_eq!(engine.db.stats("incoming").unwrap().play_count, 0);
        engine.fill_ring();
        assert_eq!(engine.db.stats("incoming").unwrap().play_count, 1);
        engine.fill_ring();
        assert_eq!(engine.db.stats("incoming").unwrap().play_count, 1);
        assert_eq!(engine.db.stats("outgoing").unwrap().play_count, 1);
    }
    #[test]
    fn manual_repeat_one_next_and_previous_start_playback_from_paused() {
        let mut e = engine();
        let a = playable_wav("a");
        let b = playable_wav("b");
        e.db.upsert_track(&a).unwrap();
        e.db.upsert_track(&b).unwrap();
        e.queue = ids(&["a", "b"]);
        e.load_track(a, 0);
        e.mode = "repeat-one".into();
        e.handle_command(EngineCommand::Next);
        assert_eq!(e.current.as_ref().unwrap().id, "b");
        assert!(e.playing);
        assert_eq!(e.build_state().position_ms, 0);
        e.handle_command(EngineCommand::Pause);
        e.handle_command(EngineCommand::Prev);
        assert_eq!(e.current.as_ref().unwrap().id, "a");
        assert!(e.playing);
        assert_eq!(e.build_state().position_ms, 0);
        e.advance(true);
        assert_eq!(e.current.as_ref().unwrap().id, "a");
        assert!(e.playing);
    }
    #[test]
    fn natural_failures_skip_more_than_five_tracks_and_end_retains_last() {
        let mut e = engine();
        let a = playable_wav("a");
        let b = playable_wav("b");
        e.db.upsert_track(&a).unwrap();
        e.db.upsert_track(&b).unwrap();
        e.queue = ids(&["a", "bad1", "bad2", "bad3", "bad4", "bad5", "bad6", "b"]);
        e.load_track(a, 0);
        e.advance(true);
        assert_eq!(e.current.as_ref().unwrap().id, "b");
        assert!(e.playing);
        e.advance(true);
        let st = e.build_state();
        assert!(!st.playing);
        assert_eq!(st.status, "ended");
        assert_eq!(st.track.unwrap().id, "b");
        assert_eq!(st.position_ms, 1000);
    }
    #[test]
    fn queue_undo_restores_duplicates_without_overwriting_new_additions_or_progress() {
        let mut e = engine();
        e.queue = ids(&["old", "same", "same", "tail"]);
        e.queue_index = 0;
        e.current = Some(Track {
            id: "old".into(),
            duration_ms: 50_000,
            ..Default::default()
        });
        e.duration_ms = 50_000;
        e.experience.book.sync(&e.queue);
        let keys = e.experience.book.keys[1..3].to_vec();
        e.experience_action("remove", keys.clone(), None, None)
            .unwrap();
        e.handle_command(EngineCommand::Enqueue {
            ids: ids(&["new"]),
            next: true,
        });
        e.queue_index = 1;
        e.current = Some(Track {
            id: "new".into(),
            ..Default::default()
        });
        e.request_reset(480_000);
        e.experience_action("undo", vec![], None, None).unwrap();
        assert_eq!(e.queue, ids(&["old", "new", "same", "same", "tail"]));
        assert_eq!(e.queue_index, 1);
        assert_eq!(e.build_state().position_ms, 10_000);
        assert_eq!(&e.experience.book.keys[2..4], &keys);
        e.experience_action("clear", vec![], None, None).unwrap();
        assert_eq!(e.queue, ids(&["new"]));
        assert_eq!(e.queue_index, 0);
        assert_eq!(e.build_state().position_ms, 10_000);
        e.experience_action("undo", vec![], None, None).unwrap();
        assert_eq!(e.queue, ids(&["old", "new", "same", "same", "tail"]));
    }
    #[test]
    fn restore_keeps_exact_occurrences_history_position_and_does_not_play_or_count() {
        let mut e = engine();
        let a = playable_wav("restore");
        e.db.upsert_track(&a).unwrap();
        e.queue = ids(&["restore", "restore", "gone"]);
        e.queue_index = 1;
        e.current = Some(a);
        e.duration_ms = 1000;
        e.experience.book.sync(&e.queue);
        e.experience.book.remember(0);
        e.mode = "shuffle".into();
        e.request_reset(24_000);
        e.experience.session_ready = true;
        e.save_session();
        let keys = e.experience.book.keys.clone();
        let history = e.experience.book.history.clone();
        e.queue.clear();
        e.current = None;
        e.restore_session();
        let st = e.build_state();
        assert_eq!(st.queue, ids(&["restore", "restore", "gone"]));
        assert_eq!(st.queue_keys, keys);
        assert_eq!(st.queue_index, 1);
        assert_eq!(st.position_ms, 500);
        assert!(!st.playing);
        assert!(e.pipeline.is_none());
        assert_eq!(e.experience.book.history, history);
        assert_eq!(e.db.stats("restore").unwrap().play_count, 0);
    }
    #[test]
    fn shuffle_preload_is_stable_and_history_is_actual_occurrence() {
        let mut e = engine();
        for name in ["a", "b", "c", "d"] {
            e.db.upsert_track(&playable_wav(name)).unwrap();
        }
        let original = ids(&["a", "b", "a", "c", "d"]);
        e.queue = original.clone();
        e.load_track(e.track_by_id("a").unwrap(), 0);
        e.handle_command(EngineCommand::SetMode("shuffle".into()));
        // 进入随机模式不重排原列表。
        assert_eq!(e.queue, original);
        let first = e.experience.book.keys[0].clone();
        let mut played = vec![first];
        for _ in 1..5 {
            let pick = e.peek_next_index().expect("随机模式还有待播曲");
            assert_eq!(e.peek_next_index(), Some(pick));
            let picked = e.experience.book.keys[pick].clone();
            e.advance(true);
            assert_eq!(e.experience.book.keys[e.queue_index], picked);
            played.push(picked);
        }
        // 一轮内每首都只播一次，且没有丢失条目。
        assert_eq!(
            played
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            5
        );
        let mut before = original;
        let mut after = e.queue.clone();
        before.sort();
        after.sort();
        assert_eq!(after, before);
        e.manual_prev();
        assert_eq!(e.experience.book.keys[e.queue_index], played[3]);
        // 退出随机不重排队列。
        let arranged = e.queue.clone();
        e.handle_command(EngineCommand::SetMode("sequential".into()));
        assert_eq!(e.queue, arranged);
    }
    #[test]
    fn speed_anchor_zero_ab_stop_conditions_and_missing_output_are_consistent() {
        let mut e = engine();
        let a = playable_wav("tools");
        e.queue = ids(&["tools"]);
        e.load_track(a, 400);
        e.handle_command(EngineCommand::SetSpeed(2.0));
        assert_eq!(e.build_state().position_ms, 400);
        e.handle_command(EngineCommand::SetAbLoop(Some((0, 800))));
        assert_eq!(e.ab_loop, Some((0, 800)));
        e.handle_command(EngineCommand::Seek(900));
        assert!(e.ab_loop.is_none());
        e.handle_command(EngineCommand::SetAbLoop(Some((0, 800))));
        e.experience_action("stop-current", vec![], None, None)
            .unwrap();
        assert!(e.ab_loop.is_none());
        e.mode = "repeat-one".into();
        e.advance(true);
        assert_eq!(e.build_state().status, "ended");
        e.device_name = None;
        e.handle_command(EngineCommand::Resume);
        assert!(!e.playing);
        assert_eq!(e.build_state().position_ms, 1000);
        e.handle_command(EngineCommand::SetVolume(0.3));
        e.handle_command(EngineCommand::SetMuted(true));
        e.handle_command(EngineCommand::SetVolume(0.4));
        assert!(!e.muted);
        e.handle_command(EngineCommand::SetVolume(0.0));
        e.handle_command(EngineCommand::SetMuted(false));
        assert_eq!(e.volume, 0.4);
    }

    use super::*;

    fn state(playing: bool, position_ms: u64) -> PlayerState {
        let mut state = crate::models::PlayerState::default();
        state.playing = playing;
        state.position_ms = position_ms;
        state
    }

    #[test]
    fn desktop_rate_gate_throttles_but_passes_significant_changes() {
        let gate = DesktopRateGate::new(250);
        let t0 = Instant::now();
        assert!(gate.allows_at(t0, &state(true, 0)), "首次必须放行");
        // 间隔内稳态推进：全部拦截
        for ms in [80u64, 160, 240] {
            assert!(
                !gate.allows_at(t0 + Duration::from_millis(ms), &state(true, ms)),
                "{ms}ms 处不应放行"
            );
        }
        // 到期放行
        assert!(gate.allows_at(t0 + Duration::from_millis(260), &state(true, 260)));
        // 播放/暂停切换立即穿透
        assert!(gate.allows_at(t0 + Duration::from_millis(280), &state(false, 260)));
        // seek：位置跳变立即穿透（含暂停态）
        assert!(gate.allows_at(t0 + Duration::from_millis(300), &state(false, 30_000)));
        // 切歌穿透
        let mut next = state(true, 0);
        next.track = Some(crate::models::Track {
            id: "next".into(),
            ..Default::default()
        });
        assert!(gate.allows_at(t0 + Duration::from_millis(320), &next));
    }

    #[test]
    fn desktop_rate_gate_honors_slow_interval_setting() {
        let gate = DesktopRateGate::new(DESKTOP_LYRICS_INTERVAL_MS);
        assert_eq!(gate.interval_ms(), 250);
        gate.set_interval_ms(DESKTOP_LYRICS_SLOW_INTERVAL_MS);
        assert_eq!(gate.interval_ms(), 1000);
        let t0 = Instant::now();
        assert!(gate.allows_at(t0, &state(true, 0)));
        assert!(!gate.allows_at(t0 + Duration::from_millis(300), &state(true, 300)));
        assert!(gate.allows_at(t0 + Duration::from_millis(1000), &state(true, 1000)));
        // 过小的间隔被钳制，避免设置错误打回全速率
        gate.set_interval_ms(1);
        assert_eq!(gate.interval_ms(), 50);
    }

    #[test]
    fn blocked_event_listener_cannot_stop_engine_snapshots_and_backlog_is_coalesced() {
        let (arrived_tx, arrived_rx) = channel();
        let (release_tx, release_rx) = channel();
        let publisher = Publisher::start(move |state| {
            arrived_tx.send(state.revision).unwrap();
            if state.revision == 1 {
                release_rx.recv().unwrap();
            }
        });
        let (done_tx, done_rx) = channel();
        let producer = std::thread::spawn(move || {
            let mut engine = crate::audio::engine::tests::engine();
            engine.state_events = Some(publisher);
            engine.emit_state();
            assert_eq!(arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
            for _ in 0..100 {
                engine.emit_state();
            }
            assert_eq!(engine.state_ref.lock().unwrap().revision, 101);
            done_tx.send(()).unwrap();
            assert_eq!(
                arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                101
            );
            assert!(arrived_rx.try_recv().is_err());
        });
        // If publication waits for the blocked listener, this fails rather than
        // hanging the test process. Releasing the worker also permits cleanup.
        let produced = done_rx.recv_timeout(Duration::from_secs(5));
        release_tx.send(()).unwrap();
        producer.join().unwrap();
        produced.unwrap();
    }
