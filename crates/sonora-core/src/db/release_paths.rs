//! Offline, idempotent relocation of a copied portable profile. Stable IDs stay intact.
use super::*;
use crate::error::AppError;
use serde_json::Value;

fn normalized_path(text: &str) -> String {
    let value = text.replace('/', "\\");
    if value
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        format!(r"\\{}", &value[8..])
    } else {
        value.strip_prefix(r"\\?\").unwrap_or(&value).to_owned()
    }
}

pub fn relocate(value: &mut Value, mappings: &[(String, String)]) -> usize {
    match value {
        Value::String(text) => {
            let extended = text.replace('/', "\\").starts_with(r"\\?\");
            let normalized = normalized_path(text);
            for (from, to) in mappings {
                let from = normalized_path(from);
                let from = from.trim_end_matches('\\');
                if normalized.len() >= from.len()
                    && normalized
                        .get(..from.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(from))
                    && (normalized.len() == from.len()
                        || normalized.as_bytes()[from.len()] == b'\\')
                {
                    let target = format!(
                        "{}{}",
                        normalized_path(to).trim_end_matches('\\'),
                        &normalized[from.len()..]
                    );
                    let target = if extended {
                        if let Some(unc) = target.strip_prefix(r"\\") {
                            format!(r"\\?\UNC\{unc}")
                        } else {
                            format!(r"\\?\{target}")
                        }
                    } else {
                        target
                    };
                    if *text != target {
                        *text = target;
                        return 1;
                    }
                    break;
                }
            }
            0
        }
        Value::Array(values) => values.iter_mut().map(|v| relocate(v, mappings)).sum(),
        Value::Object(values) => values.values_mut().map(|v| relocate(v, mappings)).sum(),
        _ => 0,
    }
}

impl Db {
    pub fn relocate_release_paths(&self, mappings: &[(String, String)]) -> AppResult<usize> {
        let err = |e: String| AppError::Db(e);
        let tx = self.db.begin_write().map_err(|e| err(e.to_string()))?;
        let mut count = 0;
        for definition in [TRACKS, PLAYLISTS, STATS, SETTINGS] {
            let mut table = tx.open_table(definition).map_err(|e| err(e.to_string()))?;
            let mut updates = Vec::new();
            for entry in table.iter().map_err(|e| err(e.to_string()))? {
                let (key, bytes) = entry.map_err(|e| err(e.to_string()))?;
                let mut value: Value = serde_json::from_slice(bytes.value()).unwrap_or_else(|_| {
                    Value::String(String::from_utf8_lossy(bytes.value()).into())
                });
                let changes = relocate(&mut value, mappings);
                if changes > 0 {
                    let raw = if serde_json::from_slice::<Value>(bytes.value()).is_ok() {
                        serde_json::to_vec(&value).map_err(|e| err(e.to_string()))?
                    } else {
                        value.as_str().unwrap().as_bytes().to_vec()
                    };
                    updates.push((key.value().to_owned(), raw));
                    count += changes;
                }
            }
            for (key, bytes) in updates {
                table
                    .insert(key.as_str(), bytes.as_slice())
                    .map_err(|e| err(e.to_string()))?;
            }
        }
        tx.commit().map_err(|e| err(e.to_string()))?;
        // Retrying after either transaction is safe: only old prefixes match.
        count += self.statistics.relocate_release_paths(mappings)?;
        Ok(count)
    }

    pub fn release_snapshot(&self) -> AppResult<Value> {
        let err = |e: String| AppError::Db(e);
        let tx = self.db.begin_read().map_err(|e| err(e.to_string()))?;
        let mut result = serde_json::Map::new();
        for (name, definition) in [
            ("tracks", TRACKS),
            ("playlists", PLAYLISTS),
            ("legacy_stats", STATS),
            ("settings", SETTINGS),
        ] {
            let table = tx.open_table(definition).map_err(|e| err(e.to_string()))?;
            let mut values = serde_json::Map::new();
            for entry in table.iter().map_err(|e| err(e.to_string()))? {
                let (key, bytes) = entry.map_err(|e| err(e.to_string()))?;
                let value = serde_json::from_slice(bytes.value()).unwrap_or_else(|_| {
                    Value::String(String::from_utf8_lossy(bytes.value()).into())
                });
                values.insert(key.value().into(), value);
            }
            result.insert(name.into(), Value::Object(values));
        }
        result.insert(
            "statistics".into(),
            serde_json::to_value(self.all_stats()?).map_err(|e| err(e.to_string()))?,
        );
        result.insert(
            "videos".into(),
            serde_json::to_value(self.statistics.videos()?).map_err(|e| err(e.to_string()))?,
        );
        Ok(Value::Object(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extended_windows_drive_and_unc_paths_relocate_before_old_release_removal() {
        let mappings = vec![
            (r"D:\音乐\old".into(), r"D:\音乐\new".into()),
            (r"\\server\old".into(), r"\\server\new".into()),
        ];
        let mut paths = serde_json::json!([
            r"\\?\D:\音乐\old\data\曲.flac",
            r"\\?\UNC\server\old\曲.flac",
            r"\\?\D:\音乐\older\keep.flac"
        ]);
        assert_eq!(relocate(&mut paths, &mappings), 2);
        assert_eq!(paths[0], r"\\?\D:\音乐\new\data\曲.flac");
        assert_eq!(paths[1], r"\\?\UNC\server\new\曲.flac");
        assert_eq!(paths[2], r"\\?\D:\音乐\older\keep.flac");
        assert_eq!(relocate(&mut paths, &mappings), 0);
    }
    #[test]
    fn release_prefixes_respect_boundaries_unicode_and_stable_ids() {
        let mappings = vec![(r"D:\音乐\old".into(), r"D:\音乐\new".into())];
        let mut v = serde_json::json!({"id":"stable", "path":"d:/音乐/old/data/decrypted/曲.flac", "external":r"D:\音乐\older\a.flac", "nested":[r"D:\音乐\old\data\lyrics"]});
        assert_eq!(relocate(&mut v, &mappings), 2);
        assert_eq!(v["path"], r"D:\音乐\new\data\decrypted\曲.flac");
        assert_eq!(v["external"], r"D:\音乐\older\a.flac");
        assert_eq!(v["id"], "stable");
        assert_eq!(relocate(&mut v, &mappings), 0);
    }
    #[test]
    fn copied_profile_keeps_stats_playlists_and_session_on_relocation() {
        let root = std::env::temp_dir().join(format!("sonora-relocate-{}", crate::util::new_id()));
        let db = Db::open(&root.join("library.redb")).unwrap();
        let track = Track {
            id: "stable".into(),
            path: r"D:\old\data\decrypted\a.flac".into(),
            cover_path: Some(r"D:\old\data\covers\a.png".into()),
            ..Default::default()
        };
        db.upsert_track(&track).unwrap();
        db.update_stats("stable", |s| {
            s.favorite = true;
            s.play_count = 7;
        })
        .unwrap();
        db.upsert_playlist(&Playlist {
            id: "list".into(),
            track_ids: vec!["stable".into()],
            ..Default::default()
        })
        .unwrap();
        db.set_setting("app_settings", r#"{"background_image":"D:\\old\\data\\backgrounds\\x.png","music_folders":["D:\\old\\data\\decrypted"]}"#).unwrap();
        db.set_setting(
            "playback_session",
            r#"{"queue":["stable"],"position_ms":1234}"#,
        )
        .unwrap();
        let mappings = vec![(r"D:\old".into(), r"D:\new".into())];
        let mut expected = db.release_snapshot().unwrap();
        assert_eq!(relocate(&mut expected, &mappings), 4);
        assert_eq!(db.relocate_release_paths(&mappings).unwrap(), 4);
        assert_eq!(db.release_snapshot().unwrap(), expected);
        assert_eq!(db.relocate_release_paths(&mappings).unwrap(), 0);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }
}
