//! Wallpaper Engine 壁纸导入：只读取 project.json 清单与入口文件，
//! 支持 picture（走静态背景）与 video（WebView 原生 <video> 循环）两类；
//! scene/web 依赖 Wallpaper Engine 运行时，明确拒绝。
//!
//! 实现参考 MIT 许可项目 paperforge（Steam 目录发现/清单扫描）与
//! WallForge（只读 project.json，不修改壁纸包）的设计边界；不引用其代码，
//! 也不使用 GPL 许可的解析实现。

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    error::{AppError, AppResult},
    state::AppState,
};
use tauri::{Manager, State};

const MAX_PROJECT_BYTES: u64 = 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 30 * 1024 * 1024;
const MAX_VIDEO_BYTES: u64 = 800 * 1024 * 1024;
/// WebView2 原生 <video> 可稳定解码的容器；mkv/avi 等需外部解码器，导入即提示转换。
const WEB_VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "webm"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WallpaperCandidate {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub folder: String,
    pub preview: Option<String>,
    pub supported: bool,
    pub reason: String,
    /// 清单/入口/预览里最新的修改时间（Unix 秒）。前端靠它判断候选是否换过内容，
    /// 也给预览图缓存做 key，避免同一路径的旧图一直被复用。
    pub modified: u64,
    pub preview_modified: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WallpaperImport {
    /// 媒体内容哈希，用来在缓存里稳定识别同一张壁纸
    pub id: String,
    pub kind: String,
    pub title: String,
    pub media_path: String,
}

/// 按内容哈希复用 backgrounds 目录里已有的文件，避免重复导入生成副本。
/// 返回 `(路径, content_id)`。
fn cached_media(target_dir: &Path, bytes: &[u8], ext: &str) -> std::io::Result<(PathBuf, String, bool)> {
    let digest = Sha256::digest(bytes);
    let id = format!("{digest:x}");
    let direct = target_dir.join(format!("{id}.{ext}"));
    if direct.is_file() {
        return Ok((direct, id, true));
    }
    // 兼容旧版按 uuid 命名的副本：先按大小筛，再比哈希。
    for entry in std::fs::read_dir(target_dir)?.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        if std::fs::metadata(&path)?.len() != bytes.len() as u64 {
            continue;
        }
        if Sha256::digest(std::fs::read(&path)?).as_slice() == digest.as_slice() {
            return Ok((path, id, true));
        }
    }
    Ok((direct, id, false))
}

/// 只接受清单所在目录内的相对路径，拒绝 ../ 穿越与绝对/过长路径。
fn safe_relative(base: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.len() > 260 || Path::new(name).is_absolute() {
        return None;
    }
    let canonical = std::fs::canonicalize(base.join(name)).ok()?;
    let root = std::fs::canonicalize(base).ok()?;
    canonical.starts_with(root).then_some(canonical)
}

fn kind_of(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "video" => "video".into(),
        "picture" | "image" => "picture".into(),
        "scene" => "scene".into(),
        "web" => "web".into(),
        "application" => "application".into(),
        "" => "unknown".into(),
        other => other.to_string(),
    }
}

fn unsupported_reason(kind: &str) -> &'static str {
    match kind {
        "scene" => "场景壁纸需要 scene.pkg，未找到时无法渲染",
        "web" | "application" => "该类型需要 Wallpaper Engine 运行时，声屿暂不导入",
        "unknown" => "清单缺少 type 字段，无法识别壁纸类型",
        _ => "暂不支持的壁纸类型",
    }
}

fn read_project(folder: &Path) -> Result<(Value, String), AppError> {
    let project = folder.join("project.json");
    if !project.is_file() {
        return Err(AppError::NotFound("目录里没有 project.json，不是 Wallpaper Engine 壁纸".into()));
    }
    if std::fs::metadata(&project)?.len() > MAX_PROJECT_BYTES {
        return Err(AppError::Invalid("project.json 过大，已跳过".into()));
    }
    let value: Value = serde_json::from_slice(&std::fs::read(&project)?)
        .map_err(|e| AppError::Invalid(format!("project.json 格式错误：{e}")))?;
    Ok((value, project.to_string_lossy().into_owned()))
}

