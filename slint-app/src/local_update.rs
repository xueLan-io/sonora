//! 本地更新包：选择 → 解压到暂存 → 逐文件校验清单 → 备份资料 → 原位替换。
//!
//! 口径与 src-tauri/src/local_update.rs 一致：
//! - 更新包只允许 `sonora-update.json` + `payload/**`，路径逐段校验；
//! - 清单（schema=1 / product=Sonora / platform=windows-x86_64）与版本门槛同源；
//! - 每个文件比 size + sha256，且 payload 里不许有清单外的文件；
//! - 安装前把 data 整份备份到 `.sonora-backups/<id>/data`，替换失败按「已装/已移」顺序回退；
//! - 只允许在便携目录（portable.flag 存在）里原地更新。
//!
//! 解压走本 crate 的 `update_zip`（自己实现的 ZIP 读取、逐条目 CRC 校验），
//! 不经过任何 shell；重启新版用 ShellExecuteW 打开固定路径的 Sonora.exe，
//! 命令行里不含任何外部输入。

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::update_zip::ZipReader;

/// 当前可执行文件名（Slint 壳 = Sonora-Slint.exe，Tauri 壳 = Sonora.exe）。
/// 更新包清单、运行时白名单与重启目标全部跟随它，不再硬编码 Sonora.exe
/// ——否则 Slint 更新包永远过不了校验（P0 修复）。
pub fn exe_file_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "Sonora-Slint.exe".into())
}

/// 运行时根清单：静态目录/文件 + 当前可执行文件名。
pub fn runtime_roots() -> Vec<String> {
    let mut roots: Vec<String> = RUNTIME.iter().map(|s| s.to_string()).collect();
    roots.insert(0, exe_file_name());
    roots
}

pub const RUNTIME: &[&str] = &[
    "portable.flag",
    "qkkdecrypt",
    "qkkdecrypt-source.zip",
    "docs",
    "使用说明.txt",
    "licenses",
    "media",
    "THIRD-PARTY-NOTICES.md",
];

const MAX_ARCHIVE_ENTRIES: usize = 8000;
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SINGLE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

#[derive(serde::Deserialize, Clone, Debug)]
pub struct UpdateFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(serde::Deserialize, Clone, Debug)]
pub struct Manifest {
    pub schema: u32,
    pub product: String,
    pub platform: String,
    pub version: String,
    pub min_version: String,
    pub notes: String,
    pub files: Vec<UpdateFile>,
    #[serde(default)]
    pub dev: bool,
}

/// 选好并校验过的更新包（暂存目录 + 清单）。
#[derive(Clone, Debug)]
pub struct Prepared {
    pub stage: PathBuf,
    pub manifest: Manifest,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        // 取消选择 / 校验失败 / 安装完成都清暂存；目录已不在时忽略错误。
        let _ = fs::remove_dir_all(&self.stage);
    }
}

/// 包里一份清单的摘要（设置页预览行用）。
#[derive(Clone, Debug, Default)]
pub struct Preview {
    pub version: String,
    pub current: String,
    pub notes: String,
    pub files: usize,
    pub bytes: u64,
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub fn hash(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path).map_err(err)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let read = file.read(&mut buffer).map_err(err)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 三段数字版本号（与 Tauri 壳同一解析规则）。带预发布后缀的版本
/// （如 Slint 壳的 `0.8.0-slint.1`）取主版本三段参与比较——后缀不参与，
/// 但 `0.8.0-slint.1 < 0.8.1` 的比较依旧成立（P0 修复：旧解析直接报错）。
fn version(value: &str) -> Result<[u64; 3], String> {
    let core = value.split(['-', '+']).next().unwrap_or(value);
    let parts = core
        .split('.')
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "更新包版本号无效")?;
    if parts.len() < 3 {
        return Err("版本号应为三段数字".into());
    }
    Ok([parts[0], parts[1], parts[2]])
}

/// 包内相对路径是否安全（不许反斜杠/盘符/`..`/保留名/控制字符）。
fn safe_relative(value: &str) -> bool {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    !value.is_empty()
        && value.len() <= 220
        && !value.contains(['\\', ':'])
        && !value.starts_with('/')
        && value.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|c| c.is_control())
                && !RESERVED.contains(
                    &part
                        .split('.')
                        .next()
                        .unwrap_or("")
                        .to_ascii_uppercase()
                        .as_str(),
                )
        })
}

/// 递归拒绝链接（Windows 重解析点 + 符号链接）。
pub fn no_links(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(err)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(format!("拒绝链接路径：{}", path.display()));
        }
    }
    if meta.file_type().is_symlink() {
        return Err("拒绝符号链接".into());
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(err)? {
            no_links(&entry.map_err(err)?.path())?;
        }
    }
    Ok(())
}

fn count_files(root: &Path) -> Result<usize, String> {
    let mut count = 0;
    for entry in fs::read_dir(root).map_err(err)? {
        let path = entry.map_err(err)?.path();
        count += if path.is_dir() { count_files(&path)? } else { 1 };
    }
    Ok(count)
}

