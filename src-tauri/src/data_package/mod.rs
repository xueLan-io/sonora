//! 资料包导出 / 恢复（设置 → 更新与集成 → 存储与恢复）。
//!
//! 形态是「整包 + 开关」：核心资料恒包含，场景壁纸解包结果与解密副本可选。
//! 包内只有 `manifest.json` 与 `data/`，`data/webview` 永不入包。
//!
//! 恢复必须跨重启：运行中的进程对 `library.redb` 持有独占锁，既改不了目录名，
//! 也没法在内存里换掉已打开的数据库。所以恢复分两段——先把包校验并解到
//! `<data 的兄弟目录>/.sonora-restore-*`，写好待办标记；下次启动在打开数据库
//! 之前完成「旧 data 改名 → 新 data 就位」，中途被杀也能在再下次启动时续上。

pub mod zip;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{Manager, State};

use crate::db::Db;
use crate::error::AppResult;
use crate::state::AppState;

use zip::{hex, ZipReader, ZipWriter, DEFLATE, STORE};

const SCHEMA: u32 = 1;
const PRODUCT: &str = "Sonora";
const MANIFEST: &str = "manifest.json";
const DATA_PREFIX: &str = "data/";
const WEBVIEW: &str = "webview";
/// 缓存清理的兜底回收目录（系统回收站不可用时使用），永不入包。
const TRASH: &str = ".trash";
const PENDING_FILE: &str = ".sonora-data-restore.json";
const RESULT_FILE: &str = ".sonora-data-restore-result.json";
const STAGING_PREFIX: &str = ".sonora-restore-";
/// manifest 是纯文本清单，给足余量但不允许无限膨胀。
const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;
/// 恢复包的合理上限，防止误选巨型压缩包把磁盘写满。
const ARCHIVE_LIMIT: u64 = 64 * 1024 * 1024 * 1024;

// ---------------------------------------------------------------------------
// 任务状态与进度
// ---------------------------------------------------------------------------

#[derive(Clone, Default, Serialize)]
pub struct PackageProgress {
    pub active: bool,
    /// export | import
    pub kind: String,
    /// scan | write | manifest | hash | verify | extract | done
    pub phase: String,
    pub done: usize,
    pub total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current: String,
    pub cancelling: bool,
    pub error: Option<String>,
    pub result: Option<serde_json::Value>,
}

#[derive(Default)]
struct Inner {
    progress: Mutex<PackageProgress>,
    cancel: AtomicBool,
}

#[derive(Clone, Default)]
pub struct DataPackageJobs(Arc<Inner>);

impl DataPackageJobs {
    pub fn snapshot(&self) -> PackageProgress {
        self.0
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn active(&self) -> bool {
        self.0
            .progress
            .lock()
            .map(|p| p.active)
            .unwrap_or(true)
    }

    pub fn cancel(&self) {
        self.0.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut p) = self.0.progress.lock() {
            p.cancelling = true;
        }
    }

    fn begin(&self, kind: &str) -> Result<(), String> {
        let mut progress = self.0.progress.lock().map_err(|e| e.to_string())?;
        if progress.active {
            return Err("已有资料包任务在进行，请等待完成或先取消".into());
        }
        self.0.cancel.store(false, Ordering::SeqCst);
        *progress = PackageProgress {
            active: true,
            kind: kind.into(),
            phase: "scan".into(),
            ..Default::default()
        };
        Ok(())
    }

    fn update(&self, apply: impl FnOnce(&mut PackageProgress)) {
        if let Ok(mut progress) = self.0.progress.lock() {
            apply(&mut progress);
        }
    }

    fn cancelled(&self) -> bool {
        self.0.cancel.load(Ordering::SeqCst)
    }

    fn finish(&self, result: serde_json::Value) {
        self.update(|p| {
            p.active = false;
            p.phase = "done".into();
            p.current.clear();
            p.cancelling = false;
            p.result = Some(result);
            p.error = None;
        });
    }

    fn fail(&self, error: String) {
        self.update(|p| {
            p.active = false;
            p.phase = "done".into();
            p.error = Some(error);
            p.result = None;
        });
    }
}

fn fail_with(jobs: &DataPackageJobs, error: impl Into<String>) -> String {
    let error = error.into();
    jobs.fail(error.clone());
    error
}

// 与「导入/解密/剪辑进行中拒绝更新」同一套判断：重任务之间互斥。
fn ensure_idle(app: &tauri::AppHandle) -> Result<(), String> {
    if app.state::<crate::decrypt::DecryptJobs>().snapshot().active {
        return Err("请先等待音乐解密完成或取消任务".into());
    }
    if app
        .state::<crate::commands::video_compat::VideoJobs>()
        .active()
    {
        return Err("请先完成或取消视频兼容转换".into());
    }
    if app
        .state::<crate::commands::clipping::ClipSessions>()
        .active()
    {
        return Err("请先完成并关闭音频剪辑".into());
    }
    if app
        .state::<crate::metadata_jobs::MetadataJobs>()
        .snapshot(&app.state::<crate::state::AppState>().data_dir)
        .active
    {
        return Err("请先等待歌词/封面批量补全完成".into());
    }
    if app
        .state::<crate::state::AppState>()
        .scan_progress
        .lock()
        .map_err(|e| e.to_string())?
        .active
    {
        return Err("请先等待音乐扫描完成".into());
    }
    Ok(())
}

