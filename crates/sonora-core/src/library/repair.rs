//! Non-destructive batch repair: inventory first, hash candidates once, retain failed rows.
use crate::{
    db::Db,
    error::{AppError, AppResult},
    models::Track,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 便携目录迁移后的音乐文件自动重定位（P0 修复，封面缓存的 relocate_cached_covers
/// 对应物）。便携目录改名/升级/整体搬迁后，库里的绝对路径指向旧目录，文件其实
/// 还在新目录的 data/（或便携根）下——实测 149 首曲库 39 首因此失效、全部可在
/// 新目录按指纹找回。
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

/// #33：指纹没命中时的模糊回退。先比归一化的标题/歌手（去掉 Remastered、FLAC 之类括号），
/// 再看时长与文件大小；返回 0..100 的分数，低于 55 不认领，避免把不同歌错配。
/// 同时把「差在哪里」写进失败行的 reason，用户不用对着「未找到内容一致的文件」猜。
fn fuzzy_match(a: &Track, b: &Track) -> (i32, String) {
    let a_title = super::normalize_tag_text(&a.title);
    let b_title = super::normalize_tag_text(&b.title);
    let a_artist = super::normalize_tag_text(&a.artist);
    let b_artist = super::normalize_tag_text(&b.artist);
    let mut score = 0i32;
    let mut notes = Vec::new();

    if a_title.is_empty() || b_title.is_empty() {
        return (0, "旧记录或候选缺少标题".into());
    }
    if a_title == b_title {
        score += 40;
    } else if a_title.contains(&b_title) || b_title.contains(&a_title) {
        score += 24;
        notes.push(format!("标题近似（{} ↔ {}）", a.title, b.title));
    } else {
        notes.push(format!("标题不一致（{} ↔ {}）", a.title, b.title));
    }

    if !a_artist.is_empty() && !b_artist.is_empty() {
        if a_artist == b_artist {
            score += 20;
        } else if a_artist.contains(&b_artist) || b_artist.contains(&a_artist) {
            score += 12;
            notes.push("歌手名近似（多歌手/标点差异）".into());
        } else {
            notes.push(format!("歌手不一致（{} ↔ {}）", a.artist, b.artist));
        }
    } else {
        score += 10;
    }

    if a.duration_ms > 0 && b.duration_ms > 0 {
        let diff = a.duration_ms.abs_diff(b.duration_ms);
        if diff <= 250 {
            score += 20;
        } else if diff <= 2000 {
            score += 12;
            notes.push(format!("时长差 {:.1}s", diff as f64 / 1000.0));
        } else {
            notes.push(format!("时长差 {:.1}s，超过 2s", diff as f64 / 1000.0));
        }
    }

    let size_diff = a.file_size.abs_diff(b.file_size);
    let ratio = if a.file_size > 0 {
        size_diff as f64 / a.file_size as f64
    } else {
        1.0
    };
    if ratio <= 0.02 {
        score += 15;
    } else if ratio <= 0.2 {
        score += 8;
        notes.push(format!("文件大小差 {:.0}%", ratio * 100.0));
    } else {
        notes.push(format!("文件大小差 {:.0}%（可能重编码）", ratio * 100.0));
    }

    if a.format.eq_ignore_ascii_case(&b.format) {
        score += 5;
    } else {
        notes.push(format!("格式不同（{} ↔ {}）", a.format, b.format));
    }

    let reason = if notes.is_empty() {
        "各项标签一致".into()
    } else {
        notes.join("；")
    };
    (score, reason)
}

/// P0 修复：三层候选选择（指纹命中 → 标签全等 → 模糊回退），返回
/// (可自动合并的候选路径, 失败说明)。
///
/// 带指纹的旧记录指纹没命中时，**永不自动合并**：严格标签全等、模糊高分都
/// 不证明音频内容相同——标题/歌手/时长/大小/格式全等的不同音频已实测存在
/// （440Hz vs 880Hz 对照，全字段一致仅波形不同），会被全等命中后错误合并。
/// 这类记录一律失败并引导「单曲定位」人工确认。
/// 无指纹旧记录保留旧规则：标签全等一等候选 + 模糊明显胜出自动采用。
fn auto_candidates(
    original: &Track,
    hashed: &HashMap<String, Vec<PathBuf>>,
    legacy: &[Track],
) -> (Vec<PathBuf>, String) {
    let mut match_note = String::new();
    let mut candidates: Vec<PathBuf> = original
        .fingerprint
        .as_ref()
        .and_then(|hash| hashed.get(hash))
        .cloned()
        .unwrap_or_default();
    if original.fingerprint.is_some() && candidates.is_empty() {
        match_note = "旧记录有指纹但没有找到内容一致的文件；标签全等或高相似候选一律不自动关联（同标签同规格的不同音频实测存在），请使用「单曲定位」人工确认并核对新旧文件".into();
        return (Vec::new(), match_note);
    }
    if candidates.is_empty() {
        // 无指纹旧记录：旧规则的标签全等匹配（一等候选，优先级高于模糊回退）。
        candidates = legacy
            .iter()
            .filter(|t| super::legacy_match(original, t))
            .map(|t| PathBuf::from(&t.path))
            .collect();
    }
    if candidates.is_empty() {
        // #33：按归一化标签 + 时长 + 大小打分，只认高相似候选。
        let mut scored: Vec<(i32, String, PathBuf)> = legacy
            .iter()
            .map(|t| {
                let (score, note) = fuzzy_match(original, t);
                (score, note, PathBuf::from(&t.path))
            })
            .filter(|(score, _, _)| *score >= 55)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
        if let Some((score, note, _)) = scored.first() {
            match_note = format!("最接近的候选相似度 {score}：{note}");
        } else if let Some((_, note)) = legacy
            .iter()
            .map(|t| fuzzy_match(original, t))
            .max_by_key(|(score, _)| *score)
        {
            match_note = format!("候选中最高相似度不足：{note}");
        }
        // 模糊匹配不自动挑第一条：标题+歌手全等即可越过 55 分阈值，现场版/
        // 录音室版/重制版会互相串。只有「接近满分且明显胜出」才自动采用。
        let chosen = fuzzy_auto_choice(&scored);
        if chosen.is_none() && !scored.is_empty() {
            match_note = format!(
                "{match_note}；存在 {} 个相似候选（最高 {} 分），为避免合并到现场版/重制版，请使用「单曲定位」人工选择",
                scored.len(),
                scored[0].0
            );
        }
        candidates = chosen.into_iter().collect();
    }
    (candidates, match_note)
}

/// P0 修复：模糊回退是否允许自动采用。scored 已按分数降序。
/// 规则：最高分 ≥ 90（接近满分：标题/歌手/时长/大小全中）且明显胜出
/// （领先第二名 ≥ 10 分）才返回该候选；存在并列或低分歧义时返回 None，
/// 由失败行引导用户走「单曲定位」人工选择。
fn fuzzy_auto_choice(scored: &[(i32, String, PathBuf)]) -> Option<PathBuf> {
    const FUZZY_AUTO_MIN: i32 = 90;
    const FUZZY_AUTO_MARGIN: i32 = 10;
    let (top, _, path) = scored.first()?;
    if *top < FUZZY_AUTO_MIN {
        return None;
    }
    if let Some((second, _, _)) = scored.get(1) {
        if top - second < FUZZY_AUTO_MARGIN {
            return None;
        }
    }
    Some(path.clone())
}

/// 只读标签探测：给模糊匹配用，不写封面缓存（原始 build_track 会给每个探测文件
/// 落一份封面缩略图，扫整个曲库会平白灌满缓存）。
fn probe(path: &Path) -> Option<Track> {
    let parsed = super::tags::parse_file(path).ok()?;
    let size = std::fs::metadata(path).ok()?.len();
    Some(Track {
        id: String::new(),
        path: path.to_string_lossy().to_string(),
        fingerprint: None,
        file_modified_ms: None,
        title: parsed.title,
        artist: parsed.artist.clone(),
        album: parsed.album,
        album_artist: if parsed.album_artist.is_empty() {
            parsed.artist
        } else {
            parsed.album_artist
        },
        genre: parsed.genre,
        year: parsed.year,
        track_no: parsed.track_no,
        disc_no: parsed.disc_no,
        duration_ms: parsed.duration_ms,
        sample_rate: parsed.sample_rate,
        channels: parsed.channels.max(1),
        bit_depth: parsed.bit_depth,
        bitrate_kbps: parsed.bitrate_kbps,
        format: crate::util::format_name(path),
        cover_path: None,
        file_size: size,
        date_added: 0,
        supported: true,
        cue_start_ms: 0,
        replay_gain_db: None,
        replay_gain_peak: None,
    })
}

pub fn repair(
    db: &Db,
    dir: &Path,
    covers: &Path,
    on_progress: &dyn Fn(usize, usize, &str),
    cancel: &std::sync::atomic::AtomicBool,
) -> AppResult<RepairReport> {
    repair_selected(db, dir, covers, None, on_progress, cancel)
}

/// 带勾选范围过滤的批量修复（P1 修复：界面勾选只修勾的行，None = 全部失效曲目）。
/// 过滤发生在失效清单阶段，后续扫描/哈希仍按勾选曲目的尺寸预筛，不会全库盲扫。
pub fn repair_selected(
    db: &Db,
    dir: &Path,
    covers: &Path,
    ids: Option<&[String]>,
    on_progress: &dyn Fn(usize, usize, &str),
    cancel: &std::sync::atomic::AtomicBool,
) -> AppResult<RepairReport> {
    use std::sync::atomic::Ordering;
    let _guard = super::SCAN_LOCK
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let mut report = RepairReport::default();
    let mut originals: Vec<Track> = db
        .all_tracks()?
        .into_iter()
        .filter(|t| !Path::new(&t.path).is_file())
        .collect();
    if let Some(ids) = ids {
        let set: std::collections::HashSet<&str> =
            ids.iter().map(String::as_str).collect();
        originals.retain(|t| set.contains(t.id.as_str()));
    }
    report.missing = originals.len();
    let files = collect(dir, &mut report);
    report.scanned = files.len();
    let sizes: std::collections::HashSet<u64> = originals.iter().map(|t| t.file_size).collect();
    let mut hashed: HashMap<String, Vec<PathBuf>> = HashMap::new();
    // 已探测过标签的路径（避免第二轮回炉重复解析）
    let mut probed: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut legacy: Vec<Track> = Vec::new();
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
        // 指纹命中不了时还要拿标签做回退，所以同尺寸文件顺手探一次标签。
        if let Some(track) = probe(path) {
            probed.insert(path.clone());
            legacy.push(track);
        }
    }
    // 取消时哈希清单不完整，继续匹配会把真实存在的文件误判为“未找到”；
    // 跳过匹配阶段，不做任何修复，由 report.cancelled 标记部分扫描。
    if report.cancelled {
        return Ok(report);
    }
    // #5 关键修复：以前只在「文件大小与旧记录完全相同」时才解析标签，于是改过标签 /
    // 重编码过的文件（大小变了）连候选池都进不来，模糊回退永远是空集，只能报
    //「未找到内容一致的文件」。这里在首轮有漏配时补一轮全量标签探测。
    let hash_miss = originals.iter().any(|original| {
        original
            .fingerprint
            .as_ref()
            .map(|hash| hashed.get(hash).map(Vec::is_empty).unwrap_or(true))
            .unwrap_or(true)
    });
    if hash_miss {
        for (index, path) in files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                report.cancelled = true;
                break;
            }
            if probed.contains(path) {
                continue;
            }
            on_progress(index + 1, files.len(), &path.to_string_lossy());
            if let Some(track) = probe(path) {
                probed.insert(path.clone());
                legacy.push(track);
            }
        }
        if report.cancelled {
            return Ok(report);
        }
    }
    for original in originals {
        let (candidates, match_note) = auto_candidates(&original, &hashed, &legacy);
        let result = (|| -> AppResult<Track> {
            if candidates.is_empty() {
                let detail = if match_note.is_empty() {
                    format!("扫描 {} 个音频文件，没有相似候选；原收藏和歌单关联已保留", report.scanned)
                } else {
                    format!("{match_note}；原收藏和歌单关联已保留")
                };
                return Err(AppError::NotFound(detail));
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
mod tests {
    use super::*;

    fn track(title: &str, artist: &str, duration_ms: u64, file_size: u64, format: &str) -> Track {
        Track {
            path: format!(r"D:\music\{title}-{format}-{duration_ms}.flac"),
            title: title.into(),
            artist: artist.into(),
            format: format.into(),
            duration_ms,
            file_size,
            ..Track::default()
        }
    }

    fn scored_of(original: &Track, candidates: &[Track]) -> Vec<(i32, String, PathBuf)> {
        let mut scored: Vec<(i32, String, PathBuf)> = candidates
            .iter()
            .map(|t| {
                let (score, note) = fuzzy_match(original, t);
                (score, note, PathBuf::from(&t.path))
            })
            .filter(|(score, _, _)| *score >= 55)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
        scored
    }

    #[test]
    fn fuzzy_version_variants_enter_pool_but_never_auto_merge() {
        // 现场版/重制版：归一化标题+歌手全等就能过 55 分入池阈值，
        // 但分数远低于自动合并线，绝不能自动挑走。
        let original = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        let live = track("群青", "YOASOBI", 230_000, 38_000_000, "FLAC");
        let (score, _) = fuzzy_match(&original, &live);
        assert!(
            (55..90).contains(&score),
            "版本变体分数 {score} 应落在 55..90（入池但不自动合并）"
        );
        let scored = scored_of(&original, &[live]);
        assert!(
            fuzzy_auto_choice(&scored).is_none(),
            "单一低分候选不得自动合并"
        );
    }

    #[test]
    fn fuzzy_auto_merges_only_clear_high_score_winner() {
        // 重编码文件：标签/时长/大小全中，接近满分，且明显胜过现场版诱饵 → 自动采用。
        let original = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        let reencode = track("群青", "YOASOBI", 190_100, 29_700_000, "FLAC");
        let live = track("群青", "YOASOBI", 230_000, 38_000_000, "FLAC");
        let scored = scored_of(&original, &[live, reencode.clone()]);
        assert_eq!(
            fuzzy_auto_choice(&scored),
            Some(PathBuf::from(&reencode.path)),
            "接近满分且明显胜出的候选应自动采用"
        );
    }

    #[test]
    fn fuzzy_refuses_tied_candidates() {
        // 两份标签/时长/大小全等的文件（同曲双份重编码）：分数并列满分，
        // 自动挑第一条会赌错，必须留给用户人工选择。
        let original = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        let a = track("群青", "YOASOBI", 190_100, 29_700_000, "FLAC");
        let b = track("群青", "YOASOBI", 190_100, 29_700_000, "FLAC");
        let scored = scored_of(&original, &[a, b]);
        assert_eq!(scored.len(), 2);
        assert!(
            fuzzy_auto_choice(&scored).is_none(),
            "并列候选不得自动合并"
        );
    }

    #[test]
    fn fuzzy_refuses_lossy_transcode_with_divergent_size() {
        // FLAC→MP3 转档：标签/时长全中但体积差 70%（80 分 < 90 自动线）。
        // 体积变化可能是转码也可能是换了版本，交给用户人工选择更稳。
        let original = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        let transcode = track("群青", "YOASOBI", 190_000, 9_000_000, "MP3");
        let (score, _) = fuzzy_match(&original, &transcode);
        assert_eq!(score, 80, "标签/时长全中 + 格式相同分缺省 = 80");
        let scored = scored_of(&original, &[transcode]);
        assert!(fuzzy_auto_choice(&scored).is_none());
    }

    #[test]
    fn relocate_portable_music_finds_moved_file_by_fingerprint() {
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
        let dir = std::env::temp_dir().join(format!("sonora-relocate-portable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data_dir = dir.join("data");
        let decrypted = data_dir.join("decrypted");
        std::fs::create_dir_all(&decrypted).unwrap();
        let real = decrypted.join("song.wav");
        write_wav(&real, 800);
        // 同名同尺寸但内容不同的干扰文件（改一个采样字节 → 指纹不同）。
        let decoy = decrypted.join("ghost.wav");
        write_wav(&decoy, 800);
        {
            let mut bytes = std::fs::read(&decoy).unwrap();
            let last = bytes.len() - 2;
            bytes[last] = bytes[last].wrapping_add(1);
            std::fs::write(&decoy, &bytes).unwrap();
        }
        let real_hash = crate::library::fingerprint(&real).unwrap();
        let decoy_hash = crate::library::fingerprint(&decoy).unwrap();
        assert_ne!(real_hash, decoy_hash);
        let real_size = std::fs::metadata(&real).unwrap().len();
        let db = Db::open(&dir.join("lib.redb")).unwrap();
        // t1：旧便携目录的失效路径，指纹指向真实文件 → 应重定位。
        db.upsert_track(&T {
            id: "t1".into(),
            path: r"D:\Sonora-0.6.1-old-portable\data\decrypted\song.wav".into(),
            fingerprint: Some(real_hash),
            file_size: real_size,
            ..T::default()
        })
        .unwrap();
        // t2：路径、尺寸都能对上但指纹不指向任何真实文件 → 不得自动重定位。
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
        assert_eq!(
            t1.path,
            real.to_string_lossy().replace('/', "\\"),
            "t1 路径应指向当前目录（平台分隔符按实际）"
        );
        let t2 = db.track("t2").unwrap().unwrap();
        assert!(
            !Path::new(&t2.path).is_file(),
            "指纹不一致的 t2 保持失效，留给人工定位"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fingerprint_conflict_never_auto_merges_on_tags_alone() {
        // 440Hz vs 880Hz 实测场景：全字段一致（标题/歌手/时长/大小/格式）的不同
        // 音频。旧记录有指纹但指纹没命中 → 标签全等、模糊满分都不允许自动合并。
        let mut original = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        original.fingerprint = Some("hash-of-original-audio".into());
        let impostor = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        let hashed: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let legacy = vec![impostor];
        let (candidates, note) = auto_candidates(&original, &hashed, &legacy);
        assert!(
            candidates.is_empty(),
            "指纹冲突时标签全等候选不得自动合并"
        );
        assert!(note.contains("单曲定位"), "失败说明应引导人工确认：{note}");
    }

    #[test]
    fn fingerprint_hit_still_auto_merges() {
        // 指纹命中 = 内容一致，正常自动修复路径不受影响。
        let mut original = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        original.fingerprint = Some("same-hash".into());
        let mut moved = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        moved.path = r"D:\elsewhere\群青.flac".into();
        let mut hashed: HashMap<String, Vec<PathBuf>> = HashMap::new();
        hashed.insert(
            "same-hash".into(),
            vec![PathBuf::from(&moved.path)],
        );
        let (candidates, _) = auto_candidates(&original, &hashed, &[]);
        assert_eq!(candidates, vec![PathBuf::from(&moved.path)]);
    }

    #[test]
    fn no_fingerprint_record_keeps_legacy_auto_match() {
        // 无指纹旧记录：标签全等候选仍允许自动合并（旧规则，无指纹冲突可言）。
        let original = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        let mut candidate = track("群青", "YOASOBI", 190_000, 30_000_000, "FLAC");
        candidate.album = "THE BOOK".into();
        candidate.sample_rate = 48000;
        candidate.channels = 2;
        let mut original = original.clone();
        original.album = "THE BOOK".into();
        original.sample_rate = 48000;
        original.channels = 2;
        let hashed: HashMap<String, Vec<PathBuf>> = HashMap::new();
        let (candidates, _) = auto_candidates(&original, &hashed, &[candidate]);
        assert_eq!(candidates.len(), 1, "无指纹记录标签全等可自动合并");
    }
}
