//! 歌词版本索引：同一首歌保存过的多个歌词来源并存、可快捷切换。
//!
//! 活跃歌词仍走原有缓存链（track.id 缓存 / sidecar / 指纹缓存，见 persistence.rs）；
//! 每次保存同时把内容归档进版本库并记录索引。切换 = 把选中版本写回活跃缓存。
//! `active_key` 记录显式选择：`"local"` 表示回到本地文件歌词（内嵌/.lrc/krc），
//! `None` 表示未做过选择、沿用默认优先级。显式选择优先于默认链。

use super::Lyrics;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LyricVersion {
    /// 稳定标识：`download:{provider}:{remote_id}` / `import:{hash前12}` / `edit:lrc`
    pub key: String,
    /// 展示名，如 `LRCLIB` / `本地导入 · 歌名` / `外挂 LRC`
    pub label: String,
    pub saved_at_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct VersionsIndex {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_key: Option<String>,
    #[serde(default)]
    pub versions: Vec<LyricVersion>,
}

fn index_path(dir: &Path, id: &str) -> PathBuf {
    dir.join("lyrics")
        .join(format!("{:x}.versions.json", Sha256::digest(id.as_bytes())))
}

fn version_path(dir: &Path, id: &str, key: &str) -> PathBuf {
    dir.join("lyrics").join("versions").join(format!(
        "{:x}.json",
        Sha256::digest(format!("{id}\u{0}{key}").as_bytes())
    ))
}

pub fn load_index(dir: &Path, id: &str) -> VersionsIndex {
    std::fs::read(index_path(dir, id))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_index(dir: &Path, id: &str, index: &VersionsIndex) -> Result<(), String> {
    let path = index_path(dir, id);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(index).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

fn load_version(dir: &Path, id: &str, key: &str) -> Option<Lyrics> {
    let bytes = std::fs::read(version_path(dir, id, key)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn active_key(dir: &Path, id: &str) -> Option<String> {
    load_index(dir, id).active_key
}

/// 归档一个版本并把它设为活跃选择。同一 key 重复保存只更新条目（覆盖内容）。
pub fn archive_version(
    dir: &Path,
    id: &str,
    key: String,
    label: String,
    lyrics: &Lyrics,
) -> Result<String, String> {
    let mut index = load_index(dir, id);
    let saved_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if let Some(existing) = index.versions.iter_mut().find(|v| v.key == key) {
        existing.label = label;
        existing.saved_at_ms = saved_at_ms;
    } else {
        index.versions.push(LyricVersion {
            key: key.clone(),
            label,
            saved_at_ms,
        });
    }
    index.active_key = Some(key.clone());
    let path = version_path(dir, id, &key);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(lyrics).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    write_index(dir, id, &index)?;
    Ok(key)
}

/// 切换活跃歌词：版本 key → 写回活跃缓存链（缓存/sidecar/指纹）并记录选择；
/// `"local"` → 只记录选择，活跃链在加载时跳过缓存直读本地文件。
/// 返回切换后的歌词（切换保留当前已保存的延迟微调）。
pub fn set_choice(
    dir: &Path,
    track: &crate::models::Track,
    key: &str,
) -> Result<Lyrics, String> {
    let delay = super::load_for_record(dir, track)
        .map(|current| current.user_delay_ms)
        .unwrap_or(0);
    let mut index = load_index(dir, &track.id);
    if key == "local" {
        index.active_key = Some("local".into());
        write_index(dir, &track.id, &index)?;
        let audio = Path::new(&track.path);
        let embedded = crate::library::tags::read_lyrics(audio);
        let mut lyrics = super::load_for_track(audio, embedded.as_deref())
            .ok_or_else(|| "本地没有可用的歌词文件（内嵌或外挂 .lrc）".to_string())?;
        lyrics.user_delay_ms = delay;
        return Ok(lyrics);
    }
    let mut lyrics =
        load_version(dir, &track.id, key).ok_or_else(|| "该歌词版本已不存在".to_string())?;
    lyrics.user_delay_ms = delay;
    super::save_for_record(dir, track, &lyrics)?;
    index.active_key = Some(key.to_string());
    write_index(dir, &track.id, &index)?;
    Ok(lyrics)
}

/// 本地可用的歌词来源（内嵌/外挂/逐字），供切换列表展示。
pub fn detect_local_sources(track: &crate::models::Track) -> Vec<String> {
    let audio = Path::new(&track.path);
    let mut sources = Vec::new();
    if audio.with_extension("krc").exists() || audio.with_extension("yrc").exists() {
        sources.push("本地逐字歌词".into());
    }
    if let Some(text) = crate::library::tags::read_lyrics(audio) {
        if super::parse_lrc(&text).is_synced {
            sources.push("内嵌歌词".into());
        }
    }
    if super::find_external(audio).is_some() {
        sources.push("外挂 .lrc".into());
    }
    sources
}

/// load_for_record 的显式选择分支：版本优先、local 次之；都没有返回 None
/// 由调用方继续走默认链。
pub fn explicit_choice(dir: &Path, track: &crate::models::Track) -> Option<Lyrics> {
    let choice = active_key(dir, &track.id)?;
    let audio = Path::new(&track.path);
    if choice != "local" {
        if let Some(mut lyrics) = load_version(dir, &track.id, &choice) {
            // 版本文件自带保存时的延迟；活跃缓存里的更新（切换后的校准）回填
            if let Some(saved) = super::persistence::load_cached(dir, &track.id) {
                lyrics.user_delay_ms = saved.user_delay_ms;
            }
            return Some(lyrics);
        }
        return None; // 版本文件被清理 → 落回默认链
    }
    let saved_delay = super::persistence::load_cached(dir, &track.id).map(|s| s.user_delay_ms);
    let embedded = crate::library::tags::read_lyrics(audio);
    let mut lyrics = super::load_for_track(audio, embedded.as_deref())?;
    if let Some(delay) = saved_delay {
        lyrics.user_delay_ms = delay;
    }
    Some(lyrics)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Track;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("scratch_lyric_versions_{}_{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn sample() -> Lyrics {
        let mut lyric = super::super::with_translation(
            super::super::parse_lrc("[00:01.00]Original"),
            super::super::parse_lrc("[00:01.00]译文"),
        );
        lyric.source = Some("LRCLIB".into());
        lyric
    }

    #[test]
    fn versions_archive_switch_and_local_fallback() {
        let dir = temp_dir("switch");
        let audio = dir.join("song.wav");
        std::fs::write(&audio, b"audio fixture").unwrap();
        std::fs::write(audio.with_extension("lrc"), "[00:02.00]Local").unwrap();
        let track = Track {
            id: "row".into(),
            path: audio.to_string_lossy().into_owned(),
            ..Default::default()
        };
        // 未做选择：默认链回退到本地外挂 .lrc
        assert_eq!(
            super::super::load_for_record(&dir, &track).unwrap().lines[0].text,
            "Local"
        );
        // 归档下载版本并设为活跃：显式选择胜过本地文件
        archive_version(
            &dir,
            &track.id,
            "download:LRCLIB:1".into(),
            "LRCLIB".into(),
            &sample(),
        )
        .unwrap();
        let loaded = super::super::load_for_record(&dir, &track).unwrap();
        assert_eq!(loaded.source.as_deref(), Some("LRCLIB"));
        // 切回本地：外挂 .lrc 回归，延迟微调保留
        let back = set_choice(&dir, &track, "local").unwrap();
        assert_eq!(back.lines[0].text, "Local");
        // 再次切回下载版本
        let again = set_choice(&dir, &track, "download:LRCLIB:1").unwrap();
        assert_eq!(again.source.as_deref(), Some("LRCLIB"));
        // 版本文件丢失时落回默认链：活跃缓存仍保有该版本内容（set_choice 已写回）
        std::fs::remove_dir_all(dir.join("lyrics").join("versions")).unwrap();
        let fallback = super::super::load_for_record(&dir, &track).unwrap();
        assert_eq!(fallback.source.as_deref(), Some("LRCLIB"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
