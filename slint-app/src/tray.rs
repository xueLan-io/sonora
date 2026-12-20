//! Windows 托盘图标（Shell_NotifyIcon）。
//!
//! 对齐原版 Tauri 托盘的行为：
//!   左键 → 唤出主窗（并打开正在播放的歌词页）
//!   右键 → 在图标上方弹出「快捷控制」面板（自绘小窗，不是原生菜单）
//! 原生菜单无法承载原版的横向圆形播放键与曲目信息，所以这里自己挂图标、
//! 自己收鼠标消息，菜单交给 Slint 的 TrayPanel 窗口。
#![cfg(windows)]

use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, mpsc::sync_channel};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_MODIFY, NOTIFYICONIDENTIFIER, NOTIFYICONDATAW,
    Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIcon, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
    RegisterClassW, RegisterWindowMessageW, TranslateMessage, HICON, MSG, WINDOW_EX_STYLE,
    WM_APP, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};
use windows::core::{GUID, w};

const TRAY_ID: u32 = 1;
const WM_TRAY: u32 = WM_APP + 1;
const WM_TIP: u32 = WM_APP + 2;

/// 托盘事件：左键唤出窗口 / 右键弹面板。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Activate,
    Context,
}

type Handler = Box<dyn Fn(TrayEvent) + Send + 'static>;

static HANDLER: Mutex<Option<Handler>> = Mutex::new(None);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// 已安装的托盘图标。句柄指向托盘线程里的隐藏窗口。
pub struct Tray {
    hwnd: isize,
}

impl Tray {
    /// 在后台线程创建隐藏窗口并挂上图标；成功后返回句柄。
    pub fn install(handler: impl Fn(TrayEvent) + Send + 'static) -> Result<Tray, String> {
        *HANDLER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(handler));
        let (tx, rx) = sync_channel::<Result<(), String>>(1);
        std::thread::Builder::new()
            .name("sonora-tray".into())
            .spawn(move || unsafe {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let class = w!("SonoraTrayWindow");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: HINSTANCE(hinst.0),
                    lpszClassName: class,
                    ..Default::default()
                };
                if RegisterClassW(&wc) == 0 {
                    let _ = tx.send(Err("托盘窗口类注册失败".into()));
                    return;
                }
                let created = CreateWindowExW(
                    WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
                    class,
                    w!("SonoraTray"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(HINSTANCE(hinst.0)),
                    None,
                );
                let hwnd = match created {
                    Ok(hwnd) => hwnd,
                    Err(error) => {
                        let _ = tx.send(Err(format!("托盘窗口创建失败：{error}")));
                        return;
                    }
                };
                TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
                TASKBAR_CREATED.store(
                    RegisterWindowMessageW(w!("TaskbarCreated")),
                    Ordering::Relaxed,
                );
                if !add_icon(hwnd) {
                    let _ = tx.send(Err("托盘图标注册失败".into()));
                    return;
                }
                let _ = tx.send(Ok(()));
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .map_err(|error| error.to_string())?;
        match rx.recv() {
            Ok(Ok(())) => Ok(Tray {
                hwnd: TRAY_HWND.load(Ordering::Relaxed),
            }),
            Ok(Err(error)) => Err(error),
            Err(error) => Err(error.to_string()),
        }
    }

    /// 更新悬停提示（原版 tooltip：声屿 Sonora · 正在播放 + 曲目）。
    pub fn set_tooltip(&self, text: &str) {
        let payload = Box::into_raw(Box::new(text.to_string())) as isize;
        let posted = unsafe {
            windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(HWND(self.hwnd as *mut core::ffi::c_void)),
                WM_TIP,
                WPARAM(0),
                LPARAM(payload),
            )
        };
        if posted.is_err() {
            // 投递失败就把这块内存收回来，别泄漏
            unsafe { drop(Box::from_raw(payload as *mut String)) };
        }
    }