/// 其它重任务的入口调用：资料包导出/恢复期间不允许开工。
pub fn ensure_not_packaging(app: &tauri::AppHandle) -> Result<(), String> {
    if app.state::<DataPackageJobs>().active() {
        return Err("资料包导出/恢复进行中，请等待完成或先取消".into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 本机时间戳（不引 chrono：只需要年月日时分秒）
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[repr(C)]
struct WinSystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
fn local_parts() -> (u64, u64, u64, u64, u64, u64) {
    extern "system" {
        fn GetLocalTime(time: *mut WinSystemTime);
    }
    let mut time = WinSystemTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    // GetLocalTime 不会失败，也不需要先初始化 COM。
    unsafe { GetLocalTime(&mut time) };
    (
        time.year as u64,
        time.month as u64,
        time.day as u64,
        time.hour as u64,
        time.minute as u64,
        time.second as u64,
    )
}

#[cfg(not(windows))]
fn local_parts() -> (u64, u64, u64, u64, u64, u64) {
    // 非 Windows 只在测试/开发时走到，按 UTC 输出，语义仍然自洽。
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days as i64);
    (year as u64, month as u64, day as u64, rest / 3600, (rest % 3600) / 60, rest % 60)
}

#[cfg(not(windows))]
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + (m <= 2) as i64) as i32, m, d)
}

/// `20261207-231500`：文件名用。
fn stamp() -> String {
    let (y, mo, d, h, mi, s) = local_parts();
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// `2026-12-07 23:15:00`（本机时间）：manifest 与提示文案用。
fn display_time() -> String {
    let (y, mo, d, h, mi, s) = local_parts();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn dos_time() -> (u16, u16) {
    let (y, mo, d, h, mi, s) = local_parts();
    let time = ((h as u16) << 11) | ((mi as u16) << 5) | ((s as u16) / 2);
    let date = (((y as u16).saturating_sub(1980)) << 9) | ((mo as u16) << 5) | (d as u16);
    (time, date)
}

pub fn default_package_name() -> String {
    format!("Sonora-data-{}.sonora-data.zip", stamp())
}

// ---------------------------------------------------------------------------
// 清单
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportOptions {
    pub include_scenes: bool,
    pub include_decrypted: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            include_scenes: true,
            include_decrypted: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Included {
    pub scenes: bool,
    pub decrypted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub data_dir: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    /// store | deflate（仅供审计，恢复以 ZIP 头为准）
    pub method: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema: u32,
    pub product: String,
    pub version: String,
    pub created: String,
    pub created_unix: u64,
    pub total_bytes: u64,
    pub included: Included,
    pub excluded: Vec<String>,
    /// 运行期临时文件：由数据库自行重建，因此不入包。
    #[serde(default)]
    pub transient: Vec<String>,
    pub source: Source,
    pub files: Vec<ManifestFile>,
    /// 清单自身的摘要（不含本字段），用于识别清单被改写。
    #[serde(default)]
    pub sha256: String,
}

/// 清单摘要的规范文本：字段顺序固定，文件按路径排序。
/// 导入端用同一函数复算，不依赖 JSON 序列化细节。
fn manifest_digest(manifest: &Manifest) -> String {
    let mut hasher = Sha256::new();
    hasher.update(
        format!(
            "sonora-data-package\nschema={}\nproduct={}\nversion={}\ncreated={}\ncreatedUnix={}\ntotalBytes={}\nscenes={}\ndecrypted={}\nsource={}\n",
            manifest.schema,
            manifest.product,
            manifest.version,
            manifest.created,
            manifest.created_unix,
            manifest.total_bytes,
            manifest.included.scenes,
            manifest.included.decrypted,
            manifest.source.data_dir,
        )
        .as_bytes(),
    );
    let mut files: Vec<&ManifestFile> = manifest.files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for file in files {
        hasher.update(
            format!("{}\t{}\t{}\t{}\n", file.path, file.bytes, file.sha256, file.method).as_bytes(),
        );
    }
    hex(&hasher.finalize())
}

// ---------------------------------------------------------------------------
// 目录扫描
// ---------------------------------------------------------------------------

struct FileEntry {
    rel: String,
    abs: PathBuf,
}

struct PackageScan {
    files: Vec<FileEntry>,
    empty_dirs: Vec<String>,
    bytes: u64,
}

fn skip_top(name: &str, options: ExportOptions) -> bool {
    // `.trash` 是缓存清理的兜底回收目录（回收站不可用时用），属于可丢弃产物，
    // 既不进资料包，也不计入体积统计。
    name.eq_ignore_ascii_case(TRASH) || name.eq_ignore_ascii_case(WEBVIEW)
        || (!options.include_scenes && name.eq_ignore_ascii_case("scenes"))
        || (!options.include_decrypted && name.eq_ignore_ascii_case("decrypted"))
}

/// 恢复后由 sqlite 自建，打包它们反而会把别处的 WAL 带回来。
fn transient_file(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "library.stats.sqlite-wal" | "library.stats.sqlite-shm"
    )
}

fn scan_for_export(root: &Path, options: ExportOptions) -> Result<PackageScan, String> {
    let mut scan = PackageScan {
        files: Vec::new(),
        empty_dirs: Vec::new(),
        bytes: 0,
    };
    let mut children: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("无法读取数据目录：{e}"))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    children.sort();
    for child in children {
        let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
            return Err("数据目录包含无法识别的文件名".into());
        };
        if skip_top(name, options) {
            continue;
        }
        if transient_file(name) {
            continue;
        }
        walk(&child, name, &mut scan)?;
    }
    scan.files.sort_by(|a, b| a.rel.cmp(&b.rel));
    scan.empty_dirs.sort();
    Ok(scan)
}

