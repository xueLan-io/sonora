//! Native transparency and app-owned image imports.
use crate::{
    error::{AppError, AppResult},
    state::{AppState, Settings},
};
use tauri::{Manager, State};

pub fn set_opacity(window: &tauri::WebviewWindow, value: f64) -> AppResult<()> {
    if !value.is_finite() || !(0.5..=1.0).contains(&value) {
        return Err(AppError::Invalid("窗口不透明度范围为 50%—100%".into()));
    }
    #[cfg(target_os = "windows")]
    {
        #[link(name = "user32")]
        extern "system" {
            fn GetWindowLongPtrW(hwnd: *mut std::ffi::c_void, index: i32) -> isize;
            fn SetWindowLongPtrW(hwnd: *mut std::ffi::c_void, index: i32, value: isize) -> isize;
            fn SetLayeredWindowAttributes(
                hwnd: *mut std::ffi::c_void,
                key: u32,
                alpha: u8,
                flags: u32,
            ) -> i32;
        }
        let hwnd = window.hwnd().map_err(|e| AppError::Other(e.to_string()))?.0;
        unsafe {
            let style = GetWindowLongPtrW(hwnd, -20);
            SetWindowLongPtrW(hwnd, -20, style | 0x80000);
            if SetLayeredWindowAttributes(hwnd, 0, (value * 255.0).round() as u8, 2) == 0 {
                return Err(AppError::Io(std::io::Error::last_os_error().to_string()));
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        if value < 1.0 {
            return Err(AppError::Other("此平台暂不支持原生整窗透明度".into()));
        }
    }
    Ok(())
}

#[tauri::command]
pub fn set_window_opacity(app: tauri::AppHandle, value: f64) -> AppResult<()> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| AppError::NotFound("主窗口不存在".into()))?;
    set_opacity(&window, value)
}

#[tauri::command]
pub async fn import_background(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let dir = state.data_dir.join("backgrounds");
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::BACKGROUND);
    let path =
        tauri::async_runtime::spawn_blocking(move || -> AppResult<Option<std::path::PathBuf>> {
            use std::io::Write;
            let Some(source) = crate::dialog_dirs::dialog(&db, &purpose)
                .set_title("选择随心换背景")
                .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
                .pick_file()
            else {
                return Ok(None);
            };
            crate::dialog_dirs::remember(&db, &purpose, &source);
            let metadata = std::fs::metadata(&source)?;
            if metadata.len() > 30 * 1024 * 1024 {
                return Err(AppError::Invalid("请选择小于 30 MB 的图片".into()));
            }
            let bytes = std::fs::read(&source)?;
            let ext = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                "png"
            } else if bytes.starts_with(b"\xff\xd8\xff") {
                "jpg"
            } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
                "webp"
            } else {
                return Err(AppError::Invalid("图片内容不是 PNG、JPEG 或 WebP".into()));
            };
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("{}.{}", crate::util::new_id(), ext));
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            output.write_all(&bytes)?;
            output.sync_all()?;
            Ok(Some(path))
        })
        .await
        .map_err(|e| AppError::Other(e.to_string()))??;
    if let Some(path) = &path {
        app.asset_protocol_scope()
            .allow_file(path)
            .map_err(|e| AppError::Other(e.to_string()))?;
    }
    Ok(path.map(|p| p.to_string_lossy().into_owned()))
}

#[tauri::command]
pub fn appearance_status(state: State<'_, AppState>) -> serde_json::Value {
    let settings = Settings::load(&state.db);
    serde_json::json!({"background_available":settings.background_image.as_ref().is_some_and(|p|std::path::Path::new(p).is_file())})
}

#[tauri::command]
pub fn open_sound_settings(page: String) -> AppResult<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        match page.as_str() {
            "sound" => {
                std::process::Command::new("explorer.exe")
                    .arg("ms-settings:sound")
                    .creation_flags(0x08000000)
                    .spawn()?;
            }
            "mono" => {
                std::process::Command::new("explorer.exe")
                    .arg("ms-settings:easeofaccess-audio")
                    .creation_flags(0x08000000)
                    .spawn()?;
            }
            "enhancements" => {
                std::process::Command::new("control.exe")
                    .arg("mmsys.cpl")
                    .creation_flags(0x08000000)
                    .spawn()?;
            }
            _ => return Err(AppError::Invalid("未知声音设置页面".into())),
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = page;
        Err(AppError::Other("此入口仅用于 Windows 声音设置".into()))
    }
}

#[tauri::command]
pub fn get_sound_diagnostics(state: State<'_, AppState>) -> serde_json::Value {
    let settings = Settings::load(&state.db);
    let actual = state
        .engine
        .state
        .lock()
        .ok()
        .and_then(|s| s.output_device.clone());
    #[cfg(target_os = "windows")]
    let mono = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("reg.exe")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Multimedia\Audio",
                "/v",
                "AccessibilityMonoMixState",
            ])
            .creation_flags(0x08000000)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| {
                let text = String::from_utf8_lossy(&o.stdout);
                if text.contains("0x1") {
                    Some(true)
                } else if text.contains("0x0") {
                    Some(false)
                } else {
                    None
                }
            })
    };
    #[cfg(not(target_os = "windows"))]
    let mono: Option<bool> = None;
    serde_json::json!({"actual_output":actual,"configured_output":settings.output_device,"windows_mono":mono,"enhancements":"请在实际输出设备属性中人工核对音效增强和空间音效；应用不能据此推断声卡驱动处理状态","stereo_policy":"单声道复制为双声道；立体声保持声道配对；超过双声道拒绝播放，不提供环绕下混","audition":"使用同一首真实音乐、同一输出设备和相近音量，与 Foobar2000 对照试听；自动诊断不能代替主观声场确认"})
}
