//! 歌词命令：读取持久化下载、文件身份备份与本地歌词，保存外挂 LRC。

use std::path::PathBuf;

use tauri::{Emitter, State};

use crate::error::{AppError, AppResult};
use crate::lyrics::{self, Lyrics};
use crate::state::AppState;

/// 归档当前保存的歌词为版本并设为活跃选择（store/import/外挂编辑共用）。
fn archive_active(
    dir: &std::path::Path,
    track: &crate::models::Track,
    lyric: &Lyrics,
    key: String,
    label: String,
) -> Result<(), String> {
    lyrics::save_for_record(dir, track, lyric)?;
    lyrics::versions::archive_version(dir, &track.id, key, label, lyric)?;
    Ok(())
}

// Serialize read/modify/write edits, including downloaded replacements and delay changes.
pub(crate) static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[tauri::command]
pub async fn import_lyrics(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    purpose: Option<String>,
) -> AppResult<Option<Lyrics>> {
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    let event_id = id.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::LYRICS_IMPORT);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("导入歌词（QRC 需已解密）")
            .add_filter("歌词", &["lrc", "yrc", "krc", "qrc", "ttml", "xml", "txt"])
            .pick_file()
        else {
            return Ok(None);
        };
        crate::dialog_dirs::remember(&db, &purpose, &path);
        if std::fs::metadata(&path)?.len() > 4 * 1024 * 1024 {
            return Err(AppError::Invalid("歌词文件超过 4 MB".into()));
        }
        let is_krc = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("krc"))
            .unwrap_or(false);
        // KRC 是二进制加密格式，走字节通道；其余格式仍按 UTF-8 文本读取
        let mut parsed = if is_krc {
            let bytes = std::fs::read(&path)
                .map_err(|e| AppError::Invalid(format!("无法读取歌词文件：{e}")))?;
            lyrics::krc::parse_krc_bytes(&bytes)
                .ok_or_else(|| AppError::Invalid("KRC 歌词解析失败".into()))?
        } else {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| AppError::Invalid(format!("无法读取 UTF-8 歌词：{e}")))?;
            lyrics::parse_format(
                &text,
                path.extension().and_then(|e| e.to_str()).unwrap_or(""),
            )
            .map_err(AppError::Invalid)?
        };
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound("歌曲不存在".into()))?;
        if let Some(old) = lyrics::load_for_record(&dir, &track) {
            parsed.user_delay_ms = old.user_delay_ms;
            if parsed.translations.is_empty() {
                parsed.translations = old.translations;
            }
        }
        let label = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| format!("本地导入 · {}", s.chars().take(24).collect::<String>()))
            .unwrap_or_else(|| "本地导入".into());
        let digest = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(serde_json::to_vec(&parsed.lines).map_err(|e| AppError::Other(e.to_string()))?))[..12].to_string()
        };
        archive_active(&dir, &track, &parsed, format!("import:{digest}"), label)
            .map_err(AppError::Other)?;
        Ok(Some(parsed))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    if matches!(result, Ok(Some(_))) {
        let _ = app.emit("lyrics-changed", event_id);
    }
    result
}

