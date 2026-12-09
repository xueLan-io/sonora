//! 后台工作线程：静音模式虚拟消费、频谱分析（结果写入共享状态供前端轮询）。
//! 与引擎主体分离，避免环形缓冲/线程/流创建的关注点耦合。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rtrb::{Consumer, Producer};

use crate::audio::fft::SpectrumAnalyzer;
use crate::audio::shared::Shared;

/// 静音模式（无输出设备或开流失败）：按设备速率排空播放环形缓冲，
/// 使播放位置与频谱继续推进。与真实回调一致地处理暂停与重置请求。
pub fn spawn_virtual_consumer(
    mut consumer: Consumer<f32>,
    mut spectrum: Producer<f32>,
    shared: Arc<Shared>,
    out_rate: u32,
    channels: usize,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let channels = channels.max(1);
    std::thread::spawn(move || {
        while !stop.load(Ordering::Acquire) {
            // 重置/排空请求（seek、切歌）——与真实回调保持同一语义
            shared.flushing.store(true, Ordering::Release);
            if shared.flush.swap(false, Ordering::AcqRel) {
                while consumer.pop().is_ok() {}
                if shared.reset_pending.swap(false, Ordering::Relaxed) {
                    let target = shared.reset_frames.load(Ordering::Relaxed);
                    shared.consumed_frames.store(target, Ordering::Relaxed);
                }
            }
            shared.flushing.store(false, Ordering::Release);
            let playing = shared.playing.load(Ordering::Relaxed);
            let avail = consumer.slots();
            if playing && avail > 0 {
                let n = avail.min(9600);
                for _ in 0..n {
                    if let Ok(s) = consumer.pop() {
                        let _ = spectrum.push(s);
                    }
                }
                let frames = n / channels;
                shared
                    .consumed_frames
                    .fetch_add(frames as u64, Ordering::Relaxed);
                let ms = (frames as u64) * 1000 / out_rate as u64;
                std::thread::sleep(Duration::from_millis(ms.max(1)));
            } else {
                std::thread::sleep(Duration::from_millis(4));
            }
        }
    })
}

/// 频谱线程：FFT 后将最新频谱写入共享状态，供前端轮询读取。
/// 同时保留事件推送作为兼容通道（前端默认使用轮询，避免 listen 的 IPC 死锁）。
pub fn spawn_spectrum_thread(
    mut consumer: Consumer<f32>,
    out_rate: u32,
    shared: Arc<crate::audio::shared::Shared>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut analyzer = SpectrumAnalyzer::new(2048);
        let mut acc: Vec<f32> = Vec::with_capacity(2048);
        let mut last = Instant::now();
        while !stop.load(Ordering::Acquire) {
            while let Ok(s) = consumer.pop() {
                acc.push(s);
            }
            if acc.len() > 2048 * 8 {
                let excess = acc.len() - 2048;
                acc.drain(0..excess);
            }
            if acc.len() >= 2048 && last.elapsed() >= Duration::from_millis(33) {
                let bars = analyzer.analyze(&acc[acc.len() - 2048..], 1, out_rate);
                if let Ok(mut latest) = shared.spectrum.lock() {
                    *latest = bars;
                }
                last = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    })
}
