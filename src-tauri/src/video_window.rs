//! 视频独立小窗：把 MV 画面从主窗搬到单独的置顶窗口。
//!
//! **生命周期：setup 预创建、常驻、只 show/hide。**
//! Windows 上从 `invoke` 里惰性 `build()` 第二个 WebView2 会冻结整个应用
//! （Psysonic 1.42.1 同类事故的官方修法就是预创建）。所以窗口在 `.setup()` 里
//! 建一次并保持 `visible(false)`，`open_video_window` 只做 show + 通知页面握手；
//! 页面侧对应常驻待命，拿不到会话也不再自己关窗（见 `video-window.js`）。
//! 唯一会重建的路径是用户用 Alt+F4 真把窗销毁了，那时按保存的几何重建一次。
//!
//! 画面仍由 `video-frame` 自定义协议提供（响应体是"最新帧游标"而不是队列，
//! 天然支持多个消费者），所以独立窗不需要第二路解码器。真正要守的是**交接**：
//! 主窗收到 `video-window-ready` 才停自己的渲染循环，交给小窗独占拉帧；收回时
//! 反向交接。两边同时拉会让每帧多拷一份（1080p ≈ 8MB/帧），这是必须避免的。
//!
//! 能力集（capabilities/video-window.json）不能漏：运行时新建的窗口没有 ACL 时
//! `plugin:event|listen` 会被直接拒绝，小窗收不到 `video-snapshot`（托盘面板踩过
//! 这个坑）。app 自建命令不走 ACL，所以按钮还是能点、只是画面不动。

use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::sync::{Mutex, OnceLock};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

pub const LABEL: &str = "video-window";
/// 预创建（隐藏）与小窗关闭后回到待命。
pub const EVENT_SHOWN: &str = "video-window-shown";
pub const EVENT_HIDDEN: &str = "video-window-hidden";
pub const EVENT_CLOSED: &str = "video-window-closed";
pub const EVENT_READY: &str = "video-window-ready";
const GEOMETRY_KEY: &str = "video_window_geometry_v1";
const MIN_WIDTH: f64 = 320.0;
const MIN_HEIGHT: f64 = 180.0;
const MAX_WIDTH: f64 = 1920.0;
const MAX_HEIGHT: f64 = 1080.0;
const DEFAULT_WIDTH: f64 = 460.0;
const DEFAULT_HEIGHT: f64 = 276.0;
/// 首次唤出时相对主窗右下角的内缩，避开底部的播放条与任务栏。
const DEFAULT_INSET_X: f64 = 32.0;
const DEFAULT_INSET_Y: f64 = 96.0;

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
    geometry.width = geometry.width.clamp(MIN_WIDTH, MAX_WIDTH);
    geometry.height = geometry.height.clamp(MIN_HEIGHT, MAX_HEIGHT);
    geometry
}

