//! A transparent native window; physical coordinates are restored against current work areas.
use crate::{
    error::{AppError, AppResult},
    state::{AppState, DesktopLyricsSettings, Settings},
};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{Emitter, Manager, State};

/// WebView2 rejects a webview whose browser arguments differ from the browser
/// process already running on the same user data folder (0x8007139F), so every
/// dynamically created window must carry the exact string from
/// `additionalBrowserArgs` in tauri.conf.json.
///
/// `--disable-features=HideCursorWhileTyping`: WebView2 Runtime 152+ (observed
/// on 159.0.4402.x) has a cursor regression where the pointer hidden by the
/// Windows "hide pointer while typing" setting never becomes visible again
/// inside the app window; WebView2Feedback #5687 documents this exact switch
/// as the workaround.
pub(crate) const BROWSER_ARGS: &str =
    "--enable-gpu-rasterization --enable-zero-copy --disable-features=HideCursorWhileTyping";

fn window_error(error: tauri::Error) -> AppError {
    AppError::Other(error.to_string())
}

/// 穿透唤醒：click_through=true 时整窗忽略鼠标事件，工具条无法交互，只能去
/// 托盘/主窗绕行解除。Rust 侧轮询光标位置，指针落在工具条矩形上时临时恢复
/// 事件接收、离开后继续穿透——穿透状态下工具条始终可点，“解除穿透”一键可达。
/// 工具条矩形由歌词窗前端上报（视口逻辑坐标），轮询时乘以缩放并加上窗口位置。
#[cfg(windows)]
static WAKE_ENABLED: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static WAKE_IGNORING: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static WAKE_TOOLBAR: std::sync::Mutex<[f64; 4]> = std::sync::Mutex::new([0.0; 4]);

#[cfg(windows)]
pub fn set_click_through_active(app: &tauri::AppHandle, active: bool) {
    WAKE_ENABLED.store(active, Ordering::Relaxed);
    // apply_window 刚把窗口设为 active 对应的忽略状态，这里同步基线避免首帧误翻。
    WAKE_IGNORING.store(active, Ordering::Relaxed);
    if active {
        start_click_through_wake(app);
    }
}

#[cfg(windows)]
fn start_click_through_wake(app: &tauri::AppHandle) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let app = app.clone();
    std::thread::Builder::new()
        .name("lyrics-click-wake".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(25));
            if !WAKE_ENABLED.load(Ordering::Relaxed) {
                continue;
            }
            let Some(window) = app.get_webview_window("desktop-lyrics") else {
                continue;
            };
            if !window.is_visible().unwrap_or(false) {
                continue;
            }
            let Ok(scale) = window.scale_factor() else {
                continue;
            };
            let Ok(origin) = window.outer_position() else {
                continue;
            };
            let rect = *WAKE_TOOLBAR.lock().unwrap_or_else(|e| e.into_inner());
            let inside = rect[2] > 0.0
                && rect[3] > 0.0
                && cursor_pos().is_ok_and(|point| {
                    let (rx, ry) = (
                        origin.x as f64 + rect[0] * scale,
                        origin.y as f64 + rect[1] * scale,
                    );
                    let (w, h) = (rect[2] * scale, rect[3] * scale);
                    point.x as f64 >= rx
                        && (point.x as f64) < rx + w
                        && point.y as f64 >= ry
                        && (point.y as f64) < ry + h
                });
            let want_ignore = !inside;
            if WAKE_IGNORING.load(Ordering::Relaxed) != want_ignore
                && window.set_ignore_cursor_events(want_ignore).is_ok()
            {
                WAKE_IGNORING.store(want_ignore, Ordering::Relaxed);
                // 穿透切换会吞掉窗口本该收到的 enter/leave，用事件补齐工具条显隐。
                let _ = app.emit_to("desktop-lyrics", "desktop-lyrics-wake", inside);
            }
        })
        .ok();
}

#[cfg(windows)]
fn cursor_pos() -> windows::core::Result<windows::Win32::Foundation::POINT> {
    let mut point = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point) }?;
    Ok(point)
}

/// 歌词窗上报工具条矩形（视口逻辑坐标），供穿透唤醒轮询判断指针是否落在工具条上。
#[tauri::command]
pub fn desktop_lyrics_toolbar_rect(rect: [f64; 4]) {
    #[cfg(windows)]
    if let Ok(mut slot) = WAKE_TOOLBAR.lock() {
        *slot = rect;
    }
    #[cfg(not(windows))]
    let _ = rect;
}