fn walk(path: &Path, rel: &str, scan: &mut PackageScan) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("无法读取 {rel}：{e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("资料包不支持链接路径：{rel}"));
    }
    if meta.is_dir() {
        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        for entry in std::fs::read_dir(path).map_err(|e| format!("无法读取 {rel}：{e}"))? {
            let entry = entry.map_err(|e| format!("无法读取 {rel}：{e}"))?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                return Err(format!("{rel} 包含无法识别的文件名"));
            };
            if name.eq_ignore_ascii_case(TRASH) {
                continue;
            }
            entries.push((name, entry.path()));
        }
        if entries.is_empty() {
            scan.empty_dirs.push(rel.to_owned());
            return Ok(());
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, child) in entries {
            let child_rel = format!("{rel}/{name}");
            walk(&child, &child_rel, scan)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Err(format!("{rel} 不是普通文件"));
    }
    scan.bytes = scan.bytes.saturating_add(meta.len());
    scan.files.push(FileEntry {
        rel: rel.to_owned(),
        abs: path.to_path_buf(),
    });
    Ok(())
}

/// 体积明细：按 data 下一级目录聚合，供设置页只读表格。
fn tree_stats(root: &Path) -> Result<serde_json::Value, String> {
    let mut rows = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_files = 0u64;
    let mut children: Vec<PathBuf> = std::fs::read_dir(root)
        .map_err(|e| format!("无法读取数据目录：{e}"))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    children.sort();
    for child in children {
        let name = match child.file_name().and_then(|n| n.to_str()) {
            Some(name) => name.to_owned(),
            None => continue,
        };
        let mut bytes = 0u64;
        let mut files = 0u64;
        count_tree(&child, &mut bytes, &mut files);
        let excluded =
            name.eq_ignore_ascii_case(TRASH) || name.eq_ignore_ascii_case(WEBVIEW) || transient_file(&name);
        if !excluded {
            total_bytes += bytes;
            total_files += files;
        }
        rows.push(serde_json::json!({
            "name": name,
            "bytes": bytes,
            "files": files,
            "excluded": excluded,
        }));
    }
    rows.sort_by(|a, b| b["bytes"].as_u64().unwrap_or(0).cmp(&a["bytes"].as_u64().unwrap_or(0)));
    Ok(serde_json::json!({
        "rows": rows,
        "totalBytes": total_bytes,
        "totalFiles": total_files,
    }))
}

fn count_tree(path: &Path, bytes: &mut u64, files: &mut u64) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                // 任意层级的 `.trash` 都是清理回收目录，不计体积也不入包。
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.eq_ignore_ascii_case(TRASH))
                {
                    continue;
                }
                count_tree(&entry.path(), bytes, files);
            }
        }
    } else if meta.is_file() {
        *bytes = bytes.saturating_add(meta.len());
        *files += 1;
    }
}

// ---------------------------------------------------------------------------
// 导出
// ---------------------------------------------------------------------------

fn method_for(name: &str) -> u16 {
    let extension = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // 已压缩的媒体再 deflate 只烧 CPU，不缩体积。
    if matches!(
        extension.as_str(),
        "jpg" | "jpeg"
            | "png"
            | "webp"
            | "gif"
            | "bmp"
            | "avif"
            | "mp4"
            | "m4v"
            | "mkv"
            | "webm"
            | "mov"
            | "flac"
            | "mp3"
            | "m4a"
            | "aac"
            | "ogg"
            | "opus"
            | "wma"
            | "ape"
            | "wv"
            | "zip"
    ) {
        STORE
    } else {
        DEFLATE
    }
}

fn method_name(method: u16) -> &'static str {
    if method == STORE {
        "store"
    } else {
        "deflate"
    }
}

fn sidecar_text(digest: &str, file_name: &str) -> String {
    format!("{digest}  {file_name}\n")
}

fn sha256_file(path: &Path, cancel: &dyn Fn() -> bool) -> Result<String, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        if cancel() {
            return Err("已取消".into());
        }
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn is_within(path: &Path, root: &Path) -> bool {
    let normalize = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    let path = normalize(path);
    let root = normalize(root);
    path == root || path.starts_with(&format!("{root}\\"))
}

struct SnapshotGuard {
    dir: PathBuf,
}

impl Drop for SnapshotGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 运行中的 redb / sqlite 不能直接拷字节：前者边写边拷会得到不一致快照
/// （0.6.0 事故：3.8 MB 拷成 1.5 MB），后者有未回写的 WAL。
/// 这里用数据库自己的快照能力各拷一份到临时目录，再按原文件名入包。
fn snapshot_databases(db: Option<&Db>, data_dir: &Path) -> AppResult<(SnapshotGuard, BTreeMap<String, PathBuf>)> {
    let dir = std::env::temp_dir().join(format!(".sonora-package-{}", crate::util::new_id()));
    std::fs::create_dir_all(&dir)?;
    let guard = SnapshotGuard { dir: dir.clone() };
    let mut map = BTreeMap::new();
    let redb = data_dir.join("library.redb");
    if redb.is_file() {
        let target = dir.join("library.redb");
        match db {
            Some(db) => db.snapshot_to(&target)?,
            None => {
                std::fs::copy(&redb, &target)?;
            }
        }
        map.insert("library.redb".to_owned(), target);
    }
    let stats = data_dir.join("library.stats.sqlite");
    if stats.is_file() {
        let target = dir.join("library.stats.sqlite");
        match db {
            Some(db) => db.statistics.snapshot_to(&target)?,
            None => {
                std::fs::copy(&stats, &target)?;
            }
        }
        map.insert("library.stats.sqlite".to_owned(), target);
    }
    Ok((guard, map))
}

struct ExportReport {
    path: PathBuf,
    bytes: u64,
    files: usize,
    sha256: String,
    elapsed_ms: u128,
}

