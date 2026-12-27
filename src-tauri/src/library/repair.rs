//! Non-destructive batch repair: inventory first, hash candidates once, retain failed rows.
use crate::{
    db::Db,
    error::{AppError, AppResult},
    models::Track,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 便携目录迁移后的音乐文件自动重定位（S234，封面缓存的
/// `relocate_cached_covers` 对应物）。便携目录改名/升级/整体搬迁后，库里的绝对
/// 路径指向旧目录，文件其实还在新目录的 data/（或便携根）下；旧版只能靠重新
/// 导入再重启恢复，表现为"库只剩 8 首"。
///
/// 策略：只处理「路径失效」的曲目；把旧路径按最后一个 `\data\` 截出相对后缀，
/// 在当前 data 目录与其父目录（便携根）里按相对路径（兜底按文件名）找同尺寸
/// 候选，**SHA-256 指纹一致才更新路径**。曲目 ID 不变，收藏/歌单/历史/歌词
/// 全部保留。无指纹的旧记录不做自动重定位（没有可靠身份依据）。
pub fn relocate_portable_music(db: &Db, data_dir: &Path, covers: &Path) -> AppResult<usize> {
    let _guard = super::SCAN_LOCK
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let missing: Vec<Track> = db
        .all_tracks()?
        .into_iter()
        .filter(|t| !Path::new(&t.path).is_file())
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }
    // 候选根：当前 data 目录与其父目录（便携根）。
    let mut roots: Vec<PathBuf> = vec![data_dir.to_path_buf()];
    if let Some(parent) = data_dir.parent() {
        roots.push(parent.to_path_buf());
    }
    // 相对路径（小写、'/' 分隔）→ 文件；文件名（小写）→ 文件。
    let mut by_rel: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut by_name: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for root in &roots {
        index_audio_files(root, root, 0, &mut by_rel, &mut by_name);
    }
    let mut relocated = 0usize;
    for track in missing {
        let Some(fingerprint) = track.fingerprint.clone() else {
            continue; // 无指纹：不自动重定位，留给用户人工定位。
        };
        let suffix = path_suffix_after_data(&track.path);
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(rel) = &suffix {
            candidates.extend(by_rel.get(rel).cloned().unwrap_or_default());
        } else {
            let name = Path::new(&track.path)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            candidates.extend(by_name.get(&name).cloned().unwrap_or_default());
        }
        for candidate in candidates {
            // 同尺寸前置过滤，避免对大文件反复做全文件哈希。
            let Ok(meta) = std::fs::metadata(&candidate) else {
                continue;
            };
            if meta.len() != track.file_size {
                continue;
            }
            if super::fingerprint(&candidate)? != fingerprint {
                continue;
            }
            // 指纹一致 = 同一份文件搬家。走 build_track(existing) 保持曲目 ID
            // 与关联数据，刷新文件元信息（大小/修改时间/标签重读）。
            let mut existing = track.clone();
            existing.file_modified_ms = None;
            let updated = super::build_track(&candidate, covers, Some(&existing))?;
            // 指纹相同的内容若在库里有其他记录（重复导入过），合并避免双份。
            let aliases = db
                .all_tracks()?
                .into_iter()
                .filter(|t| {
                    t.id != updated.id && t.fingerprint.as_deref() == Some(fingerprint.as_str())
                })
                .map(|t| t.id)
                .collect::<Vec<_>>();
            db.merge_tracks(&updated, &aliases)?;
            relocated += 1;
            break;
        }
    }
    Ok(relocated)
}

/// 旧路径按最后一个 `\data\`（大小写不敏感）截出相对后缀，归一成小写 + '/'。
/// 不含 `\data\` 段时返回 None（调用方退回按文件名匹配）。
fn path_suffix_after_data(path: &str) -> Option<String> {
    let lower = path.to_lowercase();
    let position = lower.rfind("\\data\\")?;
    let suffix = &path[position + "\\data\\".len()..];
    Some(suffix.replace('\\', "/").to_lowercase())
}

/// 递归索引音频文件（深度上限 8，跳过 webview/.trash/covers 等缓存目录）。
fn index_audio_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    by_rel: &mut HashMap<String, Vec<PathBuf>>,
    by_name: &mut HashMap<String, Vec<PathBuf>>,
) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase());
            if matches!(name.as_deref(), Some("webview") | Some(".trash") | Some("covers")) {
                continue;
            }
            index_audio_files(root, &path, depth + 1, by_rel, by_name);
        } else if path.is_file() && crate::util::is_audio_file(&path) {
            if let Ok(rel) = path.strip_prefix(root) {
                let key = rel.to_string_lossy().replace('\\', "/").to_lowercase();
                by_rel.entry(key).or_default().push(path.clone());
            }
            if let Some(name) = path.file_name() {
                by_name
                    .entry(name.to_string_lossy().to_lowercase())
                    .or_default()
                    .push(path);
            }
        }
    }
}

