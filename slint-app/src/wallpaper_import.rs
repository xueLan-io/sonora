//! Wallpaper Engine 壁纸候选扫描与导入（set-look.005）。
//! 纯 std + serde_json + sha2，无 tauri 依赖；算法与 src-tauri/commands/wallpaper.rs
//! 同口径（同一份项目在两条 UI 路径上必须表现一致），只把 tauri 专属的
//! async_runtime / asset_protocol_scope / AppError 换成普通 Result。

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

const MAX_PROJECT_BYTES: u64 = 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 30 * 1024 * 1024;
const MAX_VIDEO_BYTES: u64 = 800 * 1024 * 1024;
const WEB_VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "webm"];

/// 候选行：Slint 弹层按这些字段渲染标题、类型、支持性与原因。
#[derive(Debug, Clone, Serialize)]
pub struct WallpaperCandidate {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub folder: String,
    pub supported: bool,
    pub reason: String,
    /// 预览图绝对路径（project.json 的 preview 字段或目录里的 preview.*；没有为空）。
    /// 导入弹窗的候选缩略图与导入后写入 settings.preview_path 都用它（S199/S200）。
    pub preview: String,
    pub preview_modified: u64,
}

/// 候选项的预览图：优先清单里的 preview 字段（限目录内），否则找默认 preview.*。
fn preview_of(folder: &Path, value: &Value) -> Option<(String, u64)> {
    if folder.is_file() {
        return None;
    }
    let declared = value["preview"].as_str().unwrap_or("").trim();
    let from_manifest = if declared.is_empty() {
        None
    } else {
        safe_relative(folder, declared).filter(|path| path.is_file())
    };
    let path = from_manifest.or_else(|| {
        ["preview.jpg", "preview.png", "preview.webp", "preview.jpeg", "preview.gif"]
            .iter()
            .map(|name| folder.join(name))
            .find(|path| path.is_file())
    })?;
    let modified = std::fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_secs())
        .unwrap_or(0);
    Some((path.to_string_lossy().into_owned(), modified))
}

fn modified_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|delta| delta.as_secs())
        .unwrap_or(0)
}

fn read_project(folder: &Path) -> Result<(Value, PathBuf), String> {
    let project = folder.join("project.json");
    if !project.is_file() {
        return Err("目录里没有 project.json，不是 Wallpaper Engine 壁纸".into());
    }
    if std::fs::metadata(&project)
        .map_err(|e| e.to_string())?
        .len()
        > MAX_PROJECT_BYTES
    {
        return Err("project.json 过大，已跳过".into());
    }
    let value: Value = serde_json::from_slice(&std::fs::read(&project).map_err(|e| e.to_string())?)
        .map_err(|e| format!("project.json 格式错误：{e}"))?;
    Ok((value, project))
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

fn inspect_folder(folder: &Path) -> Option<WallpaperCandidate> {
    if folder.is_file() {
        let ext = folder.extension()?.to_str()?.to_ascii_lowercase();
        if !WEB_VIDEO_EXTENSIONS.contains(&ext.as_str()) {
            return None;
        }
        let path = folder.to_string_lossy().into_owned();
        let supported = folder.metadata().ok()?.len() <= MAX_VIDEO_BYTES;
        return Some(WallpaperCandidate {
            id: format!("video-{:x}", Sha256::digest(path.as_bytes())),
            title: folder.file_stem()?.to_string_lossy().into_owned(),
            kind: "video".into(),
            folder: path,
            supported,
            reason: if supported {
                String::new()
            } else {
                "视频超过 800 MB".into()
            },
            preview: String::new(),
            preview_modified: 0,
        });
    }
    let (value, project) = read_project(folder).ok()?;
    let id = folder.file_name()?.to_string_lossy().into_owned();
    let declared = value["title"].as_str().unwrap_or("").trim();
    let title = if declared.is_empty() {
        id.clone()
    } else {
        declared.to_string()
    };
    let kind = kind_of(value["type"].as_str().unwrap_or(""));
    let file = value["file"].as_str().unwrap_or("").trim();
    let media = safe_relative(folder, file).filter(|path| path.is_file());
    let scene_ready = kind == "scene" && folder.join("scene.pkg").is_file();
    let basic_supported = matches!(kind.as_str(), "picture" | "video") && media.is_some();
    let supported = basic_supported || scene_ready;
    let reason = if kind == "scene" {
        if scene_ready {
            "场景壁纸：实时渲染，粒子/脚本等复杂效果部分还原".into()
        } else {
            unsupported_reason(&kind).to_string()
        }
    } else if !matches!(kind.as_str(), "picture" | "video") {
        unsupported_reason(&kind).to_string()
    } else if media.is_none() {
        "清单指向的入口文件不存在".into()
    } else if kind == "video" {
        let ext = media
            .and_then(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
            })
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
    let _ = project;
    // S199/S200：候选预览图随扫描一并给出（弹窗缩略图 + 导入后 preview_path）。
    let (preview, preview_modified) = preview_of(folder, &value).unwrap_or_default();
    let _ = modified_secs(&folder.join("project.json"));
    Some(WallpaperCandidate {
        id,
        title,
        kind,
        folder: folder.to_string_lossy().into_owned(),
        supported,
        reason,
        preview,
        preview_modified,
    })
}

/// 扫描用户选择的目录（创意工坊 content/431960 或 projects）下的壁纸候选。
pub fn scan(root: &Path) -> Result<Vec<WallpaperCandidate>, String> {
    let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    if !root.is_dir() {
        return Err("请选择壁纸所在文件夹".into());
    }
    let mut folders = Vec::new();
    if root.join("project.json").is_file() {
        folders.push(root.clone());
    }
    for entry in std::fs::read_dir(&root)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        if entry.path().is_dir() || !root.join("project.json").is_file() {
            folders.push(entry.path());
        }
    }
    folders.sort();
    let mut seen = std::collections::HashSet::new();
    Ok(folders
        .iter()
        .filter(|folder| {
            seen.insert(std::fs::canonicalize(folder).unwrap_or_else(|_| (*folder).clone()))
        })
        .filter_map(|folder| inspect_folder(folder))
        .collect())
}

