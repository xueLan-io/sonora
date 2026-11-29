//! 音频引擎：解码线程（生产者）+ cpal 输出回调（消费者）。
//!
//! 数据流：TrackPipeline（解码/重采样/变速） -> SPSC 环形缓冲 -> 输出回调（EQ/音量/AB 循环）
//! 引擎线程负责：命令处理、曲目队列与播放模式、交叉淡入混音、睡眠定时、状态广播。
//! 无输出设备时暂停并保留位置；虚拟消费线程只用于释放待重置的缓冲。

pub mod clip;
pub mod clip_preview;
pub mod decoder;
mod device_memory;
mod device_notify;
mod device_session;
pub mod diagnostics;
pub mod dsd;
pub mod eq;
mod experience;
pub mod fft;
pub mod io_bridge;
pub mod keep_awake;
pub mod lossless;
mod listening;
pub mod output;
pub mod output_stats;
pub mod pcm_format;
pub mod pipeline;
pub mod queue;
pub mod resampler;
pub mod shared;
mod state_delivery;
pub mod stretch;
mod transition;
pub mod workers;

pub use state_delivery::{desktop_interval_ms, DesktopRateGate};

#[cfg(test)]
mod transition_tests;

pub use io_bridge::OUT_RATE;
pub use shared::Shared;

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
use crate::db::Db;
use crate::models::{PlayerState, Track};
use crate::util;

/// 环形缓冲容量（秒）
const RING_SECONDS: usize = 4;
/// 单次填充上限（帧）
const FILL_CHUNK: usize = 8192;
/// 状态广播间隔
const STATE_INTERVAL: Duration = Duration::from_millis(250);
/// 块边界淡入淡出时长（毫秒）：切歌、暂停恢复、seek 与欠载恢复时把增益拉到
/// 0/1，避免波形在任意幅度处被截断产生爆音
const FADE_MS: u32 = 10;
/// 蓝牙设备独占失败回退共享时的统一提示。
const BLUETOOTH_SHARED_FALLBACK: &str =
    "蓝牙设备通常仅支持固定采样率，独占模式可能失败。已自动切换至共享模式，音频播放不受影响。";
/// 检测到其他应用正在播放时让出独占的统一提示。
const OTHER_STREAMS_FALLBACK: &str = "检测到其他应用正在播放，已暂时让出为共享模式，避免其被独占静音；恢复播放时会自动尝试独占。";
/// 暂停后让出独占设备的宽限期：吸收快速暂停/恢复（切歌、试听），避免会话反复重开。
const PAUSE_YIELD_GRACE: Duration = Duration::from_millis(500);

pub enum EngineCommand {
    RestoreSession,
    System(Box<EngineCommand>),
    Experience {
        action: String,
        keys: Vec<String>,
        before: Option<String>,
        number: Option<u64>,
        reply: Sender<Result<PlayerState, String>>,
    },
    StatisticsNotice(String),
    UpdateCover {
        id: String,
        path: Option<String>,
    },
    ExternalPlay(String),
    Play {
        track: Box<Track>,
        queue: Vec<String>,
        index: usize,
        start_ms: u64,
    },
    Pause,
    Resume,
    Toggle,
    Next,
    Prev,
    Enqueue {
        ids: Vec<String>,
        next: bool,
    },
    QueueJump(usize),
    QueueRemove(usize),
    QueueClearUpcoming,
    Seek(u64),
    Stop,
    SetVolume(f64),
    SetMuted(bool),
    SetMode(String),
    SetSpeed(f64),
    SetEq([f64; 10], bool),
    SetCrossfade(u32),
    SetGapless(bool),
    SetAbLoop(Option<(u64, u64)>),
    SetSleepTimer(Option<u64>),
    ConfigureOutput {
        device: Option<String>,
        exclusive: bool,
        rollback_on_failure: bool,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        reply: Sender<Result<OutputSwitch, String>>,
    },
    /// 运行时独占/共享热切换：保持当前设备与曲目位置，不经过设置页保存流程。
    SwitchOutputMode {
        exclusive: bool,
        rollback_on_failure: bool,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        reply: Sender<Result<OutputSwitch, String>>,
    },
    ConfirmOutput(Arc<std::sync::atomic::AtomicBool>),
    /// 应用退出时停止引擎线程
    Shutdown(Sender<()>),
}
#[derive(Clone, Debug)]
pub struct OutputConfig {
    pub device: Option<String>,
    pub exclusive: bool,
}

/// 一次输出切换的结果：`landed` 是实际生效的配置——蓝牙设备上独占失败会自动
/// 落地共享模式，因此可能与请求值不同；`rollback` 是持久化失败时恢复的目标。
#[derive(Clone, Debug)]
pub struct OutputSwitch {
    pub landed: OutputConfig,
    pub rollback: OutputConfig,
}

/// 独占自动恢复计划：从共享切回独占的退避探测。设备事件与切歌会重新武装。
struct ExclusiveRetry {
    attempts: u32,
    next_at: Instant,
}
impl ExclusiveRetry {
    /// 首次重试的等待：给端点/其他应用状态一点稳定时间。
    const BASE_DELAY: Duration = Duration::from_secs(3);
    /// 退避上限：避免与其他应用反复拉锯。
    const MAX_DELAY: Duration = Duration::from_secs(60);
    /// 连续失败上限：超过后暂停自动重试，等设备事件/切歌重新武装。
    const MAX_ATTEMPTS: u32 = 5;

    fn armed() -> Self {
        Self {
            attempts: 0,
            next_at: Instant::now() + Self::BASE_DELAY,
        }
    }
    /// 记录一次失败并推进退避；返回是否仍在恢复期。
    fn record_failure(&mut self) -> bool {
        self.attempts += 1;
        if self.attempts >= Self::MAX_ATTEMPTS {
            return false;
        }
        self.next_at = Instant::now() + Self::BASE_DELAY.mul_f64(2f64.powi(self.attempts as i32 - 1));
        self.next_at = self.next_at.min(Instant::now() + Self::MAX_DELAY);
        true
    }
}

/// 运行态独占失败记录：只用于状态展示与恢复判断，绝不写回用户设置。
#[derive(Clone, Debug)]
struct ExclusiveFailure {
    transport: &'static str,
    reason: String,
}

/// 新接入设备的自动接管任务：宽限期内按巡检节拍重试，超时放弃并提示。
struct PendingNewDevice {
    name: String,
    deadline: Instant,
}
/// 新设备接管宽限：蓝牙端点刚上电往往还打不开流，宽限期内多试几拍。
const NEW_DEVICE_GRACE: Duration = Duration::from_secs(10);

/// 纯端点 diff（便于单测）：返回本轮枚举里新增的设备名——上一轮没有、
/// 当前未激活、且不处于规避期（死端点闪断不算新设备）的端点。
fn added_endpoint_names(
    baseline: &std::collections::HashSet<String>,
    endpoints: &[(Option<String>, String)],
    current_device: Option<&str>,
    excluded: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    endpoints
        .iter()
        .filter(|(id, _)| {
            id.as_deref()
                .is_some_and(|id| !baseline.contains(id) && !excluded(id))
        })
        .map(|(_, name)| name.clone())
        .filter(|name| current_device != Some(name.as_str()))
        .collect()
}

/// 纯策略决策（便于单测）：从新增设备里挑出应自动接管的设备。
/// Smart 只接管记忆中被用户手动选过的设备；Always 接管一切新设备；Manual 不接管。
fn takeover_candidates(
    added: &[String],
    policy: shared::DeviceSwitchPolicy,
    memory: &device_memory::DeviceMemory,
) -> Vec<String> {
    added
        .iter()
        .filter(|name| match policy {
            shared::DeviceSwitchPolicy::Always => true,
            shared::DeviceSwitchPolicy::Manual => false,
            shared::DeviceSwitchPolicy::Smart => memory.is_chosen(name),
        })
        .cloned()
        .collect()
}

/// 引擎句柄（可跨线程克隆）
#[derive(Clone)]
pub struct AudioEngine {
    /// 实时参数（音量/EQ/播放状态等），命令层可直接读取
    pub shared: Arc<Shared>,
    cmd_tx: Sender<EngineCommand>,
    pub state: Arc<Mutex<PlayerState>>,
    pub output_config_lock: Arc<Mutex<()>>,
    pub settings_lock: Arc<Mutex<()>>,
    /// 桌面歌词推送节流闸；设置变更时由命令层同步间隔。
    pub desktop_rate: Arc<DesktopRateGate>,
}

impl AudioEngine {
    pub fn start(
        app: AppHandle,
        db: Arc<Db>,
        preferred_device: Option<String>,
        initial_eq: [f64; 10],
        initial_volume: f64,
    ) -> Self {
        let (cmd_tx, cmd_rx) = channel();
        let settings_lock = Arc::new(Mutex::new(()));
        let shared = Arc::new(Shared::new());
        shared
            .volume
            .store((initial_volume as f32).to_bits(), Ordering::Relaxed);
        for (slot, g) in shared.eq_gains.iter().zip(initial_eq.iter()) {
            slot.store((*g as f32).to_bits(), Ordering::Relaxed);
        }
        let state = Arc::new(Mutex::new(PlayerState {
            volume: initial_volume,
            eq: initial_eq,
            output_device: preferred_device.clone(),
            ..PlayerState::default()
        }));

        let desktop_rate = Arc::new(DesktopRateGate::new(
            state_delivery::DESKTOP_LYRICS_INTERVAL_MS,
        ));
        std::thread::spawn({
            let shared = shared.clone();
            let state = state.clone();
            let stats = listening::start(db.clone(), cmd_tx.clone());
            let settings_lock = settings_lock.clone();
            let desktop_rate = desktop_rate.clone();
            move || {
                engine_thread(
                    app,
                    db,
                    cmd_rx,
                    shared,
                    state,
                    preferred_device,
                    EngineServices {
                        listening: stats,
                        settings_lock,
                        desktop_rate,
                    },
                )
            }
        });

        Self {
            shared,
            cmd_tx,
            state,
            output_config_lock: Arc::new(Mutex::new(())),
            settings_lock,
            desktop_rate,
        }
    }

    pub fn shutdown(&self) {
        self.shared.playing.store(false, Ordering::Relaxed);
        let (sender, receiver) = channel();
        if self.cmd_tx.send(EngineCommand::Shutdown(sender)).is_ok() {
            let _ = receiver.recv_timeout(Duration::from_secs(15));
        }
    }

    pub fn send(&self, cmd: EngineCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
    /// Wait on a blocking command worker, never the UI or global settings lock.
    pub fn configure_output(
        &self,
        device: Option<String>,
        exclusive: bool,
    ) -> Result<OutputSwitch, String> {
        self.configure_target(device, exclusive, true)
    }
    pub fn restore_output(&self, config: OutputConfig) -> Result<(), String> {
        self.configure_target(config.device, config.exclusive, false)
            .map(|_| ())
    }
    /// 运行期独占/共享热切换：沿用当前设备与播放位置，失败自动回滚。
    pub fn switch_output_mode(&self, exclusive: bool) -> Result<OutputSwitch, String> {
        let (reply, received) = channel();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cmd_tx
            .send(EngineCommand::SwitchOutputMode {
                exclusive,
                rollback_on_failure: true,
                cancelled: cancelled.clone(),
                reply,
            })
            .map_err(|_| "音频引擎已停止".to_string())?;
        match received.recv_timeout(Duration::from_secs(25)) {
            Ok(result) => {
                if result.is_ok() {
                    let _ = self.cmd_tx.send(EngineCommand::ConfirmOutput(cancelled));
                }
                result
            }
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                Err("切换输出模式超时，已取消该请求，输出保持原配置".into())
            }
        }
    }
    fn configure_target(
        &self,
        device: Option<String>,
        exclusive: bool,
        rollback_on_failure: bool,
    ) -> Result<OutputSwitch, String> {
        let (reply, received) = channel();
        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cmd_tx
            .send(EngineCommand::ConfigureOutput {
                device,
                exclusive,
                rollback_on_failure,
                cancelled: cancelled.clone(),
                reply,
            })
            .map_err(|_| "音频引擎已停止".to_string())?;
        match received.recv_timeout(Duration::from_secs(25)) {
            Ok(result) => {
                if result.is_ok() {
                    let _ = self.cmd_tx.send(EngineCommand::ConfirmOutput(cancelled));
                }
                result
            }
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                Err("切换输出超时，已取消该请求，输出保持原配置".into())
            }
        }
    }
}

