//! 资料库相关命令：扫描、查询、分组、搜索、文件选择。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::library;
use crate::library::ScanResult;
use crate::models::{AlbumGroup, ArtistGroup, Track};
use crate::state::AppState;

#[tauri::command]
pub async fn get_missing_tracks(
    state: State<'_, AppState>,
) -> AppResult<Vec<library::repair::RepairRow>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || library::repair::missing(&db))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn repair_library(
    state: State<'_, AppState>,
    folder: String,
) -> AppResult<library::repair::RepairReport> {
    let dir = PathBuf::from(folder);
    if !dir.is_dir() {
        return Err(AppError::NotFound("扫描目录不存在".into()));
    }
    let db = state.db.clone();
    let covers = state.covers_dir.clone();
    let progress = state.scan_progress.clone();
    let reset_progress = state.scan_progress.clone();
    let cancel = state.scan_cancel.clone();
    let cancel_task = cancel.clone();
    let data = state.data_dir.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        let report = library::repair::repair(&db, &dir, &covers, &|done, total, current| {
            if let Ok(mut p) = progress.lock() {
                p.active = true;
                p.kind = "repair".into();
                p.done = done;
                p.total = total;
                p.current = current.into();
            }
        }, &cancel_task);
        if let Ok(mut p) = progress.lock() {
            p.active = false;
        }
        report
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    // 取消标志在任务结束后复位：下一次扫描从干净状态开始
    cancel.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut p) = reset_progress.lock() {
        p.cancelling = false;
    }
    let mut report = report?;
    // Retain the complete report, including failures; no library rows are deleted.
    let reports = data.join("repair-reports");
    let path = reports.join(format!("{}.json", crate::util::new_id()));
    let saved = (|| -> AppResult<()> {
        use std::io::Write;
        std::fs::create_dir_all(&reports)?;
        let mut file = std::fs::File::create_new(&path)?;
        file.write_all(
            &serde_json::to_vec_pretty(&report).map_err(|e| AppError::Other(e.to_string()))?,
        )?;
        file.sync_all()?;
        Ok(())
    })();
    match saved {
        Ok(()) => report.report_path = Some(path.to_string_lossy().into_owned()),
        Err(error) => report
            .errors
            .push(format!("修复已执行，但报告保存失败：{error}")),
    }
    Ok(report)
}

#[tauri::command]
pub fn path_status(path: String) -> serde_json::Value {
    let p = PathBuf::from(&path);
    serde_json::json!({"path":path,"exists":p.is_file(),"parent_exists":p.parent().is_some_and(Path::is_dir)})
}

