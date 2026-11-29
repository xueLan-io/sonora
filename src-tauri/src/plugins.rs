//! 外置扩展插件宿主（ABI v2）。
//!
//! 核心程序中具备第三方版权/服务合规风险的能力（在线歌词、在线封面、在线歌手
//! 信息）以 C ABI + JSON 信封的方式外置到独立分发的插件 dll；本模块负责扫描、
//! 加载与调用。
//!
//! - **多插件**：可执行文件目录 `plugins/*.dll` 下的每个 dll 都是独立插件，
//!   单个加载失败不影响其余；另兼容 v1 时代的单体路径（exe 目录、
//!   `SONORA_PLUGINS_DLL`、开发树回退）。
//! - **manifest**：ABI v2 插件导出 `sonora_plugin_manifest`（JSON：name/version/
//!   capabilities）；v1 插件按“经典歌词与封面源包”合成固定能力。
//! - **开关**：每个插件可独立启停，启用表存设置 `plugin_enable`（name→bool），
//!   经 `set_enable_map` 进程内实时生效，调用时按能力过滤。
//! - 调用协议沿用 `sonora_plugin_call(method, request_json) -> envelope_json`。

use libloading::{Library, Symbol};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::{c_char, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 当前核心兼容的最高插件 ABI 版本（v1 单体插件仍可加载）。
const ABI_VERSION: u32 = 2;
/// v1 经典包的能力清单（旧 dll 没有 manifest）。
const LEGACY_CAPABILITIES: [&str; 4] = ["lyrics_search", "lyrics_fetch", "cover_search", "cover_fetch"];

pub struct LoadedPlugin {
    pub name: String,
    pub version: String,
    pub abi: u32,
    pub capabilities: Vec<String>,
    pub path: PathBuf,
    library: Library,
}
unsafe impl Send for LoadedPlugin {}
unsafe impl Sync for LoadedPlugin {}

#[derive(Debug, Serialize, Clone)]
pub struct FailedPlugin {
    pub path: String,
    pub error: String,
}

pub struct Registry {
    pub plugins: Vec<Arc<LoadedPlugin>>,
    pub failed: Vec<FailedPlugin>,
}

impl LoadedPlugin {
    pub fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|c| c == capability)
    }

    fn call_raw(&self, method: &str, request: &Value) -> Result<Value, String> {
        let request = CString::new(request.to_string()).map_err(|e| e.to_string())?;
        let method = CString::new(method.to_string()).map_err(|e| e.to_string())?;
        let result: String = unsafe {
            let call: Symbol<extern "C" fn(*const c_char, *const c_char) -> *mut c_char> =
                self.library.get(b"sonora_plugin_call").map_err(|e| e.to_string())?;
            let free: Symbol<extern "C" fn(*mut c_char)> =
                self.library.get(b"sonora_plugin_free").map_err(|e| e.to_string())?;
            let returned = call(method.as_ptr(), request.as_ptr());
            if returned.is_null() {
                return Err("插件返回了空结果".into());
            }
            let text = std::ffi::CStr::from_ptr(returned).to_string_lossy().into_owned();
            free(returned);
            text
        };
        let envelope: Value = serde_json::from_str(&result).map_err(|e| e.to_string())?;
        match envelope["ok"].as_bool() {
            Some(true) => Ok(envelope["data"].clone()),
            _ => Err(envelope["error"]
                .as_str()
                .unwrap_or("插件调用失败")
                .to_string()),
        }
    }

    /// 调用插件方法并把 `data` 反序列化为 `T`。
    pub fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        request: Value,
    ) -> Result<T, String> {
        let data = self.call_raw(method, &request)?;
        serde_json::from_value(data).map_err(|e| e.to_string())
    }
}

static REGISTRY: Mutex<Option<Arc<Registry>>> = Mutex::new(None);
static ENABLE_MAP: std::sync::LazyLock<Mutex<HashMap<String, bool>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// 设置侧更新插件启用表（进程内实时生效；持久化由设置层负责）。
pub fn set_enable_map(map: HashMap<String, bool>) {
    *ENABLE_MAP.lock().unwrap_or_else(|e| e.into_inner()) = map;
}

fn enabled(name: &str) -> bool {
    ENABLE_MAP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
        .copied()
        .unwrap_or(true)
}

/// 当前注册表；首次调用时扫描加载。
pub fn registry() -> Arc<Registry> {
    let mut guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.as_ref() {
        return existing.clone();
    }
    let fresh = Arc::new(scan());
    *guard = Some(fresh.clone());
    fresh
}