/// 文件修改时间（Unix 秒）；取不到就当 0，不因为时间戳失败而丢掉整个候选。
fn modified_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_secs())
        .unwrap_or(0)
}

fn inspect_folder(folder: &Path) -> Option<WallpaperCandidate> {
    let (value, _) = read_project(folder).ok()?;
    let id = folder.file_name()?.to_string_lossy().into_owned();
    let declared = value["title"].as_str().unwrap_or("").trim();
    let title = if declared.is_empty() { id.clone() } else { declared.to_string() };
    let kind = kind_of(value["type"].as_str().unwrap_or(""));
    let file = value["file"].as_str().unwrap_or("").trim();
    let media = safe_relative(folder, file).filter(|path| path.is_file());
    let preview = value["preview"]
        .as_str()
        .unwrap_or("")
        .trim();
    let preview = safe_relative(folder, preview)
        .filter(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned());
    let preview_modified = preview
        .as_deref()
        .map(|path| modified_secs(Path::new(path)))
        .unwrap_or(0);
    let modified = [
        modified_secs(&folder.join("project.json")),
        preview_modified,
        media.as_deref().map(modified_secs).unwrap_or(0),
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    // scene 壁纸的入口在 scene.pkg 内（project.json 的 file 指向包内的 scene.json），
    // 因此以 scene.pkg 是否存在作为可用性判断，而不是 file 这条磁盘路径。
    let scene_ready = kind == "scene" && folder.join("scene.pkg").is_file();
    let basic_supported = matches!(kind.as_str(), "picture" | "video") && media.is_some();
    let supported = basic_supported || scene_ready;
    let reason = if kind == "scene" {
        if scene_ready { "场景壁纸：实时渲染，粒子/脚本等复杂效果部分还原".into() } else { unsupported_reason(&kind).to_string() }
    } else if !matches!(kind.as_str(), "picture" | "video") {
        unsupported_reason(&kind).to_string()
    } else if media.is_none() {
        "清单指向的入口文件不存在".into()
    } else if kind == "video" {
        let ext = media
            .and_then(|p| p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase))
            .unwrap_or_default();
        if WEB_VIDEO_EXTENSIONS.contains(&ext.as_str()) {
            String::new()
        } else {
            "视频格式无法在应用内直接播放，请转成 mp4/webm".into()
        }
    } else {
        String::new()
    };
    let supported = supported && (kind == "scene" || reason.is_empty());
    Some(WallpaperCandidate {
        id,
        title,
        kind,
        folder: folder.to_string_lossy().into_owned(),
        preview,
        supported,
        reason,
        modified,
        preview_modified,
    })
}