pub fn recover_position(
    window: &tauri::WebviewWindow,
    settings: &DesktopLyricsSettings,
    bilingual: bool,
) -> AppResult<()> {
    let monitors = window.available_monitors().map_err(window_error)?;
    let Some(primary) = window
        .primary_monitor()
        .map_err(window_error)?
        .or_else(|| monitors.first().cloned())
    else {
        return Ok(());
    };
    let chosen = settings
        .x
        .zip(settings.y)
        .and_then(|(x, y)| {
            monitors.iter().find(|m| {
                let a = m.work_area();
                x >= a.position.x
                    && y >= a.position.y
                    && (x as i64) < a.position.x as i64 + a.size.width as i64
                    && (y as i64) < a.position.y as i64 + a.size.height as i64
            })
        })
        .unwrap_or(&primary);
    let area = chosen.work_area();
    let scale = chosen.scale_factor();
    let (logical_width, logical_height) = settings.size_for(bilingual);
    let width = ((logical_width * scale) as u32).min(area.size.width).max(1);
    let height = ((logical_height * scale) as u32)
        .min(area.size.height)
        .max(1);
    let (min_width, min_height): (f64, f64) = if settings.layout == "vertical" {
        (220.0, 300.0)
    } else {
        (320.0, logical_height)
    };
    // Release the previous layout's constraints before switching direction or font size.
    window
        .set_min_size(None::<tauri::LogicalSize<f64>>)
        .map_err(window_error)?;
    window
        .set_max_size(None::<tauri::LogicalSize<f64>>)
        .map_err(window_error)?;
    window
        .set_min_size(Some(tauri::LogicalSize::new(
            min_width.min(area.size.width as f64 / scale),
            min_height.min(area.size.height as f64 / scale),
        )))
        .map_err(window_error)?;
    let max_height = if settings.layout == "vertical" {
        1600.0
    } else {
        logical_height
    };
    window
        .set_max_size(Some(tauri::LogicalSize::new(
            if settings.layout == "vertical" {
                900.0
            } else {
                1600.0
            },
            max_height.min(area.size.height as f64 / scale),
        )))
        .map_err(window_error)?;
    window
        .set_size(tauri::PhysicalSize::new(width, height))
        .map_err(window_error)?;
    let size = window.outer_size().map_err(window_error)?;
    let fits = |x: i32, y: i32, monitor: &tauri::Monitor| {
        let area = monitor.work_area();
        x >= area.position.x
            && y >= area.position.y
            && (x as i64 + size.width as i64) <= area.position.x as i64 + area.size.width as i64
            && (y as i64 + size.height as i64) <= area.position.y as i64 + area.size.height as i64
    };
    // 默认位（主屏水平居中、底部留 64px）只留给从未记录过位置的首启。
    let default_position = || {
        let area = chosen.work_area();
        (
            area.position.x + ((area.size.width as i64 - size.width as i64).max(0) / 2) as i32,
            area.position.y + (area.size.height as i64 - size.height as i64 - 64).max(0) as i32,
        )
    };
    let (x, y) = match settings
        .x
        .zip(settings.y)
        .filter(|(x, y)| monitors.iter().any(|m| fits(*x, *y, m)))
    {
        Some(position) => position,
        None => {
            // 落盘位置不在任何工作区（显示器被拔/分辨率收缩）时钳制到最近显示器
            // 的工作区，不静默重置默认位；窗口当前已在屏上时保持现位——否则
            // 字号/布局等任何一次恢复都会把窗摆回屏幕中间。
            let clamp_into = |monitor: &tauri::Monitor, x: i32, y: i32| {
                let area = monitor.work_area();
                (
                    x.min(area.position.x + (area.size.width as i32 - size.width as i32).max(0))
                        .max(area.position.x),
                    y.min(area.position.y + (area.size.height as i32 - size.height as i32).max(0))
                        .max(area.position.y),
                )
            };
            if let (Some(x), Some(y)) = (settings.x, settings.y) {
                let nearest = monitors.iter().min_by_key(|m| {
                    let area = m.work_area();
                    let center_x = area.position.x as i64 + area.size.width as i64 / 2;
                    let center_y = area.position.y as i64 + area.size.height as i64 / 2;
                    (x as i64 - center_x).abs() + (y as i64 - center_y).abs()
                });
                match nearest {
                    Some(monitor) => clamp_into(monitor, x, y),
                    None => default_position(),
                }
            } else if let Ok(current) = window.outer_position() {
                if monitors.iter().any(|m| fits(current.x, current.y, m)) {
                    (current.x, current.y)
                } else {
                    default_position()
                }
            } else {
                default_position()
            }
        }
    };
    window
        .set_position(tauri::PhysicalPosition::new(x, y))
        .map_err(window_error)
}

