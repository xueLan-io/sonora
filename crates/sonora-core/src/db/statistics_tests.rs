use super::statistics::{ReferenceOperation, Statistics, VideoEntry};
use crate::models::TrackStats;
use std::{collections::HashMap, sync::Arc};

fn database() -> Statistics {
    Statistics::open(
        &std::env::temp_dir().join(format!("sonora-stats-{}.sqlite", crate::util::new_id())),
    )
    .unwrap()
}

#[test]
fn migration_is_idempotent_and_does_not_invent_weekly_events() {
    let db = database();
    let old = HashMap::from([(
        "legacy".into(),
        TrackStats {
            play_count: 91,
            favorite: true,
            last_played: 100,
            ..Default::default()
        },
    )]);
    db.migrate(&old).unwrap();
    db.migrate(&old).unwrap();
    assert_eq!(db.stats("legacy").unwrap().play_count, 91);
    assert!(db.stats("legacy").unwrap().favorite);
    assert!(db.ranking(Some(0)).unwrap().is_empty());
    db.record_play("legacy", "new", 300).unwrap();
    db.migrate(&old).unwrap();
    assert_eq!(db.stats("legacy").unwrap().play_count, 92);
    assert_eq!(db.ranking(Some(300)).unwrap()[0].play_count, 1);
    assert!(db.ranking(Some(301)).unwrap().is_empty());
}

#[test]
fn concurrent_receipts_and_retries_count_exactly_once() {
    let db = Arc::new(database());
    let mut jobs = Vec::new();
    for thread in 0..8 {
        let db = db.clone();
        jobs.push(std::thread::spawn(move || {
            for n in 0..20 {
                let key = format!("{thread}:{n}");
                db.record_play("song", &key, 500).unwrap();
                db.record_play("song", &key, 500).unwrap();
            }
        }));
    }
    for job in jobs {
        job.join().unwrap();
    }
    assert_eq!(db.stats("song").unwrap().play_count, 160);
    assert_eq!(db.ranking(Some(0)).unwrap()[0].play_count, 160);
}

#[test]
fn empty_rankings_and_equal_counts_have_stable_order() {
    let db = database();
    assert!(db.ranking(None).unwrap().is_empty());
    for id in ["z", "b", "a"] {
        db.record_play(id, id, 100).unwrap();
    }
    assert_eq!(
        db.ranking(None)
            .unwrap()
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "z"]
    );
    db.record_play("z", "new-z", 101).unwrap();
    assert_eq!(db.ranking(None).unwrap()[0].id, "z");
}

#[test]
fn merge_replay_preserves_history_favorites_and_bindings_without_double_add() {
    let db = database();
    db.migrate(&HashMap::new()).unwrap();
    db.record_play("a", "a", 10).unwrap();
    db.record_play("b", "b", 20).unwrap();
    db.update("b", |s| s.favorite = true).unwrap();
    let path = std::env::temp_dir().join(format!("sonora-video-{}.mp4", crate::util::new_id()));
    std::fs::write(&path, b"fixture-video").unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    let video = VideoEntry {
        id: "video".into(),
        path: path.to_string_lossy().into_owned(),
        title: "test".into(),
        file_size: metadata.len(),
        modified_ms: metadata
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64,
        indexed_at: 1,
    };
    db.index_videos(std::slice::from_ref(&video)).unwrap();
    db.bind("b", Some("video")).unwrap();
    db.bind("b", Some("video")).unwrap();
    let op = ReferenceOperation::Merge {
        keeper: "a".into(),
        aliases: vec!["b".into()],
    };
    db.apply_reference("merge-1", &op).unwrap();
    db.apply_reference("merge-1", &op).unwrap();
    assert_eq!(db.stats("a").unwrap().play_count, 2);
    assert!(db.stats("a").unwrap().favorite);
    assert_eq!(db.ranking(Some(0)).unwrap()[0].play_count, 2);
    assert_eq!(db.videos().unwrap()[0].track_ids, ["a"]);
    std::fs::write(&path, b"changed").unwrap();
    assert!(!db.videos().unwrap()[0].available);
    assert!(db.bind("c", Some("video")).is_err());
    assert_eq!(db.videos().unwrap()[0].track_ids, ["a"]);
    db.apply_reference(
        "remove",
        &ReferenceOperation::Remove {
            ids: vec!["a".into()],
        },
    )
    .unwrap();
    assert!(db.ranking(None).unwrap().is_empty());
    assert!(db.videos().unwrap()[0].track_ids.is_empty());
}

#[test]
fn reopening_preserves_video_bindings_and_detects_same_path_replacement() {
    let root = std::env::temp_dir().join(format!("sonora-reopen-{}", crate::util::new_id()));
    std::fs::create_dir_all(&root).unwrap();
    let database_path = root.join("statistics.sqlite");
    let video_path = root.join("mv.mp4");
    std::fs::write(&video_path, b"first-video").unwrap();
    let metadata = std::fs::metadata(&video_path).unwrap();
    let entry = VideoEntry {
        id: "content-a".into(),
        path: video_path.to_string_lossy().into_owned(),
        title: "MV".into(),
        file_size: metadata.len(),
        modified_ms: metadata
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64,
        indexed_at: 1,
    };
    {
        let db = Statistics::open(&database_path).unwrap();
        db.index_videos(std::slice::from_ref(&entry)).unwrap();
        db.bind("song", Some(&entry.id)).unwrap();
        db.bind("song", Some(&entry.id)).unwrap();
        db.record_play("song", "receipt", 100).unwrap();
    }
    {
        let db = Statistics::open(&database_path).unwrap();
        assert_eq!(db.videos().unwrap()[0].track_ids, ["song"]);
        assert!(db.videos().unwrap()[0].available);
        db.record_play("song", "receipt", 100).unwrap();
        assert_eq!(db.stats("song").unwrap().play_count, 1);
        std::fs::write(&video_path, b"replacement-video").unwrap();
        assert!(!db.videos().unwrap()[0].available);
        let replacement = VideoEntry {
            id: "content-b".into(),
            file_size: 17,
            ..entry
        };
        db.index_videos(&[replacement]).unwrap();
        let videos = db.videos().unwrap();
        let old = videos.iter().find(|v| v.video.id == "content-a").unwrap();
        assert!(!old.available);
        assert_eq!(old.track_ids, ["song"]);
        assert!(db.bind("other", Some("content-a")).is_err());
    }
    std::fs::remove_dir_all(root).unwrap();
}
