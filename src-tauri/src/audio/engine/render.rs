#![allow(unused_imports)]
use crate::audio::OUT_RATE;
use super::{RING_SECONDS, FILL_CHUNK, STATE_INTERVAL, FADE_MS, BLUETOOTH_SHARED_FALLBACK, OTHER_STREAMS_FALLBACK, EngineCommand, OutputConfig, OutputSwitch, ExclusiveFailure, PendingNewDevice, NEW_DEVICE_GRACE, added_endpoint_names, takeover_candidates, AudioEngine, Engine, SessionOpener, EngineServices, engine_thread};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use rtrb::{Producer, RingBuffer};
use tauri::{AppHandle, Emitter};
use crate::audio::device_session::DeviceSession;
use crate::audio::eq::Equalizer;
use crate::audio::io_bridge::{CallbackIo, RingIo};
use crate::audio::output::resolve_device;
use crate::audio::pipeline::TrackPipeline;
use crate::audio::{device_memory, device_notify, io_bridge, keep_awake, listening, output, output_stats, shared, state_delivery};
use crate::db::Db;
use crate::models::{PlayerState, Track};
use crate::util;
pub(in crate::audio) fn normalize_source_rate(rate: u32) -> u32 {
    let pcm_rate = if rate > 768_000 && rate % 64 == 0 {
        rate / 64
    } else {
        rate
    };
    if (8_000..=768_000).contains(&pcm_rate) {
        pcm_rate
    } else {
        OUT_RATE
    }
}

/// 创建播放环形缓冲与频谱环形缓冲。播放环形缓冲按「帧 × 声道」计量，
/// 容量用帧数算完再乘声道数，多声道时时间长度与立体声一致。
pub(in crate::audio) fn make_rings(
    rate: u32,
    channels: usize,
) -> (
    Producer<f32>,
    rtrb::Consumer<f32>,
    Producer<f32>,
    rtrb::Consumer<f32>,
) {
    let channels = channels.max(1);
    let capacity = (rate as usize * RING_SECONDS).max(rate as usize * 4) * channels;
    let (p, c) = RingBuffer::<f32>::new(capacity);
    let (sp, sc) = RingBuffer::<f32>::new(rate as usize * 2);
    (p, c, sp, sc)
}

/// 块边界增益斜坡。淡入从静音爬向 1，淡出从当前值降向 0；增益用整数帧位
/// 计算（pos/total），保证恰好到达 1.0 后直通，稳态播放零额外开销。
/// 斜坡按「帧」推进而不是按样本，多声道时淡入淡出的时长才是 `FADE_MS`。
pub(super) struct FadeGate {
    total: u32,
    pos: u32,
}
impl FadeGate {
    pub(super) fn new(sample_rate: u32) -> Self {
        let total = ((sample_rate as f32 * FADE_MS as f32 / 1000.0).ceil() as u32).max(1);
        Self { total, pos: 0 }
    }
    pub(super) fn silent(&self) -> bool {
        self.pos == 0
    }
    pub(super) fn reset(&mut self) {
        self.pos = 0;
    }
    pub(super) fn gain(&self) -> f32 {
        self.pos as f32 / self.total as f32
    }
    /// 淡入：逐帧步进增益并乘到该帧所有声道；已满则直通。
    pub(super) fn apply(&mut self, data: &mut [f32], channels: usize) {
        if self.pos >= self.total {
            return;
        }
        let channels = channels.max(1);
        for frame in data.chunks_exact_mut(channels) {
            let gain = self.gain();
            for sample in frame.iter_mut() {
                *sample *= gain;
            }
            self.pos = (self.pos + 1).min(self.total);
        }
    }
    /// 淡出：逐帧递减增益并乘到该帧所有声道，末帧归零。
    pub(super) fn fade_out(&mut self, data: &mut [f32], channels: usize) {
        let channels = channels.max(1);
        for frame in data.chunks_exact_mut(channels) {
            self.pos = self.pos.saturating_sub(1);
            let gain = self.gain();
            for sample in frame.iter_mut() {
                *sample *= gain;
            }
        }
    }
}

