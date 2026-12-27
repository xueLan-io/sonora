//! Native background controls. Every transport action enters the same audio command queue.
use crate::{
    audio::EngineCommand,
    state::{AppState, GlobalShortcuts, Settings},
};
use tauri::{Emitter, Manager};

#[cfg(test)]
#[path = "tray_tests.rs"]
mod tests;

pub fn show(app: &tauri::AppHandle) {
    // 从托盘/全局快捷键唤出主窗时收起精简窗，避免两个窗口同时显示与抢视频 surface。
    if crate::launch_window::is_visible(app) {
        crate::launch_window::hide_launch_window(app.clone());
    }
    if let Some(window) = app.get_webview_window("main") {
        // 从托盘唤起：先恢复 WebView2（关闭到托盘时已挂起）再显示，并补发全屏状态；
        // 恢复先于事件进事件循环队列，挂起期间错过的游戏模式翻转在这里对齐。
        crate::webview_suspend::show_resumed(&window);
        let _ = app.emit_to("main", "fullscreen-game", crate::game_mode::fullscreen_foreground());
        let _ = window.unminimize();
    }
}
fn transport(app: &tauri::AppHandle, command: EngineCommand) {
    app.state::<AppState>()
        .engine
        .send(EngineCommand::System(Box::new(command)));
}
pub fn exit(app: &tauri::AppHandle) {
    crate::shutdown::request(app);
}
#[tauri::command]
pub fn show_main(app: tauri::AppHandle) {
    show(&app);
    let _ = tauri::Emitter::emit(&app, "open-current-lyrics", ());
}
/// 托盘面板的「打开主窗」：只把主窗叫到前台。
/// 不能复用 `show_main`——它额外广播 `open-current-lyrics`，主窗会直接进全屏听歌页；
/// 那个副作用是桌面歌词窗「回到主窗」需要的，托盘要的是「打开窗口」本身。
#[tauri::command]
pub fn show_main_window(app: tauri::AppHandle) {
    show(&app);
}
#[tauri::command]
pub fn exit_app(app: tauri::AppHandle) {
    exit(&app);
}

// Temporarily release registered combinations while the foreground editor records.
// Saved settings are untouched; blur, cancel and panel disposal restore them.
#[tauri::command]
pub async fn set_shortcut_capture(app: tauri::AppHandle, active: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let _guard = state.settings_lock.lock().map_err(|e| e.to_string())?;
        let config = Settings::load(&state.db).global_shortcuts;
        if active {
            #[cfg(windows)]
            if let Some(hotkeys) = app.try_state::<native::Hotkeys>() {
                return hotkeys.suspend();
            }
        }
        configure(&app, &config)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Clone, PartialEq, Eq)]
struct TrayState {
    title: String,
    playing: bool,
    enabled: bool,
}

#[derive(Default)]
struct TrayUpdates {
    latest: Option<TrayState>,
    applied: Option<TrayState>,
    scheduled: bool,
}

impl TrayUpdates {
    fn submit(&mut self, state: TrayState) -> bool {
        if self.latest.as_ref().or(self.applied.as_ref()) == Some(&state) {
            return false;
        }
        self.latest = Some(state);
        if self.scheduled {
            return false;
        }
        self.scheduled = true;
        true
    }

    fn take(&mut self) -> Option<TrayState> {
        self.scheduled = false;
        let state = self.latest.take()?;
        self.applied = Some(state.clone());
        Some(state)
    }
}

// 细长竖版：宽度只要放得下一行「图标 + 六个字」，高度留给歌名两行和贴底的操作区。
const PANEL_WIDTH: f64 = 168.0;
const PANEL_HEIGHT: f64 = 264.0;

