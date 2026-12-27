//! 默认应用精简窗：双击关联的音乐/视频文件时只呈现窗口 + 简化播放条。
//!
//! 与 `video_window` 同口径：**setup 预创建、常驻、只 show/hide**。
//! Windows 上从 invoke 里惰性 build 第二个 WebView2 会冻结整个应用，所以这里
//! 绝不在运行时 build；只有 Alt+F4 真把窗销毁后才按保存的几何重建一次。
//!
//! 画面交接沿用 `video-window` 的握手：本窗接管视频 surface 时调
//! `video_window_ready`（主窗停自己的渲染循环），让出时广播 `video-window-closed`
//! （主窗重新接管）。这样同一帧永远只有一个消费者。
//! 窗口可自由缩放，几何在隐藏/销毁时后台线程落盘，最小 380×220。

use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

pub const LABEL: &str = "launch-window";
pub const EVENT_SHOWN: &str = "launch-window-shown";
pub const EVENT_HIDDEN: &str = "launch-window-hidden";
pub const EVENT_FILES: &str = "launch-window-files";
pub const EVENT_OPEN_MAIN: &str = "launch-window-open-main";
const GEOMETRY_KEY: &str = "launch_window_geometry_v1";
const MIN_WIDTH: f64 = 380.0;
const MIN_HEIGHT: f64 = 220.0;
const DEFAULT_WIDTH: f64 = 560.0;
const DEFAULT_HEIGHT: f64 = 248.0;
const DEFAULT_VIDEO_WIDTH: f64 = 720.0;
const DEFAULT_VIDEO_HEIGHT: f64 = 440.0;

/// 窗口几何，统一用逻辑像素（Tauri 侧 API 与 CSS 像素一致）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

fn last_geometry() -> &'static Mutex<Option<Geometry>> {
    static LAST: OnceLock<Mutex<Option<Geometry>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

/// 最近一次已知缩放因子（f64 bits，0 表示未知）；窗口事件回调里不能调窗口 getter，
/// 只能靠这里缓存的值把事件负载换算成逻辑像素。
fn last_scale_bits() -> &'static AtomicU64 {
    static SCALE: AtomicU64 = AtomicU64::new(0);
    &SCALE
}

fn saved_scale() -> f64 {
    let bits = last_scale_bits().load(Ordering::Relaxed);
    let scale = f64::from_bits(bits);
    if bits != 0 && scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn store_scale(scale: f64) {
    if scale.is_finite() && scale > 0.0 {
        last_scale_bits().store(scale.to_bits(), Ordering::Relaxed);
    }
}

/// 全屏期间置位：此时窗口事件负载是整屏尺寸，不能覆盖窗口化几何。
fn fullscreen_flag() -> &'static AtomicBool {
    static FULL: AtomicBool = AtomicBool::new(false);
    &FULL
}

fn is_fullscreen_flagged() -> bool {
    fullscreen_flag().load(Ordering::Acquire)
}

/// 精简窗全屏完全自己做：把普通窗口铺满当前显示器并临时置顶，不调用
/// 原生 `setFullscreen` 也不走 WebView2 HTML 元素全屏。
/// 前三轮直接走这两条路径都会出现「全屏几秒后 WebView 失去焦点、指针事件停止」，
/// 而同一份页面的窗口态完全正常；窗口态铺满屏幕能彻底避开全屏切换对 WebView2
/// 焦点/输入状态的影响。进入前冻结窗口化几何，退出时按冻结值还原。
#[tauri::command]
pub fn launch_window_set_fullscreen(
    app: tauri::AppHandle,
    on: bool,
) -> AppResult<bool> {
    let Some(window) = app.get_webview_window(LABEL) else {
        return Ok(false);
    };
    set_fullscreen(&window, on)?;
    Ok(is_fullscreen_flagged())
}

/// 全屏铺满时关掉 Win11 的窗口圆角，避免四个角露出桌面；窗口态恢复圆角。
#[cfg(windows)]
fn set_window_rounded(window: &tauri::WebviewWindow, rounded: bool) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut core::ffi::c_void,
            attr: u32,
            value: *const core::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    if let Ok(hwnd) = window.hwnd() {
        // DWMWA_WINDOW_CORNER_PREFERENCE = 33：DWMWCP_ROUND = 2 / DWMWCP_DONOTROUND = 1
        let preference: u32 = if rounded { 2 } else { 1 };
        unsafe {
            DwmSetWindowAttribute(
                hwnd.0,
                33,
                &preference as *const u32 as *const core::ffi::c_void,
                4,
            );
        }
    }
}

