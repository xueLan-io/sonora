//! Sequential, cancellable bulk completion. Existing resources are never replaced.
use crate::{
    db::Db,
    library::{covers, matching},
    lyrics,
    models::Track,
    tag_tools::{source, storage},
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub status: String,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Progress {
    pub id: String,
    pub kind: String,
    pub active: bool,
    pub cancelling: bool,
    pub done: usize,
    pub current: String,
    pub rows: Vec<Row>,
    pub warning: Option<String>,
}
#[derive(Default)]
struct Job {
    progress: Progress,
    cancel: Arc<AtomicBool>,
    loaded: bool,
}
#[derive(Clone, Default)]
pub struct MetadataJobs(Arc<Mutex<Job>>);

pub struct Context {
    pub db: Arc<Db>,
    pub data: PathBuf,
    pub covers: PathBuf,
    /// 开关“优先使用本地文件并写入音频标签”：本地同名 LRC/封面直接内嵌，
    /// 缺失时在线下载后同样内嵌。
    pub embed: bool,
    pub on_saved: Box<dyn Fn(&Track) + Send>,
}

fn report_path(data: &Path) -> PathBuf {
    data.join("metadata-batch-last.json")
}
fn persist(data: &Path, progress: &Progress) -> Result<(), String> {
    let path = report_path(data);
    let temp = path.with_extension("json.tmp");
    std::fs::write(
        &temp,
        serde_json::to_vec_pretty(progress).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(temp, path).map_err(|e| e.to_string())
}

impl MetadataJobs {
    pub fn snapshot(&self, data: &Path) -> Progress {
        let mut job = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !job.loaded {
            job.loaded = true;
            if let Ok(bytes) = std::fs::read(report_path(data)) {
                if let Ok(mut old) = serde_json::from_slice::<Progress>(&bytes) {
                    if old.active {
                        old.active = false;
                        old.cancelling = false;
                        old.current =
                            "上次任务因退出而中断；已保存的结果保留，可重试未完成项".into();
                        for row in &mut old.rows {
                            if row.status == "pending" || row.status == "running" {
                                row.status = "cancelled".into();
                            }
                        }
                    }
                    job.progress = old;
                }
            }
        }
        job.progress.clone()
    }
    pub fn cancel(&self, id: &str) {
        let mut job = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if job.progress.active && job.progress.id == id {
            job.cancel.store(true, Ordering::Release);
            job.progress.cancelling = true;
        }
    }
    pub fn start(&self, ids: Vec<String>, kind: String, ctx: Context) -> Result<Progress, String> {
        if !["lyrics", "covers"].contains(&kind.as_str()) {
            return Err("未知补全类型".into());
        }
        if ids.is_empty() || ids.len() > 10000 {
            return Err("请选择 1 至 10000 首歌曲".into());
        }
        let mut seen = std::collections::HashSet::new();
        let mut rows = Vec::new();
        for id in ids {
            if !seen.insert(id.clone()) {
                continue;
            }
            let track = ctx
                .db
                .track(&id)
                .map_err(|e| e.to_string())?
                .ok_or("选中的歌曲已不在音乐库中")?;
            rows.push(Row {
                id,
                title: track.title,
                status: "pending".into(),
                message: String::new(),
            });
        }
        let mut job = self.0.lock().map_err(|e| e.to_string())?;
        if job.progress.active {
            return Err("已有补全任务正在运行，请先完成或取消".into());
        }
        let progress = Progress {
            id: crate::util::new_id(),
            kind,
            active: true,
            rows,
            ..Default::default()
        };
        persist(&ctx.data, &progress)?;
        job.loaded = true;
        job.progress = progress.clone();
        job.cancel = Arc::new(AtomicBool::new(false));
        let cancel = job.cancel.clone();
        let jobs = self.clone();
        drop(job);
        std::thread::spawn(move || jobs.run(ctx, cancel));
        Ok(progress)
    }
    fn update(&self, ctx: &Context, change: impl FnOnce(&mut Progress)) {
        let mut job = self.0.lock().unwrap_or_else(|e| e.into_inner());
        change(&mut job.progress);
        if let Err(e) = persist(&ctx.data, &job.progress) {
            job.progress.warning = Some(format!("进度报告保存失败：{e}；已下载资源不受影响"));
        }
    }
    fn run(&self, ctx: Context, cancel: Arc<AtomicBool>) {
        let progress = self.snapshot(&ctx.data);
        for (index, row) in progress.rows.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            self.update(&ctx, |p| {
                p.current = row.title.clone();
                p.rows[index].status = "running".into();
            });
            let result = complete(&ctx, &row.id, &progress.kind, &cancel);
            self.update(&ctx, |p| {
                let (status, message) = result.unwrap_or_else(|e| ("failed".into(), e));
                p.rows[index].status = status;
                p.rows[index].message = message;
                p.done += 1;
            });
            // One track at a time; avoid bursts against public metadata providers.
            for _ in 0..4 {
                if cancel.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        self.update(&ctx, |p| {
            p.active = false;
            p.cancelling = false;
            p.current = if cancel.load(Ordering::Acquire) {
                "已取消；完成的结果已保留"
            } else {
                "补全完成"
            }
            .into();
            for row in &mut p.rows {
                if row.status == "pending" || row.status == "running" {
                    row.status = "cancelled".into();
                }
            }
        });
    }
}

fn complete(
    ctx: &Context,
    id: &str,
    kind: &str,
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(("cancelled".into(), "已取消".into()));
    }
    let track = ctx
        .db
        .track(id)
        .map_err(|e| e.to_string())?
        .ok_or("歌曲已被移出音乐库")?;
    if kind == "covers" {
        if covers::has_cover(&track) {
            return Ok(("skipped".into(), "已有封面，已保留".into()));
        }
        if ctx.embed {
            match local_cover(Path::new(&track.path)) {
                Ok(Some((bytes, label, warnings))) => {
                    let snapshot = storage::inspect(Path::new(&track.path))
                        .map_err(|e| e.to_string())?;
                    if snapshot.cover.as_deref() == Some(bytes.as_slice()) {
                        return Ok(("skipped".into(), "封面已内嵌，无需修改".into()));
                    }
                    let notes = match write_embedded_cover(&track, &bytes, cancel) {
                        Ok(notes) => {
                            let saved = covers::adopt_embedded(&ctx.db, &ctx.covers, id, &bytes)
                                .map_err(|e| e.to_string())?;
                            (ctx.on_saved)(&saved);
                            notes
                        }
                        Err(e) if e.starts_with("已取消") => return Ok(("cancelled".into(), e)),
                        // 音频不可写或内嵌被拒绝：至少把本地封面收进资料库，不阻塞批量任务
                        Err(e) => {
                            let saved = covers::adopt_embedded(&ctx.db, &ctx.covers, id, &bytes)
                                .map_err(|e2| e2.to_string())?;
                            (ctx.on_saved)(&saved);
                            vec![format!("音频未内嵌：{e}")]
                        }
                    };
                    return Ok((
                        "saved".into(),
                        joined(&format!("本地封面已内嵌（{label}）"), &[warnings, notes]),
                    ));
                }
                Ok(None) => {}
                Err(message) => return Ok(("review".into(), message)),
            }
        }
        let result = covers::search(
            &track.title,
            &track.artist,
            &track.album,
            track.duration_ms,
            "all",
        )?;
        let Some(candidate) = result.candidates.iter().find(|c| c.quality.automatic) else {
            return Ok((
                if result.candidates.is_empty() && !result.warnings.is_empty() {
                    "failed"
                } else {
                    "review"
                }
                .into(),
                format!("没有可靠匹配，请手动选封面。{}", result.warnings.join("；")),
            ));
        };
        // Different albums with the same song and duration need a manual choice if
        // the local album cannot disambiguate them.
        if result.candidates.iter().any(|c| {
            c.quality.automatic
                && c.quality.score == candidate.quality.score
                && matching::normalized(&c.album) != matching::normalized(&candidate.album)
        }) {
            return Ok(("review".into(), "同一歌曲有多个专辑版本，请手动选择".into()));
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(("cancelled".into(), "已取消".into()));
        }
        let bytes = covers::download(&candidate.url)?;
        if cancel.load(Ordering::Acquire) {
            return Ok(("cancelled".into(), "已取消".into()));
        }
        let Some(saved) =
            covers::assign_missing(&ctx.db, &ctx.covers, id, &bytes).map_err(|e| e.to_string())?
        else {
            return Ok(("skipped".into(), "封面已由其他操作补充，已保留".into()));
        };
        (ctx.on_saved)(&saved.track);
        let note = if ctx.embed {
            match write_embedded_cover(&saved.track, &bytes, cancel) {
                Ok(_) => "；已内嵌到音频标签",
                Err(e) if e.starts_with("已取消") => return Ok(("cancelled".into(), e)),
                Err(_) => "；音频未内嵌",
            }
        } else {
            ""
        };
        Ok((
            "saved".into(),
            format!(
                "{} · {}{}{}",
                candidate.provider,
                candidate.quality.reason,
                if saved.sidecar_saved {
                    ""
                } else {
                    "；仅存入资料目录，音频目录不可写"
                },
                note,
            ),
        ))
    } else {
        // 开关开启且本地有明确歌词时，“已有”指音频标签里已内嵌同样内容——
        // 播放器本就能读外挂 LRC，批量内嵌的价值是让它随音频文件带走。
        if ctx.embed {
            match local_lyric(Path::new(&track.path)) {
                Ok(Some((text, warnings))) => {
                    let snapshot = storage::inspect(Path::new(&track.path))
                        .map_err(|e| e.to_string())?;
                    if snapshot.lyrics.as_deref() == Some(text.as_str()) {
                        return Ok(("skipped".into(), "歌词已内嵌，无需修改".into()));
                    }
                    let notes = match write_embedded_lyrics(&track, &text, cancel) {
                        Ok(notes) => notes,
                        Err(e) if e.starts_with("已取消") => return Ok(("cancelled".into(), e)),
                        Err(e) => vec![format!("音频未内嵌：{e}")],
                    };
                    let _guard = crate::commands::lyrics::WRITE_LOCK
                        .lock()
                        .map_err(|e| e.to_string())?;
                    let parsed = lyrics::split_bilingual(lyrics::parse_lrc(&text));
                    lyrics::save_for_record(&ctx.data, &track, &parsed)?;
                    (ctx.on_saved)(&track);
                    return Ok(("saved".into(), joined("本地歌词已内嵌", &[warnings, notes])));
                }
                Ok(None) => {}
                Err(message) => return Ok(("review".into(), message)),
            }
        }
        {
            let _guard = crate::commands::lyrics::WRITE_LOCK
                .lock()
                .map_err(|e| e.to_string())?;
            if lyrics::load_for_record(&ctx.data, &track).is_some_and(|l| !l.lines.is_empty()) {
                return Ok(("skipped".into(), "已有歌词，已保留".into()));
            }
        }
        let result = lyrics::online::search(
            &matching::search_title(&track.title),
            &matching::primary_artist(&track.artist),
            track.duration_ms,
        );
        let mut candidates: Vec<_> = result
            .candidates
            .iter()
            .filter_map(|c| {
                let q = matching::quality(
                    (&track.title, &track.artist, &track.album, track.duration_ms),
                    (&c.title, &c.artist, &c.album, c.duration_ms),
                );
                q.automatic.then_some((q.score, c))
            })
            .collect();
        candidates.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let mut failures = result.warnings;
        for (_, candidate) in candidates {
            if cancel.load(Ordering::Acquire) {
                return Ok(("cancelled".into(), "已取消".into()));
            }
            let lyric = match lyrics::online::download(&candidate.provider, candidate.id, &candidate.token, Some(&candidate.plugin)) {
                Ok(l) => l,
                Err(e) => {
                    failures.push(e);
                    continue;
                }
            };
            if cancel.load(Ordering::Acquire) {
                return Ok(("cancelled".into(), "已取消".into()));
            }
            let _guard = crate::commands::lyrics::WRITE_LOCK
                .lock()
                .map_err(|e| e.to_string())?;
            let current = ctx
                .db
                .track(id)
                .map_err(|e| e.to_string())?
                .ok_or("歌曲已移出音乐库")?;
            if lyrics::load_for_record(&ctx.data, &current).is_some_and(|l| !l.lines.is_empty()) {
                return Ok(("skipped".into(), "歌词已由其他操作补充，已保留".into()));
            }
            let saved = lyrics::save_for_record(&ctx.data, &current, &lyric)?;
            (ctx.on_saved)(&current);
            let note = if ctx.embed {
                let text = lyrics::to_lrc(&lyric);
                match write_embedded_lyrics(&current, &text, cancel) {
                    Ok(_) => "；已内嵌到音频标签",
                    Err(e) if e.starts_with("已取消") => return Ok(("cancelled".into(), e)),
                    Err(_) => "；音频未内嵌",
                }
            } else {
                ""
            };
            return Ok((
                "saved".into(),
                format!(
                    "{}{}{note}",
                    candidate.provider,
                    saved.warning.map(|s| format!("；{s}")).unwrap_or_default()
                ),
            ));
        }
        Ok((
            if failures.is_empty() {
                "review"
            } else {
                "failed"
            }
            .into(),
            format!("没有可保存的可靠歌词，请手动核对。{}", failures.join("；")),
        ))
    }
}

fn joined(head: &str, groups: &[Vec<String>]) -> String {
    let all: Vec<_> = groups.iter().flatten().cloned().collect();
    if all.is_empty() {
        head.to_string()
    } else {
        format!("{head}（{}）", all.join("；"))
    }
}

/// 确定性选择本地歌词：同名 `.lrc` 优先；否则按角色（原文/译文/罗马音）
/// 各取唯一文件并按序合并；有歧义时返回 Err（标为“需核对”），绝不猜测语言。
fn local_lyric(audio: &Path) -> Result<Option<(String, Vec<String>)>, String> {
    const ROLE_NAMES: [(&str, &str); 3] =
        [("original", "原文"), ("translation", "译文"), ("romaji", "罗马音")];
    let sources = source::discover(audio)?;
    if sources.lyrics.is_empty() {
        return Ok(None);
    }
    let mut warnings = sources.warnings.clone();
    let canonical: Vec<_> = sources.lyrics.iter().filter(|c| c.priority == 0).collect();
    let inputs: Vec<_> = match canonical.len() {
        1 => vec![canonical[0]],
        0 => {
            let mut inputs = Vec::new();
            for (role, name) in ROLE_NAMES {
                let group: Vec<_> = sources.lyrics.iter().filter(|c| c.role == role).collect();
                match group.len() {
                    0 => continue,
                    1 => inputs.push(group[0]),
                    _ => {
                        let names: Vec<_> = group.iter().map(|c| c.label.clone()).collect();
                        return Err(format!(
                            "本地有多个{name}歌词（{}），请手动处理后重试",
                            names.join("、")
                        ));
                    }
                }
            }
            if inputs.is_empty() {
                return Err("本地歌词文件没有可识别的语言角色，请手动处理".into());
            }
            inputs
        }
        _ => return Err("本地存在多个同名歌词文件，请手动处理".into()),
    };
    let mut text: Option<String> = None;
    for input in inputs {
        let document = source::read_document(Path::new(&input.path), None)?;
        warnings.extend(document.warnings.clone());
        if document.guessed {
            warnings.push(format!("{} 编码 {} 为自动猜测", input.label, document.encoding));
        }
        let part = source::select_lyrics(&document, "all", &input.role, &[])?;
        if lyrics::parse_lrc(&part).lines.is_empty() {
            return Err(format!("本地歌词 {} 没有有效文本，请核对", input.label));
        }
        text = Some(match text {
            None => part,
            Some(previous) => source::combine_lyrics(&previous, &part)?,
        });
    }
    Ok(text.map(|text| (text, warnings)))
}

/// 确定性选择本地封面：同名图优先，其次 cover/folder/front；同优先级多个时
/// 取稳定排序的第一个并在消息中说明。
fn local_cover(audio: &Path) -> Result<Option<(Vec<u8>, String, Vec<String>)>, String> {
    let sources = source::discover(audio)?;
    if sources.covers.is_empty() {
        return Ok(None);
    }
    let min = sources.covers.iter().map(|c| c.priority).min().unwrap_or(0);
    let group: Vec<_> = sources.covers.iter().filter(|c| c.priority == min).collect();
    let chosen = group[0];
    let bytes = covers::read_image(Path::new(&chosen.path))?;
    let mut warnings = Vec::new();
    if group.len() > 1 {
        warnings.push(format!(
            "本地有 {} 个同优先级封面，已选 {}",
            group.len(),
            chosen.label
        ));
    }
    Ok(Some((bytes, chosen.label.clone(), warnings)))
}

/// 把歌词写入音频标签：写前校验可写性与现状，复制-修改-回读-备份。
/// Ok(None) 表示标签已是相同内容，无需写入。
fn write_embedded_lyrics(
    track: &Track,
    text: &str,
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let path = Path::new(&track.path);
    let snapshot = storage::inspect(path)?;
    if !snapshot.writable {
        return Err(snapshot
            .reason
            .unwrap_or_else(|| "此格式暂不支持内嵌".into()));
    }
    if snapshot.lyrics.as_deref() == Some(text) {
        return Ok(Vec::new());
    }
    let expected = storage::fingerprint(path, cancel)?;
    let outcome = storage::safe_write(
        &storage::WriteRequest {
            path: path.to_path_buf(),
            expected,
            sources: Vec::new(),
            lyrics: Some(text.to_owned()),
            cover: None,
            backup_id: format!("batch-{}", crate::util::new_id()),
        },
        cancel,
        &|_, _, _| {},
    )?;
    Ok(outcome.warnings)
}

/// 把封面写入音频标签并更新资料库封面缓存；不动已有旁车文件。
fn write_embedded_cover(
    track: &Track,
    bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let path = Path::new(&track.path);
    let snapshot = storage::inspect(path)?;
    if !snapshot.writable {
        return Err(snapshot
            .reason
            .unwrap_or_else(|| "此格式暂不支持内嵌".into()));
    }
    if snapshot.cover.as_deref() == Some(bytes) {
        return Ok(Vec::new());
    }
    let expected = storage::fingerprint(path, cancel)?;
    let outcome = storage::safe_write(
        &storage::WriteRequest {
            path: path.to_path_buf(),
            expected,
            sources: Vec::new(),
            lyrics: None,
            cover: Some(bytes.to_vec()),
            backup_id: format!("batch-{}", crate::util::new_id()),
        },
        cancel,
        &|_, _, _| {},
    )?;
    Ok(outcome.warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn existing_resources_are_preserved_and_failure_does_not_abort_remaining_rows() {
        let root = std::env::temp_dir().join(format!("sonora-batch-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let db = Arc::new(Db::open(&root.join("library.redb")).unwrap());
        let audio = root.join("song.wav");
        std::fs::write(&audio, b"original audio untouched").unwrap();
        let track = Track {
            id: "track".into(),
            path: audio.to_string_lossy().into(),
            title: "Fixture".into(),
            ..Default::default()
        };
        db.upsert_track(&track).unwrap();
        let lyric = lyrics::parse_lrc("[00:01]Existing downloaded lyric");
        lyrics::save_for_record(&root, &track, &lyric).unwrap();
        let lyric = lyrics::load_for_record(&root, &track).unwrap();
        let cover = root.join("cover.jpg");
        std::fs::write(&cover, b"existing manually chosen cover").unwrap();
        let mut track = track;
        track.cover_path = Some(cover.to_string_lossy().into());
        db.upsert_track(&track).unwrap();
        let ctx = Context {
            db: db.clone(),
            data: root.clone(),
            covers: root.join("covers"),
            embed: false,
            on_saved: Box::new(|_| panic!("must not overwrite existing resources")),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        assert_eq!(
            complete(&ctx, "track", "lyrics", &cancel).unwrap().0,
            "skipped"
        );
        assert_eq!(
            complete(&ctx, "track", "covers", &cancel).unwrap().0,
            "skipped"
        );
        let jobs = MetadataJobs::default();
        {
            let mut job = jobs.0.lock().unwrap();
            job.loaded = true;
            job.progress = Progress {
                id: "test".into(),
                kind: "covers".into(),
                active: true,
                rows: vec![
                    Row {
                        id: "deleted".into(),
                        ..Default::default()
                    },
                    Row {
                        id: "track".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            };
        }
        jobs.cancel("stale-id");
        assert!(!jobs.snapshot(&root).cancelling);
        jobs.run(ctx, cancel);
        let result = jobs.snapshot(&root);
        assert!(!result.active);
        assert_eq!(result.done, 2);
        assert_eq!(result.rows[0].status, "failed");
        assert_eq!(result.rows[1].status, "skipped");
        assert_eq!(lyrics::load_for_record(&root, &track).unwrap(), lyric);
        assert_eq!(std::fs::read(&audio).unwrap(), b"original audio untouched");
        assert_eq!(
            std::fs::read(&cover).unwrap(),
            b"existing manually chosen cover"
        );
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn interrupted_report_recovers_without_restarting_network_requests() {
        let root = std::env::temp_dir().join(format!("sonora-batch-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let p = Progress {
            active: true,
            done: 1,
            rows: vec![
                Row {
                    status: "saved".into(),
                    ..Default::default()
                },
                Row {
                    status: "running".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        persist(&root, &p).unwrap();
        let p = MetadataJobs::default().snapshot(&root);
        assert!(!p.active);
        assert_eq!(p.rows[0].status, "saved");
        assert_eq!(p.rows[1].status, "cancelled");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fixture(name: &str) -> PathBuf {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/tag-tools")
            .join(name);
        assert!(path.is_file(), "缺少测试夹具 {}", path.display());
        path
    }

    fn embedded_context(root: &Path, db: &Arc<Db>, saved: Arc<AtomicUsize>) -> Context {
        Context {
            db: db.clone(),
            data: root.join("data"),
            covers: root.join("covers"),
            embed: true,
            on_saved: Box::new(move |_| {
                saved.fetch_add(1, Ordering::AcqRel);
            }),
        }
    }

    const LOCAL_LRC: &str = "[ti:本地]\n[00:01.00]本地第一句\n[00:02.50]本地第二句\n";

    #[test]
    fn embed_switch_prefers_local_lrc_and_embeds_into_audio() {
        let root = std::env::temp_dir().join(format!("sonora-batch-embed-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let audio = root.join("song.wav");
        std::fs::copy(fixture("sample.wav"), &audio).unwrap();
        let lrc = root.join("song.lrc");
        std::fs::write(&lrc, LOCAL_LRC).unwrap();
        let db = Arc::new(Db::open(&root.join("library.redb")).unwrap());
        db.upsert_track(&Track {
            id: "track".into(),
            path: audio.to_string_lossy().into(),
            title: "Fixture".into(),
            ..Default::default()
        })
        .unwrap();
        let saved = Arc::new(AtomicUsize::new(0));
        let ctx = embedded_context(&root, &db, saved.clone());
        let (status, message) =
            complete(&ctx, "track", "lyrics", &AtomicBool::new(false)).unwrap();
        assert_eq!(status, "saved", "{message}");
        assert!(message.contains("本地歌词"), "{message}");
        // 外挂 LRC 逐字节保留，音频获得内嵌歌词，应用缓存同步更新
        assert_eq!(std::fs::read(&lrc).unwrap(), LOCAL_LRC.as_bytes());
        let snapshot = crate::tag_tools::storage::inspect(&audio).unwrap();
        assert_eq!(snapshot.lyrics.as_deref(), Some(LOCAL_LRC));
        let cached = lyrics::load_for_record(&root.join("data"), &db.track("track").unwrap().unwrap())
            .expect("应用歌词缓存应已写入");
        assert!(!cached.lines.is_empty());
        assert_eq!(saved.load(Ordering::Acquire), 1);
        // 备份保留在音频旁
        let backups: Vec<_> = std::fs::read_dir(&root).unwrap().flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".sonora-tags-batch-") && n.ends_with(".bak"))
            .collect();
        assert_eq!(backups.len(), 1, "应恰好保留一个写入前备份: {backups:?}");
        drop(ctx);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn embed_switch_combines_explicit_language_pair_and_reviews_true_ambiguity() {
        let root = std::env::temp_dir().join(format!("sonora-batch-pair-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let audio = root.join("song.wav");
        std::fs::copy(fixture("sample.wav"), &audio).unwrap();
        // 明确的日文原文 + 中文译文：按角色合并写入
        std::fs::write(root.join("song.ja.lrc"), "[00:01.00]日文原文\n").unwrap();
        std::fs::write(root.join("song.zh.lrc"), "[00:05.00]中文译文\n").unwrap();
        let db = Arc::new(Db::open(&root.join("library.redb")).unwrap());
        db.upsert_track(&Track {
            id: "track".into(),
            path: audio.to_string_lossy().into(),
            title: "Fixture".into(),
            ..Default::default()
        })
        .unwrap();
        let ctx = embedded_context(&root, &db, Arc::new(AtomicUsize::new(0)));
        let (status, message) =
            complete(&ctx, "track", "lyrics", &AtomicBool::new(false)).unwrap();
        assert_eq!(status, "saved", "{message}");
        let snapshot = crate::tag_tools::storage::inspect(&audio).unwrap();
        let embedded = snapshot.lyrics.expect("应已内嵌");
        assert!(embedded.contains("日文原文") && embedded.contains("中文译文"), "{embedded}");
        // 再次补全：标签里已是同样内容，跳过
        let (status, message) =
            complete(&ctx, "track", "lyrics", &AtomicBool::new(false)).unwrap();
        assert_eq!(status, "skipped", "{message}");
        assert!(message.contains("无需修改"), "{message}");
        drop(ctx);
        drop(db);
        std::fs::remove_dir_all(&root).unwrap();

        let root = std::env::temp_dir().join(format!("sonora-batch-ambig-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let audio = root.join("song.wav");
        std::fs::copy(fixture("sample.wav"), &audio).unwrap();
        std::fs::write(root.join("song.ja.lrc"), "[00:01.00]日文一\n").unwrap();
        std::fs::write(root.join("song.jp.lrc"), "[00:01.00]日文二\n").unwrap();
        let audio_before = std::fs::read(&audio).unwrap();
        let db = Arc::new(Db::open(&root.join("library.redb")).unwrap());
        db.upsert_track(&Track {
            id: "track".into(),
            path: audio.to_string_lossy().into(),
            title: "Fixture".into(),
            ..Default::default()
        })
        .unwrap();
        let ctx = embedded_context(&root, &db, Arc::new(AtomicUsize::new(0)));
        let (status, message) =
            complete(&ctx, "track", "lyrics", &AtomicBool::new(false)).unwrap();
        assert_eq!(status, "review", "{message}");
        assert!(message.contains("多个"), "{message}");
        assert_eq!(std::fs::read(&audio).unwrap(), audio_before, "歧义时音频不得改动");
        drop(ctx);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn embed_switch_prefers_local_cover_and_updates_cache() {
        let root = std::env::temp_dir().join(format!("sonora-batch-cover-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let audio = root.join("song.wav");
        std::fs::copy(fixture("sample.wav"), &audio).unwrap();
        let image = std::fs::read(fixture("red.png")).unwrap();
        std::fs::write(root.join("cover.png"), &image).unwrap();
        let db = Arc::new(Db::open(&root.join("library.redb")).unwrap());
        db.upsert_track(&Track {
            id: "track".into(),
            path: audio.to_string_lossy().into(),
            title: "Fixture".into(),
            ..Default::default()
        })
        .unwrap();
        let saved = Arc::new(AtomicUsize::new(0));
        let ctx = embedded_context(&root, &db, saved.clone());
        let (status, message) =
            complete(&ctx, "track", "covers", &AtomicBool::new(false)).unwrap();
        assert_eq!(status, "saved", "{message}");
        assert!(message.contains("本地封面"), "{message}");
        let snapshot = crate::tag_tools::storage::inspect(&audio).unwrap();
        assert_eq!(snapshot.cover.as_deref(), Some(image.as_slice()));
        let track = db.track("track").unwrap().unwrap();
        assert!(track.cover_path.as_deref().is_some_and(|p| Path::new(p).is_file()),
            "封面缓存应指向资料目录副本: {:?}", track.cover_path);
        assert_eq!(saved.load(Ordering::Acquire), 1);
        // 已有封面时保持跳过规则
        let (status, message) =
            complete(&ctx, "track", "covers", &AtomicBool::new(false)).unwrap();
        assert_eq!(status, "skipped", "{message}");
        drop(ctx);
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }
}
