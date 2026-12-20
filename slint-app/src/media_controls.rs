//! 系统媒体浮层（SMTC）+ 多媒体键。
//!
//! 口径与 src-tauri/src/system_controls.rs 的 SMTC 部分一致：
//! - 用 `ISystemMediaTransportControlsInterop::GetForWindow` 取到窗口自己的
//!   `SystemMediaTransportControls`，媒体浮层才归本窗口；
//! - 播放 / 暂停 / 停止 / 上一首 / 下一首 五个按钮都启用，按下即投递引擎命令；
//! - 时间线随播放位置更新，浮层拖动进度超过 1.5 秒才算拖动（过滤自身回写）；
//! - 没有曲目时报 Stopped 而不是 Paused。
//!
//! 回调在 WinRT 线程执行，只投递引擎命令（`AudioEngine::send` 是通道，线程安全）。

#![cfg(windows)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use windows::core::{factory, HSTRING};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
    SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs, SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;

use sonora_core::audio::EngineCommand;
use sonora_core::models::Track;

/// 媒体浮层句柄 + 上次显示状态（供 UI 线程更新）。
pub struct MediaControls {
    controls: SystemMediaTransportControls,
    last_track_key: std::sync::Mutex<String>,
    last_position: Arc<AtomicU64>,
}

fn playback_status(playing: bool, has_track: bool) -> MediaPlaybackStatus {
    match (has_track, playing) {
        (false, _) => MediaPlaybackStatus::Stopped,
        (true, true) => MediaPlaybackStatus::Playing,
        (true, false) => MediaPlaybackStatus::Paused,
    }
}

/// 浮层拖动进度请求：偏离当前播放位置超过 1.5 秒才视为拖动。
fn seek_requested(current_ms: u64, requested_ms: u64) -> bool {
    requested_ms.abs_diff(current_ms) > 1500
}

impl MediaControls {
    /// 绑定到窗口（HWND）并挂上按钮/拖动回调。`send` 用于投递引擎命令。
    pub fn attach(
        hwnd: isize,
        send: impl Fn(EngineCommand) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let interop: ISystemMediaTransportControlsInterop =
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()
                .map_err(|e| e.to_string())?;
        let controls: SystemMediaTransportControls =
            unsafe { interop.GetForWindow(HWND(hwnd as *mut _)) }.map_err(|e| e.to_string())?;
        controls.SetIsPlayEnabled(true).map_err(|e| e.to_string())?;
        controls.SetIsPauseEnabled(true).map_err(|e| e.to_string())?;
        controls.SetIsStopEnabled(true).map_err(|e| e.to_string())?;
        controls.SetIsNextEnabled(true).map_err(|e| e.to_string())?;
        controls.SetIsPreviousEnabled(true).map_err(|e| e.to_string())?;

        let last_position = Arc::new(AtomicU64::new(0));
        let send = Arc::new(send);

        // 按钮回调：只投递命令
        {
            let send = send.clone();
            let handler = TypedEventHandler::<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>::new(
                move |_, args| {
                    if let Some(args) = args.as_ref() {
                        if let Ok(button) = args.Button() {
                            let command = match button {
                                SystemMediaTransportControlsButton::Play => {
                                    Some(EngineCommand::Resume)
                                }
                                SystemMediaTransportControlsButton::Pause => {
                                    Some(EngineCommand::Pause)
                                }
                                SystemMediaTransportControlsButton::Stop => {
                                    Some(EngineCommand::Stop)
                                }
                                SystemMediaTransportControlsButton::Next => {
                                    Some(EngineCommand::Next)
                                }
                                SystemMediaTransportControlsButton::Previous => {
                                    Some(EngineCommand::Prev)
                                }
                                _ => None,
                            };
                            if let Some(command) = command {
                                send(command);
                            }
                        }
                    }
                    Ok(())
                },
            );
            controls.ButtonPressed(&handler).map_err(|e| e.to_string())?;
            // 回调必须活到进程结束：句柄由 controls 持有，这里故意泄漏一份
            std::mem::forget(handler);
        }
        // 拖动进度回调
        {
            let send = send.clone();
            let position = last_position.clone();
            let handler = TypedEventHandler::<SystemMediaTransportControls, PlaybackPositionChangeRequestedEventArgs>::new(
                move |_, args| {
                    if let Some(args) = args.as_ref() {
                        if let Ok(span) = args.RequestedPlaybackPosition() {
                            let requested = (span.Duration / 10_000).max(0) as u64;
                            let current = position.load(Ordering::Acquire);
                            if seek_requested(current, requested) {
                                send(EngineCommand::Seek(requested));
                            }
                        }
                    }
                    Ok(())
                },
            );
            controls
                .PlaybackPositionChangeRequested(&handler)
                .map_err(|e| e.to_string())?;
            std::mem::forget(handler);
        }
        Ok(Self {
            controls,
            last_track_key: std::sync::Mutex::new(String::new()),
            last_position,
        })
    }

    /// 推送播放状态 + 当前曲目 + 时间线（每 tick 调一次，内部做去重）。
    pub fn update(&self, track: Option<&Track>, playing: bool, position_ms: u64) {
        let has_track = track.is_some();
        let _ = self
            .controls
            .SetPlaybackStatus(playback_status(playing, has_track));
        let Some(track) = track else {
            self.last_track_key
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
            return;
        };
        // 曲目显示去重：同一曲目 + 封面路径不重复刷新
        let key = format!("{}\u{1}{}", track.id, track.cover_path.clone().unwrap_or_default());
        let changed = {
            let mut last = self.last_track_key.lock().unwrap_or_else(|e| e.into_inner());
            if *last == key {
                false
            } else {
                *last = key;
                true
            }
        };
        if changed {
            if let Ok(updater) = self.controls.DisplayUpdater() {
                let _ = updater.SetType(MediaPlaybackType::Music);
                if let Ok(music) = updater.MusicProperties() {
                    let _ = music.SetTitle(&HSTRING::from(track.title.as_str()));
                    let _ = music.SetArtist(&HSTRING::from(track.artist.as_str()));
                    let _ = music.SetAlbumTitle(&HSTRING::from(track.album.as_str()));
                }
                let _ = updater.Update();
            }
        }
        // 时间线
        self.last_position.store(position_ms, Ordering::Release);
        if let Ok(timeline) = SystemMediaTransportControlsTimelineProperties::new() {
            let duration = track.duration_ms as i64;
            let position = position_ms.min(track.duration_ms) as i64;
            let _ = timeline.SetStartTime(TimeSpan { Duration: 0 });
            let _ = timeline.SetEndTime(TimeSpan {
                Duration: duration * 10_000,
            });
            let _ = timeline.SetMinSeekTime(TimeSpan { Duration: 0 });
            let _ = timeline.SetMaxSeekTime(TimeSpan {
                Duration: duration * 10_000,
            });
            let _ = timeline.SetPosition(TimeSpan {
                Duration: position * 10_000,
            });
            let _ = self.controls.UpdateTimelineProperties(&timeline);
        }
    }
}