    /// 图标在屏幕上的物理矩形（用于把面板摆在图标上方）。
    pub fn icon_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let identifier = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: HWND(self.hwnd as *mut core::ffi::c_void),
            uID: TRAY_ID,
            guidItem: GUID::default(),
        };
        unsafe { Shell_NotifyIconGetRect(&identifier) }
            .ok()
            .map(|rect: RECT| {
                (
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                )
            })
    }
}

fn dispatch(event: TrayEvent) {
    let guard = HANDLER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handler) = guard.as_ref() {
        handler(event);
    }
}

fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        ..Default::default()
    }
}

fn put_tip(data: &mut NOTIFYICONDATAW, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().take(127).collect();
    data.szTip[..wide.len()].copy_from_slice(&wide);
    data.szTip[wide.len()] = 0;
}

fn add_icon(hwnd: HWND) -> bool {
    let mut data = base_data(hwnd);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = brand_icon();
    put_tip(&mut data, "声屿 Sonora · 点击打开 · 右键快捷控制");
    unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() }
}

fn update_tip(hwnd: HWND, text: &str) {
    let mut data = base_data(hwnd);
    data.uFlags = NIF_TIP;
    put_tip(&mut data, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

/// 五条竖条的品牌标（与原版 tray_image 同一套超采样），这里直接生成 HICON。
fn brand_icon() -> HICON {
    static CACHED: AtomicIsize = AtomicIsize::new(0);
    let cached = CACHED.load(Ordering::Relaxed);
    if cached != 0 {
        return HICON(cached as *mut core::ffi::c_void);
    }
    let bars: [(f32, f32); 5] = [(6., 5.), (11., 9.), (16., 13.), (21., 9.), (26., 5.)];
    let size = 32usize;
    let mut xor = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let mut coverage = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.;
                    let hit = bars.iter().any(|(cx, half)| {
                        let dx = px - cx;
                        let dy = (py - 16.).abs() - (half - 1.35);
                        dx * dx + dy.max(0.).powi(2) <= 1.35f32.powi(2)
                    });
                    if hit {
                        coverage += 1;
                    }
                }
            }
            // 图标位图自下而上：第 0 行是画面底部
            let index = ((size - 1 - y) * size + x) * 4;
            xor[index] = 112;
            xor[index + 1] = 180;
            xor[index + 2] = 218;
            xor[index + 3] = (coverage * 255 / 16) as u8;
        }
    }
    // 1bpp AND 掩码：全 0（不透明区域交给 alpha）
    let and = vec![0u8; size * 4];
    let hinst = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    let created = unsafe {
        CreateIcon(
            Some(HINSTANCE(hinst.0)),
            size as i32,
            size as i32,
            1,
            32,
            and.as_ptr(),
            xor.as_ptr(),
        )
    };
    match created {
        Ok(icon) => {
            CACHED.store(icon.0 as isize, Ordering::Relaxed);
            icon
        }
        Err(_) => unsafe {
            windows::Win32::UI::WindowsAndMessaging::LoadIconW(
                None,
                windows::Win32::UI::WindowsAndMessaging::IDI_APPLICATION,
            )
            .unwrap_or_default()
        },
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let taskbar = TASKBAR_CREATED.load(Ordering::Relaxed);
    if taskbar != 0 && msg == taskbar {
        // 资源管理器重启后图标会被清掉，收到广播就重新挂上
        unsafe {
            let _ = add_icon(hwnd);
        }
        return LRESULT(0);
    }
    match msg {
        WM_TRAY => {
            let event = (lp.0 as u32) & 0xFFFF;
            match event {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => dispatch(TrayEvent::Activate),
                WM_RBUTTONUP => dispatch(TrayEvent::Context),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIP => {
            let pointer = lp.0 as *mut String;
            if !pointer.is_null() {
                let text = unsafe { *Box::from_raw(pointer) };
                update_tip(hwnd, &text);
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
