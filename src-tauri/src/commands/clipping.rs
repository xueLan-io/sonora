use crate::{
    error::{AppError, AppResult},
    state::AppState,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{Manager, State};

#[derive(Default)]
pub struct ClipSessions(Mutex<HashMap<String, Arc<ClipSession>>>);
struct ClipSession {
    source: PathBuf,
    directory: PathBuf,
    duration_ms: u64,
    size: u64,
    modified: Option<std::time::SystemTime>,
    cancel: AtomicBool,
    work: Mutex<ClipWork>,
}
#[derive(Default)]
struct ClipWork {
    wave: Option<crate::audio::clip_preview::Waveform>,
    output: Option<PathBuf>,
    output_proxy: Option<PathBuf>,
    serial: u64,
    segments: Vec<PathBuf>,
}
impl Drop for ClipSession {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}
impl ClipSession {
    fn check(&self) -> AppResult<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(AppError::Invalid("剪辑窗口已关闭".into()));
        }
        let metadata = std::fs::metadata(&self.source)?;
        if metadata.len() != self.size || metadata.modified().ok() != self.modified {
            return Err(AppError::Invalid("音频文件已改变，请重新打开剪辑".into()));
        }
        Ok(())
    }
}
impl ClipSessions {
    pub fn active(&self) -> bool {
        self.0.lock().map(|s| !s.is_empty()).unwrap_or(true)
    }
    fn get(&self, id: &str) -> AppResult<Arc<ClipSession>> {
        self.0
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?
            .get(id)
            .cloned()
            .ok_or_else(|| AppError::NotFound("剪辑窗口已关闭，请重新打开".into()))
    }
}

#[tauri::command]
pub fn open_clip_session(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    sessions: State<'_, ClipSessions>,
    id: String,
) -> AppResult<String> {
    let track = state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("歌曲不存在".into()))?;
    let source = PathBuf::from(&track.path);
    let extension = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !["wav", "mp3", "flac", "aac"].contains(&extension.as_str()) {
        return Err(AppError::Invalid(
            "此格式暂不支持无重编码剪辑；支持 WAV、MP3、FLAC 和 AAC ADTS".into(),
        ));
    }
    let metadata = std::fs::metadata(&source)?;
    if metadata.len() > 1024 * 1024 * 1024 {
        return Err(AppError::Invalid("原生剪辑单个输入暂限 1 GiB".into()));
    }
    let id = crate::util::new_id();
    let directory = state.data_dir.join("clip-previews").join(&id);
    std::fs::create_dir_all(&directory)?;
    app.asset_protocol_scope()
        .allow_directory(&directory, true)
        .map_err(|e| AppError::Other(e.to_string()))?;
    let session = Arc::new(ClipSession {
        source,
        directory,
        duration_ms: track.duration_ms,
        size: metadata.len(),
        modified: metadata.modified().ok(),
        cancel: AtomicBool::new(false),
        work: Mutex::new(ClipWork::default()),
    });
    sessions
        .0
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?
        .insert(id.clone(), session);
    Ok(id)
}

