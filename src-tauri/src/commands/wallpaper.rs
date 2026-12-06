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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WallpaperImport {
    pub kind: String,
    pub title: String,
    pub media_path: String,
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
        Ok(folders.iter().filter_map(|folder| inspect_folder(folder)).collect())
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
    let (kind, title, path) = tauri::async_runtime::spawn_blocking(move || -> AppResult<(String, String, PathBuf)> {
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
        let path = target_dir.join(format!("{}.{}", crate::util::new_id(), ext));
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        use std::io::Write;
        output.write_all(&bytes)?;
        output.sync_all()?;
        let declared = value["title"].as_str().unwrap_or("").trim();
        let title = if declared.is_empty() {
            folder.file_name().unwrap_or_default().to_string_lossy().into_owned()
        } else {
            declared.to_string()
        };
        Ok((kind, title, path))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    app.asset_protocol_scope()
        .allow_file(&path)
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(WallpaperImport {
        kind,
        title,
        media_path: path.to_string_lossy().into_owned(),
    })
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
}
