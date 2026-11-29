//! Real WASAPI endpoint handoff, using only generated files and a disposable profile.
use sonora_lib::{
    audio::{output, AudioEngine, EngineCommand},
    db::Db,
    library,
    video::{Control, Open, VideoEngine},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

fn wait<T: std::fmt::Debug>(read: impl Fn() -> T, ready: impl Fn(&T) -> bool) -> T {
    let start = Instant::now();
    loop {
        let state = read();
        if ready(&state) {
            return state;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "timeout {state:?}"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn probe(handle: tauri::AppHandle) {
    let _apartment = output::OutputApartment::enter();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../artifacts/video-rewrite-20261021");
    let profile = root.join(format!("handoff-{}", std::process::id()));
    let db = Arc::new(Db::open(&profile.join("library.redb")).unwrap());
    db.set_setting("app_settings", r#"{"wasapi_exclusive":true}"#)
        .unwrap();
    library::scan_files(
        &db,
        &[root.join("fixtures/song.wav").canonicalize().unwrap()],
        &profile.join("covers"),
        library::ScanOptions { quality_merge: false, owned_dir: None },
        &|_, _, _| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let track = db.all_tracks().unwrap().remove(0);
    let audio = AudioEngine::start(handle, db.clone(), None, [0.; 10], 0.1);
    audio.send(EngineCommand::Play {
        queue: vec![track.id.clone()],
        track: Box::new(track),
        index: 0,
        start_ms: 12000,
    });
    let state = wait(
        || audio.state.lock().unwrap().clone(),
        |s| s.playing && s.position_ms >= 12300,
    );
    assert!(
        state.notice.is_none(),
        "Initial output error: {:?}",
        state.notice
    );
    let (device, name) = output::resolve_device(None).unwrap();
    let exclusive_available = || {
        let (errors, _) = mpsc::channel();
        output::open_render_stream(&device, &name, true, |data| data.fill(0.), errors)
    };
    assert!(
        exclusive_available().is_err(),
        "Music did not acquire the exclusive device"
    );
    let action = |name: &str| {
        let (tx, rx) = mpsc::channel();
        audio.send(EngineCommand::Experience {
            action: name.into(),
            keys: vec![],
            before: Some("MV:handoff-test".into()),
            number: None,
            reply: tx,
        });
        rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap()
    };
    let paused = action("owner-on");
    assert!(!paused.playing);
    drop(exclusive_available().expect("Video ownership did not release the exclusive device"));
    let video = VideoEngine::start(db, Arc::new(|_| {}), true).unwrap();
    let opened = video
        .open(Open {
            path: root
                .join("fixtures/multi.mkv")
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            title: "Handoff fixture".into(),
            bound_id: None,
            start_ms: Some(paused.position_ms),
            paused: false,
            generation: 1,
        })
        .unwrap();
    let loaded = wait(
        || video.snapshot.lock().unwrap().clone(),
        |s| {
            s.ready
                && s.position > paused.position_ms as f64 / 1000. + 0.3
                && s.audio_output == "wasapi"
                && s.audio_position > paused.position_ms as f64 / 1000.
        },
    );
    assert!(loaded.error.is_none());
    // A new exclusive client may preempt a shared stream on Windows. Inspect
    // the live WASAPI output clock without opening a competing exclusive client.
    assert_eq!(loaded.audio_output, "wasapi");
    let frozen = audio.state.lock().unwrap().clone();
    assert!(!frozen.playing);
    assert!((frozen.position_ms as i64 - paused.position_ms as i64).abs() < 100);
    let position = (loaded.position * 1000.) as u64;
    video
        .control(Control {
            session: opened.session,
            action: "stop".into(),
            value: serde_json::Value::Null,
        })
        .unwrap();
    action("owner-off");
    audio.send(EngineCommand::Seek(position));
    audio.send(EngineCommand::Resume);
    let restored = wait(
        || audio.state.lock().unwrap().clone(),
        |s| s.playing && s.position_ms >= position + 300,
    );
    assert!(
        restored.notice.is_none(),
        "Restored output error: {:?}",
        restored.notice
    );
    assert!(
        exclusive_available().is_err(),
        "Music did not reacquire the exclusive endpoint"
    );
    audio.send(EngineCommand::Pause);
    audio.shutdown();
    video.shutdown();
    let report = serde_json::json!({"exclusive_music_owns_endpoint":true,"video_owner_releases_endpoint":true,"video_acquires_shared_endpoint":true,"music_clock_frozen_during_video":true,"same_time_audio_to_video":true,"same_time_video_to_audio":true,"exclusive_music_reacquires_endpoint":true,"from_audio_ms":paused.position_ms,"video_ms":position,"restored_audio_ms":restored.position_ms,"output":name});
    std::fs::write(
        root.join("video-handoff.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
    println!("VIDEO HANDOFF OK {report}");
}

fn main() {
    let success = Arc::new(AtomicBool::new(false));
    let completed = success.clone();
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    tauri::Builder::default()
        .setup(move |app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    probe(handle.clone())
                }));
                completed.store(result.is_ok(), Ordering::Release);
                handle.exit(if result.is_ok() { 0 } else { 1 });
            });
            Ok(())
        })
        .build(context)
        .unwrap()
        .run(|_, _| {});
    assert!(
        success.load(Ordering::Acquire),
        "Native audio/video handoff failed"
    );
}
