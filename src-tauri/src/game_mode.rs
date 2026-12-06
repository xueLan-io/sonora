//! 全屏前台检测 —— 游戏模式的信号源。
//!
//! 动机：桌面歌词窗是常驻置顶的透明窗（逐帧重绘 + GPU 合成），主窗也带持续动画；
//! 当游戏全屏在前台时，这些逐帧 present 会迫使 DWM 反复合成整屏，GPU 被挤占后
//! 整个桌面只剩“脏区域”（歌词块、音量 OSD）在刷新。复用 Windows 通知抑制所用的
//! 全屏判定（`SHQueryUserNotificationState`），状态翻转时向所有窗口广播
//! `fullscreen-game`，前端据此停掉自绘循环、暂停装饰动画，仅按状态推送重绘。

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::Emitter;
use windows::Win32::UI::Shell::{
    QUERY_USER_NOTIFICATION_STATE, QUNS_APP, QUNS_BUSY, QUNS_PRESENTATION_MODE,
    QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// 轮询间隔：进/出游戏模式的感知延迟上限。
const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

static FULLSCREEN_FOREGROUND: AtomicBool = AtomicBool::new(false);

pub fn fullscreen_foreground() -> bool {
    FULLSCREEN_FOREGROUND.load(Ordering::Acquire)
}

/// Windows 的通知抑制判定：D3D 独占、UWP 全屏、演示模式，以及“全屏应用运行中”
/// （QUNS_BUSY，覆盖无边框全屏/F11 等铺满屏幕的前台窗口）都视为全屏遮挡。
fn state_is_fullscreen(state: QUERY_USER_NOTIFICATION_STATE) -> bool {
    matches!(
        state,
        QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE | QUNS_APP
    )
}

/// 只把“别的程序”占满屏幕当成游戏模式。声屿自己的覆盖全屏/无边框全屏同样会让
/// Windows 报 QUNS_BUSY，但那是用户在本程序里看歌词，不该触发降帧。
fn game_mode_for(state: QUERY_USER_NOTIFICATION_STATE, own_foreground: bool) -> bool {
    !own_foreground && state_is_fullscreen(state)
}

fn foreground_belongs_to_self() -> bool {
    unsafe {
        let window = GetForegroundWindow();
        if window.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        pid == std::process::id()
    }
}

fn set_fullscreen(value: bool) {
    FULLSCREEN_FOREGROUND.store(value, Ordering::Release);
}

/// 启动后台轮询线程。只做一次 shell 查询 + 一次原子写，翻转时才发事件；
/// 不碰 redb、不进事件循环，失败（个别精简系统）时保持上次状态静默重试。
pub fn start(app: tauri::AppHandle) {
    std::thread::Builder::new()
        .name("fullscreen-game-watch".into())
        .spawn(move || {
            let mut current = fullscreen_foreground();
            loop {
                std::thread::sleep(POLL_INTERVAL);
                let next = match unsafe { SHQueryUserNotificationState() } {
                    Ok(state) => game_mode_for(state, foreground_belongs_to_self()),
                    Err(error) => {
                        eprintln!("全屏前台检测失败：{error}");
                        continue;
                    }
                };
                if next != current {
                    current = next;
                    set_fullscreen(next);
                    let _ = app.emit("fullscreen-game", next);
                }
            }
        })
        .ok();
}

#[tauri::command]
pub fn get_fullscreen_game() -> bool {
    fullscreen_foreground()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quns(value: i32) -> QUERY_USER_NOTIFICATION_STATE {
        QUERY_USER_NOTIFICATION_STATE(value)
    }

    #[test]
    fn fullscreen_states_map_to_game_mode() {
        // 独占 D3D、无边框/F11 全屏（BUSY）、UWP 全屏、演示模式 → 游戏模式
        for value in [2, 3, 4, 7] {
            assert!(state_is_fullscreen(quns(value)), "QUNS {value} 应视为全屏");
        }
        // 正常桌面、无人（锁屏）、安静时段、未知值 → 不干预
        for value in [1, 5, 6, 0, 99] {
            assert!(!state_is_fullscreen(quns(value)), "QUNS {value} 不应视为全屏");
        }
    }

    #[test]
    fn own_fullscreen_never_counts_as_game() {
        // 声屿自己的覆盖全屏也会让系统报 QUNS_BUSY，必须排除，否则桌面歌词被降帧。
        for value in [2, 3, 4, 7] {
            assert!(!game_mode_for(quns(value), true), "QUNS {value} 属于本进程，不应进入游戏模式");
        }
        assert!(game_mode_for(quns(3), false));
    }

    #[test]
    fn flag_roundtrips() {
        let previous = fullscreen_foreground();
        set_fullscreen(!previous);
        assert_eq!(fullscreen_foreground(), !previous);
        set_fullscreen(previous);
        assert_eq!(fullscreen_foreground(), previous);
    }
}