/// 获取歌曲歌词：下载缓存/随音频备份/内容指纹缓存，随后读取内嵌与 LRC。
#[tauri::command]
pub async fn get_lyrics(state: State<'_, AppState>, id: String) -> AppResult<Option<Lyrics>> {
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(track) = db.track(&id)? else {
            return Ok(None);
        };
        Ok(lyrics::load_for_record(&dir, &track))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 把 LRC 文本保存为音频同目录的外挂歌词文件
#[tauri::command]
pub async fn save_lyrics_file(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    lrc_text: String,
) -> AppResult<String> {
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    let event_id = id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let Some(track) = db.track(&id)? else {
            return Err(AppError::NotFound(format!("曲目不存在: {id}")));
        };
        let path = PathBuf::from(&track.path);
        let mut parsed = lyrics::split_bilingual(lyrics::parse_lrc(&lrc_text));
        // Editing originals does not destroy a separately downloaded translation.
        if parsed.translations.is_empty() {
            if let Some(old) = lyrics::load_for_record(&dir, &track) {
                parsed.translations = old.translations;
            }
        }
        if let Some(old) = lyrics::load_for_record(&dir, &track) {
            parsed.user_delay_ms = old.user_delay_ms;
        }
        let saved = lyrics::save_external(&path, &parsed)?;
        if !parsed.translations.is_empty() {
            crate::tag_tools::storage::with_path_lock(&path, || {
                std::fs::write(
                    path.with_extension("translated.lrc"),
                    lyrics::translation_lrc(&parsed),
                ).map_err(|e| e.to_string())
            }).map_err(AppError::Other)?;
        }
        lyrics::save_for_record(&dir, &track, &parsed)?;
        // 外挂 LRC 的手写内容也归档为版本：下载覆盖后仍可切回。
        archive_active(&dir, &track, &parsed, "edit:lrc".into(), "外挂 LRC".into())
            .map_err(AppError::Other)?;
        Ok(saved.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    if result.is_ok() {
        let _ = app.emit("lyrics-changed", event_id);
    }
    result
}

/// 解析 LRC 文本（前端编辑器实时预览）
#[tauri::command]
pub fn parse_lrc_text(text: String) -> Lyrics {
    lyrics::parse_lrc(&text)
}

/// 序列化为 LRC 文本
#[tauri::command]
pub fn to_lrc_text(lyric: Lyrics) -> String {
    lyrics::to_lrc(&lyric)
}

#[tauri::command]
pub async fn search_lyrics(
    state: State<'_, AppState>,
    id: String,
    title: String,
    artist: String,
) -> AppResult<lyrics::online::SearchResult> {
    let track = state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    if title.trim().is_empty() || title.len() > 500 || artist.len() > 500 {
        return Err(AppError::Invalid("请输入有效的歌名和歌手".into()));
    }
    tauri::async_runtime::spawn_blocking(move || {
        lyrics::online::search(title.trim(), artist.trim(), track.duration_ms)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))
}

#[tauri::command]
pub async fn download_lyrics(
    provider: String,
    remote_id: u64,
    token: Option<String>,
    plugin: Option<String>,
) -> AppResult<Lyrics> {
    tauri::async_runtime::spawn_blocking(move || {
        lyrics::online::download(
            &provider,
            remote_id,
            token.as_deref().unwrap_or(""),
            plugin.as_deref(),
        )
        .map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn store_lyrics(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    lyric: Lyrics,
    version_key: Option<String>,
    version_label: Option<String>,
) -> AppResult<lyrics::SaveResult> {
    let track = state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    if lyric.lines.is_empty() {
        return Err(AppError::Invalid("歌词为空".into()));
    }
    let dir = state.data_dir.clone();
    let event_id = id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let mut lyric = lyric;
        if let Some(old) = lyrics::load_for_record(&dir, &track) {
            lyric.user_delay_ms = old.user_delay_ms;
        }
        let saved = lyrics::save_for_record(&dir, &track, &lyric).map_err(AppError::Other)?;
        // 归档为可切换的歌词版本；前端下载时带 provider+remote_id 作为稳定 key，
        // 同一来源重复下载只覆盖该版本。缺省用内容指纹区分。
        let (key, label) = match (version_key, version_label) {
            (Some(key), label) => {
                let label = label.unwrap_or_else(|| "下载歌词".into());
                (key, label)
            }
            (None, _) => {
                use sha2::{Digest, Sha256};
                let digest = format!(
                    "{:x}",
                    Sha256::digest(
                        serde_json::to_vec(&lyric.lines)
                            .map_err(|e| AppError::Other(e.to_string()))?
                    )
                );
                let label = lyric.source.clone().unwrap_or_else(|| "下载歌词".into());
                (format!("download:{}", &digest[..12]), label)
            }
        };
        lyrics::versions::archive_version(&dir, &track.id, key, label, &lyric)
            .map_err(AppError::Other)?;
        Ok(saved)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    if result.is_ok() {
        let _ = app.emit("lyrics-changed", event_id);
    }
    result
}

#[tauri::command]
pub async fn set_lyrics_delay(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    delay_ms: i64,
) -> AppResult<Lyrics> {
    if !(-30_000..=30_000).contains(&delay_ms) {
        return Err(AppError::Invalid("歌词延迟范围为 -30 至 +30 秒".into()));
    }
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    let event_id = id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
        let mut lyric = lyrics::load_for_record(&dir, &track)
            .ok_or_else(|| AppError::NotFound("当前歌曲没有歌词".into()))?;
        lyric.user_delay_ms = delay_ms;
        lyrics::save_for_record(&dir, &track, &lyric).map_err(AppError::Other)?;
        Ok(lyric)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    if result.is_ok() {
        let _ = app.emit("lyrics-changed", event_id);
    }
    result
}

#[tauri::command]
pub async fn adjust_lyrics_delay(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    delta: i64,
) -> AppResult<Lyrics> {
    if ![-100, 100].contains(&delta) {
        return Err(AppError::Invalid("歌词延迟单步调整量仅支持 ±100 毫秒".into()));
    }
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    let event_id = id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
        let mut lyric = lyrics::load_for_record(&dir, &track)
            .ok_or_else(|| AppError::NotFound("当前歌曲没有歌词".into()))?;
        lyric.user_delay_ms = (lyric.user_delay_ms + delta).clamp(-30_000, 30_000);
        lyrics::save_for_record(&dir, &track, &lyric).map_err(AppError::Other)?;
        Ok(lyric)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    if result.is_ok() {
        let _ = app.emit("lyrics-changed", event_id);
    }
    result
}

/// 歌词版本信息：已下载/导入的版本列表、当前显式选择与本地可用来源。
#[derive(serde::Serialize)]
pub struct LyricsVersionsInfo {
    pub active_key: Option<String>,
    /// 当前活跃歌词的来源（Lyrics.source），如 `LRCLIB / 123456`
    pub active_source: Option<String>,
    pub versions: Vec<lyrics::LyricVersion>,
    pub local_sources: Vec<String>,
}

#[tauri::command]
pub async fn list_lyrics_versions(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<LyricsVersionsInfo> {
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
        let index = lyrics::versions::load_index(&dir, &track.id);
        let active_source = lyrics::load_for_record(&dir, &track).and_then(|l| l.source);
        Ok(LyricsVersionsInfo {
            active_key: index.active_key,
            active_source,
            versions: index.versions,
            local_sources: lyrics::versions::detect_local_sources(&track),
        })
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 切换歌词来源：`version:<key>` 切到已存版本，`local` 回退本地文件歌词。
#[tauri::command]
pub async fn set_lyrics_choice(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    key: String,
) -> AppResult<Lyrics> {
    let key = key
        .strip_prefix("version:")
        .map(str::to_string)
        .unwrap_or(key);
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    let event_id = id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
        lyrics::versions::set_choice(&dir, &track, &key).map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    let _ = app.emit("lyrics-changed", event_id);
    result
}

/// 删除一个已归档的歌词版本；删到当前版本时回落到最新的剩余版本。
/// 返回删除后真正生效的歌词（未影响当前版本时为 None）。
#[tauri::command]
pub async fn delete_lyrics_version(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
    key: String,
) -> AppResult<Option<Lyrics>> {
    let db = state.db.clone();
    let dir = state.data_dir.clone();
    let event_id = id.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = WRITE_LOCK
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let track = db
            .track(&id)?
            .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
        lyrics::versions::delete_version(&dir, &track, &key).map_err(AppError::Invalid)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?;
    if result.is_ok() {
        let _ = app.emit("lyrics-changed", event_id);
    }
    result
}

#[tauri::command]
pub async fn export_lyrics(
    state: State<'_, AppState>,
    lyric: Lyrics,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::LYRICS_EXPORT);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("导出歌词（原文、译文及双语 JSON）")
            .add_filter("LRC 歌词", &["lrc"])
            .set_file_name("lyrics.lrc")
            .save_file()
        else {
            return Ok(None);
        };
        crate::dialog_dirs::remember(&db, &purpose, &path);
        let path = path.with_extension("lrc");
        std::fs::write(&path, lyrics::to_lrc(&lyric))?;
        if !lyric.translations.is_empty() {
            std::fs::write(
                path.with_extension("translated.lrc"),
                lyrics::translation_lrc(&lyric),
            )?;
        }
        std::fs::write(
            path.with_extension("lyrics.json"),
            serde_json::to_vec_pretty(&lyric).map_err(|e| AppError::Other(e.to_string()))?,
        )?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
