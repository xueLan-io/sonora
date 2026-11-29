//! 端到端集成测试：合成带 RIFF INFO 标签的 WAV -> 扫描入库 -> 解码管线播放。
//! 覆盖扫描器、lofty 标签解析、symphonia 解码、重采样、变速全链路。

use sonora_lib::audio::pipeline::TrackPipeline;
use sonora_lib::db::Db;
use sonora_lib::library;
use std::path::{Path, PathBuf};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sonora-it-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// 写一个带 RIFF INFO 标签的立体声 PCM WAV（16-bit）
fn write_tagged_wav(path: &Path, title: &str, artist: &str, album: &str, seconds: f64) {
    let rate = 44100u32;
    let frames = (seconds * rate as f64) as usize;
    let mut data = Vec::with_capacity(frames * 4);
    for i in 0..frames {
        let t = i as f64 / rate as f64;
        let l = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 0.4;
        let r = (2.0 * std::f64::consts::PI * 554.0 * t).sin() * 0.4;
        data.extend_from_slice(&((l * 30000.0) as i16).to_le_bytes());
        data.extend_from_slice(&((r * 30000.0) as i16).to_le_bytes());
    }

    let mut fmt = Vec::new();
    fmt.extend_from_slice(&1u16.to_le_bytes()); // PCM
    fmt.extend_from_slice(&2u16.to_le_bytes()); // 声道
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&(rate * 4).to_le_bytes());
    fmt.extend_from_slice(&4u16.to_le_bytes());
    fmt.extend_from_slice(&16u16.to_le_bytes());

    let mut info = b"INFO".to_vec();
    for (id, value) in [
        (*b"INAM", title),
        (*b"IART", artist),
        (*b"IPRD", album),
        (*b"IGNR", "Test"),
        (*b"ICRD", "2024"),
    ] {
        let mut v = value.as_bytes().to_vec();
        v.push(0);
        info.extend_from_slice(&id);
        info.extend_from_slice(&(v.len() as u32).to_le_bytes());
        info.extend_from_slice(&v);
        if v.len() % 2 == 1 {
            info.push(0);
        }
    }

    let mut riff = b"WAVE".to_vec();
    let push_chunk = |id: &[u8; 4], payload: &[u8], riff: &mut Vec<u8>| {
        riff.extend_from_slice(id);
        riff.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        riff.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            riff.push(0);
        }
    };
    push_chunk(b"fmt ", &fmt, &mut riff);
    push_chunk(b"LIST", &info, &mut riff);
    push_chunk(b"data", &data, &mut riff);

    let mut file = Vec::new();
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(riff.len() as u32).to_le_bytes());
    file.extend_from_slice(&riff);
    std::fs::write(path, file).expect("write wav");
}