pub fn apply(app: &tauri::AppHandle, settings: &DesktopLyricsSettings) -> AppResult<()> {
    apply_window(app, settings, true)
}

fn apply_window(
    app: &tauri::AppHandle,
    settings: &DesktopLyricsSettings,
    restore: bool,
) -> AppResult<()> {
    let existing = app.get_webview_window("desktop-lyrics");
    if !settings.enabled {
        if let Some(window) = existing {
            // 隐藏即挂起：窗口不可见时不再消耗渲染器资源，启用时先恢复再显示。
            crate::webview_suspend::hide_suspended(&window);
        }
        return Ok(());
    }
    let bilingual = Settings::load(&app.state::<AppState>().db).lyric_mode == "bilingual";
    let created = existing.is_none();
    let window = if let Some(window) = existing {
        window
    } else {
        tauri::WebviewWindowBuilder::new(
            app,
            "desktop-lyrics",
            tauri::WebviewUrl::App("desktop-lyrics.html".into()),
        )
        .title("声屿 · 桌面歌词")
        .inner_size(
            settings.size_for(bilingual).0,
            settings.size_for(bilingual).1,
        )
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(true)
        .visible(false)
        .additional_browser_args(BROWSER_ARGS)
        .build()
        .map_err(window_error)?
    };
    if created || restore {
        recover_position(&window, settings, bilingual)?;
    }
    window
        .set_resizable(!settings.locked && !settings.click_through)
        .map_err(window_error)?;
    window.set_always_on_top(true).map_err(window_error)?;
    window
        .set_ignore_cursor_events(settings.click_through)
        .map_err(window_error)?;
    #[cfg(windows)]
    set_click_through_active(app, settings.click_through);
    // 显示前恢复 WebView2（隐藏期间已挂起）；并补发全屏状态，对齐挂起期间错过的翻转。
    crate::webview_suspend::show_resumed(&window);
    let _ = app.emit_to("desktop-lyrics", "fullscreen-game", crate::game_mode::fullscreen_foreground());
    app.emit("desktop-lyrics-settings", settings)
        .map_err(window_error)?;
    Ok(())
}

#[tauri::command]
// WebView2 window creation must run outside the synchronous command dispatcher on Windows.
pub async fn set_desktop_lyrics(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    patch: serde_json::Value,
) -> AppResult<DesktopLyricsSettings> {
    let _guard = state
        .settings_lock
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let mut settings = Settings::load(&state.db);
    let mut value = serde_json::to_value(&settings.desktop_lyrics)
        .map_err(|e| AppError::Other(e.to_string()))?;
    let fields = patch
        .as_object()
        .ok_or_else(|| AppError::Invalid("歌词窗口设置无效".into()))?;
    for (key, val) in fields {
        if !value.as_object().is_some_and(|v| v.contains_key(key)) {
            return Err(AppError::Invalid("未知歌词窗口设置".into()));
        }
        value[key] = val.clone();
    }
    let next: DesktopLyricsSettings =
        serde_json::from_value(value).map_err(|e| AppError::Invalid(e.to_string()))?;
    next.validate().map_err(AppError::Invalid)?;
    let previous = settings.desktop_lyrics.clone();
    let restore = previous.layout != next.layout
        || !previous.enabled
        || [
            "x",
            "y",
            "width",
            "height",
            "vertical_width",
            "vertical_height",
            "font_size",
            "vertical_font_size",
        ]
        .iter()
        .any(|key| fields.contains_key(*key));
    settings.desktop_lyrics = next.clone();
    state.db.set_setting(
        "app_settings",
        &serde_json::to_string(&settings).map_err(|e| AppError::Other(e.to_string()))?,
    )?;
    if let Err(error) = apply_window(&app, &next, restore) {
        settings.desktop_lyrics = previous.clone();
        if let Ok(json) = serde_json::to_string(&settings) {
            let _ = state.db.set_setting("app_settings", &json);
        }
        let _ = apply(&app, &previous);
        return Err(error);
    }
    state
        .engine
        .desktop_rate
        .set_interval_ms(crate::audio::desktop_interval_ms(&next));
    if fields.get("enabled") == Some(&serde_json::Value::Bool(false)) {
        if let Some(window) = app.get_webview_window("desktop-lyrics-settings") {
            crate::webview_suspend::hide_suspended(&window);
        }
    }
    let _ = app.emit(
        "settings-updated",
        serde_json::json!({"patch":{"desktop_lyrics":next},"settings":settings}),
    );
    Ok(next)
}

