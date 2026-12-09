//! WebView2 真挂起/恢复 —— 托盘驻留与隐藏窗口的 CPU/GPU 归零。
//!
//! wry 0.57 的 `background_throttling` 只在 macOS 实现，Windows 侧被忽略：
//! 窗口隐藏后渲染器进程仍驻留（rAF 停了，但 JS 计时器与合成器还活着）。
//! 这里经 tauri 的 `PlatformWebview` 拿 `ICoreWebView2Controller`，调
//! `SetIsVisible(false)` + `TrySuspend`（ICoreWebView2_3），把隐藏窗口的
//! 脚本计时器、动画与合成全部暂停；`Resume` + `SetIsVisible(true)` 恢复。
//!
//! 两条硬约束（实测得出的顺序契约）：
//! 1. `TrySuspend` 要求 controller 自身 `IsVisible == false`，否则报
//!    `0x8007139F`（ERROR_INVALID_STATE）——Tauri 的 `window.hide()` 只藏宿主
//!    窗口，controller 的可见性必须由我们显式管理；且宿主窗口先隐藏的话
//!    `SetIsVisible(false)` 不再生效。所以挂起必须“先挂起、后隐藏”，恢复必须
//!    “先恢复、后显示”。
//! 2. `TrySuspend` 异步完成。若完成前窗口又被要求显示（`Resume` 会因“尚未
//!    挂起完成”落空），完成回调按“期望状态表”补一次恢复，保证不会出现
//!    “窗口可见但页面挂死”。
//!
//! 所有 COM 调用都经 `with_webview` 派发到创建控制器的事件循环线程执行，
//! 与 `run_on_main_thread` 的 `Message::Task` 同队列 FIFO，顺序由入队顺序
//! 保证；闭包内不做任何 redb I/O。

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    use tauri::webview::PlatformWebview;
    use tauri::WebviewWindow;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2_19, ICoreWebView2_3, ICoreWebView2Controller, ICoreWebView2TrySuspendCompletedHandler,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows_core::{implement, BOOL, HRESULT, Interface};

    /// 每个窗口的期望挂起状态；完成回调据此纠偏（见模块注释第 2 条）。
    fn desired() -> &'static Mutex<HashMap<String, bool>> {
        static DESIRED: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
        DESIRED.get_or_init(|| Mutex::new(HashMap::new()))
    }

    #[implement(ICoreWebView2TrySuspendCompletedHandler)]
    struct SuspendCompletion {
        label: String,
        webview: ICoreWebView2_3,
        controller: ICoreWebView2Controller,
    }

    impl webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2TrySuspendCompletedHandler_Impl
        for SuspendCompletion_Impl
    {
        fn Invoke(&self, error_code: HRESULT, suspended: BOOL) -> windows_core::Result<()> {
            if !suspended.as_bool() {
                eprintln!("WebView 未进入挂起[{}]：HRESULT=0x{:08X}", self.label, error_code.0);
            }
            let want_suspended = desired()
                .lock()
                .ok()
                .and_then(|map| map.get(&self.label).copied())
                .unwrap_or(false);
            if !want_suspended {
                // 挂起完成前窗口已被要求恢复：补一次恢复并重新可见，
                // 避免“窗口可见但内容缺失/页面挂死”。
                unsafe {
                    let _ = self.controller.SetIsVisible(true);
                    let _ = self.webview.Resume();
                }
            }
            Ok(())
        }
    }

    /// 隐藏窗口并挂起其 WebView2：先在事件循环上执行
    /// `SetIsVisible(false)` + `TrySuspend`，随后才 `hide()`（FIFO 保证顺序）。
    /// 用于关闭到托盘、歌词窗停用等场景。
    pub fn hide_suspended(window: &WebviewWindow) {
        let label = window.label().to_string();
        if let Ok(mut map) = desired().lock() {
            map.insert(label.clone(), true);
        }
        let _ = window.with_webview(move |webview| {
            apply_controller(webview, &label, true);
        });
        let runner = window.clone();
        let task = window.clone();
        let _ = runner.run_on_main_thread(move || {
            let _ = task.hide();
        });
    }

    /// 恢复并显示窗口：先 `SetIsVisible(true)` + `Resume`（若已挂起），
    /// 随后才 `show()` + `set_focus()`（FIFO 保证顺序）。
    pub fn show_resumed(window: &WebviewWindow) {
        show_impl(window, true);
    }

    /// 同 `show_resumed`，但不抢焦点：只要求窗口回到可见。
    /// 「收回 MV 小窗」用这个——用户可能正在别的程序里，不该被主窗顶到前台。
    pub fn show_resumed_unfocused(window: &WebviewWindow) {
        show_impl(window, false);
    }

    fn show_impl(window: &WebviewWindow, focus: bool) {
        let label = window.label().to_string();
        if let Ok(mut map) = desired().lock() {
            map.insert(label.clone(), false);
        }
        let _ = window.with_webview(move |webview| {
            apply_controller(webview, &label, false);
        });
        let runner = window.clone();
        let task = window.clone();
        let _ = runner.run_on_main_thread(move || {
            let _ = task.show();
            if focus {
                let _ = task.set_focus();
            }
        });
    }

    /// 内存使用目标（ICoreWebView2_19）。只有诊断价值，失败不打断挂起/恢复。
    fn set_memory_target(webview: &ICoreWebView2, label: &str, level: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) {
        unsafe {
            match webview.cast::<ICoreWebView2_19>() {
                Ok(webview) => {
                    if let Err(error) = webview.SetMemoryUsageTargetLevel(level) {
                        eprintln!("WebView 内存目标设置失败[{label}]：{error}");
                    }
                }
                Err(error) => eprintln!("WebView 内存目标不可用[{label}] cast ICoreWebView2_19：{error}"),
            }
        }
    }

    fn apply_controller(webview: PlatformWebview, label: &str, want_suspend: bool) {
        unsafe {
            let controller = webview.controller();
            let webview2 = match controller.CoreWebView2() {
                Ok(webview2) => webview2,
                Err(error) => {
                    eprintln!("WebView 挂起失败[{label}] CoreWebView2：{error}");
                    return;
                }
            };
            let webview3 = match webview2.cast::<ICoreWebView2_3>() {
                Ok(webview3) => webview3,
                Err(error) => {
                    eprintln!("WebView 挂起失败[{label}] cast ICoreWebView2_3：{error}");
                    return;
                }
            };
            let mut suspended = BOOL::default();
            if let Err(error) = webview3.IsSuspended(&mut suspended) {
                eprintln!("WebView 挂起失败[{label}] IsSuspended：{error}");
                return;
            }
            if want_suspend {
                if suspended.as_bool() {
                    return;
                }
                // 内存目标降到“低”：WebView 会回收缓存、压缩堆（休眠标签页同款）。
                // 挂起只冻结执行，驻留内存并不会自己变少；不支持的旧运行时忽略即可。
                set_memory_target(&webview2, label, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
                // WebView2 的约束：TrySuspend 要求 controller 自身不可见，否则
                // 报 0x8007139F；且必须在宿主窗口仍可见时调用（见模块注释第 1 条）。
                if let Err(error) = controller.SetIsVisible(false) {
                    eprintln!("WebView 挂起失败[{label}] SetIsVisible(false)：{error}");
                    return;
                }
                let completion: ICoreWebView2TrySuspendCompletedHandler = SuspendCompletion {
                    label: label.to_string(),
                    webview: webview3.clone(),
                    controller: controller.clone(),
                }
                .into();
                if let Err(error) = webview3.TrySuspend(&completion) {
                    // 挂起失败也要让 controller 恢复可见，避免宿主窗口再显示时内容缺失。
                    let _ = controller.SetIsVisible(true);
                    eprintln!("WebView 挂起失败[{label}] TrySuspend：{error}");
                }
            } else {
                // 恢复：内存目标先回到“正常”，再让 controller 可见并 Resume；
                // 即使从未挂起也无副作用。
                set_memory_target(&webview2, label, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
                if let Err(error) = controller.SetIsVisible(true) {
                    eprintln!("WebView 恢复失败[{label}] SetIsVisible(true)：{error}");
                }
                if suspended.as_bool() {
                    if let Err(error) = webview3.Resume() {
                        eprintln!("WebView 恢复失败[{label}] Resume：{error}");
                    }
                }
            }
        }
    }

    /// 期望状态表语义：未登记的窗口默认为“未挂起”。仅测试与诊断使用。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn desired_state(label: &str) -> bool {
        desired()
            .lock()
            .ok()
            .and_then(|map| map.get(label).copied())
            .unwrap_or(false)
    }

    /// 只调内存目标等级，不动可见性、不挂起（ICoreWebView2_19）。
    ///
    /// 与 `hide_suspended` 是两条互斥的路：那条走「先挂起后隐藏」，用于真正
    /// 不需要渲染的窗口；这条用于**窗口还在、只是被别的应用盖满**的主窗 ——
    /// 脚本继续跑、布局照旧，但 Chromium 会丢掉图像解码缓存、把空闲页换出，
    /// 回到前台再置 Normal。可见时绝不调用，否则滚动会重新缺页。
    pub fn set_memory_low(window: &WebviewWindow, low: bool) {
        let label = window.label().to_string();
        let level = if low {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
        } else {
            COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
        };
        let _ = window.with_webview(move |webview| {
            let controller = webview.controller();
            let webview = unsafe { controller.CoreWebView2() };
            if let Ok(webview) = webview {
                set_memory_target(&webview, &label, level);
            }
        });
    }
}

#[cfg(windows)]
pub use imp::{hide_suspended, set_memory_low, show_resumed, show_resumed_unfocused};
#[cfg(windows)]
#[cfg(test)]
use imp::desired_state;

#[cfg(not(windows))]
mod imp {
    use tauri::WebviewWindow;
    pub fn hide_suspended(window: &WebviewWindow) {
        let _ = window.hide();
    }
    pub fn show_resumed(window: &WebviewWindow) {
        let _ = window.show();
        let _ = window.set_focus();
    }
    pub fn show_resumed_unfocused(window: &WebviewWindow) {
        let _ = window.show();
    }
    pub fn set_memory_low(_window: &WebviewWindow, _low: bool) {}
    pub fn desired_state(_label: &str) -> bool {
        false
    }
}
#[cfg(not(windows))]
pub use imp::{hide_suspended, set_memory_low, show_resumed, show_resumed_unfocused};
#[cfg(not(windows))]
#[cfg(test)]
use imp::desired_state;

#[cfg(test)]
mod tests {
    use super::desired_state;

    #[test]
    fn desired_state_defaults_to_not_suspended() {
        assert!(!desired_state("never-registered-window"));
    }
}