#[tauri::command]
pub fn copy_path(path: String) -> AppResult<()> {
    #[cfg(target_os = "windows")]
    {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        let mut process = std::process::Command::new("clip.exe")
            .creation_flags(0x08000000)
            .stdin(std::process::Stdio::piped())
            .spawn()?;
        let bytes: Vec<u8> = std::iter::once(0xfeff_u16)
            .chain(path.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        process
            .stdin
            .take()
            .ok_or_else(|| AppError::Io("无法写入剪贴板".into()))?
            .write_all(&bytes)?;
        if !process.wait()?.success() {
            return Err(AppError::Io("复制路径失败".into()));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        Err(AppError::Other("当前平台请使用详情中的路径文本复制".into()))
    }
}

/// 补齐缺失的声纹指纹（Chromaprint）；只认同一录音，字节一致性仍由 SHA-256 负责。
#[tauri::command]
pub async fn backfill_audio_fingerprints(state: State<'_, AppState>) -> AppResult<usize> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        library::backfill_audio_fingerprints(&db, &cancel, &|_, _, _| {})
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn relocate_track(
    state: State<'_, AppState>,
    id: String,
    folder: String,
) -> AppResult<Track> {
    let dir = PathBuf::from(folder);
    if !dir.is_dir() && !(dir.is_file() && crate::util::is_supported_format(&dir)) {
        return Err(AppError::Invalid("请选择存在的音乐文件夹或音频文件".into()));
    }
    let db = state.db.clone();
    let covers = state.covers_dir.clone();
    tauri::async_runtime::spawn_blocking(move || library::relocate_track(&db, &id, &dir, &covers))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub fn get_native_drop(state: State<'_, AppState>) -> AppResult<crate::state::NativeDrop> {
    let mut drop = state
        .native_drop
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let result = drop.clone();
    drop.paths.clear();
    Ok(result)
}

#[tauri::command]
pub fn classify_paths(paths: Vec<String>) -> Vec<(String, bool)> {
    paths
        .into_iter()
        .filter_map(|path| {
            let p = PathBuf::from(&path);
            p.is_absolute().then(|| {
                let dir = p.is_dir();
                (path, dir)
            })
        })
        .collect()
}

/// 扫描文件夹（递归），通过 `scan-progress` 事件推送进度
#[tauri::command]
pub async fn scan_folder(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> AppResult<ScanResult> {
    if let Err(message) = crate::data_package::ensure_not_packaging(&app) {
        return Err(AppError::Invalid(message));
    }
    let dir = PathBuf::from(&path);
    if !dir.is_dir() {
        return Err(AppError::Invalid(format!("目录不存在: {path}")));
    }
    let db = state.db.clone();
    let covers = state.covers_dir.clone();
    let data = state.data_dir.clone();
    let progress = state.scan_progress.clone();
    let reset_progress = state.scan_progress.clone();
    let cancel = state.scan_cancel.clone();
    let cancel_task = cancel.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let options = crate::library::ScanOptions {
            quality_merge: crate::state::Settings::load(&db).auto_quality_merge,
            owned_dir: Some(&data),
        };
        let on_progress = |done: usize, total: usize, current: &str| {
            if let Ok(mut p) = progress.lock() {
                p.active = true;
                p.kind = "import".into();
                p.done = done;
                p.total = total;
                p.current = current.to_string();
            }
        };
        library::scan_folder(&db, &dir, &covers, options, &on_progress, &cancel_task)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    // 取消标志在任务结束后复位：下一次扫描从干净状态开始
    cancel.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut p) = reset_progress.lock() {
        p.active = false;
        p.cancelling = false;
    }
    result
}

/// 扫描选定的文件
#[tauri::command]
pub async fn scan_files(state: State<'_, AppState>, paths: Vec<String>) -> AppResult<ScanResult> {
    let files: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    let db = state.db.clone();
    let covers = state.covers_dir.clone();
    let data = state.data_dir.clone();
    let progress = state.scan_progress.clone();
    let reset_progress = state.scan_progress.clone();
    let cancel = state.scan_cancel.clone();
    let cancel_task = cancel.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let options = crate::library::ScanOptions {
            quality_merge: crate::state::Settings::load(&db).auto_quality_merge,
            owned_dir: Some(&data),
        };
        let on_progress = |done: usize, total: usize, current: &str| {
            if let Ok(mut p) = progress.lock() {
                p.active = true;
                p.kind = "import".into();
                p.done = done;
                p.total = total;
                p.current = current.to_string();
            }
        };
        library::scan_files(&db, &files, &covers, options, &on_progress, &cancel_task)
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

/// 请求取消当前扫描/修复任务：在下一个文件检查点生效，任务结束自动复位
#[tauri::command]
pub fn cancel_scan(state: State<'_, AppState>) -> AppResult<()> {
    state
        .scan_cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut p) = state.scan_progress.lock() {
        p.cancelling = true;
    }
    Ok(())
}

/// 扫描进度快照（前端轮询）
#[tauri::command]
pub fn get_scan_progress(state: State<'_, AppState>) -> AppResult<crate::state::ScanProgress> {
    let p = state
        .scan_progress
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(p.clone())
}

/// 全部曲目
#[tauri::command]
pub async fn get_tracks(state: State<'_, AppState>) -> AppResult<Vec<Track>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.all_tracks())
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 单曲
#[tauri::command]
pub async fn get_track(state: State<'_, AppState>, id: String) -> AppResult<Option<Track>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.track(&id))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 移除单曲（不删除文件）
#[tauri::command]
pub async fn remove_track(state: State<'_, AppState>, id: String) -> AppResult<()> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.remove_track(&id))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// Batch removal shares one transaction, retaining physical files.
#[tauri::command]
pub async fn remove_tracks(state: State<'_, AppState>, ids: Vec<String>) -> AppResult<usize> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.remove_tracks(&ids))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 移除某个目录下的全部曲目（目录取消监控）
#[tauri::command]
pub async fn remove_folder(state: State<'_, AppState>, path: String) -> AppResult<usize> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.remove_tracks_under(&path))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 专辑分组
#[tauri::command]
pub async fn get_albums(state: State<'_, AppState>) -> AppResult<Vec<AlbumGroup>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let tracks = db.all_tracks()?;
        Ok(library::group_albums(&tracks))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 艺术家分组
#[tauri::command]
pub async fn get_artists(state: State<'_, AppState>) -> AppResult<Vec<ArtistGroup>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let tracks = db.all_tracks()?;
        Ok(library::group_artists(&tracks))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 搜索
#[tauri::command]
pub async fn search_tracks(state: State<'_, AppState>, query: String) -> AppResult<Vec<Track>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let tracks = db.all_tracks()?;
        Ok(library::search_tracks(&tracks, &query)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 曲目总数
#[tauri::command]
pub async fn track_count(state: State<'_, AppState>) -> AppResult<usize> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || db.track_count())
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 共享的文件夹选择框按用途换标题：壁纸、视频、修复、解密各自说得清楚一点。
fn folder_title(purpose: &str) -> &'static str {
    match purpose {
        crate::dialog_dirs::WALLPAPER => "选择壁纸所在文件夹（创意工坊 content/431960）",
        crate::dialog_dirs::VIDEO_FOLDER => "选择视频所在文件夹",
        crate::dialog_dirs::REPAIR_FOLDER => "选择要检查的音乐文件夹",
        crate::dialog_dirs::DECRYPT_FOLDER => "选择加密音乐所在文件夹",
        crate::dialog_dirs::DECRYPT_OUTPUT => "选择解密输出目录",
        _ => "选择音乐文件夹",
    }
}

/// 原生对话框选择文件夹；`purpose` 区分用途，各自记住上次目录
/// （音乐文件夹 / 壁纸根目录 / 视频扫描 / 失效修复 / 解密输出…）。
#[tauri::command]
pub async fn pick_folder(
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::MUSIC_FOLDER);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title(folder_title(&purpose))
            .pick_folder()
        else {
            return None;
        };
        crate::dialog_dirs::remember(&db, &purpose, &path);
        Some(path.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

/// 原生对话框选择音频文件
#[tauri::command]
pub async fn pick_files(
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<Vec<String>> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::MUSIC_FILES);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(files) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("选择音频文件")
            .add_filter("音频文件", crate::util::AUDIO_EXTENSIONS)
            .pick_files()
        else {
            return Vec::new();
        };
        if let Some(first) = files.first() {
            crate::dialog_dirs::remember(&db, &purpose, first);
        }
        files
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

/// 在资源管理器中定位文件
#[tauri::command]
pub fn reveal_in_file_manager(path: String) -> AppResult<()> {
    let p = PathBuf::from(&path);
    if !p.exists() {
        return Err(AppError::NotFound(format!("文件不存在: {path}")));
    }
    #[cfg(target_os = "windows")]
    {
        // Explorer command-line quoting is unreliable for extended/UNC paths.
        // Let Shell parse the full Unicode path and select the item by PIDL.
        let result = std::thread::spawn(move || -> Result<(), String> {
            use windows::{
                core::PCWSTR,
                Win32::{
                    System::Com::{
                        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
                    },
                    UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName},
                },
            };
            let raw = p
                .canonicalize()
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned();
            let normal = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{unc}")
            } else {
                raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
            };
            let wide: Vec<u16> = normal.encode_utf16().chain(Some(0)).collect();
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED)
                    .ok()
                    .map_err(|e| e.to_string())?;
                let mut pidl = std::ptr::null_mut();
                let parsed = SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None);
                let result = parsed.and_then(|_| SHOpenFolderAndSelectItems(pidl, None, 0));
                if !pidl.is_null() {
                    CoTaskMemFree(Some(pidl.cast()));
                }
                CoUninitialize();
                result.map_err(|e| format!("无法定位文件所在位置：{normal}（{e}）"))
            }
        })
        .join()
        .map_err(|_| AppError::Other("文件定位线程意外结束".into()))?;
        result.map_err(AppError::Other)?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let dir = p.parent().unwrap_or(&p).to_path_buf();
        std::process::Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(|e| AppError::Io(e.to_string()))?;
    }
    Ok(())
}

/// 供前端读取共享状态中引擎句柄（内部使用）
#[allow(dead_code)]
pub fn engine_of(state: &AppState) -> Arc<crate::audio::AudioEngine> {
    Arc::new(state.engine.clone())
}

/// 库整理：同曲按音质合并 + 回收站清理冗余文件与已解密源文件。
/// `execute=false` 仅生成报告（dry-run）；`execute=true` 才动记录与文件。
#[tauri::command]
pub async fn tidy_library(
    state: State<'_, AppState>,
    dirs: Vec<String>,
    execute: bool,
) -> AppResult<crate::library::tidy::TidyReport> {
    let db = state.db.clone();
    let mut scopes: Vec<PathBuf> = dirs
        .iter()
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .collect();
    if scopes.is_empty() {
        // 未指定目录时默认整理：监控的音乐文件夹 + 应用解密输出目录
        scopes = crate::state::Settings::load(&db)
            .music_folders
            .iter()
            .map(PathBuf::from)
            .filter(|d| d.is_dir())
            .collect();
        scopes.push(state.data_dir.join("decrypted"));
        scopes.retain(|d| d.is_dir());
        if scopes.is_empty() {
            return Err(AppError::Invalid("请选择存在的整理目录".into()));
        }
    }
    let covers = state.covers_dir.clone();
    let data = state.data_dir.clone();
    let data_report = data.clone();
    let progress = state.scan_progress.clone();
    let reset_progress = state.scan_progress.clone();
    let cancel = state.scan_cancel.clone();
    let cancel_task = cancel.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::library::tidy::tidy(&db, &scopes, &data, &covers, execute, &|done, total, current| {
            if let Ok(mut p) = progress.lock() {
                p.active = true;
                p.kind = "tidy".into();
                p.done = done;
                p.total = total;
                p.current = current.into();
            }
        }, &cancel_task)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    cancel.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut p) = reset_progress.lock() {
        p.active = false;
        p.cancelling = false;
    }
    let mut report = report?;
    let saved = crate::library::tidy::save_report(&data_report, &report);
    match saved {
        Ok(path) => report.report_path = Some(path.to_string_lossy().into_owned()),
        Err(error) => report
            .errors
            .push(format!("整理已执行，但报告保存失败：{error}")),
    }
    Ok(report)
}