#[cfg(not(windows))]
fn set_window_rounded(_window: &tauri::WebviewWindow, _rounded: bool) {}

fn set_fullscreen(window: &tauri::WebviewWindow, on: bool) -> AppResult<()> {
    if on {
        if is_fullscreen_flagged() {
            return Ok(());
        }
        // 先冻结窗口化几何（此刻还是普通窗口），再置标志让 Moved/Resized 回调忽略铺屏事件。
        remember(window);
        let monitor = window
            .current_monitor()
            .ok()
            .flatten()
            .or_else(|| window.primary_monitor().ok().flatten());
        let Some(monitor) = monitor else {
            return Err(AppError::Other("找不到显示器，无法全屏".into()));
        };
        let position = monitor.position();
        let size = monitor.size();
        fullscreen_flag().store(true, Ordering::Release);
        let _ = window.set_resizable(false);
        let _ = window.set_always_on_top(true);
        set_window_rounded(window, false);
        let _ = window.set_position(PhysicalPosition::new(position.x, position.y));
        let _ = window.set_size(PhysicalSize::new(size.width, size.height));
        // 置顶/改尺寸可能把激活留给别的窗口，补一次聚焦保证 WebView 继续收输入。
        let _ = window.set_focus();
        return Ok(());
    }
    if !is_fullscreen_flagged() {
        return Ok(());
    }
    // 退出顺序：先恢复普通窗口属性，再回到冻结的窗口化几何，最后清全屏标志。
    let _ = window.set_always_on_top(false);
    let _ = window.set_resizable(true);
    set_window_rounded(window, true);
    let geometry = last_geometry().lock().ok().and_then(|slot| *slot);
    if let Some(geometry) = geometry {
        let _ = window.set_position(tauri::LogicalPosition::new(geometry.x, geometry.y));
        let _ = window.set_size(tauri::LogicalSize::new(geometry.width, geometry.height));
    }
    fullscreen_flag().store(false, Ordering::Release);
    let _ = window.set_focus();
    Ok(())
}

fn current_kind() -> &'static Mutex<Option<String>> {
    static KIND: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    KIND.get_or_init(|| Mutex::new(None))
}

/// 冷启动带文件路径时，由 setup 把 `OpenFiles` 里的路径转存到这里，
/// 避免主窗的轮询把属于精简窗的文件先消费掉。
fn pending_files() -> &'static Mutex<Vec<String>> {
    static FILES: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    FILES.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn push_pending(paths: impl IntoIterator<Item = String>) {
    if let Ok(mut files) = pending_files().lock() {
        files.extend(paths);
    }
}

pub fn take_pending() -> Vec<String> {
    pending_files()
        .lock()
        .map(|mut files| std::mem::take(&mut *files))
        .unwrap_or_default()
}

fn sanitize(mut geometry: Geometry) -> Geometry {
    if !geometry.width.is_finite() || geometry.width <= 0.0 {
        geometry.width = DEFAULT_WIDTH;
    }
    if !geometry.height.is_finite() || geometry.height <= 0.0 {
        geometry.height = DEFAULT_HEIGHT;
    }
    if !geometry.x.is_finite() {
        geometry.x = 0.0;
    }
    if !geometry.y.is_finite() {
        geometry.y = 0.0;
    }
    geometry.width = geometry.width.clamp(MIN_WIDTH, 4000.0);
    geometry.height = geometry.height.clamp(MIN_HEIGHT, 3000.0);
    geometry
}

/// 钳进给定工作区（`bounds` 为逻辑像素的 left/top/width/height）。
fn clamp_into(geometry: Geometry, bounds: (f64, f64, f64, f64)) -> Geometry {
    let (left, top, monitor_width, monitor_height) = bounds;
    let geometry = sanitize(geometry);
    let window_width = geometry.width.min(monitor_width);
    let window_height = geometry.height.min(monitor_height);
    let max_x = left + (monitor_width - window_width).max(0.0);
    let max_y = top + (monitor_height - window_height).max(0.0);
    Geometry {
        x: geometry.x.clamp(left, max_x),
        y: geometry.y.clamp(top, max_y),
        width: window_width,
        height: window_height,
    }
}

