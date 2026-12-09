//! 前台覆盖检测 —— 动态壁纸"别人盖住我了"的信号源。
//!
//! 为什么不能复用 `game_mode`：它依赖 `SHQueryUserNotificationState`，只认
//! 全屏 / 演示模式；普通最大化窗口、部分无边框全屏它不报。而主窗是透明窗，
//! Chromium 自己的遮挡检测对透明窗失效，所以必须自己判。
//!
//! 判据：前台窗口是否铺满它所在的那个显示器。这样「别的应用最大化」与
//! 「别的应用全屏」用同一条规则覆盖，多显示器也天然按前台窗口那块屏算，
//! 且不需要知道主窗 HWND（避免把主窗拖到副屏时误判）。
//!
//! 输出只是"是否被覆盖"，暂停 / 卸载由前端按三级策略决定 —— 后端不持有
//! 壁纸状态，也就不需要在窗口重建后做状态对齐。

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::{Emitter, Manager};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible,
};

/// 轮询间隔：与 game_mode 同节奏，被盖住后的感知延迟上限。
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// 覆盖率阈值。最大化窗口的 rcWork 会差几个像素（阴影/边框），留 8% 余量。
const COVER_RATIO: f64 = 0.92;

static FOREGROUND_COVERS: AtomicBool = AtomicBool::new(false);

/// 桌面外壳窗口：这些类名出现在前台不代表用户打开了应用盖住我们，
/// 例如点了一下桌面（Progman）、任务栏、开始菜单、任务视图。
const SHELL_CLASSES: &[&str] = &[
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Progman",
    "WorkerW",
    "Windows.UI.Core.CoreWindow",
    "MultitaskingViewFrame",
    "ForegroundStaging",
];

pub fn foreground_covers() -> bool {
    FOREGROUND_COVERS.load(Ordering::Acquire)
}

/// 覆盖率：窗口矩形落在显示器工作区内的面积占比。
/// 纯函数，便于单测；坐标单位与 Win32 一致（物理像素，含负数副屏）。
fn cover_ratio(window: RECT, work: RECT) -> f64 {
    let left = window.left.max(work.left);
    let top = window.top.max(work.top);
    let right = window.right.min(work.right);
    let bottom = window.bottom.min(work.bottom);
    let width = (right - left).max(0) as f64;
    let height = (bottom - top).max(0) as f64;
    let covered = width * height;
    let total = (work.right - work.left).max(1) as f64 * (work.bottom - work.top).max(1) as f64;
    covered / total
}

fn class_name(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..len as usize])
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect).ok()? };
    Some(rect)
}

fn work_area(hwnd: HWND) -> Option<RECT> {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_invalid() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(monitor, &mut info).as_bool().then_some(info.rcWork) }
}

fn foreground_is_self(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid == std::process::id()
}

/// 当前前台窗口是否把桌面盖满了（不含桌面外壳自身）。
fn sample() -> bool {
    unsafe {
        let foreground = GetForegroundWindow();
        if foreground.is_invalid() || foreground_is_self(foreground) {
            return false;
        }
        if IsIconic(foreground).as_bool() || !IsWindowVisible(foreground).as_bool() {
            return false;
        }
        if SHELL_CLASSES.contains(&class_name(foreground).as_str()) {
            return false;
        }
        let (Some(window), Some(work)) = (window_rect(foreground), work_area(foreground)) else {
            return false;
        };
        cover_ratio(window, work) >= COVER_RATIO
    }
}

fn set_covering(value: bool) {
    FOREGROUND_COVERS.store(value, Ordering::Release);
}

/// 启动后台轮询。只做 shell 查询 + 一次原子写，翻转时才发事件；
/// 不碰 redb、不进事件循环，失败时保持上次状态静默重试。
pub fn start(app: tauri::AppHandle) {
    std::thread::spawn(move || loop {
        std::thread::sleep(POLL_INTERVAL);
        let covering = sample();
        if covering != FOREGROUND_COVERS.load(Ordering::Acquire) {
            set_covering(covering);
            let _ = app.emit("foreground-cover", covering);
            // 被盖满但窗口还在（没隐藏、没挂起）：把内存目标降到 Low，
            // Chromium 会丢图像解码缓存、换出空闲页；回前台立刻置回 Normal。
            // 可见时不会走到这里，所以不会让滚动重新缺页。
            if let Some(window) = app.get_webview_window("main") {
                crate::webview_suspend::set_memory_low(&window, covering);
            }
        }
    });
}

#[tauri::command]
pub fn get_foreground_cover() -> bool {
    foreground_covers()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn full_screen_and_maximized_cover_the_work_area() {
        let work = rect(0, 0, 2560, 1440);
        assert!((cover_ratio(rect(0, 0, 2560, 1440), work) - 1.0).abs() < 1e-9);
        // 最大化窗口比工作区略大（含阴影/边框），仍算覆盖
        assert!(cover_ratio(rect(-8, -8, 2568, 1440), work) >= COVER_RATIO);
        // 任务栏高度不吃满也算覆盖
        assert!(cover_ratio(rect(0, 0, 2560, 1400), work) >= COVER_RATIO);
    }

    #[test]
    fn ordinary_windows_do_not_cover() {
        let work = rect(0, 0, 2560, 1440);
        assert!(cover_ratio(rect(80, 80, 1320, 900), work) < COVER_RATIO);
        // 半屏并排
        assert!(cover_ratio(rect(0, 0, 1280, 1440), work) < COVER_RATIO);
        // 完全在工作区外（副屏）
        assert_eq!(cover_ratio(rect(2560, 0, 3840, 1080), work), 0.0);
    }

    #[test]
    fn shell_classes_are_excluded() {
        for name in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Windows.UI.Core.CoreWindow",
        ] {
            assert!(SHELL_CLASSES.contains(&name));
        }
        assert!(!SHELL_CLASSES.contains(&"ApplicationFrameWindow"));
    }
}
