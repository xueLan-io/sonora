//! Non-destructive batch repair: inventory first, hash candidates once, retain failed rows.
use crate::{
    db::Db,
    error::{AppError, AppResult},
    models::Track,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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
