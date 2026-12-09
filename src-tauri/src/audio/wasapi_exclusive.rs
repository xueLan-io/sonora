//! Event-driven exclusive transport, negotiated independently from the renderer.
use super::{
    ExclusiveOptions, OutputApartment, OutputError, OutputHandle, OutputStream, OUT_SAMPLE_RATE,
};
use crate::audio::{
    format::SpeakerLayout,
    output_stats::OutputStats,
    pcm_format::{pack, PcmFormat},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, Sender},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{w, GUID, Interface, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, HANDLE, S_OK, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::Endpoints::IAudioMeterInformation,
        Media::Audio::{
            IAudioClient, IAudioRenderClient, IAudioSessionControl2,
            IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
            PKEY_AudioEngine_DeviceFormat, AudioSessionStateActive, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED,
            AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_DEVICE_IN_USE,
            AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED, AUDCLNT_E_SERVICE_NOT_RUNNING,
            AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, WAVEFORMATEX,
            WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
        },
        System::{
            Com::{
                CoCreateInstance,
                StructuredStorage::{PropVariantClear, PropVariantToBuffer},
                CLSCTX_ALL, STGM_READ,
            },
            Threading::{
                AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
                AvSetMmThreadPriority, CreateEventW, WaitForSingleObject, AVRT_PRIORITY_HIGH,
            },
        },
    },
};
const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

pub struct ExclusiveStream {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for ExclusiveStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct Mmcss(HANDLE);
impl Drop for Mmcss {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}
struct Running<'a>(&'a IAudioClient);
impl Drop for Running<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
        }
    }
}

pub fn open<F>(
    endpoint: String,
    name: String,
    render: F,
    errors: Sender<OutputError>,
    stats: Arc<OutputStats>,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    open_with_options(
        endpoint,
        name,
        render,
        errors,
        stats,
        ExclusiveOptions::default(),
    )
}
pub(super) fn open_with_options<F>(
    endpoint: String,
    name: String,
    render: F,
    errors: Sender<OutputError>,
    stats: Arc<OutputStats>,
    options: ExclusiveOptions,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let worker_stats = stats.clone();
    let layout = options.layout;
    let (ready, opened) = channel::<Result<u32, String>>();
    let worker = std::thread::Builder::new().name("wasapi-exclusive".into()).spawn(move || {
        let _apartment = OutputApartment::enter();
        let started = AtomicBool::new(false);
        let result = unsafe { run(&endpoint, render, &stopped, &ready, &started, &worker_stats, options) };
        if let Err(error) = result {
            if stopped.load(Ordering::Acquire) { return; }
            // 独占避让（其他应用正在播放）使用自有提示，不再叠加通用排障话术。
            let message = if error.contains(super::EXCLUSIVE_YIELD_MARKER) {
                error
            } else {
                format!("WASAPI 独占输出失败：{error}。请检查设备占用和 Windows 独占权限，或切回共享模式。")
            };
            worker_stats.fail(&message);
            if started.load(Ordering::Acquire) {
                let _ = errors.send(OutputError {session_id:worker_stats.id, message});
            } else { let _ = ready.send(Err(message)); }
        }
    }).map_err(|e| e.to_string())?;
    let mut stream = ExclusiveStream {
        stop,
        worker: Some(worker),
    };
    match opened.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(rate)) => Ok(OutputHandle {
            stream: OutputStream::Exclusive(stream, stats.clone()),
            device_name: name,
            sample_rate: rate,
            layout,
            stats,
        }),
        result => {
            stream.stop.store(true, Ordering::Release);
            // A stalled driver can only mutate its own diagnostics and checks
            // cancellation before Start, even after this handle has timed out.
            stream.worker.take();
            let message = match result {
                Ok(Err(e)) => e,
                _ => "WASAPI 独占初始化超时，请切回共享模式或检查设备".into(),
            };
            stats.fail(&message);
            Err(message)
        }
    }
}
fn wave(format: PcmFormat, rate: u32, layout: SpeakerLayout) -> WAVEFORMATEXTENSIBLE {
    let align = format.block_align(layout.channels()) as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: if format.extensible {
                0xfffe
            } else if format.float {
                3
            } else {
                1
            },
            nChannels: layout.channels(),
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(align),
            nBlockAlign: align,
            wBitsPerSample: format.container_bits,
            cbSize: if format.extensible { 22 } else { 0 },
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: format.valid_bits,
        },
        dwChannelMask: if format.extensible { layout.mask() } else { 0 },
        SubFormat: if format.float { FLOAT } else { PCM },
    }
}

