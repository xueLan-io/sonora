//! Create a disposable profile for native UI checks. No default user data is read.
use sonora_lib::{db::Db, library};
use std::path::PathBuf;

fn main() {
    let mut args = std::env::args().skip(1);
    let profile = PathBuf::from(args.next().expect("absolute QA profile"));
    let music = PathBuf::from(args.next().expect("absolute QA music directory"));
    assert!(profile.is_absolute() && music.is_absolute());
    assert!(profile
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("sonora-qa"));
    std::fs::create_dir_all(&profile).unwrap();
    let db = Db::open(&profile.join("library.redb")).unwrap();
    let result = library::scan_folder(&db, &music, &profile.join("covers"), library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    let tracks = db.all_tracks().unwrap();
    if let Some(track) = tracks.first() {
        db.update_stats(&track.id, |s| {
            s.favorite = true;
        })
        .unwrap();
    }
    db.upsert_playlist(&serde_json::from_value(serde_json::json!({
        "id":"qa-playlist","name":"夜间听歌","track_ids":tracks.iter().map(|t|&t.id).collect::<Vec<_>>(),
        "created":1,"is_smart":false
    })).unwrap()).unwrap();
    db.set_setting("app_settings",&serde_json::json!({"music_folders":[music],"auto_scan_on_start":false,"volume":0.05,"theme":"dark"}).to_string()).unwrap();
    println!("QA profile created: {} / {:?}", profile.display(), result);
}
