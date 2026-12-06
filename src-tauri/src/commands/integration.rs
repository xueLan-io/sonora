//! Opt-in per-user registration. Windows alone owns UserChoice/default selection.
use crate::error::{AppError, AppResult};

pub const AUDIO_CLASS: &str = "Sonora.Audio";
pub const VIDEO_CLASS: &str = "Sonora.Video";

/// Classes the current build owns; any other Sonora-flavoured registry trace is legacy residue.
#[cfg(windows)]
const CURRENT_CLASSES: [&str; 2] = ["sonora.audio", "sonora.video"];

pub fn audio_extensions() -> Vec<&'static str> {
    crate::util::AUDIO_EXTENSIONS
        .iter()
        .copied()
        .filter(|e| *e != "webm")
        .collect()
}
#[cfg(windows)]
fn notify() {
    unsafe {
        use windows::Win32::UI::Shell::*;
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

#[cfg(windows)]
fn is_sonora_name(name: &str) -> bool {
    name.to_lowercase().starts_with("sonora")
}

/// ProgIds referenced from OpenWith lists: `Sonora.*` or the old `Applications\Sonora.exe`.
#[cfg(windows)]
fn is_sonora_prog_id(prog_id: &str) -> bool {
    let id = prog_id.to_lowercase();
    id.starts_with("sonora") || id.starts_with("applications\\sonora")
}

/// OpenWithList entries hold bare exe names; every Sonora-flavoured exe there resolves through
/// `Applications\<name>`, which this build never writes — such entries are always residue.
#[cfg(windows)]
fn is_sonora_exe_entry(data: &str) -> bool {
    let d = data.to_lowercase();
    d.starts_with("sonora") && d.ends_with(".exe")
}

#[cfg(windows)]
fn keep_prog_id(name: &str, keep_current: bool) -> bool {
    keep_current && CURRENT_CLASSES.contains(&name.to_lowercase().as_str())
}

/// Sweep one base (`Software\Classes` or the Explorer FileExts tree) for a single `.<ext>` key:
/// OpenWithProgids values, OpenWithList exe entries (with MRUList repair) and — only under
/// FileExts — stale UserChoice/UserChoiceLatest defaults. Never writes UserChoice; deleting a
/// default that points at a Sonora ProgId being removed is the uninstall contract.
#[cfg(windows)]
fn clean_ext(
    root: &winreg::RegKey,
    base: &str,
    ext: &str,
    with_defaults: bool,
    keep_current: bool,
    dry: bool,
    log: &mut Vec<String>,
) {
    use winreg::enums::{KEY_READ, KEY_WRITE};
    let per = |sub: &str| format!("{base}\\{ext}\\{sub}");

    if let Ok(key) = root.open_subkey_with_flags(per("OpenWithProgids"), KEY_READ | KEY_WRITE) {
        for name in key
            .enum_values()
            .filter_map(Result::ok)
            .map(|(n, _)| n)
            .filter(|n| is_sonora_name(n))
            .collect::<Vec<_>>()
        {
            if keep_prog_id(&name, keep_current) {
                continue;
            }
            log.push(format!("{}: {}", per("OpenWithProgids"), name));
            if !dry {
                let _ = key.delete_value(&name);
            }
        }
        // 值删完的空壳 OpenWithProgids 子键也一并移除，否则空的 .<ext> 父键无法回收。
        if !dry
            && !key.enum_values().any(|v| v.is_ok())
            && !key.enum_keys().any(|k| k.is_ok())
        {
            let _ = root.delete_subkey_all(per("OpenWithProgids"));
        }
    }
    if let Ok(key) = root.open_subkey_with_flags(per("OpenWithList"), KEY_READ | KEY_WRITE) {
        let entries: Vec<(String, String)> = key
            .enum_values()
            .filter_map(Result::ok)
            .map(|(name, _)| {
                let data = key.get_value::<String, _>(&name).unwrap_or_default();
                (name, data)
            })
            .collect();
        let dropped: Vec<String> = entries
            .iter()
            .filter(|(name, data)| name != "MRUList" && is_sonora_exe_entry(data))
            .map(|(name, _)| name.clone())
            .collect();
        if !dropped.is_empty() {
            for name in &dropped {
                log.push(format!("{}: {}", per("OpenWithList"), name));
                if !dry {
                    let _ = key.delete_value(name);
                }
            }
        }
        if !dry {
            let remaining = entries
                .iter()
                .filter(|(name, _)| name != "MRUList" && !dropped.contains(name))
                .count();
            if remaining == 0 {
                let _ = root.delete_subkey_all(per("OpenWithList"));
            } else if let Ok(list) = key.get_value::<String, _>("MRUList") {
                let kept: String = list
                    .chars()
                    .filter(|c| {
                        let letter = c.to_string();
                        entries.iter().any(|(n, _)| {
                            n.eq_ignore_ascii_case(&letter) && !dropped.contains(n)
                        })
                    })
                    .collect();
                let _ = key.set_value("MRUList", &kept);
            }
        }
    }
    if with_defaults {
        for sub in ["UserChoice", "UserChoiceLatest"] {
            let path = per(sub);
            if let Ok(key) = root.open_subkey(&path) {
                let mut prog = key.get_value::<String, _>("ProgId").ok();
                if prog.is_none() {
                    // Some builds nest it as `UserChoiceLatest\ProgId` subkey.
                    if let Ok(inner) = key.open_subkey("ProgId") {
                        prog = inner
                            .get_value::<String, _>("ProgId")
                            .ok()
                            .or_else(|| inner.get_value::<String, _>("").ok());
                    }
                }
                if let Some(id) = prog {
                    if is_sonora_prog_id(&id) && !keep_prog_id(&id, keep_current) {
                        log.push(format!("{path} -> {id}"));
                        if !dry {
                            let _ = root.delete_subkey_all(&path);
                        }
                    }
                }
            }
        }
    }
    // The sweep may leave a wholly empty `.<ext>` key behind; drop it.
    if !dry {
        if let Ok(key) = root.open_subkey(format!("{base}\\{ext}")) {
            let empty = !key.enum_keys().any(|k| k.is_ok()) && !key.enum_values().any(|v| v.is_ok());
            if empty {
                let _ = root.delete_subkey(format!("{base}\\{ext}"));
            }
        }
    }
}

/// Enumerate-and-remove every Sonora registry trace. `keep_current` preserves the current
/// `Sonora.Audio`/`Sonora.Video` classes, their OpenWithProgids values, the Capabilities tree
/// and defaults referencing them; `false` removes everything (uninstall semantics). Returns
/// descriptions of what was removed — or, when `dry`, what would be.
#[cfg(windows)]
fn purge(dry: bool, keep_current: bool) -> Vec<String> {
    use winreg::{
        enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE},
        RegKey,
    };
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let exe: Option<String> = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().to_lowercase());
    let mut log = Vec::new();

    // 1. ProgId class keys: the current two plus any legacy-named variants.
    if let Ok(classes) = root.open_subkey("Software\\Classes") {
        for name in classes
            .enum_keys()
            .filter_map(Result::ok)
            .filter(|k| is_sonora_name(k))
            .collect::<Vec<_>>()
        {
            if keep_prog_id(&name, keep_current) {
                continue;
            }
            log.push(format!("Classes\\{name}"));
            if !dry {
                let _ = root.delete_subkey_all(format!("Software\\Classes\\{name}"));
            }
        }
        // 2. Per-extension OpenWith* history written under HKCU Classes.
        for ext in classes
            .enum_keys()
            .filter_map(Result::ok)
            .filter(|k| k.starts_with('.'))
            .collect::<Vec<_>>()
        {
            clean_ext(&root, "Software\\Classes", &ext, false, keep_current, dry, &mut log);
        }
    }
    // 3. `Applications\Sonora.exe` — self registration of pre-0.5 builds, never written since.
    if let Ok(apps) = root.open_subkey("Software\\Classes\\Applications") {
        for name in apps
            .enum_keys()
            .filter_map(Result::ok)
            .filter(|k| is_sonora_name(k))
            .collect::<Vec<_>>()
        {
            log.push(format!("Classes\\Applications\\{name}"));
            if !dry {
                let _ = root.delete_subkey_all(format!("Software\\Classes\\Applications\\{name}"));
            }
        }
    }
    // 4. RegisteredApplications entries, keeping only the value name this build writes.
    if let Ok(key) = root.open_subkey_with_flags("Software\\RegisteredApplications", KEY_READ | KEY_WRITE)
    {
        for name in key
            .enum_values()
            .filter_map(Result::ok)
            .map(|(n, _)| n)
            .filter(|n| is_sonora_name(n))
            .collect::<Vec<_>>()
        {
            if keep_current && name.to_lowercase() == "sonora" {
                continue;
            }
            log.push(format!("RegisteredApplications\\{name}"));
            if !dry {
                let _ = key.delete_value(&name);
            }
        }
    }
    // 5. The Capabilities tree (only torn down on full unregister).
    if !keep_current {
        log.push("Software\\Sonora".into());
        if !dry {
            let _ = root.delete_subkey_all("Software\\Sonora");
        }
    }
    // 6. Explorer FileExts history including stale defaults.
    const FILE_EXTS: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts";
    if let Ok(fe) = root.open_subkey(FILE_EXTS) {
        for ext in fe
            .enum_keys()
            .filter_map(Result::ok)
            .filter(|k| k.starts_with('.'))
            .collect::<Vec<_>>()
        {
            clean_ext(&root, FILE_EXTS, &ext, true, keep_current, dry, &mut log);
        }
    }
    // 7. Explorer MuiCache friendly names for Sonora-family exes anywhere on disk.
    const MUI: &str = "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\Shell\\MuiCache";
    if let Ok(key) = root.open_subkey_with_flags(MUI, KEY_READ | KEY_WRITE) {
        for name in key
            .enum_values()
            .filter_map(Result::ok)
            .map(|(n, _)| n)
            .filter(|n| {
                let l = n.to_lowercase();
                l.contains("sonora") && l.contains(".exe.")
            })
            .collect::<Vec<_>>()
        {
            if keep_current && exe.as_deref().is_some_and(|e| name.to_lowercase().starts_with(e)) {
                continue;
            }
            log.push(format!("MuiCache\\{name}"));
            if !dry {
                let _ = key.delete_value(&name);
            }
        }
    }
    if !dry && !log.is_empty() {
        notify();
    }
    log
}