/// 源采样率合法性：非法的标签值（0、超出设备范围）按默认输出采样率处理。
/// DSD 文件的标签采样率是 1-bit 原始速率（如 2.8224 MHz），解码器按 64 抽取
/// 成 PCM，因此目标会话采样率是其 1/64。
fn normalize_source_rate(rate: u32) -> u32 {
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

/// 创建播放环形缓冲与频谱环形缓冲
fn make_rings(
    rate: u32,
) -> (
    Producer<f32>,
    rtrb::Consumer<f32>,
    Producer<f32>,
    rtrb::Consumer<f32>,
) {
    let capacity = (rate as usize * RING_SECONDS).max(rate as usize * 4) * 2;
    let (p, c) = RingBuffer::<f32>::new(capacity);
    let (sp, sc) = RingBuffer::<f32>::new(rate as usize * 2);
    (p, c, sp, sc)
}

/// 块边界增益斜坡。淡入从静音爬向 1，淡出从当前值降向 0；增益用整数帧位
/// 计算（pos/total），保证恰好到达 1.0 后直通，稳态播放零额外开销。
struct FadeGate {
    total: u32,
    pos: u32,
}
impl FadeGate {
    fn new(sample_rate: u32) -> Self {
        let total = ((sample_rate as f32 * FADE_MS as f32 / 1000.0).ceil() as u32).max(1);
        Self { total, pos: 0 }
    }
    fn silent(&self) -> bool {
        self.pos == 0
    }
    fn reset(&mut self) {
        self.pos = 0;
    }
    fn gain(&self) -> f32 {
        self.pos as f32 / self.total as f32
    }
    /// 淡入：每帧步进增益并乘到样本上；已满则直通。
    fn apply(&mut self, data: &mut [f32]) {
        if self.pos >= self.total {
            return;
        }
        for sample in data.iter_mut() {
            *sample *= self.gain();
            self.pos = (self.pos + 1).min(self.total);
        }
    }
    /// 淡出：每帧递减增益并乘到样本上，末样本归零。
    fn fade_out(&mut self, data: &mut [f32]) {
        for sample in data.iter_mut() {
            self.pos = self.pos.saturating_sub(1);
            *sample *= self.gain();
        }
    }
}

/// 构造输出回调：取数 -> AB 循环 -> EQ -> 音量/淡出 -> 淡入淡出闸 -> 频谱。
/// 回调只通过 `CallbackIo` 门面与环形缓冲/共享状态交互。
fn build_renderer(mut io: Box<dyn CallbackIo + Send>) -> impl FnMut(&mut [f32]) + Send + 'static {
    let rate = io.out_rate();
    let mut eq = Equalizer::new(2, rate);
    let mut gate = FadeGate::new(rate);
    move |data: &mut [f32]| {
        let frames = data.len() / 2;
        if frames == 0 {
            return;
        }
        // 淡出挂起（切歌/暂停/seek/停止）：先按斜坡把残余数据拉到静音再处理
        // flush，避免上一块末样本直接跳到 0 产生爆音。没有残余数据时立即完成。
        if io.pause_fade_pending() {
            if !gate.silent() && io.begin_block(frames) {
                for i in 0..frames {
                    let (l, r) = io.next_frame();
                    data[i * 2] = l;
                    data[i * 2 + 1] = r;
                }
                io.end_block();
                io.note_consumed(io.data_frames(frames));
                let (gains, enabled) = io.eq_params();
                if enabled {
                    eq.set_gains(&gains);
                    for frame in data.chunks_exact_mut(2) {
                        eq.process_frame(frame);
                    }
                }
                let gain = io.output_gain() * if enabled { eq.headroom_gain() } else { 1.0 };
                if gain != 1.0 {
                    for s in data.iter_mut() {
                        *s = (*s * gain).clamp(-1.0, 1.0);
                    }
                }
                gate.fade_out(data);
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
        // 取数（立体声交错）
        for i in 0..frames {
            let (l, r) = io.next_frame();
            data[i * 2] = l;
            data[i * 2 + 1] = r;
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
                gate.fade_out(data);
                return;
            }
        }
        // EQ
        let (gains, enabled) = io.eq_params();
        if enabled {
            eq.set_gains(&gains);
            for frame in data.chunks_exact_mut(2) {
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
        gate.apply(data);
        // 本块欠载补零：下一块从静音淡入，避免数据恢复时爆音
        if read < frames as u64 {
            gate.reset();
        }
        // 频谱（单声道混合）
        if io.viz_enabled() {
            for frame in data.chunks_exact(2) {
                io.feed_spectrum((frame[0] + frame[1]) * 0.5);
            }
        }
    }
}

/// 引擎线程内部状态
struct Engine {
    experience: experience::Experience,
    listening: Option<Sender<listening::Message>>,
    current_needs_count: bool,
    incoming_counted: bool,
    state_events: Option<state_delivery::Publisher>,
    state_revision: u64,
    db: Arc<Db>,
    shared: Arc<Shared>,
    state_ref: Arc<Mutex<PlayerState>>,
    producer: Producer<f32>,
    device_name: Option<String>,

    current: Option<Track>,
    pipeline: Option<TrackPipeline>,
    incoming: Option<(Track, TrackPipeline)>, // 交叉淡入中的下一首
    fade_total: u64,
    fade_done: u64,

    queue: Vec<String>,
    queue_index: usize,
    mode: String,
    volume: f64,
    muted: bool,
    speed: f64,
    eq: [f64; 10],
    eq_enabled: bool,
    crossfade_ms: u32,
    gapless: bool,
    ab_loop: Option<(u64, u64)>,
    sleep_deadline: Option<Instant>,
    sleep_pause_at: Option<Instant>,
    duration_ms: u64,
    notice: Option<String>,
    playing: bool,
    frames_played: u64,
    consecutive_failures: u32,
    last_state_emit: Instant,
    state_dirty: bool,
    output_session: Option<DeviceSession>,
    preferred_device: Option<String>,
    exclusive: bool,
    /// 用户期望的独占偏好（与持久化设置一致）。暂时性让出（其他应用在播、
    /// 暂停让出）不改此值，恢复播放时自动重试独占；蓝牙等硬性失败或用户
    /// 显式切换才更新。
    exclusive_preferred: bool,
    /// 主循环上一帧观测到的 playing：检测“开始播放”边沿，安排一次独占重试。
    observed_playing: bool,
    /// 待执行的一次独占重取（播放开始边沿置位，执行或条件消失后清除）。
    reacquire_pending: bool,
    /// 独占暂停让出的宽限计时：暂停稳定超过宽限期才释放设备。
    exclusive_pause_since: Option<Instant>,
    /// 当前输出会话的采样率（独占时可能等于源采样率）。
    out_rate: u32,
    /// 当前曲目的源采样率；切换曲目/输出模式时作为独占协商目标。
    source_rate: u32,
    /// 热插拔兜底：用户设备被拔掉时记住的原配置（运行期有效，不写设置）。
    /// Some 表示当前在系统默认设备上兜底；用户手动切换输出时清除。
    hotplug_fallback: Option<OutputConfig>,
    output_error_tx: Sender<output::OutputError>,
    pending_output: Option<(Arc<std::sync::atomic::AtomicBool>, OutputConfig)>,
    /// 独占自动恢复计划：落在共享且意图为独占时，按退避节拍探测重试。
    /// None 表示无需恢复（已独占、意图关闭，或连续失败等待设备事件重新武装）。
    exclusive_retry: Option<ExclusiveRetry>,
    /// 最近一次独占失败的运行态记录（不写设置）：供状态展示与恢复判断。
    exclusive_failure: Option<ExclusiveFailure>,
    /// 引擎可见的渲染端点集合（端点 ID）。首轮建立基线，之后每轮 diff 出新增设备。
    known_endpoints: Option<std::collections::HashSet<String>>,
    /// 新接入设备的自动接管任务：宽限期内按巡检节拍重试，超时放弃。
    pending_new_device: Option<PendingNewDevice>,
    /// 按设备友好名记忆用户手动选择（持久化在 device_memory 设置键）。
    device_memory: device_memory::DeviceMemory,
    /// 自动接管成功后把设备写回设置并广播；测试注入 None 跳过持久化。
    persist_output_device: Option<Arc<dyn Fn(Option<String>) -> Result<(), String> + Send + Sync>>,
    /// 设备切换期间丢流时正在播放：重连成功后自动续播；期间的用户操作会取消。
    resume_after_reconnect: bool,
    /// 系统端点事件信号；置位时立即巡检设备（毫秒级响应热插拔）。
    device_signal: device_notify::DeviceChangeSignal,
    /// 下次重连时必须避开的端点 ID（刚断开或已规避的死端点）。
    reconnect_exclude: Option<String>,
    /// 同一端点连续打开失败的追踪：(端点 ID, 首次失败时刻, 次数)。
    open_failure: Option<(String, Instant, u32)>,
    /// 宽限期后仍打不开的端点：临时规避，让输出落到其余可用设备上。
    shunned_endpoint: Option<(String, Instant)>,
    #[cfg(test)]
    output_opener: Option<OutputOpener>,
}
#[cfg(test)]
type OutputOpener = fn(
    Arc<Shared>,
    Option<&str>,
    bool,
    Sender<output::OutputError>,
    u32,
    Option<&str>,
) -> (Producer<f32>, DeviceSession, Option<String>);

#[cfg(not(test))]
type SessionOpener = fn(
    Arc<Shared>,
    Option<&str>,
    bool,
    Sender<output::OutputError>,
    u32,
    Option<&str>,
) -> (Producer<f32>, DeviceSession, Option<String>);
#[cfg(test)]
type SessionOpener = OutputOpener;

struct EngineServices {
    listening: Sender<listening::Message>,
    settings_lock: Arc<Mutex<()>>,
    desktop_rate: Arc<DesktopRateGate>,
}
fn engine_thread(
    app: AppHandle,
    db: Arc<Db>,
    cmd_rx: Receiver<EngineCommand>,
    shared: Arc<Shared>,
    state_ref: Arc<Mutex<PlayerState>>,
    preferred_device: Option<String>,
    services: EngineServices,
) {
    let EngineServices {
        listening,
        settings_lock,
        desktop_rate,
    } = services;
    // 1. 输出设备（失败则暂停，等待用户选择或重连）
    let _apartment = output::OutputApartment::enter();
    let (output_error_tx, output_error_rx) = channel();
    let initial = crate::state::Settings::load(&db);
    let mut exclusive = initial.wasapi_exclusive;
    // 用户意图只随显式设置变化：独占失败的共享回退不再清除它。
    let exclusive_preferred = initial.wasapi_exclusive;
    // 设备接入策略放 Shared 原子值：命令层在设置变更时实时更新，巡检即时生效。
    shared.device_switch_policy.store(
        shared::DeviceSwitchPolicy::parse(&initial.device_switch_policy).as_u8(),
        Ordering::Relaxed,
    );
    let device_memory = device_memory::DeviceMemory::load(&db);
    desktop_rate.set_interval_ms(desktop_interval_ms(&initial.desktop_lyrics));
    shared
        .replay_gain_enabled
        .store(initial.replay_gain, Ordering::Release);
    // 设备变更通知：系统端点事件即时唤醒巡检（安装失败则退回 2 秒轮询）。
    let (_device_notify, device_signal) = device_notify::install();
    let (mut producer, mut session, mut output_notice) = DeviceSession::open(
        shared.clone(),
        preferred_device.as_deref(),
        exclusive,
        output_error_tx.clone(),
        OUT_RATE,
        None,
    );
    // 独占启动失败的回退只影响运行态：意图（exclusive_preferred）与设置都不动，
    // 恢复播放/设备事件/退避探测会自动重试独占，不再把共享写回设置。
    let mut startup_exclusive_failure = None;
    if exclusive && session.name.is_none() {
        let failed_session = session.stats.snapshot();
        let bluetooth = session.bluetooth;
        let yielded = session.other_streams;
        let error = output_notice
            .clone()
            .unwrap_or_else(|| "独占设备不可用".into());
        let transport = if yielded {
            "other-streams"
        } else if bluetooth {
            "bluetooth"
        } else {
            "other"
        };
        drop(session);
        (producer, session, output_notice) = DeviceSession::open(
            shared.clone(),
            preferred_device.as_deref(),
            false,
            output_error_tx.clone(),
            OUT_RATE,
            None,
        );
        exclusive = false;
        if session.name.is_some() {
            output_notice = Some(if yielded {
                OTHER_STREAMS_FALLBACK.into()
            } else if bluetooth {
                BLUETOOTH_SHARED_FALLBACK.into()
            } else {
                format!("{error}；已恢复共享输出，保持暂停")
            });
            startup_exclusive_failure = Some((transport, error));
            session.stats.update(
                serde_json::json!({"startup_fallback":true,"startup_exclusive_error":startup_exclusive_failure.as_ref().map(|(_, e)| e),"exclusive_failure_reason":startup_exclusive_failure.as_ref().map(|(_, e)| e),"exclusive_fallback":{"transport":transport,"reason":startup_exclusive_failure.as_ref().map(|(_, e)| e),"notice":output_notice,"transient":yielded},"failed_startup_session":failed_session}),
            );
        } else {
            exclusive = true;
        }
    }
    let device_name = session.name.clone();
    let initial_rate = session.rate;
    // 自动接管新设备成功后，把设备写回设置并广播，保证 UI 与下次启动一致。
    let persist_output_device: Arc<dyn Fn(Option<String>) -> Result<(), String> + Send + Sync> = {
        let db = db.clone();
        let settings_lock = settings_lock.clone();
        let app = app.clone();
        Arc::new(move |device| {
            let _guard = settings_lock.lock().map_err(|e| e.to_string())?;
            let mut latest = crate::state::Settings::load(&db);
            if latest.output_device == device {
                return Ok(());
            }
            latest.output_device = device.clone();
            db.set_setting(
                "app_settings",
                &serde_json::to_string(&latest).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            let _ = app.emit(
                "settings-updated",
                serde_json::json!({"patch":{"output_device":device},"settings":latest}),
            );
            Ok(())
        })
    };

    let mut eng = Engine {        experience: Default::default(),
        listening: Some(listening),
        current_needs_count: false,
        incoming_counted: false,
        state_events: Some({
            let gate = desktop_rate.clone();
            state_delivery::Publisher::start(move |state| {
                // 全量状态必须全局广播：SMTC 与托盘在 Rust 侧以 App 目标监听，
                // 定向 emit_to(label) 与 App 目标互不匹配，它们会永远收不到事件。
                // 事件按“已注册监听器”投递，没有订阅 player-state 的隐藏窗不会收到 JSON。
                // 桌面歌词窗口单独节流，歌词进度由窗口内呈现时钟插值，不依赖推送密度。
                let _ = app.emit("player-state", &state);
                if gate.allows(&state) {
                    let _ = app.emit_to("desktop-lyrics", "desktop-lyrics-state", &state);
                }
            })
        }),
        state_revision: 0,
        db,
        shared: shared.clone(),
        state_ref,
        producer,
        device_name,
        current: None,
        pipeline: None,
        incoming: None,
        fade_total: 0,
        fade_done: 0,
        queue: Vec::new(),
        queue_index: 0,
        mode: "sequential".into(),
        volume: f32::from_bits(shared.volume.load(Ordering::Relaxed)) as f64,
        muted: false,
        speed: 1.0,
        eq: [0.0; 10],
        eq_enabled: true,
        crossfade_ms: 0,
        gapless: true,
        ab_loop: None,
        sleep_deadline: None,
        sleep_pause_at: None,
        duration_ms: 0,
        notice: output_notice,
        playing: false,
        frames_played: 0,
        consecutive_failures: 0,
        last_state_emit: Instant::now() - STATE_INTERVAL,
        state_dirty: true,
        output_session: Some(session),
        preferred_device,
        exclusive,
        exclusive_preferred,
        observed_playing: false,
        reacquire_pending: false,
        exclusive_pause_since: None,
        out_rate: initial_rate,
        source_rate: OUT_RATE,
        hotplug_fallback: None,
        output_error_tx,
        pending_output: None,
        exclusive_retry: startup_exclusive_failure
            .is_some()
            .then(|| ExclusiveRetry::armed()),
        exclusive_failure: startup_exclusive_failure
            .map(|(transport, reason)| ExclusiveFailure { transport, reason }),
        known_endpoints: None,
        pending_new_device: None,
        device_memory,
        persist_output_device: Some(persist_output_device),
        resume_after_reconnect: false,
        device_signal,
        reconnect_exclude: None,
        open_failure: None,
        shunned_endpoint: None,
        #[cfg(test)]
        output_opener: None,
    };

    eng.run(cmd_rx, output_error_rx);
    // 应用退出：显式恢复系统休眠策略（引擎线程终止也会自动失效，双保险）
    keep_awake::set_keep_awake(false);
}

impl Engine {
    /// 本次打开输出时希望协商的采样率：独占跟随源，共享交给 Windows 混音器。
    fn desired_session_rate(&self) -> u32 {
        if self.exclusive {
            normalize_source_rate(self.source_rate)
        } else {
            OUT_RATE
        }
    }

    /// 独占会话是否处于无重采样的 Bit-Perfect 状态：设备协商率必须同时等于
    /// 会话供数率和当前源采样率，否则管线或独占线程至少有一处在做重采样。
    fn bit_perfect_active(&self) -> bool {
        self.exclusive
            && self.out_rate == normalize_source_rate(self.source_rate)
            && self
                .output_session
                .as_ref()
                .is_some_and(|session| session.bit_perfect)
    }

    /// 曲目切换时按源采样率重建独占会话。共享模式或目标不受支持时保持默认
    /// 48 kHz，由既有重采样链继续工作。失败会尝试以旧采样率重开，避免把
    /// 输出留在不可用状态。
    fn reopen_session_for_rate(&mut self, desired: u32) {
        let desired = normalize_source_rate(desired);
        if !self.exclusive || desired == self.out_rate || self.device_name.is_none() {
            return;
        }
        // 设备不支持该采样率时会回退到其他可用采样率；同一请求已协商过一次就
        // 不再重开会话，避免每首同采样率曲目都中断一次输出。
        if self
            .output_session
            .as_ref()
            .is_some_and(|session| session.requested_rate == desired)
        {
            return;
        }
        let old_rate = self.out_rate;
        let position = self.build_state().position_ms;
        self.shared.playing.store(false, Ordering::Release);
        self.output_session.take();
        #[cfg(test)]
        let open = self.output_opener.unwrap_or(DeviceSession::open);
        #[cfg(not(test))]
        let open = DeviceSession::open;
        let (producer, session, notice) = open(
            self.shared.clone(),
            self.preferred_device.as_deref(),
            true,
            self.output_error_tx.clone(),
            desired,
            None,
        );
        self.producer = producer;
        self.device_name = session.name.clone();
        self.out_rate = session.rate;
        self.notice = notice;
        let opened = self.device_name.is_some();
        self.output_session = Some(session);
        if !opened {
            let (producer, session, notice) = open(
                self.shared.clone(),
                self.preferred_device.as_deref(),
                true,
                self.output_error_tx.clone(),
                old_rate,
                None,
            );
            self.producer = producer;
            self.device_name = session.name.clone();
            self.out_rate = session.rate;
            self.notice = notice;
            self.output_session = Some(session);
        }
        if self.output_session.as_ref().is_some_and(|s| s.other_streams || s.bluetooth)
            && self.device_name.is_none()
        {
            #[cfg(test)]
            let reopen = self.output_opener.unwrap_or(DeviceSession::open);
            #[cfg(not(test))]
            let reopen = DeviceSession::open;
            let _ = self.fallback_exclusive_to_shared(reopen);
        }
        // 旧管线仍按旧采样率构造，必须重建后再按原位置继续。
        self.rebuild_pipeline_for_rate(position);
        self.state_dirty = true;
    }

    /// 输出会话采样率变化后重建当前曲目的解码/重采样管线。
    fn rebuild_pipeline_for_rate(&mut self, position_ms: u64) {
        if self.pipeline.is_none() {
            return;
        }
        let Some(track) = self.current.clone() else {
            return;
        };
        if self
            .pipeline
            .as_ref()
            .is_some_and(|pipeline| pipeline.out_rate() == self.out_rate)
        {
            let _ = self.do_seek(position_ms);
            return;
        }
        match TrackPipeline::open_at(
            &PathBuf::from(&track.path),
            self.out_rate,
            self.speed,
            track.cue_start_ms,
        ) {
            Ok(pipeline) => {
                self.pipeline = Some(pipeline);
                let _ = self.do_seek(position_ms);
            }
            Err(error) => {
                self.pipeline = None;
                self.playing = false;
                self.notice = Some(format!("无法按 {} Hz 重建输出：{error}", self.out_rate));
            }
        }
    }

    /// 同端点打开失败的宽限期判定：连续 3 次且持续 5 秒以上才规避，
    /// 给蓝牙接入过渡期留出重试窗口。
    fn reconnect_failures_due(&self) -> bool {
        matches!(
            &self.open_failure,
            Some((_, since, count)) if *count >= 3 && since.elapsed() >= Duration::from_secs(5)
        )
    }

    /// 重连后记录打开结果：成功清空失败追踪与规避；失败按端点聚合。
    fn track_open_failure(&mut self) {
        if self.device_name.is_some() {
            self.open_failure = None;
            self.shunned_endpoint = None;
            return;
        }
        let current = self
            .output_session
            .as_ref()
            .and_then(|session| session.endpoint_id.clone());
        match current {
            Some(id) => match &mut self.open_failure {
                Some((endpoint, _, count)) if *endpoint == id => {
                    *count += 1;
                }
                _ => self.open_failure = Some((id, Instant::now(), 1)),
            },
            None => self.open_failure = None,
        }
    }

    fn reconnect_output(&mut self) {
        if self.experience.owners.iter().any(|s| s.starts_with("MV:")) {
            self.output_session.take();
            output_stats::suspend();
            return;
        }
        // 死端点规避：同一端点连续打开失败且超过宽限期后临时避开，让输出落到
        // 其余可用设备（蓝牙待机端点仍在枚举里、默认指针仍指向它时会无限重开）。
        let mut exclude = self.reconnect_exclude.take();
        if let Some((endpoint, _, _)) = &self.open_failure {
            if self.shunned_endpoint.is_none() && self.reconnect_failures_due() {
                self.shunned_endpoint = Some((endpoint.clone(), Instant::now()));
            }
        }
        if let Some((endpoint, armed_at)) = &self.shunned_endpoint {
            // 规避一段时间后放行一次重试；仍失败会在下一轮重新进入规避。
            if armed_at.elapsed() <= Duration::from_secs(30) {
                exclude = Some(endpoint.clone());
            } else {
                self.shunned_endpoint = None;
                self.open_failure = None;
            }
        }
        let position = self.build_state().position_ms;
        self.shared.playing.store(false, Ordering::Release);
        self.output_session.take();
        #[cfg(test)]
        let open = self.output_opener.unwrap_or(DeviceSession::open);
        #[cfg(not(test))]
        let open = DeviceSession::open;
        let (producer, session, notice) = open(
            self.shared.clone(),
            self.preferred_device.as_deref(),
            self.exclusive,
            self.output_error_tx.clone(),
            self.desired_session_rate(),
            exclude.as_deref(),
        );
        self.producer = producer;
        self.device_name = session.name.clone();
        self.out_rate = session.rate;
        self.output_session = Some(session);
        self.notice = notice;
        self.track_open_failure();
        // 蓝牙设备常拒绝独占模式；设备被其他应用的活跃会话占用时同样避让：
        // 失败时自动落地共享并持久化，而不是停在“输出不可用”。
        if self.device_name.is_none()
            && self.exclusive
            && self
                .output_session
                .as_ref()
                .is_some_and(|session| session.bluetooth || session.other_streams)
        {
            self.fallback_exclusive_to_shared(open);
        }
        if self.device_name.is_none() {
            self.output_lost(
                self.notice
                    .clone()
                    .unwrap_or_else(|| "输出设备不可用，已暂停；连接后请手动继续".into()),
            );
        } else {
            if self.experience.status == "output-unavailable" {
                self.experience.status = "paused".into();
                self.notice = Some(if self.resume_after_reconnect {
                    "输出设备已切换，继续播放".into()
                } else {
                    "输出已连接，可以继续播放".into()
                });
            }
            if self.resume_after_reconnect && self.pipeline.is_some() {
                self.playing = true;
            }
            // 只在成功时清除；失败重试期间保留，蓝牙接入过渡期常需多次重试，
            // 最终连上仍应自动续播。用户操作会另行清除（见 handle_command）。
            self.resume_after_reconnect = false;
        }
        if self.pipeline.is_some() {
            if self
                .pipeline
                .as_ref()
                .is_some_and(|pipeline| pipeline.out_rate() != self.out_rate)
            {
                self.rebuild_pipeline_for_rate(position);
            } else {
                let _ = self.do_seek(position);
            }
        }
        self.shared.playing.store(self.playing, Ordering::Release);
        self.state_dirty = true;
    }

    /// 独占失败或需要避让时自动落地共享模式并持久化设置。
    /// 返回 false 表示共享也不可用（恢复原会话：蓝牙路径停下等设备，
    /// 避让路径保留仍可用的独占）。
    fn fallback_exclusive_to_shared(&mut self, open: SessionOpener) -> bool {
        let Some(previous) = self.output_session.take() else {
            return false;
        };
        let failed_session = previous.stats.snapshot();
        let cause = if previous.other_streams
            || failed_session["other_active_sessions"].is_array()
        {
            "other-streams"
        } else {
            "bluetooth"
        };
        let notice_text = if cause == "other-streams" {
            OTHER_STREAMS_FALLBACK
        } else {
            BLUETOOTH_SHARED_FALLBACK
        };
        let reason = self
            .notice
            .clone()
            .or_else(|| failed_session["error"].as_str().map(str::to_string))
            .unwrap_or_else(|| "独占设备不可用".into());
        let (producer, session, notice) = open(
            self.shared.clone(),
            self.preferred_device.as_deref(),
            false,
            self.output_error_tx.clone(),
            OUT_RATE,
            None,
        );
        self.producer = producer;
        self.notice = notice;
        self.device_name = session.name.clone();
        self.out_rate = session.rate;
        self.output_session = Some(session);
        if self.device_name.is_none() {
            // 共享也不可用：恢复原会话（避让路径下它仍可正常独占）。
            self.device_name = previous.name.clone();
            self.out_rate = previous.rate;
            self.output_session = Some(previous);
            if let Some(session) = &self.output_session {
                session.stats.update(serde_json::json!({
                    "exclusive_fallback":{"transport":cause,"reason":reason,"shared_fallback_failed":true,"failed_session":failed_session},
                    "exclusive_failure_reason":reason,
                }));
            }
            self.notice = Some(if cause == "other-streams" {
                format!("{reason}；共享模式也不可用，已保留原独占输出")
            } else {
                format!("{reason}；蓝牙独占与共享模式均不可用，已暂停并保留位置")
            });
            self.state_dirty = true;
            return false;
        }
        self.exclusive = false;
        self.notice = Some(notice_text.into());
        self.state_dirty = true;
        if let Some(session) = &self.output_session {
            session.stats.update(serde_json::json!({
                "exclusive_fallback":{"transport":cause,"reason":reason,"notice":notice_text,"failed_session":failed_session,"transient":cause=="other-streams"},
                "exclusive_failure_reason":reason,
            }));
        }
        // 独占失败只降级运行态，不动用户意图（exclusive_preferred）也不写设置：
        // 记录失败原因并武装自动恢复（退避探测 + 设备事件重试），条件满足后
        // 自动切回独占，用户不再需要手动来回切换。连续失败由退避节流，
        // 超限后等设备事件/切歌重新武装，不会与其他应用拉锯。
        self.exclusive_failure = Some(ExclusiveFailure {
            transport: cause,
            reason,
        });
        // 只在恢复计划不存在时武装：恢复尝试周期内的失败要保留已累积的退避计数，
        // 否则每次回退都从 0 重新计数，永远达不到解除武装的上限。
        if self.exclusive_retry.is_none() {
            self.exclusive_retry = Some(ExclusiveRetry::armed());
        }
        if let Some(session) = &self.output_session {
            let reason = self
                .exclusive_failure
                .as_ref()
                .map(|failure| failure.reason.clone())
                .unwrap_or_default();
            session.stats.update(serde_json::json!(
                {"exclusive_recovery":{"armed":true,"attempts":0,"transport":cause},
                 "exclusive_recovery_state":{"transport":cause,"reason":reason,"attempts":0,"armed":true}}
            ));
        }
        true
    }

    /// 共享→独占恢复的一次尝试：播放开始边沿与周期退避共用。
    /// 返回 None 表示前提不满足（非恢复期/MV 投送中）；Some(true) 已恢复独占；
    /// Some(false) 保持共享（探测到其他应用在播，或本次打开仍落地共享）。
    fn attempt_exclusive_recovery(&mut self, probe: &dyn Fn(&str) -> Vec<u32>) -> Option<bool> {
        if !self.exclusive_preferred
            || self.exclusive
            || self.device_name.is_none()
            || !self.experience.owners.is_empty()
        {
            return None;
        }
        let Some(endpoint) = self
            .output_session
            .as_ref()
            .and_then(|session| session.endpoint_id.clone())
        else {
            return None;
        };
        if !probe(&endpoint).is_empty() {
            self.notice = Some(OTHER_STREAMS_FALLBACK.into());
            self.state_dirty = true;
            // 保持恢复计划：其他应用停止后按退避节拍自动切回，无需手动干预。
            if self.exclusive_retry.is_none() {
                self.exclusive_retry = Some(ExclusiveRetry::armed());
            }
            return Some(false);
        }
        match self.auto_switch_mode(true) {
            Ok(landed) if landed.exclusive => {
                self.exclusive_failure = None;
                self.exclusive_retry = None;
                if let Some(session) = &self.output_session {
                    session.stats.update(serde_json::json!({"exclusive_recovery":{"armed":false,"restored":true}}));
                }
                self.notice = Some("已自动恢复独占输出".into());
                self.state_dirty = true;
                Some(true)
            }
            Ok(_) => {
                // 打开成功但仍落地共享（打开瞬间其他会话又出现）：继续退避。
                self.note_recovery_failure();
                Some(false)
            }
            Err(error) => {
                self.notice = Some(format!("暂无法恢复独占输出，已用共享模式继续播放：{error}"));
                self.state_dirty = true;
                self.note_recovery_failure();
                Some(false)
            }
        }
    }

    /// 记一次恢复失败并推进退避；超过上限解除武装，等设备事件/切歌重新激活。
    fn note_recovery_failure(&mut self) {
        match self.exclusive_retry.as_mut() {
            Some(retry) => {
                if !retry.record_failure() {
                    self.exclusive_retry = None;
                    if let Some(session) = &self.output_session {
                        session.stats.update(
                            serde_json::json!({"exclusive_recovery":{"armed":false,"exhausted":true}}),
                        );
                    }
                }
            }
            None => self.exclusive_retry = Some(ExclusiveRetry::armed()),
        }
        if let Some(failure) = &self.exclusive_failure {
            let transport = failure.transport;
            let reason = failure.reason.clone();
            if let Some(session) = &self.output_session {
                session.stats.update(serde_json::json!({
                    "exclusive_recovery_state":{"transport":transport,"reason":reason,"attempts":self.exclusive_retry.as_ref().map(|r| r.attempts).unwrap_or(ExclusiveRetry::MAX_ATTEMPTS),"armed":self.exclusive_retry.is_some()},
                }));
            }
        }
    }

    /// 设备事件重新武装恢复计划：端点重连/插拔后立即给一次机会，
    /// 退避超限解除武装的计划也由此重新激活。
    fn rearm_exclusive_recovery_on_device_event(&mut self) {
        match self.exclusive_retry.as_mut() {
            Some(retry) => {
                retry.attempts = 0;
                retry.next_at = Instant::now() + ExclusiveRetry::BASE_DELAY;
            }
            None => {
                if self.exclusive_preferred && !self.exclusive && self.exclusive_failure.is_some()
                {
                    self.exclusive_retry = Some(ExclusiveRetry::armed());
                }
            }
        }
    }

    /// 用户显式切换输出设备成功：记入设备记忆（chosen），供智能策略下次自动接管。
    fn record_device_choice(&mut self, device: &Option<String>, previous: &Option<String>) {
        let Some(name) = device else {
            return;
        };
        if device == previous || name.is_empty() {
            return;
        }
        self.device_memory.mark_chosen(name, device_memory::now_ms());
        self.device_memory.save(&self.db);
    }

    /// 巡检渲染端点集合，识别新接入的设备并按策略武装自动接管。
    /// 首轮只建立基线；"manual" 策略不接管；smart 只接管记忆中被用户选过的设备。
    fn handle_endpoint_changes(&mut self) {
        let endpoints = output::list_endpoints();
        let ids: std::collections::HashSet<String> = endpoints
            .iter()
            .filter_map(|(id, _)| id.clone())
            .collect();
        let Some(baseline) = self.known_endpoints.replace(ids) else {
            return;
        };
        let policy =
            shared::DeviceSwitchPolicy::from_u8(self.shared.device_switch_policy.load(Ordering::Relaxed));
        if self.pending_new_device.is_some() {
            return;
        }
        let current_device = self.device_name.clone();
        let excluded = |id: &str| self.currently_excluded(id);
        let added = added_endpoint_names(
            &baseline,
            &endpoints,
            current_device.as_deref(),
            &excluded,
        );
        let taken = takeover_candidates(&added, policy, &self.device_memory);
        if let Some(name) = taken.into_iter().next() {
            self.pending_new_device = Some(PendingNewDevice {
                name,
                deadline: Instant::now() + NEW_DEVICE_GRACE,
            });
        } else if let Some(name) = added.first() {
            // 陌生设备不自动切，但要让用户知道有新设备可切。
            self.notice = Some(format!("新输出设备已连接：{name}（可在设置中切换）"));
            self.state_dirty = true;
        }
    }

    /// 端点是否处于规避期（死端点闪断重连时不当作“新设备”）。
    fn currently_excluded(&self, endpoint_id: &str) -> bool {
        self.reconnect_exclude.as_deref() == Some(endpoint_id)
            || self
                .shunned_endpoint
                .as_ref()
                .is_some_and(|(id, _)| id == endpoint_id)
    }

    /// 执行/重试新设备接管：沿用当前独占意图切换，宽限期内失败重试，超时放弃。
    /// 自动动作不退出热插拔兜底；成功后把设备写回设置，保证下次启动一致。
    fn attempt_new_device_takeover(&mut self) {
        let Some(pending) = self.pending_new_device.as_ref() else {
            return;
        };
        let name = pending.name.clone();
        let deadline = pending.deadline;
        if self.experience.owners.iter().any(|s| s.starts_with("MV:")) {
            return;
        }
        let expired = Instant::now() > deadline;
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let result = self.auto_switch_device(
            Some(name.clone()),
            self.exclusive_preferred,
            &cancelled,
        );
        match result {
            Ok(_) => {
                self.pending_new_device = None;
                self.device_memory.mark_used(&name, device_memory::now_ms());
                self.device_memory.save(&self.db);
                self.notice = Some(format!("已自动切换到新输出设备：{name}"));
                self.state_dirty = true;
                self.persist_output_device(&name);
            }
            Err(_) if !expired => {
                // 端点刚上电常打不开（蓝牙服务初始化）：留在当前输出，
                // 下一拍巡检重试，直到宽限期结束。
            }
            Err(_) => {
                self.pending_new_device = None;
                self.notice = Some(format!("新输出设备 {name} 暂不可用，已保持当前输出"));
                self.state_dirty = true;
            }
        }
    }

    /// 自动设备切换（新设备接管/恢复重取共用）：沿用当前设备或指定设备，
    /// 失败回滚；与用户显式切换不同，不退出热插拔兜底模式。
    fn auto_switch_device(
        &mut self,
        device: Option<String>,
        exclusive: bool,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<OutputConfig, String> {
        let fallback = self.hotplug_fallback.clone();
        let result = self.change_output(device, exclusive, cancelled, true);
        if self.hotplug_fallback.is_none() {
            self.hotplug_fallback = fallback;
        }
        result
    }

    /// 自动接管成功后把实际设备写回设置并广播（与手动切换语义一致）。
    /// 测试注入 None 时跳过持久化。
    fn persist_output_device(&self, device: &str) {
        if let Some(persist) = &self.persist_output_device {
            let _ = persist(Some(device.to_string()));
        }
    }

    /// 周期巡检：独占连接且未播放时，设备上出现其他进程的活跃会话就主动让出共享。
    /// 正在播放时不探测——独占持有期间其他应用的共享激活本来就会失败，无从检测。
    fn yield_exclusive_for_other_streams(
        &mut self,
        open: SessionOpener,
        probe: &dyn Fn(&str) -> Vec<u32>,
    ) -> bool {
        if !self.exclusive || self.device_name.is_none() || self.playing {
            return false;
        }
        let Some(endpoint) = self
            .output_session
            .as_ref()
            .and_then(|session| session.endpoint_id.clone())
        else {
            return false;
        };
        let blocked = probe(&endpoint);
        if blocked.is_empty() {
            return false;
        }
        let position = self.build_state().position_ms;
        if let Some(session) = &self.output_session {
            session
                .stats
                .update(serde_json::json!({"other_active_sessions":blocked,"exclusive_yielded":true}));
        }
        self.notice = Some(format!(
            "检测到其他应用（PID {blocked:?}）正在播放，独占模式会使其静音"
        ));
        if !self.fallback_exclusive_to_shared(open) {
            return false;
        }
        if self.pipeline.is_some() {
            let _ = self.do_seek(position);
        }
        true
    }

    /// 自动会话切换（暂停让出 / 恢复重取独占）：沿用当前设备，失败回滚；
    /// 与用户显式切换不同，不退出热插拔兜底模式。
    fn auto_switch_mode(&mut self, exclusive: bool) -> Result<OutputConfig, String> {
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        self.auto_switch_device(self.preferred_device.clone(), exclusive, &cancelled)
    }

    /// 暂停稳定后让出独占设备：自动动作，把设备还给其他应用（酷狗等首次取设备
    /// 即可成功，不必等它们重试）。偏好保留在 exclusive_preferred，不写回设置；
    /// 共享打开失败时回滚回独占会话，绝不把输出置于不可用态。返回是否已让出。
    fn release_exclusive_while_paused(&mut self) -> bool {
        if !self.exclusive || self.device_name.is_none() {
            return false;
        }
        match self.auto_switch_mode(false) {
            Ok(_) => {
                self.state_dirty = true;
                true
            }
            Err(error) => {
                self.notice = Some(format!("暂停期间让出独占失败，已保持独占输出：{error}"));
                self.state_dirty = true;
                false
            }
        }
    }

    /// 恢复播放边沿的独占重取：交给统一的恢复尝试（探测空闲才切换，失败按
    /// 退避节拍自动重试，不再依赖下一次暂停-播放循环）。
    fn try_reacquire_exclusive(&mut self, probe: &dyn Fn(&str) -> Vec<u32>) {
        self.attempt_exclusive_recovery(probe);
    }

    /// 用户选定的设备被拔掉时记住原配置（含独占），切回系统默认设备继续播放。
    /// 不写设置——用户偏好原样保留，设备插回后自动恢复。
    fn arm_hotplug_fallback_if_needed(&mut self, preferred_missing: bool) {
        if !preferred_missing || self.hotplug_fallback.is_some() || self.preferred_device.is_none()
        {
            return;
        }
        self.hotplug_fallback = Some(OutputConfig {
            device: self.preferred_device.clone(),
            exclusive: self.exclusive,
        });
        self.preferred_device = None;
        self.exclusive = false;
    }

    /// 热插拔恢复：用户原设备重新可用时切回原设备与独占设置并续播。
    /// `device_available` 由调用方注入（生产路径为按名解析设备）。
    fn try_hotplug_restore(&mut self, device_available: &dyn Fn(&str) -> bool) -> bool {
        let Some(original) = self.hotplug_fallback.clone() else {
            return false;
        };
        let Some(name) = original.device.as_deref() else {
            return false;
        };
        if !device_available(name) {
            return false;
        }
        let was_playing = self.playing;
        self.preferred_device = original.device.clone();
        self.exclusive = original.exclusive;
        self.hotplug_fallback = None;
        self.resume_after_reconnect |= was_playing;
        self.notice = Some(format!("检测到原输出设备 {name} 重新连接，正在恢复原设置"));
        self.reconnect_output();
        if self.device_name.is_some() {
            self.notice = Some(format!("已恢复原输出设备：{name}"));
        }
        self.device_name.is_some()
    }

    #[cfg(test)]
    fn apply_output_config(
        &mut self,
        device: Option<String>,
        exclusive: bool,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String> {
        self.change_output(device, exclusive, cancelled, true)
            .map(|_| ())
    }
    fn change_output(
        &mut self,
        device: Option<String>,
        exclusive: bool,
        cancelled: &std::sync::atomic::AtomicBool,
        rollback_on_failure: bool,
    ) -> Result<OutputConfig, String> {
        if cancelled.load(Ordering::Acquire) {
            return Err("输出切换已取消".into());
        }
        // 用户显式切换输出即退出热插拔兜底模式，以新配置为准
        self.hotplug_fallback = None;
        if self.experience.owners.iter().any(|s| s.starts_with("MV:")) {
            return Err("请结束 MV 播放后再切换音频输出".into());
        }
        let old_device = self.preferred_device.clone();
        let old_exclusive = self.exclusive;
        let was_playing = self.playing;
        let position = self.build_state().position_ms;
        self.preferred_device = device;
        self.exclusive = exclusive;
        self.reconnect_output();
        if self.device_name.is_some() && !cancelled.load(Ordering::Acquire) {
            // 蓝牙独占回退共享后 exclusive 已被改回 false，返回实际生效的配置。
            return Ok(OutputConfig {
                device: self.preferred_device.clone(),
                exclusive: self.exclusive,
            });
        }
        let error = if cancelled.load(Ordering::Acquire) {
            "输出切换已取消".into()
        } else {
            self.notice
                .clone()
                .unwrap_or_else(|| "所选输出不可用".into())
        };
        if !rollback_on_failure {
            self.output_lost(error.clone());
            return Err(error);
        }
        let failed_session = self
            .output_session
            .as_ref()
            .map(|session| session.stats.snapshot());
        self.preferred_device = old_device;
        self.exclusive = old_exclusive;
        self.reconnect_output();
        let restored = self.device_name.is_some();
        if let Some(session) = &self.output_session {
            session.stats.update(serde_json::json!({"last_failed_switch":failed_session,"last_switch_error":error,"switch_rollback_succeeded":restored}));
        }
        if restored {
            if self.pipeline.is_some() {
                let _ = self.do_seek(position);
            }
            self.playing = was_playing && self.pipeline.is_some();
            self.shared.playing.store(self.playing, Ordering::Release);
        }
        let message = format!(
            "{error}；{}",
            if restored {
                "已恢复原输出设置"
            } else {
                "原输出也不可用，已暂停并保留位置"
            }
        );
        self.notice = Some(message.clone());
        self.state_dirty = true;
        Err(message)
    }

    fn cancel_expired_output(&mut self) {
        if self
            .pending_output
            .as_ref()
            .is_some_and(|(cancelled, _)| cancelled.load(Ordering::Acquire))
        {
            let (_, config) = self.pending_output.take().unwrap();
            let exclusive = config.exclusive;
            let result = self.change_output(
                config.device,
                exclusive,
                &std::sync::atomic::AtomicBool::new(false),
                false,
            );
            if result.is_ok() {
                self.exclusive_preferred = exclusive;
            }
            self.notice = Some(match result {
                Ok(_) => "切换输出超时，已恢复原配置".into(),
                Err(error) => format!("切换输出超时，原配置不可用：{error}"),
            });
            self.state_dirty = true;
        }
    }

    fn run(
        &mut self,
        cmd_rx: Receiver<EngineCommand>,
        output_errors: Receiver<output::OutputError>,
    ) {
        let mut next_device_check = Instant::now() + Duration::from_secs(2);
        loop {
            self.cancel_expired_output();
            // 系统端点事件（插拔/默认切换）即时唤醒巡检，无需等满轮询间隔。
            if self.device_signal.take() {
                next_device_check = Instant::now();
                // 设备事件重新武装独占恢复：蓝牙重连/DAC 重插后立即给一次机会。
                self.rearm_exclusive_recovery_on_device_event();
            }
            while let Ok(error) = output_errors.try_recv() {
                if !self
                    .output_session
                    .as_ref()
                    .is_some_and(|s| s.stats.id == error.session_id)
                {
                    continue;
                }
                let was_playing = self.playing;
                self.output_lost(error.message);
                self.resume_after_reconnect |= was_playing;
                self.device_name = None;
                self.shared.playing.store(false, Ordering::Relaxed);
                self.state_dirty = true;
                next_device_check = Instant::now();
            }
            if Instant::now() >= next_device_check
                && !self.experience.owners.iter().any(|s| s.starts_with("MV:"))
            {
                #[cfg(test)]
                let open = self.output_opener.unwrap_or(DeviceSession::open);
                #[cfg(not(test))]
                let open = DeviceSession::open;
                // 独占避让巡检：暂停挂着独占时若有应用开始出声，主动让出共享
                // （只是挂着静音会话的应用不再触发让出）。
                if self.exclusive && self.device_name.is_some() && !self.playing {
                    self.yield_exclusive_for_other_streams(
                        open,
                        &|endpoint| output::other_active_sessions(endpoint).0,
                    );
                }
                // 热插拔恢复：用户原设备重新可用时切回原设备与独占设置。
                // 规避期内的端点不算“可用”——端点仍在枚举里但流打不开时，
                // 反复恢复只会造成周期性输出中断。
                let shunned = self
                    .shunned_endpoint
                    .as_ref()
                    .map(|(endpoint, _)| endpoint.clone());
                self.try_hotplug_restore(&|name| {
                    resolve_device(Some(name)).is_some_and(|(device, _)| {
                        shunned.as_deref() != output::device_id(&device).as_deref()
                    })
                });
                // 端点 diff：识别新接入的设备，按策略（smart 记忆/always）武装接管。
                self.handle_endpoint_changes();
                let resolved = resolve_device(self.preferred_device.as_deref());
                let preferred_missing = self.preferred_device.is_some() && resolved.is_none();
                let endpoint_id = resolved
                    .as_ref()
                    .and_then(|(device, _)| output::device_id(device));
                let available = resolved.map(|(_, name)| name);
                // device_name 为 None 表示当前没有可用输出（同端点流死/打开失败），
                // 也必须重试，否则死会话永远不会被替换。
                if self.device_name.is_none()
                    || (self.device_name.is_some() && available != self.device_name)
                    || self
                        .output_session
                        .as_ref()
                        .is_some_and(|s| s.endpoint_id != endpoint_id)
                {
                    let old_exists = self
                        .output_session
                        .as_ref()
                        .and_then(|session| session.endpoint_id.as_deref())
                        .map(output::endpoint_present)
                        .unwrap_or_else(|| {
                            self.device_name
                                .as_ref()
                                .is_none_or(|name| output::list_devices().contains(name))
                        });
                    if !old_exists {
                        // 用户选定的设备被拔掉：记住原配置并切回系统默认设备兜底
                        self.arm_hotplug_fallback_if_needed(preferred_missing);
                        let was_playing = self.playing;
                        self.output_lost("输出设备已断开，已暂停并保留位置".into());
                        self.resume_after_reconnect |= was_playing;
                        // 刚断开的端点在本次重连中必须避开（默认指针可能仍指向它）。
                        self.reconnect_exclude = self
                            .output_session
                            .as_ref()
                            .and_then(|session| session.endpoint_id.clone());
                    }
                    self.reconnect_output();
                    // 兜底落地后的提示（覆盖 reconnect 的通用文案）
                    if !old_exists && self.hotplug_fallback.is_some() && self.device_name.is_some()
                    {
                        self.notice = Some(format!(
                            "输出设备已断开，已切换到系统默认输出（{}）；重新连接后将自动恢复原设置",
                            self.device_name.clone().unwrap_or_default()
                        ));
                        self.state_dirty = true;
                    }
                }
                // 新设备接管：宽限期内每拍重试（蓝牙端点刚上电常打不开），超时放弃。
                self.attempt_new_device_takeover();
                // 独占自动恢复：共享中且意图为独占时按退避节拍探测切回。仅播放中
                // 尝试——暂停中切回独占会被暂停让出逻辑立即释放，切了也白切。
                if self.playing {
                    let retry_due = self
                        .exclusive_retry
                        .as_ref()
                        .is_some_and(|retry| Instant::now() >= retry.next_at);
                    if retry_due {
                        self.attempt_exclusive_recovery(&|endpoint| {
                            output::other_active_sessions(endpoint).0
                        });
                    }
                }
                next_device_check = Instant::now() + Duration::from_secs(2);
            }
            while let Ok(cmd) = cmd_rx.try_recv() {
                if let EngineCommand::Shutdown(done) = cmd {
                    self.save_session();
                    self.shared.playing.store(false, Ordering::Relaxed);
                    if let Some(writer) = self.listening.take() {
                        let (sender, receiver) = channel();
                        if writer.send(listening::Message::Flush(sender)).is_ok() {
                            let _ = receiver.recv_timeout(Duration::from_secs(14));
                        }
                    }
                    let _ = done.send(());
                    return;
                }
                self.handle_command(cmd);
            }
            // 独占暂停让出：暂停稳定（淡出完成 + 宽限期）后自动落地共享，把设备
            // 还给其他应用；偏好保留，恢复播放时在下方自动重试独占。
            if self.exclusive
                && !self.playing
                && self.experience.owners.is_empty()
                && !self.shared.pause_fade.load(Ordering::Acquire)
            {
                let since = *self.exclusive_pause_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= PAUSE_YIELD_GRACE {
                    if !self.release_exclusive_while_paused() {
                        // 让出失败（共享暂不可用）：退避后重试，避免每次循环都重开会话
                        self.exclusive_pause_since = Some(Instant::now());
                    }
                }
            } else {
                self.exclusive_pause_since = None;
            }
            // 播放开始边沿安排一次独占重取：探测到其他应用在播就保持共享并进入
            // 退避恢复计划，其他应用停止后自动切回，无需手动干预。
            if self.playing && !self.observed_playing {
                self.reacquire_pending = true;
            }
            self.observed_playing = self.playing;
            if self.reacquire_pending {
                self.reacquire_pending = false;
                self.try_reacquire_exclusive(&|endpoint| {
                    output::other_active_sessions(endpoint).0
                });
            }
            // AB 循环 seek
            let ab_seek = self.shared.ab_seek.swap(0, Ordering::Relaxed);
            if ab_seek > 0 {
                let _ = self.do_seek(ab_seek - 1);
            }
            // 填充环形缓冲
            if self.playing
                && self.pipeline.is_some()
                && !self.shared.flush.load(Ordering::Acquire)
                && !self.shared.flushing.load(Ordering::Acquire)
            {
                self.fill_ring();
                self.check_track_end();
            }
            // 睡眠定时
            self.check_sleep_timer();
            if self.experience.saved_at.elapsed() >= Duration::from_secs(2) {
                self.save_session();
            }
            // 状态广播
            if self.state_dirty || self.last_state_emit.elapsed() >= STATE_INTERVAL {
                self.emit_state();
                self.last_state_emit = Instant::now();
                self.state_dirty = false;
            }
            // 播放中保持 3ms 细粒度填充；空闲（暂停/无曲目）时降频，
            // 设备事件与命令的响应上限从 3ms 放宽到 15ms（不可感知），
            // 显著减少空闲唤醒功耗。
            let idle = !self.playing && self.pipeline.is_none();
            std::thread::sleep(Duration::from_millis(if idle { 15 } else { 3 }));
        }
    }

    // ---------- 命令 ----------

    fn handle_command(&mut self, cmd: EngineCommand) {
        // 用户/系统的任何播放指令都优先于断流自动续播，避免打断手动暂停。
        if !matches!(
            cmd,
            EngineCommand::ConfigureOutput { .. }
                | EngineCommand::SwitchOutputMode { .. }
                | EngineCommand::ConfirmOutput(_)
        ) {
            self.resume_after_reconnect = false;
        }
        self.experience.book.sync(&self.queue);
        match cmd {
            EngineCommand::RestoreSession => self.restore_session(),
            EngineCommand::System(command) => {
                if self.experience.owners.is_empty() {
                    self.handle_command(*command);
                } else {
                    self.notice = Some("MV、投送或试听期间，系统播放控制暂不可用".into());
                    self.state_dirty = true;
                }
            }
            EngineCommand::Experience {
                action,
                keys,
                before,
                number,
                reply,
            } => {
                let result = self
                    .experience_action(&action, keys, before, number)
                    .map(|()| self.build_state());
                self.emit_state();
                let _ = reply.send(result);
            }
            EngineCommand::UpdateCover { id, path } => {
                if let Some((track, _)) = self.incoming.as_mut().filter(|(track, _)| track.id == id)
                {
                    track.cover_path = path.clone();
                }
                if let Some(track) = self.current.as_mut().filter(|track| track.id == id) {
                    track.cover_path = path;
                    self.state_dirty = true;
                }
            }
            EngineCommand::StatisticsNotice(message) => {
                self.notice = Some(message);
                self.state_dirty = true;
            }
            EngineCommand::ExternalPlay(id) => self.record_play(&id),
            EngineCommand::ConfigureOutput {
                device,
                exclusive,
                rollback_on_failure,
                cancelled,
                reply,
            } => {
                self.cancel_expired_output();
                let old = OutputConfig {
                    device: self.preferred_device.clone(),
                    exclusive: self.exclusive,
                };
                let result = self
                    .change_output(device.clone(), exclusive, &cancelled, rollback_on_failure)
                    .map(|landed| {
                        // 意图跟随用户请求而不是落地值：独占失败避让到共享只降级
                        // 运行态，自动恢复仍按用户意图推进，不再被 landed 覆盖。
                        self.exclusive_preferred = exclusive;
                        if landed.exclusive {
                            // 用户显式拿到独占：陈旧的恢复计划与失败记录一并清除。
                            self.exclusive_failure = None;
                            self.exclusive_retry = None;
                        }
                        self.record_device_choice(&device, &old.device);
                        OutputSwitch {
                            rollback: old.clone(),
                            landed,
                        }
                    });
                if result.is_ok() {
                    self.pending_output = Some((cancelled, old));
                }
                self.emit_state();
                let _ = reply.send(result);
            }
            EngineCommand::SwitchOutputMode {
                exclusive,
                rollback_on_failure,
                cancelled,
                reply,
            } => {
                self.cancel_expired_output();
                let old = OutputConfig {
                    device: self.preferred_device.clone(),
                    exclusive: self.exclusive,
                };
                let result = self
                    .change_output(
                        self.preferred_device.clone(),
                        exclusive,
                        &cancelled,
                        rollback_on_failure,
                    )
                    .map(|landed| {
                        // 同 ConfigureOutput：意图跟随请求值，失败避让不清除恢复路径。
                        self.exclusive_preferred = exclusive;
                        if landed.exclusive {
                            self.exclusive_failure = None;
                            self.exclusive_retry = None;
                        }
                        OutputSwitch {
                            rollback: old.clone(),
                            landed,
                        }
                    });
                if result.is_ok() {
                    self.pending_output = Some((cancelled, old));
                }
                self.emit_state();
                let _ = reply.send(result);
            }
            EngineCommand::ConfirmOutput(token) => {
                if self
                    .pending_output
                    .as_ref()
                    .is_some_and(|(pending, _)| Arc::ptr_eq(pending, &token))
                {
                    self.pending_output = None;
                }
            }
            EngineCommand::Play {
                track,
                queue,
                index,
                start_ms,
            } => {
                self.queue = queue;
                self.experience.session_ready = true;
                self.clear_ab();
                self.experience.stop = "off".into();
                self.experience.book.reset(&self.queue);
                self.queue_index = index.min(self.queue.len().saturating_sub(1));
                if self.mode == "shuffle" {
                    self.experience
                        .book
                        .shuffle(&mut self.queue, self.queue_index + 1);
                }
                self.load_track(*track, start_ms);
                self.playing = self.pipeline.is_some()
                    && self.device_name.is_some()
                    && self.experience.owners.is_empty();
                self.shared.playing.store(self.playing, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::Pause => {
                self.playing = false;
                self.shared.playing.store(false, Ordering::Relaxed);
                // 挂起淡出：回调先把残余数据拉到静音再停止供数，防止暂停爆音；
                // 无残余时回调会立即清除标记。
                self.shared.pause_fade.store(true, Ordering::Release);
                self.state_dirty = true;
            }
            EngineCommand::Resume => {
                // 取消未完成的暂停淡出：快速暂停恢复时增益从中途平滑回升
                self.shared.pause_fade.store(false, Ordering::Release);
                if !self.experience.owners.is_empty() {
                    self.notice = Some("请先结束 MV、投送或试听，再恢复本地音频".into());
                    self.state_dirty = true;
                    return;
                }
                if self.device_name.is_none() {
                    self.output_lost("输出设备不可用，请先连接或重新选择设备".into());
                    return;
                }
                let position = self.build_state().position_ms;
                if self.current.is_none() {
                    if let Some(track) = self
                        .queue
                        .get(self.queue_index)
                        .and_then(|id| self.db.track(id).ok().flatten())
                    {
                        self.load_track(track, 0);
                    }
                }
                if self.pipeline.is_none() {
                    if let Some(t) = self.current.clone() {
                        self.load_track(
                            t,
                            if position >= self.duration_ms {
                                0
                            } else {
                                position
                            },
                        );
                    }
                }
                self.playing = self.pipeline.is_some();
                self.shared.playing.store(self.playing, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::Toggle => {
                if self.playing {
                    self.handle_command(EngineCommand::Pause);
                } else {
                    self.handle_command(EngineCommand::Resume);
                }
            }
            EngineCommand::Next => self.manual_next(),
            EngineCommand::Prev => self.manual_prev(),
            EngineCommand::Enqueue { ids, next } => {
                self.experience
                    .book
                    .append(&mut self.queue, self.queue_index, ids, next);
                self.experience.session_ready = true;
                self.invalidate_incoming();
                self.state_dirty = true;
            }
            EngineCommand::QueueJump(index) => {
                self.navigate(index, true, true);
            }
            EngineCommand::QueueRemove(index) => {
                if index < self.queue.len()
                    && !(self.current.is_some() && index == self.queue_index)
                {
                    let keys = vec![self.experience.book.keys[index].clone()];
                    let _ = self.experience_action("remove", keys, None, None);
                    self.state_dirty = true;
                }
            }
            EngineCommand::QueueClearUpcoming => {
                let _ = self.experience_action("clear", vec![], None, None);
            }
            EngineCommand::Seek(ms) => {
                if self.ab_loop.is_some_and(|(a, b)| ms < a || ms > b) {
                    self.clear_ab();
                    self.notice = Some("已退出 AB 循环".into());
                }
                if self.pipeline.is_none() {
                    self.request_reset(self.ms_to_frames(ms.min(self.duration_ms)));
                } else {
                    let _ = self.do_seek(ms);
                }
                self.state_dirty = true;
            }
            EngineCommand::Stop => {
                self.clear_ab();
                self.experience.status = "idle".into();
                self.playing = false;
                self.shared.playing.store(false, Ordering::Relaxed);
                self.pipeline = None;
                self.incoming = None;
                self.current = None;
                self.frames_played = 0;
                self.duration_ms = 0;
                self.request_reset(0);
                self.state_dirty = true;
            }
            EngineCommand::SetVolume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                if self.volume > 0.0 {
                    self.experience.last_volume = self.volume;
                    self.muted = false;
                    self.shared.muted.store(false, Ordering::Relaxed);
                }
                self.shared
                    .volume
                    .store((self.volume as f32).to_bits(), Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::SetMuted(m) => {
                if !m && self.volume == 0.0 {
                    self.volume = self.experience.last_volume.max(0.01);
                    self.shared
                        .volume
                        .store((self.volume as f32).to_bits(), Ordering::Relaxed);
                }
                self.muted = m;
                self.shared.muted.store(m, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::SetMode(m) => {
                if m == "shuffle" && self.mode != m {
                    self.experience
                        .book
                        .shuffle(&mut self.queue, self.queue_index + 1);
                    self.invalidate_incoming();
                }
                self.mode = m;
                self.state_dirty = true;
            }
            EngineCommand::SetSpeed(s) => {
                let position = self.build_state().position_ms;
                self.speed = s.clamp(0.25, 4.0);
                self.shared
                    .speed
                    .store(self.speed.to_bits(), Ordering::Relaxed);
                if let Some(p) = self.pipeline.as_mut() {
                    p.set_speed(self.speed);
                }
                if self.pipeline.is_some() {
                    let _ = self.do_seek(position);
                } else {
                    self.request_reset(self.ms_to_frames(position));
                }
                self.state_dirty = true;
            }
            EngineCommand::SetEq(gains, enabled) => {
                self.eq = gains;
                self.eq_enabled = enabled;
                for (slot, g) in self.shared.eq_gains.iter().zip(gains.iter()) {
                    slot.store((*g as f32).to_bits(), Ordering::Relaxed);
                }
                self.shared.eq_enabled.store(enabled, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::SetCrossfade(ms) => {
                self.crossfade_ms = ms.min(12000);
                self.state_dirty = true;
            }
            EngineCommand::SetGapless(g) => {
                self.gapless = g;
                self.state_dirty = true;
            }
            EngineCommand::SetAbLoop(ab) => {
                if let Some((a, b)) = ab {
                    if b <= a || b > self.duration_ms {
                        self.notice = Some("AB 区间需在当前歌曲时长内，且 B 晚于 A".into());
                        self.state_dirty = true;
                        return;
                    }
                self.experience.pending_a = Some(a);
                self.experience.stop = "off".into();
                self.sleep_deadline = None;
                self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
                self.invalidate_incoming();
                } else {
                    self.clear_ab();
                }
                self.ab_loop = ab;
                let (a, b) = ab.unwrap_or((0, 0));
                self.shared.ab_a.store(a, Ordering::Relaxed);
                self.shared.ab_b.store(b, Ordering::Relaxed);
                self.state_dirty = true;
            }
            EngineCommand::SetSleepTimer(secs) => {
                self.experience.stop = if secs.is_some() { "countdown" } else { "off" }.into();
                match secs {
                    Some(s) if s > 0 => {
                        self.sleep_deadline = Some(Instant::now() + Duration::from_secs(s));
                        self.sleep_pause_at = None;
                        self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
                    }
                    _ => {
                        self.sleep_deadline = None;
                        self.sleep_pause_at = None;
                        self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
                    }
                }
                self.state_dirty = true;
            }
            EngineCommand::Shutdown(_) => {}
        }
    }

    // ---------- 曲目装载与队列 ----------

    fn load_track(&mut self, track: Track, start_ms: u64) {
        self.playing = false;
        self.shared.playing.store(false, Ordering::Release);
        self.experience.status = "loading".into();
        self.current_needs_count = true;
        self.incoming_counted = false;
        self.fade_done = 0;
        self.current = Some(track.clone());
        self.duration_ms = track.duration_ms;
        self.emit_state();
        // Loading the next song must not hide a still-failing output connection.
        self.notice = if self.device_name.is_none() {
            output::diagnostics()["error"].as_str().map(str::to_string)
        } else {
            None
        };
        if !std::path::Path::new(&track.path).is_file() {
            self.notice = Some(format!("文件已移动，请重新定位：{}", track.title));
            self.pipeline = None;
            self.incoming = None;
            self.playing = false;
            self.frames_played = 0;
            self.request_reset(0);
            self.consecutive_failures += 1;
            self.experience.status = "track-error".into();
            self.state_dirty = true;
            return;
        }
        let start = start_ms.min(track.duration_ms.saturating_sub(500));
        // ReplayGain：标签增益换算线性系数；已知峰值时收紧上限防削波
        let replay_factor = if self.shared.replay_gain_enabled.load(Ordering::Acquire) {
            let mut db = track.replay_gain_db.unwrap_or(0.0);
            if let Some(peak) = track.replay_gain_peak.filter(|p| *p > 0.0) {
                db = db.min(-20.0 * (peak as f64).log10());
            }
            10f64.powf(db / 20.0).clamp(0.0, 4.0) as f32
        } else {
            1.0
        };
        self.shared
            .replay_gain
            .store(replay_factor.to_bits(), Ordering::Relaxed);
        // Bit-Perfect：独占模式下按源采样率重建输出会话，使管线无需重采样。
        self.source_rate = normalize_source_rate(track.sample_rate);
        // 旧曲目管线马上会被新曲目替换，避免按新采样率重复打开旧文件。
        self.pipeline = None;
        self.reopen_session_for_rate(self.source_rate);
        match TrackPipeline::open_at(
            &PathBuf::from(&track.path),
            self.out_rate,
            self.speed,
            track.cue_start_ms,
        ) {
            Ok(mut p) => {
                if start > 0 {
                    if let Err(e) = p.seek_ms(start) {
                        self.notice = Some(e);
                    }
                }
                self.pipeline = Some(p);
                self.consecutive_failures = 0;
            }
            Err(e) => {
                self.notice = Some(format!("无法播放 {}：{e}；可重试或下一首", track.title));
                self.pipeline = None;
                self.consecutive_failures += 1;
            }
        }
        self.experience.status = if self.pipeline.is_some() {
            "paused"
        } else {
            "track-error"
        }
        .into();
        self.frames_played = self.ms_to_frames(start);
        self.incoming = None;
        self.request_reset(self.frames_played);
        self.state_dirty = true;
    }

    fn record_play(&mut self, id: &str) {
        let event = util::new_id();
        let at = util::now_unix();
        if let Some(writer) = &self.listening {
            if writer
                .send(listening::Message::Play(listening::Receipt {
                    id: id.into(),
                    event,
                    at,
                }))
                .is_err()
            {
                self.notice = Some("收听统计后台线程不可用，未保存本次播放".into());
                self.state_dirty = true;
            }
            return;
        }
        // Same event ID across retries: a committed first attempt cannot count twice.
        let result = self
            .db
            .record_play(id, &event, at)
            .or_else(|_| self.db.record_play(id, &event, at));
        if let Err(error) = result {
            self.notice = Some(format!("播放正常，但收听统计未保存：{error}"));
            self.state_dirty = true;
        }
    }

    fn request_reset(&self, frames: u64) {
        self.shared.audio_expected.store(false, Ordering::Release);
        self.shared.reset_frames.store(frames, Ordering::Relaxed);
        self.shared.reset_pending.store(true, Ordering::Relaxed);
        self.shared.flush.store(true, Ordering::Release);
        // 淡出挂起：回调先把残余数据拉到静音再排空，消除切歌/seek/停止的爆音
        self.shared.pause_fade.store(true, Ordering::Release);
    }

    fn track_by_id(&self, id: &str) -> Option<Track> {
        self.db.track(id).ok().flatten()
    }

    /// 预取下一首索引（不改变队列状态）
    fn peek_next_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        match self.mode.as_str() {
            "repeat-one" if self.experience.stop != "queue" => Some(self.queue_index),
            "shuffle" => (self.queue_index + 1 < self.queue.len()).then_some(self.queue_index + 1),
            "repeat-list" => Some((self.queue_index + 1) % self.queue.len()),
            _ => {
                let next = self.queue_index + 1;
                if next < self.queue.len() {
                    Some(next)
                } else {
                    None
                }
            }
        }
    }

    fn advance(&mut self, auto: bool) {
        self.experience.book.sync(&self.queue);
        // 切歌是一次新的采样率协商机会：重置独占恢复的退避计数，尽快拿回独占。
        if self.exclusive_retry.is_some() {
            self.exclusive_retry = Some(ExclusiveRetry::armed());
        }
        if self.queue.is_empty() {
            return;
        }
        if auto && self.stop_here() {
            self.finish();
            return;
        }
        let play = true;
        let mut visited = std::collections::HashSet::new();
        let mut failures = Vec::new();
        loop {
            let next = if auto
                && self.mode == "repeat-one"
                && self.experience.stop != "queue"
                && visited.is_empty()
            {
                Some(self.queue_index)
            } else if self.queue_index + 1 < self.queue.len() {
                Some(self.queue_index + 1)
            } else if self.mode == "shuffle" {
                self.queue.swap(0, self.queue_index);
                self.experience.book.keys.swap(0, self.queue_index);
                self.queue_index = 0;
                self.experience.book.shuffle(&mut self.queue, 1);
                if self.queue.len() > 1 {
                    Some(1)
                } else {
                    Some(0)
                }
            } else if self.mode == "repeat-list" || (!auto && self.mode == "repeat-one") {
                Some(0)
            } else {
                None
            };
            let Some(mut next) = next else {
                self.finish();
                if !failures.is_empty() {
                    self.experience.status = "track-error".into();
                    self.notice =
                        Some(format!("已暂停，没有更多可用曲目：{}", failures.join("；")));
                }
                return;
            };
            if visited.contains(&self.experience.book.keys[next]) {
                if let Some(index) = self
                    .experience
                    .book
                    .keys
                    .iter()
                    .position(|key| !visited.contains(key))
                {
                    next = index;
                } else {
                    self.playing = false;
                    self.shared.playing.store(false, Ordering::Release);
                    self.experience.status = "track-error".into();
                    self.notice =
                        Some(format!("本轮曲目均不可用，已暂停：{}", failures.join("；")));
                    self.state_dirty = true;
                    return;
                }
            }
            visited.insert(self.experience.book.keys[next].clone());
            self.experience.book.remember(self.queue_index);
            self.clear_ab();
            self.queue_index = next;
            let track = self
                .track_by_id(&self.queue[next])
                .unwrap_or_else(|| Track {
                    id: self.queue[next].clone(),
                    title: "曲目已从音乐库移除".into(),
                    ..Default::default()
                });
            self.load_track(track, 0);
            if self.pipeline.is_some() {
                self.playing = play && self.device_name.is_some();
                self.shared.playing.store(self.playing, Ordering::Release);
                if !failures.is_empty() {
                    self.notice = Some(format!("已跳过不可用曲目：{}", failures.join("；")));
                }
                self.state_dirty = true;
                return;
            }
            failures.push(self.notice.clone().unwrap_or_else(|| "曲目不可用".into()));
            if !auto {
                return;
            }
        }
    }
    fn manual_next(&mut self) {
        let cancel = self.experience.stop == "current";
        if cancel {
            self.experience.stop = "off".into();
        }
        self.advance(false);
        if cancel {
            self.notice = Some("手动换曲，已取消播完当前暂停".into());
        }
    }
    fn manual_prev(&mut self) {
        if self.position_ms() > 3000 {
            self.handle_command(EngineCommand::Seek(0));
            self.handle_command(EngineCommand::Resume);
            return;
        }
        let prev = if self.mode == "shuffle" {
            self.experience.book.previous(self.queue_index)
        } else if self.queue_index > 0 {
            Some(self.queue_index - 1)
        } else if self.mode == "repeat-list" && !self.queue.is_empty() {
            Some(self.queue.len() - 1)
        } else {
            None
        };
        if let Some(index) = prev {
            self.navigate(index, true, false);
        } else {
            self.handle_command(EngineCommand::Seek(0));
            self.handle_command(EngineCommand::Resume);
        }
    }

    fn ms_to_frames(&self, ms: u64) -> u64 {
        (ms as f64 * self.out_rate as f64 / (1000.0 * self.speed.max(0.01))) as u64
    }

    fn frames_to_ms(&self, frames: u64) -> u64 {
        (frames as f64 / self.out_rate as f64 * self.speed.max(0.01) * 1000.0) as u64
    }

    fn position_ms(&self) -> u64 {
        let consumed = if self.shared.reset_pending.load(Ordering::Acquire) {
            self.shared.reset_frames.load(Ordering::Relaxed)
        } else {
            self.shared.consumed_frames.load(Ordering::Relaxed)
        };
        self.frames_to_ms(consumed)
    }

    fn do_seek(&mut self, ms: u64) -> Result<(), String> {
        if self.pipeline.is_none() {
            return Err("没有正在播放的歌曲".into());
        }
        let ms = ms.min(self.duration_ms.saturating_sub(200));
        if let Some(p) = self.pipeline.as_mut() {
            if let Err(e) = p.seek_ms(ms) {
                self.notice = Some(e);
                self.state_dirty = true;
                return Err(self.notice.clone().unwrap_or_default());
            }
        }
        self.frames_played = self.ms_to_frames(ms);
        self.incoming = None;
        self.fade_done = 0;
        self.fade_total = 0;
        self.request_reset(self.frames_played);
        self.state_dirty = true;
        Ok(())
    }

    fn check_sleep_timer(&mut self) {
        // 到点前 3 秒启动淡出：io_bridge 依据 sleep_fade_start 时间戳线性衰减
        // 音量。只打一次点，避免每个 tick 重新锚定导致淡出永不推进。
        if self.playing
            && self.shared.sleep_fade_start.load(Ordering::Relaxed) == 0
            && self.sleep_deadline.is_some_and(|d| {
                d.saturating_duration_since(Instant::now()) <= Duration::from_secs(3)
            })
        {
            self.shared
                .sleep_fade_start
                .store(io_bridge::now_millis(), Ordering::Relaxed);
        }
        if self.sleep_deadline.is_some_and(|d| Instant::now() >= d) {
            self.handle_command(EngineCommand::Pause);
            self.sleep_deadline = None;
            self.sleep_pause_at = None;
            self.experience.stop = "off".into();
            self.shared.sleep_fade_start.store(0, Ordering::Relaxed);
            self.notice = Some("睡眠定时已到，播放已暂停".into());
            self.state_dirty = true;
        }
    }

    fn build_state(&self) -> PlayerState {
        let consumed = if self.shared.reset_pending.load(Ordering::Acquire) {
            self.shared.reset_frames.load(Ordering::Relaxed)
        } else {
            self.shared.consumed_frames.load(Ordering::Relaxed)
        };
        let position = self.frames_to_ms(consumed);
        let mut eq = [0.0f64; 10];
        for (slot, g) in self.shared.eq_gains.iter().zip(eq.iter_mut()) {
            *g = f32::from_bits(slot.load(Ordering::Relaxed)) as f64;
        }
        let sleep_remaining = self
            .sleep_deadline
            .map(|d| d.saturating_duration_since(Instant::now()).as_secs());
        PlayerState {
            revision: self.state_revision,
            queue_keys: self.experience.book.keys.clone(),
            queue_history: self.experience.book.history.clone(),
            undo_seconds: self.experience.book.remaining_undo(),
            pending_a: self.experience.pending_a,
            stop_condition: self.experience.stop.clone(),
            control_owner: self
                .experience
                .owners
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("、"),
            status: if self.experience.status == "loading"
                || self.experience.status == "track-error"
                || self.experience.status == "ended"
            {
                self.experience.status.clone()
            } else if self.current.is_none() {
                "idle".into()
            } else if self.device_name.is_none() {
                "output-unavailable".into()
            } else if self.playing {
                "playing".into()
            } else {
                "paused".into()
            },
            track: self.current.clone(),
            playing: self.playing,
            position_ms: if self.current.is_some() {
                position.min(self.duration_ms)
            } else {
                0
            },
            duration_ms: self.duration_ms,
            volume: self.volume,
            muted: self.muted,
            mode: self.mode.clone(),
            speed: self.speed,
            eq,
            eq_enabled: self.eq_enabled,
            crossfade_ms: self.crossfade_ms,
            gapless: self.gapless,
            ab_loop: self.ab_loop,
            sleep_timer: sleep_remaining,
            queue: self.queue.clone(),
            queue_index: self.queue_index,
            output_device: self.device_name.clone(),
            output_rate: self.out_rate,
            bit_perfect: self.bit_perfect_active(),
            notice: self.notice.clone(),
        }
    }

    /// 播放（音频或 MV/试听占用）期间阻止系统休眠与息屏；暂停/退出恢复系统默认。
    fn keep_awake_wanted(&self) -> bool {
        self.playing || !self.experience.owners.is_empty()
    }
    fn sync_keep_awake(&self) {
        keep_awake::set_keep_awake(self.keep_awake_wanted());
    }

    fn emit_state(&mut self) {
        if let Some(session) = &self.output_session {
            let phase = if !self.playing {
                "paused"
            } else if self.shared.flush.load(Ordering::Acquire)
                || self.shared.reset_pending.load(Ordering::Acquire)
            {
                "resetting"
            } else if self.shared.audio_expected.load(Ordering::Acquire) {
                "continuous"
            } else {
                "tail-or-startup"
            };
            session.stats.update(serde_json::json!({"playback_phase":phase,"music_position_frames":self.shared.consumed_frames.load(Ordering::Relaxed)}));
        }
        self.state_revision += 1;
        self.sync_keep_awake();
        let state = self.build_state();
        if let Ok(mut guard) = self.state_ref.lock() {
            *guard = state.clone();
        }
        if let Some(events) = &self.state_events {
            events.publish(state);
        }
    }
}

#[cfg(test)]
mod engine_tests {
    use super::*;
    #[test]
    fn late_cancel_rolls_back_and_stale_confirmation_cannot_confirm_another_request() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        engine.preferred_device = Some("new output".into());
        let token = Arc::new(std::sync::atomic::AtomicBool::new(false));
        engine.pending_output = Some((
            token.clone(),
            OutputConfig {
                device: None,
                exclusive: false,
            },
        ));
        engine.handle_command(EngineCommand::ConfirmOutput(Arc::new(
            std::sync::atomic::AtomicBool::new(false),
        )));
        assert!(engine.pending_output.is_some());
        token.store(true, Ordering::Release);
        engine.cancel_expired_output();
        assert!(engine.pending_output.is_none());
        assert_eq!(engine.preferred_device, None);
        assert_eq!(engine.device_name.as_deref(), Some("shared test"));
        assert!(engine.notice.as_deref().unwrap().contains("超时"));
    }
    fn simulated_output(
        _: Arc<Shared>,
        device: Option<&str>,
        exclusive: bool,
        _: Sender<output::OutputError>,
        rate: u32,
        _: Option<&str>,
    ) -> (Producer<f32>, DeviceSession, Option<String>) {
        let resolved = match device {
            Some("missing") => None,
            other => other.or(Some("shared test")),
        };
        DeviceSession::simulated(resolved, exclusive, false, rate)
    }
    /// 健康会话：独占/共享都能打开，名称固定，采样率按协商值返回。
    fn simulated_open_ok(
        _: Arc<Shared>,
        device: Option<&str>,
        _: bool,
        _: Sender<output::OutputError>,
        rate: u32,
        _: Option<&str>,
    ) -> (Producer<f32>, DeviceSession, Option<String>) {
        let name = device.unwrap_or("dac");
        let (producer, mut session, _) =
            DeviceSession::simulated(Some(name), false, false, rate);
        session.name = Some(name.to_string());
        session.endpoint_id = Some(format!("endpoint-{name}"));
        session.bit_perfect = true;
        (producer, session, None)
    }

    fn track_at(name: &str, rate: u32) -> Track {
        let mut track = playable_wav_duration(name, 10_000);
        track.sample_rate = rate;
        track
    }

    #[test]
    fn source_rate_normalization_handles_dsd_and_invalid_tags() {
        assert_eq!(normalize_source_rate(44_100), 44_100);
        assert_eq!(normalize_source_rate(2_822_400), 44_100);
        assert_eq!(normalize_source_rate(5_644_800), 88_200);
        assert_eq!(normalize_source_rate(11_289_600), 176_400);
        assert_eq!(normalize_source_rate(0), OUT_RATE);
        assert_eq!(normalize_source_rate(7_000), OUT_RATE);
    }

    #[test]
    fn exclusive_follows_source_rate_and_reports_bit_perfect() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        engine.exclusive = true;
        let track = track_at("bit-perfect-441", 44_100);
        engine.load_track(track.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        let state = engine.build_state();
        assert_eq!(state.output_rate, 44_100);
        assert!(state.bit_perfect);
        assert_eq!(engine.ms_to_frames(1_000), 44_100);
        assert_eq!(engine.frames_to_ms(44_100), 1_000);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn shared_mode_keeps_default_rate_regardless_of_source() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        engine.exclusive = false;
        let track = track_at("shared-96k", 96_000);
        engine.load_track(track.clone(), 0);
        assert_eq!(engine.out_rate, 48_000);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 48_000);
        let state = engine.build_state();
        assert_eq!(state.output_rate, 48_000);
        assert!(!state.bit_perfect);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn unsupported_exclusive_rate_falls_back_to_a_supported_rate() {
        let mut engine = engine();
        engine.exclusive = true;
        // 设备只接受 44.1 kHz：请求 192 kHz 时应落到 44.1 kHz 并标记非 Bit-Perfect。
        engine.output_opener = Some(|_, device, exclusive, _, rate, _| {
            let chosen = if exclusive && rate == 192_000 { 44_100 } else { rate };
            let name = device.unwrap_or("dac");
            let (producer, mut session, _) =
                DeviceSession::simulated(Some(name), false, false, chosen);
            session.name = Some(name.to_string());
            session.requested_rate = rate;
            (producer, session, None)
        });
        let track = track_at("unsupported-192k", 192_000);
        engine.load_track(track.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        assert!(!engine.build_state().bit_perfect);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn bit_perfect_requires_session_rate_to_match_source_rate() {
        let mut engine = engine();
        engine.exclusive = true;
        // 模拟已打开的设备会话：设备只有 44.1 kHz（会话内部无二次转换），
        // 但本轮启动请求的是 48 kHz。
        let (_, mut session, _) =
            DeviceSession::simulated(Some("dac"), false, false, 44_100);
        session.name = Some("dac".into());
        session.bit_perfect = true;
        session.requested_rate = 48_000;
        engine.device_name = Some("dac".into());
        engine.out_rate = 44_100;
        engine.output_session = Some(session);
        let high = track_at("bit-perfect-48-on-441", 48_000);
        engine.load_track(high.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        assert!(
            !engine.build_state().bit_perfect,
            "48 kHz 源在 44.1 kHz 会话上仍有重采样，不能报 Bit-Perfect"
        );
        let native = track_at("bit-perfect-441", 44_100);
        engine.load_track(native.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        assert!(engine.build_state().bit_perfect);
        std::fs::remove_file(high.path).unwrap();
        std::fs::remove_file(native.path).unwrap();
    }

    #[test]
    fn repeated_unsupported_request_does_not_reopen_the_session() {
        static OPENS: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        OPENS.store(0, Ordering::SeqCst);
        let mut engine = engine();
        engine.exclusive = true;
        engine.output_opener = Some(|_, device, exclusive, _, rate, _| {
            OPENS.fetch_add(1, Ordering::SeqCst);
            let chosen = if exclusive && rate == 192_000 { 44_100 } else { rate };
            let name = device.unwrap_or("dac");
            let (producer, mut session, _) =
                DeviceSession::simulated(Some(name), false, false, chosen);
            session.name = Some(name.to_string());
            session.requested_rate = rate;
            (producer, session, None)
        });
        let first = track_at("same-request-a", 192_000);
        engine.load_track(first.clone(), 0);
        assert_eq!(engine.out_rate, 44_100);
        let opens = OPENS.load(Ordering::SeqCst);
        // 设备仍只支持 44.1 kHz：同一 192 kHz 请求不应再次断开/重开输出。
        let second = track_at("same-request-b", 192_000);
        engine.load_track(second.clone(), 0);
        assert_eq!(OPENS.load(Ordering::SeqCst), opens);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        std::fs::remove_file(first.path).unwrap();
        std::fs::remove_file(second.path).unwrap();
    }

    #[test]
    fn runtime_hot_switch_preserves_track_position_and_follows_rate() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        engine.exclusive = false;
        let track = track_at("hot-switch", 44_100);
        engine.load_track(track.clone(), 2_000);
        engine.playing = true;
        let before = engine.build_state().position_ms;
        let (reply, received) = channel();
        engine.handle_command(EngineCommand::SwitchOutputMode {
            exclusive: true,
            rollback_on_failure: true,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reply,
        });
        let landed = received.recv().unwrap().unwrap();
        assert!(landed.landed.exclusive);
        assert_eq!(engine.preferred_device, None);
        assert!(engine.exclusive);
        assert_eq!(engine.out_rate, 44_100);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 44_100);
        assert!(engine.build_state().bit_perfect);
        assert_eq!(engine.current.as_ref().unwrap().id, track.id);
        assert!((engine.build_state().position_ms as i64 - before as i64).abs() < 200);
        // 切回共享：设备不变，采样率回到默认，位置保持
        let (reply, received) = channel();
        engine.handle_command(EngineCommand::SwitchOutputMode {
            exclusive: false,
            rollback_on_failure: true,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reply,
        });
        let landed = received.recv().unwrap().unwrap();
        assert!(!landed.landed.exclusive);
        assert!(!engine.exclusive);
        assert_eq!(engine.out_rate, 48_000);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 48_000);
        assert_eq!(engine.device_name.as_deref(), Some("dac"));
        assert!((engine.build_state().position_ms as i64 - before as i64).abs() < 200);
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn failed_hot_switch_rolls_back_to_previous_mode_and_keeps_playing() {
        let mut engine = engine();
        engine.exclusive = false;
        engine.output_opener = Some(|_, device, exclusive, _, rate, _| {
            if exclusive {
                return DeviceSession::simulated(None, false, false, rate);
            }
            let name = device.unwrap_or("dac");
            let (producer, mut session, _) =
                DeviceSession::simulated(Some(name), false, false, rate);
            session.name = Some(name.to_string());
            (producer, session, None)
        });
        let track = track_at("hot-switch-fail", 44_100);
        engine.load_track(track.clone(), 1_500);
        engine.playing = true;
        let before = engine.build_state().position_ms;
        let (reply, received) = channel();
        engine.handle_command(EngineCommand::SwitchOutputMode {
            exclusive: true,
            rollback_on_failure: true,
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            reply,
        });
        let error = received.recv().unwrap().unwrap_err();
        assert!(error.contains("已恢复原输出"), "{error}");
        assert!(!engine.exclusive);
        assert_eq!(engine.out_rate, 48_000);
        assert_eq!(engine.pipeline.as_ref().unwrap().out_rate(), 48_000);
        assert!(engine.playing);
        assert!((engine.build_state().position_ms as i64 - before as i64).abs() < 200);
        std::fs::remove_file(track.path).unwrap();
    }
    #[test]
    fn failed_exclusive_switch_restores_track_position_playing_and_preference() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        let track = playable_wav_duration("output-rollback", 10_000);
        engine.load_track(track.clone(), 2500);
        engine.playing = true;
        let before = engine.build_state();
        let result =
            engine.apply_output_config(None, true, &std::sync::atomic::AtomicBool::new(false));
        assert!(result.unwrap_err().contains("已恢复原输出"));
        assert!(!engine.exclusive);
        assert_eq!(engine.preferred_device, None);
        assert_eq!(engine.device_name.as_deref(), Some("shared test"));
        assert!(engine.playing);
        assert_eq!(engine.build_state().position_ms, before.position_ms);
        assert_eq!(engine.current.as_ref().unwrap().id, track.id);
        assert_eq!(engine.volume, before.volume);
        assert!(!crate::state::Settings::load(&engine.db).wasapi_exclusive);
        std::fs::remove_file(track.path).unwrap();
    }
    #[test]
    fn failed_rollback_pauses_at_same_position_and_cancelled_or_mv_requests_do_not_open() {
        let mut engine = engine();
        let track = playable_wav_duration("output-failed-rollback", 10_000);
        engine.load_track(track.clone(), 3000);
        engine.playing = true;
        engine.preferred_device = Some("missing".into());
        engine.output_opener = Some(simulated_output);
        let position = engine.build_state().position_ms;
        assert!(engine
            .apply_output_config(None, true, &std::sync::atomic::AtomicBool::new(false))
            .unwrap_err()
            .contains("原输出也不可用"));
        assert!(!engine.playing);
        assert_eq!(engine.build_state().position_ms, position);
        engine.output_opener =
            Some(|_, _, _, _, _, _| panic!("cancelled/MV request must not open a device"));
        assert!(engine
            .apply_output_config(None, false, &std::sync::atomic::AtomicBool::new(true))
            .is_err());
        engine.experience.owners.insert("MV:test".into());
        assert!(engine
            .apply_output_config(None, false, &std::sync::atomic::AtomicBool::new(false))
            .unwrap_err()
            .contains("MV"));
        assert_eq!(engine.preferred_device.as_deref(), Some("missing"));
        std::fs::remove_file(track.path).unwrap();
    }
    /// 测试引擎的临时库中 app_settings 的独占标志（断言“不写回设置”用）。
    fn stored_exclusive_flag(db: &Db) -> bool {
        crate::state::Settings::load(db).wasapi_exclusive
    }

    fn seed_exclusive_flag(db: &Db, enabled: bool) {
        let mut settings = crate::state::Settings::load(db);
        settings.wasapi_exclusive = enabled;
        db.set_setting("app_settings", &serde_json::to_string(&settings).unwrap())
            .unwrap();
    }

    #[test]
    fn bluetooth_exclusive_failure_lands_shared_and_keeps_preference() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        // 用户设置里开着独占：蓝牙失败回退共享后，设置与意图都必须原样保留，
        // 由自动恢复（退避/设备事件）负责切回，而不是销毁偏好。
        seed_exclusive_flag(&engine.db, true);
        // apply_output_config 直连 change_output（绕过 handler）：handler 会把
        // 用户请求写入意图，这里手动对齐该前置状态。
        engine.exclusive_preferred = true;
        let track = playable_wav_duration("bt-fallback", 10_000);
        engine.load_track(track.clone(), 2500);
        engine.playing = true;
        let before = engine.build_state().position_ms;
        let landed = engine.apply_output_config(
            Some("蓝牙耳机".into()),
            true,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(landed.is_ok(), "蓝牙独占失败应自动落地共享而不是报错");
        assert!(!engine.exclusive);
        assert!(engine.exclusive_preferred, "蓝牙硬失败不得清除用户意图");
        assert!(engine.exclusive_retry.is_some(), "失败后应武装自动恢复");
        assert_eq!(
            engine.exclusive_failure.as_ref().map(|f| f.transport),
            Some("bluetooth")
        );
        assert_eq!(engine.device_name.as_deref(), Some("蓝牙耳机"));
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("蓝牙"), "提示需说明蓝牙原因：{notice}");
        assert!(notice.contains("已自动切换至共享模式"), "提示需说明已回退：{notice}");
        assert!(
            stored_exclusive_flag(&engine.db),
            "回退只影响运行态，绝不写回设置"
        );
        let snapshot = engine.output_session.as_ref().unwrap().stats.snapshot();
        assert_eq!(snapshot["device_transport"], "bluetooth");
        assert_eq!(
            snapshot["exclusive_fallback"]["notice"],
            BLUETOOTH_SHARED_FALLBACK
        );
        assert!(snapshot["exclusive_fallback"]["reason"].is_string());
        assert_eq!(snapshot["exclusive_recovery"]["armed"], true);
        // 回退后位置不丢，恢复播放从原位继续。
        assert_eq!(engine.build_state().position_ms, before);
        engine.playing = false;
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn bluetooth_exclusive_failure_with_dead_shared_output_reports_specific_error() {
        let mut engine = engine();
        // 独占与共享都打不开：设备彻底不可用。独占尝试携带蓝牙标记以触发回退。
        engine.output_opener = Some(|shared, device, exclusive, errors, rate, _exclude| {
            let _ = (shared, device, errors, rate);
            DeviceSession::simulated(
                if exclusive { Some("蓝牙音箱") } else { None },
                exclusive,
                false,
                rate,
            )
        });
        let result = engine.apply_output_config(
            Some("蓝牙音箱".into()),
            true,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(result.unwrap_err().contains("均不可用"));
        assert!(engine.device_name.is_none());
    }

    #[test]
    fn other_streams_yield_exclusive_to_shared_on_switch_keeps_preference() {
        let mut engine = engine();
        // 独占尝试因其他进程的活跃会话避让失败（other_streams 标记），共享可开。
        engine.output_opener = Some(|shared, device, exclusive, errors, rate, _exclude| {
            let _ = (shared, errors, rate);
            let resolved = match device {
                Some("missing") => None,
                other => other.or(Some("shared test")),
            };
            DeviceSession::simulated(resolved, exclusive, exclusive, rate)
        });
        seed_exclusive_flag(&engine.db, true);
        // apply_output_config 直连 change_output：意图前置为用户请求的独占。
        engine.exclusive_preferred = true;
        let landed = engine.apply_output_config(
            Some("speakers".into()),
            true,
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert!(landed.is_ok(), "避让失败应自动落地共享而不是报错");
        assert!(!engine.exclusive);
        assert!(engine.exclusive_preferred, "避让是暂时性让出，意图必须保留");
        assert!(engine.exclusive_retry.is_some(), "避让后应武装自动恢复");
        assert_eq!(engine.device_name.as_deref(), Some("speakers"));
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("其他应用正在播放"), "{notice}");
        assert!(notice.contains("共享模式"), "{notice}");
        // 引擎与命令层都不再写回设置：避让只降级运行态。
        assert!(stored_exclusive_flag(&engine.db), "避让让出不写回设置");
        let snapshot = engine.output_session.as_ref().unwrap().stats.snapshot();
        assert_eq!(snapshot["exclusive_fallback"]["transport"], "other-streams");
        assert_eq!(snapshot["exclusive_fallback"]["transient"], true);
        assert!(snapshot["exclusive_fallback"]["reason"].as_str().unwrap().contains("其他应用"));
    }

    #[test]
    fn paused_exclusive_probing_yields_to_active_foreign_session() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        engine.exclusive_preferred = true;
        // 健康的独占会话（模拟不区分独占/共享打开，仅提供端点与名称）
        let (_, session, _) = DeviceSession::simulated(Some("speakers"), false, false, OUT_RATE);
        engine.output_session = Some(session);
        engine.device_name = Some("speakers".into());
        engine.exclusive = true;
        // 无外部会话：保持独占
        assert!(!engine.yield_exclusive_for_other_streams(
            engine.output_opener.unwrap(),
            &|_| Vec::new()
        ));
        assert!(engine.exclusive);
        // 出现外部活跃会话：暂时让出共享；偏好保留，不写回设置，
        // 恢复计划武装后按退避节拍自动重试独占。
        assert!(engine.yield_exclusive_for_other_streams(
            engine.output_opener.unwrap(),
            &|_| vec![4242]
        ));
        assert!(!engine.exclusive);
        assert!(engine.exclusive_preferred);
        assert!(engine.exclusive_retry.is_some());
        assert_eq!(engine.device_name.as_deref(), Some("shared test"));
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("其他应用正在播放"), "{notice}");
        let snapshot = engine.output_session.as_ref().unwrap().stats.snapshot();
        assert_eq!(snapshot["exclusive_fallback"]["transport"], "other-streams");
        assert_eq!(snapshot["exclusive_fallback"]["transient"], true);
    }

    #[test]
    fn releasing_exclusive_while_paused_keeps_preference_and_lands_shared() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        let (_, session, _) = DeviceSession::simulated(Some("speakers"), false, false, OUT_RATE);
        engine.output_session = Some(session);
        engine.device_name = Some("speakers".into());
        engine.exclusive = true;
        engine.exclusive_preferred = true;
        assert!(engine.release_exclusive_while_paused());
        assert!(!engine.exclusive, "暂停让出后当前模式应为共享");
        assert!(engine.exclusive_preferred, "用户偏好不得被自动让出清除");
        assert!(engine.exclusive_failure.is_none(), "主动让出不是失败，不得记录失败原因");
        assert_eq!(engine.device_name.as_deref(), Some("shared test"));
    }

    #[test]
    fn resume_reacquires_exclusive_only_when_device_is_free() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        let (_, session, _) = DeviceSession::simulated(Some("speakers"), false, false, OUT_RATE);
        engine.output_session = Some(session);
        engine.device_name = Some("speakers".into());
        engine.exclusive = false;
        engine.exclusive_preferred = true;
        engine.playing = true;
        // 其他应用在播：保持共享，不触发会话重开
        engine.try_reacquire_exclusive(&|_| vec![4242]);
        assert!(!engine.exclusive);
        assert!(engine.exclusive_preferred);
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("其他应用正在播放"), "{notice}");
        // 设备空闲：恢复独占，播放继续
        engine.notice = None;
        engine.try_reacquire_exclusive(&|_| Vec::new());
        assert!(engine.exclusive);
        assert!(engine.playing);
        assert_eq!(engine.device_name.as_deref(), Some("dac"));
    }

    #[test]
    fn exclusive_recovery_waits_for_device_to_free_then_switches_back() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_open_ok);
        let (_, session, _) = DeviceSession::simulated(Some("speakers"), false, false, OUT_RATE);
        engine.output_session = Some(session);
        engine.device_name = Some("speakers".into());
        engine.exclusive = false;
        engine.exclusive_preferred = true;
        engine.playing = true;
        engine.exclusive_retry = Some(ExclusiveRetry {
            attempts: 2,
            next_at: Instant::now(),
        });
        // 其他应用仍在播：保持共享，恢复计划不被消耗
        engine.attempt_exclusive_recovery(&|_| vec![4242]);
        assert!(!engine.exclusive);
        assert!(engine.exclusive_retry.is_some(), "探测到占用时不得消耗退避计数");
        assert!(
            engine.exclusive_retry.as_ref().is_some_and(|r| r.attempts == 2),
            "被占用属于“条件未满足”，不算打开失败"
        );
        // 其他应用停止：退避节拍一到立即切回独占，无需用户手动干预
        let restored = engine.attempt_exclusive_recovery(&|_| Vec::new());
        assert_eq!(restored, Some(true));
        assert!(engine.exclusive);
        assert!(engine.exclusive_retry.is_none());
        assert!(engine.exclusive_failure.is_none());
        assert!(engine.playing);
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("已自动恢复独占输出"), "{notice}");
    }

    #[test]
    fn exclusive_recovery_backs_off_then_disarms_until_device_event() {
        let mut engine = engine();
        // 独占打开总被其他会话避让（落地共享），共享可开：每次恢复尝试都失败
        engine.output_opener = Some(|shared, device, exclusive, errors, rate, _exclude| {
            let _ = (shared, errors, rate);
            let resolved = match device {
                Some("missing") => None,
                other => other.or(Some("speakers")),
            };
            DeviceSession::simulated(resolved, exclusive, exclusive, rate)
        });
        let (_, session, _) = DeviceSession::simulated(Some("speakers"), false, false, OUT_RATE);
        engine.output_session = Some(session);
        engine.device_name = Some("speakers".into());
        engine.exclusive = false;
        engine.exclusive_preferred = true;
        engine.playing = true;
        engine.exclusive_retry = Some(ExclusiveRetry {
            attempts: 0,
            next_at: Instant::now(),
        });
        // 连续失败：退避计数推进，达到上限后解除武装（不再拉锯）
        for expected_attempt in 1..=ExclusiveRetry::MAX_ATTEMPTS {
            engine.attempt_exclusive_recovery(&|_| Vec::new());
            assert!(!engine.exclusive);
            let armed = engine.exclusive_retry.as_ref().map(|retry| retry.attempts);
            if expected_attempt < ExclusiveRetry::MAX_ATTEMPTS {
                assert_eq!(armed, Some(expected_attempt), "第 {expected_attempt} 次失败应推进退避");
            } else {
                assert_eq!(armed, None, "达到失败上限后解除武装");
            }
        }
        // 设备事件（端点重连/插拔）重新激活恢复计划；此后独占可打开（如其他
        // 应用已退出、端点重连完成），一次尝试即切回。
        engine.playing = false;
        engine.rearm_exclusive_recovery_on_device_event();
        assert!(engine.exclusive_retry.is_some(), "设备事件必须重新武装恢复计划");
        engine.output_opener = Some(simulated_open_ok);
        engine.playing = true;
        let restored = engine.attempt_exclusive_recovery(&|_| Vec::new());
        assert_eq!(restored, Some(true));
        assert!(engine.exclusive);
    }

    #[test]
    fn added_endpoint_and_takeover_policy_decisions() {
        let baseline = std::collections::HashSet::from(["ep-old".to_string()]);
        let endpoints = vec![
            (Some("ep-old".into()), "扬声器".into()),
            (Some("ep-new".into()), "WH-1000XM5".into()),
            (Some("ep-flash".into()), "USB DAC".into()),
            (None, "无名端点".into()),
        ];
        let excluded = |id: &str| id == "ep-flash";
        let added = added_endpoint_names(&baseline, &endpoints, Some("扬声器"), &excluded);
        assert_eq!(
            added,
            vec!["WH-1000XM5".to_string()],
            "只报新增、非当前、未规避的端点；无 ID 端点不参与判断"
        );
        // smart：只接管记忆中被手动选过的设备
        let mut memory = device_memory::DeviceMemory::default();
        memory.mark_chosen("USB DAC", 1);
        assert_eq!(
            takeover_candidates(&added, shared::DeviceSwitchPolicy::Smart, &memory),
            Vec::<String>::new(),
            "陌生设备不得自动接管"
        );
        let mut added_dac = added.clone();
        added_dac.push("USB DAC".into());
        assert_eq!(
            takeover_candidates(&added_dac, shared::DeviceSwitchPolicy::Smart, &memory),
            vec!["USB DAC".to_string()],
            "记忆中被选过的设备应被接管"
        );
        assert_eq!(
            takeover_candidates(&added_dac, shared::DeviceSwitchPolicy::Manual, &memory),
            Vec::<String>::new(),
            "manual 策略完全不自动接管"
        );
        assert_eq!(
            takeover_candidates(&added_dac, shared::DeviceSwitchPolicy::Always, &memory),
            vec!["WH-1000XM5".to_string(), "USB DAC".to_string()],
            "always 策略接管全部新设备"
        );
    }

    #[test]
    fn manual_device_choice_is_remembered_for_smart_takeover() {
        let mut engine = engine();
        // 用户从系统默认切到指定设备：记入记忆
        engine.record_device_choice(&Some("WH-1000XM5".into()), &None);
        assert!(engine.device_memory.is_chosen("WH-1000XM5"));
        // 再次选中同一设备不重复计时；切回系统默认不产生记忆
        engine.record_device_choice(&Some("WH-1000XM5".into()), &Some("WH-1000XM5".into()));
        engine.record_device_choice(&None, &Some("WH-1000XM5".into()));
        assert!(engine.device_memory.is_chosen("WH-1000XM5"));
        assert!(engine.device_memory.entry_count() == 1, "系统默认与重复选择不写入记忆");
    }

    #[test]
    fn new_device_takeover_switches_within_grace_then_gives_up() {
        let mut engine = engine();
        // simulated_output：按名解析设备（"missing" 解析失败），接管/放弃路径可验证
        engine.output_opener = Some(simulated_output);
        let (_, session, _) = DeviceSession::simulated(Some("speakers"), false, false, OUT_RATE);
        engine.output_session = Some(session);
        engine.device_name = Some("speakers".into());
        engine.preferred_device = Some("speakers".into());
        // 宽限期内：切到新设备，位置语义由 change_output 保证，记忆与提示就位
        engine.pending_new_device = Some(PendingNewDevice {
            name: "WH-1000XM5".into(),
            deadline: Instant::now() + NEW_DEVICE_GRACE,
        });
        engine.exclusive_preferred = false;
        engine.attempt_new_device_takeover();
        assert!(engine.pending_new_device.is_none());
        assert_eq!(engine.device_name.as_deref(), Some("WH-1000XM5"));
        assert_eq!(engine.preferred_device.as_deref(), Some("WH-1000XM5"));
        assert!(engine.device_memory.record("WH-1000XM5").is_some(), "接管后应刷新记忆");
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("已自动切换到新输出设备"), "{notice}");
        // 超时且打不开：放弃接管，保持当前输出并给出提示
        engine.pending_new_device = Some(PendingNewDevice {
            name: "missing".into(),
            deadline: Instant::now() - Duration::from_secs(1),
        });
        let before_device = engine.device_name.clone();
        engine.attempt_new_device_takeover();
        assert!(engine.pending_new_device.is_none(), "过期任务必须清除");
        assert_eq!(engine.device_name, before_device, "放弃后不得丢失当前输出");
        let notice = engine.notice.as_deref().unwrap();
        assert!(notice.contains("暂不可用"), "{notice}");
    }

    #[test]
    fn fade_gate_ramps_in_reaches_full_then_ramps_out_to_silence() {
        // 1 kHz 采样率下 10ms = 10 帧，斜坡逐帧可控
        let mut gate = FadeGate::new(1000);
        assert!(gate.silent());
        let mut data = vec![1.0; 24];
        gate.apply(&mut data);
        let expected = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9];
        for (actual, expect) in data[..10].iter().zip(expected.iter()) {
            assert!((actual - expect).abs() < 1e-5, "{actual} vs {expect}");
        }
        assert_eq!(data[10..], [1.0; 14], "到达满增益后本块内直通");
        // 满增益后 apply 直通（不再改变样本），零开销
        let snapshot = data.clone();
        gate.apply(&mut data);
        assert_eq!(data, snapshot);
        // 满增益后从单位信号淡出
        for sample in data.iter_mut() {
            *sample = 1.0;
        }
        gate.fade_out(&mut data);
        let fade = [0.9, 0.8, 0.7, 0.6, 0.5, 0.4];
        for (actual, expect) in data[..6].iter().zip(fade.iter()) {
            assert!((actual - expect).abs() < 1e-5, "{actual} vs {expect}");
        }
        assert!(gate.silent());
        assert_eq!(data[10..], [0.0; 14], "淡出末段必须归零");
        gate.reset();
        assert!(gate.silent());
    }

    #[test]
    fn pause_fade_pulls_residual_data_to_silence_before_muting() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        for _ in 0..80_000 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960]; // 20ms 块（独占典型值）
        // 预热 40 块使淡入闸达到满增益（480 样本后即满）
        for _ in 0..40 {
            render(&mut samples);
        }
        assert!((samples[959] - 0.4).abs() < 1e-6, "满增益后应直通：{}", samples[959]);
        // 暂停（真实 Pause 同时置 playing=false）：挂起淡出
        shared.pause_fade.store(true, Ordering::Release);
        shared.playing.store(false, Ordering::Release);
        render(&mut samples);
        assert!(samples[0] < 0.4, "淡出块起样本应低于满增益：{}", samples[0]);
        assert_eq!(*samples.last().unwrap(), 0.0, "淡出块末样本必须归零");
        assert!(!shared.pause_fade.load(Ordering::Acquire), "淡出完成后应清除挂起");
        // 暂停后的块全零
        render(&mut samples);
        assert_eq!(samples, [0.0; 960]);
    }

    #[test]
    fn track_switch_fades_out_residual_then_fades_in_new_data() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        for _ in 0..80_000 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960];
        for _ in 0..40 {
            render(&mut samples);
        }
        // 切歌（load_track 序列）：挂起淡出 + flush 一起到达
        shared.pause_fade.store(true, Ordering::Release);
        shared.reset_frames.store(0, Ordering::Relaxed);
        shared.reset_pending.store(true, Ordering::Relaxed);
        shared.flush.store(true, Ordering::Release);
        render(&mut samples);
        assert_eq!(*samples.last().unwrap(), 0.0, "旧曲目末块必须淡出到零");
        render(&mut samples);
        assert_eq!(samples, [0.0; 960], "flush 块为静音");
        assert_eq!(shared.consumed_frames.load(Ordering::Relaxed), 0, "位置已重置");
        // 新曲目数据流入：从静音淡入，无爆音
        for _ in 0..4096 {
            producer.push(0.5).unwrap();
        }
        render(&mut samples);
        assert_eq!(samples[0], 0.0, "新曲目首样本必须从静音开始");
        assert!(samples[1] > 0.0 && samples[1] < 0.4);
    }

    #[test]
    fn underrun_gap_resumes_with_fade_in() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        // 恰好供满 40 块（每块 480 帧）：第 41 块数据耗尽
        for _ in 0..38_400 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960];
        for _ in 0..40 {
            render(&mut samples);
        }
        // 数据耗尽：欠载块静音并重置增益
        render(&mut samples);
        assert_eq!(samples, [0.0; 960]);
        // 数据恢复：从静音淡入而非幅度跳变
        for _ in 0..4096 {
            producer.push(0.5).unwrap();
        }
        render(&mut samples);
        assert_eq!(samples[0], 0.0, "欠载恢复必须从静音淡入");
        assert!(samples[1] > 0.0 && samples[1] < 0.4);
    }

    #[test]
    fn pause_arms_fade_and_resume_cancels_it() {
        let mut engine = engine();
        let track = playable_wav("fade");
        engine.load_track(track.clone(), 0);
        engine.playing = true;
        assert!(engine.shared.pause_fade.load(Ordering::Acquire), "load_track 应挂起淡出");
        engine.handle_command(EngineCommand::Pause);
        assert!(engine.shared.pause_fade.load(Ordering::Acquire));
        assert!(!engine.shared.playing.load(Ordering::Relaxed));
        engine.handle_command(EngineCommand::Resume);
        assert!(!engine.shared.pause_fade.load(Ordering::Acquire), "快速恢复应取消淡出");
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn keep_awake_follows_playback_and_experience_owners() {
        let mut e = engine();
        assert!(!e.keep_awake_wanted(), "空闲不阻止休眠");
        let track = playable_wav("awake");
        e.load_track(track.clone(), 0);
        e.playing = true;
        assert!(e.keep_awake_wanted(), "播放时阻止休眠");
        e.playing = false;
        assert!(!e.keep_awake_wanted());
        // MV/试听占用音频期间即使引擎暂停也保持唤醒
        e.experience.owners.insert("MV:test".into());
        assert!(e.keep_awake_wanted(), "MV 播放时阻止休眠");
        std::fs::remove_file(track.path).unwrap();
    }

    #[test]
    fn hotplug_unplug_arms_fallback_and_replug_restores_original_config() {
        let mut engine = engine();
        // 打开语义：默认设备共享可开；用户耳机独占/共享均可开；其他设备独占失败
        engine.output_opener = Some(|_, device, exclusive, _, rate, _| {
            let resolved = match device {
                Some("missing") => None,
                other => other.or(Some("default out")),
            };
            let fail = exclusive && device != Some("蓝牙耳机");
            DeviceSession::simulated(resolved, fail, false, rate)
        });
        engine.preferred_device = Some("蓝牙耳机".into());
        engine.exclusive = true;
        // 拔掉用户设备：记住原配置并切回系统默认（共享）
        engine.arm_hotplug_fallback_if_needed(true);
        assert_eq!(
            engine.hotplug_fallback.clone().map(|c| c.device),
            Some(Some("蓝牙耳机".into()))
        );
        assert!(engine.hotplug_fallback.as_ref().is_some_and(|c| c.exclusive));
        assert_eq!(engine.preferred_device, None);
        assert!(!engine.exclusive);
        // 兜底已挂起时重复触发不覆盖
        engine.arm_hotplug_fallback_if_needed(true);
        assert!(engine.hotplug_fallback.is_some());
        // 设备未插回：不恢复
        assert!(!engine.try_hotplug_restore(&|name| name != "蓝牙耳机"));
        assert_eq!(engine.preferred_device, None);
        // 插回：恢复原设备与独占设置
        assert!(engine.try_hotplug_restore(&|name| name == "蓝牙耳机"));
        assert_eq!(engine.preferred_device.as_deref(), Some("蓝牙耳机"));
        assert!(engine.exclusive);
        assert!(engine.hotplug_fallback.is_none());
        assert_eq!(engine.device_name.as_deref(), Some("蓝牙耳机"));
        assert!(engine
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("已恢复原输出设备")));
    }

    #[test]
    fn manual_output_switch_exits_hotplug_fallback_mode() {
        let mut engine = engine();
        engine.output_opener = Some(simulated_output);
        engine.hotplug_fallback = Some(OutputConfig {
            device: Some("蓝牙耳机".into()),
            exclusive: true,
        });
        engine.preferred_device = None;
        engine.exclusive = false;
        engine
            .apply_output_config(
                Some("speakers".into()),
                false,
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap();
        assert!(engine.hotplug_fallback.is_none(), "手动切换应退出兜底模式");
        assert_eq!(engine.preferred_device.as_deref(), Some("speakers"));
    }

    #[test]
    fn replay_gain_scales_output_gain_and_respects_toggle() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(131072);
        let (spectrum, _receiver) = RingBuffer::new(256);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        shared.playing.store(true, Ordering::Release);
        for _ in 0..16_384 {
            producer.push(0.5).unwrap();
        }
        let mut samples = [0f32; 960];
        for _ in 0..3 {
            render(&mut samples);
        }
        assert!((samples[959] - 0.4).abs() < 1e-6, "无 RG 时原始增益：{}", samples[959]);
        // RG 系数 0.5（约 -6 dB）
        shared.replay_gain.store(0.5f32.to_bits(), Ordering::Relaxed);
        render(&mut samples);
        assert!((samples[959] - 0.2).abs() < 1e-6, "RG 应缩放输出：{}", samples[959]);
        // 关闭响度均衡：恢复原始增益
        shared.replay_gain_enabled.store(false, Ordering::Release);
        render(&mut samples);
        assert!((samples[959] - 0.4).abs() < 1e-6, "关闭 RG 后应直通：{}", samples[959]);
    }

    #[test]
    fn replay_gain_factor_combines_tag_gain_and_peak_ceiling() {
        let mut engine = engine();
        let track = playable_wav("rg");
        let mut tagged = track.clone();
        tagged.replay_gain_db = Some(-6.0);
        tagged.replay_gain_peak = Some(0.5);
        engine.load_track(tagged, 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        let expected = 10f64.powf(-6.0 / 20.0) as f32;
        assert!(
            (factor - expected).abs() < 1e-4,
            "峰值上限 +6dB 不收紧 -6dB 增益：{factor} vs {expected}"
        );
        // +9 dB 增益、峰值 0.5（防削波上限 ≈ +6.02 dB）：取较小者
        let mut loud = track.clone();
        loud.replay_gain_db = Some(9.0);
        loud.replay_gain_peak = Some(0.5);
        engine.load_track(loud, 0);
        let factor = f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed));
        assert!((factor - 2.0).abs() < 1e-3, "峰值上限应生效：{factor}");
        // 开关关闭：不再均衡
        engine
            .shared
            .replay_gain_enabled
            .store(false, Ordering::Release);
        let mut plain = track.clone();
        plain.replay_gain_db = Some(-6.0);
        engine.load_track(plain, 0);
        assert_eq!(
            f32::from_bits(engine.shared.replay_gain.load(Ordering::Relaxed)),
            1.0
        );
        std::fs::remove_file(track.path).unwrap();
    }

    pub(super) fn engine() -> Engine {
        let db = Db::open(
            &std::env::temp_dir().join(format!("sonora-engine-{}.redb", util::new_id())),
        )
        .unwrap();
        let (producer, _consumer, _spec_producer, _spec_consumer) = make_rings(OUT_RATE);
        Engine {
            experience: Default::default(),
            listening: None,
            current_needs_count: false,
            incoming_counted: false,
            state_events: None,
            state_revision: 0,
            db: Arc::new(db),
            shared: Arc::new(Shared::new()),
            state_ref: Arc::new(Mutex::new(PlayerState::default())),
            producer,
            device_name: Some("test output".into()),
            current: None,
            pipeline: None,
            incoming: None,
            fade_total: 0,
            fade_done: 0,
            queue: vec![],
            queue_index: 0,
            mode: "sequential".into(),
            volume: 0.8,
            muted: false,
            speed: 1.0,
            eq: [0.0; 10],
            eq_enabled: true,
            crossfade_ms: 0,
            gapless: true,
            ab_loop: None,
            sleep_deadline: None,
            sleep_pause_at: None,
            duration_ms: 0,
            notice: None,
            playing: false,
            frames_played: 0,
            consecutive_failures: 0,
            last_state_emit: Instant::now(),
            state_dirty: true,
            output_session: None,
            preferred_device: None,
            exclusive: false,
            exclusive_preferred: false,
            observed_playing: false,
            reacquire_pending: false,
            exclusive_pause_since: None,
            out_rate: OUT_RATE,
            source_rate: OUT_RATE,
            hotplug_fallback: None,
            output_error_tx: channel().0,
            pending_output: None,
            exclusive_retry: None,
            exclusive_failure: None,
            known_endpoints: None,
            pending_new_device: None,
            device_memory: Default::default(),
            persist_output_device: None,
            resume_after_reconnect: false,
            device_signal: Default::default(),
            reconnect_exclude: None,
            open_failure: None,
            shunned_endpoint: None,
            output_opener: None,
        }
    }
    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }
    #[test]
    fn cover_change_survives_state_publication_without_restarting_playback() {
        let mut engine = engine();
        engine.current = Some(Track {
            id: "artwork".into(),
            ..Default::default()
        });
        engine.queue = ids(&["artwork", "other"]);
        engine.duration_ms = 30_000;
        engine
            .shared
            .consumed_frames
            .store(48_000, Ordering::Relaxed);
        let before = engine.build_state();
        engine.handle_command(EngineCommand::UpdateCover {
            id: "other".into(),
            path: Some("wrong.jpg".into()),
        });
        assert!(engine.current.as_ref().unwrap().cover_path.is_none());
        engine.handle_command(EngineCommand::UpdateCover {
            id: "artwork".into(),
            path: Some("chosen.jpg".into()),
        });
        for _ in 0..2 {
            engine.emit_state();
            let state = engine.state_ref.lock().unwrap();
            assert_eq!(
                state.track.as_ref().unwrap().cover_path.as_deref(),
                Some("chosen.jpg")
            );
            assert_eq!(state.position_ms, before.position_ms);
            assert_eq!(state.playing, before.playing);
            assert_eq!(state.queue, before.queue);
        }
    }
    #[test]
    fn paused_callback_applies_latest_seek_before_resume_and_discards_old_samples() {
        let shared = Arc::new(Shared::new());
        let (mut producer, consumer) = RingBuffer::new(64);
        let (spectrum, _receiver) = RingBuffer::new(64);
        let mut render = build_renderer(Box::new(RingIo::new(consumer, spectrum, shared.clone())));
        shared.eq_enabled.store(false, Ordering::Relaxed);
        producer.push(0.9).unwrap();
        producer.push(-0.9).unwrap();
        for target in [48_000, 96_000] {
            shared.reset_frames.store(target, Ordering::Relaxed);
            shared.reset_pending.store(true, Ordering::Relaxed);
            shared.flush.store(true, Ordering::Release);
        }
        let mut samples = [1.0; 4];
        render(&mut samples);
        assert_eq!(samples, [0.0; 4]);
        assert_eq!(shared.consumed_frames.load(Ordering::Relaxed), 96_000);
        assert!(!shared.reset_pending.load(Ordering::Relaxed));
        assert!(!shared.flushing.load(Ordering::Relaxed));
        producer.push(0.2).unwrap();
        producer.push(0.4).unwrap();
        shared.playing.store(true, Ordering::Release);
        render(&mut samples);
        // 恢复播放的首块从静音淡入：首样本为 0，其后按斜坡爬升，缺帧仍补零
        assert_eq!(samples[0], 0.0);
        assert!(samples[1] > 0.0 && samples[1] < 0.4);
        assert_eq!(samples[2..], [0.0, 0.0]);
        // The missing frame is rendered as silence, not counted as music progress.
        assert_eq!(shared.consumed_frames.load(Ordering::Relaxed), 96_001);
    }
    #[test]
    fn pending_seek_snapshot_reports_target_even_before_output_callback() {
        let mut engine = engine();
        engine.current = Some(Track::default());
        engine.duration_ms = 100_000;
        engine
            .shared
            .consumed_frames
            .store(48_000, Ordering::Relaxed);
        engine.request_reset(480_000);
        assert_eq!(engine.build_state().position_ms, 10_000);
        engine.shared.reset_pending.store(false, Ordering::Release);
        engine
            .shared
            .consumed_frames
            .store(480_000, Ordering::Relaxed);
        assert_eq!(engine.build_state().position_ms, 10_000);
    }
    #[test]
    fn enqueue_survives_successive_engine_state_publications() {
        let mut engine = engine();
        engine.queue = ids(&["a", "b"]);
        engine.handle_command(EngineCommand::Enqueue {
            ids: ids(&["c"]),
            next: false,
        });
        engine.emit_state();
        engine.emit_state();
        assert_eq!(
            engine.state_ref.lock().unwrap().queue,
            ids(&["a", "b", "c"])
        );
        engine.handle_command(EngineCommand::Enqueue {
            ids: ids(&["x", "y"]),
            next: true,
        });
        engine.emit_state();
        assert_eq!(
            engine.state_ref.lock().unwrap().queue,
            ids(&["a", "x", "y", "b", "c"])
        );
    }
    #[test]
    fn removing_duplicate_occurrence_preserves_current_then_clear_keeps_it() {
        let mut engine = engine();
        engine.queue = ids(&["a", "a", "b"]);
        engine.queue_index = 1;
        engine.current = Some(Track {
            id: "a".into(),
            ..Track::default()
        });
        engine.handle_command(EngineCommand::QueueRemove(1));
        assert_eq!(engine.queue.len(), 3);
        engine.handle_command(EngineCommand::QueueRemove(0));
        assert_eq!(engine.queue, ids(&["a", "b"]));
        assert_eq!(engine.queue_index, 0);
        engine.handle_command(EngineCommand::QueueClearUpcoming);
        assert_eq!(engine.queue, ids(&["a"]));
    }
    #[test]
    fn failed_load_never_publishes_playing_or_records_a_play() {
        let mut engine = engine();
        let track = Track {
            id: "missing".into(),
            path: "Z:/nonexistent-sonora-test.wav".into(),
            supported: true,
            ..Track::default()
        };
        engine.handle_command(EngineCommand::Play {
            track: Box::new(track),
            queue: ids(&["missing"]),
            index: 0,
            start_ms: 0,
        });
        engine.emit_state();
        let state = engine.state_ref.lock().unwrap();
        assert!(!state.playing);
        assert!(state.notice.is_some());
        assert_eq!(engine.db.stats("missing").unwrap().play_count, 0);
    }
    fn playable_wav(name: &str) -> Track {
        playable_wav_duration(name, 1000)
    }
    pub(super) fn playable_wav_duration(name: &str, duration_ms: u64) -> Track {
        let path = std::env::temp_dir().join(format!("sonora-count-{}-{name}.wav", util::new_id()));
        let frames = (duration_ms * 48) as usize;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&48000u32.to_le_bytes());
        bytes.extend_from_slice(&192000u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
        for i in 0..frames {
            let sample =
                ((i as f64 / 48000.0 * 440.0 * std::f64::consts::TAU).sin() * 10000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        Track {
            id: name.into(),
            path: path.to_string_lossy().into_owned(),
            duration_ms,
            supported: true,
            ..Default::default()
        }
    }
    #[test]
    fn decoded_play_counts_once_and_pause_seek_resume_do_not_count_again() {
        let mut engine = engine();
        let track = playable_wav("first");
        engine.db.upsert_track(&track).unwrap();
        engine.load_track(track, 0);
        assert_eq!(engine.db.stats("first").unwrap().play_count, 0);
        engine.fill_ring();
        assert_eq!(engine.db.stats("first").unwrap().play_count, 1);
        engine.handle_command(EngineCommand::Pause);
        engine.handle_command(EngineCommand::Resume);
        engine.do_seek(200).unwrap();
        engine.fill_ring();
        assert_eq!(engine.db.stats("first").unwrap().play_count, 1);
    }
    #[test]
    fn crossfade_incoming_counts_only_when_decoded_data_enters_buffer() {
        let mut engine = engine();
        let first = playable_wav("outgoing");
        let next = playable_wav("incoming");
        engine.load_track(first, 0);
        engine.incoming = Some((
            next.clone(),
            TrackPipeline::open(PathBuf::from(&next.path).as_path(), OUT_RATE, 1.0).unwrap(),
        ));
        engine.fade_total = 4800;
        assert_eq!(engine.db.stats("incoming").unwrap().play_count, 0);
        engine.fill_ring();
        assert_eq!(engine.db.stats("incoming").unwrap().play_count, 1);
        engine.fill_ring();
        assert_eq!(engine.db.stats("incoming").unwrap().play_count, 1);
        assert_eq!(engine.db.stats("outgoing").unwrap().play_count, 1);
    }
    #[test]
    fn manual_repeat_one_next_and_previous_start_playback_from_paused() {
        let mut e = engine();
        let a = playable_wav("a");
        let b = playable_wav("b");
        e.db.upsert_track(&a).unwrap();
        e.db.upsert_track(&b).unwrap();
        e.queue = ids(&["a", "b"]);
        e.load_track(a, 0);
        e.mode = "repeat-one".into();
        e.handle_command(EngineCommand::Next);
        assert_eq!(e.current.as_ref().unwrap().id, "b");
        assert!(e.playing);
        assert_eq!(e.build_state().position_ms, 0);
        e.handle_command(EngineCommand::Pause);
        e.handle_command(EngineCommand::Prev);
        assert_eq!(e.current.as_ref().unwrap().id, "a");
        assert!(e.playing);
        assert_eq!(e.build_state().position_ms, 0);
        e.advance(true);
        assert_eq!(e.current.as_ref().unwrap().id, "a");
        assert!(e.playing);
    }
    #[test]
    fn natural_failures_skip_more_than_five_tracks_and_end_retains_last() {
        let mut e = engine();
        let a = playable_wav("a");
        let b = playable_wav("b");
        e.db.upsert_track(&a).unwrap();
        e.db.upsert_track(&b).unwrap();
        e.queue = ids(&["a", "bad1", "bad2", "bad3", "bad4", "bad5", "bad6", "b"]);
        e.load_track(a, 0);
        e.advance(true);
        assert_eq!(e.current.as_ref().unwrap().id, "b");
        assert!(e.playing);
        e.advance(true);
        let st = e.build_state();
        assert!(!st.playing);
        assert_eq!(st.status, "ended");
        assert_eq!(st.track.unwrap().id, "b");
        assert_eq!(st.position_ms, 1000);
    }
    #[test]
    fn queue_undo_restores_duplicates_without_overwriting_new_additions_or_progress() {
        let mut e = engine();
        e.queue = ids(&["old", "same", "same", "tail"]);
        e.queue_index = 0;
        e.current = Some(Track {
            id: "old".into(),
            duration_ms: 50_000,
            ..Default::default()
        });
        e.duration_ms = 50_000;
        e.experience.book.sync(&e.queue);
        let keys = e.experience.book.keys[1..3].to_vec();
        e.experience_action("remove", keys.clone(), None, None)
            .unwrap();
        e.handle_command(EngineCommand::Enqueue {
            ids: ids(&["new"]),
            next: true,
        });
        e.queue_index = 1;
        e.current = Some(Track {
            id: "new".into(),
            ..Default::default()
        });
        e.request_reset(480_000);
        e.experience_action("undo", vec![], None, None).unwrap();
        assert_eq!(e.queue, ids(&["old", "new", "same", "same", "tail"]));
        assert_eq!(e.queue_index, 1);
        assert_eq!(e.build_state().position_ms, 10_000);
        assert_eq!(&e.experience.book.keys[2..4], &keys);
        e.experience_action("clear", vec![], None, None).unwrap();
        assert_eq!(e.queue, ids(&["new"]));
        assert_eq!(e.queue_index, 0);
        assert_eq!(e.build_state().position_ms, 10_000);
        e.experience_action("undo", vec![], None, None).unwrap();
        assert_eq!(e.queue, ids(&["old", "new", "same", "same", "tail"]));
    }
    #[test]
    fn restore_keeps_exact_occurrences_history_position_and_does_not_play_or_count() {
        let mut e = engine();
        let a = playable_wav("restore");
        e.db.upsert_track(&a).unwrap();
        e.queue = ids(&["restore", "restore", "gone"]);
        e.queue_index = 1;
        e.current = Some(a);
        e.duration_ms = 1000;
        e.experience.book.sync(&e.queue);
        e.experience.book.remember(0);
        e.mode = "shuffle".into();
        e.request_reset(24_000);
        e.experience.session_ready = true;
        e.save_session();
        let keys = e.experience.book.keys.clone();
        let history = e.experience.book.history.clone();
        e.queue.clear();
        e.current = None;
        e.restore_session();
        let st = e.build_state();
        assert_eq!(st.queue, ids(&["restore", "restore", "gone"]));
        assert_eq!(st.queue_keys, keys);
        assert_eq!(st.queue_index, 1);
        assert_eq!(st.position_ms, 500);
        assert!(!st.playing);
        assert!(e.pipeline.is_none());
        assert_eq!(e.experience.book.history, history);
        assert_eq!(e.db.stats("restore").unwrap().play_count, 0);
    }
    #[test]
    fn shuffle_preload_is_stable_and_history_is_actual_occurrence() {
        let mut e = engine();
        for name in ["a", "b", "c", "d"] {
            e.db.upsert_track(&playable_wav(name)).unwrap();
        }
        e.queue = ids(&["a", "b", "a", "c", "d"]);
        e.load_track(e.track_by_id("a").unwrap(), 0);
        e.handle_command(EngineCommand::SetMode("shuffle".into()));
        let keys = e.experience.book.keys.clone();
        let mut played = vec![keys[0].clone()];
        for i in 1..5 {
            assert_eq!(e.peek_next_index(), Some(i));
            assert_eq!(e.peek_next_index(), Some(i));
            e.advance(true);
            played.push(e.experience.book.keys[e.queue_index].clone());
        }
        assert_eq!(played, keys);
        assert_eq!(
            played
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            5
        );
        e.manual_prev();
        assert_eq!(e.experience.book.keys[e.queue_index], keys[3]);
        let arranged = e.queue.clone();
        e.handle_command(EngineCommand::SetMode("sequential".into()));
        assert_eq!(e.queue, arranged);
    }
    #[test]
    fn speed_anchor_zero_ab_stop_conditions_and_missing_output_are_consistent() {
        let mut e = engine();
        let a = playable_wav("tools");
        e.queue = ids(&["tools"]);
        e.load_track(a, 400);
        e.handle_command(EngineCommand::SetSpeed(2.0));
        assert_eq!(e.build_state().position_ms, 400);
        e.handle_command(EngineCommand::SetAbLoop(Some((0, 800))));
        assert_eq!(e.ab_loop, Some((0, 800)));
        e.handle_command(EngineCommand::Seek(900));
        assert!(e.ab_loop.is_none());
        e.handle_command(EngineCommand::SetAbLoop(Some((0, 800))));
        e.experience_action("stop-current", vec![], None, None)
            .unwrap();
        assert!(e.ab_loop.is_none());
        e.mode = "repeat-one".into();
        e.advance(true);
        assert_eq!(e.build_state().status, "ended");
        e.device_name = None;
        e.handle_command(EngineCommand::Resume);
        assert!(!e.playing);
        assert_eq!(e.build_state().position_ms, 1000);
        e.handle_command(EngineCommand::SetVolume(0.3));
        e.handle_command(EngineCommand::SetMuted(true));
        e.handle_command(EngineCommand::SetVolume(0.4));
        assert!(!e.muted);
        e.handle_command(EngineCommand::SetVolume(0.0));
        e.handle_command(EngineCommand::SetMuted(false));
        assert_eq!(e.volume, 0.4);
    }
}
