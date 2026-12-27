//! 设置命令：主题/外观/设备/文件夹等持久化设置。

use tauri::{Emitter, Manager, State};

use crate::audio;
use crate::eq_profiles::{self, EqCatalog, EQ_GAIN_LIMIT};
use crate::error::{AppError, AppResult};
use crate::state::{AppState, Settings};
use crate::util;

/// 读取全部设置
#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> AppResult<Settings> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || Ok(Settings::load(&db)))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// 保存全部设置（前端整体提交）
#[tauri::command]
pub async fn save_settings(
    app: tauri::AppHandle,
    _state: State<'_, AppState>,
    settings: Settings,
) -> AppResult<()> {
    validate(&settings)?;
    let mut patch = serde_json::to_value(settings).map_err(|e| AppError::Other(e.to_string()))?;
    // Folder mutations have their own commands and must survive a full UI save.
    patch.as_object_mut().unwrap().remove("music_folders");
    tauri::async_runtime::spawn_blocking(move || commit_patch(&app, patch).map(|_| ()))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

/// Merge only changed fields while holding the same lock used by folder mutations.
#[tauri::command]
pub async fn patch_settings(
    app: tauri::AppHandle,
    _state: State<'_, AppState>,
    patch: serde_json::Value,
) -> AppResult<Settings> {
    tauri::async_runtime::spawn_blocking(move || commit_patch(&app, patch))
        .await
        .map_err(|e| AppError::Other(e.to_string()))?
}

pub(crate) fn commit_patch(app: &tauri::AppHandle, patch: serde_json::Value) -> AppResult<Settings> {
    let state = app.state::<AppState>();
    // 强制独占开关也必须触发输出重建：否则用户从“已回退共享”的运行态打开开关时，
    // 只会禁止以后的自动切换，却不会把当前输出拉回独占，看起来像开关无效。
    // 声道映射同样要重建输出：布局只在开会话时协商，不重建就听不到变化。
    let audio_change = patch.get("output_device").is_some()
        || patch.get("wasapi_exclusive").is_some()
        || patch.get("disable_exclusive_auto_switch").is_some()
        || patch.get("channel_mapping").is_some();
    // Audio transactions are serialized separately. The settings lock remains
    // available to volume, appearance and folder mutations during driver waits.
    let _audio_guard = if audio_change {
        Some(
            state
                .engine
                .output_config_lock
                .lock()
                .map_err(|e| AppError::Other(e.to_string()))?,
        )
    } else {
        None
    };
    let previous = {
        let _guard = state
            .settings_lock
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        Settings::load(&state.db)
    };
    let requested = merge_patch(previous.clone(), patch.clone())?;
    // 必须在输出重建之前让引擎看到新值：否则刚打开开关的那次重建仍会按旧值
    // 回退共享，用户就会看到“开关开了却还是受系统音量控制”。
    state
        .engine
        .shared
        .exclusive_auto_switch_disabled
        .store(requested.disable_exclusive_auto_switch, std::sync::atomic::Ordering::Relaxed);
    // 声道策略同理：引擎重开会话时按它推导目标布局。
    state.engine.shared.channel_mapping.store(
        crate::audio::format::MappingPolicy::from_setting(&requested.channel_mapping).as_u8(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let (previous_output, patch) = if audio_change {
        let switch = state
            .engine
            .configure_output(requested.output_device.clone(), requested.wasapi_exclusive)
            .map_err(AppError::Other)?;
        // 持久化用户请求值而不是落地值：独占失败避让到共享只影响运行态，
        // 引擎的自动恢复（退避探测/设备事件）负责按意图切回，设置里保留
        // 用户的选择，避免“失败一次就永久降级”。
        (Some(switch.rollback), patch)
    } else {
        (None, patch)
    };
    let result = (|| {
        let _guard = state
            .settings_lock
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let latest = Settings::load(&state.db);
        let settings = merge_patch(latest.clone(), patch.clone())?;
        if patch.get("global_shortcuts").is_some() {
            crate::system_controls::configure(app, &settings.global_shortcuts)
                .map_err(AppError::Invalid)?;
        }
        let json = serde_json::to_string(&settings).map_err(|e| AppError::Other(e.to_string()))?;
        if let Err(error) = state.db.set_setting("app_settings", &json) {
            if patch.get("global_shortcuts").is_some() {
                let _ = crate::system_controls::configure(app, &latest.global_shortcuts);
            }
            return Err(error);
        }
        // 维护事件循环使用的内存镜像（见 AppState::close_to_tray 注释）。
        if let Some(value) = patch.get("close_to_tray").and_then(|v| v.as_bool()) {
            state
                .close_to_tray
                .store(value, std::sync::atomic::Ordering::Release);
        }
        Ok(settings)
    })();
    let settings = finish_output_change(result, previous_output, |config| {
        state.engine.restore_output(config)
    })?;
    // 桌面歌词推送节流间隔跟随最终生效的设置（patch 可能携带 desktop_lyrics）。
    state
        .engine
        .desktop_rate
        .set_interval_ms(crate::audio::desktop_interval_ms(&settings.desktop_lyrics));
    // 响度均衡开关实时生效
    state
        .engine
        .shared
        .replay_gain_enabled
        .store(settings.replay_gain, std::sync::atomic::Ordering::Release);
    // 设备接入策略实时生效：引擎巡检即时读取，改完无需重启
    if let Some(policy) = patch.get("device_switch_policy").and_then(|v| v.as_str()) {
        state.engine.shared.device_switch_policy.store(
            crate::audio::shared::DeviceSwitchPolicy::parse(policy).as_u8(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    // 插件启用表实时生效：调用侧按能力过滤时读取
    if patch.get("plugin_enable").is_some() {
        crate::plugins::set_enable_map(settings.plugin_enable.clone());
    }
    if settings.lyric_mode != previous.lyric_mode {
        // Persistence is already committed. A secondary window failure must
        // not report that the audio transaction itself was rolled back.
        if let Err(error) = crate::commands::desktop_lyrics::resize_existing(app, &settings) {
            eprintln!("桌面歌词尺寸更新失败：{error}");
        }
    }
    let _ = app.emit(
        "settings-updated",
        serde_json::json!({"patch":patch,"settings":settings}),
    );
    Ok(settings)
}

/// 扩展插件是否可用（在线歌词/在线封面由外置 dll 提供）。
#[tauri::command]
pub async fn plugins_available() -> bool {
    crate::plugins::available()
}

/// 是否存在启用的插件提供指定能力（如 artist_info），供入口按钮精确置灰。
#[tauri::command]
pub async fn plugins_has_capability(capability: String) -> bool {
    !crate::plugins::enabled_with_capability(&capability).is_empty()
}

/// 插件管理页的状态信息：每个插件一条（名称/版本/能力/开关/路径）。
#[tauri::command]
pub async fn plugins_info() -> crate::plugins::PluginInfo {
    crate::plugins::info()
}

/// 切换单个插件的启用状态并持久化。
#[tauri::command]
pub async fn plugins_toggle(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    name: String,
    enabled: bool,
) -> AppResult<Settings> {
    let db = state.db.clone();
    let settings_lock = state.settings_lock.clone();
    let settings = tauri::async_runtime::spawn_blocking(
        move || -> Result<Settings, AppError> {
            let _guard = settings_lock
                .lock()
                .map_err(|e| AppError::Other(e.to_string()))?;
            let mut settings = Settings::load(&db);
            settings.plugin_enable.insert(name.clone(), enabled);
            db.set_setting(
                "app_settings",
                &serde_json::to_string(&settings)
                    .map_err(|e| AppError::Other(e.to_string()))?,
            )?;
            crate::plugins::set_enable_map(settings.plugin_enable.clone());
            Ok(settings)
        },
    )
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
    ?;
    let _ = app.emit(
        "settings-updated",
        serde_json::json!({"patch":{"plugin_enable":settings.plugin_enable},"settings":settings}),
    );
    Ok(settings)
}

/// 导入插件：选择 dll，复制到 plugins 目录并重新扫描。
#[tauri::command]
pub async fn plugins_import(
    state: State<'_, AppState>,
    purpose: Option<String>,
) -> AppResult<crate::plugins::PluginInfo> {
    let db = state.db.clone();
    let purpose = crate::dialog_dirs::resolve(purpose.as_deref(), crate::dialog_dirs::PLUGIN);
    let result = tauri::async_runtime::spawn_blocking(
        move || -> Result<Option<crate::plugins::PluginInfo>, AppError> {
            let Some(path) = crate::dialog_dirs::dialog(&db, &purpose)
                .set_title("导入扩展插件（.dll）")
                .add_filter("声屿扩展插件", &["dll"])
                .pick_file()
            else {
                return Ok(None);
            };
            crate::dialog_dirs::remember(&db, &purpose, &path);
            crate::plugins::import_plugin(&path).map_err(AppError::Other)?;
            Ok(Some(crate::plugins::info()))
        },
    )
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
    ?;
    Ok(result.unwrap_or_else(|| crate::plugins::info()))
}

/// 打开插件目录（诊断与手动安装）。
#[tauri::command]
pub async fn plugins_open_dir() -> AppResult<String> {
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("plugins")))
        .ok_or_else(|| AppError::Other("无法定位程序目录".into()))?;
    std::fs::create_dir_all(&dir).map_err(|e| AppError::Other(e.to_string()))?;
    let path = dir.display().to_string();
    crate::commands::library::reveal_in_file_manager(path.clone())?;
    Ok(path)
}

/// 运行时独占/共享热切换（不经过设置页整体保存）。成功后持久化实际生效的模式；
/// 持久化失败会把输出回滚到切换前的配置。
#[tauri::command]
pub async fn switch_output_mode(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    exclusive: bool,
) -> AppResult<Settings> {
    let engine = state.engine.clone();
    let db = state.db.clone();
    // 切换内部最长等待 25 秒（含持久化失败回滚），必须离开 tokio worker 线程执行。
    let (landed, settings) = tauri::async_runtime::spawn_blocking(move || {
        let _audio_guard = engine
            .output_config_lock
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let switch = engine.switch_output_mode(exclusive).map_err(AppError::Other)?;
        let landed = switch.landed.clone();
        let result = (|| {
            let _guard = engine
                .settings_lock
                .lock()
                .map_err(|e| AppError::Other(e.to_string()))?;
            let mut latest = Settings::load(&db);
            // 持久化用户请求的模式：避让/失败的共享回退只影响运行态，
            // 引擎会按意图自动恢复独占，不在这里降级用户设置。
            latest.wasapi_exclusive = exclusive;
            latest.output_device = landed.device.clone();
            let json = serde_json::to_string(&latest).map_err(|e| AppError::Other(e.to_string()))?;
            db.set_setting("app_settings", &json)?;
            Ok::<Settings, AppError>(latest)
        })();
        let settings =
            finish_output_change(result, Some(switch.rollback), |config| {
                engine.restore_output(config)
            })?;
        Ok::<_, AppError>((landed, settings))
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))??;
    let _ = app.emit(
        "settings-updated",
        serde_json::json!({
            "patch":{"wasapi_exclusive":exclusive,"output_device":landed.device},
            "settings":settings
        }),
    );
    Ok(settings)
}

fn finish_output_change(
    result: AppResult<Settings>,
    previous: Option<audio::OutputConfig>,
    restore: impl FnOnce(audio::OutputConfig) -> Result<(), String>,
) -> AppResult<Settings> {
    match result {
        Ok(settings) => Ok(settings),
        Err(error) => {
            if let Some(config) = previous {
                if let Err(rollback) = restore(config) {
                    return Err(AppError::Other(format!(
                        "{error}；恢复原输出失败：{rollback}"
                    )));
                }
            }
            Err(error)
        }
    }
}

fn merge_patch(previous: Settings, patch: serde_json::Value) -> AppResult<Settings> {
    let mut value = serde_json::to_value(&previous).map_err(|e| AppError::Other(e.to_string()))?;
    let fields = patch
        .as_object()
        .ok_or_else(|| AppError::Invalid("设置格式错误".into()))?;
    for (key, v) in fields {
        if key == "music_folders" {
            return Err(AppError::Invalid("请通过文件夹管理修改音乐目录".into()));
        }
        if !value.as_object().unwrap().contains_key(key) {
            return Err(AppError::Invalid(format!("未知设置：{key}")));
        }
        value[key] = v.clone();
    }
    let mut settings: Settings =
        serde_json::from_value(value).map_err(|e| AppError::Invalid(e.to_string()))?;
    // EQ 补丁只带 eq / active_eq：按迁移前的状态补齐“套用设备曲线前的通用选择”。
    settings.settle_eq_restore(&previous);
    validate(&settings)?;
    Ok(settings)
}

fn validate(settings: &Settings) -> AppResult<()> {
    settings.video.validate().map_err(AppError::Invalid)?;
    crate::system_controls::validate(&settings.global_shortcuts).map_err(AppError::Invalid)?;
    settings
        .desktop_lyrics
        .validate()
        .map_err(AppError::Invalid)?;
    let health = &settings.listening_health;
    if ![0, 30, 45, 60, 90].contains(&health.break_minutes)
        || !health.volume_cap.is_finite()
        || !(0.5..=1.0).contains(&health.volume_cap)
    {
        return Err(AppError::Invalid("聆听健康设置无效".into()));
    }
    if !["dark", "light", "custom", "system"].contains(&settings.theme.as_str())
        || ![
            "cover", "large", "skin", "vinyl", "disc", "halo", "letter", "river", "mist", "star",
        ]
        .contains(&settings.fullscreen_mode.as_str())
        || !["original", "bilingual"].contains(&settings.lyric_mode.as_str())
        || !["translation", "romaji"].contains(&settings.lyric_secondary.as_str())
        || !["auto", "line"].contains(&settings.word_mode.as_str())
        || !settings.window_opacity.is_finite()
        || !(0.5..=1.0).contains(&settings.window_opacity)
        || !settings.wallpaper_blur.is_finite()
        || !(0.0..=100.0).contains(&settings.wallpaper_blur)
    {
        return Err(AppError::Invalid("外观或歌词显示设置无效".into()));
    }
    if settings
        .eq
        .iter()
        .any(|gain| !gain.is_finite() || !(-EQ_GAIN_LIMIT..=EQ_GAIN_LIMIT).contains(gain))
    {
        return Err(AppError::Invalid("EQ 增益必须在 −12 到 +12 dB 之间".into()));
    }
    let mut profile_ids = std::collections::HashSet::new();
    for profile in &settings.eq_profiles {
        profile.validate()?;
        if profile.source != eq_profiles::EqSource::User {
            return Err(AppError::Invalid("设置中只能保存玩家 EQ 曲线".into()));
        }
        if !profile_ids.insert(profile.id.as_str()) {
            return Err(AppError::Invalid(format!("EQ 曲线标识重复：{}", profile.id)));
        }
    }
    if let Some(id) = &settings.active_eq {
        if eq_profiles::resolve(id, &settings.eq_profiles).is_none() {
            return Err(AppError::Invalid("当前 EQ 曲线不存在".into()));
        }
    }
    if settings.eq_restore.as_ref().is_some_and(|selection| {
        selection
            .gains
            .iter()
            .any(|gain| !gain.is_finite() || !(-EQ_GAIN_LIMIT..=EQ_GAIN_LIMIT).contains(gain))
    }) {
        return Err(AppError::Invalid(
            "可恢复的 EQ 选择增益必须在 −12 到 +12 dB 之间".into(),
        ));
    }
    if let Some(wallpaper) = &settings.wallpaper {
        if !["picture", "video", "scene"].contains(&wallpaper.kind.as_str()) {
            return Err(AppError::Invalid("动态壁纸类型无效".into()));
        }
        if wallpaper.media_path.trim().is_empty() {
            return Err(AppError::Invalid("动态壁纸路径不能为空".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persistence_failure_restores_actual_previous_config_and_reports_failed_restore() {
        let old = audio::OutputConfig {
            device: Some("original endpoint".into()),
            exclusive: false,
        };
        let failure = || Err(AppError::Db("simulated write failure".into()));
        let mut called = false;
        let error = finish_output_change(failure(), Some(old.clone()), |config| {
            called = true;
            assert_eq!(config.device, old.device);
            assert!(!config.exclusive);
            Ok(())
        })
        .unwrap_err();
        assert!(called);
        assert!(error.to_string().contains("write failure"));
        let error = finish_output_change(failure(), Some(old), |_| Err("device removed".into()))
            .unwrap_err();
        assert!(error.to_string().contains("device removed"));
        let mut latest = Settings {
            volume: 0.35,
            music_folders: vec!["new folder".into()],
            ..Default::default()
        };
        latest.theme = "light".into();
        let saved = merge_patch(latest, serde_json::json!({"wasapi_exclusive":true})).unwrap();
        assert_eq!(saved.volume, 0.35);
        assert_eq!(saved.theme, "light");
        assert_eq!(saved.music_folders, vec!["new folder"]);
    }
    #[test]
    fn listening_modes_roundtrip_and_invalid_mode_is_rejected() {
        for mode in [
            "cover", "large", "skin", "vinyl", "disc", "halo", "letter", "river", "mist", "star",
        ] {
            let s = merge_patch(
                Settings::default(),
                serde_json::json!({"fullscreen_mode":mode}),
            )
            .unwrap();
            let restored: Settings =
                serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(restored.fullscreen_mode, mode);
        }
        assert!(merge_patch(
            Settings::default(),
            serde_json::json!({"fullscreen_mode":"unknown"})
        )
        .is_err());
    }
    #[test]
    fn patch_preserves_folders_and_unrelated_settings() {
        let mut s = Settings::default();
        s.music_folders.push("music".into());
        s.volume = 0.4;
        let updated = merge_patch(
            s,
            serde_json::json!({"theme":"light", "wasapi_exclusive":true}),
        )
        .unwrap();
        assert_eq!(updated.music_folders, vec!["music"]);
        assert_eq!(updated.volume, 0.4);
        assert_eq!(updated.theme, "light");
        let restored: Settings =
            serde_json::from_str(&serde_json::to_string(&updated).unwrap()).unwrap();
        assert!(restored.wasapi_exclusive);
        assert!(!Settings::default().wasapi_exclusive);
    }
    #[test]
    fn patch_rejects_folder_overwrite_and_unknown_fields() {
        assert!(merge_patch(Settings::default(), serde_json::json!({"music_folders":[]})).is_err());
        assert!(merge_patch(Settings::default(), serde_json::json!({"unknown":1})).is_err());
    }
    #[test]
    fn eq_restore_is_server_managed_and_its_gains_are_bounded() {
        let flat = [0.0; 10];
        // 键始终可识别；但它只由后端维护——不在设备曲线上时，补丁里带的值会被清掉。
        assert!(merge_patch(Settings::default(), serde_json::json!({"eq_restore": null})).is_ok());
        let patched = merge_patch(
            Settings::default(),
            serde_json::json!({"eq_restore": {"gains": flat, "active_eq": null}}),
        )
        .unwrap();
        assert!(patched.eq_restore.is_none());
        // 整体保存（save_settings）直接走校验：越界增益被拒绝。
        let mut over = flat;
        over[3] = 12.5;
        let mut settings = Settings::default();
        settings.eq_restore = Some(eq_profiles::EqSelection {
            gains: over,
            active_eq: None,
        });
        assert!(validate(&settings).is_err());
        // 解析不到的 active_eq 补丁直接拒绝，不会写进设置。
        assert!(merge_patch(
            Settings::default(),
            serde_json::json!({"active_eq": "user:u:missing"})
        )
        .is_err());
    }
}

/// 添加音乐文件夹（并写入设置，返回更新后的列表）
#[tauri::command]
pub async fn add_music_folder(state: State<'_, AppState>, path: String) -> AppResult<Vec<String>> {
    let p = std::path::PathBuf::from(&path);
    if !p.is_dir() {
        return Err(AppError::Invalid(format!("目录不存在: {path}")));
    }
    let _guard = state
        .settings_lock
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let db = &state.db;
    let mut s = Settings::load(db);
    if !s.music_folders.contains(&path) {
        s.music_folders.push(path);
        db.set_setting(
            "app_settings",
            &serde_json::to_string(&s).map_err(|e| AppError::Other(e.to_string()))?,
        )?;
    }
    Ok(s.music_folders)
}

/// 移除音乐文件夹（仅从监控列表移除，不删曲目记录）
#[tauri::command]
pub async fn remove_music_folder(
    state: State<'_, AppState>,
    path: String,
) -> AppResult<Vec<String>> {
    let _guard = state
        .settings_lock
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let db = &state.db;
    let mut s = Settings::load(db);
    s.music_folders.retain(|f| f != &path);
    db.set_setting(
        "app_settings",
        &serde_json::to_string(&s).map_err(|e| AppError::Other(e.to_string()))?,
    )?;
    Ok(s.music_folders)
}

/// 输出设备列表（只含已接入 / 状态未知的端点）
#[tauri::command]
pub fn list_audio_devices() -> Vec<String> {
    audio::output::list_devices()
}

/// 输出设备列表及接入状态：`(名称, 是否接入)`。驱动仍枚举但插孔空置的端点
/// 第二项为 false（S203），设置页据此置灰并禁止选择，偏好本身仍保留。
#[tauri::command]
pub fn list_audio_devices_detailed() -> Vec<(String, bool)> {
    audio::output::list_devices_detailed()
}

/// 当前输出设备名
#[tauri::command]
pub fn current_output_device(state: State<'_, AppState>) -> Option<String> {
    state
        .engine
        .state
        .lock()
        .ok()
        .and_then(|s| s.output_device.clone())
}

/// 应用数据目录（封面/数据库所在）
#[tauri::command]
pub async fn reconnect_audio_output(state: State<'_, AppState>) -> AppResult<()> {
    let engine = state.engine.clone();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = engine
            .output_config_lock
            .lock()
            .map_err(|e| AppError::Other(e.to_string()))?;
        let settings = Settings::load(&db);
        engine
            .configure_output(settings.output_device, settings.wasapi_exclusive)
            .map(|_| ())
            .map_err(AppError::Other)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

#[tauri::command]
pub fn audio_output_status() -> serde_json::Value {
    audio::output::diagnostics()
}

/// 应用数据目录（封面/数据库所在）
#[tauri::command]
pub fn app_data_dir(state: State<'_, AppState>) -> String {
    state.data_dir.to_string_lossy().to_string()
}

/// 封面缓存目录
#[tauri::command]
pub fn covers_dir(state: State<'_, AppState>) -> String {
    state.covers_dir.to_string_lossy().to_string()
}

/// 是否静音模式（无输出设备）
#[tauri::command]
pub fn is_silent_mode(state: State<'_, AppState>) -> bool {
    state
        .engine
        .state
        .lock()
        .ok()
        .map(|s| s.output_device.is_none())
        .unwrap_or(false)
}

/// 开关频谱可视化
#[tauri::command]
pub fn set_viz_enabled(state: State<'_, AppState>, enabled: bool) {
    state
        .engine
        .shared
        .viz_enabled
        .store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// 读取可视化开关
#[tauri::command]
pub fn viz_enabled(state: State<'_, AppState>) -> bool {
    state
        .engine
        .shared
        .viz_enabled
        .load(std::sync::atomic::Ordering::Relaxed)
}

/// EQ 内置曲线目录：通用 + 设备，供外层模板页和里层设备页共用。
#[tauri::command]
pub fn eq_catalog() -> EqCatalog {
    eq_profiles::builtin_catalog()
}

/// 十段 EQ 频点（Hz）
#[tauri::command]
pub fn eq_frequencies() -> [f64; 10] {
    crate::audio::eq::EQ_FREQS
}

/// 引擎信息（采样率等）
#[tauri::command]
pub fn engine_info() -> serde_json::Value {
    serde_json::json!({
        "out_sample_rate": audio::io_bridge::OUT_RATE,
        "version": env!("CARGO_PKG_VERSION"),
        "supported_formats": crate::util::AUDIO_EXTENSIONS,
    })
}

/// 生成新的 UUID（前端键控等场景）
#[tauri::command]
pub fn new_uuid() -> String {
    util::new_id()
}