fn clamp_to_work_area(app: &tauri::AppHandle, geometry: Geometry) -> Geometry {
    let monitor = app
        .get_webview_window("main")
        .and_then(|window| window.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return sanitize(geometry);
    };
    let scale = monitor.scale_factor();
    if !(scale > 0.0) {
        return sanitize(geometry);
    }
    let area = monitor.work_area();
    clamp_into(
        geometry,
        (
            area.position.x as f64 / scale,
            area.position.y as f64 / scale,
            area.size.width as f64 / scale,
            area.size.height as f64 / scale,
        ),
    )
}

fn load_geometry(app: &tauri::AppHandle) -> Option<Geometry> {
    let state = app.try_state::<crate::state::AppState>()?;
    let raw = state.db.get_setting(GEOMETRY_KEY).ok().flatten()?;
    serde_json::from_str::<Geometry>(&raw).ok()
}

/// 关闭路径在事件循环上，不能同步读 redb：序列化后丢给后台线程落盘。
fn persist_geometry(app: &tauri::AppHandle, geometry: Geometry) {
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return;
    };
    let db = state.db.clone();
    std::thread::spawn(move || {
        if let Ok(json) = serde_json::to_string(&geometry) {
            let _ = db.set_setting(GEOMETRY_KEY, &json);
        }
    });
}

fn default_geometry(app: &tauri::AppHandle) -> Geometry {
    if let Some(main) = app.get_webview_window("main") {
        if let (Ok(position), Ok(size), Ok(scale)) = (
            main.outer_position(),
            main.inner_size(),
            main.scale_factor(),
        ) {
            if scale > 0.0 {
                let left = position.x as f64 / scale;
                let top = position.y as f64 / scale;
                let width = size.width as f64 / scale;
                let height = size.height as f64 / scale;
                return Geometry {
                    x: left + (width - DEFAULT_WIDTH) / 2.0,
                    y: top + (height - DEFAULT_HEIGHT) / 2.0,
                    width: DEFAULT_WIDTH,
                    height: DEFAULT_HEIGHT,
                };
            }
        }
    }
    Geometry {
        x: 0.0,
        y: 0.0,
        width: DEFAULT_WIDTH,
        height: DEFAULT_HEIGHT,
    }
}

/// 记录当前几何到内存（拖拽/缩放期间高频调用，不碰磁盘）。
pub fn remember(window: &tauri::WebviewWindow) {
    // 全屏态尺寸等于整块屏幕，不能覆盖窗口化几何；退出全屏后的 Resized 会重新记录。
    if is_fullscreen_flagged() || window.is_fullscreen().unwrap_or(false) {
        return;
    }
    let (Ok(position), Ok(size), Ok(scale)) = (
        window.outer_position(),
        window.inner_size(),
        window.scale_factor(),
    ) else {
        return;
    };
    if !(scale > 0.0) {
        return;
    }
    store_scale(scale);
    let geometry = Geometry {
        x: position.x as f64 / scale,
        y: position.y as f64 / scale,
        width: size.width as f64 / scale,
        height: size.height as f64 / scale,
    };
    if let Ok(mut slot) = last_geometry().lock() {
        *slot = Some(geometry);
    }
}

/// 事件回调里更新位置：只用事件负载 + 缓存缩放，不调用任何窗口 getter。
/// 全屏切换时 `SetWindowPos` 同步触发的高频 Resized 期间若在事件循环里再同步查询窗口，
/// 有重入事件循环/窗口状态锁的风险，表现为全屏后界面与鼠标一起卡死。
pub fn note_moved(position: PhysicalPosition<i32>) {
    if !is_fullscreen_flagged() {
        let scale = saved_scale();
        if let Ok(mut slot) = last_geometry().lock() {
            if let Some(geometry) = slot.as_mut() {
                geometry.x = position.x as f64 / scale;
                geometry.y = position.y as f64 / scale;
            }
        }
    }
}

/// 事件回调里更新尺寸：只用事件负载，不调用窗口 getter。
pub fn note_resized(size: PhysicalSize<u32>) {
    if !is_fullscreen_flagged() {
        let scale = saved_scale();
        if let Ok(mut slot) = last_geometry().lock() {
            if let Some(geometry) = slot.as_mut() {
                geometry.width = size.width as f64 / scale;
                geometry.height = size.height as f64 / scale;
            }
        }
    }
}

pub fn note_scale(scale: f64) {
    store_scale(scale);
}

