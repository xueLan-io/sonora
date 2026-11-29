//! Isolated FLAC fixtures, native playlist and diagnostic reports; never uses default data.
#[path = "../tests/support/flac_fixture.rs"]
mod fixture;
use sonora_lib::{audio::diagnostics, db::Db, library};
use std::path::PathBuf;
fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("absolute QA output root"));
    assert!(root.is_absolute() && root.file_name().unwrap() == "v6-s2");
    let music = root.join("qa-flac-music");
    let profile = root.join("sonora-qa-0.4.0");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    for kind in ["stereo", "mono", "left", "opposite"] {
        let pcm = fixture::signal(44100, 8.0, kind);
        let path = music.join(format!("FLAC-{kind}.flac"));
        fixture::write(&path, 44100, &pcm, None);
        let report_dir = root.join(format!("diagnostic-{kind}"));
        if !report_dir.exists() {
            diagnostics::export(&path, &report_dir, None).unwrap();
        }
    }
    let db = Db::open(&profile.join("library.redb")).unwrap();
    let result = library::scan_folder(&db, &music, &profile.join("covers"), library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    let tracks = db.all_tracks().unwrap();
    db.upsert_playlist(&serde_json::from_value(serde_json::json!({
        "id":"qa-flac-playlist","name":"FLAC 诊断歌单","track_ids":tracks.iter().map(|t|&t.id).collect::<Vec<_>>(),
        "created":1,"is_smart":false
    })).unwrap()).unwrap();
    db.set_setting(
        "app_settings",
        &serde_json::json!({"music_folders":[music],"auto_scan_on_start":false,
        "volume":0.0,"muted":true,"theme":"dark"})
        .to_string(),
    )
    .unwrap();
    println!(
        "Independent FLAC QA profile ready: {} / {:?}",
        profile.display(),
        result
    );
}