/// 独占协商的（采样率, 位深布局）候选序列。
///
/// 首选采样率（Bit-Perfect 时即源采样率）排在最前；其后是引擎默认 48 kHz 与
/// 其他常见采样率，兼容只接受固定采样率的驱动（典型如蓝牙 A2DP 只开放
/// 44.1/48 kHz 16-bit）。同一位深布局先试 WAVEFORMATEXTENSIBLE 再试
/// WAVEFORMATEX——蓝牙驱动对两种结构的接受度不一致。
/// `pinned`（诊断探针）固定在 48 kHz 只测该格式。
fn candidate_rates(preferred: Option<u32>) -> Vec<u32> {
    const RATES: [u32; 6] = [48_000, 44_100, 96_000, 88_200, 192_000, 176_400];
    let mut rates = Vec::with_capacity(RATES.len() + 1);
    if let Some(rate) = preferred.filter(|rate| (8_000..=768_000).contains(rate)) {
        rates.push(rate);
    }
    for rate in RATES {
        if !rates.contains(&rate) {
            rates.push(rate);
        }
    }
    rates
}

fn candidate_formats(device_format: Option<PcmFormat>) -> Vec<PcmFormat> {
    let mut formats = Vec::new();
    if let Some(format) = device_format {
        formats.push(format);
    }
    for format in [
        PcmFormat::pcm(32, 24, true),
        PcmFormat {
            float: true,
            container_bits: 32,
            valid_bits: 32,
            extensible: true,
        },
        PcmFormat {
            float: true,
            container_bits: 32,
            valid_bits: 32,
            extensible: false,
        },
        PcmFormat::pcm(32, 32, true),
        PcmFormat::pcm(32, 32, false),
        PcmFormat::pcm(24, 24, true),
        PcmFormat::pcm(24, 24, false),
        PcmFormat::pcm(16, 16, true),
        PcmFormat::pcm(16, 16, false),
    ] {
        if !formats.contains(&format) {
            formats.push(format);
        }
    }
    formats
}

fn plan(
    pinned: Option<PcmFormat>,
    device_format: Option<PcmFormat>,
    preferred_rate: Option<u32>,
) -> Vec<(u32, PcmFormat)> {
    // 诊断探针固定在引擎采样率上只测指定的格式
    if let Some(format) = pinned {
        return vec![(OUT_SAMPLE_RATE, format)];
    }
    let formats = candidate_formats(device_format);
    candidate_rates(preferred_rate)
        .into_iter()
        .flat_map(|rate| formats.iter().map(move |format| (rate, *format)))
        .collect()
}

/// 设备是否接受某个采样率（任一候选 PCM 布局）。用于开场前选择会话采样率；
/// 调用线程必须已进入 COM MTA。
pub(super) fn rate_supported(endpoint: &str, rate: u32) -> bool {
    format_supported(endpoint, rate, SpeakerLayout::Stereo)
}

/// 设备是否接受「该采样率 + 该声道布局」的独占格式。多声道直达在开场前必须
/// 先探这一下：不可用时直接退回立体声，而不是开流失败后再重试。
pub(super) fn layout_supported(endpoint: &str, rate: u32, layout: SpeakerLayout) -> bool {
    format_supported(endpoint, rate, layout)
}

fn format_supported(endpoint: &str, rate: u32, layout: SpeakerLayout) -> bool {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            match CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) {
                Ok(enumerator) => enumerator,
                Err(_) => return false,
            };
        let wide: Vec<u16> = endpoint.encode_utf16().chain(Some(0)).collect();
        let Ok(device) = enumerator.GetDevice(PCWSTR(wide.as_ptr())) else {
            return false;
        };
        let Ok(client): Result<IAudioClient, _> = device.Activate(CLSCTX_ALL, None) else {
            return false;
        };
        // 只探前两种格式：设备当前混音格式 + 一种通用格式。蓝牙驱动每次
        // IsFormatSupported 都可能很慢，全组合串行探测会叠加到 8 秒超时。
        candidate_formats(device_format(&device).map(|f| f.pcm))
            .iter()
            .take(2)
            .any(|format| {
                client.IsFormatSupported(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    &wave(*format, rate, layout).Format,
                    None,
                ) == S_OK
            })
    }
}

