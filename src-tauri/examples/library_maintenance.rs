//! Explicit local maintenance: use only after backing up and closing the target player.
use sonora_lib::{
    db::Db,
    decrypt::{DecryptContext, DecryptJobs},
    library,
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() != 5 {
        return Err(
            "Usage: library_maintenance <profile> <backend.exe> <input-json> <audit-dir>".into(),
        );
    }
    let data = PathBuf::from(&args[1]);
    let backend = PathBuf::from(&args[2]);
    let audit = PathBuf::from(&args[4]);
    assert!(data.join("library.redb").is_file());
    assert!(backend.is_file());
    std::fs::create_dir_all(&audit)?;
    let db = Arc::new(Db::open(&data.join("library.redb"))?);
    std::fs::write(
        audit.join("tracks-before.json"),
        serde_json::to_vec_pretty(&db.all_tracks()?)?,
    )?;
    std::fs::write(
        audit.join("stats-before.json"),
        serde_json::to_vec_pretty(&db.all_stats()?)?,
    )?;
    std::fs::write(
        audit.join("playlists-before.json"),
        serde_json::to_vec_pretty(&db.playlists()?)?,
    )?;
    let inputs: serde_json::Value = serde_json::from_slice(&std::fs::read(&args[3])?)?;
    let paths: Vec<String> = serde_json::from_value(inputs["encrypted"].clone())?;
    if !paths.is_empty() {
        let jobs = DecryptJobs::default();
        jobs.start(
            paths,
            Some(data.join("decrypted")),
            true,
            DecryptContext {
                data: data.clone(),
                covers: data.join("covers"),
                db: db.clone(),
                backend,
                quality_merge: false,
            },
        )?;
        let started = Instant::now();
        let mut previous = usize::MAX;
        loop {
            let p = jobs.snapshot();
            if previous != p.done {
                println!("Decrypt {}/{}: {}", p.done, p.total, p.current);
                previous = p.done;
            }
            if !p.active {
                std::fs::write(
                    audit.join("decrypt-result.json"),
                    serde_json::to_vec_pretty(&p)?,
                )?;
                break;
            }
            if started.elapsed() > Duration::from_secs(7200) {
                jobs.cancel();
                return Err("Batch timeout".into());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    let audio: Vec<PathBuf> = serde_json::from_value::<Vec<String>>(inputs["audio"].clone())?
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let scan = library::scan_files(&db, &audio, &data.join("covers"), library::ScanOptions { quality_merge: false, owned_dir: None }, &|done, total, path| {
        println!("Import {done}/{total}: {path}");
    }, &std::sync::atomic::AtomicBool::new(false))?;
    std::fs::write(
        audit.join("scan-result.json"),
        serde_json::to_vec_pretty(&scan)?,
    )?;
    let tracks = db.all_tracks()?;
    std::fs::write(
        audit.join("tracks-after.json"),
        serde_json::to_vec_pretty(&tracks)?,
    )?;
    std::fs::write(
        audit.join("artists-after.json"),
        serde_json::to_vec_pretty(&library::group_artists(&tracks))?,
    )?;
    std::fs::write(
        audit.join("stats-after.json"),
        serde_json::to_vec_pretty(&db.all_stats()?)?,
    )?;
    std::fs::write(
        audit.join("playlists-after.json"),
        serde_json::to_vec_pretty(&db.resolved_playlists()?)?,
    )?;
    println!("Maintenance complete: {} tracks", tracks.len());
    Ok(())
}
