//! 库整理：同曲分组 → 音质胜者 → 合并记录 → 回收站清理冗余文件与已解密的加密源。
//! 删除一律进回收站（可恢复）；先 dry-run 出报告，execute 才动手。
//! 同曲分组除元数据（标题/歌手/专辑）外还用声纹指纹（Chromaprint）：
//! - 元数据相同但声纹明确不同（如同名 Live / 录音室）不并组；
//! - 标签不同但时长接近且声纹一致（同一录音换了标签/专辑名）并组，报告标注「声纹指纹一致」。

use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::models::Track;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(serde::Serialize, Clone, Debug)]
pub struct TidyRow {
    /// merge = 字节相同重复 | quality = 同曲不同音质 | source = 已解密的加密源 | dangling = 失效记录
    pub kind: String,
    pub title: String,
    /// 胜者/保留对象：合并后记录指向的文件，或保留的加密源对应产物
    pub winner_path: String,
    /// 败者/待清理对象路径
    pub loser_path: String,
    pub winner_quality: String,
    pub loser_quality: String,
    /// pending（仅报告）| merged | recycled | failed | skipped | reported
    pub status: String,
    pub reason: Option<String>,
}

#[derive(serde::Serialize, Clone, Debug, Default)]
pub struct TidyReport {
    /// 范围内音频文件数
    pub scanned: usize,
    /// 多文件同曲组数
    pub groups: usize,
    pub merged_records: usize,
    pub recycled_files: usize,
    pub recycled_sources: usize,
    pub failed: usize,
    pub rows: Vec<TidyRow>,
    pub errors: Vec<String>,
    pub report_path: Option<String>,
    #[serde(default)]
    pub cancelled: bool,
    /// 本次整理新计算的声纹指纹条数（已有的直接用缓存，不重复解码）
    #[serde(default)]
    pub fingerprints_computed: usize,
}

/// 参与分组的候选：一条库记录（文件可在范围外）或一个范围内未入库文件。
struct Member {
    track: Track,
    is_record: bool,
}

/// 路径是否位于任一整理目录内（决定败者文件是否可回收）。
fn in_scope(path: &Path, dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|d| super::path_starts_with(path, d))
}

/// 并查集查找（路径压缩）。
fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// 并查集合并；以较小下标为根，保证同组代表稳定。
fn uf_union(parent: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (uf_find(parent, a), uf_find(parent, b));
    if ra == rb {
        return;
    }
    if ra < rb {
        parent[rb] = ra;
    } else {
        parent[ra] = rb;
    }
}

/// 读取解密清单并验证产物：返回已验证的输出文件路径。
/// 清单位置：源文件旁 `.sonora-decrypt\<sha>.json`、`data\decrypted` 的平铺与旧版哈希目录三种布局。
/// 产物验证：清单指向的文件哈希一致，或整理范围内存在任何同哈希副本
/// （清单指向的副本可能已被整理收拢，字节相同的胜者同样是解密成功的证据）。
fn verified_output(
    source: &Path,
    data_dir: &Path,
    hash_index: &HashMap<String, Vec<PathBuf>>,
) -> Option<PathBuf> {
    let sha = super::fingerprint(source).ok()?;
    let parent = source.parent()?.to_path_buf();
    let decrypted = data_dir.join("decrypted");
    let candidates = [
        (
            parent.join(".sonora-decrypt").join(format!("{sha}.json")),
            parent.clone(),
        ),
        (
            decrypted.join(".sonora-decrypt").join(format!("{sha}.json")),
            decrypted.clone(),
        ),
        (
            decrypted.join(&sha).join("sonora-decrypt.json"),
            decrypted.join(&sha),
        ),
    ];
    for (manifest, output_root) in candidates {
        let Ok(bytes) = std::fs::read(&manifest) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let Some(name) = value.get("filename").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(audio_sha) = value.get("audio_sha256").and_then(|v| v.as_str()) else {
            continue;
        };
        // 清单里的文件名必须不含目录成分，防止拼接越界
        if Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).as_deref() != Some(name) {
            continue;
        }
        let output = output_root.join(name);
        if output.is_file() {
            if let Ok(hash) = super::fingerprint(&output) {
                if hash == audio_sha {
                    return Some(output);
                }
            }
        }
        // 清单指向的副本不在了：范围内任何同字节副本都算解密成功
        if let Some(twin) = hash_index.get(audio_sha).and_then(|v| v.first()) {
            return Some(twin.clone());
        }
    }
    None
}