/// 把独占初始化失败的 HRESULT 归类成可在设置页兼容性诊断里阅读的原因。
fn failure_reason(code: windows::core::HRESULT) -> String {
    if code == AUDCLNT_E_DEVICE_IN_USE {
        "设备被其他应用占用（AUDCLNT_E_DEVICE_IN_USE）".into()
    } else if code == AUDCLNT_E_DEVICE_INVALIDATED {
        "设备已失效或被拔出（AUDCLNT_E_DEVICE_INVALIDATED）".into()
    } else if code == AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED {
        "系统未允许独占模式，请在声音控制面板勾选独占权限（AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED）".into()
    } else if code == AUDCLNT_E_SERVICE_NOT_RUNNING {
        "Windows 音频服务未运行（AUDCLNT_E_SERVICE_NOT_RUNNING）".into()
    } else {
        format!("驱动拒绝该独占格式（0x{:08X}）", code.0 as u32)
    }
}
/// 设备混音格式：位深布局 + 声道布局。两者一起读，避免重复打开属性存储。
#[derive(Clone, Copy)]
struct DeviceFormat {
    pcm: PcmFormat,
    layout: SpeakerLayout,
}
unsafe fn device_format(device: &IMMDevice) -> Option<DeviceFormat> {
    let properties = device.OpenPropertyStore(STGM_READ).ok()?;
    let mut value = properties.GetValue(&PKEY_AudioEngine_DeviceFormat).ok()?;
    let mut format = WAVEFORMATEXTENSIBLE::default();
    let copied = PropVariantToBuffer(
        &value,
        (&mut format as *mut WAVEFORMATEXTENSIBLE).cast(),
        std::mem::size_of_val(&format) as u32,
    );
    let _ = PropVariantClear(&mut value);
    copied.ok()?;
    let header = format.Format;
    let subtype = format.SubFormat;
    let extended = header.wFormatTag == 0xfffe && header.cbSize >= 22;
    let float = header.wFormatTag == 3 || (extended && subtype == FLOAT);
    if !float && header.wFormatTag != 1 && !(extended && subtype == PCM) {
        return None;
    }
    let bits = header.wBitsPerSample;
    let valid = if extended {
        format.Samples.wValidBitsPerSample
    } else {
        bits
    };
    if ![16, 24, 32].contains(&bits)
        || valid == 0
        || valid > bits
        || (float && (bits != 32 || valid != 32))
    {
        return None;
    }
    // 掩码优先（它能区分 5.1 与 7.1）；掩码缺省时退回通道数，再退回立体声。
    let layout = SpeakerLayout::from_mask(format.dwChannelMask)
        .or_else(|| SpeakerLayout::from_channels(header.nChannels))
        .unwrap_or(SpeakerLayout::Stereo);
    Some(DeviceFormat {
        pcm: PcmFormat {
            float,
            container_bits: bits,
            valid_bits: valid,
            extensible: extended,
        },
        layout,
    })
}
fn terminal(code: windows::core::HRESULT) -> bool {
    [
        AUDCLNT_E_DEVICE_IN_USE,
        AUDCLNT_E_DEVICE_INVALIDATED,
        AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
        AUDCLNT_E_SERVICE_NOT_RUNNING,
    ]
    .contains(&code)
}
unsafe fn negotiate(
    device: &IMMDevice,
    stats: &OutputStats,
    stop: &AtomicBool,
    options: ExclusiveOptions,
) -> Result<(IAudioClient, PcmFormat, u32), String> {
    if let Some(f) = options.format {
        if ![16, 24, 32].contains(&f.container_bits)
            || f.valid_bits == 0
            || f.valid_bits > f.container_bits
            || (!f.extensible && f.container_bits != f.valid_bits)
            || (f.float && (f.container_bits != 32 || f.valid_bits != 32))
        {
            return Err("无效的独占测试格式".into());
        }
    }
    let transport = super::device_transport(device);
    stats.update(serde_json::json!({"device_transport":transport}));
    let native = device_format(device);
    let layout = options.layout;
    stats.update(serde_json::json!({
        "requested_layout":layout.label(),
        "requested_channels":layout.channels(),
        "device_native_layout":native.map(|n| n.layout.label()),
    }));
    let mut attempts = Vec::new();
    for (rate, format) in plan(options.format, native.map(|n| n.pcm), options.preferred_rate) {
        if stop.load(Ordering::Acquire) {
            return Err("初始化已取消".into());
        }
        let mut client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| e.to_string())?;
        let header = wave(format, rate, layout);
        let support = client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, &header.Format, None);
        let mut attempt = format.description(layout);
        attempt["sample_rate"] = serde_json::json!(rate);
        attempt["support_hresult"] = serde_json::json!(format!("0x{:08X}", support.0 as u32));
        if support != S_OK {
            attempts.push(attempt);
            stats.update(serde_json::json!({"format_attempts":attempts}));
            if terminal(support) {
                let reason = failure_reason(support);
                stats.update(serde_json::json!({"exclusive_failure_reason":reason}));
                return Err(support.to_string());
            }
            continue;
        }
        let mut minimum = 0;
        client
            .GetDevicePeriod(None, Some(&mut minimum))
            .map_err(|e| e.to_string())?;
        let requested = minimum.max(i64::from(options.period_ms.clamp(3, 100)) * 10_000);
        let mut period = requested;
        let mut initialized = client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            period,
            period,
            &header.Format,
            None,
        );
        if initialized
            .as_ref()
            .is_err_and(|e| e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED)
        {
            let frames = client.GetBufferSize().map_err(|e| e.to_string())?;
            period = (frames as f64 * 10_000_000. / rate as f64).round() as i64;
            client = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| e.to_string())?;
            initialized = client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                period,
                period,
                &header.Format,
                None,
            );
        }
        attempt["initialize"] = serde_json::json!(initialized
            .as_ref()
            .map(|_| "ok".to_string())
            .unwrap_or_else(|e| e.to_string()));
        attempts.push(attempt);
        stats.update(serde_json::json!({"format_attempts":attempts}));
        match initialized {
            Ok(()) => {
                let mut chosen = format.description(layout);
                chosen["sample_rate"] = serde_json::json!(rate);
                stats.update(serde_json::json!({"format":chosen,"requested_period_100ns":requested,"initialized_period_100ns":period,"sample_rate":rate}));
                return Ok((client, format, rate));
            }
            Err(e) if terminal(e.code()) => {
                let reason = failure_reason(e.code());
                stats.update(serde_json::json!({"exclusive_failure_reason":reason}));
                return Err(e.to_string());
            }
            Err(_) => {}
        }
    }
    let reason = "设备拒绝了全部候选独占格式（EXTENSIBLE/WAVEFORMATEX × 48/44.1/96/88.2/192/176.4 kHz，详见诊断中的格式尝试）";
    stats.update(serde_json::json!({"exclusive_failure_reason":reason}));
    Err(reason.to_string())
}

