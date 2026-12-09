//! 音频回调的 I/O 与播放参数门面。
//!
//! 输出回调（实时线程）只依赖 `CallbackIo` 接口：取数、排空、送频谱、读取播放参数。
//! 所有原子状态访问集中在 `RingIo` 实现中，回调本体不接触共享状态细节，
//! 既保证实时路径的简洁，也让回调可替换（测试/静默实现）。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use rtrb::{Consumer, Producer};

use crate::audio::shared::Shared;

/// 默认/共享输出采样率。独占模式下会话可以跟随源采样率，
/// 该常量仍作为共享模式与不可协商时的回退值。
pub const OUT_RATE: u32 = 48000;

pub(crate) fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 输出回调的样本 I/O 与播放参数
pub trait CallbackIo {
    fn begin_block(&mut self, _frames: usize) -> bool {
        true
    }
    fn end_block(&mut self) {}
    fn data_frames(&self, requested: usize) -> u64 {
        requested as u64
    }
    /// 交错帧的声道数（环形缓冲里一帧占多少 f32）
    fn channels(&self) -> usize {
        2
    }
    /// 取一帧立体声样本。仅用于立体声会话；多声道请走 [`CallbackIo::next_frame_into`]。
    fn next_frame(&mut self) -> (f32, f32);
    /// 取一帧到 `frame`（长度等于 [`CallbackIo::channels`]）。
    /// 数据不足时整帧补零并计入欠载，绝不留半个帧在缓冲里。
    fn next_frame_into(&mut self, frame: &mut [f32]) {
        let (l, r) = self.next_frame();
        if frame.len() == 2 {
            frame[0] = l;
            frame[1] = r;
        } else {
            frame.fill(0.0);
        }
    }
    /// 排空待播数据（seek/切歌时）
    fn drain(&mut self);
    /// 送一帧单声道样本到频谱缓冲
    fn feed_spectrum(&mut self, mono: f32);
    /// 是否正在播放（未暂停）
    fn is_playing(&self) -> bool;
    /// 有待处理的排空/重置请求时返回 true（并消费该标记）
    fn take_flush(&mut self) -> bool;
    /// 应用挂起的位置重置
    fn apply_reset(&mut self);
    /// 淡出挂起（切歌/暂停/seek 时先把残余数据拉到静音再切换）
    fn pause_fade_pending(&self) -> bool {
        false
    }
    /// 清除淡出挂起标记
    fn clear_pause_fade(&self) {}
    /// 当前 EQ 十段增益与总开关
    fn eq_params(&self) -> ([f64; 10], bool);
    /// 当前输出增益（音量 × 睡眠淡出，含平滑）
    fn output_gain(&mut self) -> f32;
    /// AB 循环边界（毫秒；0 表示未设置）
    fn ab_bounds(&self) -> (u64, u64);
    /// 记录已播放帧数，返回累计值
    fn note_consumed(&mut self, frames: u64) -> u64;
    /// 请求跳转到 AB 区间起点
    fn request_ab_seek(&mut self, a_ms: u64, target_frames: u64);
    /// 输出采样率
    fn out_rate(&self) -> u32;
    /// 当前变速倍率
    fn speed(&self) -> f64;
    /// 可视化是否开启
    fn viz_enabled(&self) -> bool;
}

/// 基于 SPSC 环形缓冲 + 共享原子状态的实现
pub struct RingIo {
    consumer: Consumer<f32>,
    spectrum: Producer<f32>,
    shared: Arc<Shared>,
    vol_smooth: f32,
    stats: Option<Arc<super::output_stats::OutputStats>>,
    armed: bool,
    block_missing: u64,
    block_read: u64,
    block_expected: bool,
    rate: u32,
    channels: usize,
}

