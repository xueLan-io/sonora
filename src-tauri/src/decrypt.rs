//! QQKWK sidecar orchestration. Audio is validated by the existing decoder before import.
use crate::{
    db::Db,
    error::{AppError, AppResult},
    library,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant},
};

pub const EXTENSIONS: &[&str] = &[
    "mflac", "mgg", "mmp4", "kwm", "kgm", "kgma", "kgg", "vpr", "ncm",
];

pub fn platform(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_lowercase();
    if name.ends_with(".kgm.flac") || name.ends_with(".vpr.flac") {
        return Some("酷狗");
    }
    match path.extension()?.to_str()?.to_lowercase().as_str() {
        "mflac" | "mgg" | "mmp4" => Some("QQ 音乐"),
        "kwm" => Some("酷我"),
        "kgm" | "kgma" | "kgg" | "vpr" => Some("酷狗"),
        "ncm" => Some("网易云"),
        _ => None,
    }
}

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct DecryptRow {
    pub source: String,
    pub platform: String,
    pub status: String,
    pub output: Option<String>,
    pub error: Option<String>,
    pub reused: bool,
    pub imported: bool,
}

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
pub struct DecryptSnapshot {
    pub id: String,
    pub active: bool,
    pub cancelling: bool,
    pub total: usize,
    pub done: usize,
    pub current: String,
    pub output_dir: String,
    /// "source" = 跟随源文件所在文件夹；"fixed" = 固定输出目录
    #[serde(default)]
    pub output_mode: String,
    pub auto_import: bool,
    pub rows: Vec<DecryptRow>,
    pub error: Option<String>,
    pub report_path: Option<String>,
}

#[derive(Default)]
struct JobInner {
    snapshot: Mutex<DecryptSnapshot>,
    cancel: AtomicBool,
    child: Mutex<Option<Child>>,
}
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}
#[derive(Default)]
pub struct DecryptJobs(Arc<JobInner>);
pub struct DecryptContext {
    pub data: PathBuf,
    pub covers: PathBuf,
    pub db: Arc<Db>,
    pub backend: PathBuf,
    /// 解密产物自动入库时是否按音质合并同曲
    pub quality_merge: bool,
}
impl Drop for DecryptJobs {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn backend_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidates = vec![exe.parent()?.join("qkkdecrypt/qkkdecrypt.exe")];
    #[cfg(debug_assertions)]
    let candidates = {
        let mut paths = candidates;
        paths.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../tools/qkkdecrypt/dist/qkkdecrypt/qkkdecrypt.exe"),
        );
        paths
    };
    candidates.into_iter().find(|path| path.is_file())
}

impl DecryptJobs {
    pub fn snapshot(&self) -> DecryptSnapshot {
        lock(&self.0.snapshot).clone()
    }
    pub fn cancel(&self) {
        self.0.cancel.store(true, Ordering::SeqCst);
        let mut snapshot = lock(&self.0.snapshot);
        if snapshot.active {
            snapshot.cancelling = true;
        }
        drop(snapshot);
        if let Some(child) = lock(&self.0.child).as_mut() {
            let _ = child.kill();
        }
    }
    pub fn start(
        &self,
        paths: Vec<String>,
        output: Option<PathBuf>,
        auto_import: bool,
        context: DecryptContext,
    ) -> AppResult<String> {
        if paths.is_empty() || paths.len() > 10_000 {
            return Err(AppError::Invalid(
                "请选择文件或文件夹，单批不超过 10000 项".into(),
            ));
        }
        for path in &paths {
            let path = Path::new(path);
            if !path.is_absolute() || !path.exists() {
                return Err(AppError::Invalid(format!(
                    "路径不存在或不是绝对路径：{}",
                    path.display()
                )));
            }
        }
        let output = match &output {
            Some(dir) => {
                if !dir.is_absolute() {
                    return Err(AppError::Invalid("输出目录必须是绝对路径".into()));
                }
                std::fs::create_dir_all(dir)?;
                Some(dir.canonicalize()?)
            }
            None => None,
        };
        let mut snapshot = lock(&self.0.snapshot);
        if snapshot.active {
            return Err(AppError::Invalid(
                "已有解密任务正在进行，请等待或取消".into(),
            ));
        }
        let id = crate::util::new_id();
        let work = context.data.join("decrypt-work").join(&id);
        std::fs::create_dir_all(&work)?;
        self.0.cancel.store(false, Ordering::SeqCst);
        *snapshot = DecryptSnapshot {
            id: id.clone(),
            active: true,
            current: "正在查找加密文件…".into(),
            output_dir: output
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "跟随源文件所在文件夹".into()),
            output_mode: if output.is_some() { "fixed" } else { "source" }.into(),
            auto_import,
            ..Default::default()
        };
        drop(snapshot);
        let inner = self.0.clone();
        std::thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_job(&inner, &paths, output.as_deref(), auto_import, &work, &context)
            }));
            let mut snapshot = lock(&inner.snapshot);
            match outcome {
                Ok(Err(error)) => snapshot.error = Some(error.to_string()),
                Err(_) => snapshot.error = Some("解密后台异常终止，可以重试未完成文件".into()),
                _ => {}
            }
            let cancelled = inner.cancel.load(Ordering::SeqCst);
            for row in &mut snapshot.rows {
                if row.status == "queued" || row.status == "working" {
                    row.status = if cancelled { "cancelled" } else { "failed" }.into();
                    row.error = Some(
                        if cancelled {
                            "任务已取消"
                        } else {
                            "任务未完成，请重试"
                        }
                        .into(),
                    );
                }
            }
            snapshot.done = snapshot
                .rows
                .iter()
                .filter(|row| row.status != "queued" && row.status != "working")
                .count();
            snapshot.active = false;
            snapshot.cancelling = false;
            snapshot.current = if cancelled {
                "任务已取消，已完成结果保留"
            } else {
                "处理完成"
            }
            .into();
            let reports = context.data.join("decrypt-reports");
            let report = reports.join(format!("{}.json", snapshot.id));
            snapshot.report_path = Some(report.to_string_lossy().into_owned());
            let saved = (|| -> AppResult<()> {
                use std::io::Write;
                std::fs::create_dir_all(reports)?;
                let mut file = std::fs::File::create_new(&report)?;
                file.write_all(
                    &serde_json::to_vec_pretty(&*snapshot)
                        .map_err(|e| AppError::Other(e.to_string()))?,
                )?;
                file.sync_all()?;
                Ok(())
            })();
            if let Err(error) = saved {
                snapshot.report_path = None;
                snapshot.error = Some(format!("处理结束，但报告保存失败：{error}"));
            }
            drop(snapshot);
            // All removable files are created inside this job's dedicated directory.
            let _ = std::fs::remove_dir_all(work);
        });
        Ok(id)
    }
}