/// 引擎管线按会话采样率供数；设备协商出其他采样率时在独占线程内做有状态线性
/// 重采样，避免以错误速率写入设备导致变速。Bit-Perfect 路径下两者相等，
/// 适配器不存在，PCM 直接写入设备。
struct RateAdapter {
    rate: u32,
    source_rate: u32,
    pos: f64,
    history: usize,
    /// 交错帧的声道数；插值按帧整体推进，各声道互不影响。
    channels: usize,
    combined: Vec<f32>,
}
impl RateAdapter {
    fn new(rate: u32, out_frames: usize, source_rate: u32, channels: usize) -> Self {
        let channels = channels.max(1);
        let step = f64::from(source_rate) / f64::from(rate);
        let capacity = (out_frames as f64 * step).ceil() as usize + 8;
        Self {
            rate,
            source_rate,
            pos: 0.0,
            history: 0,
            channels,
            combined: vec![0.0; capacity * channels],
        }
    }
    fn step(&self) -> f64 {
        f64::from(self.source_rate) / f64::from(self.rate)
    }
    /// 本次事件需要的源采样帧数（含上一事件遗留的历史帧）。
    fn source_frames(&self, out_frames: usize) -> usize {
        let need = self.pos + out_frames as f64 * self.step();
        (need.floor() as usize + 2).saturating_sub(self.history)
    }
    /// 用渲染回调填充新源样本，再产出 out_frames 个设备采样率的帧。
    fn render_and_adapt(&mut self, out: &mut [f32], render: &mut dyn FnMut(&mut [f32])) {
        let ch = self.channels;
        let out_frames = out.len() / ch;
        let new_frames = self.source_frames(out_frames);
        let total = self.history + new_frames;
        {
            let (_, tail) = self.combined.split_at_mut(self.history * ch);
            render(&mut tail[..new_frames * ch]);
        }
        let step = self.step();
        for (i, frame) in out.chunks_exact_mut(ch).enumerate() {
            let t = self.pos + i as f64 * step;
            let index = (t.floor() as usize).min(total.saturating_sub(2));
            let frac = (t - index as f64).clamp(0.0, 1.0) as f32;
            let base = &self.combined[index * ch..index * ch + ch * 2];
            for (c, sample) in frame.iter_mut().enumerate() {
                *sample = base[c] + (base[ch + c] - base[c]) * frac;
            }
        }
        let consumed = ((self.pos + out_frames as f64 * step) as usize).min(total.saturating_sub(1));
        self.pos += out_frames as f64 * step - consumed as f64;
        let end = total * ch;
        self.combined.copy_within(consumed * ch..end, 0);
        self.history = total - consumed;
    }
}
/// 会话峰值低于该值即视为静音。壁纸引擎、常驻播放器等会一直挂着“活跃”会话
/// 但输出全零，按发声判定可以让独占不被它们白白拦住。
const SILENT_PEAK_THRESHOLD: f32 = 1e-4;
/// 峰值是瞬时值，单次采样可能正好落在间隙，多次采样取最大。
const SILENCE_SAMPLES: usize = 4;
const SILENCE_SAMPLE_INTERVAL: Duration = Duration::from_millis(15);

