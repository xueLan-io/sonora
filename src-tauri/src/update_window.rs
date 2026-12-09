//! 升级过渡窗口：helper 进程里一个极简 Win32 窗口（user32/gdi32 直接调用）。
//!
//! 三条硬边界：
//! 1. 不加载前端、不创建 WebView——更新期间任务管理器里只有旧版退出中的进程与 helper。
//! 2. 不碰 data 目录，也不持有任何资料库锁；窗口只读 helper 自己写的进度文件。
//! 3. 关闭按钮禁用、不可缩放；失败时保留 15 秒展示错误与备份位置。
//!
//! 非 Windows 平台退化成“没有窗口”，helper 的逻辑不受影响。

#[cfg(windows)]
mod imp {
    use crate::update_progress::{self, UpdateProgress};
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hbrush = *mut c_void;
    type Hfont = *mut c_void;
    type Hgdiobj = *mut c_void;
    type Hdc = *mut c_void;
    type Hmenu = *mut c_void;

    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_PAINT: u32 = 0x000F;
    const WM_TIMER: u32 = 0x0113;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_APPCLOSE: u32 = 0x8001;

    const WS_OVERLAPPED: u32 = 0x0000_0000;
    /// 更新时主窗已退出；加速到最上层，避免被别的窗口盖住而看不见进度。
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const SW_SHOW: i32 = 5;
    const TIMER_ID: usize = 1;
    const TIMER_MS: u32 = 200;

    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;

    const SC_CLOSE: u32 = 0xF060;
    const MF_GRAYED: u32 = 0x0000_0001;
    const MF_BYCOMMAND: u32 = 0x0000_0000;

    const DT_LEFT: u32 = 0x0000;
    const DT_RIGHT: u32 = 0x0000_0002;
    const DT_VCENTER: u32 = 0x0000_0004;
    const DT_SINGLELINE: u32 = 0x0000_0020;
    const DT_END_ELLIPSIS: u32 = 0x0000_8000;
    const DT_NOPREFIX: u32 = 0x0000_0800;

    const TRANSPARENT: i32 = 1;
    const FW_NORMAL: i32 = 400;
    const FW_SEMIBOLD: i32 = 600;
    const DEFAULT_CHARSET: u32 = 1;
    const CLEARTYPE_QUALITY: u32 = 5;

    // COLORREF = 0x00BBGGRR，窗口固定深色，和应用的深色主题一致。
    const BG: u32 = 0x001E_1C1C; // rgb(28,28,30)
    const PANEL: u32 = 0x0026_2122; // rgb(34,33,38) 日志区底色
    const LINE: u32 = 0x003E_393A; // rgb(58,57,62) 分隔线
    const TRACK: u32 = 0x0033_3333; // 未完成的进度条要看得见，不能和背景糊在一起
    const ACCENT: u32 = 0x006A_B3E0; // rgb(224,179,106)
    const TEXT: u32 = 0x00F0_F0F0;
    const MUTED: u32 = 0x00A0_A0A0;
    const DANGER: u32 = 0x005A_5AE0; // rgb(224,90,90)

