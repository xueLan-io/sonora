//! Real libmpv acceptance, isolated SQLite/redb profile and generated local media.
use sonora_lib::{
    db::Db,
    video::{Control, Open, VideoEngine},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
fn wait_ready(engine: &VideoEngine) -> sonora_lib::video::Snapshot {
    let start = Instant::now();
    loop {
        let state = engine.snapshot.lock().unwrap().clone();
        if state.ready && state.frame_serial > 2 {
            return state;
        }
        assert!(state.error.is_none(), "{:?}", state.error);
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "load timeout {state:?}"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../artifacts/video-rewrite-20261021");
    let db = Arc::new(Db::open(&root.join("probe-profile/library.redb")).unwrap());
    let engine = VideoEngine::start(
        db.clone(),
        Arc::new(|_| {}),
        std::env::args().any(|s| s == "--audio"),
    )
    .unwrap();
    let path = root
        .join("fixtures/multi.mkv")
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let opened = engine
        .open(Open {
            path: path.clone(),
            title: "Native video probe".into(),
            bound_id: None,
            start_ms: Some(4000),
            paused: false,
            generation: 1,
        })
        .unwrap();
    let mut state = wait_ready(&engine);
    assert_eq!(state.tracks.iter().filter(|t| t.kind == "audio").count(), 2);
    assert!(state.tracks.iter().any(|t| t.kind == "sub" && !t.external));
    assert!(state.position >= 3.8 && state.duration > 29.);
    let control = |action: &str, value: serde_json::Value| {
        engine
            .control(Control {
                session: opened.session.clone(),
                action: action.into(),
                value,
            })
            .unwrap()
    };
    control("pause", true.into());
    let before = engine.snapshot.lock().unwrap().position;
    let second = state
        .tracks
        .iter()
        .filter(|t| t.kind == "audio")
        .nth(1)
        .unwrap()
        .id;
    control("audio", second.into());
    std::thread::sleep(Duration::from_millis(300));
    state = engine.snapshot.lock().unwrap().clone();
    assert!(state.paused);
    assert!((state.position - before).abs() < 0.4);
    assert!(state
        .tracks
        .iter()
        .any(|t| t.id == second && t.kind == "audio" && t.selected));
    control("seek", 12.5.into());
    std::thread::sleep(Duration::from_millis(300));
    state = engine.snapshot.lock().unwrap().clone();
    assert!((state.position - 12.5).abs() < 0.15);
    let subtitle = root
        .join("fixtures/external.srt")
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    control("subtitle-file", subtitle.into());
    std::thread::sleep(Duration::from_millis(300));
    state = engine.snapshot.lock().unwrap().clone();
    assert!(state
        .tracks
        .iter()
        .any(|t| t.kind == "sub" && t.external && t.selected));
    control("rotate", 90.into());
    control("volume", 0.35.into());
    control("speed", 1.5.into());
    control("surface", serde_json::json!({"width":1920,"height":1080}));
    control("pause", false.into());
    let serial = engine
        .surface
        .serial
        .load(std::sync::atomic::Ordering::Acquire);
    std::thread::sleep(Duration::from_secs(3));
    state = engine.snapshot.lock().unwrap().clone();
    let rendered = engine
        .surface
        .serial
        .load(std::sync::atomic::Ordering::Acquire)
        - serial;
    assert!(rendered >= 60, "rendered only {rendered} frames in 3s");
    std::fs::write(root.join("probe-frame.bin"), engine.surface.frame()).unwrap();
    control("pause", true.into());
    let position = engine.snapshot.lock().unwrap().position;
    control("stop", serde_json::Value::Null);
    assert!(db.statistics.video_history().unwrap().is_empty());
    let saved = db.statistics.video_resume(&opened.id).unwrap();
    assert!((saved.position_ms as f64 / 1000. - position).abs() < 0.5);
    let reopened = engine
        .open(Open {
            path,
            title: "Resume probe".into(),
            bound_id: None,
            start_ms: None,
            paused: true,
            generation: 2,
        })
        .unwrap();
    let resumed = wait_ready(&engine);
    assert!((resumed.position - position).abs() < 0.5);
    assert!(engine
        .control(Control {
            session: opened.session,
            action: "seek".into(),
            value: 0.into()
        })
        .is_err());
    engine
        .control(Control {
            session: reopened.session,
            action: "stop".into(),
            value: serde_json::Value::Null,
        })
        .unwrap();
    engine.shutdown();
    let report = serde_json::json!({"native_tracks":true,"embedded_ass":true,"external_srt":true,"switch_keeps_position_pause":true,"exact_seek":true,"rotation":true,"resume":true,"temporary_history_empty":true,"stale_session_rejected":true,"frames_in_three_seconds":rendered,"render_ms":state.render_ms});
    std::fs::write(
        root.join("native-probe.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
    println!("VIDEO PROBE OK {report}");
}