fn flush_geometry(app: &tauri::AppHandle) {
    let geometry = last_geometry().lock().ok().and_then(|mut slot| slot.take());
    if let Some(geometry) = geometry {
        persist_geometry(app, sanitize(geometry));
    }
}

/// 窗口销毁：落盘最后一次几何，并通知主窗把视频画面接回来。
pub fn on_destroyed(app: &tauri::AppHandle) {
    flush_geometry(app);
    let _ = app.emit_to("main", "video-window-closed", ());
}

fn build_window(app: &tauri::AppHandle) -> AppResult<tauri::WebviewWindow> {
    let geometry = clamp_to_work_area(
        app,
        load_geometry(app).unwrap_or_else(|| default_geometry(app)),
    );
    let window = WebviewWindowBuilder::new(
        app,
        LABEL,
        WebviewUrl::App("launch-window.html".into()),
    )
    .title("声屿 · 精简播放")
    .inner_size(geometry.width, geometry.height)
    .position(geometry.x, geometry.y)
    .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
    .decorations(false)
    .resizable(true)
    .always_on_top(false)
    .skip_taskbar(false)
    .shadow(true)
    .visible(false)
    .additional_browser_args(crate::commands::desktop_lyrics::BROWSER_ARGS)
    .build()
    .map_err(|e| AppError::Other(format!("无法创建精简窗：{e}")))?;
    remember(&window);
    Ok(window)
}

/// `.setup()` 里调一次：建好隐藏精简窗，之后打开只是 show。
/// 失败不阻断启动——真到用户双击文件时还有重建路径。
pub fn precreate(app: &tauri::AppHandle) {
    if app.get_webview_window(LABEL).is_some() {
        return;
    }
    if let Err(error) = build_window(app) {
        eprintln!("精简窗预创建失败（首次打开时再试）：{error}");
    }
}

pub fn is_visible(app: &tauri::AppHandle) -> bool {
    app.get_webview_window(LABEL)
        .map(|window| window.is_visible().unwrap_or(false))
        .unwrap_or(false)
}

/// 冷启动在 setup 里直接 hide 主窗后，事件循环启动阶段可能又把主窗显示出来
/// （窗口配置默认 visible）。这里在启动稳定后核对一次：精简窗仍在就把主窗收起，
/// 只做一次，不循环，避免和用户主动打开主窗的操作打架。
pub fn settle_compact_launch(app: &tauri::AppHandle) {
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(350));
        if !is_visible(&handle) {
            return;
        }
        if let Some(main) = handle.get_webview_window("main") {
            if main.is_visible().unwrap_or(false) {
                let _ = main.hide();
            }
        }
    });
}

fn hide_inner(app: &tauri::AppHandle, notify_main: bool) {
    if let Some(window) = app.get_webview_window(LABEL) {
        // 全屏中隐藏：先把窗口还原成普通窗口，下次打开不应停在铺屏/置顶状态。
        if is_fullscreen_flagged() {
            let _ = set_fullscreen(&window, false);
        }
        let _ = app.emit_to(LABEL, EVENT_HIDDEN, ());
        let _ = window.hide();
        flush_geometry(app);
    }
    *current_kind().lock().unwrap_or_else(|e| e.into_inner()) = None;
    if notify_main {
        // 让主窗把视频 surface 收回去（若它当时可见）；幂等，主窗不在视频页时无副作用。
        let _ = app.emit_to("main", "video-window-closed", ());
    }
}

pub fn show(app: &tauri::AppHandle, kind: Option<&str>) -> AppResult<()> {
    let window = match app.get_webview_window(LABEL) {
        Some(window) => window,
        None => build_window(app)?,
    };
    // 与 MV 独立小窗互斥：避免两个窗口同时拉同一路视频帧。
    if crate::video_window::is_open(app) {
        crate::video_window::close_video_window(app.clone());
    }
    *current_kind().lock().unwrap_or_else(|e| e.into_inner()) = kind.map(str::to_owned);
    // 首次按视频直开且没有记住的几何时，用视频默认尺寸；之后尊重用户缩放结果。
    if matches!(kind, Some("video")) && load_geometry(app).is_none() {
        let _ = window.set_size(tauri::LogicalSize::new(DEFAULT_VIDEO_WIDTH, DEFAULT_VIDEO_HEIGHT));
    }
    let geometry = clamp_to_work_area(
        app,
        last_geometry()
            .lock()
            .ok()
            .and_then(|slot| *slot)
            .unwrap_or_else(|| default_geometry(app)),
    );
    let _ = window.set_position(tauri::LogicalPosition::new(geometry.x, geometry.y));
    window
        .show()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let _ = window.set_focus();
    remember(&window);
    let _ = app.emit_to(LABEL, EVENT_SHOWN, serde_json::json!({ "kind": kind }));
    Ok(())
}

