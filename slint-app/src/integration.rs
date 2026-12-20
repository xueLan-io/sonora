//! Windows 文件关联（HKCU，仅当前用户）：注册 / 移除 / 状态 / 清理旧版残留。
//!
//! 口径与 src-tauri/src/commands/integration.rs 一致：
//! - 只写 `Software\Sonora\Capabilities` + `Software\Classes\Sonora.{Audio,Video}`
//!   + 各扩展名下的 OpenWithProgids + RegisteredApplications；
//! - 永不写 Explorer 的 UserChoice（那是系统的默认应用选择）；
//! - 清理旧版只扫 Sonora 味道的键（旧 ProgId 名、Applications\Sonora*.exe、
//!   MuiCache 里的旧 exe 路径、FileExts 里指向 Sonora 的残留默认）；
//! - 注册前先清理（keep_current），于是目录搬家后重新注册即可原地修复路径。

#![cfg(windows)]

use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
use winreg::RegKey;

pub const AUDIO_CLASS: &str = "Sonora.Audio";
pub const VIDEO_CLASS: &str = "Sonora.Video";

/// 本构建拥有的两个 ProgId（小写比较）。
const CURRENT_CLASSES: [&str; 2] = ["sonora.audio", "sonora.video"];

/// 注册文件关联后要通知 shell 刷新（图标/打开方式缓存）。
pub fn notify_shell() {
    // 与 win32 模块同一口径：直接 extern 调 shell32，不额外引 COM/Windows crate。
    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(event: i32, flags: u32, item1: *const std::ffi::c_void, item2: *const std::ffi::c_void);
    }
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, std::ptr::null(), std::ptr::null());
    }
}

fn is_sonora_name(name: &str) -> bool {
    name.to_lowercase().starts_with("sonora")
}

fn keep_prog_id(name: &str, keep_current: bool) -> bool {
    keep_current && CURRENT_CLASSES.contains(&name.to_lowercase().as_str())
}

/// 一次注册的结果摘要。
#[derive(Default, Clone, Debug)]
pub struct IntegrationStatus {
    pub audio: bool,
    pub video: bool,
    /// 现有的 open 命令（用于判断是否指向旧目录）
    pub registered_command: Option<String>,
    pub exe: String,
    pub portable: bool,
    /// 旧版残留的键路径描述
    pub legacy: Vec<String>,
}

impl IntegrationStatus {
    /// 设置页那一行状态文案。
    pub fn summary(&self) -> String {
        format!(
            "{} · {}",
            if self.audio {
                "音乐已注册到当前目录"
            } else {
                "音乐未注册到当前目录"
            },
            if self.video {
                "视频已注册到当前目录"
            } else {
                "视频未注册到当前目录"
            }
        )
    }

    /// 有旧位置注册（未指向当前 exe）时的补充说明。
    pub fn legacy_note(&self) -> String {
        let mut lines = Vec::new();
        if !self.audio && !self.video {
            if let Some(command) = &self.registered_command {
                lines.push(format!("检测到旧位置的注册（{command}），请重新注册修复。"));
            }
        }
        if !self.legacy.is_empty() {
            lines.push(format!(
                "检测到 {} 项旧版本残留注册（指向旧目录或旧版本的痕迹，不影响当前使用）。",
                self.legacy.len()
            ));
        }
        lines.join("\n")
    }
}

fn audio_extensions() -> Vec<String> {
    sonora_core::util::AUDIO_EXTENSIONS
        .iter()
        .filter(|ext| **ext != "webm")
        .map(|ext| (*ext).to_string())
        .collect()
}

fn video_extensions() -> Vec<String> {
    sonora_core::video::VIDEO_EXTENSIONS
        .iter()
        .map(|ext| (*ext).to_string())
        .collect()
}