// Windows native menus put every item on its own row, so a horizontal
// transport row needs an owned frameless window. Right-clicking the tray icon
// opens this panel just above the icon and hides it again on focus loss.
// 右键是开关：面板开着时再点一次托盘就收起，避免"重摆一次位置"造成的
// set_focus 无效 + 残留 blur 定时器把面板闪没。
fn show_tray_panel(app: &tauri::AppHandle, rect: &tauri::Rect) {
    if let Some(existing) = app.get_webview_window("tray-panel") {
        if existing.is_visible().unwrap_or(false) {
            crate::webview_suspend::hide_suspended(&existing);
            return;
        }
    }
    let window = match app.get_webview_window("tray-panel") {
        Some(window) => window,
        None => {
            let built = tauri::WebviewWindowBuilder::new(
                app,
                "tray-panel",
                tauri::WebviewUrl::App("tray-panel.html".into()),
            )
            .title("声屿 · 快捷控制")
            .inner_size(PANEL_WIDTH, PANEL_HEIGHT)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .visible(false)
            .additional_browser_args(crate::commands::desktop_lyrics::BROWSER_ARGS)
            .build();
            match built {
                Ok(window) => window,
                Err(_) => {
                    show(app);
                    return;
                }
            }
        }
    };
    // Tray rect is physical; the taskbar normally lives on the primary monitor.
    let scale = app
        .primary_monitor()
        .ok()
        .flatten()
        .map(|monitor| monitor.scale_factor())
        .unwrap_or(1.0);
    let icon = rect.position.to_physical::<f64>(scale);
    let icon_size = rect.size.to_physical::<f64>(scale);
    let size = window
        .inner_size()
        .unwrap_or_else(|_| tauri::PhysicalSize::new(PANEL_WIDTH as u32, PANEL_HEIGHT as u32));
    let mut x = icon.x + icon_size.width / 2.0 - size.width as f64 / 2.0;
    let mut y = icon.y - size.height as f64 - 10.0;
    if let Ok(Some(monitor)) = window.current_monitor() {
        let area = monitor.work_area();
        let right = area.position.x as f64 + area.size.width as f64 - size.width as f64;
        let bottom = area.position.y as f64 + area.size.height as f64 - size.height as f64;
        x = x.clamp(area.position.x as f64, right.max(area.position.x as f64));
        y = y.clamp(area.position.y as f64, bottom.max(area.position.y as f64));
    }
    let _ = window.set_position(tauri::PhysicalPosition { x, y });
    crate::webview_suspend::show_resumed(&window);
    let _ = window.set_focus();
    // 从挂起恢复后让面板自己撤掉上一轮冻结的 blur 定时器；缺了这一步，
    // 旧定时器会在焦点落定前把刚打开的面板收掉（右键偶发闪关）。
    let _ = app.emit_to("tray-panel", "tray-panel-shown", ());
}

fn tray_transport(action: &str) -> Option<EngineCommand> {
    match action {
        "prev" => Some(EngineCommand::Prev),
        "toggle" => Some(EngineCommand::Toggle),
        "next" => Some(EngineCommand::Next),
        _ => None,
    }
}

#[tauri::command]
pub fn tray_action(app: tauri::AppHandle, action: String) {
    if let Some(command) = tray_transport(&action) {
        transport(&app, command);
    }
}

#[tauri::command]
pub fn tray_recover_lyrics(app: tauri::AppHandle) {
    crate::commands::desktop_lyrics::recover_interaction(&app);
}

#[tauri::command]
pub fn hide_tray_panel(app: tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("tray-panel") {
        crate::webview_suspend::hide_suspended(&window);
    }
}