fn export_blocking(
    db: Option<&Db>,
    data_dir: &Path,
    options: ExportOptions,
    target: &Path,
    jobs: &DataPackageJobs,
) -> Result<ExportReport, String> {
    let started = Instant::now();
    let cancel = || jobs.cancelled();

    jobs.update(|p| {
        p.phase = "scan".into();
        p.current = "正在统计要打包的文件…".into();
    });
    let scan = scan_for_export(data_dir, options)?;
    let (guard, snapshots) = snapshot_databases(db, data_dir).map_err(|e| e.to_string())?;

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("无法创建输出目录：{e}"))?;
    }
    let (time, date) = dos_time();
    let mut archive = ZipWriter::create(target, time, date).map_err(|e| e.to_string())?;

    jobs.update(|p| {
        p.phase = "write".into();
        p.total = scan.files.len();
        p.done = 0;
        p.bytes_total = scan.bytes;
        p.bytes_done = 0;
    });

    let mut files = Vec::with_capacity(scan.files.len());
    let mut written = 0u64;
    for entry in &scan.files {
        if cancel() {
            return Err("已取消".into());
        }
        jobs.update(|p| p.current = entry.rel.clone());
        let method = method_for(&entry.rel);
        let source = snapshots.get(&entry.rel).unwrap_or(&entry.abs);
        let digest = archive
            .add_file(&format!("{DATA_PREFIX}{}", entry.rel), source, method, &cancel)
            .map_err(|e| e.to_string())?;
        files.push(ManifestFile {
            path: format!("{DATA_PREFIX}{}", entry.rel),
            bytes: digest.size,
            sha256: hex(&digest.sha256),
            method: method_name(method).into(),
        });
        written += digest.size;
        jobs.update(|p| {
            p.done += 1;
            p.bytes_done = written;
        });
    }
    for dir in &scan.empty_dirs {
        archive
            .add_dir(&format!("{DATA_PREFIX}{dir}"))
            .map_err(|e| e.to_string())?;
    }

    if cancel() {
        return Err("已取消".into());
    }
    jobs.update(|p| {
        p.phase = "manifest".into();
        p.current = "正在写入清单…".into();
    });
    let total_bytes: u64 = files.iter().map(|f| f.bytes).sum();
    let mut manifest = Manifest {
        schema: SCHEMA,
        product: PRODUCT.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        created: display_time(),
        created_unix: unix_now(),
        total_bytes,
        included: Included {
            scenes: options.include_scenes,
            decrypted: options.include_decrypted,
        },
        excluded: vec!["data/webview".into()],
        transient: vec![
            "data/library.stats.sqlite-wal".into(),
            "data/library.stats.sqlite-shm".into(),
        ],
        source: Source {
            data_dir: data_dir.to_string_lossy().into(),
        },
        files,
        sha256: String::new(),
    };
    manifest.sha256 = manifest_digest(&manifest);
    let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    archive
        .add_bytes(MANIFEST, &bytes, DEFLATE)
        .map_err(|e| e.to_string())?;
    let archive_bytes = archive.finish().map_err(|e| e.to_string())?;

    jobs.update(|p| {
        p.phase = "hash".into();
        p.current = "正在计算资料包校验值…".into();
        p.done = p.total;
        p.bytes_done = p.bytes_total;
    });
    let digest = sha256_file(target, &cancel)?;
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::fs::write(
        target.with_extension("zip.sha256"),
        sidecar_text(&digest, &file_name),
    )
    .map_err(|e| format!("无法写入校验文件：{e}"))?;
    drop(guard);

    Ok(ExportReport {
        path: target.to_path_buf(),
        bytes: archive_bytes,
        files: manifest.files.len(),
        sha256: digest,
        elapsed_ms: started.elapsed().as_millis(),
    })
}

// ---------------------------------------------------------------------------
// 恢复：校验 / 解包到暂存 / 启动时换目录
// ---------------------------------------------------------------------------

fn clean_component(part: &str) -> bool {
    if part.is_empty() || part == "." || part == ".." {
        return false;
    }
    if part.ends_with('.') || part.ends_with(' ') || part.chars().any(char::is_control) {
        return false;
    }
    let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7"
            | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8"
            | "LPT9"
    )
}

/// 包内路径只允许 `manifest.json` 或 `data/...`，且每段都得是普通文件名。
fn safe_entry(name: &str) -> bool {
    if name.len() > 1024 || name.contains('\\') || name.contains(':') || name.starts_with('/') {
        return false;
    }
    let relative = match name.strip_prefix(DATA_PREFIX) {
        Some(rest) => rest,
        None => return name == MANIFEST,
    };
    let relative = relative.trim_end_matches('/');
    !relative.is_empty()
        && relative.split('/').count() <= 40
        && relative.split('/').all(clean_component)
}

#[derive(Debug)]
struct ImportPlan {
    staging: PathBuf,
    manifest: Manifest,
    archive_bytes: u64,
}

