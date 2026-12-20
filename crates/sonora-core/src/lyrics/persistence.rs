//! Atomic local caches and portable sidecars, independent of format parsers.
use super::{load_for_track, Lyrics};
use serde::Serialize;
use std::path::{Path, PathBuf};

pub fn cache_path(dir: &Path, id: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    dir.join("lyrics")
        .join(format!("{:x}.json", Sha256::digest(id.as_bytes())))
}

pub fn load_cached(dir: &Path, id: &str) -> Option<Lyrics> {
    read_saved(&cache_path(dir, id))
}

pub fn save_cached(dir: &Path, id: &str, lyrics: &Lyrics) -> Result<PathBuf, String> {
    let path = cache_path(dir, id);
    write_saved(&path, lyrics)?;
    Ok(path)
}

fn read_saved(path: &Path) -> Option<Lyrics> {
    let saved: Lyrics = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (!saved.lines.is_empty()).then_some(saved)
}

fn write_saved(path: &Path, lyrics: &Lyrics) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = serde_json::to_vec_pretty(lyrics).map_err(|e| e.to_string())?;
    let temp = path.with_extension(format!(
        "json.{}-{}.tmp",
        std::process::id(),
        NEXT_WRITE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(&text)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(|e| e.to_string())
}

/// A namespaced sidecar never overwrites an existing hand-edited LRC.
pub fn portable_path(audio: &Path) -> PathBuf {
    audio.with_extension("sonora.lyrics.json")
}

fn record_fingerprint(track: &crate::models::Track) -> Option<String> {
    track
        .fingerprint
        .clone()
        .or_else(|| crate::library::fingerprint(Path::new(&track.path)).ok())
}

/// Resolve both old row IDs and stable file identities before local lyric sources.
pub fn load_for_record(dir: &Path, track: &crate::models::Track) -> Option<Lyrics> {
    // 显式歌词选择（版本切换/回退本地）优先于默认链；未选择或版本丢失时继续默认链。
    if let Some(lyrics) = super::versions::explicit_choice(dir, track) {
        return Some(lyrics);
    }
    let audio = Path::new(&track.path);
    // 本地逐字歌词（krc/yrc）是用户明确放置的最强意图：优先于任何下载缓存，
    // 仅回填缓存中保存的延迟微调；本地不可用时回退到缓存链。
    if audio.with_extension("krc").exists() || audio.with_extension("yrc").exists() {
        let saved_delay = load_cached(dir, &track.id)
            .map(|saved| saved.user_delay_ms)
            .or_else(|| {
                record_fingerprint(track)
                    .and_then(|hash| load_cached(dir, &format!("sha256:{hash}")))
                    .map(|saved| saved.user_delay_ms)
            });
        let embedded = crate::library::tags::read_lyrics(audio);
        if let Some(mut lyrics) = load_for_track(audio, embedded.as_deref()) {
            if let Some(delay) = saved_delay {
                lyrics.user_delay_ms = delay;
            }
            return Some(lyrics);
        }
    }
    if let Some(saved) = load_cached(dir, &track.id) {
        return Some(saved);
    }
    // A portable download remains readable when the whole music folder moves to
    // another profile, without needing that profile's old database or row ID.
    let audio = Path::new(&track.path);
    if let Some(saved) = read_saved(&portable_path(audio)) {
        return Some(saved);
    }
    if let Some(hash) = record_fingerprint(track) {
        if let Some(saved) = load_cached(dir, &format!("sha256:{hash}")) {
            return Some(saved);
        }
    }
    let embedded = crate::library::tags::read_lyrics(audio);
    load_for_track(audio, embedded.as_deref())
}

#[derive(Debug, Serialize)]
pub struct SaveResult {
    pub cache_path: String,
    pub portable_path: Option<String>,
    pub warning: Option<String>,
}

pub fn save_for_record(
    dir: &Path,
    track: &crate::models::Track,
    lyrics: &Lyrics,
) -> Result<SaveResult, String> {
    crate::tag_tools::storage::with_path_lock(Path::new(&track.path), || {
        save_for_record_inner(dir, track, lyrics)
    })
}

fn save_for_record_inner(
    dir: &Path,
    track: &crate::models::Track,
    lyrics: &Lyrics,
) -> Result<SaveResult, String> {
    let mut saved = lyrics.clone();
    saved.title.get_or_insert_with(|| track.title.clone());
    saved.artist.get_or_insert_with(|| track.artist.clone());
    saved.album.get_or_insert_with(|| track.album.clone());
    let cache = save_cached(dir, &track.id, &saved)?;
    if let Some(hash) = record_fingerprint(track) {
        let stable_id = format!("sha256:{hash}");
        if stable_id != track.id {
            save_cached(dir, &stable_id, &saved)?;
        }
    }
    let sidecar = portable_path(Path::new(&track.path));
    // A missing/readonly music directory must not turn a successful local save
    // into a lost download. Never recreate a moved audio folder just for lyrics.
    let portable = Path::new(&track.path).is_file() && write_saved(&sidecar, &saved).is_ok();
    Ok(SaveResult {
        cache_path: cache.to_string_lossy().into_owned(),
        portable_path: portable.then(|| sidecar.to_string_lossy().into_owned()),
        warning: (!portable)
            .then(|| "歌词已保存到本机；音乐文件夹不可写，未能保存随音频备份".into()),
    })
}
