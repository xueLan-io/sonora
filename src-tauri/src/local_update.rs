//! Offline update packages. Only named runtime roots are replaceable; data stays in place.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{Manager, State};

pub const RUNTIME: &[&str] = &[
    "Sonora.exe",
    "portable.flag",
    "qkkdecrypt",
    "qkkdecrypt-source.zip",
    "docs",
    "使用说明.txt",
    "licenses",
    "media",
    "THIRD-PARTY-NOTICES.md",
];
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct UpdateFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Manifest {
    pub schema: u32,
    pub product: String,
    pub platform: String,
    pub version: String,
    pub min_version: String,
    pub notes: String,
    pub files: Vec<UpdateFile>,
}
#[derive(Serialize, Deserialize)]
pub struct Job {
    pub target: PathBuf,
    pub stage: PathBuf,
    pub parent_pid: u32,
    pub version: String,
}
pub struct Prepared {
    stage: PathBuf,
    manifest: Manifest,
}
#[derive(Default)]
pub struct Updates(pub Mutex<Option<Prepared>>);
impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.stage);
    }
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn hash(path: &Path) -> Result<String, String> {
    let mut f = fs::File::open(path).map_err(err)?;
    let mut h = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf).map_err(err)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn version(value: &str) -> Result<[u64; 3], String> {
    let n = value
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "更新包版本号无效")?;
    n.try_into().map_err(|_| "版本号应为三段数字".into())
}
fn safe_relative(value: &str) -> bool {
    !value.is_empty()
        && !value.contains(['\\', ':'])
        && value.split('/').all(|p| {
            !p.is_empty()
                && p != "."
                && p != ".."
                && !p.ends_with(['.', ' '])
                && !p.chars().any(|c| c.is_control())
                && ![
                    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6",
                    "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7",
                    "LPT8", "LPT9",
                ]
                .contains(
                    &p.split('.')
                        .next()
                        .unwrap_or("")
                        .to_ascii_uppercase()
                        .as_str(),
                )
        })
}
pub fn no_links(path: &Path) -> Result<(), String> {
    let m = fs::symlink_metadata(path).map_err(err)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(format!("拒绝链接路径：{}", path.display()));
        }
    }
    if m.file_type().is_symlink() {
        return Err("拒绝符号链接".into());
    }
    if m.is_dir() {
        for entry in fs::read_dir(path).map_err(err)? {
            no_links(&entry.map_err(err)?.path())?;
        }
    }
    Ok(())
}
fn count_files(root: &Path) -> Result<usize, String> {
    let mut n = 0;
    for entry in fs::read_dir(root).map_err(err)? {
        let p = entry.map_err(err)?.path();
        n += if p.is_dir() { count_files(&p)? } else { 1 };
    }
    Ok(n)
}
pub fn verify(stage: &Path, current: &str) -> Result<Manifest, String> {
    no_links(stage)?;
    let bytes = fs::read(stage.join("sonora-update.json")).map_err(err)?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("更新清单过大".into());
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(err)?;
    if manifest.schema != 1 || manifest.product != "Sonora" || manifest.platform != "windows-x86_64"
    {
        return Err("产品或平台不匹配，需要 Sonora Windows x64 更新包".into());
    }
    if version(&manifest.version)? <= version(current)? {
        return Err("只能安装比当前版本更新的包".into());
    }
    if version(&manifest.min_version)? > version(current)? {
        return Err(format!(
            "此包至少需要 {}，请先升级中间版本",
            manifest.min_version
        ));
    }
    if manifest.files.is_empty() || manifest.files.len() > 8000 {
        return Err("更新清单为空或过大".into());
    }
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for file in &manifest.files {
        let root = file.path.split('/').next().unwrap_or("");
        if !safe_relative(&file.path)
            || !RUNTIME.contains(&root)
            || !seen.insert(file.path.to_ascii_lowercase())
        {
            return Err(format!("更新包含重复路径或非程序文件：{}", file.path));
        }
        let path = stage.join("payload").join(&file.path);
        let m = fs::metadata(&path).map_err(err)?;
        total = total.checked_add(m.len()).ok_or("更新包过大")?;
        if !m.is_file()
            || m.len() != file.size
            || total > 2 * 1024 * 1024 * 1024
            || hash(&path)? != file.sha256
        {
            return Err(format!("更新文件校验失败：{}", file.path));
        }
    }
    if !seen.contains("sonora.exe") || !seen.contains("portable.flag") {
        return Err("更新包缺少主程序或便携标识".into());
    }
    if count_files(&stage.join("payload"))? != manifest.files.len() {
        return Err("更新包存在清单以外的文件".into());
    }
    Ok(manifest)
}
pub fn extract(archive: &Path, stage: &Path) -> Result<(), String> {
    fs::create_dir(stage).map_err(err)?;
    let script = stage.join("extract.ps1");
    fs::write(
        &script,
        format!("\u{feff}{}", include_str!("update_extract.ps1")),
    )
    .map_err(err)?;
    let mut command = std::process::Command::new("powershell.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let result = command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script)
        .arg("-Archive")
        .arg(archive)
        .arg("-Destination")
        .arg(stage)
        .output()
        .map_err(err)?;
    fs::remove_file(script).map_err(err)?;
    if !result.status.success() {
        return Err(format!(
            "更新包无法解压或含不安全内容：{}",
            String::from_utf8_lossy(&result.stderr)
                .chars()
                .take(500)
                .collect::<String>()
        ));
    }
    Ok(())
}

#[tauri::command]
pub async fn inspect_local_update(
    updates: State<'_, Updates>,
) -> Result<Option<serde_json::Value>, String> {
    // Keep a single prepared package. Cancellation deliberately invalidates the previous selection.
    {
        let mut state = updates.0.lock().map_err(err)?;
        *state = None;
    }
    let prepared = tauri::async_runtime::spawn_blocking(|| {
        let Some(path) = rfd::FileDialog::new()
            .set_title("选择 Sonora 本地更新包")
            .add_filter("Sonora 更新包", &["zip"])
            .pick_file()
        else {
            return Ok(None);
        };
        let stage = std::env::temp_dir().join(format!("sonora-update-{}", crate::util::new_id()));
        if let Err(error) = extract(&path, &stage) {
            let _ = fs::remove_dir_all(&stage);
            return Err(error);
        }
        match verify(&stage, env!("CARGO_PKG_VERSION")) {
            Ok(manifest) => Ok(Some(Prepared { stage, manifest })),
            Err(error) => {
                let _ = fs::remove_dir_all(stage);
                Err(error)
            }
        }
    })
    .await
    .map_err(err)??;
    let preview=prepared.as_ref().map(|p|serde_json::json!({"version":p.manifest.version,"notes":p.manifest.notes,"files":p.manifest.files.len(),"bytes":p.manifest.files.iter().map(|f|f.size).sum::<u64>(),"current":env!("CARGO_PKG_VERSION")}));
    *updates.0.lock().map_err(err)? = prepared;
    Ok(preview)
}
fn portable_target() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(err)?;
    let dir = exe.parent().ok_or("程序目录缺失")?.to_owned();
    if !dir.join("portable.flag").is_file() {
        return Err("本地更新需要完整便携目录，请先解压便携包".into());
    }
    Ok(dir)
}
#[tauri::command]
pub fn local_update_status() -> Result<serde_json::Value, String> {
    let exe = std::env::current_exe().map_err(err)?;
    let root = exe.parent().ok_or("程序目录缺失")?;
    let report = fs::read(root.join(".sonora-update-result.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    Ok(
        serde_json::json!({"version":env!("CARGO_PKG_VERSION"),"portable":root.join("portable.flag").is_file(),"directory":root,"result":report}),
    )
}
#[tauri::command]
pub fn install_local_update(
    app: tauri::AppHandle,
    updates: State<'_, Updates>,
) -> Result<(), String> {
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
        .map_err(err)?
        .active
    {
        return Err("请先等待音乐扫描完成".into());
    }
    let target = portable_target()?;
    let mut state = updates.0.lock().map_err(err)?;
    let p = state.as_ref().ok_or("请先选择并校验更新包")?;
    verify(&p.stage, env!("CARGO_PKG_VERSION"))?;
    for root in RUNTIME {
        let path = target.join(root);
        if path.exists() {
            no_links(&path)?
        }
    }
    let helper = p.stage.join("SonoraUpdate.exe");
    fs::copy(std::env::current_exe().map_err(err)?, &helper).map_err(err)?;
    let job = Job {
        target,
        stage: p.stage.clone(),
        parent_pid: std::process::id(),
        version: p.manifest.version.clone(),
    };
    let job_path = p.stage.join("job.json");
    fs::write(&job_path, serde_json::to_vec(&job).map_err(err)?).map_err(err)?;
    let mut command = std::process::Command::new(helper);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
        .arg("--apply-update")
        .arg(job_path)
        .spawn()
        .map_err(err)?;
    // The detached helper owns stage now. It will remain as recovery evidence if it fails.
    if let Some(prepared) = state.take() {
        std::mem::forget(prepared)
    }
    crate::system_controls::exit(&app);
    Ok(())
}

fn copy_tree(source: &Path, target: &Path) -> Result<(), String> {
    no_links(source)?;
    if source.is_dir() {
        fs::create_dir_all(target).map_err(err)?;
        for entry in fs::read_dir(source).map_err(err)? {
            let p = entry.map_err(err)?.path();
            copy_tree(&p, &target.join(p.file_name().ok_or("文件名缺失")?))?
        }
    } else {
        fs::copy(source, target).map_err(err)?;
        if hash(source)? != hash(target)? {
            return Err("备份/复制校验失败".into());
        }
    }
    Ok(())
}
#[cfg(windows)]
fn wait_parent(pid: u32) -> Result<(), String> {
    // Open the old process once, so PID reuse cannot make us wait for an unrelated process.
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn WaitForSingleObject(h: *mut std::ffi::c_void, ms: u32) -> u32;
        fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
    }
    unsafe {
        let h = OpenProcess(0x00100000, 0, pid);
        if h.is_null() {
            return Ok(());
        }
        let status = WaitForSingleObject(h, 60000);
        CloseHandle(h);
        if status != 0 {
            return Err("旧版未退出，更新未执行".into());
        }
    }
    Ok(())
}