fn stage_import(
    archive: &Path,
    data_dir: &Path,
    jobs: &DataPackageJobs,
) -> Result<ImportPlan, String> {
    let cancel = || jobs.cancelled();
    let size = std::fs::metadata(archive)
        .map_err(|e| format!("无法读取资料包：{e}"))?
        .len();
    if size > ARCHIVE_LIMIT {
        return Err("资料包超过 64 GB，请分批导出".into());
    }
    jobs.update(|p| {
        p.phase = "verify".into();
        p.current = "正在校验清单…".into();
        p.bytes_total = size;
    });
    let mut reader = ZipReader::open(archive).map_err(|e| e.to_string())?;

    let manifest_bytes = reader
        .read_all(MANIFEST, MANIFEST_LIMIT)
        .map_err(|e| e.to_string())?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("清单不是有效的 JSON：{e}"))?;
    if manifest.schema != SCHEMA || manifest.product != PRODUCT {
        return Err("这不是 Sonora 资料包".into());
    }
    if manifest.files.len() > 200_000 {
        return Err("清单文件数量异常".into());
    }
    let actual = manifest_digest(&manifest);
    if manifest.sha256.is_empty() || !manifest.sha256.eq_ignore_ascii_case(&actual) {
        return Err("清单校验失败，文件可能被改写".into());
    }
    let declared: u64 = manifest.files.iter().map(|f| f.bytes).sum();
    if declared != manifest.total_bytes {
        return Err("清单体积与文件明细不一致".into());
    }
    if declared > ARCHIVE_LIMIT || manifest.files.iter().any(|f| f.bytes > ARCHIVE_LIMIT) {
        return Err("资料包解压体积超出限制".into());
    }

    // 包内只允许清单与 data/ 下的文件；清单里的每个文件都必须真实存在。
    let mut entries: BTreeMap<String, zip::Entry> = BTreeMap::new();
    let mut dirs = BTreeSet::new();
    for entry in reader.entries() {
        if !safe_entry(&entry.name) {
            return Err(format!("资料包包含非法路径：{}", entry.name));
        }
        if entry.is_dir {
            dirs.insert(entry.name.clone());
            continue;
        }
        if entry.name == MANIFEST {
            continue;
        }
        let key = entry.name.to_ascii_lowercase();
        if entries.insert(key, entry.clone()).is_some() {
            return Err(format!("资料包包含重复路径：{}", entry.name));
        }
    }
    let mut manifest_paths = BTreeSet::new();
    for file in &manifest.files {
        if !safe_entry(&file.path) || file.path == MANIFEST {
            return Err(format!("清单包含非法路径：{}", file.path));
        }
        let key = file.path.to_ascii_lowercase();
        if !manifest_paths.insert(key.clone()) {
            return Err(format!("清单包含重复路径：{}", file.path));
        }
        if !entries.contains_key(&key) {
            return Err(format!("资料包缺少清单中的文件：{}", file.path));
        }
    }
    if entries.keys().any(|key| !manifest_paths.contains(key)) {
        return Err("资料包包含清单以外的文件".into());
    }

    let total = manifest.files.len();
    jobs.update(|p| {
        p.total = total;
        p.done = 0;
        p.bytes_done = 0;
    });
    let mut verified = 0u64;
    for file in &manifest.files {
        if cancel() {
            return Err("已取消".into());
        }
        jobs.update(|p| p.current = file.path.clone());
        let entry = entries
            .get(&file.path.to_ascii_lowercase())
            .ok_or_else(|| format!("资料包缺少 {}", file.path))?
            .clone();
        let digest = reader.sha256(&entry).map_err(|e| e.to_string())?;
        if !hex(&digest).eq_ignore_ascii_case(&file.sha256) || entry.size != file.bytes {
            return Err(format!("文件校验失败：{}", file.path));
        }
        verified += entry.size;
        jobs.update(|p| {
            p.done += 1;
            p.bytes_done = verified;
        });
    }

    // 校验通过后才建暂存目录，任何失败都不会动现有 data。
    let parent = data_dir
        .parent()
        .ok_or_else(|| "数据目录缺少上级目录，无法暂存".to_owned())?;
    let staging = parent.join(format!("{STAGING_PREFIX}{}", crate::util::new_id()));
    std::fs::create_dir_all(&staging).map_err(|e| format!("无法创建暂存目录：{e}"))?;
    let cleanup = |staging: &Path| {
        let _ = std::fs::remove_dir_all(staging);
    };

    jobs.update(|p| {
        p.phase = "extract".into();
        p.done = 0;
        p.bytes_done = 0;
        p.current.clear();
    });
    let mut extracted = 0u64;
    let result = (|| -> Result<(), String> {
        for file in &manifest.files {
            if cancel() {
                return Err("已取消".into());
            }
            jobs.update(|p| p.current = file.path.clone());
            let entry = entries
                .get(&file.path.to_ascii_lowercase())
                .ok_or_else(|| format!("资料包缺少 {}", file.path))?
                .clone();
            let relative = file.path.trim_start_matches(DATA_PREFIX);
            let target = staging.join("data").join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            if !is_within(&target, &staging.join("data")) {
                return Err(format!("拒绝越界路径：{}", file.path));
            }
            reader
                .extract_to(&entry, &target)
                .map_err(|e| e.to_string())?;
            extracted += entry.size;
            jobs.update(|p| {
                p.done += 1;
                p.bytes_done = extracted;
            });
        }
        for dir in &dirs {
            let relative = dir.trim_start_matches(DATA_PREFIX).trim_end_matches('/');
            if relative.is_empty() {
                continue;
            }
            let target = staging
                .join("data")
                .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            if !is_within(&target, &staging.join("data")) {
                return Err(format!("拒绝越界路径：{dir}"));
            }
            std::fs::create_dir_all(&target).map_err(|e| format!("无法创建目录：{e}"))?;
        }

        // 必需文件复查：空资料包允许没有曲库，但只要有 redb 就必须能认出魔数，
        // 且统计库必须在场（恢复后一切从这份数据起步）。
        let restored = staging.join("data");
        let redb = restored.join("library.redb");
        if redb.is_file() {
            use std::io::Read;
            let mut head = [0u8; 4];
            std::fs::File::open(&redb)
                .and_then(|mut f| f.read_exact(&mut head))
                .map_err(|e| format!("无法读取恢复后的曲库：{e}"))?;
            if &head != b"redb" {
                return Err("恢复后的曲库不是有效的 redb 文件".into());
            }
            if !restored.join("library.stats.sqlite").is_file() {
                return Err("资料包缺少 library.stats.sqlite，无法恢复统计".into());
            }
        }
        Ok(())
    })();

    if let Err(error) = result {
        cleanup(&staging);
        return Err(error);
    }
    Ok(ImportPlan {
        staging,
        manifest,
        archive_bytes: size,
    })
}