fn setup_tray(app: &tauri::AppHandle) -> Result<(), String> {
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    let tray = TrayIconBuilder::with_id("playback")
        .icon(tray_image())
        .tooltip("声屿 Sonora · 点击打开 · 右键快捷控制")
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } => show(tray.app_handle()),
            TrayIconEvent::Click {
                button: MouseButton::Right,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } => show_tray_panel(tray.app_handle(), &rect),
            _ => {}
        });
    let tray = tray.build(app).map_err(|e| e.to_string())?;
    let updates = std::sync::Arc::new(std::sync::Mutex::new(TrayUpdates::default()));
    let ui = app.clone();
    tauri::Listener::listen(app, "player-state", move |event| {
        let Ok(state) = serde_json::from_str::<crate::models::PlayerState>(event.payload()) else {
            return;
        };
        let state = TrayState {
            title: state
                .track
                .as_ref()
                .map(|track| format!("{} · {}", track.title, track.artist))
                .unwrap_or_else(|| "暂无播放".into()),
            playing: state.playing,
            enabled: state.control_owner.is_empty()
                && (!state.queue.is_empty() || state.track.is_some()),
        };
        let schedule = updates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .submit(state);
        if !schedule {
            return;
        }
        let pending = updates.clone();
        let tray = tray.clone();
        // Tooltip setters wait for the UI thread; never call them in the publisher.
        if ui
            .run_on_main_thread(move || {
                let state = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                let Some(state) = state else { return };
                let tooltip = format!(
                    "声屿 Sonora · {}\n{}",
                    if state.playing {
                        "正在播放"
                    } else {
                        "已暂停"
                    },
                    state.title
                );
                let _ = tray.set_tooltip(Some(tooltip.chars().take(120).collect::<String>()));
            })
            .is_err()
        {
            updates.lock().unwrap_or_else(|e| e.into_inner()).scheduled = false;
        }
    });
    Ok(())
}

pub fn setup(app: &tauri::AppHandle, settings: &Settings) -> Result<(), String> {
    setup_tray(app)?;
    #[cfg(windows)]
    {
        app.manage(native::Hotkeys::start(app.clone()));
        if let Err(error) = configure(app, &settings.global_shortcuts) {
            app.state::<AppState>()
                .engine
                .send(EngineCommand::StatisticsNotice(error));
        }
        if let Err(error) = native::media(app) {
            app.state::<AppState>()
                .engine
                .send(EngineCommand::StatisticsNotice(format!(
                    "Windows 媒体控制未连接：{error}"
                )));
        }
        // SMTC 与托盘的 player-state 监听刚注册完毕；立即推送一次当前状态完成
        // 初始化（SetIsEnabled/播放状态），否则要等下一次引擎状态变化媒体浮层才可用。
        match app
            .state::<AppState>()
            .engine
            .state
            .lock()
            .map(|st| st.clone())
        {
            Ok(state) => {
                let _ = app.emit("player-state", &state);
            }
            Err(_) => {}
        }
    }
    Ok(())
}

