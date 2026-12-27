//! 播放控制命令：播放/暂停/切歌/进度/音量/模式/变速/EQ/淡入淡出/AB 循环/睡眠定时。

use tauri::State;

use crate::audio::io_bridge::OUT_RATE;
use crate::audio::EngineCommand;
use crate::error::{AppError, AppResult};
use crate::models::PlayerState;
use crate::state::AppState;

#[tauri::command]
pub async fn playback_action(
    state: State<'_, AppState>,
    action: String,
    keys: Option<Vec<String>>,
    before: Option<String>,
    number: Option<u64>,
) -> AppResult<PlayerState> {
    let (reply, receiver) = std::sync::mpsc::channel();
    state.engine.send(EngineCommand::Experience {
        action,
        keys: keys.unwrap_or_default(),
        before,
        number,
        reply,
    });
    tauri::async_runtime::spawn_blocking(move || {
        receiver
            .recv_timeout(std::time::Duration::from_secs(20))
            .map_err(|_| AppError::Other("播放操作超时，请核对当前状态后重试".into()))?
            .map_err(AppError::Invalid)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// Export bounded offline measurements, without changing the current track or audio settings.
#[tauri::command]
pub async fn export_audio_diagnostics(
    state: State<'_, AppState>,
    id: String,
    purpose: Option<String>,
) -> AppResult<Option<String>> {
    let track = state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    let device = state
        .engine
        .state
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?
        .output_device
        .clone();
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::AUDIO_DIAGNOSTICS);
    tauri::async_runtime::spawn_blocking(move || {
        let Some(parent) = crate::dialog_dirs::dialog(&db, &purpose)
            .set_title("选择音频诊断输出目录（新建子文件夹，源文件保留）")
            .pick_folder()
        else {
            return Ok(None);
        };
        crate::dialog_dirs::remember(&db, &purpose, &parent);
        let directory = parent.join(format!("Sonora-audio-{}", crate::util::new_id()));
        crate::audio::diagnostics::export(
            std::path::Path::new(&track.path),
            &directory,
            device.as_deref(),
        )
        .map_err(AppError::Other)?;
        Ok(Some(directory.to_string_lossy().to_string()))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 抽样解码并分析高频截止，判断无损容器是否存在有损转码特征。
#[tauri::command]
pub async fn analyze_audio_lossless(
    state: State<'_, AppState>,
    id: String,
) -> AppResult<crate::audio::lossless::SpectralReport> {
    let track = state
        .db
        .track(&id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::audio::lossless::analyze_file(std::path::Path::new(&track.path))
            .map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 播放一组曲目（构建队列）
#[tauri::command]
pub async fn play_tracks(
    state: State<'_, AppState>,
    ids: Vec<String>,
    index: usize,
    start_ms: Option<u64>,
) -> AppResult<()> {
    if ids.is_empty() {
        return Err(AppError::Invalid("队列为空".into()));
    }
    let idx = index.min(ids.len() - 1);
    let db = state.db.clone();
    let track = db
        .track(&ids[idx])?
        .ok_or_else(|| AppError::NotFound(format!("曲目不存在: {}", ids[idx])))?;
    state.engine.send(EngineCommand::Play {
        track: Box::new(track),
        queue: ids,
        index: idx,
        start_ms: start_ms.unwrap_or(0),
    });
    Ok(())
}

/// 默认应用直开音频：按标签临时构造曲目送引擎，不写库、不提取封面、不计收听统计。
#[tauri::command]
pub fn play_path(state: State<'_, AppState>, path: String) -> AppResult<()> {
    let file = std::path::PathBuf::from(&path);
    if !file.is_file() {
        return Err(AppError::NotFound(format!("文件不存在：{path}")));
    }
    if !crate::util::is_supported_format(&file) {
        return Err(AppError::Invalid(format!("不支持的音频格式：{path}")));
    }
    let parsed = crate::library::tags::parse_file(&file).map_err(AppError::Invalid)?;
    let title = if parsed.title.is_empty() {
        file.file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| "未知曲目".into())
    } else {
        parsed.title
    };
    let artist = parsed.artist;
    let album_artist = if parsed.album_artist.is_empty() {
        artist.clone()
    } else {
        parsed.album_artist
    };
    let track = crate::models::Track {
        id: format!("__tmp_{}", crate::util::new_id()),
        path,
        fingerprint: None,
        file_modified_ms: None,
        title,
        artist,
        album: parsed.album,
        album_artist,
        genre: parsed.genre,
        year: parsed.year,
        track_no: parsed.track_no,
        disc_no: parsed.disc_no,
        duration_ms: parsed.duration_ms,
        sample_rate: parsed.sample_rate,
        channels: parsed.channels.max(1),
        bit_depth: parsed.bit_depth,
        bitrate_kbps: parsed.bitrate_kbps,
        format: crate::util::format_name(&file),
        cover_path: None,
        file_size: std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0),
        date_added: crate::util::now_unix(),
        supported: true,
        cue_start_ms: 0,
        replay_gain_db: parsed.replay_gain_db,
        replay_gain_peak: parsed.replay_gain_peak,
    };
    state
        .engine
        .send(EngineCommand::PlayEphemeral {
            track: Box::new(track),
        });
    Ok(())
}

/// 追加到当前队列末尾
#[tauri::command]
pub fn enqueue(state: State<'_, AppState>, ids: Vec<String>) -> AppResult<()> {
    validate_queue_ids(&state, &ids)?;
    state
        .engine
        .send(EngineCommand::Enqueue { ids, next: false });
    Ok(())
}

fn validate_queue_ids(state: &AppState, ids: &[String]) -> AppResult<()> {
    for id in ids {
        let track = state
            .db
            .track(id)?
            .ok_or_else(|| AppError::NotFound("曲目已从音乐库移除".into()))?;
        if !track.supported {
            return Err(AppError::Invalid(format!("不支持播放：{}", track.title)));
        }
    }
    Ok(())
}

#[tauri::command]
pub fn play_next(state: State<'_, AppState>, ids: Vec<String>) -> AppResult<()> {
    validate_queue_ids(&state, &ids)?;
    state
        .engine
        .send(EngineCommand::Enqueue { ids, next: true });
    Ok(())
}

#[tauri::command]
pub fn queue_jump(state: State<'_, AppState>, index: usize) {
    state.engine.send(EngineCommand::QueueJump(index));
}

#[tauri::command]
pub fn queue_remove(state: State<'_, AppState>, index: usize) {
    state.engine.send(EngineCommand::QueueRemove(index));
}

#[tauri::command]
pub fn queue_clear_upcoming(state: State<'_, AppState>) {
    state.engine.send(EngineCommand::QueueClearUpcoming);
}

#[tauri::command]
pub fn pause(state: State<'_, AppState>) {
    state.engine.send(EngineCommand::Pause);
}

#[tauri::command]
pub fn resume(state: State<'_, AppState>) {
    state.engine.send(EngineCommand::Resume);
}

#[tauri::command]
pub fn toggle(state: State<'_, AppState>) {
    state.engine.send(EngineCommand::Toggle);
}

#[tauri::command]
pub fn stop(state: State<'_, AppState>) {
    state.engine.send(EngineCommand::Stop);
}

#[tauri::command]
pub fn next(state: State<'_, AppState>) {
    state.engine.send(EngineCommand::Next);
}

#[tauri::command]
pub fn prev(state: State<'_, AppState>) {
    state.engine.send(EngineCommand::Prev);
}

#[tauri::command]
pub fn seek(state: State<'_, AppState>, ms: u64) {
    state.engine.send(EngineCommand::Seek(ms));
}

#[tauri::command]
pub fn set_volume(state: State<'_, AppState>, volume: f64) -> AppResult<()> {
    if !(0.0..=1.0).contains(&volume) {
        return Err(AppError::Invalid("音量必须在 0~1 之间".into()));
    }
    state.engine.send(EngineCommand::SetVolume(volume));
    Ok(())
}

#[tauri::command]
pub fn set_muted(state: State<'_, AppState>, muted: bool) {
    state.engine.send(EngineCommand::SetMuted(muted));
}

/// 播放模式：sequential | shuffle | repeat-one | repeat-list
#[tauri::command]
pub fn set_mode(state: State<'_, AppState>, mode: String) -> AppResult<()> {
    if !matches!(
        mode.as_str(),
        "sequential" | "shuffle" | "repeat-one" | "repeat-list"
    ) {
        return Err(AppError::Invalid(format!("未知播放模式: {mode}")));
    }
    state.engine.send(EngineCommand::SetMode(mode));
    Ok(())
}

/// 变速倍率（0.25 ~ 4.0，保持音高）
#[tauri::command]
pub fn set_speed(state: State<'_, AppState>, speed: f64) -> AppResult<()> {
    if !(0.25..=4.0).contains(&speed) {
        return Err(AppError::Invalid("变速范围 0.25~4.0".into()));
    }
    state.engine.send(EngineCommand::SetSpeed(speed));
    Ok(())
}

/// 设置十段 EQ（dB）与总开关
#[tauri::command]
pub fn set_eq(state: State<'_, AppState>, gains: [f64; 10], enabled: bool) -> AppResult<()> {
    if gains
        .iter()
        .any(|g| !g.is_finite() || !(-crate::eq_profiles::EQ_GAIN_LIMIT..=crate::eq_profiles::EQ_GAIN_LIMIT).contains(g))
    {
        return Err(AppError::Invalid(format!(
            "EQ 增益范围 ±{} dB",
            crate::eq_profiles::EQ_GAIN_LIMIT as i32
        )));
    }
    state.engine.send(EngineCommand::SetEq(gains, enabled));
    Ok(())
}

/// 交叉淡入时长（毫秒，0 = 关闭）
#[tauri::command]
pub fn set_crossfade(state: State<'_, AppState>, ms: u32) -> AppResult<()> {
    if ms > 12000 {
        return Err(AppError::Invalid("交叉淡入最长 12 秒".into()));
    }
    state.engine.send(EngineCommand::SetCrossfade(ms));
    Ok(())
}

/// 无缝播放开关
#[tauri::command]
pub fn set_gapless(state: State<'_, AppState>, enabled: bool) {
    state.engine.send(EngineCommand::SetGapless(enabled));
}

/// AB 区间循环（毫秒；None 清除）
#[tauri::command]
pub fn set_ab_loop(state: State<'_, AppState>, ab: Option<(u64, u64)>) -> AppResult<()> {
    if let Some((a, b)) = ab {
        if b <= a {
            return Err(AppError::Invalid("B 点必须晚于 A 点".into()));
        }
    }
    state.engine.send(EngineCommand::SetAbLoop(ab));
    Ok(())
}

/// 标记当前播放位置为 A 点
#[tauri::command]
pub async fn mark_ab_a(state: State<'_, AppState>) -> AppResult<u64> {
    let st = playback_action(state, "mark-a".into(), None, None, None).await?;
    Ok(st.pending_a.unwrap_or(0))
}

/// 标记当前播放位置为 B 点（从已有 A 点或当前 A 起）
#[tauri::command]
pub async fn mark_ab_b(state: State<'_, AppState>) -> AppResult<(u64, u64)> {
    let st = playback_action(state, "mark-b".into(), None, None, None).await?;
    st.ab_loop
        .ok_or_else(|| AppError::Invalid("未能设置 AB 区间".into()))
}

/// 睡眠定时（秒；None 取消）
#[tauri::command]
pub fn set_sleep_timer(state: State<'_, AppState>, seconds: Option<u64>) -> AppResult<()> {
    if let Some(s) = seconds {
        if s == 0 || s > 24 * 3600 {
            return Err(AppError::Invalid("睡眠定时范围 1 秒 ~ 24 小时".into()));
        }
    }
    state.engine.send(EngineCommand::SetSleepTimer(seconds));
    Ok(())
}

/// 当前播放器状态快照
#[tauri::command]
pub async fn get_player_state(state: State<'_, AppState>) -> AppResult<PlayerState> {
    let st = state
        .engine
        .state
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(st.clone())
}

/// 最新频谱条（前端轮询，0..1）
#[tauri::command]
pub fn get_spectrum(state: State<'_, AppState>) -> AppResult<Vec<f32>> {
    let guard = state
        .engine
        .shared
        .spectrum
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    Ok(guard.clone())
}

/// 引擎输出采样率（前端可视化用）
#[tauri::command]
pub fn output_sample_rate() -> u32 {
    OUT_RATE
}
