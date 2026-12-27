//! 音频引擎：解码线程（生产者）+ cpal 输出回调（消费者）。
//!
//! 数据流：TrackPipeline（解码/重采样/变速） -> SPSC 环形缓冲 -> 输出回调（EQ/音量/AB 循环）
//! 引擎线程负责：命令处理、曲目队列与播放模式、交叉淡入混音、睡眠定时、状态广播。
//! 无输出设备时暂停并保留位置；虚拟消费线程只用于释放待重置的缓冲。

pub(in crate::audio) use render::{build_renderer, make_rings, normalize_source_rate};

mod experience;
mod playlist;
mod render;
mod run;
mod session;
mod state;
mod transport;
mod transition;

#[cfg(test)]
mod transition_tests;

#[cfg(test)]
mod tests;

use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rtrb::Producer;
use tauri::{AppHandle, Emitter};

use crate::audio::device_session::DeviceSession;
use crate::audio::format::SpeakerLayout;
use crate::audio::shared;
use crate::audio::{desktop_interval_ms, keep_awake, output, output_stats, DesktopRateGate, Shared, OUT_RATE};
use crate::audio::pipeline::TrackPipeline;
use crate::db::Db;
use crate::models::{PlayerState, Track};

use crate::audio::{device_memory, device_notify, listening, state_delivery};

/// 环形缓冲容量（秒）
const RING_SECONDS: usize = 4;
/// 单次填充上限（帧）
pub(super) const FILL_CHUNK: usize = 8192;
/// 状态广播间隔
const STATE_INTERVAL: Duration = Duration::from_millis(250);
/// 块边界淡入淡出时长（毫秒）：切歌、暂停恢复、seek 与欠载恢复时把增益拉到
/// 0/1，避免波形在任意幅度处被截断产生爆音
const FADE_MS: u32 = 10;
/// 蓝牙设备独占失败回退共享时的统一提示。
const BLUETOOTH_SHARED_FALLBACK: &str =
    "蓝牙设备通常仅支持固定采样率，独占模式可能失败。已自动切换至共享模式，音频播放不受影响。";