#[derive(serde::Serialize, Clone, Debug)]
pub struct RepairRow {
    pub id: String,
    pub title: String,
    pub original_path: String,
    pub new_path: Option<String>,
    pub status: String,
    pub reason: Option<String>,
}
#[derive(serde::Serialize, Clone, Debug, Default)]
pub struct RepairReport {
    pub scanned: usize,
    pub missing: usize,
    pub matched: usize,
    pub failed: usize,
    pub rows: Vec<RepairRow>,
    pub errors: Vec<String>,
    pub report_path: Option<String>,
    /// 用户请求取消后提前结束；已修复与未修复行都保留在 rows 中
    #[serde(default)]
    pub cancelled: bool,
}

pub fn missing(db: &Db) -> AppResult<Vec<RepairRow>> {
    Ok(db
        .all_tracks()?
        .into_iter()
        .filter(|t| !Path::new(&t.path).is_file())
        .map(|t| RepairRow {
            id: t.id,
            title: t.title,
            original_path: t.path,
            new_path: None,
            status: "missing".into(),
            reason: Some("文件不存在或所在磁盘不可访问".into()),
        })
        .collect())
}

fn collect(dir: &Path, report: &mut RepairReport) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                report.errors.push(format!("{}：{e}", dir.display()));
                continue;
            }
        };
        for entry in entries {
            match entry {
                Ok(entry) => match entry.file_type() {
                    Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                    Ok(kind) if kind.is_file() && crate::util::is_audio_file(&entry.path()) => {
                        files.push(entry.path())
                    }
                    Err(e) => report
                        .errors
                        .push(format!("{}：{e}", entry.path().display())),
                    _ => {}
                },
                Err(e) => report.errors.push(format!("{}：{e}", dir.display())),
            }
        }
    }
    files.sort();
    files
}

pub fn repair(
    db: &Db,
    dir: &Path,
    covers: &Path,
    on_progress: &dyn Fn(usize, usize, &str),
    cancel: &std::sync::atomic::AtomicBool,
) -> AppResult<RepairReport> {
    use std::sync::atomic::Ordering;
    let _guard = super::SCAN_LOCK
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let mut report = RepairReport::default();
    let originals: Vec<Track> = db
        .all_tracks()?
        .into_iter()
        .filter(|t| !Path::new(&t.path).is_file())
        .collect();
    report.missing = originals.len();
    let files = collect(dir, &mut report);
    report.scanned = files.len();
    let sizes: std::collections::HashSet<u64> = originals.iter().map(|t| t.file_size).collect();
    let mut hashed: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut legacy = Vec::new();
    for (index, path) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        on_progress(index + 1, files.len(), &path.to_string_lossy());
        if !std::fs::metadata(path).is_ok_and(|m| sizes.contains(&m.len())) {
            continue;
        }
        match super::fingerprint(path) {
            Ok(hash) => {
                hashed.entry(hash).or_default().push(path.clone());
            }
            Err(e) => {
                report.errors.push(format!("{}：{e}", path.display()));
                continue;
            }
        }
        if originals.iter().any(|t| t.fingerprint.is_none()) {
            if let Ok(track) = super::build_track(path, covers, None) {
                legacy.push(track);
            }
        }
    }
    // 取消时哈希清单不完整，继续匹配会把真实存在的文件误判为“未找到”；
    // 跳过匹配阶段，不做任何修复，由 report.cancelled 标记部分扫描。
    if report.cancelled {
        return Ok(report);
    }
    for original in originals {
        let candidates: Vec<PathBuf> = if let Some(hash) = &original.fingerprint {
            hashed.get(hash).cloned().unwrap_or_default()
        } else {
            legacy
                .iter()
                .filter(|t| super::legacy_match(&original, t))
                .map(|t| PathBuf::from(&t.path))
                .collect()
        };
        let result = (|| -> AppResult<Track> {
            if candidates.is_empty() {
                return Err(AppError::NotFound(
                    "未找到内容一致的文件；原收藏和歌单关联已保留".into(),
                ));
            }
            if original.fingerprint.is_none() && candidates.len() > 1 {
                return Err(AppError::Invalid(
                    "旧记录无指纹且存在多个候选，请使用单曲定位选择具体文件".into(),
                ));
            }
            let mut forced = original.clone();
            forced.file_modified_ms = None;
            let mut track = super::build_track(&candidates[0], covers, Some(&forced))?;
            if track.cover_path.is_none() {
                track.cover_path = original.cover_path.clone();
            }
            let aliases = db
                .all_tracks()?
                .into_iter()
                .filter(|t| {
                    t.id != track.id
                        && t.fingerprint.is_some()
                        && t.fingerprint == track.fingerprint
                })
                .map(|t| t.id)
                .collect::<Vec<_>>();
            db.merge_tracks(&track, &aliases)?;
            Ok(track)
        })();
        let mut row = RepairRow {
            id: original.id,
            title: original.title,
            original_path: original.path,
            new_path: None,
            status: "failed".into(),
            reason: None,
        };
        match result {
            Ok(track) => {
                row.new_path = Some(track.path);
                row.status = "repaired".into();
                report.matched += 1;
            }
            Err(e) => {
                row.reason = Some(e.to_string());
                report.failed += 1;
            }
        }
        report.rows.push(row);
    }
    Ok(report)
}