/// 扫描用户选择的目录（创意工坊 content/431960 或 projects）下的壁纸候选。
#[tauri::command]
pub async fn scan_wallpapers(root: String) -> AppResult<Vec<WallpaperCandidate>> {
    tauri::async_runtime::spawn_blocking(move || -> AppResult<Vec<WallpaperCandidate>> {
        let root = std::fs::canonicalize(&root)?;
        if !root.is_dir() {
            return Err(AppError::Invalid("请选择壁纸所在文件夹".into()));
        }
        let mut folders = Vec::new();
        if root.join("project.json").is_file() {
            folders.push(root.clone());
        }
        for entry in std::fs::read_dir(&root)?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            }
        }
        folders.sort();
        // 同一个目录只算一个候选（选中的根目录本身可能也是壁纸）；
        // 内容改过的目录仍是同一个候选，靠 modified 让前端刷新标题与预览。
        let mut seen = std::collections::HashSet::new();
        Ok(folders
            .iter()
            .filter(|folder| seen.insert(std::fs::canonicalize(folder).unwrap_or_else(|_| (*folder).clone())))
            .filter_map(|folder| inspect_folder(folder))
            .collect())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 导入壁纸的入口文件到应用 backgrounds 目录；返回的数据由调用方写入设置。
#[tauri::command]
pub async fn import_wallpaper(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    folder: String,
) -> AppResult<WallpaperImport> {
    let data_dir = state.data_dir.clone();
    let (kind, title, path, id) = tauri::async_runtime::spawn_blocking(move || -> AppResult<(String, String, PathBuf, String)> {
        let folder = std::fs::canonicalize(folder)?;
        let (value, _) = read_project(&folder)?;
        let kind = kind_of(value["type"].as_str().unwrap_or(""));
        if kind != "picture" && kind != "video" {
            return Err(AppError::Invalid(unsupported_reason(&kind).into()));
        }
        let file = value["file"].as_str().unwrap_or("").trim();
        let source = safe_relative(&folder, file)
            .ok_or_else(|| AppError::Invalid("清单里的入口文件路径无效".into()))?;
        if !source.is_file() {
            return Err(AppError::NotFound("壁纸入口文件不存在".into()));
        }
        let bytes = std::fs::read(&source)?;
        let ext = if kind == "picture" {
            if bytes.len() as u64 > MAX_IMAGE_BYTES {
                return Err(AppError::Invalid("请选择小于 30 MB 的图片".into()));
            }
            if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                "png".to_string()
            } else if bytes.starts_with(b"\xff\xd8\xff") {
                "jpg".to_string()
            } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
                "webp".to_string()
            } else {
                return Err(AppError::Invalid("图片内容不是 PNG、JPEG 或 WebP".into()));
            }
        } else {
            if bytes.len() as u64 > MAX_VIDEO_BYTES {
                return Err(AppError::Invalid("视频超过 800 MB，暂不导入".into()));
            }
            let ext = source
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !WEB_VIDEO_EXTENSIONS.contains(&ext.as_str()) {
                return Err(AppError::Invalid("视频格式无法在应用内直接播放，请转成 mp4/webm".into()));
            }
            let valid = (ext == "mp4" || ext == "m4v") && bytes.get(4..8) == Some(b"ftyp")
                || ext == "webm" && bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]);
            if !valid {
                return Err(AppError::Invalid("视频文件内容与扩展名不符或已损坏".into()));
            }
            ext
        };
        let target_dir = data_dir.join("backgrounds");
        std::fs::create_dir_all(&target_dir)?;
        let (path, id, reused) = cached_media(&target_dir, &bytes, &ext)?;
        if !reused {
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            use std::io::Write;
            output.write_all(&bytes)?;
            output.sync_all()?;
        }
        let declared = value["title"].as_str().unwrap_or("").trim();
        let title = if declared.is_empty() {
            folder.file_name().unwrap_or_default().to_string_lossy().into_owned()
        } else {
            declared.to_string()
        };
        Ok((kind, title, path, id))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    app.asset_protocol_scope()
        .allow_file(&path)
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(WallpaperImport {
        id,
        kind,
        title,
        media_path: path.to_string_lossy().into_owned(),
    })
}