/// 检测到其他应用正在播放时落共享的统一提示。
const OTHER_STREAMS_FALLBACK: &str = "检测到其他应用正在播放，已使用共享模式，避免其被独占静音。";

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
    /// 默认应用直开的临时曲目：只在引擎内存里，不写库、不进收听统计。
    PlayEphemeral {
        track: Box<Track>,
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
    /// 切换卷积校正（None = 关闭）；由设置页的文件选择/清除触发。
    SetFir(Option<Arc<crate::audio::fir::FirSource>>),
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

/// 运行态独占失败记录：只用于状态展示，绝不写回用户设置。
/// 失败后落共享并保持，直到下一个边界（用户切换/设备重连/重启）才重试。
#[derive(Clone, Debug)]
struct ExclusiveFailure {
    #[allow(dead_code)]
    transport: &'static str,
    #[allow(dead_code)]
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

/// 引擎线程内部状态
pub(super) struct Engine {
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
    /// 主循环观测到的播放状态（供状态一致性判断，不再用于触发模式切换）。
    observed_playing: bool,
    /// 当前输出会话的采样率（独占时可能等于源采样率）。
    out_rate: u32,
    /// 当前输出会话的声道布局（环形缓冲的交错帧长由它决定）。
    out_layout: SpeakerLayout,
    /// 已启用的卷积校正源（文件原始系数）；None = 未启用。
    fir_source: Option<Arc<crate::audio::fir::FirSource>>,
    /// 按 `out_rate` 导出的系数缓存，采样率变化时重新导出。
    fir_coeffs: Option<(u32, Arc<crate::audio::fir::FirCoeffs>)>,
    /// 当前曲目的源采样率；切换曲目/输出模式时作为独占协商目标。
    source_rate: u32,
    /// 热插拔兜底：用户设备被拔掉时记住的原配置（运行期有效，不写设置）。
    /// Some 表示当前在系统默认设备上兜底；用户手动切换输出时清除。
    hotplug_fallback: Option<OutputConfig>,
    output_error_tx: Sender<output::OutputError>,
    pending_output: Option<(Arc<std::sync::atomic::AtomicBool>, OutputConfig)>,
    /// 最近一次独占失败的运行态记录（不写设置）：只供状态展示。
    exclusive_failure: Option<ExclusiveFailure>,
    /// 引擎可见的渲染端点集合（端点 ID）。首轮建立基线，之后每轮 diff 出新增设备。
    known_endpoints: Option<std::collections::HashSet<String>>,
    /// 新接入设备的自动接管任务：宽限期内按巡检节拍重试，超时放弃。
    pending_new_device: Option<PendingNewDevice>,
    /// 按设备友好名记忆用户手动选择（持久化在 device_memory 设置键）。
    device_memory: device_memory::DeviceMemory,
    /// 自动接管成功后把设备写回设置并广播；测试注入 None 跳过持久化。
    persist_output_device: Option<Arc<dyn Fn(Option<String>) -> Result<(), String> + Send + Sync>>,
    /// 输出设备变化后自动套用/恢复设备曲线：落盘并广播；测试注入 None 跳过持久化。
    persist_eq: Option<Arc<dyn Fn(&str, [f64; 10], Option<String>) -> Result<(), String> + Send + Sync>>,
    /// 最近一次做过 EQ 自动匹配判断的输出设备；临时丢流（device_name 变 None）不更新，
    /// 重连回同一设备不重复套用，只有真正换设备才重新判断。
    eq_device: Option<String>,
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
    SpeakerLayout,
) -> (Producer<f32>, DeviceSession, Option<String>);

#[cfg(not(test))]
type SessionOpener = fn(
    Arc<Shared>,
    Option<&str>,
    bool,
    Sender<output::OutputError>,
    u32,
    Option<&str>,
    SpeakerLayout,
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
    shared.channel_mapping.store(
        crate::audio::format::MappingPolicy::from_setting(&initial.channel_mapping).as_u8(),
        Ordering::Relaxed,
    );
    shared.exclusive_auto_switch_disabled.store(
        initial.disable_exclusive_auto_switch,
        Ordering::Relaxed,
    );
    let device_memory = device_memory::DeviceMemory::load(&db);
    desktop_rate.set_interval_ms(desktop_interval_ms(&initial.desktop_lyrics));
    shared
        .replay_gain_enabled
        .store(initial.replay_gain, Ordering::Release);
    // 设备变更通知：系统端点事件即时唤醒巡检（安装失败则退回 2 秒轮询）。
    let (_device_notify, device_signal) = device_notify::install();
    // 启动时的目标布局：立体声。多声道直达要按「设备原生布局 + 源布局」逐曲
    // 协商（见 0.6.0-c 后续步骤），当前先让环形缓冲/回调/管线都按布局工作。
    let startup_layout = SpeakerLayout::Stereo;
    let (mut producer, mut session, mut output_notice) = DeviceSession::open(
        shared.clone(),
        preferred_device.as_deref(),
        exclusive,
        output_error_tx.clone(),
        OUT_RATE,
        None,
        startup_layout,
    );
    // 独占启动失败的回退只影响运行态：意图（exclusive_preferred）与设置都不动，
    // 恢复播放/设备事件/退避探测会自动重试独占，不再把共享写回设置。
    let mut startup_exclusive_failure = None;
    let auto_switch_disabled = initial.disable_exclusive_auto_switch;
    if exclusive && session.name.is_none() && !auto_switch_disabled {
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
            SpeakerLayout::Stereo,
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
    } else if exclusive && session.name.is_none() {
        // 强制独占：独占打不开时保持独占配置，绝不静默落到系统共享通道。
        output_notice = Some(
            "独占输出不可用；已开启“禁止自动切换到共享模式”，不会走系统通道。请关闭占用音频的其他程序，或在设置中关闭该开关。"
                .into(),
        );
    }
    let device_name = session.name.clone();
    let initial_rate = session.rate;
    // 会话实际生效的布局以打开结果为准（共享模式强制立体声）。
    let layout = session.layout;
    // 卷积校正：启动按设置加载一次；失败只提示不阻断播放（文件可能被移走）。
    let mut fir_source = None;
    let mut fir_error = None;
    if initial.fir_enabled && !initial.fir_path.trim().is_empty() {
        match crate::audio::fir::FirSource::load(std::path::Path::new(initial.fir_path.trim())) {
            Ok(source) => fir_source = Some(Arc::new(source)),
            Err(error) => fir_error = Some(format!("卷积校正未加载：{error}")),
        }
    }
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
    // 输出设备变化后自动套用/恢复 EQ：写回设置并广播，前端据此同步滑杆、下拉与设备页。
    let persist_eq: Arc<dyn Fn(&str, [f64; 10], Option<String>) -> Result<(), String> + Send + Sync> = {
        let db = db.clone();
        let settings_lock = settings_lock.clone();
        let app = app.clone();
        Arc::new(move |device, gains, active_eq| {
            let _guard = settings_lock.lock().map_err(|e| e.to_string())?;
            let mut latest = crate::state::Settings::load(&db);
            latest.select_eq(gains, active_eq);
            let profile = latest
                .active_eq
                .as_deref()
                .and_then(|id| crate::eq_profiles::resolve(id, &latest.eq_profiles))
                .map(|profile| profile.name.clone());
            let restored = !latest.on_device_curve();
            db.set_setting(
                "app_settings",
                &serde_json::to_string(&latest).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            let _ = app.emit(
                "settings-updated",
                serde_json::json!({
                    "patch": {"eq": latest.eq, "active_eq": latest.active_eq, "eq_restore": latest.eq_restore},
                    "settings": latest,
                    "eq_auto_match": {"device": device, "profile": profile, "restored": restored},
                }),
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
        notice: output_notice.or(fir_error),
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
        out_rate: initial_rate,
        out_layout: layout,
        fir_source,
        fir_coeffs: None,
        source_rate: OUT_RATE,
        hotplug_fallback: None,
        output_error_tx,
        pending_output: None,
        exclusive_failure: startup_exclusive_failure
            .map(|(transport, reason)| ExclusiveFailure { transport, reason }),
        known_endpoints: None,
        pending_new_device: None,
        device_memory,
        persist_output_device: Some(persist_output_device),
        persist_eq: Some(persist_eq),
        // 启动时也判断一次：上次用的设备这次不在（落到别的输出）时按当前设备套用。
        eq_device: None,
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