fn tray_image() -> tauri::image::Image<'static> {
    // A crisp transparent version of the existing five-bar brand mark.
    // Supersampling keeps rounded caps legible at 16/20/24 px taskbar scales.
    let mut pixels = vec![0u8; 32 * 32 * 4];
    for y in 0..32 {
        for x in 0..32 {
            let mut coverage = 0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.;
                    if [(6., 5.), (11., 9.), (16., 13.), (21., 9.), (26., 5.)]
                        .iter()
                        .any(|(cx, half): &(f32, f32)| {
                            let dx = px - cx;
                            let dy = (py - 16.).abs() - (half - 1.35);
                            dx * dx + dy.max(0.).powi(2) <= 1.35f32.powi(2)
                        })
                    {
                        coverage += 1;
                    }
                }
            }
            let i = (y * 32 + x) * 4;
            pixels[i..i + 4].copy_from_slice(&[218, 180, 112, (coverage * 255 / 16) as u8]);
        }
    }
    tauri::image::Image::new_owned(pixels, 32, 32)
}
pub fn validate(config: &GlobalShortcuts) -> Result<(), String> {
    #[cfg(windows)]
    native::parse_all(config)?;
    Ok(())
}
pub fn configure(app: &tauri::AppHandle, config: &GlobalShortcuts) -> Result<(), String> {
    validate(config)?;
    #[cfg(windows)]
    if let Some(hotkeys) = app.try_state::<native::Hotkeys>() {
        return hotkeys.configure(config.clone());
    }
    Ok(())
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::sync::{
        atomic::Ordering,
        mpsc::{channel, Sender},
        Mutex,
    };
    use windows::{
        core::HSTRING,
        Foundation::{TimeSpan, TypedEventHandler},
        Media::{
            MediaPlaybackStatus, MediaPlaybackType,
            PlaybackPositionChangeRequestedEventArgs as PositionArgs,
            SystemMediaTransportControls as Controls,
            SystemMediaTransportControlsButton as Button,
            SystemMediaTransportControlsButtonPressedEventArgs as Args,
            SystemMediaTransportControlsTimelineProperties,
        },
    };
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{
            RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL,
            MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
        },
        WindowsAndMessaging::{PeekMessageW, MSG, PM_REMOVE, WM_HOTKEY},
    };
    type Combo = (HOT_KEY_MODIFIERS, u32);
    fn parse(text: &str) -> Result<Combo, String> {
        let mut mods = HOT_KEY_MODIFIERS(0);
        let mut key = None;
        for part in text.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods |= MOD_CONTROL,
                "alt" => mods |= MOD_ALT,
                "shift" => mods |= MOD_SHIFT,
                "win" | "super" => mods |= MOD_WIN,
                name => {
                    let code = match name {
                        "space" => 32,
                        "left" => 37,
                        "up" => 38,
                        "right" => 39,
                        "down" => 40,
                        "home" => 36,
                        "end" => 35,
                        _ if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() => {
                            name.to_ascii_uppercase().as_bytes()[0] as u32
                        }
                        _ => name
                            .strip_prefix('f')
                            .and_then(|n| n.parse::<u32>().ok())
                            .filter(|n| (1..=24).contains(n))
                            .map(|n| 111 + n)
                            .ok_or_else(|| format!("无效快捷键：{text}"))?,
                    };
                    if key.replace(code).is_some() {
                        return Err(format!("每个快捷键只允许一个主键：{text}"));
                    }
                }
            }
        }
        if mods.0 & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_WIN.0) == 0 {
            return Err("全局快捷键至少包含 Ctrl、Alt 或 Win".into());
        }
        Ok((mods | MOD_NOREPEAT, key.ok_or("缺少快捷键主键")?))
    }
    pub(super) fn parse_all(config: &GlobalShortcuts) -> Result<Vec<Combo>, String> {
        let mut result = Vec::new();
        for text in [
            &config.toggle,
            &config.next,
            &config.previous,
            &config.show,
            &config.lyrics,
        ] {
            let combo = parse(text)?;
            if result
                .iter()
                .any(|(m, k): &Combo| *m == combo.0 && *k == combo.1)
            {
                return Err("全局快捷键不能重复".into());
            }
            result.push(combo);
        }
        Ok(result)
    }
    #[cfg(test)]
    mod lyric_shortcut_tests {
        use super::*;
        #[test]
        fn lyrics_recovery_is_valid_when_transport_shortcuts_are_disabled() {
            let mut config = GlobalShortcuts::default();
            let all = parse_all(&config).unwrap();
            assert_eq!(all.len(), 5);
            assert_eq!(all[4].1, b'L' as u32);
            config.lyrics = config.show.clone();
            assert!(parse_all(&config).is_err());
            config.lyrics = "L".into();
            assert!(parse_all(&config).is_err());
        }
    }
    type Request = (Option<GlobalShortcuts>, Sender<Result<(), String>>);
    pub struct Hotkeys {
        tx: Mutex<Sender<Request>>,
    }
    impl Hotkeys {
        pub fn start(app: tauri::AppHandle) -> Self {
            let (tx, rx) = channel::<Request>();
            std::thread::spawn(move || {
                let mut active: Vec<(i32, Combo)> = vec![];
                loop {
                    while let Ok((config, reply)) = rx.try_recv() {
                        // Lyrics recovery stays available even with transport hotkeys disabled.
                        let wanted = config
                            .map(|config| {
                                parse_all(&config).map(|combos| {
                                    combos
                                        .into_iter()
                                        .enumerate()
                                        .filter(|(i, _)| config.enabled || *i == 4)
                                        .map(|(i, combo)| (100 + i as i32, combo))
                                        .collect::<Vec<_>>()
                                })
                            })
                            .unwrap_or_else(|| Ok(vec![]));
                        let result = wanted.and_then(|wanted| {
                            for (id, _) in &active {
                                unsafe {
                                    let _ = UnregisterHotKey(None, *id);
                                }
                            }
                            let mut count: usize = 0;
                            let result = wanted.iter().try_for_each(|(id, (mods, key))| {
                                unsafe { RegisterHotKey(None, *id, *mods, *key) }.map_err(|e| {
                                    format!("快捷键注册失败（可能被其他应用占用）：{e}")
                                })?;
                                count += 1;
                                Ok::<(), String>(())
                            });
                            if let Err(error) = result {
                                for (id, _) in wanted.iter().take(count) {
                                    unsafe {
                                        let _ = UnregisterHotKey(None, *id);
                                    }
                                }
                                for (id, (mods, key)) in &active {
                                    unsafe {
                                        let _ = RegisterHotKey(None, *id, *mods, *key);
                                    }
                                }
                                return Err(error);
                            }
                            active = wanted;
                            Ok(())
                        });
                        let _ = reply.send(result);
                    }
                    let mut msg = MSG::default();
                    while unsafe { PeekMessageW(&mut msg, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) }
                        .as_bool()
                    {
                        match msg.wParam.0 {
                            100 => transport(&app, EngineCommand::Toggle),
                            101 => transport(&app, EngineCommand::Next),
                            102 => transport(&app, EngineCommand::Prev),
                            103 => show(&app),
                            104 => crate::commands::desktop_lyrics::recover_interaction(&app),
                            _ => {}
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
            Self { tx: Mutex::new(tx) }
        }
        pub fn configure(&self, config: GlobalShortcuts) -> Result<(), String> {
            self.request(Some(config))
        }
        pub fn suspend(&self) -> Result<(), String> {
            self.request(None)
        }
        fn request(&self, config: Option<GlobalShortcuts>) -> Result<(), String> {
            let (tx, rx) = channel();
            self.tx
                .lock()
                .map_err(|e| e.to_string())?
                .send((config, tx))
                .map_err(|e| e.to_string())?;
            rx.recv_timeout(std::time::Duration::from_secs(3))
                .map_err(|_| "快捷键注册超时".to_string())?
        }
    }
    /// 多媒体键到传输动作的映射；未支持的按键（录音/快进等）返回 None。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum TransportAction {
        Resume,
        Pause,
        Stop,
        Next,
        Previous,
    }
    fn button_action(button: Button) -> Option<TransportAction> {
        match button {
            Button::Play => Some(TransportAction::Resume),
            Button::Pause => Some(TransportAction::Pause),
            Button::Stop => Some(TransportAction::Stop),
            Button::Next => Some(TransportAction::Next),
            Button::Previous => Some(TransportAction::Previous),
            _ => None,
        }
    }
    /// SMTC 播放状态：无曲目（已停止/空闲）必须报 Stopped 而不是 Paused。
    fn playback_status(playing: bool, has_track: bool) -> MediaPlaybackStatus {
        match (has_track, playing) {
            (false, _) => MediaPlaybackStatus::Stopped,
            (true, true) => MediaPlaybackStatus::Playing,
            (true, false) => MediaPlaybackStatus::Paused,
        }
    }
    /// 浮层拖动进度请求：偏离当前播放位置超过一个心跳周期（250ms 巡检 + 富余）
    /// 才视为拖动，过滤应用自身回写时间线引发的回声。
    fn seek_requested(current_ms: u64, requested_ms: u64) -> bool {
        requested_ms.abs_diff(current_ms) > 1500
    }
    /// 曲目显示去重：同一曲目（含封面路径）不重复刷新显示。
    fn track_changed(last: &mut String, key: &str) -> bool {
        if *last == key {
            return false;
        }
        last.clear();
        last.push_str(key);
        true
    }
    /// 多媒体键处理：按钮映射为引擎传输命令（回调在 WinRT 线程执行，只投递命令）。
    fn on_button_pressed(handle: tauri::AppHandle) -> TypedEventHandler<Controls, Args> {
        TypedEventHandler::<Controls, Args>::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                match button_action(args.Button()?) {
                    Some(TransportAction::Resume) => transport(&handle, EngineCommand::Resume),
                    Some(TransportAction::Pause) => transport(&handle, EngineCommand::Pause),
                    Some(TransportAction::Stop) => transport(&handle, EngineCommand::Stop),
                    Some(TransportAction::Next) => transport(&handle, EngineCommand::Next),
                    Some(TransportAction::Previous) => transport(&handle, EngineCommand::Prev),
                    None => {}
                }
            }
            Ok(())
        })
    }
    /// 浮层拖动进度：偏离当前播放位置超过阈值才下发 seek，过滤自身回写时间线的回声。
    fn on_position_change_requested(
        handle: tauri::AppHandle,
        last_position: std::sync::Arc<std::sync::atomic::AtomicU64>,
    ) -> TypedEventHandler<Controls, PositionArgs> {
        TypedEventHandler::<Controls, PositionArgs>::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                let requested = (args.RequestedPlaybackPosition()?.Duration / 10_000).max(0) as u64;
                let current = last_position.load(std::sync::atomic::Ordering::Acquire);
                if seek_requested(current, requested) {
                    transport(&handle, EngineCommand::Seek(requested));
                }
            }
            Ok(())
        })
    }
    /// 媒体浮层时间线：显示播放进度并支持拖动 seek。
    fn apply_timeline(controls: &Controls, track: &crate::models::Track, position_ms: u64) {
        let Ok(timeline) = SystemMediaTransportControlsTimelineProperties::new() else {
            return;
        };
        let duration = track.duration_ms as i64;
        let position = position_ms.min(track.duration_ms) as i64;
        let _ = timeline.SetStartTime(TimeSpan { Duration: 0 });
        let _ = timeline.SetEndTime(TimeSpan { Duration: duration * 10_000 });
        let _ = timeline.SetMinSeekTime(TimeSpan { Duration: 0 });
        let _ = timeline.SetMaxSeekTime(TimeSpan { Duration: duration * 10_000 });
        let _ = timeline.SetPosition(TimeSpan { Duration: position * 10_000 });
        let _ = controls.UpdateTimelineProperties(&timeline);
    }
    pub fn media(app: &tauri::AppHandle) -> windows::core::Result<()> {
        use tauri::Listener;
        use windows::{
            core::factory,
            Win32::{Foundation::HWND, System::WinRT::ISystemMediaTransportControlsInterop},
        };
        let Some(window) = app.get_webview_window("main") else {
            return Ok(());
        };
        let hwnd = window
            .hwnd()
            .map_err(|_| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?;
        let interop: ISystemMediaTransportControlsInterop =
            factory::<Controls, ISystemMediaTransportControlsInterop>()?;
        let controls: Controls = unsafe { interop.GetForWindow(HWND(hwnd.0)) }?;
        controls.SetIsPlayEnabled(true)?;
        controls.SetIsPauseEnabled(true)?;
        controls.SetIsNextEnabled(true)?;
        controls.SetIsPreviousEnabled(true)?;
        controls.SetIsStopEnabled(true)?;
        let on_button = on_button_pressed(app.clone());
        controls.ButtonPressed(&on_button)?;
        // 浮层拖动进度：偏离当前播放位置超过阈值才下发 seek，过滤自身回写时间线的回声
        let position = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let on_seek = on_position_change_requested(app.clone(), position.clone());
        controls.PlaybackPositionChangeRequested(&on_seek)?;
        let last = Mutex::new(String::new());
        let revision = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        app.listen("player-state", move |event| {
            let Ok(state) = serde_json::from_str::<crate::models::PlayerState>(event.payload())
            else {
                return;
            };
            let has_track = state.track.is_some();
            let enabled = state.control_owner.is_empty() && has_track;
            let _ = controls.SetIsEnabled(enabled);
            let _ = controls.SetPlaybackStatus(playback_status(state.playing, has_track));
            // 时间线：媒体浮层显示播放进度并支持拖动 seek（MinSeekTime/MaxSeekTime 决定可拖性）
            if let Some(track) = &state.track {
                apply_timeline(&controls, track, state.position_ms);
            }
            position.store(state.position_ms, Ordering::Release);
            let key = serde_json::to_string(&state.track).unwrap_or_default();
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            if !track_changed(&mut last, &key) {
                return;
            }
            let serial = revision.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if let (Some(track), Ok(updater)) = (state.track, controls.DisplayUpdater()) {
                let _ = updater.ClearAll();
                let _ = updater.SetType(MediaPlaybackType::Music);
                if let Ok(music) = updater.MusicProperties() {
                    let _ = music.SetTitle(&HSTRING::from(&track.title));
                    let _ = music.SetArtist(&HSTRING::from(&track.artist));
                    let _ = music.SetAlbumTitle(&HSTRING::from(&track.album));
                }
                let _ = updater.Update();
                if let Some(path) = track.cover_path.filter(|path| {
                    // 封面路径来自标签，加载前限定为存在的图片文件
                    std::path::Path::new(path).is_file()
                        && path
                            .rsplit('.')
                            .next()
                            .is_some_and(|ext| {
                                matches!(
                                    ext.to_ascii_lowercase().as_str(),
                                    "jpg" | "jpeg" | "png" | "webp" | "bmp"
                                )
                            })
                }) {
                    let revision = revision.clone();
                    std::thread::spawn(move || {
                        let _apartment = crate::audio::output::OutputApartment::enter();
                        let thumbnail = (|| {
                            let file = windows::Storage::StorageFile::GetFileFromPathAsync(
                                &HSTRING::from(path),
                            )?
                            .join()?;
                            windows::Storage::Streams::RandomAccessStreamReference::CreateFromFile(
                                &file,
                            )
                        })();
                        if revision.load(std::sync::atomic::Ordering::SeqCst) == serial {
                            if let Ok(image) = thumbnail {
                                let _ = updater.SetThumbnail(&image);
                                let _ = updater.Update();
                            }
                        }
                    });
                }
            }
        });
        Ok(())
    }

    #[cfg(test)]
    mod smtc_tests {
        use super::*;

        #[test]
        fn media_keys_map_to_transport_commands_including_stop() {
            assert_eq!(button_action(Button::Play), Some(TransportAction::Resume));
            assert_eq!(button_action(Button::Pause), Some(TransportAction::Pause));
            assert_eq!(button_action(Button::Stop), Some(TransportAction::Stop));
            assert_eq!(button_action(Button::Next), Some(TransportAction::Next));
            assert_eq!(
                button_action(Button::Previous),
                Some(TransportAction::Previous)
            );
            assert_eq!(button_action(Button::FastForward), None);
            assert_eq!(button_action(Button::ChannelUp), None);
            assert_eq!(button_action(Button::Record), None);
        }

        #[test]
        fn playback_status_reports_stopped_without_track() {
            assert_eq!(playback_status(true, true), MediaPlaybackStatus::Playing);
            assert_eq!(playback_status(false, true), MediaPlaybackStatus::Paused);
            assert_eq!(
                playback_status(true, false),
                MediaPlaybackStatus::Stopped
            );
            assert_eq!(
                playback_status(false, false),
                MediaPlaybackStatus::Stopped
            );
        }

        #[test]
        fn seek_requests_filter_echo_and_accept_user_scrubs() {
            assert!(!seek_requested(1000, 1000));
            assert!(!seek_requested(1000, 2200), "一个心跳内的漂移不是拖动");
            assert!(seek_requested(1000, 3000), "用户拖动超阈值应下发 seek");
            assert!(seek_requested(60_000, 0), "回拖到开头应下发 seek");
            assert!(!seek_requested(0, 800), "心跳内回拖被过滤");
        }

        #[test]
        fn track_display_dedupes_until_key_changes() {
            let mut last = String::new();
            assert!(track_changed(&mut last, "a"));
            assert!(!track_changed(&mut last, "a"));
            assert!(track_changed(&mut last, "b"));
        }
    }
}