fn collect(inner: &JobInner, paths: &[String]) -> AppResult<Vec<DecryptRow>> {
    let mut pending: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    while let Some(path) = pending.pop() {
        if inner.cancel.load(Ordering::SeqCst) {
            break;
        }
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        let canonical = path.canonicalize()?;
        if !seen.insert(canonical.clone()) {
            continue;
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        } else if let Some(platform) = platform(&path) {
            rows.push(DecryptRow {
                source: canonical.to_string_lossy().into_owned(),
                platform: platform.into(),
                status: "queued".into(),
                ..Default::default()
            });
            if rows.len() > 10_000 {
                return Err(AppError::Invalid(
                    "本批超过 10000 个加密文件，请分批选择".into(),
                ));
            }
        }
    }
    rows.sort_by(|a, b| a.source.cmp(&b.source));
    Ok(rows)
}

/// 目录可写探测：写入并删除临时文件；成功返回规范化目录。
fn writable_dir(dir: &Path) -> Option<PathBuf> {
    let probe = dir.join(".sonora-write-probe");
    match std::fs::File::create_new(&probe) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            std::fs::canonicalize(dir).ok()
        }
        Err(_) => None,
    }
}

fn run_job(
    inner: &JobInner,
    paths: &[String],
    output: Option<&Path>,
    auto_import: bool,
    work: &Path,
    context: &DecryptContext,
) -> AppResult<()> {
    let rows = collect(inner, paths)?;
    if rows.is_empty() && !inner.cancel.load(Ordering::SeqCst) {
        return Err(AppError::Invalid("所选路径没有支持的加密音乐文件".into()));
    }
    {
        let mut snapshot = lock(&inner.snapshot);
        snapshot.total = rows.len();
        snapshot.rows = rows.clone();
    }
    // 跟随源文件模式：逐源目录做可写探测，不可写（光盘/只读共享等）回退到 data\decrypted。
    let fallback = context.data.join("decrypted");
    let mut row_dirs: std::collections::HashMap<String, PathBuf> =
        std::collections::HashMap::new();
    for row in &rows {
        if row_dirs.contains_key(&row.source) {
            continue;
        }
        let dir = match output {
            Some(dir) => dir.to_path_buf(),
            None => {
                let parent = Path::new(&row.source).parent().unwrap_or(&fallback);
                writable_dir(parent).unwrap_or_else(|| {
                    let _ = std::fs::create_dir_all(&fallback);
                    std::fs::canonicalize(&fallback).unwrap_or_else(|_| fallback.clone())
                })
            }
        };
        row_dirs.insert(row.source.clone(), dir);
    }
    for (index, row) in rows.iter().enumerate() {
        if inner.cancel.load(Ordering::SeqCst) {
            break;
        }
        {
            let mut snapshot = lock(&inner.snapshot);
            snapshot.current = row.source.clone();
            snapshot.rows[index].status = "working".into();
        }
        let row_output = row_dirs
            .get(&row.source)
            .cloned()
            .unwrap_or_else(|| fallback.clone());
        let result = decrypt_one(
            inner,
            Path::new(&row.source),
            &row_output,
            &work.join(index.to_string()),
            &context.backend,
        )
        .and_then(|(audio, reused)| {
            if inner.cancel.load(Ordering::SeqCst) {
                return Err(AppError::Other("任务已取消".into()));
            }
            validate_audio(&audio)?;
            if auto_import {
                let options = library::ScanOptions {
                    quality_merge: context.quality_merge,
                    owned_dir: Some(&context.data),
                };
                let result = library::scan_files(
                    &context.db,
                    std::slice::from_ref(&audio),
                    &context.covers,
                    options,
                    &|_, _, _| {},
                    &inner.cancel,
                )?;
                if result.failed > 0 {
                    return Err(AppError::Other(result.errors.join("；")));
                }
            }
            Ok((audio, reused))
        });
        let mut snapshot = lock(&inner.snapshot);
        let item = &mut snapshot.rows[index];
        match result {
            Ok((audio, reused)) => {
                item.status = "done".into();
                item.output = Some(audio.to_string_lossy().into_owned());
                item.reused = reused;
                item.imported = auto_import;
            }
            Err(error) => {
                item.status = if inner.cancel.load(Ordering::SeqCst) {
                    "cancelled"
                } else {
                    "failed"
                }
                .into();
                item.error = Some(error.to_string());
            }
        }
        snapshot.done = index + 1;
    }
    Ok(())
}

