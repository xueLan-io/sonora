//! A bounded latest-state mailbox isolates UI/OS listeners from the audio loop.
use std::sync::{Arc, Condvar, Mutex};

use crate::models::PlayerState;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// 桌面歌词窗口的默认推送间隔（与引擎稳态广播一致）。
pub const DESKTOP_LYRICS_INTERVAL_MS: u64 = 250;
/// 开启“降低桌面歌词刷新率”后的推送间隔。
pub const DESKTOP_LYRICS_SLOW_INTERVAL_MS: u64 = 1000;

/// 按设置给出歌词窗口的推送间隔。
pub fn desktop_interval_ms(config: &crate::state::DesktopLyricsSettings) -> u64 {
    if config.low_refresh {
        DESKTOP_LYRICS_SLOW_INTERVAL_MS
    } else {
        DESKTOP_LYRICS_INTERVAL_MS
    }
}

/// 桌面歌词窗口的推送节流。全量 `player-state` 仍按原速率发给主窗、托盘与
/// 系统媒体控制；歌词窗口单独收 `desktop-lyrics-state`，由本闸按设置限频。
/// 播放/暂停切换、切歌与 seek（位置跳变）即时穿透；歌词进度由窗口内的
/// 呈现时钟自行插值，不依赖推送密度。
pub struct DesktopRateGate {
    interval_ms: AtomicU64,
    last: Mutex<Option<GateSnapshot>>,
}
struct GateSnapshot {
    at: Instant,
    playing: bool,
    track: Option<String>,
    position_ms: u64,
}
impl DesktopRateGate {
    pub fn new(interval_ms: u64) -> Self {
        Self {
            interval_ms: AtomicU64::new(interval_ms.max(50)),
            last: Mutex::new(None),
        }
    }
    pub fn set_interval_ms(&self, ms: u64) {
        self.interval_ms.store(ms.max(50), Ordering::Release);
    }
    pub fn interval_ms(&self) -> u64 {
        self.interval_ms.load(Ordering::Acquire)
    }
    pub fn allows(&self, state: &PlayerState) -> bool {
        self.allows_at(Instant::now(), state)
    }
    pub fn allows_at(&self, now: Instant, state: &PlayerState) -> bool {
        let snapshot = GateSnapshot {
            at: now,
            playing: state.playing,
            track: state.track.as_ref().map(|t| t.id.clone()),
            position_ms: state.position_ms,
        };
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let Some(previous) = last.as_ref() else {
            *last = Some(snapshot);
            return true;
        };
        let significant = previous.playing != snapshot.playing || previous.track != snapshot.track;
        // 相对上次放行的位置跳变视为 seek；暂停时同样适用。
        let seek = snapshot.position_ms.abs_diff(previous.position_ms) > 1500;
        let due =
            now.duration_since(previous.at).as_millis() as u64 >= self.interval_ms.load(Ordering::Acquire);
        if significant || seek || due {
            *last = Some(snapshot);
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
struct Slot {
    latest: Option<PlayerState>,
    closed: bool,
}

#[derive(Default)]
struct Mailbox {
    slot: Mutex<Slot>,
    ready: Condvar,
}

pub(super) struct Publisher(Arc<Mailbox>);

impl Publisher {
    pub(super) fn start(mut emit: impl FnMut(PlayerState) + Send + 'static) -> Self {
        let mailbox = Arc::new(Mailbox::default());
        let worker = mailbox.clone();
        std::thread::spawn(move || {
            let _apartment = super::output::OutputApartment::enter();
            loop {
                let next = {
                    let slot = worker.slot.lock().unwrap_or_else(|e| e.into_inner());
                    let mut slot = worker
                        .ready
                        .wait_while(slot, |slot| slot.latest.is_none() && !slot.closed)
                        .unwrap_or_else(|e| e.into_inner());
                    if slot.closed {
                        return;
                    }
                    slot.latest.take().unwrap()
                };
                // Never hold the mailbox lock while calling Tauri or OS code.
                emit(next);
            }
        });
        Self(mailbox)
    }

    pub(super) fn publish(&self, state: PlayerState) {
        self.0.slot.lock().unwrap_or_else(|e| e.into_inner()).latest = Some(state);
        self.0.ready.notify_one();
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.0.slot.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.0.ready.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn state(playing: bool, position_ms: u64) -> PlayerState {
        let mut state = crate::models::PlayerState::default();
        state.playing = playing;
        state.position_ms = position_ms;
        state
    }

    #[test]
    fn desktop_rate_gate_throttles_but_passes_significant_changes() {
        let gate = DesktopRateGate::new(250);
        let t0 = Instant::now();
        assert!(gate.allows_at(t0, &state(true, 0)), "首次必须放行");
        // 间隔内稳态推进：全部拦截
        for ms in [80u64, 160, 240] {
            assert!(
                !gate.allows_at(t0 + Duration::from_millis(ms), &state(true, ms)),
                "{ms}ms 处不应放行"
            );
        }
        // 到期放行
        assert!(gate.allows_at(t0 + Duration::from_millis(260), &state(true, 260)));
        // 播放/暂停切换立即穿透
        assert!(gate.allows_at(t0 + Duration::from_millis(280), &state(false, 260)));
        // seek：位置跳变立即穿透（含暂停态）
        assert!(gate.allows_at(t0 + Duration::from_millis(300), &state(false, 30_000)));
        // 切歌穿透
        let mut next = state(true, 0);
        next.track = Some(crate::models::Track {
            id: "next".into(),
            ..Default::default()
        });
        assert!(gate.allows_at(t0 + Duration::from_millis(320), &next));
    }

    #[test]
    fn desktop_rate_gate_honors_slow_interval_setting() {
        let gate = DesktopRateGate::new(DESKTOP_LYRICS_INTERVAL_MS);
        assert_eq!(gate.interval_ms(), 250);
        gate.set_interval_ms(DESKTOP_LYRICS_SLOW_INTERVAL_MS);
        assert_eq!(gate.interval_ms(), 1000);
        let t0 = Instant::now();
        assert!(gate.allows_at(t0, &state(true, 0)));
        assert!(!gate.allows_at(t0 + Duration::from_millis(300), &state(true, 300)));
        assert!(gate.allows_at(t0 + Duration::from_millis(1000), &state(true, 1000)));
        // 过小的间隔被钳制，避免设置错误打回全速率
        gate.set_interval_ms(1);
        assert_eq!(gate.interval_ms(), 50);
    }

    #[test]
    fn blocked_event_listener_cannot_stop_engine_snapshots_and_backlog_is_coalesced() {
        let (arrived_tx, arrived_rx) = channel();
        let (release_tx, release_rx) = channel();
        let publisher = Publisher::start(move |state| {
            arrived_tx.send(state.revision).unwrap();
            if state.revision == 1 {
                release_rx.recv().unwrap();
            }
        });
        let (done_tx, done_rx) = channel();
        let producer = std::thread::spawn(move || {
            let mut engine = super::super::engine_tests::engine();
            engine.state_events = Some(publisher);
            engine.emit_state();
            assert_eq!(arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
            for _ in 0..100 {
                engine.emit_state();
            }
            assert_eq!(engine.state_ref.lock().unwrap().revision, 101);
            done_tx.send(()).unwrap();
            assert_eq!(
                arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                101
            );
            assert!(arrived_rx.try_recv().is_err());
        });
        // If publication waits for the blocked listener, this fails rather than
        // hanging the test process. Releasing the worker also permits cleanup.
        let produced = done_rx.recv_timeout(Duration::from_secs(5));
        release_tx.send(()).unwrap();
        producer.join().unwrap();
        produced.unwrap();
    }
}