#[tauri::command]
pub fn integration_status() -> AppResult<serde_json::Value> {
    let exe = std::env::current_exe()?;
    #[cfg(windows)]
    let (audio, video, registered_path) = {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let cmd = |class| {
            root.open_subkey(format!("Software\\Classes\\{class}\\shell\\open\\command"))
                .ok()
                .and_then(|k| k.get_value::<String, _>("").ok())
        };
        let a = cmd(AUDIO_CLASS);
        let v = cmd(VIDEO_CLASS);
        let expected = format!("\"{}\" \"%1\"", exe.display());
        (
            a.as_deref() == Some(&expected),
            v.as_deref() == Some(&expected),
            a.or(v),
        )
    };
    #[cfg(not(windows))]
    let (audio, video, registered_path) = (false, false, None::<String>);
    #[cfg(windows)]
    let legacy = purge(true, true);
    #[cfg(not(windows))]
    let legacy: Vec<String> = Vec::new();
    Ok(
        serde_json::json!({"audio":audio,"video":video,"registered_command":registered_path,"exe":exe,"portable":exe.parent().is_some_and(|p|p.join("portable.flag").is_file()),"legacy":legacy}),
    )
}

#[tauri::command]
pub fn register_player(audio: bool, video: bool) -> AppResult<()> {
    register_player_inner(audio, video)
}