#[tauri::command]
pub fn move_desktop_lyrics(app: tauri::AppHandle, state: State<'_, AppState>) -> AppResult<()> {
    if Settings::load(&state.db).desktop_lyrics.locked {
        return Err(AppError::Invalid(
            "桌面歌词已锁定，请点击工具条上的锁解锁".into(),
        ));
    }
    if let Some(window) = app.get_webview_window("desktop-lyrics") {
        window.start_dragging().map_err(window_error)?;
    }
    Ok(())
}

/// 窗口移动/缩放事件频率高，且事件循环上绝不能做 redb 读写——
/// 长写事务会把整个 UI 线程堵死（托盘唤不出、退不出）。几何信息在事件循环上
/// 采集（无 I/O），落库交给去抖工作线程，300ms 窗口内只保留最新一次。
type PositionJob = Box<dyn FnOnce() + Send>;
static POSITION_SAVER: std::sync::OnceLock<std::sync::mpsc::Sender<PositionJob>> =
    std::sync::OnceLock::new();
fn position_saver() -> &'static std::sync::mpsc::Sender<PositionJob> {
    POSITION_SAVER.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel::<PositionJob>();
        std::thread::Builder::new()
            .name("lyrics-position-saver".into())
            .spawn(move || {
                while let Ok(first) = receiver.recv() {
                    let mut latest = first;
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(300);
                    loop {
                        let now = std::time::Instant::now();
                        if now >= deadline {
                            break;
                        }
                        match receiver.recv_timeout(deadline - now) {
                            Ok(job) => latest = job,
                            Err(_) => break,
                        }
                    }
                    latest();
                }
            })
            .ok();
        sender
    })
}
pub fn save_position_deferred(window: &tauri::Window, state: &AppState) {
    let Ok(position) = window.outer_position() else {
        return;
    };
    let geometry = window.inner_size().ok().zip(window.scale_factor().ok());
    let db = state.db.clone();
    let settings_lock = state.settings_lock.clone();
    let job: PositionJob = Box::new(move || {
        // 阻塞等待设置锁：锁的持有者都是毫秒级设置读写，等一下没有副作用；
        // 此前 try_lock 拿不到就整段静默放弃，位置就这样“每次都回到默认”。
        let _guard = settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut settings = Settings::load(&db);
        settings.desktop_lyrics.x = Some(position.x);
        settings.desktop_lyrics.y = Some(position.y);
        if let Some((size, scale)) = geometry {
            let size: tauri::LogicalSize<f64> = size.to_logical(scale);
            if settings.desktop_lyrics.layout == "vertical" {
                settings.desktop_lyrics.vertical_width = size.width.clamp(220.0, 900.0);
                settings.desktop_lyrics.vertical_height = size.height.clamp(300.0, 1600.0);
            } else {
                settings.desktop_lyrics.width = size.width.clamp(320.0, 1600.0);
                // Height is computed from font size and bilingual mode, never user-stretched.
                settings.desktop_lyrics.height = settings
                    .desktop_lyrics
                    .size_for(settings.lyric_mode == "bilingual")
                    .1;
            }
        }
        if let Ok(json) = serde_json::to_string(&settings) {
            if let Err(error) = db.set_setting("app_settings", &json) {
                eprintln!("桌面歌词位置保存失败：{error}");
            }
        }
    });
    let _ = position_saver().send(job);
}

