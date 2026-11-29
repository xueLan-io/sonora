//! Creates a fresh disposable native QA profile; refuses existing databases.
use sonora_lib::{db::Db, library};
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::args_os().nth(1).expect("absolute QA directory"));
    assert!(root.is_absolute());
    let profile = root.join("profile");
    assert!(
        !profile.join("library.redb").exists(),
        "never overwrite a profile"
    );
    std::fs::create_dir_all(&profile).unwrap();
    let db = Db::open(&profile.join("library.redb")).unwrap();
    library::scan_folder(
        &db,
        &root.join("music"),
        &profile.join("covers"),
        library::ScanOptions { quality_merge: false, owned_dir: None },
        &|_, _, _| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    db.set_setting(
        "app_settings",
        &serde_json::json!({
            "theme":"dark", "lyric_mode":"bilingual", "volume":0.0,
            "desktop_lyrics":{"enabled":true,"width":760,"height":220,"x":240,"y":240},
            "music_folders":[root.join("music").to_string_lossy()]
        })
        .to_string(),
    )
    .unwrap();
    println!(
        "Disposable lyrics profile created: {} tracks",
        db.all_tracks().unwrap().len()
    );
}