pub fn register_player_inner(audio: bool, video: bool) -> AppResult<()> {
    if !audio && !video {
        return Err(AppError::Invalid("请至少选择音乐或视频".into()));
    }
    #[cfg(windows)]
    {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        // 清旧不留痕：先扫掉旧 ProgId 名、Applications/MuiCache/FileExts 残留，再写当前路径。
        // keep_current 保住指向 Sonora.Audio/Video 的默认选择，注册后原地覆盖修复旧路径。
        purge(false, true);
        let exe = std::env::current_exe()?;
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let (cap, _) = root.create_subkey("Software\\Sonora\\Capabilities")?;
        cap.set_value("ApplicationName", &"Sonora 声屿")?;
        cap.set_value("ApplicationDescription", &"声屿本地音乐与视频播放器")?;
        cap.set_value("ApplicationIcon", &format!("\"{}\",0", exe.display()))?;
        let assoc = cap.create_subkey("FileAssociations")?.0;
        for (enabled, class, label, extensions) in [
            (audio, AUDIO_CLASS, "Sonora 音乐", audio_extensions()),
            (
                video,
                VIDEO_CLASS,
                "Sonora 视频",
                super::media::VIDEO_EXTENSIONS.to_vec(),
            ),
        ] {
            if !enabled {
                continue;
            }
            let key = root.create_subkey(format!("Software\\Classes\\{class}"))?.0;
            key.set_value("", &label)?;
            key.create_subkey("DefaultIcon")?
                .0
                .set_value("", &format!("\"{}\",0", exe.display()))?;
            key.create_subkey("shell\\open\\command")?
                .0
                .set_value("", &format!("\"{}\" \"%1\"", exe.display()))?;
            for ext in extensions {
                assoc.set_value(format!(".{ext}"), &class)?;
                root.create_subkey(format!("Software\\Classes\\.{ext}\\OpenWithProgids"))?
                    .0
                    .set_value(class, &"")?;
            }
        }
        root.create_subkey("Software\\RegisteredApplications")?
            .0
            .set_value("Sonora", &"Software\\Sonora\\Capabilities")?;
        notify();
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err(AppError::Other("文件关联仅支持 Windows".into()))
    }
}