/// 写下「下次启动完成替换」的标记。先写临时文件再改名，避免半截 JSON。
fn schedule_restore(data_dir: &Path, archive: &Path, plan: &ImportPlan) -> Result<PendingRestore, String> {
    let parent = data_dir
        .parent()
        .ok_or_else(|| "数据目录缺少上级目录，无法安排恢复".to_owned())?;
    let pending = PendingRestore {
        schema: SCHEMA,
        target: data_dir.to_string_lossy().into(),
        staging: plan.staging.to_string_lossy().into(),
        before: unique_dir(parent, &format!("data.before-restore-{}", stamp()))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("data.before-restore-{}", stamp())),
        created: display_time(),
        package: archive.to_string_lossy().into(),
        files: plan.manifest.files.len(),
        bytes: plan.manifest.total_bytes,
        source: plan.manifest.source.data_dir.clone(),
        attempts: 0,
    };
    let marker = parent.join(PENDING_FILE);
    // 同一目标已有待办时，先丢掉它的暂存：那份数据马上就会被这次的新包取代。
    if let Ok(bytes) = std::fs::read(&marker) {
        if let Ok(old) = serde_json::from_slice::<PendingRestore>(&bytes) {
            if same_path(data_dir, &old.target) && old.staging != pending.staging {
                let _ = std::fs::remove_dir_all(&old.staging);
            }
        }
    }
    let temp = marker.with_extension("json.tmp");
    std::fs::write(&temp, serde_json::to_vec_pretty(&pending).map_err(|e| e.to_string())?)
        .map_err(|e| format!("无法写入恢复待办：{e}"))?;
    std::fs::rename(&temp, &marker).map_err(|e| format!("无法写入恢复待办：{e}"))?;
    Ok(pending)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingRestore {
    schema: u32,
    target: String,
    staging: String,
    before: String,
    created: String,
    package: String,
    files: usize,
    bytes: u64,
    source: String,
    #[serde(default)]
    attempts: u32,
}

fn marker_path(data_dir: &Path) -> Option<PathBuf> {
    data_dir.parent().map(|p| p.join(PENDING_FILE))
}

fn result_path(data_dir: &Path) -> Option<PathBuf> {
    data_dir.parent().map(|p| p.join(RESULT_FILE))
}

fn write_result(data_dir: &Path, result: &serde_json::Value) {
    if let Some(path) = result_path(data_dir) {
        let _ = std::fs::write(
            path,
            serde_json::to_vec_pretty(result).unwrap_or_else(|_| b"{}".to_vec()),
        );
    }
}

fn same_path(a: &Path, b: &str) -> bool {
    let normalize = |p: &str| {
        p.replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    normalize(&a.to_string_lossy()) == normalize(b)
}

fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let mut candidate = parent.join(name);
    let mut index = 2;
    while candidate.exists() {
        candidate = parent.join(format!("{name}-{index}"));
        index += 1;
    }
    candidate
}

#[derive(Clone, Debug)]
pub struct Restored {
    pub source: String,
    pub files: usize,
}

/// 同一条 data 目录同一时刻只允许一个进程执行换目录。
///
/// 单实例插件要到 builder 里才生效，而恢复必须在 WebView2 之前完成，中间有一段
/// 空窗：用户连点两次图标时，第二个进程会去改正在被第一个进程占用的 data，
/// rename 必然失败，还会白白消耗一次重试。这里用按路径命名的文件锁补上这段。
///
/// 返回 `Some` 表示拿到执行权，句柄要活到进程结束（锁由系统在退出时释放）。
pub fn claim_restore_slot(data_dir: &Path) -> Option<std::fs::File> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data_dir.to_string_lossy().to_lowercase().hash(&mut hasher);
    let path = std::env::temp_dir().join(format!("sonora-data-{:016x}.lock", hasher.finish()));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// 启动时（打开数据库之前）应用待办恢复。