fn cached_media(
    target_dir: &Path,
    bytes: &[u8],
    ext: &str,
) -> std::io::Result<(PathBuf, String, bool)> {
    let digest = Sha256::digest(bytes);
    let id = format!("{digest:x}");
    let direct = target_dir.join(format!("{id}.{ext}"));
    if direct.is_file() {
        return Ok((direct, id, true));
    }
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

/// 导入结果：调用方据此写 settings.wallpapers / wallpaper。
pub struct ImportedWallpaper {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub media_path: String,
    /// 预览图路径与修改时间（写 settings.preview_path / preview_modified，S199）。
    pub preview_path: Option<String>,
    pub preview_modified: Option<u64>,
}

/// 把壁纸入口文件复制到 data/backgrounds，内容寻址复用。
pub fn import(folder: &Path, data_dir: &Path) -> Result<ImportedWallpaper, String> {
    let folder = std::fs::canonicalize(folder).map_err(|e| e.to_string())?;
    let value = if folder.is_file() {
        serde_json::json!({"type":"video","title":folder.file_stem().unwrap_or_default().to_string_lossy()})
    } else {
        read_project(&folder)?.0
    };
    let kind = kind_of(value["type"].as_str().unwrap_or(""));
    if kind == "scene" {
        let scene = sonora_core::scene::prepare_scene_sync(
            &folder.to_string_lossy(),
            &data_dir.to_string_lossy(),
        )
        .map_err(|e| e.to_string())?;
        let (preview_path, preview_modified) = preview_of(&folder, &value).map_or((None, None), |(path, m)| (Some(path), Some(m)));
        return Ok(ImportedWallpaper {
            id: scene.id,
            title: scene.title,
            kind,
            media_path: scene.manifest_path,
            preview_path,
            preview_modified,
        });
    }
    if kind != "picture" && kind != "video" {
        return Err(unsupported_reason(&kind).into());
    }
    let file = value["file"].as_str().unwrap_or("").trim();
    let source = if folder.is_file() {
        folder.clone()
    } else {
        safe_relative(&folder, file).ok_or_else(|| "清单里的入口文件路径无效".to_string())?
    };
    if source.metadata().map_err(|e| e.to_string())?.len() > MAX_VIDEO_BYTES {
        return Err("壁纸超过 800 MB".into());
    }
    if !source.is_file() {
        return Err("壁纸入口文件不存在".into());
    }
    let bytes = std::fs::read(&source).map_err(|e| e.to_string())?;
    let ext = if kind == "picture" {
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err("请选择小于 30 MB 的图片".into());
        }
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            "png".to_string()
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            "jpg".to_string()
        } else if bytes.starts_with(&[b'R', b'I', b'F', b'F']) && bytes.get(8..12) == Some(b"WEBP")
        {
            "webp".to_string()
        } else {
            return Err("图片内容不是 PNG、JPEG 或 WebP".into());
        }
    } else {
        if bytes.len() as u64 > MAX_VIDEO_BYTES {
            return Err("视频超过 800 MB，暂不导入".into());
        }
        let ext = source
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !WEB_VIDEO_EXTENSIONS.contains(&ext.as_str()) {
            return Err("视频格式无法在应用内直接播放，请转成 mp4/webm".into());
        }
        let valid = ((ext == "mp4" || ext == "m4v") && bytes.get(4..8) == Some(b"ftyp"))
            || (ext == "webm" && bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]));
        if !valid {
            return Err("视频文件内容与扩展名不符或已损坏".into());
        }
        ext
    };
    let target_dir = data_dir.join("backgrounds");
    std::fs::create_dir_all(&target_dir).map_err(|e| e.to_string())?;
    let (path, id, reused) = cached_media(&target_dir, &bytes, &ext).map_err(|e| e.to_string())?;
    if !reused {
        use std::io::Write;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        output.write_all(&bytes).map_err(|e| e.to_string())?;
        output.sync_all().map_err(|e| e.to_string())?;
    }
    let declared = value["title"].as_str().unwrap_or("").trim();
    let title = if declared.is_empty() {
        folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    } else {
        declared.to_string()
    };
    let (preview_path, preview_modified) = preview_of(&folder, &value).map_or((None, None), |(path, m)| (Some(path), Some(m)));
    Ok(ImportedWallpaper {
        id,
        kind,
        title,
        media_path: path.to_string_lossy().into_owned(),
        preview_path,
        preview_modified,
    })
}