/// 会话分类：`playing` 为真的在出声的其他进程（独占会截断它们），
/// `silent` 为挂着活跃会话但当前静音的进程（可以安全忽略）。
fn classify_sessions(sessions: &[(u32, i32, f32)], self_pid: u32) -> (Vec<u32>, Vec<u32>) {
    let active = sessions
        .iter()
        .filter(|(pid, state, _)| *pid != self_pid && *state == AudioSessionStateActive.0)
        .map(|(pid, _, peak)| (*pid, *peak));
    let mut playing: Vec<u32> = Vec::new();
    let mut silent: Vec<u32> = Vec::new();
    for (pid, peak) in active {
        if peak > SILENT_PEAK_THRESHOLD {
            if !playing.contains(&pid) {
                playing.push(pid);
            }
        } else if !playing.contains(&pid) && !silent.contains(&pid) {
            silent.push(pid);
        }
    }
    // 同一进程可能同时有出声与静音会话，出声优先。
    silent.retain(|pid| !playing.contains(pid));
    (playing, silent)
}

/// 枚举端点上其他进程的活跃渲染会话，并区分是否真的在出声。调用线程必须已进入
/// COM MTA。返回空表示设备空闲或枚举不可用（枚举失败按可独占处理，不阻塞正常路径）。
pub(super) fn other_active_sessions(endpoint: &str) -> (Vec<u32>, Vec<u32>) {
    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(enumerator) => enumerator,
            Err(_) => return (Vec::new(), Vec::new()),
        };
    let wide: Vec<u16> = endpoint.encode_utf16().chain(Some(0)).collect();
    let Ok(device) = (unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }) else {
        return (Vec::new(), Vec::new());
    };
    let Ok(manager) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else {
        return (Vec::new(), Vec::new());
    };
    let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else {
        return (Vec::new(), Vec::new());
    };
    let Ok(count) = (unsafe { sessions.GetCount() }) else {
        return (Vec::new(), Vec::new());
    };
    let mut probes = Vec::new();
    for index in 0..count {
        let Ok(control) = (unsafe { sessions.GetSession(index) }) else {
            continue;
        };
        let Ok(state) = (unsafe { control.GetState() }) else {
            continue;
        };
        let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
            continue;
        };
        let Ok(pid) = (unsafe { control2.GetProcessId() }) else {
            continue;
        };
        let meter = control.cast::<IAudioMeterInformation>().ok();
        probes.push((pid, state.0, meter));
    }
    // 读不到峰值的会话按“在播放”处理，保守起见不让出对它的静音风险。
    let mut peaks = probes
        .iter()
        .map(|(_, _, meter)| if meter.is_some() { 0. } else { 1. })
        .collect::<Vec<f32>>();
    for round in 0..SILENCE_SAMPLES {
        if round > 0 {
            std::thread::sleep(SILENCE_SAMPLE_INTERVAL);
        }
        for ((_, _, meter), peak) in probes.iter().zip(peaks.iter_mut()) {
            let Some(meter) = meter else { continue };
            if let Ok(value) = unsafe { meter.GetPeakValue() } {
                *peak = peak.max(value);
            }
        }
    }
    let listed: Vec<(u32, i32, f32)> = probes
        .iter()
        .zip(peaks)
        .map(|((pid, state, _), peak)| (*pid, *state, peak))
        .collect();
    classify_sessions(&listed, std::process::id())
}

