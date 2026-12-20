//! 通用工具函数
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 生成 UUID v4 格式的随机 ID（时间 + 计数器混合，避免引入 rand 依赖）
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = now_unix() as u64;
    let pid = std::process::id() as u64;
    let mut x = t
        .wrapping_mul(0x9E3779B97F4A7C15)
        .wrapping_add(pid.wrapping_mul(0xBF58476D1CE4E5B9))
        .wrapping_add(n.wrapping_mul(0x94D049BB133111EB));
    // xorshift64* 混淆
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D049BB133111EB);
    x ^= x >> 31;
    let a = (x >> 32) as u32;
    let b = x as u32;
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        a,
        (b >> 16) & 0xffff,
        b & 0x0fff,
        (a & 0x3fff) | 0x8000,
        ((a as u64) << 32) | b as u64 & 0xffff_ffff_ffff
    )
}

/// 规范化路径为稳定 ID（小写 + 反斜杠统一 + 去尾部斜杠）。
/// Windows 规范化路径带 `\\?\` / `\\?\UNC\` 前缀，指向同一文件，必须折算后才能与
/// 数据库中保存的普通拼写互相匹配。
pub fn path_id(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/UNC/") {
        s = format!("//{rest}");
    } else if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    s.trim_end_matches('/').to_lowercase()
}

/// 支持的音频文件扩展名（小写，不含点）
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "wav", "aiff", "aif", "ogg", "oga", "opus", "wma", "ape", "dsf",
    "dff", "mp2", "mp1", "caf", "wv", "mpc", "tta", "mka", "webm", "m4b", "aifc", "adts", "ac3",
    "eac3", "dts", "amr", "au", "snd", "tak", "ra", "spx",
];

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| AUDIO_EXTENSIONS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false)
}

/// 根据扩展名推断可读的格式名
pub fn format_name(path: &Path) -> String {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .as_deref()
    {
        Some("mp3") => "MP3",
        Some("mp2") => "MP2",
        Some("mp1") => "MP1",
        Some("flac") => "FLAC",
        Some("m4a") => "AAC",
        Some("aac") => "AAC",
        Some("wav") => "WAV",
        Some("aiff") | Some("aif") => "AIFF",
        Some("ogg") | Some("oga") => "OGG Vorbis",
        Some("opus") => "Opus",
        Some("wma") => "WMA",
        Some("ape") => "APE",
        Some("dsf") => "DSD (DSF)",
        Some("dff") => "DSD (DFF)",
        Some("wv") => "WavPack",
        Some("mpc") => "Musepack",
        Some("tta") => "True Audio",
        Some("caf") => "CAF",
        Some("mka") => "Matroska Audio",
        Some("webm") => "WebM Audio",
        Some("m4b") => "M4B",
        Some("aifc") => "AIFF-C",
        Some("adts") => "AAC ADTS",
        Some("ac3") => "AC-3",
        Some("eac3") => "E-AC-3",
        Some("dts") => "DTS",
        Some("amr") => "AMR",
        Some("au") | Some("snd") => "AU",
        Some("tak") => "TAK",
        Some("ra") => "RealAudio",
        Some("spx") => "Speex",
        _ => "Unknown",
    }
    .to_string()
}

/// 当前是否具备该格式的播放解码能力（symphonia + 自研 DSD）
pub fn is_supported_format(path: &Path) -> bool {
    if !is_audio_file(path) {
        return false;
    }
    if crate::media_compat::executable().is_some() {
        return true;
    }
    !matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .as_deref(),
        Some(
            "ape"
                | "wma"
                | "wv"
                | "mpc"
                | "tta"
                | "opus"
                | "m4b"
                | "aifc"
                | "adts"
                | "ac3"
                | "eac3"
                | "dts"
                | "amr"
                | "au"
                | "snd"
                | "tak"
                | "ra"
                | "spx"
        )
    )
}