/// 校验暂存目录：清单 + 每个文件的 size/sha256 + 不许有清单外的文件。
pub fn verify(
    stage: &Path,
    current: &str,
    on_progress: &dyn Fn(usize, usize, &str),
) -> Result<Manifest, String> {
    no_links(stage)?;
    let bytes = fs::read(stage.join("sonora-update.json")).map_err(err)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("更新清单过大".into());
    }
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(err)?;
    if manifest.schema != 1
        || manifest.product != "Sonora"
        || manifest.platform != "windows-x86_64"
    {
        return Err("产品或平台不匹配，需要 Sonora Windows x64 更新包".into());
    }
    if !manifest.dev && version(&manifest.version)? <= version(current)? {
        return Err("只能安装比当前版本更新的包".into());
    }
    if version(&manifest.min_version)? > version(current)? {
        return Err(format!(
            "此包至少需要 {}，请先升级中间版本",
            manifest.min_version
        ));
    }
    if manifest.files.is_empty() || manifest.files.len() > MAX_ARCHIVE_ENTRIES {
        return Err("更新清单为空或过大".into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    let checked = manifest.files.len();
    let runtime = runtime_roots();
    let exe_lower = exe_file_name().to_ascii_lowercase();
    for (index, file) in manifest.files.iter().enumerate() {
        let root = file.path.split('/').next().unwrap_or("");
        if !safe_relative(&file.path)
            || !runtime.iter().any(|r| r.eq_ignore_ascii_case(root))
            || !seen.insert(file.path.to_ascii_lowercase())
        {
            return Err(format!("更新包含重复路径或非程序文件：{}", file.path));
        }
        let path = stage.join("payload").join(&file.path);
        let meta = fs::metadata(&path).map_err(err)?;
        total = total.checked_add(meta.len()).ok_or("更新包过大")?;
        on_progress(index + 1, checked, &file.path);
        if !meta.is_file()
            || meta.len() != file.size
            || total > MAX_TOTAL_BYTES
            || hash(&path)? != file.sha256
        {
            return Err(format!("更新文件校验失败：{}", file.path));
        }
    }
    if !seen.contains(exe_lower.as_str()) || !seen.contains("portable.flag") {
        return Err(format!("更新包缺少主程序（{}）或便携标识", exe_file_name()));
    }
    if count_files(&stage.join("payload"))? != manifest.files.len() {
        return Err("更新包存在清单以外的文件".into());
    }
    Ok(manifest)
}

/// 解压更新包到暂存目录：先整体审计条目名/体积，再逐条落盘（CRC 逐条校验）。
pub fn extract(archive: &Path, stage: &Path) -> Result<(), String> {
    let mut reader = ZipReader::open(archive).map_err(err)?;
    if reader.entries().len() > MAX_ARCHIVE_ENTRIES {
        return Err("更新包文件过多".into());
    }
    // 第一遍：只审计，不落盘
    let mut seen = std::collections::HashSet::new();
    let mut total = 0u64;
    let entries: Vec<_> = reader.entries().to_vec();
    for entry in &entries {
        let name = entry.name.trim_end_matches('/');
        if !safe_relative(name) {
            return Err(format!("更新包含非法路径：{}", entry.name));
        }
        if name != "sonora-update.json" && !name.starts_with("payload/") {
            return Err("这不是声屿专用更新包".into());
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err("更新包含重复路径".into());
        }
        if entry.size > MAX_SINGLE_BYTES {
            return Err("更新包单文件超出限制".into());
        }
        total = total.checked_add(entry.size).ok_or("更新包体积超出限制")?;
        if total > MAX_TOTAL_BYTES {
            return Err("更新包解压体积超出限制".into());
        }
    }
    if !seen.contains("sonora-update.json") {
        return Err("这不是声屿专用更新包（缺少更新清单）".into());
    }
    // 第二遍：建目录 + 落盘
    fs::create_dir_all(stage).map_err(err)?;
    for entry in &entries {
        if entry.is_dir {
            fs::create_dir_all(stage.join(entry.name.trim_end_matches('/'))).map_err(err)?;
            continue;
        }
        let target = stage.join(entry.name.trim_end_matches('/'));
        reader.extract_to(entry, &target).map_err(err)?;
    }
    Ok(())
}

/// 选包 + 解压 + 校验（一次只留一份 prepared）。
pub fn prepare(archive: &Path, current: &str) -> Result<Prepared, String> {
    let stage = std::env::temp_dir().join(format!(
        "sonora-slint-update-{}",
        sonora_core::util::new_id()
    ));
    if let Err(error) = extract(archive, &stage) {
        let _ = fs::remove_dir_all(&stage);
        return Err(error);
    }
    match verify(&stage, current, &|_, _, _| {}) {
        Ok(manifest) => Ok(Prepared { stage, manifest }),
        Err(error) => {
            let _ = fs::remove_dir_all(&stage);
            Err(error)
        }
    }
}

impl Prepared {
    pub fn preview(&self, current: &str) -> Preview {
        Preview {
            version: self.manifest.version.clone(),
            current: current.to_string(),
            notes: self.manifest.notes.clone(),
            files: self.manifest.files.len(),
            bytes: self.manifest.files.iter().map(|f| f.size).sum(),
        }
    }
}

/// 便携目录：程序所在目录且有 portable.flag。
pub fn portable_target() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(err)?;
    let dir = exe.parent().ok_or("程序目录缺失")?.to_owned();
    if !dir.join("portable.flag").is_file() {
        return Err("本地更新需要完整便携目录，请先解压便携包".into());
    }
    Ok(dir)
}