/// 重新扫描（导入插件后调用）。
pub fn reload() -> Arc<Registry> {
    let mut guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = Arc::new(scan());
    *guard = Some(fresh.clone());
    fresh
}

fn scan() -> Registry {
    let mut plugins = Vec::new();
    let mut failed = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in candidate_paths() {
        let Ok(canonical) = path.canonicalize() else { continue };
        if !seen.insert(canonical) {
            continue;
        }
        match load_one(&path) {
            Ok(plugin) => plugins.push(Arc::new(plugin)),
            Err(error) => failed.push(FailedPlugin {
                path: path.display().to_string(),
                error,
            }),
        }
    }
    Registry { plugins, failed }
}

/// 多插件目录（`plugins/*.dll`）+ v1 兼容单体路径 + 开发树回退。
fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Ok(entries) = std::fs::read_dir(dir.join("plugins")) {
                let mut dlls: Vec<PathBuf> = entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("dll"))
                            .unwrap_or(false)
                    })
                    .collect();
                dlls.sort();
                paths.extend(dlls);
            }
            paths.push(dir.join("sonora_plugins.dll"));
        }
        #[cfg(debug_assertions)]
        // 开发树回退：从可执行文件逐级向上找 sonora-plugins 工作区，
        // 同时覆盖 dev 可执行文件（target/debug）与测试二进制（deps/）。
        for ancestor in exe.ancestors().skip(1) {
            paths.push(
                ancestor
                    .join("sonora-plugins")
                    .join("target/release/sonora_plugins.dll"),
            );
        }
    }
    if let Ok(custom) = std::env::var("SONORA_PLUGINS_DLL") {
        paths.push(PathBuf::from(custom));
    }
    paths
}

fn load_one(path: &Path) -> Result<LoadedPlugin, String> {
    let library = unsafe { Library::new(path) }.map_err(|e| format!("加载失败：{e}"))?;
    let abi: u32 = unsafe {
        let symbol: Symbol<extern "C" fn() -> u32> = library
            .get(b"sonora_plugin_abi")
            .map_err(|e| format!("缺少 sonora_plugin_abi：{e}"))?;
        symbol()
    };
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("plugin")
        .to_string();
    if abi > ABI_VERSION {
        return Err(format!("ABI v{abi} 高于本程序支持的 v{ABI_VERSION}，请升级声屿"));
    }
    if abi == 2 {
        let manifest: Value = unsafe {
            let symbol: Symbol<extern "C" fn() -> *const c_char> = library
                .get(b"sonora_plugin_manifest")
                .map_err(|e| format!("ABI v2 插件缺少 sonora_plugin_manifest：{e}"))?;
            let ptr = symbol();
            if ptr.is_null() {
                return Err("sonora_plugin_manifest 返回空".into());
            }
            let text = std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned();
            if let Ok(free) = library.get::<extern "C" fn(*mut c_char)>(b"sonora_plugin_free") {
                free(ptr as *mut c_char);
            }
            serde_json::from_str(&text).map_err(|e| format!("manifest 不是合法 JSON：{e}"))?
        };
        let name = manifest["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&stem)
            .trim()
            .to_string();
        let capabilities = manifest["capabilities"]
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| LEGACY_CAPABILITIES.iter().map(|s| s.to_string()).collect());
        let version = manifest["version"]
            .as_str()
            .unwrap_or("未知版本")
            .to_string();
        return Ok(LoadedPlugin {
            name,
            version,
            abi,
            capabilities,
            path: path.to_path_buf(),
            library,
        });
    }
    // v1 经典包：单一“歌词与封面源”能力集。
    let name: String = unsafe {
        match library.get::<extern "C" fn() -> *const c_char>(b"sonora_plugin_name") {
            Ok(symbol) => {
                let ptr = symbol();
                if ptr.is_null() {
                    stem.clone()
                } else {
                    std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            }
            Err(_) => stem.clone(),
        }
    };
    Ok(LoadedPlugin {
        name,
        version: "v1 经典包（兼容）".to_string(),
        abi,
        capabilities: LEGACY_CAPABILITIES.iter().map(|s| s.to_string()).collect(),
        path: path.to_path_buf(),
        library,
    })
}

/// 按能力列出已启用插件（启用表实时过滤，单个失败不影响其余）。
pub fn enabled_with_capability(capability: &str) -> Vec<Arc<LoadedPlugin>> {
    registry()
        .plugins
        .iter()
        .filter(|p| enabled(&p.name) && p.has_capability(capability))
        .cloned()
        .collect()
}

/// 歌词等在线能力是否可用（存在启用的对应插件）。
pub fn available() -> bool {
    !enabled_with_capability("lyrics_search").is_empty()
}

/// 扩展插件管理页展示条目。
#[derive(Debug, Serialize)]
pub struct PluginEntry {
    pub name: String,
    pub version: String,
    pub abi: u32,
    pub capabilities: Vec<String>,
    pub enabled: bool,
    pub path: String,
}

#[derive(Debug, Serialize)]
pub struct PluginInfo {
    pub available: bool,
    pub plugins: Vec<PluginEntry>,
    pub failed: Vec<FailedPlugin>,
    pub dir: Option<String>,
}

/// 插件管理页状态：每个插件一条（含启用态），加载失败的单独列出。
pub fn info() -> PluginInfo {
    let registry = registry();
    let plugins = registry
        .plugins
        .iter()
        .map(|p| PluginEntry {
            enabled: enabled(&p.name),
            name: p.name.clone(),
            version: p.version.clone(),
            abi: p.abi,
            capabilities: p.capabilities.clone(),
            path: p.path.display().to_string(),
        })
        .collect();
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("plugins").display().to_string()));
    PluginInfo {
        available: available(),
        plugins,
        failed: registry.failed.clone(),
        dir,
    }
}

