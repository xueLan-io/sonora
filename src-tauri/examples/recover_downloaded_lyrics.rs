//! Recover cached downloads between explicitly selected profiles. Source databases
//! are copied before reading; original databases and music files are never edited.
use sonora_lib::{db::Db, library};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn cache_path(profile: &Path, id: &str) -> PathBuf {
    profile
        .join("lyrics")
        .join(format!("{:x}.json", Sha256::digest(id.as_bytes())))
}

fn snapshot(profile: &Path, output: &Path) -> Db {
    let original = profile.join("library.redb");
    assert!(original.is_file(), "Profile database must exist");
    std::fs::copy(original, output).unwrap();
    Db::open(output).unwrap()
}

fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let source = PathBuf::from(&args[0]);
    let destination = PathBuf::from(&args[1]);
    let output = PathBuf::from(&args[2]);
    let apply = args.get(3).is_some_and(|a| a == "--apply");
    assert!(source.is_absolute() && destination.is_absolute() && output.is_absolute());
    assert!(source != destination && output != source && output != destination);
    std::fs::create_dir_all(&output).unwrap();
    let source_db = snapshot(&source, &output.join("source-library.redb"));
    let destination_db = snapshot(&destination, &output.join("destination-library.redb"));
    let destination_tracks = destination_db.all_tracks().unwrap();
    let mut recovered = 0;
    let mut report = Vec::new();
    for track in source_db.all_tracks().unwrap() {
        let cached = cache_path(&source, &track.id);
        if !cached.is_file() {
            continue;
        }
        let bytes = std::fs::read(&cached).unwrap();
        let mut lyric: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        if lyric["lines"].as_array().is_none_or(|a| a.is_empty()) {
            continue;
        }
        let hash = track
            .fingerprint
            .clone()
            .or_else(|| library::fingerprint(Path::new(&track.path)).ok());
        let matches = destination_tracks
            .iter()
            .filter(|candidate| {
                candidate.path.eq_ignore_ascii_case(&track.path)
                    || hash.as_ref().is_some_and(|h| {
                        candidate.fingerprint.as_ref() == Some(h)
                            || (candidate.file_size == track.file_size
                                && library::fingerprint(Path::new(&candidate.path))
                                    .ok()
                                    .as_ref()
                                    == Some(h))
                    })
            })
            .collect::<Vec<_>>();
        if lyric["title"].is_null() {
            lyric["title"] = track.title.clone().into();
        }
        if lyric["artist"].is_null() {
            lyric["artist"] = track.artist.clone().into();
        }
        if lyric["album"].is_null() {
            lyric["album"] = track.album.clone().into();
        }
        let recovered_bytes = serde_json::to_vec_pretty(&lyric).unwrap();
        let mut targets = Vec::new();
        if matches.len() == 1 {
            targets.push(cache_path(&destination, &matches[0].id));
        }
        if let Some(h) = hash {
            targets.push(cache_path(&destination, &format!("sha256:{h}")));
        }
        targets.sort();
        targets.dedup();
        if apply {
            for target in &targets {
                if target.exists() {
                    continue;
                }
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::fs::write(target, &recovered_bytes).unwrap();
            }
            recovered += usize::from(!targets.is_empty());
        }
        report.push(serde_json::json!({
            "title":track.title,"original_lines":lyric["lines"].as_array().unwrap().len(),
            "translation_lines":lyric["translations"].as_array().map_or(0,Vec::len),
            "matched_records":matches.len(),"targets":targets,
            "related_records":destination_tracks.iter().filter(|candidate| candidate.title == track.title)
                .map(|candidate| serde_json::json!({"title":candidate.title,"artist":candidate.artist,"duration_ms":candidate.duration_ms,"path":candidate.path})).collect::<Vec<_>>(),
        }));
    }
    let result = serde_json::json!({"applied":apply,"recovered":recovered,"downloads":report});
    std::fs::write(
        output.join("recovery-report.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
    println!("{}", serde_json::to_string_pretty(&result).unwrap());
}
