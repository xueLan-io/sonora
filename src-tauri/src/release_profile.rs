//! Explicit offline release utility. Opens only the supplied, closed profile.
use crate::{
    db::{release_paths::relocate, Db},
    error::AppResult,
};
use std::path::Path;

pub fn run(profile: &Path, output: &Path, mappings: Option<&Path>) -> AppResult<()> {
    if !profile.join("library.redb").is_file() {
        return Err(crate::error::AppError::Invalid(
            "Release profile database is missing".into(),
        ));
    }
    let db = Db::open(&profile.join("library.redb"))?;
    let mappings: Vec<(String, String)> = mappings
        .map(|p| -> AppResult<_> {
            serde_json::from_slice(&std::fs::read(p)?)
                .map_err(|e| crate::error::AppError::Invalid(e.to_string()))
        })
        .transpose()?
        .unwrap_or_default();
    let changed = if mappings.is_empty() {
        0
    } else {
        db.relocate_release_paths(&mappings)?
    };
    let mut snapshot = db.release_snapshot()?;
    snapshot["available_tracks"] = serde_json::json!(db
        .all_tracks()?
        .iter()
        .filter(|t| Path::new(&t.path).is_file())
        .count());
    let mut files = 0;
    if !mappings.is_empty() {
        migrate_json(profile, &mappings, &mut files)?;
    }
    std::fs::write(output, serde_json::to_vec_pretty(&serde_json::json!({"snapshot":snapshot,"changed_paths":changed,"changed_json_files":files})).map_err(|e| crate::error::AppError::Other(e.to_string()))?)?;
    Ok(())
}
pub(crate) fn migrate_json(dir: &Path, mappings: &[(String, String)], count: &mut usize) -> AppResult<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err(crate::error::AppError::Invalid(
                "Linked profile entries are not supported".into(),
            ));
        }
        if kind.is_dir() {
            if entry.file_name() != "webview" {
                migrate_json(&entry.path(), mappings, count)?;
            }
        } else if entry.path().extension().is_some_and(|e| e == "json") {
            let bytes = std::fs::read(entry.path())?;
            if let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                if relocate(&mut json, mappings) > 0 {
                    let temp = entry.path().with_extension("json.relocation-tmp");
                    std::fs::write(&temp, serde_json::to_vec(&json).unwrap())?;
                    std::fs::rename(temp, entry.path())?;
                    *count += 1;
                }
            }
        }
    }
    Ok(())
}