/// 简单的稳定字符串哈希（FNV-1a），用于生成缓存文件名
pub fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 收集目录下所有音频文件（限制深度防呆）
pub fn collect_audio_files(dir: &Path, max_depth: u32) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0u32)];
    while let Some((d, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&d) {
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
            } else if ft.is_file() && is_audio_file(&p) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// 收集目录下所有 CUE 分轨描述文件（限制深度防呆）
pub fn collect_cue_files(dir: &Path, max_depth: u32) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0u32)];
    while let Some((d, depth)) = stack.pop() {
        let entries = match std::fs::read_dir(&d) {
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
            } else if ft.is_file()
                && p.extension()
                    .map(|e| e.to_string_lossy().to_lowercase() == "cue")
                    .unwrap_or(false)
            {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod path_id_tests {
    use super::path_id;
    use std::path::Path;

    #[test]
    fn windows_path_keys_ignore_case_separators_and_extended_prefix() {
        assert_eq!(path_id(Path::new(r"D:\音乐\Song01.FLAC")), path_id(Path::new(r"\\?\D:\音乐\song01.flac")));
        assert_eq!(path_id(Path::new(r"\\?\UNC\server\share\a.mp3")), path_id(Path::new(r"\\SERVER\share\a.mp3")));
        assert_eq!(path_id(Path::new("/home/u/A.flac")), "/home/u/a.flac");
        assert_ne!(path_id(Path::new("/home/u/a.flac")), path_id(Path::new("/home/u/b.flac")));
    }
}

/// 把文件或目录移入回收站（Windows SHFileOperationW + FOF_ALLOWUNDO）。
/// 失败必须返回错误：清理类操作绝不静默退化为永久删除。
#[cfg(target_os = "windows")]
pub fn recycle(path: &Path) -> crate::error::AppResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };
    if !path.exists() {
        return Err(crate::error::AppError::NotFound(format!(
            "文件不存在: {}",
            path.display()
        )));
    }
    // pFrom 是双 NUL 结尾的多路径列表
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.push(0);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: Default::default(),
        wFunc: 3, // FO_DELETE
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        pTo: windows::core::PCWSTR::null(),
        // FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        fAnyOperationsAborted: Default::default(),
        hNameMappings: Default::default(),
        lpszProgressTitle: windows::core::PCWSTR::null(),
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(crate::error::AppError::Other(format!(
            "移入回收站失败（代码 {code}）：{}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn recycle(_path: &Path) -> crate::error::AppResult<()> {
    Err(crate::error::AppError::Other("当前平台不支持回收站删除".into()))
}

/// 回收目录名（`<目录>/.trash/<时间戳>/`），资料包导出与体积统计都会跳过。
pub fn trash_stamp() -> String {
    format!("{}", now_unix())
}

/// 把文件或目录改名进指定回收目录（`<bin>/<原名>`，重名自动加序号）。
/// 不真正删除，只是换个位置——用于应用自己的维护动作，免得把系统回收站塞满。
pub fn stash(bin: &Path, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(bin).map_err(|e| format!("无法创建回收目录：{e}"))?;
    let name = path
        .file_name()
        .map(|name| name.to_owned())
        .ok_or_else(|| "路径无效".to_string())?;
    let mut target = bin.join(&name);
    let mut suffix = 2;
    while target.exists() {
        target = bin.join(format!("{}-{suffix}", name.to_string_lossy()));
        suffix += 1;
    }
    std::fs::rename(path, &target).map_err(|e| format!("无法移入 {}：{e}", bin.display()))
}

/// 清理缓存时统一的"丢弃"动作：优先移入系统回收站；回收站不可用
/// （U 盘、网络盘、被策略禁用）时退回 `data/.trash/<时间>/` 改名。
/// 两条路都不真正删除数据，只是换个位置，用户仍可找回。
pub fn discard(data_dir: &Path, path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    if recycle(path).is_ok() {
        return Ok(());
    }
    stash(&data_dir.join(".trash").join(trash_stamp()), path)
}