/// 音质的人读描述（报告用）。
fn quality_label(t: &Track) -> String {
    let bitrate = t
        .bitrate_kbps
        .map(|b| format!("{b}kbps"))
        .unwrap_or_else(|| "码率未知".into());
    format!(
        "{}｜{}Hz｜{}｜{:.1}MB",
        t.format,
        t.sample_rate,
        bitrate,
        t.file_size as f64 / 1_048_576.0
    )
}

/// 库整理主流程。`execute=false` 仅生成报告；`execute=true` 合并记录并把败者文件移入回收站。
pub fn tidy(
    db: &Db,
    dirs: &[PathBuf],
    data_dir: &Path,
    covers: &Path,
    execute: bool,
    on_progress: &dyn Fn(usize, usize, &str),
    cancel: &AtomicBool,
) -> AppResult<TidyReport> {
    let _guard = super::SCAN_LOCK
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let mut report = TidyReport::default();

    // 1) 收集范围内音频（去重）+ 全部库记录（范围外记录参与同曲竞选，但其文件永不回收）
    let mut files: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        for f in crate::util::collect_audio_files(dir, 12) {
            if seen.insert(crate::util::path_id(&f)) {
                files.push(f);
            }
        }
    }
    files.sort();
    report.scanned = files.len();

    on_progress(0, files.len(), "正在读取库记录…");
    let records = db.all_tracks()?;
    let mut members: Vec<Member> = Vec::new();
    let mut record_paths: HashSet<String> = HashSet::new();
    for t in records {
        record_paths.insert(crate::util::path_id(Path::new(&t.path)));
        members.push(Member {
            track: t,
            is_record: true,
        });
    }
    for (i, f) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        if record_paths.contains(&crate::util::path_id(f)) {
            continue;
        }
        on_progress(i + 1, files.len(), &f.to_string_lossy());
        match super::build_track(f, covers, None) {
            Ok(t) => members.push(Member {
                track: t,
                is_record: false,
            }),
            Err(e) => report.errors.push(format!("{}: {e}", f.to_string_lossy())),
        }
    }
    if report.cancelled {
        return Ok(report);
    }

    // 2) 声纹指纹：范围内缺失则现场计算；范围外记录只用已有缓存，不重复解码。
    //    指纹与 members 下标一一对应；缺失/过短的成员只走元数据分组。
    let cached_fp = db.all_audio_fingerprints()?;
    let mut fps: Vec<Option<Vec<u32>>> = vec![None; members.len()];
    let mut pending_fp: Vec<(String, String)> = Vec::new();
    for (i, m) in members.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let track = &m.track;
        let path = Path::new(&track.path);
        // CUE 虚拟分轨与缺失文件不参与声纹（分轨需按采样定位，暂不支持）
        if track.id.starts_with("cue-") || track.cue_start_ms > 0 || !path.is_file() {
            continue;
        }
        if let Some(text) = cached_fp.get(&track.id) {
            if let Some(fp) = super::acoustic::decode(text) {
                fps[i] = Some(fp);
                continue;
            }
        }
        // 范围外的库记录照旧不回收文件，也不为它额外解码
        if m.is_record && !in_scope(path, dirs) {
            continue;
        }
        on_progress(i + 1, members.len(), &format!("声纹：{}", track.title));
        let Ok(raw) = super::acoustic::fingerprint_file(path) else {
            continue;
        };
        if raw.len() < super::acoustic::MIN_FP_ITEMS {
            continue;
        }
        if m.is_record {
            // 声纹缓存表（audio_fp）是可重建的派生数据，dry-run 也落盘，执行阶段无需重复解码
            pending_fp.push((track.id.clone(), super::acoustic::encode(&raw)));
        }
        report.fingerprints_computed += 1;
        fps[i] = Some(raw);
    }
    if !pending_fp.is_empty() {
        db.set_audio_fingerprints(&pending_fp)?;
    }
    if report.cancelled {
        return Ok(report);
    }

    // 3) 已解密的加密源文件：在任何文件回收之前先验证——清单指向的产物或其同字节副本
    //    存在即视为解密成功；组处理随后可能收拢冗余副本，不能影响这里的证据。
    let mut hash_index: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for m in &members {
        if let (Some(fp), true) = (&m.track.fingerprint, Path::new(&m.track.path).is_file()) {
            hash_index
                .entry(fp.clone())
                .or_default()
                .push(PathBuf::from(&m.track.path));
        }
    }
    let mut sources: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let mut found = Vec::new();
        collect_encrypted(dir, 12, &mut found);
        sources.extend(found);
    }
    let source_total = sources.len();
    for (i, src) in sources.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        on_progress(i + 1, source_total, &src.to_string_lossy());
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut row = TidyRow {
            kind: "source".into(),
            title: name.clone(),
            winner_path: String::new(),
            loser_path: src.to_string_lossy().into_owned(),
            winner_quality: "解密产物已验证".into(),
            loser_quality: "加密源文件".into(),
            status: "skipped".into(),
            reason: None,
        };
        match verified_output(src, data_dir, &hash_index) {
            Some(output) => {
                row.winner_path = output.to_string_lossy().into_owned();
                if execute {
                    match crate::util::recycle(src) {
                        Ok(()) => {
                            row.status = "recycled".into();
                            report.recycled_sources += 1;
                        }
                        Err(e) => {
                            row.status = "failed".into();
                            row.reason = Some(e.to_string());
                            report.failed += 1;
                        }
                    }
                } else {
                    row.status = "pending".into();
                }
            }
            None => {
                row.reason = Some("未找到已验证的解密产物（清单缺失或哈希不符）".into());
            }
        }
        report.rows.push(row);
    }

    // 4) 同曲分组（并查集）：
    //    a) 元数据同曲（标题/歌手/专辑归一化相同）：有声纹的成员先做声纹校验，
    //       明确为不同录音（同名 Live / 录音室）则拆开；一致或无法判断则合并。
    //    b) 跨标签识别：时长接近且声纹一致的成员并组——同一录音换了标签/专辑名也能认出。
    let mut parent: Vec<usize> = (0..members.len()).collect();
    let mut meta_groups: HashMap<(String, String, String), Vec<usize>> = HashMap::new();
    for (i, m) in members.iter().enumerate() {
        if let Some(key) = super::song_key(&m.track) {
            meta_groups.entry(key).or_default().push(i);
        }
    }
    for (_, indices) in meta_groups {
        if indices.len() < 2 {
            continue;
        }
        let with_fp: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| fps[i].is_some())
            .collect();
        if with_fp.len() < 2 {
            // 不足两个有声纹的成员：无从校验，保留原有元数据分组
            for pair in indices.windows(2) {
                uf_union(&mut parent, pair[0], pair[1]);
            }
            continue;
        }
        for a in 0..with_fp.len() {
            for b in (a + 1)..with_fp.len() {
                let (i, j) = (with_fp[a], with_fp[b]);
                let (fa, fb) = (
                    fps[i].as_deref().unwrap_or(&[]),
                    fps[j].as_deref().unwrap_or(&[]),
                );
                if !super::acoustic::clearly_different(fa, fb) {
                    uf_union(&mut parent, i, j);
                }
            }
        }
        // 仅当声纹确认仍为同一簇时把无指纹成员并回；已确认拆成多簇时无指纹成员单独成组，
        // 避免把无法校验的文件误并进其中一版而被当作冗余清理。
        let roots: HashSet<usize> = with_fp
            .iter()
            .map(|&i| uf_find(&mut parent, i))
            .collect();
        if roots.len() == 1 {
            let first = with_fp[0];
            for &i in &indices {
                if fps[i].is_none() {
                    uf_union(&mut parent, first, i);
                }
            }
        }
    }

    // b) 跨标签声纹查重：按时长排序，只比对时长接近的成员（同一录音不同编码时长差通常在秒级内）
    let mut by_dur: Vec<usize> = (0..members.len())
        .filter(|&i| fps[i].is_some() && members[i].track.duration_ms > 0)
        .collect();
    by_dur.sort_by(|&a, &b| {
        members[a]
            .track
            .duration_ms
            .cmp(&members[b].track.duration_ms)
            .then_with(|| members[a].track.path.cmp(&members[b].track.path))
    });
    let duration_total = by_dur.len();
    for pos in 0..duration_total {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let i = by_dur[pos];
        let di = members[i].track.duration_ms;
        let mut q = pos + 1;
        while q < duration_total {
            let j = by_dur[q];
            let dj = members[j].track.duration_ms;
            // 容差：时长的 5%，限制在 1.5~6 秒（时长递增，超出后后续更远成员也无需再看）
            let tol = (dj / 20).clamp(1_500, 6_000);
            if dj.saturating_sub(di) > tol {
                break;
            }
            if uf_find(&mut parent, i) != uf_find(&mut parent, j) {
                on_progress(pos + 1, duration_total, "正在做声纹查重…");
                if let (Some(a), Some(b)) = (fps[i].as_deref(), fps[j].as_deref()) {
                    if super::acoustic::is_same_recording(a, b) {
                        uf_union(&mut parent, i, j);
                    }
                }
            }
            q += 1;
        }
    }
    if report.cancelled {
        return Ok(report);
    }

    let mut clustered: HashMap<usize, Vec<usize>> = HashMap::new();
    for i in 0..members.len() {
        let root = uf_find(&mut parent, i);
        clustered.entry(root).or_default().push(i);
    }
    let mut group_list: Vec<(String, Vec<usize>)> = clustered
        .into_values()
        .filter(|indices| indices.len() >= 2)
        .map(|mut indices| {
            indices.sort_unstable();
            let anchor = &members[indices[0]].track;
            let key = format!(
                "{}\u{1}{}\u{1}{}\u{1}{}",
                super::normalize_tag_text(&anchor.title),
                super::normalize_tag_text(&anchor.artist),
                super::normalize_tag_text(&anchor.album),
                anchor.path
            );
            (key, indices)
        })
        .collect();
    group_list.sort_by(|a, b| a.0.cmp(&b.0));

    // 5) 逐组处理：≥2 个成员且胜者文件在磁盘上才动手
    let mut handled_records: HashSet<String> = HashSet::new();
    for (group_index, (_, indices)) in group_list.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        if indices.len() < 2 {
            continue;
        }
        on_progress(group_index + 1, group_list.len(), "正在对比同曲版本…");
        report.groups += 1;
        let member_tracks: Vec<Track> = indices.iter().map(|&i| members[i].track.clone()).collect();
        let winner = super::pick_winner(&member_tracks, Some(data_dir));
        if !Path::new(&winner.path).is_file() {
            report.errors.push(format!(
                "「{}」组内没有文件在磁盘上，跳过",
                winner.title
            ));
            continue;
        }
        handled_records.extend(indices.iter().map(|&i| members[i].track.id.clone()));
        let winner_index = indices
            .iter()
            .copied()
            .find(|&i| members[i].track.path == winner.path);
        let winner_path_id = crate::util::path_id(Path::new(&winner.path));
        let winner_record = indices.iter().copied().find(|&i| {
            members[i].is_record
                && crate::util::path_id(Path::new(&members[i].track.path)) == winner_path_id
        });
        let title = winner.title.clone();
        let mut alias_ids: Vec<String> = Vec::new();
        for &i in indices.iter() {
            if crate::util::path_id(Path::new(&members[i].track.path)) == winner_path_id {
                continue;
            }
            let loser = &members[i].track;
            let same_bytes = winner.fingerprint.is_some()
                && loser.fingerprint.is_some()
                && winner.fingerprint == loser.fingerprint;
            let path = PathBuf::from(&loser.path);
            let scoped = !members[i].is_record || in_scope(&path, dirs);
            let meta_same = match (super::song_key(&winner), super::song_key(loser)) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            };
            let acoustic_same = winner_index.is_some_and(|w| {
                matches!(
                    (fps[w].as_deref(), fps[i].as_deref()),
                    (Some(a), Some(b)) if super::acoustic::is_same_recording(a, b)
                )
            });
            let reason = if !same_bytes && !meta_same && acoustic_same {
                Some("声纹指纹一致：标签（标题/歌手/专辑）不同，但为同一录音".to_string())
            } else {
                None
            };
            let mut row = TidyRow {
                kind: if same_bytes { "merge" } else { "quality" }.into(),
                title: title.clone(),
                winner_path: winner.path.clone(),
                loser_path: loser.path.clone(),
                winner_quality: quality_label(&winner),
                loser_quality: quality_label(loser),
                status: "pending".into(),
                reason,
            };
            if !execute {
                report.rows.push(row);
                continue;
            }
            let outcome = (|| -> AppResult<()> {
                if members[i].is_record {
                    alias_ids.push(loser.id.clone());
                }
                if scoped {
                    crate::util::recycle(&path)?;
                }
                Ok(())
            })();
            match outcome {
                Ok(()) => {
                    row.status = if members[i].is_record || scoped {
                        "recycled".into()
                    } else {
                        "merged".into()
                    };
                    if scoped {
                        report.recycled_files += 1;
                    }
                }
                Err(e) => {
                    row.status = "failed".into();
                    row.reason = Some(e.to_string());
                    report.failed += 1;
                }
            }
            report.rows.push(row);
        }
        if !execute {
            continue;
        }
        // 胜者记录就位：已有记录直接用；未入库文件胜出则先建记录
        let winner_track = match winner_record {
            Some(i) => members[i].track.clone(),
            None => {
                let t = super::build_track(Path::new(&winner.path), covers, None)?;
                db.upsert_track(&t)?;
                // 新入库的胜者文件补存声纹指纹（按新记录 id）
                if let Some(fp) = winner_index.and_then(|w| fps[w].as_ref()) {
                    db.set_audio_fingerprint(&t.id, Some(&super::acoustic::encode(fp)))?;
                }
                t
            }
        };
        if !alias_ids.is_empty() {
            db.merge_tracks(&winner_track, &alias_ids)?;
            report.merged_records += alias_ids.len();
        }
    }

    // 5) 悬空记录：文件不存在且未参与任何多文件组（仅报告，不删除）
    for m in &members {
        if m.is_record
            && !handled_records.contains(&m.track.id)
            && !Path::new(&m.track.path).is_file()
        {
            report.rows.push(TidyRow {
                kind: "dangling".into(),
                title: m.track.title.clone(),
                winner_path: String::new(),
                loser_path: m.track.path.clone(),
                winner_quality: String::new(),
                loser_quality: String::new(),
                status: "reported".into(),
                reason: Some("文件不存在；可用批量修复或单曲定位重新关联".into()),
            });
        }
    }

    Ok(report)
}

