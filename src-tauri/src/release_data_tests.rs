//! Disposable, offline release-data acceptance. Never opens an existing profile.
use crate::{db::Db, library, lyrics, models::Playlist};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        assert!(!entry.file_type().unwrap().is_symlink());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &destination.join(entry.file_name()));
        } else {
            std::fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
        }
    }
}

fn hashes(root: &Path, dir: &Path, result: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            hashes(root, &entry.path(), result);
        } else {
            result.insert(
                entry
                    .path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into(),
                format!("{:x}", Sha256::digest(std::fs::read(entry.path()).unwrap())),
            );
        }
    }
}

#[test]
fn release_data_roundtrip() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "sonora-release-data-{}-{stamp}",
        std::process::id()
    ));
    assert!(
        !root.exists(),
        "Use a new disposable directory, never an existing profile"
    );
    let music = root.join("music");
    let moved = root.join("moved");
    let profile = root.join("profile");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&moved).unwrap();
    let audio = music.join("original.wav");
    // A one-second synthetic PCM file keeps the check independent of real music.
    let samples: Vec<i16> = (0..44100)
        .map(|i| ((i as f64 * 440.0 * std::f64::consts::TAU / 44100.0).sin() * 1000.0) as i16)
        .collect();
    let data_size = (samples.len() * 2) as u32;
    let mut wave = Vec::new();
    wave.extend(b"RIFF");
    wave.extend((36 + data_size).to_le_bytes());
    wave.extend(b"WAVEfmt ");
    wave.extend(16u32.to_le_bytes());
    wave.extend(1u16.to_le_bytes());
    wave.extend(1u16.to_le_bytes());
    wave.extend(44100u32.to_le_bytes());
    wave.extend(88200u32.to_le_bytes());
    wave.extend(2u16.to_le_bytes());
    wave.extend(16u16.to_le_bytes());
    wave.extend(b"data");
    wave.extend(data_size.to_le_bytes());
    for sample in samples {
        wave.extend(sample.to_le_bytes());
    }
    std::fs::write(&audio, wave).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    let db = Db::open(&profile.join("library.redb")).unwrap();
    library::scan_folder(&db, &music, &profile.join("covers"), Default::default(), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    let track = db.all_tracks().unwrap().remove(0);
    db.update_stats(&track.id, |s| {
        s.favorite = true;
        s.rating = 4;
        s.play_count = 7;
    })
    .unwrap();
    db.upsert_playlist(&Playlist {
        id: "acceptance".into(),
        name: "Release data check".into(),
        track_ids: vec![track.id.clone()],
        ..Default::default()
    })
    .unwrap();
    db.set_setting(
        "app_settings",
        r#"{"fullscreen_mode":"letter","lyric_mode":"bilingual","muted":true}"#,
    )
    .unwrap();
    let mut lyric = lyrics::parse_lrc("[00:00.00]Offline original\n[00:02.00]Second sentence");
    lyric.user_delay_ms = 500;
    lyric.translations = vec![lyrics::LyricLine {
        time_ms: 0,
        text: "Offline translation".into(),
    }];
    lyric.source = Some("download persistence fixture (offline)".into());
    lyrics::save_for_record(&profile, &track, &lyric).unwrap();
    let saved = lyrics::load_for_record(&profile, &track).unwrap();
    drop(db);

    let check = |db: &Db, data: &Path| {
        let tracks = db.all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].id, track.id);
        let stats = db.stats(&track.id).unwrap();
        assert!(stats.favorite);
        assert_eq!(stats.rating, 4);
        assert_eq!(stats.play_count, 7);
        assert_eq!(
            db.playlist("acceptance").unwrap().unwrap().track_ids,
            vec![track.id.clone()]
        );
        assert!(db
            .get_setting("app_settings")
            .unwrap()
            .unwrap()
            .contains("letter"));
        assert_eq!(lyrics::load_for_record(data, &tracks[0]).unwrap(), saved);
    };
    let db = Db::open(&profile.join("library.redb")).unwrap();
    check(&db, &profile);
    let renamed = moved.join("renamed.wav");
    std::fs::rename(&audio, &renamed).unwrap();
    std::fs::rename(
        audio.with_extension("sonora.lyrics.json"),
        renamed.with_extension("sonora.lyrics.json"),
    )
    .unwrap();
    let report =
        library::repair::repair(&db, &moved, &profile.join("covers"), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(report.matched, 1);
    assert_eq!(report.failed, 0);
    check(&db, &profile);
    library::scan_folder(&db, &moved, &profile.join("covers"), Default::default(), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    check(&db, &profile);
    drop(db);

    let fresh = root.join("fresh-profile");
    std::fs::create_dir_all(&fresh).unwrap();
    let db = Db::open(&fresh.join("library.redb")).unwrap();
    library::scan_folder(&db, &moved, &fresh.join("covers"), Default::default(), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(
        lyrics::load_for_record(&fresh, &db.all_tracks().unwrap()[0]).unwrap(),
        saved
    );
    drop(db);

    // All handles are closed before copying redb, SQLite and lyric caches together.
    let backup = root.join("backup");
    let restored = root.join("restored");
    copy_tree(&profile, &backup);
    copy_tree(&backup, &restored);
    let mut before = BTreeMap::new();
    let mut after = BTreeMap::new();
    hashes(&profile, &profile, &mut before);
    hashes(&restored, &restored, &mut after);
    assert_eq!(before, after);
    let db = Db::open(&restored.join("library.redb")).unwrap();
    check(&db, &restored);
    drop(db);
    let evidence = serde_json::json!({
        "restart":true,"move_rename_repair":true,"rescan_without_duplicates":true,
        "fresh_profile_lyrics_offline":true,"closed_profile_backup_hashes":true,"restored_data":true,
        "preserved":["track_id","favorite","rating","play_count","playlist","settings","original","translation","lyric_delay"],
        "repair":report,"backup_files":before
    });
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec_pretty(&evidence).unwrap(),
    )
    .unwrap();
    println!("Release data acceptance passed: {}", root.display());
}

#[test]
fn copied_profile_uses_its_own_cover_cache_without_touching_audio_or_stats() {
    let root = std::env::temp_dir().join(format!("sonora-cover-profile-{}", crate::util::new_id()));
    let original = root.join("old-profile");
    let copied = root.join("copied-profile");
    let local = copied.join("covers");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("cached.png"), b"preserved cover bytes").unwrap();
    std::fs::write(local.join("external.png"), b"unrelated same name").unwrap();
    let db = Db::open(&copied.join("library.redb")).unwrap();
    for (id, cover) in [
        ("cached", original.join("covers/cached.png")),
        ("missing", original.join("covers/not-copied.png")),
        ("external", original.join("user-art/external.png")),
    ] {
        db.upsert_track(&crate::models::Track {
            id: id.into(),
            path: "unchanged-audio.wav".into(),
            cover_path: Some(cover.to_string_lossy().into()),
            ..Default::default()
        })
        .unwrap();
    }
    db.update_stats("cached", |s| {
        s.favorite = true;
        s.play_count = 7;
    })
    .unwrap();
    db.relocate_cached_covers(&local).unwrap();
    let track = db.track("cached").unwrap().unwrap();
    assert_eq!(
        track.cover_path,
        Some(local.join("cached.png").to_string_lossy().into())
    );
    assert_eq!(track.path, "unchanged-audio.wav");
    assert_eq!(
        db.track("missing").unwrap().unwrap().cover_path,
        Some(
            original
                .join("covers/not-copied.png")
                .to_string_lossy()
                .into()
        )
    );
    assert_eq!(
        db.track("external").unwrap().unwrap().cover_path,
        Some(
            original
                .join("user-art/external.png")
                .to_string_lossy()
                .into()
        )
    );
    let stats = db.stats("cached").unwrap();
    assert!(stats.favorite);
    assert_eq!(stats.play_count, 7);
    assert!(!original.exists());
    db.relocate_cached_covers(&local).unwrap();
    assert_eq!(
        db.track("cached").unwrap().unwrap().cover_path,
        track.cover_path
    );
}
