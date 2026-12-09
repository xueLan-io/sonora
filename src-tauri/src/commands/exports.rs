//! 歌单导出与视频小窗的宿主能力。

use crate::error::{AppError, AppResult};

/// 把本地封面读成 data URL：canvas 直接用 asset:// 图片会被标记为 tainted，无法 toDataURL。
#[tauri::command]
pub fn cover_data_url(path: String) -> AppResult<String> {
    use base64::Engine;
    let bytes = std::fs::read(&path)?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(AppError::Invalid("封面文件过大".into()));
    }
    let extension = std::path::Path::new(&path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return Err(AppError::Invalid("不支持的封面格式".into())),
    };
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}



#[tauri::command]
pub async fn save_export_file(
    state: tauri::State<'_, crate::state::AppState>,
    name: String,
    data: String,
    binary: bool,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::EXPORT_FILE);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("导出歌单")
            .set_file_name(&name)
            .add_filter("歌单导出", if binary { &["png"] } else { &["txt"] })
            .save_file()
        else {
            return Ok(None);
        };
        let bytes = if binary {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|e| AppError::Other(e.to_string()))?
        } else {
            data.into_bytes()
        };
        std::fs::write(&path, bytes)?;
        crate::dialog_dirs::remember(&db, &purpose, &path);
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