/// 扫一个 `.<ext>` 键：OpenWithProgids 的值、OpenWithList 的 exe 名（修 MRUList）、
/// 以及（仅 FileExts）指向 Sonora ProgId 的陈旧默认值。永不写 UserChoice。
fn clean_ext(root: &RegKey, base: &str, ext: &str, with_defaults: bool, keep_current: bool, dry: bool, log: &mut Vec<String>) {
    let ext_key = match root.open_subkey_with_flags(format!("{base}\\{ext}"), KEY_READ | KEY_WRITE) {
        Ok(key) => key,
        Err(_) => return,
    };
    // OpenWithProgids
    if let Ok(owp) = ext_key.open_subkey_with_flags("OpenWithProgids", KEY_READ | KEY_WRITE) {
        for name in owp
            .enum_values()
            .filter_map(Result::ok)
            .map(|(n, _)| n)
            .filter(|n| is_sonora_name(n))
            .collect::<Vec<_>>()
        {
            if keep_prog_id(&name, keep_current) {
                continue;
            }
            log.push(format!("{base}\\{ext}\\OpenWithProgids\\{name}"));
            if !dry {
                let _ = owp.delete_value(&name);
            }
        }
    }
    // OpenWithList（exe 名 + MRUList）
    if let Ok(owl) = ext_key.open_subkey_with_flags("OpenWithList", KEY_READ | KEY_WRITE) {
        let entries: Vec<(String, String)> = owl
            .enum_values()
            .filter_map(Result::ok)
            .map(|(n, v)| (n, v.to_string().to_lowercase()))
            .filter(|(_, v)| v.starts_with("sonora") && v.ends_with(".exe"))
            .collect();
        if !entries.is_empty() {
            log.push(format!("{base}\\{ext}\\OpenWithList（{} 项）", entries.len()));
            if !dry {
                for (name, _) in &entries {
                    let _ = owl.delete_value(name);
                }
                // MRUList 里留下的索引位要一并摘掉，否则打开方式列表会出现空槽
                if let Ok(mru) = owl.get_value::<String, _>("MRUList") {
                    let removed: std::collections::HashSet<&str> =
                        entries.iter().map(|(n, _)| n.as_str()).collect();
                    let kept: String = mru
                        .chars()
                        .filter(|c| !removed.contains(c.to_string().as_str()))
                        .collect();
                    let _ = owl.set_value("MRUList", &kept);
                }
            }
        }
    }
    // FileExts 下指向 Sonora 的陈旧默认
    if with_defaults {
        for sub in ["UserChoice", "UserChoiceLatest", "OpenWithProgids", "OpenWithList"] {
            let Ok(choice) = ext_key.open_subkey_with_flags(sub, KEY_READ | KEY_WRITE) else {
                continue;
            };
            if let Ok(value) = choice.get_value::<String, _>("ProgId") {
                if is_sonora_name(&value) && !keep_prog_id(&value, keep_current) {
                    log.push(format!("{base}\\{ext}\\{sub}\\ProgId={value}"));
                    if !dry {
                        let _ = choice.delete_value("ProgId");
                    }
                }
            }
        }
    }
    if !dry {
        // 整键空了就顺手删掉（不留下空壳）
        if let Ok(key) = root.open_subkey(format!("{base}\\{ext}")) {
            let empty = !key.enum_keys().any(|k| k.is_ok()) && !key.enum_values().any(|v| v.is_ok());
            if empty {
                let _ = root.delete_subkey(format!("{base}\\{ext}"));
            }
        }
    }
}

/// 枚举并清理所有 Sonora 味道的注册痕迹。
/// `keep_current=true` 保住当前 ProgId / Capabilities / 指向它们的默认值（重新注册与清理残留用）；
/// `false` 全拆（卸载语义）。`dry=true` 只返回将要处理的键。
fn purge(dry: bool, keep_current: bool) -> Vec<String> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let exe: Option<String> = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().to_lowercase());
    let mut log = Vec::new();

    if let Ok(classes) = root.open_subkey("Software\\Classes") {
        // 1. ProgId 类键（当前两个 + 任何旧命名的变体）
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
        // 2. HKCU Classes 下各扩展名的 OpenWith* 历史
        for ext in classes
            .enum_keys()
            .filter_map(Result::ok)
            .filter(|k| k.starts_with('.'))
            .collect::<Vec<_>>()
        {
            clean_ext(&root, "Software\\Classes", &ext, false, keep_current, dry, &mut log);
        }
    }
    // 3. Applications\Sonora*.exe：0.5 之前的自注册，之后不再写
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
    // 4. RegisteredApplications（只保留本构建写的那个值名）
    if let Ok(key) =
        root.open_subkey_with_flags("Software\\RegisteredApplications", KEY_READ | KEY_WRITE)
    {
        for name in key
            .enum_values()
            .filter_map(Result::ok)
            .map(|(n, _)| n)
            .filter(|n| is_sonora_name(n))
            .collect::<Vec<_>>()
        {
            if keep_current && name.eq_ignore_ascii_case("sonora") {
                continue;
            }
            log.push(format!("RegisteredApplications\\{name}"));
            if !dry {
                let _ = key.delete_value(&name);
            }
        }
    }
    // 5. Capabilities 树（只在完整移除时拆）
    if !keep_current {
        log.push("Software\\Sonora".into());
        if !dry {
            let _ = root.delete_subkey_all("Software\\Sonora");
        }
    }
    // 6. Explorer FileExts 历史（含陈旧默认）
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
    // 7. Explorer MuiCache 里的 Sonora 系 exe 友好名
    const MUI: &str =
        "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\Shell\\MuiCache";
    if let Ok(key) = root.open_subkey_with_flags(MUI, KEY_READ | KEY_WRITE) {
        for name in key
            .enum_values()
            .filter_map(Result::ok)
            .map(|(n, _)| n)
            .filter(|n| {
                let lower = n.to_lowercase();
                lower.contains("sonora") && lower.contains(".exe.")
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
        notify_shell();
    }
    log
}

/// 读取当前注册状态（含旧版残留清单）。
pub fn status() -> IntegrationStatus {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let command = |class: &str| {
        root.open_subkey(format!("Software\\Classes\\{class}\\shell\\open\\command"))
            .ok()
            .and_then(|key| key.get_value::<String, _>("").ok())
    };
    let audio_cmd = command(AUDIO_CLASS);
    let video_cmd = command(VIDEO_CLASS);
    let expected = format!("\"{exe}\" \"%1\"");
    let portable = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("portable.flag").is_file()))
        .unwrap_or(false);
    IntegrationStatus {
        audio: audio_cmd.as_deref() == Some(expected.as_str()),
        video: video_cmd.as_deref() == Some(expected.as_str()),
        registered_command: audio_cmd.or(video_cmd),
        exe,
        portable,
        legacy: purge(true, true),
    }
}