/// 构造输出回调：取数 -> AB 循环 -> EQ -> 音量/淡出 -> 淡入淡出闸 -> 频谱。
/// 回调只通过 `CallbackIo` 门面与环形缓冲/共享状态交互；声道数来自会话，
/// 不再假设 2（EQ、闸门、频谱都按帧处理）。
pub(in crate::audio) fn build_renderer(mut io: Box<dyn CallbackIo + Send>) -> impl FnMut(&mut [f32]) + Send + 'static {
    let rate = io.out_rate();
    let channels = io.channels().max(1);
    let mut eq = Equalizer::new(channels, rate);
    let mut gate = FadeGate::new(rate);
    move |data: &mut [f32]| {
        let frames = data.len() / channels;
        if frames == 0 {
            return;
        }
        // 淡出挂起（切歌/暂停/seek/停止）：先按斜坡把残余数据拉到静音再处理
        // flush，避免上一块末样本直接跳到 0 产生爆音。没有残余数据时立即完成。
        if io.pause_fade_pending() {
            if !gate.silent() && io.begin_block(frames) {
                for frame in data.chunks_exact_mut(channels) {
                    io.next_frame_into(frame);
                }
                io.end_block();
                io.note_consumed(io.data_frames(frames));
                let (gains, enabled) = io.eq_params();
                if enabled {
                    eq.set_gains(&gains);
                    for frame in data.chunks_exact_mut(channels) {
                        eq.process_frame(frame);
                    }
                }
                let gain = io.output_gain() * if enabled { eq.headroom_gain() } else { 1.0 };
                if gain != 1.0 {
                    for s in data.iter_mut() {
                        *s = (*s * gain).clamp(-1.0, 1.0);
                    }
                }
                gate.fade_out(data, channels);
                if gate.silent() {
                    gate.reset();
                    io.clear_pause_fade();
                }
                return;
            }
            gate.reset();
            io.clear_pause_fade();
        }
        // 有待处理的排空/重置（seek、切歌）
        if io.take_flush() {
            io.drain();
            io.apply_reset();
            gate.reset();
            data.fill(0.0);
            return;
        }
        // Apply paused seeks immediately instead of deferring them until Resume.
        if !io.is_playing() {
            data.fill(0.0);
            return;
        }
        if !io.begin_block(frames) {
            // 欠载/EOF：下一块有数时从静音淡入，避免恢复时爆音
            gate.reset();
            data.fill(0.);
            return;
        }
        // 取数（交错帧）
        for frame in data.chunks_exact_mut(channels) {
            io.next_frame_into(frame);
        }
        io.end_block();
        let read = io.data_frames(frames);
        let consumed = io.note_consumed(read);
        // AB 区间循环
        let (a, b) = io.ab_bounds();
        if b > a {
            let speed = io.speed();
            let rate = io.out_rate() as f64;
            let pos_ms = consumed as f64 / rate * speed * 1000.0;
            if pos_ms >= b as f64 {
                let target = (a as f64 * rate / (1000.0 * speed)) as u64;
                io.request_ab_seek(a, target);
                gate.fade_out(data, channels);
                return;
            }
        }
        // EQ
        let (gains, enabled) = io.eq_params();
        if enabled {
            eq.set_gains(&gains);
            for frame in data.chunks_exact_mut(channels) {
                eq.process_frame(frame);
            }
        }
        // 音量 + 睡眠淡出
        let gain = io.output_gain() * if enabled { eq.headroom_gain() } else { 1.0 };
        if gain != 1.0 {
            for s in data.iter_mut() {
                *s = (*s * gain).clamp(-1.0, 1.0);
            }
        }
        // 块边界淡入淡出（新会话/恢复/欠载恢复从静音爬升）
        gate.apply(data, channels);
        // 本块欠载补零：下一块从静音淡入，避免数据恢复时爆音
        if read < frames as u64 {
            gate.reset();
        }
        // 频谱（各声道等权混合成单声道）
        if io.viz_enabled() {
            let scale = 1.0 / channels as f32;
            for frame in data.chunks_exact(channels) {
                io.feed_spectrum(frame.iter().sum::<f32>() * scale);
            }
        }
    }
}

