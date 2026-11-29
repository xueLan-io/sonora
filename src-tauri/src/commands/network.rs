//! 网络与扩展命令：DLNA 投送、SMB/NFS 网络共享挂载。
//!
//! 安全约束：SMB/NFS 凭据只从环境变量读取（变量名在设置中配置），
//! 不在源码、设置文件或前端保存任何凭据字面量。

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use tauri::State;

use crate::commands::credential_from_env;
use crate::dlnacast::{self, CastServer, Renderer};
use crate::error::{AppError, AppResult};
use crate::state::{AppState, MountInfo, Settings};
use crate::util;

/// 音频扩展名 -> MIME（DLNA protocolInfo 用）
fn mime_for(path: &std::path::Path) -> String {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .as_deref()
    {
        Some("mp3") | Some("mp2") | Some("mp1") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        Some("ogg") | Some("oga") => "audio/ogg",
        Some("opus") => "audio/ogg",
        Some("m4a") | Some("aac") => "audio/mp4",
        Some("aiff") | Some("aif") => "audio/aiff",
        Some("dsf") | Some("dff") => "audio/x-dsd",
        Some("wma") => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// 发现局域网内的 DLNA 渲染器（电视/音箱等）
#[tauri::command]
pub async fn dlna_discover(timeout_ms: Option<u64>) -> AppResult<Vec<Renderer>> {
    tauri::async_runtime::spawn_blocking(move || dlnacast::discover(timeout_ms.unwrap_or(3000)))
        .await
        .map_err(|e| AppError::Other(e.to_string()))
}

/// 投送当前曲目到指定渲染器
#[tauri::command]
pub async fn dlna_cast(
    state: State<'_, AppState>,
    id: String,
    renderer_id: String,
) -> AppResult<String> {
    // redb 读 + SSDP 发现 + SOAP 都是秒级阻塞操作，不得占用 tokio worker：
    // 整块移入阻塞线程（与 dlna_discover 同一模式）。
    let db = state.db.clone();
    let rid = renderer_id.clone();
    let (track, path, renderer) = tauri::async_runtime::spawn_blocking(move || {
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound(format!("曲目不存在: {id}")))?;
        let path = PathBuf::from(&track.path);
        if !path.exists() {
            return Err(AppError::NotFound(format!("文件不存在: {}", track.path)));
        }
        let Some(renderer) = dlnacast::discover(3000).into_iter().find(|r| r.id == rid) else {
            return Err(AppError::NotFound(format!("未找到渲染器: {rid}")));
        };
        Ok((track, path, renderer))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    let mime = mime_for(&path);
    let url = {
        let mut server = state
            .cast
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        server.register(&track.id, path.clone(), &mime)
    };
    let cast_url = url.clone();
    let cast_title = track.title.clone();
    let active_renderer = renderer.clone();
    tauri::async_runtime::spawn_blocking(move || {
        dlnacast::cast(&renderer, &cast_url, &cast_title)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    let (reply, _) = std::sync::mpsc::channel();
    state.engine.send(crate::audio::EngineCommand::Experience {
        action: "owner-on".into(),
        keys: vec![],
        before: Some("投送".into()),
        number: None,
        reply,
    });
    state
        .engine
        .send(crate::audio::EngineCommand::ExternalPlay(track.id.clone()));
    // 记住当前投送目标
    {
        let mut active = state
            .active_cast
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        *active = Some((active_renderer, url));
    }
    Ok(track.title)
}

/// 停止投送
#[tauri::command]
pub async fn dlna_stop(state: State<'_, AppState>) -> AppResult<()> {
    let renderer = {
        let active = state
            .active_cast
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        active.as_ref().map(|(r, _)| r.clone())
    };
    if let Some(renderer) = renderer {
        // SOAP 最长阻塞 connect 5s + read 5s，必须在阻塞线程上执行，
        // 否则设备离线时 UI 会被同步命令冻结约 10 秒。
        tauri::async_runtime::spawn_blocking(move || dlnacast::stop(&renderer))
            .await
            .map_err(|e| AppError::Other(e.to_string()))??;
        let mut active = state
            .active_cast
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        *active = None;
    }
    let (reply, _) = std::sync::mpsc::channel();
    state.engine.send(crate::audio::EngineCommand::Experience {
        action: "owner-off".into(),
        keys: vec![],
        before: Some("投送".into()),
        number: None,
        reply,
    });
    Ok(())
}

/// 暂停投送
#[tauri::command]
pub async fn dlna_pause(state: State<'_, AppState>) -> AppResult<()> {
    let renderer = {
        let active = state
            .active_cast
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        active.as_ref().map(|(r, _)| r.clone())
    };
    if let Some(renderer) = renderer {
        tauri::async_runtime::spawn_blocking(move || dlnacast::pause(&renderer))
            .await
            .map_err(|e| AppError::Other(e.to_string()))??;
    }
    Ok(())
}

/// 恢复投送
#[tauri::command]
pub async fn dlna_resume(state: State<'_, AppState>) -> AppResult<()> {
    let renderer = {
        let active = state
            .active_cast
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        active.as_ref().map(|(r, _)| r.clone())
    };
    if let Some(renderer) = renderer {
        tauri::async_runtime::spawn_blocking(move || dlnacast::resume(&renderer))
            .await
            .map_err(|e| AppError::Other(e.to_string()))??;
    }
    Ok(())
}

/// 渲染器音量（0-100）
#[tauri::command]
pub async fn dlna_set_volume(state: State<'_, AppState>, volume: u8) -> AppResult<()> {
    let renderer = {
        let active = state
            .active_cast
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        active.as_ref().map(|(r, _)| r.clone())
    };
    if let Some(renderer) = renderer {
        tauri::async_runtime::spawn_blocking(move || dlnacast::set_volume(&renderer, volume.min(100)))
            .await
            .map_err(|e| AppError::Other(e.to_string()))??;
    }
    Ok(())
}

/// 本机局域网 IP（排查投送问题时展示）
#[tauri::command]
pub fn lan_ip() -> Option<String> {
    dlnacast::lan_ip()
}

/// 当前 CastServer 端口
#[tauri::command]
pub fn cast_server_port(state: State<'_, AppState>) -> AppResult<u16> {
    let server = state
        .cast
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(server.port())
}

// ---------- SMB / NFS 挂载 ----------

/// 规范化共享路径：接受 `\\server\share`、`//server/share`、`server:/export`(NFS)
fn normalize_share(share: &str) -> AppResult<(String, bool)> {
    let s = share.trim();
    if s.is_empty() {
        return Err(AppError::Invalid("共享路径不能为空".into()));
    }
    // NFS 形式 server:/export
    if s.contains(':') && !s.starts_with("\\\\") && !s.starts_with("//") {
        let path = PathBuf::from(s);
        if path.components().count() >= 2 {
            return Ok((s.replace('/', "\\").to_string(), true));
        }
        return Err(AppError::Invalid("NFS 路径应形如 server:/export".into()));
    }
    let normalized = s.replace('/', "\\");
    let unc = normalized.trim_start_matches('\\').to_string();
    if unc.split('\\').count() < 2 {
        return Err(AppError::Invalid("SMB 路径应形如 \\\\server\\share".into()));
    }
    Ok((format!("\\\\{unc}"), false))
}

/// 挂载 SMB 共享（Windows: net use；其他平台: mount -t cifs）。
/// 凭据从环境变量读取：设置中的 `smb_user_env` / `smb_pass_env` 指定变量名。
#[tauri::command]
pub async fn mount_smb(state: State<'_, AppState>, share: String) -> AppResult<MountInfo> {
    let (unc, is_nfs) = normalize_share(&share)?;
    let settings = Settings::load(&state.db);
    let user = credential_from_env(&settings.smb_user_env);
    let pass = credential_from_env(&settings.smb_pass_env);
    let mount_root = state.mounts_dir.clone();

    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        {
            let _ = &mount_root;
            if is_nfs {
                return Err(AppError::Invalid(
                    "Windows 未内置 NFS 客户端，请改用 SMB 共享".into(),
                ));
            }
            mount_smb_windows(&unc, user.as_deref(), pass.as_deref())
        }
        #[cfg(not(target_os = "windows"))]
        {
            mount_posix(&unc, is_nfs, &mount_root, user.as_deref(), pass.as_deref())
        }
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[cfg(target_os = "windows")]
fn mount_smb_windows(unc: &str, user: Option<&str>, pass: Option<&str>) -> AppResult<MountInfo> {
    // 找一个空闲盘符（从 Z 向下）
    let mut letter = None;
    for c in (b'A'..=b'Z').rev() {
        let drive = format!("{}:", c as char);
        if !std::path::Path::new(&drive).exists() {
            letter = Some(drive);
            break;
        }
    }
    let Some(drive) = letter else {
        return Err(AppError::Other("没有可用的盘符".into()));
    };
    let mut cmd = Command::new("net");
    cmd.arg("use").arg(&drive).arg(unc).arg("/persistent:no");
    if let (Some(u), Some(p)) = (user, pass) {
        cmd.arg(format!("/user:{u}")).arg(p);
    } else if user.is_some() {
        cmd.arg("/user:*"); // 交互式提示（不传入字面量凭据）
    }
    let output = cmd
        .output()
        .map_err(|e| AppError::Io(format!("执行 net use 失败: {e}")))?;
    if !output.status.success() {
        let msg = String::from_utf8_lossy(&output.stderr).to_string();
        let out = String::from_utf8_lossy(&output.stdout).to_string();
        return Err(AppError::Io(format!(
            "挂载失败: {}{}",
            msg.trim(),
            out.trim()
        )));
    }
    Ok(MountInfo {
        share: unc.to_string(),
        mount_point: drive.clone(),
        kind: "smb".into(),
    })
}

#[cfg(not(target_os = "windows"))]
fn mount_posix(
    unc: &str,
    is_nfs: bool,
    mount_root: &std::path::Path,
    user: Option<&str>,
    pass: Option<&str>,
) -> AppResult<MountInfo> {
    let name: String = unc
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let mount_point = mount_root.join(name);
    std::fs::create_dir_all(&mount_point).map_err(AppError::Io)?;
    let mut cmd = Command::new("mount");
    if is_nfs {
        cmd.arg("-t").arg("nfs").arg(unc).arg(&mount_point);
    } else {
        cmd.arg("-t").arg("cifs").arg(unc).arg(&mount_point);
        if let (Some(u), Some(p)) = (user, pass) {
            cmd.arg("-o").arg(format!("username={u},password={p}"));
        } else if let Some(u) = user {
            cmd.arg("-o").arg(format!("username={u}"));
        }
    }
    let output = cmd
        .output()
        .map_err(|e| AppError::Io(format!("执行 mount 失败: {e}")))?;
    if !output.status.success() {
        let msg = String::from_utf8_lossy(&output.stderr).to_string();
        return Err(AppError::Io(format!("挂载失败: {}", msg.trim())));
    }
    Ok(MountInfo {
        share: unc.to_string(),
        mount_point: mount_point.to_string_lossy().to_string(),
        kind: if is_nfs { "nfs".into() } else { "smb".into() },
    })
}

/// 卸载
#[tauri::command]
pub async fn unmount_share(mount_point: String) -> AppResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        {
            let output = Command::new("net")
                .arg("use")
                .arg(&mount_point)
                .arg("/delete")
                .arg("/y")
                .output()
                .map_err(|e| AppError::Io(format!("执行 net use 失败: {e}")))?;
            if !output.status.success() {
                let msg = String::from_utf8_lossy(&output.stderr).to_string();
                return Err(AppError::Io(format!("卸载失败: {}", msg.trim())));
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let output = Command::new("umount")
                .arg(&mount_point)
                .output()
                .map_err(|e| AppError::Io(format!("执行 umount 失败: {e}")))?;
            if !output.status.success() {
                let msg = String::from_utf8_lossy(&output.stderr).to_string();
                return Err(AppError::Io(format!("卸载失败: {}", msg.trim())));
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 挂载后扫描其中的音乐（把挂载点当普通文件夹扫入资料库）
#[tauri::command]
pub async fn scan_mount(
    state: State<'_, AppState>,
    mount_point: String,
) -> AppResult<crate::library::ScanResult> {
    let dir = PathBuf::from(&mount_point);
    if !dir.is_dir() {
        return Err(AppError::Invalid(format!("目录不存在: {mount_point}")));
    }
    let db = state.db.clone();
    let covers = state.covers_dir.clone();
    let data = state.data_dir.clone();
    let progress = state.scan_progress.clone();
    let reset_progress = state.scan_progress.clone();
    let cancel = state.scan_cancel.clone();
    let cancel_task = cancel.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let on_progress = |done: usize, total: usize, current: &str| {
            if let Ok(mut p) = progress.lock() {
                p.active = true;
                p.kind = "import".into();
                p.done = done;
                p.total = total;
                p.current = current.to_string();
            }
        };
        let options = crate::library::ScanOptions {
            quality_merge: crate::state::Settings::load(&db).auto_quality_merge,
            owned_dir: Some(&data),
        };
        crate::library::scan_folder(&db, &dir, &covers, options, &on_progress, &cancel_task)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    cancel.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut p) = reset_progress.lock() {
        p.active = false;
        p.cancelling = false;
    }
    result
}

/// 便捷方法：把曲目注册到 CastServer（测试/调试用）
#[allow(dead_code)]
pub fn register_cast_track(
    server: &Arc<std::sync::Mutex<CastServer>>,
    id: &str,
    path: PathBuf,
) -> String {
    let mime = mime_for(&path);
    server
        .lock()
        .map(|mut s| s.register(id, path, &mime))
        .unwrap_or_default()
}

/// 生成稳定的挂载 ID（调试用）
#[allow(dead_code)]
pub fn mount_id(share: &str) -> String {
    format!("{:016x}", util::fnv1a(share))
}
