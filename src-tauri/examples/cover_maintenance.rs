//! Apply a reviewed local cover plan; audio bytes and library identities stay unchanged.
use sonora_lib::{db::Db, library::covers};
use std::path::PathBuf;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(args.len(), 4);
    let data = PathBuf::from(&args[1]);
    assert!(data.join("library.redb").is_file());
    let db = Db::open(&data.join("library.redb"))?;
    let plan: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(&args[2])?)?;
    let mut results = Vec::new();
    for item in plan {
        let id = item["id"].as_str().ok_or("missing track id")?;
        let image = PathBuf::from(item["image"].as_str().ok_or("missing image")?);
        let bytes = covers::read_image(&image)?;
        let saved = covers::assign(&db, &data.join("covers"), id, &bytes)?;
        assert!(saved.sidecar_saved, "Persistent cover sidecar failed");
        println!("Cover saved: {}", saved.track.title);
        results.push(serde_json::json!({"id":id,"cover":saved.track.cover_path,"sidecar_saved":saved.sidecar_saved}));
    }
    std::fs::write(&args[3], serde_json::to_vec_pretty(&results)?)?;
    Ok(())
}
