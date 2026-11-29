//! Generated-media-only native UI profile. Never points at the personal library.
use sonora_lib::{
    db::{statistics::VideoEntry, Db},
    library,
};
fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../artifacts/video-rewrite-20261021");
    let profile = root.join("native-ui-profile");
    std::fs::create_dir_all(profile.join("covers")).unwrap();
    let db = Db::open(&profile.join("library.redb")).unwrap();
    let song = root.join("fixtures/song.wav").canonicalize().unwrap();
    library::scan_files(&db, &[song], &profile.join("covers"), library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    let mut settings: serde_json::Value = db
        .get_setting("app_settings")
        .unwrap()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::json!({}));
    settings["wasapi_exclusive"] = true.into();
    settings["close_to_tray"] = false.into();
    db.set_setting("app_settings", &serde_json::to_string(&settings).unwrap())
        .unwrap();
    for name in ["multi.mkv", "plain.mp4"] {
        let path = root.join("fixtures").join(name).canonicalize().unwrap();
        let meta = path.metadata().unwrap();
        let id = format!("video:{}", library::fingerprint(&path).unwrap());
        db.statistics
            .index_videos(&[VideoEntry {
                id: id.clone(),
                path: path.to_string_lossy().into_owned(),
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
        if name == "multi.mkv" {
            let song = db.all_tracks().unwrap()[0].id.clone();
            db.statistics.bind(&song, Some(&id)).unwrap();
        }
    }
    println!(
        "Native video UI fixture profile ready: {}",
        profile.display()
    );
}