fn copy_tree(source: &Path, target: &Path) -> Result<(), String> {
    no_links(source)?;
    if source.is_dir() {
        fs::create_dir_all(target).map_err(err)?;
        for entry in fs::read_dir(source).map_err(err)? {
            let path = entry.map_err(err)?.path();
            copy_tree(&path, &target.join(path.file_name().ok_or("文件名缺失")?))?;
        }
    } else {
        fs::copy(source, target).map_err(err)?;
        if hash(source)? != hash(target)? {
            return Err("备份/复制校验失败".into());
        }
    }
    Ok(())
}

/// 备份资料 + 替换程序文件；失败按「已装/已移」顺序回退。
pub fn install(
    prepared: &Prepared,
    on_progress: &dyn Fn(&str, usize, usize, &str),
) -> Result<PathBuf, String> {
    let target = portable_target()?;
    for root in runtime_roots() {
        let path = target.join(&root);
        if path.exists() {
            no_links(&path)?;
        }
    }
    let manifest = &prepared.manifest;
    let id = sonora_core::util::new_id();
    let backup_root = target.join(".sonora-backups");
    if backup_root.exists() {
        no_links(&backup_root)?;
    } else {
        fs::create_dir_all(&backup_root).map_err(err)?;
    }
    let backup = backup_root.join(&id);
    fs::create_dir_all(&backup).map_err(err)?;
    let runtime = backup.join("runtime");
    fs::create_dir_all(&runtime).map_err(err)?;

    // 1) 备份 data
    if target.join("data").is_dir() {
        let files = count_files(&target.join("data"))?;
        on_progress("backup", 0, files, "正在备份资料");
        copy_tree(&target.join("data"), &backup.join("data"))?;
        on_progress(
            "backup",
            files,
            files,
            &format!("资料已备份（{files} 个文件）"),
        );
    }

    // 2) 把新版程序文件摊到 .sonora-next-<id>
    let next = target.join(format!(".sonora-next-{id}"));
    fs::create_dir_all(&next).map_err(err)?;
    let runtime_roots = runtime_roots();
    let roots: Vec<&String> = runtime_roots
        .iter()
        .filter(|root| prepared.stage.join("payload").join(root).exists())
        .collect();
    let payload_files = manifest.files.len();
    on_progress("replace", 0, payload_files, "正在准备新版程序文件");
    for root in &roots {
        copy_tree(&prepared.stage.join("payload").join(root), &next.join(root))?;
    }

    // 3) 原地替换（失败整体回退）
    let mut moved: Vec<&str> = Vec::new();
    let mut installed: Vec<&str> = Vec::new();
    let transaction = (|| -> Result<(), String> {
        for (index, root) in roots.iter().enumerate() {
            let path = target.join(root);
            if path.exists() {
                fs::rename(&path, runtime.join(root)).map_err(err)?;
                moved.push(root);
            }
            on_progress(
                "replace",
                payload_files,
                payload_files,
                &format!("替换程序文件 · {root}（{}/{}）", index + 1, roots.len()),
            );
            fs::rename(next.join(root), &path).map_err(err)?;
            installed.push(root);
        }
        Ok(())
    })();
    if let Err(error) = transaction {
        on_progress("rollback", 0, 0, "替换失败，正在回退");
        let mut failures = Vec::new();
        for root in installed.iter().rev() {
            let path = target.join(root);
            let result = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(e) = result {
                failures.push(e.to_string());
            }
        }
        for root in moved.iter().rev() {
            if let Err(e) = fs::rename(runtime.join(root), target.join(root)) {
                failures.push(e.to_string());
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

/// 拉起新版：ShellExecuteW 打开便携目录里当前壳的可执行文件（路径来自 portable_target 校验）。
#[cfg(windows)]
pub fn restart(target: &Path, updated: bool) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    let wide = |value: &std::ffi::OsStr| -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    };
    let exe = target.join(exe_file_name());
    if !exe.is_file() {
        return;
    }
    let file = wide(exe.as_os_str());
    let params: Vec<u16> = if updated { wide(std::ffi::OsStr::new("--sonora-updated")) } else { vec![0] };
    let dir = wide(target.as_os_str());
    const SW_SHOWNORMAL: i32 = 1;
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            file.as_ptr(),
            params.as_ptr(),
            dir.as_ptr(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
pub fn restart(_target: &Path, _updated: bool) {}