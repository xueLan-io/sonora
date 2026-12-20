//! 原生对话框的"上次目录"记忆。
//!
//! rfd 在进程内只有一个默认目录：不设置时所有对话框都落在同一个位置。这里按
//! 用途（purpose）分别记住上次成功使用的目录，存进 settings 表的 `dialog_dirs`
//! 键（JSON 对象，随资料库/资料包一起迁移）。读写都是 best-effort：记不住下次
//! 退回系统默认，绝不因为记忆失败影响选文件的主流程。
//!
//! 目录不存在（U 盘拔了、文件夹改名）时一律静默回落，不弹错。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::db::Db;

const KEY: &str = "dialog_dirs";
/// 记忆条目上限：用途是固定的十几个，留一点余量即可，别让设置无上限膨胀。
const MAX_ENTRIES: usize = 64;
const MAX_PATH_CHARS: usize = 1024;
const MAX_PURPOSE_CHARS: usize = 40;

// 用途常量：命令内部固定值 + 前端可覆盖的共享对话框（pick_folder / pick_files）。
pub const MUSIC_FOLDER: &str = "music-folder";
pub const MUSIC_FILES: &str = "music-files";
pub const REPAIR_FOLDER: &str = "repair-folder";
pub const DECRYPT_FILES: &str = "decrypt-files";
pub const DECRYPT_FOLDER: &str = "decrypt-folder";
pub const DECRYPT_OUTPUT: &str = "decrypt-output";
pub const VIDEO_FILES: &str = "video-files";
pub const VIDEO: &str = "video";
pub const VIDEO_FOLDER: &str = "video-folder";
pub const VIDEO_SUBTITLE: &str = "video-subtitle";
pub const COVER: &str = "cover";
pub const UPDATE_PACKAGE: &str = "update-package";
pub const EQ_PRESETS: &str = "eq-presets";
pub const EXPORT_FILE: &str = "export-file";
pub const FIR_CORRECTION: &str = "fir-correction";
pub const BACKGROUND: &str = "background";
pub const CLIP_EXPORT: &str = "clip-export";
pub const LYRICS_IMPORT: &str = "lyrics-import";
pub const LYRICS_EXPORT: &str = "lyrics-export";
pub const AUDIO_DIAGNOSTICS: &str = "audio-diagnostics";
pub const DATA_PACKAGE: &str = "data-package";
pub const PLUGIN: &str = "plugin";
pub const WALLPAPER: &str = "wallpaper";

/// 只接受白名单里的用途名；前端传错或传了不认识的键时退回调用点的默认用途，
/// 免得一个拼写错误就多出一个永远命中不了的分支。
const PURPOSES: &[&str] = &[
    MUSIC_FOLDER,
    MUSIC_FILES,
    REPAIR_FOLDER,
    DECRYPT_FILES,
    DECRYPT_FOLDER,
    DECRYPT_OUTPUT,
    VIDEO_FILES,
    VIDEO,
    VIDEO_FOLDER,
    VIDEO_SUBTITLE,
    COVER,
    UPDATE_PACKAGE,
    EQ_PRESETS,
    EXPORT_FILE,
    FIR_CORRECTION,
    BACKGROUND,
    CLIP_EXPORT,
    LYRICS_IMPORT,
    LYRICS_EXPORT,
    AUDIO_DIAGNOSTICS,
    DATA_PACKAGE,
    PLUGIN,
    WALLPAPER,
];

pub fn resolve(requested: Option<&str>, fallback: &str) -> String {
    let Some(raw) = requested else {
        return fallback.to_string();
    };
    let value = raw.trim().to_ascii_lowercase();
    let valid = !value.is_empty()
        && value.chars().count() <= MAX_PURPOSE_CHARS
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if valid && PURPOSES.contains(&value.as_str()) {
        value
    } else {
        fallback.to_string()
    }
}

fn read_map(db: &Db) -> BTreeMap<String, String> {
    db.get_setting(KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str::<BTreeMap<String, String>>(&json).ok())
        .unwrap_or_default()
}

fn write_map(db: &Db, map: &BTreeMap<String, String>) {
    let Ok(json) = serde_json::to_string(map) else {
        return;
    };
    // 写回失败最多丢掉一次记忆，不能影响用户正在做的事。
    let _ = db.set_setting(KEY, &json);
}