    const WIDTH: i32 = 520;
    const HEIGHT: i32 = 348;
    const PAD: i32 = 22;
    /// 日志区：像终端一样逐行追加，只保留最近若干行。
    const LINE_H: i32 = 20;
    const LOG_CAP: usize = 200;
    /// 顶部（图标/标题/阶段/百分比）与底部（计数/备注/置底进度条）的高度。
    const HEAD_H: i32 = 72;
    const FOOT_H: i32 = 42;
    const BAR_H: i32 = 6;
    /// 失败时窗口保留 15 秒，让用户看清错误与备份位置。
    const ERROR_HOLD: Duration = Duration::from_secs(15);
    /// 兜底：任何异常都别让窗口永远留在屏幕上。
    const HARD_LIMIT: Duration = Duration::from_secs(30 * 60);
    const SUCCESS_HOLD: Duration = Duration::from_millis(700);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }
    impl Default for Point {
        fn default() -> Self {
            unsafe { std::mem::zeroed() }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        point: Point,
    }
    impl Default for Msg {
        fn default() -> Self {
            unsafe { std::mem::zeroed() }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    impl Rect {
        fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
            Self { left, top, right, bottom }
        }
    }
    impl Default for Rect {
        fn default() -> Self {
            unsafe { std::mem::zeroed() }
        }
    }

    #[repr(C)]
    struct PaintStruct {
        hdc: Hdc,
        erase: i32,
        paint: Rect,
        restore: i32,
        inc_update: i32,
        reserved: [u8; 32],
    }
    impl Default for PaintStruct {
        fn default() -> Self {
            unsafe { std::mem::zeroed() }
        }
    }

    type WndProc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

    #[repr(C)]
    struct WndClassW {
        style: u32,
        wnd_proc: Option<WndProc>,
        cls_extra: i32,
        wnd_extra: i32,
        instance: Hinstance,
        icon: *mut c_void,
        cursor: *mut c_void,
        background: Hbrush,
        menu_name: *const u16,
        class_name: *const u16,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: Hmenu,
            instance: Hinstance,
            param: *mut c_void,
        ) -> Hwnd;
        fn DefWindowProcW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
        fn ShowWindow(hwnd: Hwnd, command: i32) -> i32;
        fn UpdateWindow(hwnd: Hwnd) -> i32;
        fn SetForegroundWindow(hwnd: Hwnd) -> i32;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostQuitMessage(code: i32);
        fn PostMessageW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn SetTimer(hwnd: Hwnd, id: usize, ms: u32, callback: *mut c_void) -> usize;
        fn InvalidateRect(hwnd: Hwnd, rect: *const Rect, erase: i32) -> i32;
        fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn BeginPaint(hwnd: Hwnd, paint: *mut PaintStruct) -> Hdc;
        fn EndPaint(hwnd: Hwnd, paint: *const PaintStruct) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn GetSystemMenu(hwnd: Hwnd, revert: i32) -> Hmenu;
        fn EnableMenuItem(menu: Hmenu, item: u32, flags: u32) -> i32;
        fn LoadCursorW(instance: Hinstance, name: *const u16) -> *mut c_void;
        fn DrawIconEx(hdc: Hdc, x: i32, y: i32, icon: *mut c_void, cx: i32, cy: i32, step: u32, flicker: Hbrush, flags: u32) -> i32;
        fn DestroyIcon(icon: *mut c_void) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(color: u32) -> Hbrush;
        fn FillRect(hdc: Hdc, rect: *const Rect, brush: Hbrush) -> i32;
        fn SetBkMode(hdc: Hdc, mode: i32) -> i32;
        fn SetTextColor(hdc: Hdc, color: u32) -> u32;
        fn CreateFontW(
            height: i32,
            width: i32,
            escapement: i32,
            orientation: i32,
            weight: i32,
            italic: u32,
            underline: u32,
            strike_out: u32,
            charset: u32,
            out_precision: u32,
            clip_precision: u32,
            quality: u32,
            pitch_family: u32,
            face: *const u16,
        ) -> Hfont;
        fn SelectObject(hdc: Hdc, object: Hgdiobj) -> Hgdiobj;
        fn DeleteObject(object: Hgdiobj) -> i32;
        fn DrawTextW(hdc: Hdc, text: *const u16, count: i32, rect: *mut Rect, format: u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
        fn GetModuleFileNameW(module: Hinstance, filename: *mut u16, size: u32) -> u32;
    }

    // 深色标题栏：内容和系统标题栏保持同一套深色，避免上面挂着一条亮边。
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: Hwnd, attribute: u32, value: *const c_void, size: u32) -> i32;
    }

    // 从 exe 自身提取第一个图标：不依赖资源 ID，也不用给窗口类注册图标。
    #[link(name = "shell32")]
    extern "system" {
        fn ExtractIconExW(
            file: *const u16,
            index: i32,
            large: *mut *mut c_void,
            small: *mut *mut c_void,
            icons: u32,
        ) -> u32;
    }

    struct View {
        progress: Option<UpdateProgress>,
        error: Option<String>,
        backup: Option<String>,
        done: bool,
        /// 逐行追加的进度记录，最新一条在末尾；只保留最近 LOG_CAP 行。
        log: Vec<String>,
        /// exe 内嵌图标。HICON 以 usize 保存：static Mutex<View> 要求 View: Send。
        icon: Option<usize>,
        close_at: Option<Instant>,
        error_from: Option<Instant>,
        opened: Option<Instant>,
    }

    static VIEW: Mutex<View> = Mutex::new(View {
        progress: None,
        error: None,
        backup: None,
        done: false,
        log: Vec::new(),
        icon: None,
        close_at: None,
        error_from: None,
        opened: None,
    });
    static PROGRESS_FILE: Mutex<Option<PathBuf>> = Mutex::new(None);

    fn lock_view() -> std::sync::MutexGuard<'static, View> {
        VIEW.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// 追加一行进度：阶段变化先插一条分隔，空文本不占行；只保留最近 LOG_CAP 行。
    fn append_log(log: &mut Vec<String>, phase: &str, previous_phase: Option<&str>, text: &str) {
        if previous_phase != Some(phase) {
            log.push(format!("· {}", update_progress::phase_label(phase)));
        }
        if !text.is_empty() {
            log.push(text.to_string());
        }
        if log.len() > LOG_CAP {
            let extra = log.len() - LOG_CAP;
            log.drain(..extra);
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn paint(hwnd: Hwnd) {
        let (progress, error, backup, seconds_left, log, icon) = {
            let view = lock_view();
            let seconds_left = view
                .error_from
                .map(|from| ERROR_HOLD.saturating_sub(Instant::now().duration_since(from)).as_secs())
                .unwrap_or(0);
            (
                view.progress.clone(),
                view.error.clone(),
                view.backup.clone(),
                seconds_left,
                view.log.clone(),
                view.icon,
            )
        };
        unsafe {
            let mut paint = PaintStruct::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            if hdc.is_null() {
                let _ = EndPaint(hwnd, &paint);
                return;
            }
            let mut client = Rect::default();
            let _ = GetClientRect(hwnd, &mut client);
            let background = CreateSolidBrush(BG);
            let _ = FillRect(hdc, &client, background);
            let _ = DeleteObject(background as Hgdiobj);
            let _ = SetBkMode(hdc, TRANSPARENT);

            let title_font = font(15, FW_SEMIBOLD);
            let body_font = font(12, FW_NORMAL);
            let small_font = font(12, FW_NORMAL);
            let ratio_font = font(18, FW_SEMIBOLD);

            let failed = error.is_some();
            let label = if failed {
                "更新失败"
            } else if let Some(progress) = &progress {
                update_progress::phase_label(&progress.phase)
            } else {
                "准备"
            };

            // 顶部：exe 自带图标当 LOGO，右侧是阶段与百分比。
            if let Some(icon) = icon {
                let _ = DrawIconEx(
                    hdc, PAD, 16, icon as *mut c_void, 34, 34, 0, std::ptr::null_mut(), 0x0003,
                );
            }
            let text_left = if icon.is_some() { PAD + 46 } else { PAD };
            let _ = SelectObject(hdc, title_font as Hgdiobj);
            let _ = SetTextColor(hdc, TEXT);
            let mut rect = Rect::new(text_left, 12, client.right - PAD - 80, 36);
            draw(hdc, "声屿 · 正在更新", &mut rect, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);

            let _ = SelectObject(hdc, body_font as Hgdiobj);
            let _ = SetTextColor(hdc, if failed { DANGER } else { ACCENT });
            let mut rect = Rect::new(text_left, 36, client.right - PAD - 80, 60);
            draw(hdc, label, &mut rect, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);

            let (done, total) = progress
                .as_ref()
                .map(|item| (item.done, item.total))
                .unwrap_or((0, 0));
            let ratio = if failed {
                1.0
            } else if total > 0 {
                (done as f64 / total as f64).clamp(0.0, 1.0)
            } else {
                0.08
            };
            let _ = SelectObject(hdc, ratio_font as Hgdiobj);
            let _ = SetTextColor(hdc, if failed { DANGER } else { TEXT });
            let mut rect = Rect::new(client.right - PAD - 76, 14, client.right - PAD, 38);
            draw(
                hdc,
                &format!("{}%", (ratio * 100.0).round() as i32),
                &mut rect,
                DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
            );

            let line = CreateSolidBrush(LINE);
            let _ = FillRect(hdc, &Rect::new(PAD, HEAD_H, client.right - PAD, HEAD_H + 1), line);
            let _ = DeleteObject(line as Hgdiobj);

            // 中间：日志区。每条进度追加一行，最新一行贴底，旧行自然滚出。
            let panel = Rect::new(PAD, HEAD_H + 10, client.right - PAD, client.bottom - FOOT_H);
            let panel_bg = CreateSolidBrush(PANEL);
            let _ = FillRect(hdc, &panel, panel_bg);
            let _ = DeleteObject(panel_bg as Hgdiobj);
            let edge = CreateSolidBrush(LINE);
            let _ = FillRect(hdc, &Rect::new(panel.left, panel.top, panel.right, panel.top + 1), edge);
            let _ = FillRect(hdc, &Rect::new(panel.left, panel.bottom - 1, panel.right, panel.bottom), edge);
            let _ = FillRect(hdc, &Rect::new(panel.left, panel.top, panel.left + 1, panel.bottom), edge);
            let _ = FillRect(hdc, &Rect::new(panel.right - 1, panel.top, panel.right, panel.bottom), edge);
            let _ = DeleteObject(edge as Hgdiobj);

            let _ = SelectObject(hdc, small_font as Hgdiobj);
            let capacity = ((panel.bottom - panel.top - 16) / LINE_H).max(1) as usize;
            if log.is_empty() {
                let _ = SetTextColor(hdc, MUTED);
                let mut rect = Rect::new(panel.left + 10, panel.top + 8, panel.right - 10, panel.top + 8 + LINE_H);
                draw(hdc, "等待第一条进度…", &mut rect, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
            } else {
                let start = log.len().saturating_sub(capacity);
                for (index, entry) in log[start..].iter().enumerate() {
                    let newest = start + index + 1 == log.len();
                    let top = panel.top + 8 + index as i32 * LINE_H;
                    let mut rect = Rect::new(panel.left + 10, top, panel.right - 10, top + LINE_H);
                    let color = if newest && failed {
                        DANGER
                    } else if newest {
                        TEXT
                    } else {
                        MUTED
                    };
                    let _ = SetTextColor(hdc, color);
                    draw(
                        hdc,
                        &format!("› {entry}"),
                        &mut rect,
                        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }
            }

            // 底部：计数 + 备注（失败时换成回退倒计时），最下面是一条贴底的进度条。
            let _ = SelectObject(hdc, small_font as Hgdiobj);
            let _ = SetTextColor(hdc, MUTED);
            let foot_top = client.bottom - FOOT_H + 6;
            let note = if failed {
                format!(
                    "{seconds_left} 秒后自动回退并打开更新前的版本 · 备份：{}",
                    backup.as_deref().unwrap_or("无")
                )
            } else {
                let count = if total > 0 { format!("{done} / {total} · ") } else { String::new() };
                match &backup {
                    Some(path) => format!("{count}备份位置：{path}"),
                    None => format!("{count}更新期间请勿重新打开声屿"),
                }
            };
            let mut rect = Rect::new(PAD, foot_top, client.right - PAD, foot_top + 20);
            draw(hdc, &note, &mut rect, DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);

            let bar = Rect::new(0, client.bottom - BAR_H, client.right, client.bottom);
            let track = CreateSolidBrush(TRACK);
            let _ = FillRect(hdc, &bar, track);
            let _ = DeleteObject(track as Hgdiobj);
            let filled = Rect::new(
                bar.left,
                bar.top,
                bar.left + ((bar.right - bar.left) as f64 * ratio).round() as i32,
                bar.bottom,
            );
            let fill = CreateSolidBrush(if failed { DANGER } else { ACCENT });
            let _ = FillRect(hdc, &filled, fill);
            let _ = DeleteObject(fill as Hgdiobj);

            let _ = DeleteObject(title_font as Hgdiobj);
            let _ = DeleteObject(body_font as Hgdiobj);
            let _ = DeleteObject(small_font as Hgdiobj);
            let _ = DeleteObject(ratio_font as Hgdiobj);
            let _ = EndPaint(hwnd, &paint);
        }
    }

    unsafe fn draw(hdc: Hdc, text: &str, rect: &mut Rect, format: u32) {
        let text = wide(text);
        DrawTextW(hdc, text.as_ptr(), -1, rect, format);
    }

    unsafe fn font(height: i32, weight: i32) -> Hfont {
        let face = wide("Microsoft YaHei UI");
        CreateFontW(
            -height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            0,
            0,
            CLEARTYPE_QUALITY,
            0,
            face.as_ptr(),
        )
    }

    fn refresh(hwnd: Hwnd) {
        let progress = {
            let path = PROGRESS_FILE
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone();
            path.as_deref().and_then(update_progress::read)
        };
        let outcome = update_progress::outcome();
        let (dirty, close) = {
            let mut view = lock_view();
            let mut dirty = false;
            if let Some(progress) = progress {
                let changed = view
                    .progress
                    .as_ref()
                    .map(|current| {
                        current.phase != progress.phase
                            || current.done != progress.done
                            || current.total != progress.total
                            || current.text != progress.text
                    })
                    .unwrap_or(true);
                if changed {
                    // 备份目录是 apply() 写进每一条进度的；窗口自己不用再猜。
                    if view.backup.is_none() {
                        view.backup = progress.backup.clone();
                    }
                    // 阶段切换先落一条分隔，再把这次的文件/动作写成一行——像打印机逐行吐纸。
                    let previous_phase = view.progress.as_ref().map(|current| current.phase.clone());
                    append_log(&mut view.log, &progress.phase, previous_phase.as_deref(), &progress.text);
                    view.progress = Some(progress);
                    dirty = true;
                }
            }
            if outcome.done && !view.done {
                view.done = true;
                view.close_at = Some(Instant::now() + SUCCESS_HOLD);
                dirty = true;
            }
            if let Some(error) = outcome.error {
                if view.error.is_none() {
                    view.log.push(error.clone());
                    view.error = Some(error);
                    if outcome.backup.is_some() {
                        view.backup = outcome.backup;
                    }
                    view.error_from = Some(Instant::now());
                    dirty = true;
                }
            }
            let now = Instant::now();
            let close = view.close_at.is_some_and(|at| now >= at)
                || view.error_from.is_some_and(|from| now.duration_since(from) >= ERROR_HOLD)
                || view.opened.is_some_and(|opened| now.duration_since(opened) >= HARD_LIMIT);
            (dirty, close)
        };
        unsafe {
            if dirty {
                let _ = InvalidateRect(hwnd, std::ptr::null(), 0);
            }
            if close {
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize {
        match message {
            WM_TIMER => {
                refresh(hwnd);
                0
            }
            WM_PAINT => {
                paint(hwnd);
                0
            }
            WM_ERASEBKGND => 1,
            // 关闭按钮被灰掉之后，Alt+F4 / 系统菜单也不能结束更新。
            WM_CLOSE => 0,
            WM_APPCLOSE => {
                let _ = DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }

    /// 句柄副本可以跨线程投递关闭消息；消息循环仍然只能留在创建窗口的线程。
    #[derive(Clone, Copy)]
    pub struct UpdateWindow {
        hwnd: usize,
    }

    /// 从当前 exe 提取第一个图标：不依赖资源 ID，也不要求窗口类注册图标。
    unsafe fn load_app_icon() -> Option<usize> {
        let mut path = [0u16; 1024];
        let len = GetModuleFileNameW(std::ptr::null_mut(), path.as_mut_ptr(), path.len() as u32);
        if len == 0 || len as usize >= path.len() {
            return None;
        }
        let mut large: *mut c_void = std::ptr::null_mut();
        let mut small: *mut c_void = std::ptr::null_mut();
        let count = ExtractIconExW(path.as_ptr(), 0, &mut large, &mut small, 1);
        if !small.is_null() {
            DestroyIcon(small);
        }
        if count == 0 || large.is_null() {
            return None;
        }
        Some(large as usize)
    }

    /// 创建并显示窗口；失败（例如没有交互桌面）时返回 None，helper 照常执行更新。
    pub fn open(progress: &Path) -> Option<UpdateWindow> {
        *PROGRESS_FILE.lock().unwrap_or_else(|error| error.into_inner()) = Some(progress.to_path_buf());
        let icon = unsafe { load_app_icon() };
        *lock_view() = View {
            progress: None,
            error: None,
            backup: None,
            done: false,
            log: Vec::new(),
            icon,
            close_at: None,
            error_from: None,
            opened: Some(Instant::now()),
        };
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class_name = wide("SonoraUpdateProgress");
            let class = WndClassW {
                style: 0,
                wnd_proc: Some(wnd_proc),
                cls_extra: 0,
                wnd_extra: 0,
                instance,
                icon: std::ptr::null_mut(),
                cursor: LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
                background: std::ptr::null_mut(),
                menu_name: std::ptr::null(),
                class_name: class_name.as_ptr(),
            };
            if RegisterClassW(&class) == 0 {
                return None;
            }
            let title = wide("声屿 · 正在更新");
            let x = (GetSystemMetrics(SM_CXSCREEN) - WIDTH) / 2;
            let y = (GetSystemMetrics(SM_CYSCREEN) / 5).max(0);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                x,
                y,
                WIDTH,
                HEIGHT,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            );
            if hwnd.is_null() {
                return None;
            }
            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(hwnd, 20, &dark as *const i32 as *const c_void, 4);
            let menu = GetSystemMenu(hwnd, 0);
            if !menu.is_null() {
                EnableMenuItem(menu, SC_CLOSE, MF_BYCOMMAND | MF_GRAYED);
            }
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = UpdateWindow(hwnd);
            SetTimer(hwnd, TIMER_ID, TIMER_MS, std::ptr::null_mut());
            Some(UpdateWindow { hwnd: hwnd as usize })
        }
    }

    impl UpdateWindow {
        /// 窗口线程的消息循环：直到窗口被销毁（完成 / 失败倒计时结束 / 兜底超时）。
        pub fn run(&self) {
            unsafe {
                let mut message = Msg::default();
                loop {
                    let result = GetMessageW(&mut message, std::ptr::null_mut(), 0, 0);
                    if result <= 0 {
                        break;
                    }
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }

        /// 用于 helper 发现更新线程异常退出时强制收尾，不让窗口挂着。
        pub fn close(&self) {
            unsafe {
                let _ = PostMessageW(self.hwnd as Hwnd, WM_APPCLOSE, 0, 0);
            }
        }
    }

    #[cfg(test)]
    mod log_tests {
        use super::*;

        #[test]
        fn log_separates_phases_and_keeps_only_the_newest_lines() {
            let mut log = Vec::new();
            append_log(&mut log, "prepare", None, "校验 a");
            append_log(&mut log, "prepare", Some("prepare"), "校验 b");
            assert_eq!(log.len(), 3);
            assert_eq!(log[0], "· 准备");
            assert_eq!(log[1], "校验 a");
            assert_eq!(log[2], "校验 b");

            append_log(&mut log, "backup", Some("prepare"), "正在备份资料");
            assert_eq!(log[3], "· 备份资料");
            assert_eq!(log[4], "正在备份资料");

            // 阶段切换且文本为空时只落分隔；同阶段空文本什么都不加。
            append_log(&mut log, "replace", Some("backup"), "");
            assert_eq!(log.last().unwrap(), "· 替换程序");
            let before = log.len();
            append_log(&mut log, "replace", Some("replace"), "");
            assert_eq!(log.len(), before);

            for index in 0..(LOG_CAP + 8) {
                append_log(&mut log, "replace", Some("replace"), &format!("文件 {index}"));
            }
            assert_eq!(log.len(), LOG_CAP);
            assert_eq!(log.last().unwrap(), &format!("文件 {}", LOG_CAP + 7));
        }
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use imp::{open, UpdateWindow};

#[cfg(not(windows))]
pub struct UpdateWindow;

#[cfg(not(windows))]
pub fn open(_progress: &std::path::Path) -> Option<UpdateWindow> {
    None
}

#[cfg(not(windows))]
impl UpdateWindow {
    pub fn run(&self) {}
    pub fn close(&self) {}
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// 冒烟：真开一个窗口、跑一遍消息循环再关掉。会短暂出现在屏幕上，默认不跑。
    #[test]
    #[ignore = "会创建真实窗口，需要交互桌面；手动执行 cargo test --lib update_window -- --ignored"]
    fn progress_window_opens_paints_and_closes() {
        let path = std::env::temp_dir().join(format!("sonora-update-window-{}.json", crate::util::new_id()));
        let progress = crate::update_progress::UpdateProgress {
            phase: "backup".into(),
            done: 3,
            total: 10,
            text: "3 / 10 个文件 · library.redb".into(),
            backup: Some("D:\\Sonora\\.sonora-backups\\test".into()),
        };
        crate::update_progress::write_to(&path, &progress).unwrap();
        let window = open(&path).expect("过渡窗口创建失败");
        // SONORA_UPDATE_WINDOW_DEMO=error 时渲染失败态，方便肉眼核对回退文案。
        let error_demo = std::env::var("SONORA_UPDATE_WINDOW_DEMO").is_ok_and(|value| value == "error");
        let closer = window;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            if error_demo {
                crate::update_progress::fail("新版启动时退出，程序与资料已回退。备份：D:\\Sonora\\.sonora-backups\\20261208091500");
            }
            // 调试时可以用 SONORA_UPDATE_WINDOW_HOLD 把窗口留久一点，方便截图核对布局。
            let hold = std::env::var("SONORA_UPDATE_WINDOW_HOLD")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(2);
            std::thread::sleep(std::time::Duration::from_secs(hold));
            closer.close();
        });
        window.run();
        std::fs::remove_file(&path).ok();
    }
}