/// 返回已完成的恢复信息，供打开数据库后重写绝对路径。
pub fn apply_pending(data_dir: &Path) -> Option<Restored> {
    let marker = marker_path(data_dir)?;
    if !marker.is_file() {
        cleanup_stale_staging(data_dir);
        return None;
    }
    let mut pending: PendingRestore = match std::fs::read(&marker)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(pending) => pending,
        None => {
            let _ = std::fs::remove_file(&marker);
            return None;
        }
    };
    if pending.schema != SCHEMA || !same_path(data_dir, &pending.target) {
        return None;
    }
    let staging = PathBuf::from(&pending.staging);
    let staged_data = staging.join("data");
    let parent = data_dir.parent()?;
    if !staged_data.is_dir() {
        // 两个 rename 都完成了，只是没来得及删标记：这就是恢复成功，
        // 不能报失败——否则重启后路径重写也会被跳过。
        let before = parent.join(&pending.before);
        if data_dir.is_dir() && before.is_dir() {
            let _ = std::fs::remove_file(&marker);
            write_result(
                data_dir,
                &serde_json::json!({
                    "ok": true,
                    "at": display_time(),
                    "package": pending.package,
                    "before": before.to_string_lossy(),
                    "files": pending.files,
                    "bytes": pending.bytes,
                    "relocated": 0,
                }),
            );
            return Some(Restored {
                source: pending.source,
                files: pending.files,
            });
        }
        let _ = std::fs::remove_file(&marker);
        write_result(
            data_dir,
            &serde_json::json!({
                "ok": false,
                "at": display_time(),
                "error": "暂存目录已不存在，恢复未执行",
            }),
        );
        return None;
    }

    let mut previous = None;
    let applied = (|| -> Result<(), String> {
        if data_dir.exists() {
            let before = unique_dir(parent, &pending.before);
            std::fs::rename(data_dir, &before).map_err(|e| {
                format!(
                    "无法把现有数据目录改名为 {}：{e}",
                    before.file_name().unwrap_or_default().to_string_lossy()
                )
            })?;
            previous = Some(before.clone());
            if let Err(error) = std::fs::rename(&staged_data, data_dir) {
                // 整份回滚：旧 data 必须回到原位，不能让用户丢资料。
                let rollback = std::fs::rename(&before, data_dir);
                return Err(match rollback {
                    Ok(()) => format!("无法把恢复的数据放到 data：{error}"),
                    Err(_) => format!(
                        "无法把恢复的数据放到 data：{error}；旧 data 在 {}，请手动改回 data",
                        before.display()
                    ),
                });
            }
        } else {
            std::fs::rename(&staged_data, data_dir)
                .map_err(|e| format!("无法把恢复的数据放到 data：{e}"))?;
        }
        Ok(())
    })();

    if let Err(error) = applied {
        // 失败就给三次机会：下次启动再试，避免永久卡在循环里。
        pending.attempts += 1;
        if pending.attempts >= 3 {
            let _ = std::fs::remove_file(&marker);
        } else if let Ok(bytes) = serde_json::to_vec_pretty(&pending) {
            let _ = std::fs::write(&marker, bytes);
        }
        write_result(
            data_dir,
            &serde_json::json!({"ok": false, "at": display_time(), "error": error}),
        );
        return None;
    }

    let _ = std::fs::remove_file(&marker);
    let _ = std::fs::remove_dir_all(&staging);
    write_result(
        data_dir,
        &serde_json::json!({
            "ok": true,
            "at": display_time(),
            "package": pending.package,
            "before": previous.map(|path| path.to_string_lossy().into_owned()),
            "files": pending.files,
            "bytes": pending.bytes,
            "relocated": 0,
        }),
    );
    Some(Restored {
        source: pending.source,
        files: pending.files,
    })
}