#[tauri::command]
pub fn close_clip_session(sessions: State<'_, ClipSessions>, session_id: String) -> AppResult<()> {
    if let Some(session) = sessions
        .0
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?
        .remove(&session_id)
    {
        session.cancel.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[tauri::command]
pub async fn load_clip_waveform(
    sessions: State<'_, ClipSessions>,
    session_id: String,
) -> AppResult<crate::audio::clip_preview::Waveform> {
    let session = sessions.get(&session_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut work = session
            .work
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        session.check()?;
        if let Some(wave) = &work.wave {
            return Ok(wave.clone());
        }
        let wave = crate::audio::clip_preview::prepare(
            &session.source,
            &session.directory.join("source.wav"),
            session.duration_ms,
            &session.cancel,
        )
        .map_err(AppError::Other)?;
        session.check()?;
        work.wave = Some(wave.clone());
        Ok(wave)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn clip_bounds(
    sessions: State<'_, ClipSessions>,
    session_id: String,
    start_ms: u64,
    end_ms: u64,
) -> AppResult<crate::audio::clip::ClipBounds> {
    let session = sessions.get(&session_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let _work = session
            .work
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        session.check()?;
        let bounds = crate::audio::clip::inspect(&session.source, start_ms, end_ms)
            .map_err(AppError::Other)?;
        session.check()?;
        Ok(bounds)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn preview_clip(
    sessions: State<'_, ClipSessions>,
    session_id: String,
    start_ms: u64,
    end_ms: u64,
    result: bool,
) -> AppResult<String> {
    let session = sessions.get(&session_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut work = session
            .work
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        if session.cancel.load(Ordering::Relaxed) {
            return Err(AppError::Invalid("剪辑窗口已关闭".into()));
        }
        if result {
            if let Some(path) = &work.output_proxy {
                return Ok(path.to_string_lossy().into_owned());
            }
            let output = work
                .output
                .as_ref()
                .ok_or_else(|| AppError::Invalid("尚未导出片段".into()))?;
            let proxy = session
                .directory
                .join(format!("result-{}.wav", crate::util::new_id()));
            crate::audio::clip_preview::prepare(
                output,
                &proxy,
                end_ms.saturating_sub(start_ms),
                &session.cancel,
            )
            .map_err(AppError::Other)?;
            let path = proxy.to_string_lossy().into_owned();
            work.output_proxy = Some(proxy);
            return Ok(path);
        }
        session.check()?;
        let wave = work
            .wave
            .as_ref()
            .ok_or_else(|| AppError::Invalid("波形尚未加载".into()))?;
        let path = session
            .directory
            .join(format!("segment-{}.wav", work.serial));
        crate::audio::clip_preview::segment(
            &session.directory.join("source.wav"),
            &path,
            wave,
            start_ms,
            end_ms,
            &session.cancel,
        )
        .map_err(AppError::Other)?;
        work.serial += 1;
        work.segments.push(path.clone());
        while work.segments.len() > 2 {
            let old = work.segments.remove(0);
            let _ = std::fs::remove_file(old);
        }
        Ok(path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub async fn clip_audio(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    sessions: State<'_, ClipSessions>,
    id: String,
    start_ms: u64,
    end_ms: u64,
    session_id: Option<String>,
    purpose: Option<String>,
) -> AppResult<Option<crate::audio::clip::ClipReport>> {
    if let Err(message) = crate::data_package::ensure_not_packaging(&app) {
        return Err(AppError::Invalid(message));
    }
    let track = state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("歌曲不存在".into()))?;
    let session = session_id.map(|id| sessions.get(&id)).transpose()?;
    if let Some(session) = &session {
        session.check()?;
        if session.source != std::path::Path::new(&track.path) {
            return Err(AppError::Invalid("剪辑会话与歌曲不一致".into()));
        }
    }
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::CLIP_EXPORT);
    tauri::async_runtime::spawn_blocking(move || {
        let source = std::path::Path::new(&track.path);
        let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !["wav", "mp3", "flac", "aac"].contains(&ext.to_ascii_lowercase().as_str()) {
            return Err(AppError::Invalid(
                "原生剪辑支持 WAV、MP3、FLAC、AAC ADTS；MP4/M4A 容器尚不支持".into(),
            ));
        }
        let name = format!(
            "{}-clip.{ext}",
            source.file_stem().unwrap_or_default().to_string_lossy()
        );
        let Some(destination) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("另存剪辑（只创建新文件）")
            .set_file_name(name)
            .add_filter("原格式音频", &[ext])
            .save_file()
        else {
            return Ok(None);
        };
        crate::dialog_dirs::remember(&db, &purpose, &destination);
        if let Some(session) = &session {
            session.check()?;
        }
        let report = crate::audio::clip::clip(source, &destination, start_ms, end_ms)
            .map_err(AppError::Other)?;
        if let Some(session) = &session {
            let mut work = session
                .work
                .lock()
                .map_err(|e| AppError::Other(e.to_string()))?;
            if let Some(old) = work.output_proxy.take() {
                let _ = std::fs::remove_file(old);
            }
            work.output = Some(destination);
        }
        Ok(Some(report))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}