#[tauri::command]
pub fn unregister_player() -> AppResult<()> {
    #[cfg(windows)]
    {
        purge(false, false);
    }
    Ok(())
}

/// Settings card: remove every legacy trace while keeping the current registration intact.
#[tauri::command]
pub fn cleanup_legacy() -> AppResult<usize> {
    #[cfg(windows)]
    {
        Ok(purge(false, true).len())
    }
    #[cfg(not(windows))]
    {
        Ok(0)
    }
}

/// CLI / installer-hook entry (see main.rs): tear down every Sonora association trace.
pub fn purge_all() -> usize {
    #[cfg(windows)]
    {
        purge(false, false).len()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// 应用内只允许打开 http(s) 链接：交给 Windows shell 的默认浏览器，不在 WebView 里拦截。
#[tauri::command]
pub fn open_external_url(url: String) -> AppResult<()> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(AppError::Invalid("只支持 http/https 链接".into()));
    }
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let operation = HSTRING::from("open");
        let target = HSTRING::from(url);
        let code = unsafe { ShellExecuteW(None, &operation, &target, None, None, SW_SHOWNORMAL) }.0 as isize;
        if code <= 32 {
            return Err(AppError::Other(format!("无法打开链接（ShellExecute {code}）")));
        }
    }
    Ok(())
}

/// CLI / installer-hook entry (see main.rs): fresh audio + video registration.
pub fn register_all() -> AppResult<()> {
    register_player_inner(true, true)
}

#[tauri::command]
pub fn open_default_apps() -> AppResult<()> {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        // 把 ms-settings: URI 作为参数交给 explorer.exe 会被当作路径解析，
        // 结果打开“文档”而不是默认应用页；必须交给 shell 协议处理器。
        let operation = HSTRING::from("open");
        let uri = HSTRING::from("ms-settings:defaultapps?registeredAppUser=Sonora");
        let code = unsafe { ShellExecuteW(None, &operation, &uri, None, None, SW_SHOWNORMAL) }.0 as isize;
        if code <= 32 {
            return Err(AppError::Other(format!(
                "无法打开 Windows 默认应用设置（ShellExecute {code}）"
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Err(AppError::Other("此入口仅支持 Windows".into()))
    }
}

#[tauri::command]
pub fn format_capabilities() -> serde_json::Value {
    serde_json::json!({"compat":crate::media_compat::executable().is_some(),"audio":crate::util::AUDIO_EXTENSIONS,"video":super::media::VIDEO_EXTENSIONS})
}
