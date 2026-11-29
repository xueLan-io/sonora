//! Disposable integration check of the actual bundled sidecar, decoder and library.
use sonora_lib::{
    db::Db,
    decrypt::{DecryptContext, DecryptJobs, DecryptSnapshot},
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

fn wait(jobs: &DecryptJobs) -> DecryptSnapshot {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let snapshot = jobs.snapshot();
        if !snapshot.active {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "decrypt task exceeded probe deadline"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(
        args.len(),
        4,
        "decrypt_probe <fixtures> <new-profile> <backend.exe>"
    );
    let fixtures = PathBuf::from(&args[1]).canonicalize()?;
    let profile = PathBuf::from(&args[2]);
    std::fs::create_dir(&profile)?;
    let profile = profile.canonicalize()?;
    let backend = PathBuf::from(&args[3]).canonicalize()?;
    let covers = profile.join("covers");
    std::fs::create_dir(&covers)?;
    let db = Arc::new(Db::open(&profile.join("library.redb"))?);
    let context = || DecryptContext {
        data: profile.clone(),
        covers: covers.clone(),
        db: db.clone(),
        backend: backend.clone(),
        quality_merge: false,
    };
    let jobs = DecryptJobs::default();
    jobs.start(
        vec![fixtures.join("source").to_string_lossy().into_owned()],
        Some(profile.join("decrypted")),
        true,
        context(),
    )?;
    let first = wait(&jobs);
    assert!(first.error.is_none(), "{first:?}");
    assert_eq!(
        first
            .rows
            .iter()
            .filter(|row| row.status == "done" && row.imported)
            .count(),
        2,
        "{first:?}"
    );
    assert_eq!(
        first
            .rows
            .iter()
            .filter(|row| row.status == "failed")
            .count(),
        2,
        "{first:?}"
    );
    assert_eq!(db.track_count()?, 2);
    let original_ids: Vec<_> = db.all_tracks()?.into_iter().map(|t| t.id).collect();
    let id = &original_ids[0];
    let mut stats = db.stats(id)?;
    stats.favorite = true;
    stats.rating = 5;
    db.upsert_stats(id, &stats)?;
    db.upsert_playlist(&serde_json::from_value(serde_json::json!({"id":"decrypt-qa","name":"Retain references","track_ids":[id],"created":0,"is_smart":false}))?)?;
    jobs.start(
        vec![fixtures.join("source").to_string_lossy().into_owned()],
        Some(profile.join("decrypted")),
        true,
        context(),
    )?;
    let second = wait(&jobs);
    assert_eq!(
        second
            .rows
            .iter()
            .filter(|row| row.status == "done" && row.reused)
            .count(),
        2
    );
    assert_eq!(db.track_count()?, 2);
    assert!(db.stats(id)?.favorite);
    assert_eq!(db.stats(id)?.rating, 5);
    assert_eq!(
        db.playlist("decrypt-qa")?.unwrap().track_ids,
        vec![id.clone()]
    );
    for id in &original_ids {
        assert!(db.track(id)?.is_some());
    }

    let batch = profile.join("cancel-input");
    std::fs::create_dir(&batch)?;
    for index in 0..10 {
        std::fs::copy(
            fixtures.join("source/fixture.ncm"),
            batch.join(format!("{index:02}.ncm")),
        )?;
    }
    jobs.start(
        vec![batch.to_string_lossy().into_owned()],
        Some(profile.join("cancel-output")),
        true,
        context(),
    )?;
    let deadline = Instant::now() + Duration::from_secs(10);
    while jobs
        .snapshot()
        .rows
        .iter()
        .all(|row| row.status != "working")
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    jobs.cancel();
    let cancelled = wait(&jobs);
    assert!(cancelled.rows.iter().any(|row| row.status == "cancelled"));
    assert_eq!(db.track_count()?, 2);
    drop(jobs);
    while Arc::strong_count(&db) > 1 {
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(db);
    let reopened = Arc::new(Db::open(&profile.join("library.redb"))?);
    assert_eq!(reopened.track_count()?, 2);
    assert!(reopened.stats(id)?.favorite);
    assert_eq!(
        reopened.playlist("decrypt-qa")?.unwrap().track_ids,
        vec![id.clone()]
    );

    let export_data = profile.join("export-only");
    std::fs::create_dir(&export_data)?;
    let empty = Arc::new(Db::open(&export_data.join("library.redb"))?);
    let jobs = DecryptJobs::default();
    jobs.start(
        vec![fixtures
            .join("source/fixture.ncm")
            .to_string_lossy()
            .into_owned()],
        Some(profile.join("decrypted")),
        false,
        DecryptContext {
            data: export_data,
            covers,
            db: empty.clone(),
            backend,
            quality_merge: false,
        },
    )?;
    let export = wait(&jobs);
    assert_eq!(export.rows[0].status, "done", "{export:?}");
    assert!(!export.rows[0].imported);
    assert_eq!(empty.track_count()?, 0);
    let report = serde_json::json!({"first":first,"repeat":second,"cancel":cancelled,"export_only":export,
        "db_tracks":2,"favorites_retained":true,"playlist_retained":true,"restart":true});
    std::fs::write(
        profile.join("probe-results.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!("DECRYPT PROBE OK: real sidecar, native decoding, import, reuse, cancellation, export-only, identity and restart");
    Ok(())
}