#[derive(Deserialize)]
struct BackendResult {
    ok: bool,
    output: Option<String>,
    error: Option<String>,
    #[serde(default)]
    reused: bool,
}

fn decrypt_one(
    inner: &JobInner,
    source: &Path,
    output: &Path,
    work: &Path,
    backend: &Path,
) -> AppResult<(PathBuf, bool)> {
    std::fs::create_dir_all(work)?;
    let request = work.join("request.json");
    let result_path = work.join("result.json");
    let request_data = serde_json::json!({ "source":source,"output_dir":output,"work_dir":work });
    std::fs::write(&request, request_data.to_string())?;
    let mut command = Command::new(backend);
    command
        .arg(&request)
        .arg(&result_path)
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(std::fs::File::create(
            work.join("backend.log"),
        )?));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    *lock(&inner.child) = Some(
        command
            .spawn()
            .map_err(|e| AppError::Other(format!("无法启动解密后台：{e}")))?,
    );
    let started = Instant::now();
    loop {
        let cancelled = inner.cancel.load(Ordering::SeqCst);
        let timed_out = started.elapsed() > Duration::from_secs(180);
        let mut child = lock(&inner.child);
        let process = child
            .as_mut()
            .ok_or_else(|| AppError::Other("解密后台进程丢失".into()))?;
        if cancelled || timed_out {
            let _ = process.kill();
            let _ = process.wait();
            *child = None;
            return Err(AppError::Other(
                if cancelled {
                    "任务已取消"
                } else {
                    "单文件处理超过 180 秒，请检查客户端后重试"
                }
                .into(),
            ));
        }
        match process.try_wait() {
            Ok(Some(_)) => {
                *child = None;
                break;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = process.kill();
                let _ = process.wait();
                *child = None;
                return Err(error.into());
            }
        }
        drop(child);
        std::thread::sleep(Duration::from_millis(100));
    }
    let bytes = std::fs::read(result_path)
        .map_err(|_| AppError::Other("解密后台未返回结果，请检查客户端版本或文件完整性".into()))?;
    let result: BackendResult = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::Other(format!("解密结果无效：{e}")))?;
    if !result.ok {
        return Err(AppError::Other(
            result.error.unwrap_or_else(|| "解密失败".into()),
        ));
    }
    let audio = PathBuf::from(
        result
            .output
            .ok_or_else(|| AppError::Other("解密后台未返回音频路径".into()))?,
    )
    .canonicalize()?;
    if !audio.starts_with(output) || audio == source {
        return Err(AppError::Invalid("解密输出超出所选目录".into()));
    }
    Ok((audio, result.reused))
}

pub fn validate_audio(path: &Path) -> AppResult<()> {
    let mut decoder = crate::audio::decoder::SourceDecoder::open(path).map_err(AppError::Decode)?;
    let mut pcm = Vec::new();
    decoder.decode(&mut pcm, 16).map_err(AppError::Decode)?;
    if pcm.is_empty() || pcm.iter().any(|v| !v.is_finite()) {
        return Err(AppError::Decode("解密结果不能解码为有效音频".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognizes_platforms_without_mistaking_regular_flac() {
        assert_eq!(platform(Path::new("song.KGM.FLAC")), Some("酷狗"));
        assert_eq!(platform(Path::new("song.flac")), None);
        assert_eq!(platform(Path::new("song.MFLAC")), Some("QQ 音乐"));
        assert_eq!(platform(Path::new("song.ncm")), Some("网易云"));
    }
    #[test]
    fn damaged_audio_is_rejected_before_library_import() {
        let root = std::env::temp_dir().join(format!("sonora-decrypt-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let audio = root.join("bad.flac");
        std::fs::write(&audio, b"fLaC this is not valid audio").unwrap();
        assert!(validate_audio(&audio).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