/// 上次成功使用的目录；目录已不存在（U 盘拔掉、文件夹改名）时返回 None。
pub fn last_dir(db: &Db, purpose: &str) -> Option<PathBuf> {
    let map = read_map(db);
    let raw = map.get(purpose)?;
    let path = PathBuf::from(raw);
    (path.is_absolute() && path.is_dir()).then_some(path)
}

/// 已经定位到上次目录的对话框；没有记忆时就是普通的系统默认。
pub fn dialog(db: &Db, purpose: &str) -> rfd::FileDialog {
    let dialog = rfd::FileDialog::new();
    match last_dir(db, purpose) {
        Some(dir) => dialog.set_directory(dir),
        None => dialog,
    }
}

/// 记住一次成功的选择：选目录记目录本身，选/存文件记它所在的目录。
pub fn remember(db: &Db, purpose: &str, chosen: &Path) {
    let dir = if chosen.is_dir() {
        chosen
    } else {
        match chosen.parent() {
            Some(parent) => parent,
            None => return,
        }
    };
    remember_dir(db, purpose, dir);
}

pub fn remember_dir(db: &Db, purpose: &str, dir: &Path) {
    if !dir.is_absolute() || dir.components().count() < 2 {
        return;
    }
    let text = dir.to_string_lossy();
    if text.chars().count() > MAX_PATH_CHARS {
        return;
    }
    let mut map = read_map(db);
    if !map.contains_key(purpose) && map.len() >= MAX_ENTRIES {
        return;
    }
    if map.get(purpose).map(String::as_str) == Some(text.as_ref()) {
        return; // 没变就不写库
    }
    map.insert(purpose.to_string(), text.into_owned());
    write_map(db, &map);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(tag: &str) -> (Db, PathBuf) {
        let root = std::env::temp_dir().join(format!("sonora-dialog-dirs-{}-{tag}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let db = Db::open(&root.join("library.redb")).unwrap();
        (db, root)
    }

    #[test]
    fn purposes_keep_separate_directories_until_a_path_disappears() {
        let (db, root) = db("separate");
        let music = root.join("music");
        let wallpaper = root.join("wallpaper");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&wallpaper).unwrap();

        remember_dir(&db, MUSIC_FOLDER, &music);
        remember_dir(&db, WALLPAPER, &wallpaper);
        assert_eq!(last_dir(&db, MUSIC_FOLDER), Some(music.clone()));
        assert_eq!(last_dir(&db, WALLPAPER), Some(wallpaper.clone()));

        // 目录消失（U 盘拔掉）后静默回落，而不是报错或记住一个坏路径
        std::fs::remove_dir_all(&wallpaper).unwrap();
        assert_eq!(last_dir(&db, WALLPAPER), None);
        assert_eq!(last_dir(&db, MUSIC_FOLDER), Some(music.clone()));
        // 记忆写进 settings 表的独立键，随资料库一起迁移
        let raw = db.get_setting(KEY).unwrap().unwrap();
        assert!(raw.contains("music-folder") && raw.contains("wallpaper"));

        // 选文件记的是所在目录
        let file = music.join("a.flac");
        std::fs::write(&file, b"x").unwrap();
        remember(&db, MUSIC_FILES, &file);
        assert_eq!(last_dir(&db, MUSIC_FILES), Some(music.clone()));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn resolve_rejects_unknown_values_and_keeps_the_call_site_default() {
        assert_eq!(resolve(None, MUSIC_FOLDER), MUSIC_FOLDER);
        assert_eq!(resolve(Some("wallpaper"), MUSIC_FOLDER), WALLPAPER);
        assert_eq!(resolve(Some("Wallpaper Up"), WALLPAPER), WALLPAPER);
        assert_eq!(resolve(Some("../etc"), MUSIC_FOLDER), MUSIC_FOLDER);
        assert_eq!(resolve(Some(""), MUSIC_FOLDER), MUSIC_FOLDER);
        assert_eq!(resolve(Some("music-files"), MUSIC_FOLDER), "music-files");
    }

    #[test]
    fn broken_settings_json_is_ignored_and_next_remember_recovers() {
        let (db, root) = db("broken");
        db.set_setting(KEY, "{not json").unwrap();
        assert_eq!(last_dir(&db, MUSIC_FOLDER), None);
        remember_dir(&db, MUSIC_FOLDER, &root);
        assert_eq!(last_dir(&db, MUSIC_FOLDER), Some(root.clone()));
        std::fs::remove_dir_all(root).ok();
    }
}