pub fn apply(job: &Job, simulate_failure: bool) -> Result<PathBuf, String> {
    let target = &job.target;
    if !target.is_absolute()
        || !target.join("portable.flag").is_file()
        || !target.join("Sonora.exe").is_file()
    {
        return Err("目标不是有效便携目录".into());
    }
    // Check every ancestor without recursing into unrelated personal folders.
    for ancestor in target.ancestors() {
        let m = fs::symlink_metadata(ancestor).map_err(err)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                return Err("便携路径含链接，无法原地更新".into());
            }
        }
        if m.file_type().is_symlink() {
            return Err("便携路径含符号链接".into());
        }
    }
    let manifest = verify(&job.stage, env!("CARGO_PKG_VERSION"))?;
    if manifest.version != job.version {
        return Err("更新版本发生变化".into());
    }
    let id = crate::util::new_id();
    let backup_root = target.join(".sonora-backups");
    if backup_root.exists() {
        no_links(&backup_root)?
    } else {
        fs::create_dir(&backup_root).map_err(err)?
    }
    let backup = backup_root.join(&id);
    fs::create_dir(&backup).map_err(err)?;
    let runtime = backup.join("runtime");
    fs::create_dir(&runtime).map_err(err)?;
    if target.join("data").exists() {
        copy_tree(&target.join("data"), &backup.join("data"))?
    }
    let next = target.join(format!(".sonora-next-{id}"));
    fs::create_dir(&next).map_err(err)?;
    let roots: Vec<_> = RUNTIME
        .iter()
        .filter(|r| job.stage.join("payload").join(r).exists())
        .copied()
        .collect();
    for root in &roots {
        copy_tree(&job.stage.join("payload").join(root), &next.join(root))?;
        let path = target.join(root);
        if path.exists() {
            no_links(&path)?
        }
    }
    let mut moved = Vec::new();
    let mut installed = Vec::new();
    let transaction = (|| {
        for root in &roots {
            let path = target.join(root);
            if path.exists() {
                fs::rename(&path, runtime.join(root)).map_err(err)?;
                moved.push(*root);
            }
            if simulate_failure && !installed.is_empty() {
                return Err("模拟文件占用".into());
            }
            fs::rename(next.join(root), &path).map_err(err)?;
            installed.push(*root);
        }
        Ok::<_, String>(())
    })();
    if let Err(error) = transaction {
        let mut failures = Vec::new();
        for root in installed.iter().rev() {
            let p = target.join(root);
            let result = if p.is_dir() {
                fs::remove_dir_all(&p)
            } else {
                fs::remove_file(&p)
            };
            if let Err(e) = result {
                failures.push(e.to_string())
            }
        }
        for root in moved.iter().rev() {
            if let Err(e) = fs::rename(runtime.join(root), target.join(root)) {
                failures.push(e.to_string())
            }
        }
        if !failures.is_empty() {
            return Err(format!(
                "更新失败：{error}；回退需手动恢复 {}：{}",
                backup.display(),
                failures.join("；")
            ));
        }
        return Err(format!(
            "更新失败，程序已回退：{error}。资料保留，备份：{}",
            backup.display()
        ));
    }
    let _ = fs::remove_dir(&next);
    Ok(backup)
}