pub fn close(app: &tauri::AppHandle, state: &AppState) {
    if let Some(window) = app.get_webview_window("desktop-lyrics") {
        crate::webview_suspend::hide_suspended(&window);
    }
    if let Some(window) = app.get_webview_window("desktop-lyrics-settings") {
        crate::webview_suspend::hide_suspended(&window);
    }
    // 关闭时把最新几何一并 flush：此前 try_lock 拿不到锁就整段放弃，位置与
    // enabled=false 都可能丢。几何在事件线程采集（无 I/O），落库交给专用线程
    // 阻塞执行并限时等待——CloseRequested 在事件循环上，不能无限等锁。
    let window = app.get_webview_window("desktop-lyrics");
    let position = window.as_ref().and_then(|w| w.outer_position().ok());
    let geometry = window
        .as_ref()
        .and_then(|w| w.inner_size().ok().zip(w.scale_factor().ok()));
    let (done, wait_done) = std::sync::mpsc::channel();
    let db = state.db.clone();
    let settings_lock = state.settings_lock.clone();
    let job: PositionJob = Box::new(move || {
        let _guard = settings_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut settings = Settings::load(&db);
        if let Some(position) = &position {
            settings.desktop_lyrics.x = Some(position.x);
            settings.desktop_lyrics.y = Some(position.y);
        }
        if let Some((size, scale)) = geometry {
            let size: tauri::LogicalSize<f64> = size.to_logical(scale);
            if settings.desktop_lyrics.layout == "vertical" {
                settings.desktop_lyrics.vertical_width = size.width.clamp(220.0, 900.0);
                settings.desktop_lyrics.vertical_height = size.height.clamp(300.0, 1600.0);
            } else {
                settings.desktop_lyrics.width = size.width.clamp(320.0, 1600.0);
                // Height is computed from font size and bilingual mode, never user-stretched.
                settings.desktop_lyrics.height = settings
                    .desktop_lyrics
                    .size_for(settings.lyric_mode == "bilingual")
                    .1;
            }
        }
        settings.desktop_lyrics.enabled = false;
        if let Ok(json) = serde_json::to_string(&settings) {
            match db.set_setting("app_settings", &json) {
                Ok(()) => {
                    let _ = done.send(settings);
                }
                Err(error) => eprintln!("桌面歌词关闭状态保存失败：{error}"),
            }
        }
    });
    let _ = position_saver().send(job);
    if let Ok(settings) = wait_done.recv_timeout(std::time::Duration::from_secs(2)) {
        let _ = app.emit(
            "settings-updated",
            serde_json::json!({"patch":{"desktop_lyrics":settings.desktop_lyrics},"settings":settings}),
        );
    }
}

pub fn resize_existing(app: &tauri::AppHandle, settings: &Settings) -> AppResult<()> {
    if let Some(window) = app.get_webview_window("desktop-lyrics") {
        recover_position(
            &window,
            &settings.desktop_lyrics,
            settings.lyric_mode == "bilingual",
        )?;
    }
    Ok(())
}

/// Restore interaction in place, without opening the main window or resetting its location.
pub fn recover_interaction(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = set_desktop_lyrics(
            app.clone(),
            app.state::<AppState>(),
            serde_json::json!({"enabled":true,"locked":false,"click_through":false}),
        )
        .await;
        if let Err(error) = result {
            app.state::<AppState>()
                .engine
                .send(crate::audio::EngineCommand::StatisticsNotice(
                    error.to_string(),
                ));
        }
    });
}

#[tauri::command]
pub async fn open_desktop_lyrics_settings(app: tauri::AppHandle) -> AppResult<()> {
    let window = if let Some(window) = app.get_webview_window("desktop-lyrics-settings") {
        window
    } else {
        tauri::WebviewWindowBuilder::new(
            &app,
            "desktop-lyrics-settings",
            tauri::WebviewUrl::App("desktop-lyrics-settings.html".into()),
        )
        .title("声屿 · 歌词样式")
        .inner_size(360.0, 640.0)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .visible(false)
        .additional_browser_args(BROWSER_ARGS)
        .build()
        .map_err(window_error)?
    };
    let monitor = app
        .get_webview_window("desktop-lyrics")
        .and_then(|w| w.current_monitor().ok().flatten())
        .or(window.primary_monitor().map_err(window_error)?);
    if let Some(monitor) = monitor {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let width = (360.0 * scale).min(area.size.width as f64) as u32;
        let height = (640.0 * scale).min(area.size.height as f64) as u32;
        window
            .set_size(tauri::PhysicalSize::new(width, height))
            .map_err(window_error)?;
        let position = app
            .get_webview_window("desktop-lyrics")
            .and_then(|w| w.outer_position().ok());
        let (x, y) = position
            .map(|p| (p.x, p.y - height as i32 - 8))
            .unwrap_or((area.position.x, area.position.y));
        window
            .set_position(tauri::PhysicalPosition::new(
                x.clamp(
                    area.position.x,
                    area.position.x + area.size.width as i32 - width as i32,
                ),
                y.clamp(
                    area.position.y,
                    area.position.y + area.size.height as i32 - height as i32,
                ),
            ))
            .map_err(window_error)?;
    }
    crate::webview_suspend::show_resumed(&window);
    Ok(())
}