#[cfg(test)]
mod portable_relocation_tests {
    use super::*;
    use crate::models::Track as T;

    fn write_wav(path: &Path, duration_ms: u64) {
        let frames = (duration_ms * 48) as usize;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&48000u32.to_le_bytes());
        bytes.extend_from_slice(&192000u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
        for i in 0..frames {
            let sample = ((i as f64 / 48000.0 * 440.0 * std::f64::consts::TAU).sin()
                * 10000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn relocate_portable_music_finds_moved_file_by_fingerprint() {
        let dir = std::env::temp_dir()
            .join(format!("sonora-tauri-relocate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data_dir = dir.join("data");
        let decrypted = data_dir.join("decrypted");
        std::fs::create_dir_all(&decrypted).unwrap();
        let real = decrypted.join("song.wav");
        write_wav(&real, 800);
        // 同名同尺寸但指纹不同的干扰文件：不能凭路径/尺寸瞎认。
        let decoy = decrypted.join("ghost.wav");
        write_wav(&decoy, 800);
        let mut bytes = std::fs::read(&decoy).unwrap();
        let last = bytes.len() - 2;
        bytes[last] = bytes[last].wrapping_add(1);
        std::fs::write(&decoy, &bytes).unwrap();
        let real_hash = super::super::fingerprint(&real).unwrap();
        let decoy_hash = super::super::fingerprint(&decoy).unwrap();
        assert_ne!(real_hash, decoy_hash);
        let real_size = std::fs::metadata(&real).unwrap().len();
        let db = Db::open(&dir.join("lib.redb")).unwrap();
        db.upsert_track(&T {
            id: "t1".into(),
            path: r"D:\Sonora-0.6.1-old-portable\data\decrypted\song.wav".into(),
            fingerprint: Some(real_hash),
            file_size: real_size,
            ..T::default()
        })
        .unwrap();
        db.upsert_track(&T {
            id: "t2".into(),
            path: r"D:\Sonora-0.6.1-old-portable\data\decrypted\ghost.wav".into(),
            fingerprint: Some("hash-of-vanished-audio".into()),
            file_size: real_size,
            ..T::default()
        })
        .unwrap();
        let moved = relocate_portable_music(&db, &data_dir, &dir.join("covers")).unwrap();
        assert_eq!(moved, 1, "只有指纹一致的 t1 被重定位");
        let t1 = db.track("t1").unwrap().unwrap();
        assert_eq!(t1.path, real.to_string_lossy().replace('/', "\\"));
        let t2 = db.track("t2").unwrap().unwrap();
        assert!(!Path::new(&t2.path).is_file(), "指纹不一致的 t2 保持失效");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn path_suffix_is_case_insensitive_and_normalized() {
        assert_eq!(
            path_suffix_after_data(r"D:\OLD\DATA\Music\A.flac"),
            Some("music/a.flac".into())
        );
        assert_eq!(path_suffix_after_data(r"D:\Music\A.flac"), None);
    }

    #[test]
    fn backfill_fingerprints_only_fills_missing_and_keeps_ids() {
        let dir = std::env::temp_dir()
            .join(format!("sonora-tauri-backfill-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("song.wav");
        write_wav(&file, 300);
        let hash = super::super::fingerprint(&file).unwrap();
        let db = Db::open(&dir.join("lib.redb")).unwrap();
        db.upsert_track(&T {
            id: "keep-me".into(),
            path: file.to_string_lossy().into(),
            file_size: 0,
            ..T::default()
        })
        .unwrap();
        assert_eq!(super::super::backfill_fingerprints(&db).unwrap(), 1);
        let track = db.track("keep-me").unwrap().unwrap();
        assert_eq!(track.fingerprint.as_deref(), Some(hash.as_str()));
        assert!(track.file_size > 0);
        assert_eq!(super::super::backfill_fingerprints(&db).unwrap(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }
}