/// 在线获取歌手简介：由具备 `artist_info` 能力的插件提供。
#[derive(Debug, Clone, Serialize)]
pub struct ArtistInfo {
    pub bio: String,
    pub source: Option<String>,
}

pub fn artist_info(name: &str) -> Result<Option<ArtistInfo>, String> {
    let mut any_supports = false;
    for plugin in registry().plugins.iter().filter(|p| p.has_capability("artist_info")) {
        any_supports = true;
        if !enabled(&plugin.name) {
            continue;
        }
        let data = plugin.call::<Value>("artist_info", serde_json::json!({"name": name}))?;
        let bio = data["bio"]
            .as_str()
            .or_else(|| data.as_str())
            .unwrap_or("")
            .trim();
        if bio.is_empty() {
            continue;
        }
        return Ok(Some(ArtistInfo {
            bio: bio.to_string(),
            source: data["source"].as_str().map(str::to_string),
        }));
    }
    if any_supports {
        Ok(None)
    } else {
        Err("当前没有插件支持歌手信息查询".into())
    }
}

/// 导入插件：把选中的 dll 复制进 plugins 目录并重新扫描。
/// 目标已存在且正被加载时 Windows 不允许覆盖，此时提示重启或改名。
pub fn import_plugin(source: &Path) -> Result<(), String> {
    let Some(file_name) = source.file_name().and_then(|n| n.to_str()) else {
        return Err("无效的插件文件名".into());
    };
    if !source.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case("dll")).unwrap_or(false) {
        return Err("请选择 .dll 插件文件".into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe
        .parent()
        .ok_or("无法定位程序目录")?
        .join("plugins");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(file_name);
    if target.exists() && std::fs::remove_file(&target).is_err() {
        return Err("同名插件已被占用：请重启应用后再替换，或改用其他文件名".into());
    }
    std::fs::copy(source, &target).map_err(|e| format!("复制插件失败：{e}"))?;
    reload();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_paths_cover_portable_and_dev_layouts() {
        let paths = candidate_paths();
        // exe 目录的单体兼容路径无条件存在；dev 回退同样无条件。
        assert!(paths.iter().any(|p| p.ends_with("sonora_plugins.dll")));
        assert!(paths.iter().any(|p| {
            p.ends_with("sonora-plugins/target/release/sonora_plugins.dll")
        }));
    }

    #[test]
    fn enable_map_defaults_to_enabled() {
        set_enable_map(HashMap::new());
        assert!(enabled("任意插件"));
        set_enable_map([("sonora_plugins".to_string(), false)].into());
        assert!(!enabled("sonora_plugins"));
        assert!(enabled("其他插件"));
        set_enable_map(HashMap::new());
    }

    #[test]
    fn registry_scans_without_failure_when_plugins_absent() {
        // 无插件环境下 registry 仍可用（空表）；有插件时至少加载一个且带歌词能力。
        let registry = registry();
        if !registry.plugins.is_empty() {
            assert!(registry
                .plugins
                .iter()
                .any(|p| p.has_capability("lyrics_search")));
        }
        let info = info();
        assert_eq!(info.available, available());
    }

    #[test]
    fn artist_info_reports_missing_support() {
        let result = artist_info("不存在的歌手");
        if enabled_with_capability("artist_info").is_empty() {
            if registry().plugins.iter().any(|p| p.has_capability("artist_info")) {
                assert!(matches!(result, Ok(None) | Err(_)));
            } else {
                assert!(result.is_err());
            }
        }
    }
}