/// 没有待办时清掉一周前的暂存目录：它们是整份资料副本，不该无限期占盘。
fn cleanup_stale_staging(data_dir: &Path) {
    let Some(parent) = data_dir.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(STAGING_PREFIX) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| now.duration_since(time).ok())
            .is_some_and(|age| age.as_secs() > 7 * 86_400);
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// 打开数据库后立刻把包里的旧绝对路径映射到当前 data 根，复用发布流程那套实现。
pub fn relocate_after_restore(db: &Db, data_dir: &Path, restored: &Restored) {
    if restored.source.trim().is_empty() {
        return;
    }
    let mappings = vec![(restored.source.clone(), data_dir.to_string_lossy().into_owned())];
    let mut relocated = 0usize;
    match db.relocate_release_paths(&mappings) {
        Ok(count) => relocated += count,
        Err(error) => eprintln!("恢复后重写曲库路径失败：{error}"),
    }
    let mut json_files = 0usize;
    if let Err(error) = crate::release_profile::migrate_json(data_dir, &mappings, &mut json_files) {
        eprintln!("恢复后重写 JSON 路径失败：{error}");
    }
    if let Some(path) = result_path(data_dir) {
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                value["relocated"] = serde_json::json!(relocated + json_files);
                let _ = std::fs::write(&path, serde_json::to_vec_pretty(&value).unwrap());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tauri 命令
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn data_package_info(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let data_dir = app.state::<AppState>().data_dir.clone();
    let last = result_path(&data_dir)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    // 整个便携目录被复制走时，标记里的 target 还是旧位置；那种待办不会执行，
    // 也不该在这里显示成"恢复已就绪"。
    let pending = marker_path(&data_dir)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(|value| {
            value
                .get("target")
                .and_then(|target| target.as_str())
                .is_some_and(|target| same_path(&data_dir, target))
        });
    tauri::async_runtime::spawn_blocking(move || {
        let stats = tree_stats(&data_dir)?;
        let bytes_of = |name: &str| -> u64 {
            stats["rows"]
                .as_array()
                .and_then(|rows| {
                    rows.iter()
                        .find(|row| {
                            row["name"]
                                .as_str()
                                .is_some_and(|n| n.eq_ignore_ascii_case(name))
                        })
                        .and_then(|row| row["bytes"].as_u64())
                })
                .unwrap_or(0)
        };
        let scenes = bytes_of("scenes");
        let decrypted = bytes_of("decrypted");
        let total = stats["totalBytes"].as_u64().unwrap_or(0);
        let core = total.saturating_sub(scenes).saturating_sub(decrypted);
        // 粗估：按 60 MB/s 读盘 + 压缩 + 复算校验值。
        let seconds = |bytes: u64| (bytes as f64 / 60.0 / 1024.0 / 1024.0).ceil() as u64;
        Ok(serde_json::json!({
            "data_dir": data_dir,
            "rows": stats["rows"],
            "total_bytes": total,
            "total_files": stats["totalFiles"],
            "core": { "bytes": core },
            "scenes": { "bytes": scenes },
            "decrypted": { "bytes": decrypted },
            "estimates": {
                "core": core,
                "with_scenes": core + scenes,
                "with_decrypted": core + decrypted,
                "all": total,
            },
            "estimate_seconds": {
                "core": seconds(core),
                "with_scenes": seconds(core + scenes),
                "with_decrypted": seconds(core + decrypted),
                "all": seconds(total),
            },
            "excluded": ["data/webview", "data/library.stats.sqlite-wal", "data/library.stats.sqlite-shm"],
            "last_restore": last,
            "pending": pending,
        }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn export_data_package(
    app: tauri::AppHandle,
    jobs: State<'_, DataPackageJobs>,
    options: ExportOptions,
    purpose: Option<String>,
) -> Result<serde_json::Value, String> {
    let jobs = jobs.inner().clone();
    if jobs.active() {
        return Err("已有资料包任务在进行".into());
    }
    ensure_idle(&app)?;
    let state = app.state::<AppState>();
    let data_dir = state.data_dir.clone();
    // 阻塞线程只需要数据库连接与数据目录，别把整个 AppState 搬过去。
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::DATA_PACKAGE);
    let pick = tauri::async_runtime::spawn_blocking({
        let default_name = default_package_name();
        let db = db.clone();
        move || {
            let path = crate::dialog_dirs::dialog(&db, &purpose)
                .set_title("导出 Sonora 资料包")
                .set_file_name(&default_name)
                .add_filter("Sonora 资料包", &["zip"])
                .save_file()?;
            crate::dialog_dirs::remember(&db, &purpose, &path);
            Some(path)
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(target) = pick else {
        return Ok(serde_json::json!({"cancelled": true}));
    };
    if is_within(&target, &data_dir) {
        return Err("资料包不能保存到 data 目录里，请选其它位置".into());
    }
    ensure_idle(&app)?;
    jobs.begin("export")?;
    let worker = jobs.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let jobs = worker;
        let result = export_blocking(Some(&db), &data_dir, options, &target, &jobs);
        if let Err(error) = &result {
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::remove_file(target.with_extension("zip.sha256"));
            if jobs.cancelled() || error == "已取消" {
                jobs.finish(serde_json::json!({"cancelled": true}));
                return Ok(serde_json::json!({"cancelled": true}));
            }
            return Err(fail_with(&jobs, error));
        }
        let report = result.unwrap();
        jobs.finish(serde_json::json!({
            "cancelled": false,
            "path": report.path,
            "bytes": report.bytes,
            "files": report.files,
            "sha256": report.sha256,
            "elapsed_ms": report.elapsed_ms as u64,
        }));
        Ok(serde_json::json!({
            "cancelled": false,
            "path": report.path,
            "bytes": report.bytes,
            "files": report.files,
            "sha256": report.sha256,
            "elapsed_ms": report.elapsed_ms as u64,
        }))
    })
    .await
    .unwrap_or_else(|error| Err(fail_with(&jobs, format!("导出线程意外结束：{error}"))))
}

#[tauri::command]
pub async fn import_data_package(
    app: tauri::AppHandle,
    jobs: State<'_, DataPackageJobs>,
    purpose: Option<String>,
) -> Result<serde_json::Value, String> {
    let jobs = jobs.inner().clone();
    if jobs.active() {
        return Err("已有资料包任务在进行".into());
    }
    ensure_idle(&app)?;
    let state = app.state::<AppState>();
    let data_dir = state.data_dir.clone();
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::DATA_PACKAGE);
    let pick = tauri::async_runtime::spawn_blocking(move || {
        let path = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("选择 Sonora 资料包")
            .add_filter("Sonora 资料包", &["zip"])
            .pick_file()?;
        crate::dialog_dirs::remember(&db, &purpose, &path);
        Some(path)
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(archive) = pick else {
        return Ok(serde_json::json!({"cancelled": true}));
    };
    ensure_idle(&app)?;
    jobs.begin("import")?;
    let data = data_dir.clone();
    let worker = jobs.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let jobs = worker;
        let plan = match stage_import(&archive, &data, &jobs) {
            Ok(plan) => plan,
            Err(error) => {
                if jobs.cancelled() || error == "已取消" {
                    jobs.finish(serde_json::json!({"cancelled": true}));
                    return Ok(serde_json::json!({"cancelled": true}));
                }
                return Err(fail_with(&jobs, error));
            }
        };
        let pending = match schedule_restore(&data, &archive, &plan) {
            Ok(pending) => pending,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&plan.staging);
                return Err(fail_with(&jobs, error));
            }
        };
        let summary = serde_json::json!({
            "cancelled": false,
            "pending": true,
            "restart_required": true,
            "package": archive.to_string_lossy(),
            "before": pending.before,
            "files": plan.manifest.files.len(),
            "bytes": plan.manifest.total_bytes,
            "archive_bytes": plan.archive_bytes,
            "created": plan.manifest.created,
            "version": plan.manifest.version,
            "included": plan.manifest.included,
            "source": plan.manifest.source.data_dir,
        });
        jobs.finish(summary.clone());
        Ok(summary)
    })
    .await
    .unwrap_or_else(|error| Err(fail_with(&jobs, format!("恢复线程意外结束：{error}"))))
}

#[tauri::command]
pub fn data_package_progress(jobs: State<'_, DataPackageJobs>) -> PackageProgress {
    jobs.snapshot()
}

#[tauri::command]
pub fn cancel_data_package(jobs: State<'_, DataPackageJobs>) {
    jobs.cancel();
}

#[tauri::command]
pub fn open_data_dir(app: tauri::AppHandle) -> Result<(), String> {
    let dir = app.state::<AppState>().data_dir.clone();
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(&dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开数据目录：{e}"))
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(&dir)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开数据目录：{e}"))
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