impl RingIo {
    pub fn new(consumer: Consumer<f32>, spectrum: Producer<f32>, shared: Arc<Shared>) -> Self {
        let vol_smooth = f32::from_bits(shared.volume.load(Ordering::Relaxed));
        Self {
            consumer,
            spectrum,
            shared,
            vol_smooth,
            stats: None,
            armed: false,
            block_missing: 0,
            block_read: 0,
            block_expected: false,
            rate: OUT_RATE,
            channels: 2,
        }
    }
    /// 本次输出会话的实际采样率（独占可跟随源采样率）。
    pub fn with_rate(mut self, rate: u32) -> Self {
        self.rate = rate.max(8_000);
        self
    }
    /// 本次输出会话的交错声道数（必须与开流时的布局一致）。
    pub fn with_channels(mut self, channels: usize) -> Self {
        self.channels = channels.max(1);
        self
    }
    pub fn with_stats(mut self, stats: Arc<super::output_stats::OutputStats>) -> Self {
        self.stats = Some(stats);
        self
    }
}

impl CallbackIo for RingIo {
    fn begin_block(&mut self, frames: usize) -> bool {
        self.block_missing = 0;
        self.block_read = 0;
        self.block_expected = self.shared.audio_expected.load(Ordering::Acquire);
        let available = self.consumer.slots() / self.channels;
        // Startup/seek needs one complete callback of data, or a short EOF tail.
        if !self.armed {
            if available < frames && (self.block_expected || available == 0) {
                return false;
            }
            self.armed = true;
        }
        if let Some(stats) = &self.stats {
            if self.block_expected {
                stats
                    .min_available_frames
                    .fetch_min(available as u64, Ordering::Relaxed);
            }
        }
        true
    }
    fn end_block(&mut self) {
        if let Some(stats) = &self.stats {
            stats
                .data_frames
                .fetch_add(self.block_read, Ordering::Relaxed);
            if self.block_expected && self.block_missing > 0 {
                stats
                    .missing_frames
                    .fetch_add(self.block_missing, Ordering::Relaxed);
                stats.underrun_blocks.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    fn data_frames(&self, _requested: usize) -> u64 {
        self.block_read
    }
    fn channels(&self) -> usize {
        self.channels
    }

    #[inline]
    fn next_frame(&mut self) -> (f32, f32) {
        debug_assert_eq!(self.channels, 2, "多声道会话必须使用 next_frame_into");
        let mut frame = [0.0f32; 2];
        self.next_frame_into(&mut frame);
        (frame[0], frame[1])
    }

    #[inline]
    fn next_frame_into(&mut self, frame: &mut [f32]) {
        let channels = self.channels;
        if frame.len() < channels || self.consumer.slots() < channels {
            self.block_missing += 1;
            frame.fill(0.0);
            return;
        }
        for sample in frame.iter_mut().take(channels) {
            // 上面已核对可用样本数，pop 必定成功
            *sample = self.consumer.pop().unwrap_or(0.0);
        }
        self.block_read += 1;
    }

    fn drain(&mut self) {
        while self.consumer.pop().is_ok() {}
        self.armed = false;
    }

    #[inline]
    fn feed_spectrum(&mut self, mono: f32) {
        let _ = self.spectrum.push(mono);
    }

    fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    fn take_flush(&mut self) -> bool {
        self.shared.flushing.store(true, Ordering::Release);
        if self.shared.flush.swap(false, Ordering::AcqRel) {
            true
        } else {
            self.shared.flushing.store(false, Ordering::Release);
            false
        }
    }

    fn apply_reset(&mut self) {
        if self.shared.reset_pending.swap(false, Ordering::Relaxed) {
            let target = self.shared.reset_frames.load(Ordering::Relaxed);
            self.shared.consumed_frames.store(target, Ordering::Relaxed);
        }
        self.shared.flushing.store(false, Ordering::Release);
    }

    fn pause_fade_pending(&self) -> bool {
        self.shared.pause_fade.load(Ordering::Acquire)
    }

    fn clear_pause_fade(&self) {
        self.shared.pause_fade.store(false, Ordering::Release);
    }

    fn eq_params(&self) -> ([f64; 10], bool) {
        let mut gains = [0.0f64; 10];
        for (slot, out) in self.shared.eq_gains.iter().zip(gains.iter_mut()) {
            *out = f32::from_bits(slot.load(Ordering::Relaxed)) as f64;
        }
        (gains, self.shared.eq_enabled.load(Ordering::Relaxed))
    }

    fn output_gain(&mut self) -> f32 {
        let target = if self.shared.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            f32::from_bits(self.shared.volume.load(Ordering::Relaxed))
        };
        self.vol_smooth += (target - self.vol_smooth) * 0.25;
        let fade_start = self.shared.sleep_fade_start.load(Ordering::Relaxed);
        let mut fade = 1.0f32;
        if fade_start > 0 {
            fade = (1.0 - now_millis().saturating_sub(fade_start) as f32 / 3000.0).clamp(0.0, 1.0);
        }
        let mut gain = self.vol_smooth * fade;
        // ReplayGain 响度均衡：曲目级线性系数（含峰值防削波上限）
        if self.shared.replay_gain_enabled.load(Ordering::Relaxed) {
            gain *= f32::from_bits(self.shared.replay_gain.load(Ordering::Relaxed));
        }
        gain
    }

    fn ab_bounds(&self) -> (u64, u64) {
        (
            self.shared.ab_a.load(Ordering::Relaxed),
            self.shared.ab_b.load(Ordering::Relaxed),
        )
    }

    fn note_consumed(&mut self, frames: u64) -> u64 {
        self.shared
            .consumed_frames
            .fetch_add(frames, Ordering::Relaxed)
            + frames
    }

    fn request_ab_seek(&mut self, a_ms: u64, target_frames: u64) {
        self.shared
            .ab_seek
            .store(a_ms.saturating_add(1), Ordering::Relaxed);
        self.shared
            .reset_frames
            .store(target_frames, Ordering::Relaxed);
        self.shared.reset_pending.store(true, Ordering::Relaxed);
        self.shared.flush.store(true, Ordering::Relaxed);
    }

    fn out_rate(&self) -> u32 {
        self.rate
    }

    fn speed(&self) -> f64 {
        f64::from_bits(self.shared.speed.load(Ordering::Relaxed))
    }

    fn viz_enabled(&self) -> bool {
        self.shared.viz_enabled.load(Ordering::Relaxed)
    }
}

/// 静音实现（测试用）
#[allow(dead_code)]
pub struct SilentIo;

impl CallbackIo for SilentIo {
    fn next_frame(&mut self) -> (f32, f32) {
        (0.0, 0.0)
    }
    fn drain(&mut self) {}
    fn feed_spectrum(&mut self, _mono: f32) {}
    fn is_playing(&self) -> bool {
        false
    }
    fn take_flush(&mut self) -> bool {
        false
    }
    fn apply_reset(&mut self) {}
    fn eq_params(&self) -> ([f64; 10], bool) {
        ([0.0; 10], false)
    }
    fn output_gain(&mut self) -> f32 {
        1.0
    }
    fn ab_bounds(&self) -> (u64, u64) {
        (0, 0)
    }
    fn note_consumed(&mut self, frames: u64) -> u64 {
        frames
    }
    fn request_ab_seek(&mut self, _a_ms: u64, _target_frames: u64) {}
    fn out_rate(&self) -> u32 {
        OUT_RATE
    }
    fn speed(&self) -> f64 {
        1.0
    }
    fn viz_enabled(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtrb::RingBuffer;

    fn make_io() -> (RingIo, rtrb::Producer<f32>, Arc<Shared>) {
        let shared = Arc::new(Shared::new());
        let (p, c) = RingBuffer::<f32>::new(64);
        let (sp, _sc) = RingBuffer::<f32>::new(64);
        let io = RingIo::new(c, sp, shared.clone());
        (io, p, shared)
    }

    #[test]
    fn next_frame_and_drain() {
        let (mut io, mut p, _s) = make_io();
        for v in [0.1f32, 0.2, 0.3, 0.4] {
            p.push(v).unwrap();
        }
        assert_eq!(io.next_frame(), (0.1, 0.2));
        assert_eq!(io.next_frame(), (0.3, 0.4));
        assert_eq!(io.next_frame(), (0.0, 0.0));
        for i in 0..8 {
            p.push(i as f32).unwrap();
        }
        io.drain();
        assert_eq!(io.next_frame(), (0.0, 0.0));
    }

    #[test]
    fn partial_frame_waits_for_its_right_channel() {
        let (mut io, mut p, _) = make_io();
        p.push(0.25).unwrap();
        assert_eq!(io.next_frame(), (0., 0.));
        p.push(-0.5).unwrap();
        p.push(0.75).unwrap();
        p.push(-1.).unwrap();
        assert_eq!(io.next_frame(), (0.25, -0.5));
        assert_eq!(io.next_frame(), (0.75, -1.));
    }

    #[test]
    fn underruns_count_data_absence_not_zero_samples_or_eof() {
        let (io, mut p, shared) = make_io();
        let stats = super::super::output_stats::OutputStats::new(None, true);
        let mut io = io.with_stats(stats.clone());
        shared.audio_expected.store(true, Ordering::Release);
        assert!(!io.begin_block(2)); // startup is not an underrun
        for _ in 0..4 {
            p.push(0.).unwrap();
        }
        assert!(io.begin_block(2));
        io.next_frame();
        io.next_frame();
        io.end_block();
        assert!(io.begin_block(2));
        io.next_frame();
        io.next_frame();
        io.end_block();
        shared.audio_expected.store(false, Ordering::Release);
        assert!(io.begin_block(2));
        io.next_frame();
        io.next_frame();
        io.end_block();
        assert_eq!(stats.data_frames.load(Ordering::Relaxed), 2);
        assert_eq!(stats.missing_frames.load(Ordering::Relaxed), 2);
        assert_eq!(stats.underrun_blocks.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn playing_state_roundtrip() {
        let (io, _p, shared) = make_io();
        assert!(!io.is_playing());
        shared
            .playing
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(io.is_playing());
    }

    #[test]
    fn flush_and_reset() {
        let (mut io, _p, shared) = make_io();
        assert!(!io.take_flush());
        shared
            .flush
            .store(true, std::sync::atomic::Ordering::Relaxed);
        shared
            .reset_frames
            .store(1234, std::sync::atomic::Ordering::Relaxed);
        shared
            .reset_pending
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(io.take_flush());
        io.apply_reset();
        assert_eq!(
            shared
                .consumed_frames
                .load(std::sync::atomic::Ordering::Relaxed),
            1234
        );
        // 第二次 take 为 false（已消费）
        assert!(!io.take_flush());
    }

    #[test]
    fn eq_params_and_gain() {
        let (mut io, _p, shared) = {
            let shared = Arc::new(Shared::new());
            let (_p, c) = RingBuffer::<f32>::new(8);
            let (sp, _sc) = RingBuffer::<f32>::new(8);
            (RingIo::new(c, sp, shared.clone()), _p, shared)
        };
        let (gains, enabled) = io.eq_params();
        assert!(gains.iter().all(|g| *g == 0.0));
        assert!(enabled);
        // 静音时增益趋近 0
        shared
            .muted
            .store(true, std::sync::atomic::Ordering::Relaxed);
        for _ in 0..50 {
            io.output_gain();
        }
        assert!(io.output_gain() < 0.01);
    }

    #[test]
    fn note_consumed_accumulates() {
        let (mut io, _p, _s) = make_io();
        assert_eq!(io.note_consumed(100), 100);
        assert_eq!(io.note_consumed(50), 150);
    }

    #[test]
    fn ab_seek_request() {
        let (mut io, _p, shared) = make_io();
        io.request_ab_seek(5000, 240000);
        assert_eq!(
            shared.ab_seek.load(std::sync::atomic::Ordering::Relaxed),
            5001
        );
        assert!(shared.flush.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(
            shared
                .reset_frames
                .load(std::sync::atomic::Ordering::Relaxed),
            240000
        );
    }

    #[test]
    fn pause_fade_flags_roundtrip() {
        let (io, _p, shared) = make_io();
        assert!(!io.pause_fade_pending());
        shared
            .pause_fade
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(io.pause_fade_pending());
        io.clear_pause_fade();
        assert!(!shared.pause_fade.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn silent_io() {
        let mut io = SilentIo;
        assert_eq!(io.next_frame(), (0.0, 0.0));
        assert!(!io.is_playing());
        io.feed_spectrum(1.0);
        io.drain();
    }
}