unsafe fn run<F>(
    endpoint: &str,
    mut render: F,
    stop: &AtomicBool,
    ready: &Sender<Result<u32, String>>,
    started: &AtomicBool,
    stats: &OutputStats,
    options: ExclusiveOptions,
) -> Result<(), String>
where
    F: FnMut(&mut [f32]),
{
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| e.to_string())?;
    stats.update(serde_json::json!({"endpoint_id":endpoint}));
    // 独占避让守卫：设备上其他进程真的在出声时，接管会直接静音对方。
    // 只是挂着活跃会话但不发声的（壁纸引擎等）不再阻止独占。
    // 返回带标记的错误，由引擎统一回退共享模式并提示。
    let (blocked, silent) = other_active_sessions(endpoint);
    if !silent.is_empty() {
        stats.update(serde_json::json!({"silent_sessions_ignored":silent}));
    }
    if !blocked.is_empty() {
        stats.update(serde_json::json!({"other_active_sessions":blocked}));
        return Err(format!(
            "{}：设备上有其他应用（PID {blocked:?}）正在播放，独占模式会使其静音",
            super::EXCLUSIVE_YIELD_MARKER
        ));
    }
    let endpoint_wide: Vec<u16> = endpoint.encode_utf16().chain(Some(0)).collect();
    let device = enumerator
        .GetDevice(PCWSTR(endpoint_wide.as_ptr()))
        .map_err(|e| e.to_string())?;
    let (client, format, rate) = negotiate(&device, stats, stop, options)?;
    let event = Event(CreateEventW(None, false, false, None).map_err(|e| e.to_string())?);
    client.SetEventHandle(event.0).map_err(|e| e.to_string())?;
    let frames = client.GetBufferSize().map_err(|e| e.to_string())?;
    let period_us = u64::from(frames) * 1_000_000 / u64::from(rate);
    stats.update(serde_json::json!({"buffer_frames":frames,"buffer_period_us":period_us,"sample_rate":rate}));
    let renderer: IAudioRenderClient = client.GetService().map_err(|e| e.to_string())?;
    let layout = options.layout;
    let channels = layout.channels() as usize;
    let bytes = format.block_align(layout.channels()) * frames as usize;
    // 引擎管线按会话采样率供数；协商结果不同时经 RateAdapter 转换后再打包。
    let source_rate = options.source_rate.max(8_000);
    let mut adapter =
        (rate != source_rate).then(|| RateAdapter::new(rate, frames as usize, source_rate, channels));
    let mut samples = vec![0.; frames as usize * channels];
    let mut packed = vec![0; bytes];
    let _mmcss = if options.mmcss {
        let mut index = 0;
        match AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index) {
            Ok(handle) => {
                let priority = AvSetMmThreadPriority(handle, AVRT_PRIORITY_HIGH);
                stats.update(serde_json::json!({"mmcss":true,"mmcss_priority_error":priority.err().map(|e|e.to_string())}));
                Some(Mmcss(handle))
            }
            Err(error) => {
                stats.update(serde_json::json!({"mmcss":false,"mmcss_error":error.to_string()}));
                None
            }
        }
    } else {
        stats.update(serde_json::json!({"mmcss":false,"mmcss_disabled_for_probe":true}));
        None
    };
    // The engine cannot fill this ring until open returns. Do not wait on it.
    let buffer = renderer
        .GetBuffer(frames)
        .map_err(|e| format!("GetBuffer(start): {e}"))?;
    std::ptr::write_bytes(buffer, 0, bytes);
    renderer
        .ReleaseBuffer(frames, 0)
        .map_err(|e| format!("ReleaseBuffer(start): {e}"))?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    client.Start().map_err(|e| e.to_string())?;
    let _running = Running(&client);
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    stats.update(serde_json::json!({"state":"connected","mode":"wasapi-exclusive","bit_perfect":rate==source_rate}));
    started.store(true, Ordering::Release);
    let _ = ready.send(Ok(rate));
    let mut last_event = Instant::now();
    // 蓝牙链路抖动/省电时 1 秒无事件很常见，不能立刻判死。
    // 1 秒后查一次端点是否还在：在就最多宽限到 10 秒，设备真被拔掉才立即失败。
    let mut watchdog_grace: Option<Instant> = None;
    while !stop.load(Ordering::Acquire) {
        let waited = WaitForSingleObject(event.0, 50);
        if waited == WAIT_TIMEOUT {
            let silent_for = last_event.elapsed();
            if silent_for > Duration::from_secs(1) && watchdog_grace.is_none() {
                let present = enumerator
                    .GetDevice(PCWSTR(endpoint_wide.as_ptr()))
                    .is_ok();
                if !present {
                    return Err("输出设备已断开".into());
                }
                watchdog_grace = Some(Instant::now() + Duration::from_secs(10));
                stats.update(serde_json::json!({"watchdog_grace":true}));
            }
            if watchdog_grace.is_some_and(|deadline| Instant::now() > deadline) {
                return Err("设备音频事件超过 10 秒未到达".into());
            }
            continue;
        }
        if waited != WAIT_OBJECT_0 {
            return Err("等待设备音频事件失败".into());
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        let event_interval_us = last_event.elapsed().as_micros() as u64;
        stats
            .max_event_interval_us
            .fetch_max(event_interval_us, Ordering::Relaxed);
        if event_interval_us > period_us * 3 / 2 {
            stats.late_events.fetch_add(1, Ordering::Relaxed);
        }
        last_event = Instant::now();
        watchdog_grace = None;
        // Preallocated DSP/packing before acquiring the driver buffer.
        match &mut adapter {
            Some(adapter) => {
                adapter.render_and_adapt(&mut samples, &mut render);
            }
            None => render(&mut samples),
        }
        let render_us = last_event.elapsed().as_micros() as u64;
        let packing = Instant::now();
        pack(&samples, &mut packed, format);
        stats
            .max_pack_us
            .fetch_max(packing.elapsed().as_micros() as u64, Ordering::Relaxed);
        let hold = Instant::now();
        let buffer = renderer
            .GetBuffer(frames)
            .map_err(|e| format!("GetBuffer: {e}"))?;
        std::ptr::copy_nonoverlapping(packed.as_ptr(), buffer, bytes);
        renderer
            .ReleaseBuffer(frames, 0)
            .map_err(|e| format!("ReleaseBuffer: {e}"))?;
        stats
            .max_buffer_hold_us
            .fetch_max(hold.elapsed().as_micros() as u64, Ordering::Relaxed);
        stats.callback(frames as usize, render_us, 0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_keeps_48k_first_and_tries_extensible_before_plain() {
        let planned = plan(None, None, None);
        // 48 kHz 与引擎一致优先，其余按 44.1/96/88.2/192/176.4 kHz 逐级回退
        let expected: Vec<u32> = [48_000u32, 44_100, 96_000, 88_200, 192_000, 176_400]
            .iter()
            .flat_map(|rate| std::iter::repeat_n(*rate, 9))
            .collect();
        let rates: Vec<u32> = planned.iter().map(|(rate, _)| *rate).collect();
        assert_eq!(rates, expected);
        // 同一位深布局：EXTENSIBLE 必须先于 WAVEFORMATEX
        for rate in [48_000u32, 44_100, 96_000] {
            let group: Vec<&PcmFormat> = planned
                .iter()
                .filter(|(r, _)| *r == rate)
                .map(|(_, format)| format)
                .collect();
            for (i, format) in group.iter().enumerate() {
                if !format.extensible {
                    let plain_bits = (format.float, format.container_bits);
                    assert!(
                        group[..i].iter().any(|f| f.extensible && (f.float, f.container_bits) == plain_bits),
                        "{rate} Hz 的非扩展结构必须排在对应扩展结构之后"
                    );
                }
            }
        }
    }

    #[test]
    fn plan_pins_probe_format_at_48k_and_prefers_device_layout() {
        let pinned = PcmFormat::pcm(16, 16, true);
        let pinned_plan = plan(Some(pinned), None, None);
        assert_eq!(pinned_plan, vec![(48_000, pinned)]);
        let device_layout = PcmFormat::pcm(24, 24, true);
        let planned = plan(None, Some(device_layout), None);
        assert_eq!(planned.first().map(|(_, f)| *f), Some(device_layout));
        assert_eq!(planned.first().map(|(r, _)| *r), Some(48_000));
    }

    #[test]
    fn preferred_rate_is_negotiated_first_then_falls_back_to_default_order() {
        let planned = plan(None, None, Some(44_100));
        assert_eq!(planned.first().map(|(r, _)| *r), Some(44_100));
        // 首选采样率之后仍保留完整的 48 kHz 起回退序列，且不重复
        let rates: Vec<u32> = planned.iter().map(|(r, _)| *r).collect();
        assert_eq!(rates.iter().filter(|r| **r == 44_100).count(), 9);
        assert_eq!(rates[9], 48_000);
        assert_eq!(rates.last().copied(), Some(176_400));
        // 非法首选值被忽略，行为与未指定一致
        let invalid = plan(None, None, Some(1));
        assert_eq!(invalid.first().map(|(r, _)| *r), Some(48_000));
    }

    #[test]
    fn rate_adapter_keeps_constant_signal_constant_across_events() {
        for rate in [44_100u32, 96_000] {
            let mut adapter = RateAdapter::new(rate, 441, OUT_SAMPLE_RATE, 2);
            let mut render = |data: &mut [f32]| data.fill(0.5);
            let mut out = vec![0f32; 882];
            for _ in 0..50 {
                adapter.render_and_adapt(&mut out, &mut render);
                assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-6));
            }
        }
    }

    #[test]
    fn rate_adapter_resamples_ramp_without_seams_or_drift() {
        for rate in [44_100u32, 88_200u32, 96_000u32, 192_000u32] {
            let mut adapter = RateAdapter::new(rate, 1024, OUT_SAMPLE_RATE, 2);
            let mut source = 0.0f32;
            let mut rendered = 0usize;
            let mut render = |data: &mut [f32]| {
                rendered += data.len() / 2;
                for chunk in data.chunks_exact_mut(2) {
                    chunk[0] = source;
                    chunk[1] = source;
                    source += 1.0;
                }
            };
            let out_frames = 1000;
            let mut out = vec![0f32; out_frames * 2];
            let step = 48_000f64 / f64::from(rate);
            for event in 0..30u64 {
                adapter.render_and_adapt(&mut out, &mut render);
                for (i, chunk) in out.chunks_exact(2).enumerate() {
                    let expect = (event * out_frames as u64 + i as u64) as f64 * step;
                    assert!(
                        (f64::from(chunk[0]) - expect).abs() < 0.05,
                        "rate {rate} event {event} frame {i}: {} vs {expect}",
                        chunk[0]
                    );
                    assert_eq!(chunk[0], chunk[1]);
                }
            }
            assert!(adapter.history <= 2, "历史帧必须收敛，不能跨事件累积");
            let expected = 30.0 * out_frames as f64 * step;
            assert!(
                (rendered as f64 - expected).abs() < 4.0,
                "源帧消耗偏离采样率换算：{rendered} vs {expected}"
            );
        }
    }

    #[test]
    fn rate_adapter_keeps_surround_channels_independent() {
        // 六声道：每声道送一个不同的常数，插值后仍应各自保持不变，不能串到邻道。
        let channels = 6;
        let mut adapter = RateAdapter::new(96_000, 960, OUT_SAMPLE_RATE, channels);
        // 每帧按声道填常数：历史帧对齐不会影响结果，能真正暴露串道
        let mut render = |data: &mut [f32]| {
            for frame in data.chunks_exact_mut(channels) {
                for (c, sample) in frame.iter_mut().enumerate() {
                    *sample = c as f32 * 0.1;
                }
            }
        };
        let mut out = vec![0f32; 960 * channels];
        for _ in 0..20 {
            adapter.render_and_adapt(&mut out, &mut render);
            for frame in out.chunks_exact(channels) {
                for (c, sample) in frame.iter().enumerate() {
                    assert!(
                        (sample - c as f32 * 0.1).abs() < 1e-6,
                        "声道 {c} 串到 {}",
                        sample
                    );
                }
            }
        }
        assert!(adapter.history <= 2);
    }

    #[test]
    fn failure_reason_names_known_hresult_classes() {
        assert!(failure_reason(AUDCLNT_E_DEVICE_INVALIDATED).contains("DEVICE_INVALIDATED"));
        assert!(failure_reason(AUDCLNT_E_DEVICE_IN_USE).contains("DEVICE_IN_USE"));
        assert!(failure_reason(AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED).contains("NOT_ALLOWED"));
        assert!(failure_reason(windows::core::HRESULT(0x8004_0001u32 as i32)).starts_with("驱动拒绝"));
    }

    #[test]
    fn session_classification_ignores_silent_sessions() {
        let self_pid = std::process::id();
        let sessions = [
            (self_pid, AudioSessionStateActive.0, 0.5), // 自身活跃：排除
            (11u32, AudioSessionStateActive.0, 0.2),    // 外部出声：阻止
            (11, 0, 0.2),                               // 外部非活跃：排除
            (22, AudioSessionStateActive.0, 0.0),       // 外部挂着但静音：忽略
            (33, AudioSessionStateActive.0, 0.00001),   // 低于阈值：忽略
            (11, AudioSessionStateActive.0, 0.0),       // 重复 PID 的另一会话静音：仍按出声算
            (44, 2, 0.9),                               // 已过期：排除
        ];
        let (playing, silent) = classify_sessions(&sessions, self_pid);
        assert_eq!(playing, vec![11]);
        assert_eq!(silent, vec![22, 33]);
        assert_eq!(classify_sessions(&[], self_pid), (vec![], vec![]));
        assert_eq!(
            classify_sessions(&[(self_pid, AudioSessionStateActive.0, 0.9)], self_pid),
            (vec![], vec![])
        );
        // 同一进程既有出声又有静音会话时不应出现在忽略列表里
        let mixed = [(55u32, AudioSessionStateActive.0, 0.3), (55, AudioSessionStateActive.0, 0.)];
        assert_eq!(classify_sessions(&mixed, self_pid), (vec![55], vec![]));
    }

    #[test]
    fn session_enumeration_smoke_excludes_self_and_never_panics() {
        use cpal::traits::{DeviceTrait, HostTrait};
        let Some(device) = cpal::default_host().default_output_device() else {
            return;
        };
        let Ok(id) = device.id() else { return };
        let _apartment = super::super::OutputApartment::enter();
        let (playing, silent) = other_active_sessions(&id.id().to_string());
        let self_pid = std::process::id();
        assert!(!playing.contains(&self_pid), "自身进程不应计入出声会话");
        assert!(!silent.contains(&self_pid), "自身进程不应计入静音会话");
    }
}
