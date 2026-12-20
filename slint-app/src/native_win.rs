//! Windows 原生小工具：桌面歌词点击穿透 + 工具条悬停唤醒。
//!
//! 原版是 Tauri：`set_ignore_cursor_events` + Rust 侧光标轮询（desktop-lyrics-wake）。
//! Slint 没有等价 API，这里直接用 Win32：穿透态给窗口加 WS_EX_TRANSPARENT；
//! 指针压在顶部工具条那 29px 上时临时摘掉，让工具条能 hover / 点击。
#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowLongW, GetWindowRect, SetLayeredWindowAttributes, SetWindowLongW,
    SetWindowPos, GWL_EXSTYLE, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

/// 穿透开关（唤醒线程据此工作）。
static CLICK_THROUGH_ON: AtomicBool = AtomicBool::new(false);
static WAKE_STARTED: AtomicBool = AtomicBool::new(false);

fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

/// 只改窗口样式位，不动开关本身。
/// S069：Win32 下鼠标穿透必须同时带 WS_EX_LAYERED + WS_EX_TRANSPARENT
/// （仅 WS_EX_TRANSPARENT 对非分层窗口无效，这就是「点击穿透是假的」的根因）；
/// 改动后 SetWindowPos(SWP_FRAMECHANGED) 让样式立即生效。
fn style_bit(raw: isize, transparent: bool) {
    unsafe {
        let h = hwnd(raw);
        let current = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let mask = WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
        let next = if transparent {
            current | mask
        } else {
            current & !mask
        };
        if next != current {
            SetWindowLongW(h, GWL_EXSTYLE, next as i32);
            let _ = SetWindowPos(
                h,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// 设置/取消窗口级鼠标穿透。
pub fn set_click_through(raw: isize, on: bool) {
    style_bit(raw, on);
    CLICK_THROUGH_ON.store(on, Ordering::Relaxed);
}

/// 穿透态下的工具条唤醒：指针进入窗口顶部工具条区域时恢复鼠标事件，
/// 离开后重新穿透。与原版 25ms 轮询同一套语义，这里放宽到 40ms。
pub fn start_lyrics_wake(raw: isize) {
    if WAKE_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::Builder::new()
        .name("sonora-lyrics-wake".into())
        .spawn(move || {
            let h = hwnd(raw);
            // 工具条高度（逻辑像素）：原版 #desktop-tools 顶部 1px + 高 27。
            const TOOLBAR_LOGICAL: f32 = 29.0;
            // 当前是否处于「忽略鼠标」状态；穿透关闭时保持 false 不动作。
            let mut ignoring = true;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(40));
                if !CLICK_THROUGH_ON.load(Ordering::Relaxed) {
                    ignoring = false;
                    continue;
                }
                let mut point = POINT::default();
                let mut rect = RECT::default();
                let ok = unsafe {
                    GetCursorPos(&mut point).is_ok() && GetWindowRect(h, &mut rect).is_ok()
                };
                if !ok || rect.right <= rect.left {
                    continue;
                }
                let dpi = unsafe { GetDpiForWindow(h) };
                let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
                let strip = rect.top + (TOOLBAR_LOGICAL * scale) as i32;
                let inside = point.x >= rect.left
                    && point.x <= rect.right
                    && point.y >= rect.top
                    && point.y <= strip;
                if inside && ignoring {
                    style_bit(raw, false);
                    ignoring = false;
                } else if !inside && !ignoring {
                    style_bit(raw, true);
                    ignoring = true;
                }
            }
        })
        .ok();
}

/// 主屏尺寸（物理像素）：托盘面板贴边夹取用。
pub fn screen_size() -> (i32, i32) {
    unsafe {
        (
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
            ),
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
            ),
        )
    }
}

/// 光标位置（物理像素）：拿不到托盘图标矩形时的兜底锚点。
pub fn cursor_pos() -> (i32, i32) {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    (point.x, point.y)
}

/// 前台窗口句柄：面板失焦收起用。
pub fn foreground() -> isize {
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize }
}

/// 把面板顶到前台（托盘点击后本进程有激活权限）。
pub fn set_foreground(raw: isize) {
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd(raw));
    }
}

/// 窗口矩形（物理像素）。
pub fn window_rect(raw: isize) -> Option<(i32, i32, i32, i32)> {
    let mut rect = RECT::default();
    let ok = unsafe { GetWindowRect(hwnd(raw), &mut rect) }.is_ok();
    ok.then(|| {
        (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        )
    })
}

/// 主窗口整窗不透明度（对齐原版 `commands::appearance::set_opacity`）：
/// `WS_EX_LAYERED` + `SetLayeredWindowAttributes(alpha = value * 255, LWA_ALPHA)`，
/// 范围 0.5–1.0（50%–100%）。拖动滑条时可反复调用，即时生效。
pub fn set_window_opacity(raw: isize, value: f32) {
    let value = if value.is_finite() {
        value.clamp(0.5, 1.0)
    } else {
        1.0
    };
    unsafe {
        let h = hwnd(raw);
        let current = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if current & WS_EX_LAYERED.0 == 0 {
            SetWindowLongW(h, GWL_EXSTYLE, (current | WS_EX_LAYERED.0) as i32);
            let _ = SetWindowPos(
                h,
                None,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let _ = SetLayeredWindowAttributes(
            h,
            windows::Win32::Foundation::COLORREF(0),
            (value * 255.0).round() as u8,
            LWA_ALPHA,
        );
    }
}