#[tauri::command]
pub fn show_launch_window(app: tauri::AppHandle, kind: Option<String>) -> AppResult<()> {
    show(&app, kind.as_deref())
}

#[tauri::command]
pub fn hide_launch_window(app: tauri::AppHandle) {
    hide_inner(&app, true);
}

/// 关闭精简窗（标题栏 × 或 Alt+F4）：默认应用场景下主窗是隐藏的，
/// 关窗应真正结束后台进程并停掉音频/视频，而不能只隐藏窗口继续出声。
/// 主窗本来就可见（例如从应用内唤出精简窗）时退化为普通隐藏。
pub fn request_close(app: &tauri::AppHandle) {
    let main_visible = app
        .get_webview_window("main")
        .map(|main| main.is_visible().unwrap_or(false))
        .unwrap_or(false);
    hide_inner(app, true);
    if !main_visible {
        crate::shutdown::request(app);
    }
}

#[tauri::command]
pub fn close_launch_window(app: tauri::AppHandle) {
    request_close(&app);
}

#[tauri::command]
pub fn launch_window_open_main(app: tauri::AppHandle) -> AppResult<()> {
    let kind = current_kind()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    hide_inner(&app, true);
    if let Some(main) = app.get_webview_window("main") {
        crate::webview_suspend::show_resumed(&main);
        if main.is_minimized().unwrap_or(false) {
            let _ = main.unminimize();
        }
    }
    let _ = app.emit_to("main", EVENT_OPEN_MAIN, serde_json::json!({ "kind": kind }));
    Ok(())
}

#[tauri::command]
pub fn launch_window_take_files() -> AppResult<Vec<String>> {
    Ok(take_pending())
}

#[tauri::command]
pub fn launch_window_active(app: tauri::AppHandle) -> bool {
    is_visible(&app)
}

/// 精简窗页面在视频 surface 起来后调用，主窗据此停掉自己的渲染循环。
#[tauri::command]
pub fn launch_window_video_ready(app: tauri::AppHandle) {
    crate::video_window::video_window_ready(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds() -> (f64, f64, f64, f64) {
        (0.0, 0.0, 1920.0, 1040.0)
    }

    #[test]
    fn sanitize_replaces_broken_size() {
        let g = sanitize(Geometry {
            x: 12.0,
            y: 34.0,
            width: f64::NAN,
            height: -8.0,
        });
        assert_eq!(g.width, DEFAULT_WIDTH);
        assert_eq!(g.height, DEFAULT_HEIGHT);
        assert_eq!(g.x, 12.0);
        assert_eq!(g.y, 34.0);
    }

    #[test]
    fn sanitize_enforces_minimum_size() {
        let g = sanitize(Geometry {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 90.0,
        });
        assert_eq!(g.width, MIN_WIDTH);
        assert_eq!(g.height, MIN_HEIGHT);
    }

    #[test]
    fn clamp_keeps_window_inside_work_area() {
        let g = clamp_into(
            Geometry {
                x: 5000.0,
                y: 5000.0,
                width: 560.0,
                height: 248.0,
            },
            bounds(),
        );
        assert_eq!(g.x, 1920.0 - 560.0);
        assert_eq!(g.y, 1040.0 - 248.0);
    }

    #[test]
    fn clamp_pulls_back_negative_position() {
        let g = clamp_into(
            Geometry {
                x: -400.0,
                y: -300.0,
                width: 560.0,
                height: 248.0,
            },
            bounds(),
        );
        assert_eq!(g.x, 0.0);
        assert_eq!(g.y, 0.0);
    }

    #[test]
    fn clamp_shrinks_window_larger_than_monitor() {
        let g = clamp_into(
            Geometry {
                x: 0.0,
                y: 0.0,
                width: 1900.0,
                height: 1000.0,
            },
            (0.0, 0.0, 1280.0, 720.0),
        );
        assert_eq!(g.width, 1280.0);
        assert_eq!(g.height, 720.0);
        assert_eq!(g.x, 0.0);
        assert_eq!(g.y, 0.0);
    }
}
