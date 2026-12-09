use crate::{
    decrypt::{self, DecryptContext, DecryptJobs, DecryptSnapshot},
    error::{AppError, AppResult},
    state::AppState,
};
use std::path::PathBuf;
use tauri::State;

#[tauri::command]
pub fn decrypt_info(state: State<'_, AppState>) -> serde_json::Value {
    serde_json::json!({"available": decrypt::backend_path().is_some(), "output_dir": state.data_dir.join("decrypted")})
}

#[tauri::command]
pub fn get_decrypt_progress(jobs: State<'_, DecryptJobs>) -> DecryptSnapshot {
    jobs.snapshot()
}

#[tauri::command]
pub fn cancel_decrypt(jobs: State<'_, DecryptJobs>) {
    jobs.cancel();
}

#[tauri::command]
pub fn start_decrypt(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    jobs: State<'_, DecryptJobs>,
    paths: Vec<String>,
    output_dir: Option<String>,
    auto_import: bool,
) -> AppResult<String> {
    if let Err(message) = crate::data_package::ensure_not_packaging(&app) {
        return Err(crate::error::AppError::Invalid(message));
    }
    let backend = decrypt::backend_path().ok_or_else(|| {
        AppError::NotFound("未找到解密后台，请使用包含 qkkdecrypt 文件夹的完整便携包".into())
    })?;
    // 缺省/留空 = 跟随源文件所在文件夹；显式指定目录则固定输出到该处。
    let output = output_dir
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from);
    jobs.start(
        paths,
        output,
        auto_import,
        DecryptContext {
            data: state.data_dir.clone(),
            covers: state.covers_dir.clone(),
            db: state.db.clone(),
            backend,
            quality_merge: crate::state::Settings::load(&state.db).auto_quality_merge,
        },
    )
}

#[tauri::command]
pub async fn pick_encrypted_files(
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<Vec<String>> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::DECRYPT_FILES);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(files) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("选择加密音乐")
            .add_filter(
                "加密音乐",
                &[
                    "mflac", "mgg", "mmp4", "kwm", "kgm", "kgma", "kgg", "vpr", "ncm", "flac",
                ],
            )
            .pick_files()
        else {
            return Vec::new();
        };
        if let Some(first) = files.first() {
            crate::dialog_dirs::remember(&db, &purpose, first);
        }
        files
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}