/// 注册（audio/video 各自可关）。先清理旧痕迹再写当前路径，于是目录搬家能原地修复。
pub fn register(audio: bool, video: bool) -> Result<(), String> {
    if !audio && !video {
        return Err("请至少选择音乐或视频".into());
    }
    purge(false, true);
    let exe = std::env::current_exe()
        .map_err(|e| format!("读取程序路径失败：{e}"))?
        .to_string_lossy()
        .into_owned();
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let capabilities = root
        .create_subkey("Software\\Sonora\\Capabilities")
        .map_err(|e| format!("写入 Capabilities 失败：{e}"))?
        .0;
    capabilities
        .set_value("ApplicationName", &"Sonora 声屿")
        .map_err(|e| e.to_string())?;
    capabilities
        .set_value("ApplicationDescription", &"声屿本地音乐与视频播放器")
        .map_err(|e| e.to_string())?;
    capabilities
        .set_value("ApplicationIcon", &format!("\"{exe}\",0"))
        .map_err(|e| e.to_string())?;
    let associations = capabilities
        .create_subkey("FileAssociations")
        .map_err(|e| e.to_string())?
        .0;

    for (enabled, class, label, extensions) in [
        (audio, AUDIO_CLASS, "Sonora 音乐", audio_extensions()),
        (video, VIDEO_CLASS, "Sonora 视频", video_extensions()),
    ] {
        if !enabled {
            continue;
        }
        let key = root
            .create_subkey(format!("Software\\Classes\\{class}"))
            .map_err(|e| format!("写入 {class} 失败：{e}"))?
            .0;
        key.set_value("", &label).map_err(|e| e.to_string())?;
        key.create_subkey("DefaultIcon")
            .and_then(|(icon, _)| icon.set_value("", &format!("\"{exe}\",0")))
            .map_err(|e| e.to_string())?;
        key.create_subkey("shell\\open\\command")
            .and_then(|(command, _)| command.set_value("", &format!("\"{exe}\" \"%1\"")))
            .map_err(|e| e.to_string())?;
        for ext in extensions {
            associations
                .set_value(format!(".{ext}"), &class)
                .map_err(|e| e.to_string())?;
            root.create_subkey(format!("Software\\Classes\\.{ext}\\OpenWithProgids"))
                .and_then(|(key, _)| key.set_value(class, &""))
                .map_err(|e| e.to_string())?;
        }
    }
    root.create_subkey("Software\\RegisteredApplications")
        .and_then(|(key, _)| key.set_value("Sonora", &"Software\\Sonora\\Capabilities"))
        .map_err(|e| e.to_string())?;
    notify_shell();
    Ok(())
}

/// 移除本构建写的注册（保留程序与资料）。
pub fn unregister() -> Result<(), String> {
    purge(false, false);
    Ok(())
}

/// 只清理旧版残留，保留当前注册。
pub fn cleanup_legacy() -> usize {
    purge(false, true).len()
}

/// 打开 Windows 默认应用设置页。
pub fn open_default_apps() {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", "ms-settings:defaultapps"])
        .spawn();
}

/// 关于页外链：交给 Windows 关联的默认浏览器，URL 由程序内固定常量给出。
pub fn open_external_url(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
}