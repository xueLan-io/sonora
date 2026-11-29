//! Test-only CLI for the same archive extractor and manifest validation used by the app.
fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let root = std::env::temp_dir().join(format!("sonora-update-archive-{}", std::process::id()));
    if root.exists() {
        std::process::exit(3)
    }
    let result = sonora_lib::local_update::extract(std::path::Path::new(&args[1]), &root)
        .and_then(|()| sonora_lib::local_update::verify(&root, "0.5.0"));
    let output = match &result {
        Ok(m) => serde_json::json!({"ok": true, "version": m.version, "files": m.files.len()}),
        Err(error) => serde_json::json!({"ok": false, "error": error}),
    };
    std::fs::write(&args[2], output.to_string()).unwrap();
    if root.exists() {
        sonora_lib::local_update::no_links(&root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
    if result.is_err() {
        std::process::exit(1)
    }
}