/// 收集目录下的加密音乐文件（含 .kgm.flac / .vpr.flac 双后缀）。
fn collect_encrypted(dir: &Path, max_depth: u32, out: &mut Vec<PathBuf>) {
    let mut stack = vec![(dir.to_path_buf(), 0u32)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_dir() && depth < max_depth {
                stack.push((p, depth + 1));
            } else if ft.is_file() && crate::decrypt::platform(&p).is_some() {
                out.push(p);
            }
        }
    }
    out.sort();
}

/// 报告写入 data\tidy-reports\<id>.json，返回报告路径。
pub fn save_report(data_dir: &Path, report: &TidyReport) -> AppResult<PathBuf> {
    let reports = data_dir.join("tidy-reports");
    let path = reports.join(format!("{}.json", crate::util::new_id()));
    std::fs::create_dir_all(&reports)?;
    {
        use std::io::Write;
        let mut file = std::fs::File::create_new(&path)?;
        file.write_all(
            &serde_json::to_vec_pretty(report).map_err(|e| AppError::Other(e.to_string()))?,
        )?;
        file.sync_all()?;
    }
    Ok(path)
}

/// 离线 CLI：`Sonora.exe --tidy <data_dir> <目录1;目录2> [--execute]`
/// GUI 子系统下请把 stdout 重定向到文件（`--tidy ... > report.json`）。
pub fn run_cli(args: &[std::ffi::OsString]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("用法: Sonora.exe --tidy <data_dir> <目录1;目录2;...> [--execute]".into());
    }
    let data_dir = PathBuf::from(&args[0]);
    if !data_dir.join("library.redb").is_file() {
        return Err(format!(
            "资料库不存在: {}",
            data_dir.join("library.redb").display()
        ));
    }
    let dirs: Vec<PathBuf> = args[1]
        .to_string_lossy()
        .split(';')
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    if dirs.is_empty() {
        return Err("未提供整理目录".into());
    }
    for dir in &dirs {
        if !dir.is_dir() {
            return Err(format!("整理目录不存在: {}", dir.display()));
        }
    }
    let execute = args.len() > 2 && args[2] == std::ffi::OsStr::new("--execute");
    let db = Db::open(&data_dir.join("library.redb")).map_err(|e| e.to_string())?;
    let covers = data_dir.join("covers");
    let report = tidy(
        &db,
        &dirs,
        &data_dir,
        &covers,
        execute,
        &|_, _, _| {},
        &AtomicBool::new(false),
    )
    .map_err(|e| e.to_string())?;
    let mut report = report;
    match save_report(&data_dir, &report) {
        Ok(path) => report.report_path = Some(path.to_string_lossy().into_owned()),
        Err(e) => eprintln!("报告保存失败: {e}"),
    }
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    println!("{json}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{ScanOptions, scan_folder};

    fn track(id: &str, title: &str, artist: &str, album: &str) -> Track {
        Track {
            id: id.into(),
            path: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            album_artist: artist.into(),
            supported: true,
            ..Track::default()
        }
    }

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
            let sample =
                ((i as f64 / 48000.0 * 440.0 * std::f64::consts::TAU).sin() * 10000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    fn write_tagged_wav(path: &Path, duration_ms: u64, title: &str, artist: &str, album: &str) {
        write_wav(path, duration_ms);
        use lofty::tag::{ItemKey, Tag, TagExt, TagType};
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::TrackTitle, title.into());
        tag.insert_text(ItemKey::TrackArtist, artist.into());
        tag.insert_text(ItemKey::AlbumTitle, album.into());
        tag.save_to_path(path, lofty::config::WriteOptions::new()).unwrap();
    }

    /// 12 秒确定性合成音频（44.1k 单声道 16 位 WAV）：同 seed 内容一致，不同 seed 内容不同。
    fn write_synth_wav(path: &Path, seconds: usize, seed: u32) {
        let rate = 44_100u32;
        let frames = rate as usize * seconds;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&((frames * 2) as u32).to_le_bytes());
        let mut state = seed | 1;
        let base = 160.0 + (seed % 9) as f32 * 43.0;
        let wobble = 0.4 + (seed % 5) as f32 * 0.37;
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = ((state >> 9) as f32 / 8_388_608.0 - 1.0) * 0.12;
            let env = 0.55 + 0.45 * (t * wobble).sin();
            let note = (t * (0.8 + (seed % 4) as f32 * 0.45)).floor();
            let freq = base * (1.0 + 0.35 * (note * 1.7).sin().abs());
            let tone = 0.35 * (2.0 * std::f32::consts::PI * freq * t).sin()
                + 0.25 * (2.0 * std::f32::consts::PI * freq * 2.01 * t).sin()
                + 0.2 * (2.0 * std::f32::consts::PI * freq * 3.5 * t + (t * 2.3).sin()).sin();
            let sample = ((tone * env + noise) * 18_000.0).clamp(-32_767.0, 32_767.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    fn tag_wav(path: &Path, title: &str, artist: &str, album: &str) {
        use lofty::tag::{ItemKey, Tag, TagExt, TagType};
        let mut tag = Tag::new(TagType::Id3v2);
        tag.insert_text(ItemKey::TrackTitle, title.into());
        tag.insert_text(ItemKey::TrackArtist, artist.into());
        tag.insert_text(ItemKey::AlbumTitle, album.into());
        tag.save_to_path(path, lofty::config::WriteOptions::new()).unwrap();
    }

    #[test]
    fn tidy_dry_run_groups_then_execute_merges_and_recycles_loser() {
        let root = std::env::temp_dir().join(format!("sonora-tidy-{}", crate::util::new_id()));
        let low = root.join("low.wav");
        let high = root.join("high.wav");
        std::fs::create_dir_all(&root).unwrap();
        write_tagged_wav(&low, 800, "群青", "YOASOBI", "SINGER");
        write_tagged_wav(&high, 900, "群青", "YOASOBI", "SINGER");
        let db = Db::open(&root.join("lib.redb")).unwrap();
        let covers = root.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let scan = scan_folder(
            &db,
            &root,
            &covers,
            ScanOptions::default(),
            &|_, _, _| {},
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            db.all_tracks().unwrap().len(),
            2,
            "字节不同各成一条（added={} failed={} errors={:?}）",
            scan.added,
            scan.failed,
            scan.errors
        );

        // dry-run：只报告，不动文件
        let dirs = vec![root.clone()];
        let report = tidy(&db, &dirs, &root, &covers, false, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.groups, 1);
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].status, "pending");
        assert!(low.is_file() && high.is_file());
        assert_eq!(db.all_tracks().unwrap().len(), 2);

        // execute：合并记录，败者文件进回收站
        let report = tidy(&db, &dirs, &root, &covers, true, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.merged_records, 1);
        assert_eq!(report.recycled_files, 1);
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].kind, "quality", "字节不同的两个版本按音质分组");
        let records = db.all_tracks().unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].path.ends_with("high.wav"), "保留音质更高的文件");
        assert!(!low.is_file(), "败者文件已移入回收站");
        assert!(high.is_file(), "胜者文件保留");
        assert!(report.report_path.is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verified_output_accepts_adjacent_and_data_manifest_layouts() {
        let root = std::env::temp_dir().join(format!("sonora-tidy-manifest-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("song.kgg");
        std::fs::write(&source, b"encrypted-payload").unwrap();
        let sha = crate::library::fingerprint(&source).unwrap();
        let output = root.join("song.flac");
        std::fs::write(&output, b"decrypted-audio").unwrap();
        let audio_sha = crate::library::fingerprint(&output).unwrap();
        let data_dir = root.join("data");
        let manifest = serde_json::json!({
            "source_sha256": sha,
            "audio_sha256": audio_sha,
            "filename": "song.flac",
            "platform": "kugou"
        });
        // 布局一：源文件旁 .sonora-decrypt/
        let flat = root.join(".sonora-decrypt");
        std::fs::create_dir_all(&flat).unwrap();
        std::fs::write(flat.join(format!("{sha}.json")), manifest.to_string()).unwrap();
        let empty = HashMap::new();
        assert_eq!(
            verified_output(&source, &data_dir, &empty).unwrap(),
            output,
            "源文件旁清单"
        );
        std::fs::remove_dir_all(&flat).unwrap();
        // 布局二：data\decrypted\.sonora-decrypt\（平铺产物）
        let dir_manifest = data_dir.join("decrypted").join(".sonora-decrypt");
        std::fs::create_dir_all(&dir_manifest).unwrap();
        std::fs::write(dir_manifest.join(format!("{sha}.json")), manifest.to_string()).unwrap();
        std::fs::copy(&output, data_dir.join("decrypted").join("song.flac")).unwrap();
        let index = HashMap::from([(
            audio_sha.clone(),
            vec![data_dir.join("decrypted").join("song.flac")],
        )]);
        assert_eq!(
            verified_output(&source, &data_dir, &index).unwrap(),
            data_dir.join("decrypted").join("song.flac"),
            "data 目录平铺清单"
        );
        // 清单指向的产物被收拢后：范围内任何同字节副本仍是解密成功的证据
        std::fs::remove_file(data_dir.join("decrypted").join("song.flac")).unwrap();
        assert_eq!(
            verified_output(&source, &data_dir, &index).unwrap(),
            data_dir.join("decrypted").join("song.flac"),
            "同字节副本兜底"
        );
        let empty = HashMap::new();
        assert!(
            verified_output(&source, &data_dir, &empty).is_none(),
            "没有任何同字节副本时不验证"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn tidy_acoustic_splits_same_tags_but_different_recording() {
        let root = std::env::temp_dir().join(format!("sonora-tidy-split-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("studio.wav");
        let b = root.join("live.wav");
        // 标签与时长完全相同，音频内容不同（模拟同名录音室/Live 版）
        write_synth_wav(&a, 12, 1);
        tag_wav(&a, "晴天", "周杰伦", "叶惠美");
        write_synth_wav(&b, 12, 2);
        tag_wav(&b, "晴天", "周杰伦", "叶惠美");
        let db = Db::open(&root.join("lib.redb")).unwrap();
        let covers = root.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let scan = scan_folder(
            &db,
            &root,
            &covers,
            ScanOptions::default(),
            &|_, _, _| {},
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(scan.added, 2, "errors={:?}", scan.errors);
        let dirs = vec![root.clone()];
        let report = tidy(&db, &dirs, &root, &covers, true, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.fingerprints_computed, 2, "两条都应有声纹指纹");
        assert_eq!(report.groups, 0, "元数据相同但声纹明确不同，不应并组");
        assert!(report.rows.is_empty(), "不应产生清理项");
        assert!(a.is_file() && b.is_file(), "两个版本都必须保留");
        assert_eq!(db.all_tracks().unwrap().len(), 2);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn tidy_acoustic_groups_same_recording_with_different_tags() {
        let root = std::env::temp_dir().join(format!("sonora-tidy-acoustic-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let a = root.join("album.wav");
        let b = root.join("single.wav");
        // 同一段音频（同 seed），标签里的专辑/标题不同 → 仅靠声纹认出同一录音
        write_synth_wav(&a, 12, 3);
        tag_wav(&a, "夜曲", "周杰伦", "十一月的萧邦");
        write_synth_wav(&b, 12, 3);
        tag_wav(&b, "夜曲 (Single)", "周杰伦", "夜曲 EP");
        let db = Db::open(&root.join("lib.redb")).unwrap();
        let covers = root.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        let scan = scan_folder(
            &db,
            &root,
            &covers,
            ScanOptions::default(),
            &|_, _, _| {},
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(scan.added, 2, "errors={:?}", scan.errors);
        let dirs = vec![root.clone()];

        // dry-run：只报告，不动文件与记录；声纹缓存（派生表）可落盘
        let report = tidy(&db, &dirs, &root, &covers, false, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.fingerprints_computed, 2);
        assert_eq!(report.groups, 1, "跨标签声纹一致应并为一组");
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].kind, "quality", "标签不同导致字节不同，不是字节相同副本");
        assert!(report.rows[0].reason.as_deref().unwrap_or("").contains("声纹"));
        assert!(a.is_file() && b.is_file());
        assert_eq!(db.all_tracks().unwrap().len(), 2);
        assert_eq!(db.all_audio_fingerprints().unwrap().len(), 2, "dry-run 落盘声纹缓存供执行阶段复用");

        // execute：复用缓存（无需重算），合并记录，败者文件进回收站，胜者保留声纹指纹
        let report = tidy(&db, &dirs, &root, &covers, true, &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(report.fingerprints_computed, 0, "缓存命中不应重复解码");
        assert_eq!(report.merged_records, 1);
        assert_eq!(report.recycled_files, 1);
        let records = db.all_tracks().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(db.all_audio_fingerprints().unwrap().len(), 1, "被并入库的旧记录声纹应清理");
        assert!(db.audio_fingerprint(&records[0].id).unwrap().is_some());
        assert_eq!(
            [a.is_file(), b.is_file()].iter().filter(|keep| **keep).count(),
            1,
            "只保留胜者文件"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn quality_label_describes_bitrate_and_size() {
        let mut t = track("a", "t", "ar", "al");
        t.format = "FLAC".into();
        t.sample_rate = 48000;
        t.bitrate_kbps = Some(1024);
        t.file_size = 2 * 1_048_576;
        assert!(quality_label(&t).contains("FLAC"));
        assert!(quality_label(&t).contains("1024kbps"));
    }
}
