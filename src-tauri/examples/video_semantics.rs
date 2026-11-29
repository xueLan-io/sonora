//! Real decoding checks for subtitle priority, duration mismatch and invalid-file recovery.
use sonora_lib::{
    db::{statistics::VideoEntry, Db},
    library,
    video::{Control, Open, Snapshot, VideoEngine},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
fn wait(engine: &VideoEngine, condition: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let start = Instant::now();
    loop {
        let state = engine.snapshot.lock().unwrap().clone();
        if condition(&state) {
            return state;
        }
        assert!(
            start.elapsed() < Duration::from_secs(12),
            "timeout {state:?}"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../artifacts/video-rewrite-20261021");
    let profile = root.join(format!("semantics-{}", std::process::id()));
    let db = Arc::new(Db::open(&profile.join("library.redb")).unwrap());
    let engine = VideoEngine::start(db.clone(), Arc::new(|_| {}), false).unwrap();
    let path = |name: &str| {
        root.join("fixtures")
            .join(name)
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let index = |name: &str| {
        let file = path(name);
        let meta = std::fs::metadata(&file).unwrap();
        let id = format!(
            "video:{}",
            library::fingerprint(std::path::Path::new(&file)).unwrap()
        );
        db.statistics
            .index_videos(&[VideoEntry {
                id: id.clone(),
                path: file,
                title: name.into(),
                file_size: meta.len(),
                modified_ms: meta
                    .modified()
                    .unwrap()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64,
                indexed_at: 1,
            }])
            .unwrap();
        id
    };
    let multi = index("multi.mkv");
    let plain = index("plain.mp4");
    db.statistics.bind("song-multi", Some(&multi)).unwrap();
    db.statistics.bind("song-plain", Some(&plain)).unwrap();
    db.statistics
        .bind_video_subtitle(&multi, "song-multi", Some(&path("external.srt")))
        .unwrap();
    db.statistics
        .bind_video_subtitle(&plain, "song-plain", Some(&path("external.ass")))
        .unwrap();
    let open = |name: &str, track: &str, start: u64, generation| {
        engine
            .open(Open {
                path: path(name),
                title: name.into(),
                bound_id: Some(track.into()),
                start_ms: Some(start),
                paused: true,
                generation,
            })
            .unwrap()
    };
    let first = open("multi.mkv", "song-multi", 5000, 1);
    let embedded = wait(&engine, |s| {
        s.ready && s.tracks.iter().any(|t| t.kind == "sub" && t.selected)
    });
    assert!(embedded
        .tracks
        .iter()
        .any(|t| t.kind == "sub" && t.selected && !t.external));
    assert!(!embedded
        .tracks
        .iter()
        .any(|t| t.kind == "sub" && t.external));
    engine
        .control(Control {
            session: first.session,
            action: "stop".into(),
            value: serde_json::Value::Null,
        })
        .unwrap();
    let second = open("plain.mp4", "song-plain", 45000, 2);
    let fallback = wait(&engine, |s| {
        s.ready
            && s.tracks
                .iter()
                .any(|t| t.kind == "sub" && t.external && t.selected)
    });
    assert!(fallback.paused);
    assert!(fallback.position <= fallback.duration && fallback.position >= 29.);
    let command = |action: &str, value| {
        engine
            .control(Control {
                session: second.session.clone(),
                action: action.into(),
                value,
            })
            .unwrap()
    };
    command("seek", 10.into());
    wait(&engine, |s| {
        s.ready && !s.seeking && (s.position - 10.).abs() < 0.1
    });
    std::thread::sleep(Duration::from_millis(400));
    let original = engine.surface.frame();
    command(
        "preferences",
        serde_json::json!({"subtitle_size":64,"subtitle_color":"#ff0000","volume":0.3,"speed":1.25,"subtitles":true,"fit":"contain"}),
    );
    std::thread::sleep(Duration::from_millis(400));
    let styled = engine.surface.frame();
    assert_eq!(original.len(), styled.len());
    assert!(
        original[16..]
            .iter()
            .zip(&styled[16..])
            .filter(|(a, b)| a != b)
            .count()
            > 1000,
        "ASS style override made no visible change"
    );
    command(
        "preferences",
        serde_json::json!({"subtitles":false,"fit":"contain"}),
    );
    std::thread::sleep(Duration::from_millis(400));
    let hidden = engine.surface.frame();
    assert!(
        styled[16..]
            .iter()
            .zip(&hidden[16..])
            .filter(|(a, b)| a != b)
            .count()
            > 1000,
        "subtitle visibility made no visible change"
    );
    command("pause", false.into());
    let buffered = wait(&engine, |s| !s.buffered.is_empty());
    assert!(buffered.buffered.iter().all(|r| r[1] > r[0] && r[0] >= 0.));
    db.statistics
        .bind_video_subtitle(&plain, "song-plain", None)
        .unwrap();
    std::fs::write(
        root.join("fixtures/plain.lrc"),
        "[00:02.00]Music-only lyrics must never become MV subtitles",
    )
    .unwrap();
    std::fs::write(
        root.join("fixtures/song.lrc"),
        "[00:02.00]Music-only lyrics must never become MV subtitles",
    )
    .unwrap();
    let lrc_session = open("plain.mp4", "song-plain", 2000, 3);
    let lrc_state = wait(&engine, |s| s.session == lrc_session.session && s.ready);
    assert!(
        !lrc_state.tracks.iter().any(|t| t.kind == "sub"),
        "Music LRC was loaded as a video subtitle"
    );
    let invalid = profile.join("corrupt.mkv");
    std::fs::write(&invalid, b"This is deliberately not a video").unwrap();
    let bad = engine
        .open(Open {
            path: invalid.to_string_lossy().into_owned(),
            title: "Invalid file".into(),
            bound_id: None,
            start_ms: None,
            paused: false,
            generation: 4,
        })
        .unwrap();
    let failed = wait(&engine, |s| s.session == bad.session && s.error.is_some());
    assert!(!failed.ready);
    let recovered = open("multi.mkv", "song-multi", 3000, 5);
    wait(&engine, |s| {
        s.session == recovered.session && s.ready && s.error.is_none()
    });
    engine.shutdown();
    let report = serde_json::json!({"embedded_preferred_to_association":true,"associated_ass_fallback":true,"duration_mismatch_clamped":true,"ass_size_color_render_changed":true,"subtitle_visibility_render_changed":true,"invalid_file_error":true,"recovery_after_invalid_file":true,"no_music_lyrics_in_subtitle_path":true,"real_buffered_ranges":buffered.buffered});
    std::fs::write(
        root.join("video-semantics.json"),
        serde_json::to_vec_pretty(&report).unwrap(),
    )
    .unwrap();
    println!("VIDEO SEMANTICS OK {report}");
}