/// 钳进给定工作区（`bounds` 为逻辑像素的 left/top/width/height）。
fn clamp_into(geometry: Geometry, bounds: (f64, f64, f64, f64)) -> Geometry {
    let (left, top, monitor_width, monitor_height) = bounds;
    let geometry = sanitize(geometry);
    // 窗口比屏幕大时先缩到屏幕尺寸，此时可移动范围为零，位置只能是工作区左上角。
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
                    x: left + width - DEFAULT_WIDTH - DEFAULT_INSET_X,
                    y: top + height - DEFAULT_HEIGHT - DEFAULT_INSET_Y,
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

/// 用主窗所在屏的工作区钳制，避免上次在副屏记住的位置把窗口放到看不见的地方。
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

/// 记录当前几何到内存（拖拽/缩放期间高频调用，不碰磁盘）。
pub fn remember(window: &tauri::WebviewWindow) {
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

/// 窗口销毁：落盘最后一次几何，并通知主窗把画面收回去。
pub fn on_destroyed(app: &tauri::AppHandle) {
    let geometry = last_geometry().lock().ok().and_then(|mut slot| slot.take());
    if let Some(geometry) = geometry {
        persist_geometry(app, sanitize(geometry));
    }
    let _ = app.emit_to("main", EVENT_CLOSED, ());
}

fn build_window(app: &tauri::AppHandle) -> AppResult<tauri::WebviewWindow> {
    let geometry = clamp_to_work_area(
        app,
        load_geometry(app).unwrap_or_else(|| default_geometry(app)),
    );
    let window = WebviewWindowBuilder::new(
        app,
        LABEL,
        WebviewUrl::App("video-window.html".into()),
    )
    .title("声屿 · MV 小窗")
    .inner_size(geometry.width, geometry.height)
    .position(geometry.x, geometry.y)
    .min_inner_size(MIN_WIDTH, MIN_HEIGHT)
    .decorations(false)
    .resizable(true)
    .always_on_top(true)
    .skip_taskbar(false)
    .shadow(true)
    .visible(false)
    .additional_browser_args(crate::commands::desktop_lyrics::BROWSER_ARGS)
    .build()
    .map_err(|e| AppError::Other(format!("无法创建视频独立窗：{e}")))?;
    remember(&window);
    Ok(window)
}

/// 精简窗接管视频画面前用它判断 MV 小窗是否正显示，避免两窗同时拉帧。
pub fn is_open(app: &tauri::AppHandle) -> bool {
    app.get_webview_window(LABEL)
        .map(|window| window.is_visible().unwrap_or(false))
        .unwrap_or(false)
}

/// `.setup()` 里调一次：建好隐藏小窗，之后打开只是 show。
/// 失败不阻断启动——真到用户点"独立小窗"时 build 路径还在，只是会退回惰性创建。
pub fn precreate(app: &tauri::AppHandle) {
    if app.get_webview_window(LABEL).is_some() {
        return;
    }
    if let Err(error) = build_window(app) {
        eprintln!("视频小窗预创建失败（首次打开时再试）：{error}");
    }
}

#[tauri::command]
pub fn open_video_window(app: tauri::AppHandle) -> AppResult<()> {
    // 预创建窗被 Alt+F4 销毁过才需要重建；常态路径只有 show。
    let window = match app.get_webview_window(LABEL) {
        Some(window) => window,
        None => build_window(&app)?,
    };
    window
        .show()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let _ = window.set_focus();
    remember(&window);
    // 页面常驻待命，收到这个事件才去取 snapshot、启动 surface 并回 ready。
    let _ = app.emit_to(LABEL, EVENT_SHOWN, ());
    Ok(())
}

/// 只隐藏窗口并把页面退回待命；主窗收到 `video-window-closed` 后自己把画面接回来。
/// 不销毁窗口——销毁后再打开就得重建 WebView2，正是本模块要根治的卡死来源。
#[tauri::command]
pub fn close_video_window(app: tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = app.emit_to(LABEL, EVENT_HIDDEN, ());
        let _ = window.hide();
    }
    let _ = app.emit_to("main", EVENT_CLOSED, ());
}

/// 「收回主窗」：主窗若在托盘里要先恢复显示，但不再用 minimize/unminimize 抢前台。
#[tauri::command]
pub fn return_video_window(app: tauri::AppHandle) {
    if let Some(main) = app.get_webview_window("main") {
        // 不用 show_resumed：它带 set_focus()，会把主窗顶到用户当前窗口前面。
        crate::webview_suspend::show_resumed_unfocused(&main);
        // 只是从最小化还原，不是"抢前台"：已最小化的窗口 show() 不会把它抬起来。
        if main.is_minimized().unwrap_or(false) {
            let _ = main.unminimize();
        }
    }
    close_video_window(app);
}

/// 小窗页面在自己的 surface 起来之后调用，主窗据此停掉渲染循环（交接握手）。
#[tauri::command]
pub fn video_window_ready(app: tauri::AppHandle) {
    let _ = app.emit_to("main", EVENT_READY, ());
}

/// 主窗用来校验小窗是否还活着（关到托盘时可能错过了 closed 事件）。
#[tauri::command]
pub fn video_window_open(app: tauri::AppHandle) -> bool {
    app.get_webview_window(LABEL)
        .map(|window| window.is_visible().unwrap_or(false))
        .unwrap_or(false)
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
            x: 10.0,
            y: 20.0,
            width: f64::NAN,
            height: -5.0,
        });
        assert_eq!(g.width, DEFAULT_WIDTH);
        assert_eq!(g.height, DEFAULT_HEIGHT);
        assert_eq!(g.x, 10.0);
        assert_eq!(g.y, 20.0);
    }

    #[test]
    fn sanitize_clamps_oversized_window() {
        let g = sanitize(Geometry {
            x: 0.0,
            y: 0.0,
            width: 5000.0,
            height: 5000.0,
        });
        assert_eq!(g.width, MAX_WIDTH);
        assert_eq!(g.height, MAX_HEIGHT);
    }

    #[test]
    fn clamp_keeps_window_inside_work_area() {
        let g = clamp_into(
            Geometry {
                x: 5000.0,
                y: 5000.0,
                width: 460.0,
                height: 276.0,
            },
            bounds(),
        );
        assert_eq!(g.x, 1920.0 - 460.0);
        assert_eq!(g.y, 1040.0 - 276.0);
    }

    #[test]
    fn clamp_pulls_back_negative_position() {
        let g = clamp_into(
            Geometry {
                x: -400.0,
                y: -300.0,
                width: 460.0,
                height: 276.0,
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