#[test]
fn moving_and_renaming_preserves_identity_stats_and_playlist() {
    let dir = temp_dir("relocate-stable");
    let old = dir.join("old");
    let new = dir.join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    let file = old.join("before.wav");
    write_tagged_wav(&file, "Move", "Artist", "Album", 0.2);
    let db = Db::open(&dir.join("library.redb")).unwrap();
    let covers = dir.join("covers");
    library::scan_folder(&db, &old, &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    let track = db.all_tracks().unwrap().remove(0);
    db.update_stats(&track.id, |s| {
        s.favorite = true;
        s.rating = 4;
        s.play_count = 7;
        s.last_played = 42;
    })
    .unwrap();
    db.upsert_playlist(
        &serde_json::from_value(serde_json::json!({
            "id":"p","name":"Keep","track_ids":[track.id],"created":1,"is_smart":false
        }))
        .unwrap(),
    )
    .unwrap();
    let moved = new.join("after.wav");
    std::fs::rename(&file, &moved).unwrap();
    let result = library::scan_folder(&db, &new, &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(result.added, 0);
    assert_eq!(result.relocated, 1);
    let records = db.all_tracks().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, track.id);
    assert_eq!(Path::new(&records[0].path), moved);
    let stats = db.stats(&track.id).unwrap();
    assert!(stats.favorite);
    assert_eq!(stats.play_count, 7);
    assert_eq!(stats.rating, 4);
    assert_eq!(
        db.playlist("p").unwrap().unwrap().track_ids,
        vec![track.id.clone()]
    );
    assert!(TrackPipeline::open(&moved, 48000, 1.0).is_ok());
    let rescan = library::scan_folder(&db, &new, &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(rescan.added, 0);
    assert_eq!(db.track_count().unwrap(), 1);
    assert_eq!(db.remove_tracks_under(&new.to_string_lossy()).unwrap(), 1);
    assert!(db.playlist("p").unwrap().unwrap().track_ids.is_empty());
}

#[test]
fn legacy_missing_path_and_existing_duplicate_merge_references() {
    let dir = temp_dir("legacy-merge");
    let covers = dir.join("covers");
    let original = dir.join("old.wav");
    let moved = dir.join("moved.wav");
    write_tagged_wav(&original, "Legacy", "Artist", "Album", 0.2);
    let db = Db::open(&dir.join("lib.redb")).unwrap();
    let mut old = library::build_track(&original, &covers, None).unwrap();
    old.id = "legacy-path-id".into();
    old.fingerprint = None;
    old.file_modified_ms = None;
    old.date_added = 1;
    db.upsert_track(&old).unwrap();
    db.update_stats(&old.id, |s| {
        s.favorite = true;
        s.play_count = 3;
        s.rating = 5;
    })
    .unwrap();
    std::fs::rename(&original, &moved).unwrap();
    let duplicate = library::build_track(&moved, &covers, None).unwrap();
    db.upsert_track(&duplicate).unwrap();
    db.update_stats(&duplicate.id, |s| {
        s.play_count = 2;
        s.last_played = 80;
    })
    .unwrap();
    db.upsert_playlist(&serde_json::from_value(serde_json::json!({"id":"p","name":"Keep","track_ids":[old.id,duplicate.id],"created":1,"is_smart":false})).unwrap()).unwrap();
    let result =
        library::scan_files(&db, std::slice::from_ref(&moved), &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(result.merged, 1);
    assert_eq!(db.track_count().unwrap(), 1);
    let kept = db.track(&old.id).unwrap().unwrap();
    assert_eq!(Path::new(&kept.path), moved);
    assert!(kept.fingerprint.is_some());
    let stats = db.stats(&old.id).unwrap();
    assert!(stats.favorite);
    assert_eq!(stats.play_count, 5);
    assert_eq!(stats.last_played, 80);
    assert_eq!(stats.rating, 5);
    assert_eq!(
        db.playlist("p").unwrap().unwrap().track_ids,
        vec![old.id.clone()]
    );
    library::scan_files(&db, &[moved], &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(db.stats(&old.id).unwrap().play_count, 5);
}

#[test]
fn identical_copies_deduplicate_but_same_tags_different_audio_stay_separate() {
    let dir = temp_dir("versions");
    let covers = dir.join("covers");
    let db = Db::open(&dir.join("lib.redb")).unwrap();
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    let copy = dir.join("copy.wav");
    write_tagged_wav(&a, "Same", "Artist", "Album", 0.2);
    std::fs::copy(&a, &copy).unwrap();
    write_tagged_wav(&b, "Same", "Artist", "Album", 0.2);
    let mut bytes = std::fs::read(&b).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&b, bytes).unwrap();
    let result = library::scan_files(&db, &[a.clone(), copy, b], &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(result.added, 2);
    assert_eq!(db.track_count().unwrap(), 2);
    let track = db
        .all_tracks()
        .unwrap()
        .into_iter()
        .find(|t| Path::new(&t.path) == a)
        .unwrap();
    let renamed = dir.join("renamed.wav");
    std::fs::rename(&a, &renamed).unwrap();
    let found = library::relocate_track(&db, &track.id, &dir, &covers).unwrap();
    assert_eq!(found.id, track.id);
    assert!(Path::new(&found.path).is_file());
    assert_eq!(db.track_count().unwrap(), 2);
}

#[test]
fn legacy_folder_relocation_rejects_ambiguous_versions_and_allows_specific_file() {
    let dir = temp_dir("legacy-relocation-choice");
    let covers = dir.join("covers");
    let old_path = dir.join("old.wav");
    write_tagged_wav(&old_path, "Legacy", "Artist", "Album", 0.2);
    let db = Db::open(&dir.join("library.redb")).unwrap();
    let mut old = library::build_track(&old_path, &covers, None).unwrap();
    old.id = "legacy-choice".into();
    old.fingerprint = None;
    old.file_modified_ms = None;
    db.upsert_track(&old).unwrap();
    db.update_stats(&old.id, |s| {
        s.favorite = true;
        s.play_count = 9;
    })
    .unwrap();
    let moved_dir = dir.join("moved");
    std::fs::create_dir_all(&moved_dir).unwrap();
    let chosen = moved_dir.join("chosen.wav");
    std::fs::rename(&old_path, &chosen).unwrap();
    let different = moved_dir.join("different.wav");
    std::fs::copy(&chosen, &different).unwrap();
    let mut bytes = std::fs::read(&different).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&different, bytes).unwrap();

    let err = library::relocate_track(&db, &old.id, &moved_dir, &covers).unwrap_err();
    assert!(err.to_string().contains("多个"));
    assert_eq!(db.track(&old.id).unwrap().unwrap().path, old.path);
    let found = library::relocate_track(&db, &old.id, &chosen, &covers).unwrap();
    assert_eq!(found.id, old.id);
    assert_eq!(Path::new(&found.path), chosen);
    assert!(found.fingerprint.is_some());
    assert_eq!(db.track_count().unwrap(), 1);
    assert!(db.stats(&old.id).unwrap().favorite);
    assert_eq!(db.stats(&old.id).unwrap().play_count, 9);
}

#[test]
fn scan_and_decode_end_to_end() {
    let dir = temp_dir("scan");
    let covers = dir.join("covers");
    write_tagged_wav(
        &dir.join("01-Test Song.wav"),
        "测试歌曲",
        "测试艺术家",
        "测试专辑",
        2.0,
    );

    let db = Db::open(&dir.join("lib.redb")).expect("open db");
    let result = library::scan_folder(&db, &dir, &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).expect("scan");
    assert_eq!(result.added, 1, "scan result: {result:?}");
    assert_eq!(result.failed, 0);

    let tracks = db.all_tracks().expect("all tracks");
    assert_eq!(tracks.len(), 1);
    let track = &tracks[0];
    assert_eq!(track.title, "测试歌曲");
    assert_eq!(track.artist, "测试艺术家");
    assert_eq!(track.album, "测试专辑");
    assert_eq!(track.genre, "Test");
    assert_eq!(track.year, Some(2024));
    assert_eq!(track.sample_rate, 44100);
    assert_eq!(track.channels, 2);
    assert!(
        (track.duration_ms as i64 - 2000).abs() < 100,
        "duration {}",
        track.duration_ms
    );
    assert_eq!(track.format, "WAV");
    assert!(track.supported);

    // 解码管线：循环 pull（引擎行为），应产出非静音的立体声 48kHz 音频
    let mut pipeline =
        TrackPipeline::open(Path::new(&track.path), 48000, 1.0).expect("open pipeline");
    assert_eq!(pipeline.source_rate(), 44100);
    let mut out = Vec::new();
    let mut total = 0usize;
    for _ in 0..100 {
        total += pipeline.pull(&mut out, 48000).expect("pull");
        if total >= 47000 || pipeline.is_drained() {
            break;
        }
    }
    assert!(total >= 47000, "expected ~48000 frames, got {total}");
    assert_eq!(out.len(), total * 2);
    let rms: f64 =
        (out.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / out.len() as f64).sqrt();
    assert!(rms > 0.1, "decoded audio too quiet: rms={rms}");
    assert!(
        out.iter().all(|s| s.is_finite() && s.abs() <= 1.0),
        "samples out of range"
    );

    // seek 到 1 秒后继续解码
    pipeline.seek_ms(1000).expect("seek");
    let mut out2 = Vec::new();
    pipeline.pull(&mut out2, 4800).expect("pull after seek");
    assert!(out2.len() >= 9600);
}

#[test]
fn pipeline_speed_and_drain() {
    let dir = temp_dir("speed");
    write_tagged_wav(&dir.join("tone.wav"), "Tone", "A", "B", 1.0);

    let mut pipeline = TrackPipeline::open(&dir.join("tone.wav"), 48000, 1.0).expect("open");
    // 2 倍速：1 秒音频 -> 约 0.5 秒输出
    pipeline.set_speed(2.0);
    let mut total = 0usize;
    let mut out = Vec::new();
    for _ in 0..200 {
        let n = pipeline.pull(&mut out, 4096).expect("pull");
        total += n;
        if pipeline.is_drained() {
            break;
        }
    }
    assert!(pipeline.is_drained(), "pipeline should drain");
    let expected = 24000usize; // 1s * 48000 / 2
    assert!(
        (total as i64 - expected as i64).abs() < 1200,
        "speed=2 total frames {total}, expected ~{expected}"
    );
    assert!(out.iter().all(|s| s.is_finite()));
}

#[test]
fn rescan_updates_metadata() {
    let dir = temp_dir("rescan");
    let covers = dir.join("covers");
    let wav = dir.join("song.wav");
    write_tagged_wav(&wav, "旧标题", "旧艺术家", "旧专辑", 1.0);

    let db = Db::open(&dir.join("lib.redb")).expect("open db");
    library::scan_folder(&db, &dir, &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).expect("scan");
    let before = db.all_tracks().expect("tracks")[0].clone();
    assert_eq!(before.title, "旧标题");
    let added_at = before.date_added;

    // 直接改文件标签后重新扫描
    write_tagged_wav(&wav, "新标题", "新艺术家", "新专辑", 1.0);
    let result = library::scan_folder(&db, &dir, &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).expect("rescan");
    assert_eq!(result.updated, 1);
    assert_eq!(result.added, 0);

    let after = db.all_tracks().expect("tracks")[0].clone();
    assert_eq!(after.title, "新标题");
    assert_eq!(after.artist, "新艺术家");
    // date_added 保持不变（更新而非新增）
    assert_eq!(after.date_added, added_at);
}

#[test]
fn batch_repair_moved_and_renamed_tracks_protects_unmatched_references() {
    let dir = temp_dir("batch-repair");
    let old = dir.join("old");
    let new = dir.join("new");
    let covers = dir.join("covers");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    write_tagged_wav(&old.join("moving.wav"), "Moving", "Artist", "Album", 0.1);
    write_tagged_wav(&old.join("deleted.wav"), "Deleted", "Artist", "Album", 0.1);
    let db = Db::open(&dir.join("library.redb")).unwrap();
    library::scan_folder(&db, &old, &covers, library::ScanOptions { quality_merge: false, owned_dir: None }, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    let moving = db
        .all_tracks()
        .unwrap()
        .into_iter()
        .find(|t| t.title == "Moving")
        .unwrap();
    let deleted = db
        .all_tracks()
        .unwrap()
        .into_iter()
        .find(|t| t.title == "Deleted")
        .unwrap();
    for track in [&moving, &deleted] {
        db.update_stats(&track.id, |s| {
            s.favorite = true;
            s.play_count = 7;
        })
        .unwrap();
    }
    db.upsert_playlist(&serde_json::from_value(serde_json::json!({"id":"preserve","name":"Keep","track_ids":[moving.id,deleted.id],"created":1,"is_smart":false})).unwrap()).unwrap();
    std::fs::rename(old.join("moving.wav"), new.join("renamed.wav")).unwrap();
    std::fs::remove_file(old.join("deleted.wav")).unwrap();
    let report = library::repair::repair(&db, &new, &covers, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(
        (
            report.scanned,
            report.missing,
            report.matched,
            report.failed
        ),
        (1, 2, 1, 1)
    );
    let fixed = db.track(&moving.id).unwrap().unwrap();
    assert_eq!(Path::new(&fixed.path), new.join("renamed.wav"));
    assert!(db.track(&deleted.id).unwrap().is_some());
    assert_eq!(
        db.playlist("preserve").unwrap().unwrap().track_ids,
        [moving.id.clone(), deleted.id.clone()]
    );
    assert!(db.stats(&deleted.id).unwrap().favorite);
    assert_eq!(db.stats(&moving.id).unwrap().play_count, 7);
    assert!(report
        .rows
        .iter()
        .any(|r| r.id == deleted.id && r.new_path.is_none() && r.reason.is_some()));
    let repeated = library::repair::repair(&db, &new, &covers, &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false)).unwrap();
    assert_eq!(
        (repeated.missing, repeated.matched, repeated.failed),
        (1, 0, 1)
    );
}