fn restart(target: &Path, updated: bool) -> Result<std::process::Child, String> {
    let mut command = std::process::Command::new(target.join("Sonora.exe"));
    command.current_dir(target);
    if updated {
        command.arg("--sonora-updated");
    }
    command
        .env_remove("SONORA_DATA_DIR")
        .env_remove("WEBVIEW2_USER_DATA_FOLDER")
        .env_remove("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.spawn().map_err(err)
}
fn rollback_installed(job: &Job, backup: &Path) -> Result<(), String> {
    no_links(backup)?;
    let failed = backup.join("failed-runtime");
    fs::create_dir(&failed).map_err(err)?;
    for root in RUNTIME
        .iter()
        .filter(|r| job.stage.join("payload").join(r).exists())
    {
        let path = job.target.join(root);
        if path.exists() {
            no_links(&path)?;
            fs::rename(&path, failed.join(root)).map_err(err)?;
        }
        let old = backup.join("runtime").join(root);
        if old.exists() {
            fs::rename(&old, &path).map_err(err)?;
        }
    }
    if backup.join("data").is_dir() {
        let data = job.target.join("data");
        if data.exists() {
            no_links(&data)?;
            fs::rename(&data, backup.join("failed-data")).map_err(err)?;
        }
        copy_tree(&backup.join("data"), &data)?;
    }
    Ok(())
}
pub fn startup_ready() {
    if !std::env::args_os().any(|a| a == "--sonora-updated") {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = exe.parent() {
            let path = root.join(".sonora-update-ready.json");
            if path.exists() && no_links(&path).is_err() {
                return;
            }
            let _ = fs::write(
                path,
                serde_json::json!({"pid":std::process::id(),"version":env!("CARGO_PKG_VERSION")})
                    .to_string(),
            );
        }
    }
}
pub fn helper(job_path: &Path) -> Result<(), String> {
    let job: Job = serde_json::from_slice(&fs::read(job_path).map_err(err)?).map_err(err)?;
    #[cfg(windows)]
    wait_parent(job.parent_pid)?;
    // WebView children may release profile files slightly later than the main process.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let mut result = apply(&job, false);
    if let Ok(backup) = &result {
        let backup = backup.clone();
        let ready = job.target.join(".sonora-update-ready.json");
        if ready.exists() {
            no_links(&ready)?;
            fs::remove_file(&ready).map_err(err)?;
        }
        let started: Result<(), String> = (|| {
            let mut child = restart(&job.target, true)?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                if child.try_wait().map_err(err)?.is_some() {
                    return Err("新版启动时退出".into());
                }
                if let Ok(bytes) = fs::read(&ready) {
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        if v["pid"].as_u64() == Some(child.id() as u64)
                            && v["version"].as_str() == Some(&job.version)
                        {
                            return Ok(());
                        }
                    }
                }
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    return Err("新版未完成启动检查".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        })();
        if let Err(error) = started {
            // An early exit can leave WebView profile handles alive briefly too.
            std::thread::sleep(std::time::Duration::from_millis(1500));
            result = match rollback_installed(&job, &backup) {
                Ok(()) => Err(format!(
                    "{error}，程序与资料已回退。备份：{}",
                    backup.display()
                )),
                Err(rollback) => Err(format!(
                    "{error}；回退需手动恢复 {}：{rollback}",
                    backup.display()
                )),
            };
        }
    }
    let report = match &result {
        Ok(backup) => serde_json::json!({"ok":true,"version":job.version,"backup":backup}),
        Err(error) => serde_json::json!({"ok":false,"error":error}),
    };
    fs::write(
        job.target.join(".sonora-update-result.json"),
        serde_json::to_vec_pretty(&report).map_err(err)?,
    )
    .map_err(err)?;
    if result.is_err() {
        restart(&job.target, false)?;
    }
    result.map(|_| ())
}

#[cfg(test)]
#[path = "local_update_tests.rs"]
mod tests;