/// 从缓存中删除一个已不再使用的壁纸文件；只允许删 backgrounds 目录的直接子文件。
#[tauri::command]
pub fn remove_wallpaper_file(state: State<'_, AppState>, path: String) -> AppResult<()> {
    let target = PathBuf::from(&path);
    let parent = target.parent().ok_or_else(|| AppError::Invalid("壁纸路径无效".into()))?;
    let backgrounds = state.data_dir.join("backgrounds");
    let parent = std::fs::canonicalize(parent)?;
    let root = std::fs::canonicalize(&backgrounds)?;
    if parent != root {
        return Err(AppError::Invalid("只能删除应用内的壁纸缓存".into()));
    }
    if target.file_name().is_none() {
        return Err(AppError::Invalid("壁纸路径无效".into()));
    }
    match std::fs::remove_file(&target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(AppError::Other(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_kinds_are_classified() {
        assert_eq!(kind_of(" Video "), "video");
        assert_eq!(kind_of("picture"), "picture");
        assert_eq!(kind_of("Web"), "web");
        assert_eq!(kind_of(""), "unknown");
        assert_eq!(unsupported_reason("scene"), "场景壁纸需要 scene.pkg，未找到时无法渲染");
        assert_eq!(unsupported_reason("web"), "该类型需要 Wallpaper Engine 运行时，声屿暂不导入");
    }

    #[test]
    fn safe_relative_rejects_traversal_and_absolute_paths() {
        let base = std::env::temp_dir();
        assert!(safe_relative(&base, "../secret.txt").is_none());
        assert!(safe_relative(&base, &base.to_string_lossy()).is_none());
        assert!(safe_relative(&base, "").is_none());
    }

    #[test]
    fn cached_media_reuses_the_same_content_and_rejects_other_bytes() {
        let dir = std::env::temp_dir().join(format!("sonora-wallpaper-cache-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = b"wallpaper-content-for-cache-test";
        let (path, id, reused) = cached_media(&dir, bytes, "png").unwrap();
        assert!(!reused);
        assert_eq!(path, dir.join(format!("{id}.png")));
        // cached_media 只负责命名，落盘由调用方完成；复用判定依赖文件真的存在。
        std::fs::write(&path, bytes).unwrap();
        let (again, same_id, reused_again) = cached_media(&dir, bytes, "png").unwrap();
        assert!(reused_again);
        assert_eq!(same_id, id);
        assert_eq!(again, path);
        let (_, other_id, reused_other) = cached_media(&dir, b"different", "png").unwrap();
        assert!(!reused_other);
        assert_ne!(other_id, id);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 复现“改 project.json 标题后重新打开导入弹窗”的路径：扫描每次都重读清单，
    /// 标题与修改时间必须跟着变。真正的陈旧缓存只在内存里的预览图 key 上，
    /// 因此候选额外给出 modified / previewModified 供前端换 key。
    #[test]
    fn rescanning_reflects_edited_title_and_preview_mtime() {
        let root = std::env::temp_dir().join(format!("sonora-wallpaper-scan-{}", crate::util::new_id()));
        let folder = root.join("431960-sample");
        std::fs::create_dir_all(&folder).unwrap();
        let project = folder.join("project.json");
        std::fs::write(
            &project,
            format!(r#"{{"title":"{}","type":"picture","file":"a.png","preview":"p.png"}}"#, "旧标题"),
        )
        .unwrap();
        std::fs::write(folder.join("a.png"), b"png-bytes").unwrap();
        std::fs::write(folder.join("p.png"), b"preview-1").unwrap();
        let first = inspect_folder(&folder).unwrap();
        assert_eq!(first.title, "旧标题");
        assert_eq!(first.id, "431960-sample");
        assert!(first.modified > 0);
        let preview_before = first.preview_modified;
        assert!(preview_before > 0);

        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(
            &project,
            format!(r#"{{"title":"{}","type":"picture","file":"a.png","preview":"p.png"}}"#, "新标题"),
        )
        .unwrap();
        std::fs::write(folder.join("p.png"), b"preview-2").unwrap();
        let again = inspect_folder(&folder).unwrap();
        assert_eq!(again.title, "新标题", "扫描必须重读 project.json，不能返回旧标题");
        assert!(again.preview_modified > preview_before, "预览图换过内容，修改时间必须推进");
        assert!(again.modified >= first.modified);
        // id 仍是来源文件夹名：黑名单与场景缓存都靠它保持稳定。
        assert_eq!(again.id, first.id);
        std::fs::remove_dir_all(&root).ok();
    }
}
