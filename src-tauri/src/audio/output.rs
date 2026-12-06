//! 输出设备枚举与流创建。
//!
//! 引擎固定为立体声 / 48 kHz。共享模式由 Windows 转换，独占模式显式协商
//! 设备格式并转换 PCM 容器。失败返回错误，由引擎恢复原配置或暂停保留位置。

// device_name/sample_rate 字段预留给设置页展示
#![allow(dead_code)]

pub use super::output_stats::OutputError;
use super::output_stats::OutputStats;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, Stream, StreamConfig};
use std::sync::Arc;
use std::time::Instant;
#[cfg(windows)]
use windows::{
    core::PCWSTR,
    Win32::{
        Media::Audio::{IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator},
        System::Com::{
            CoCreateInstance, StructuredStorage::{PropVariantClear, PropVariantToBSTR},
            CLSCTX_ALL, STGM_READ,
        },
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_names_detected_by_keywords_only() {
        assert!(name_is_bluetooth("蓝牙音箱"));
        assert!(name_is_bluetooth("WH-1000XM5 Bluetooth Headset"));
        assert!(name_is_bluetooth("BLUETOOTH SPEAKER"));
        assert!(!name_is_bluetooth("Realtek HD Audio"));
        assert!(!name_is_bluetooth("扬声器 (Realtek(R) Audio)"));
    }
}

pub struct OutputHandle {
    pub stream: OutputStream,
    pub device_name: String,
    pub sample_rate: u32,
    pub stats: Arc<OutputStats>,
}

pub enum OutputStream {
    Shared(Stream, Arc<OutputStats>),
    #[cfg(windows)]
    Exclusive(exclusive::ExclusiveStream, Arc<OutputStats>),
}
impl Drop for OutputStream {
    fn drop(&mut self) {
        let stats = match self {
            Self::Shared(_, stats) => stats,
            #[cfg(windows)]
            Self::Exclusive(_, stats) => stats,
        };
        stats.update(serde_json::json!({"state":"closed","mode":null}));
    }
}
/// Explicit diagnostic controls; production uses the default configuration.
#[derive(Clone, Copy)]
pub struct ExclusiveOptions {
    pub mmcss: bool,
    pub period_ms: u32,
    pub format: Option<super::pcm_format::PcmFormat>,
    /// 本次会话引擎供数的采样率（环形缓冲/回调/DSP 使用）。
    pub source_rate: u32,
    /// 优先协商的目标采样率（Bit-Perfect：通常等于源采样率）。
    pub preferred_rate: Option<u32>,
}
impl Default for ExclusiveOptions {
    fn default() -> Self {
        Self {
            mmcss: true,
            period_ms: 20,
            format: None,
            source_rate: OUT_SAMPLE_RATE,
            preferred_rate: None,
        }
    }
}
#[cfg(windows)]
pub fn open_exclusive_probe<F>(
    device: &Device,
    name: &str,
    render: F,
    errors: std::sync::mpsc::Sender<OutputError>,
    options: ExclusiveOptions,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let stats = OutputStats::new(Some(name), true);
    stats.publish();
    let endpoint = device.id().map_err(|e| e.to_string())?.id().to_string();
    exclusive::open_with_options(endpoint, name.into(), render, errors, stats, options)
}
#[cfg(windows)]
#[path = "wasapi_exclusive.rs"]
mod exclusive;

pub fn open_render_stream<F>(
    device: &Device,
    name: &str,
    exclusive: bool,
    render: F,
    errors: std::sync::mpsc::Sender<OutputError>,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let stats = OutputStats::new(Some(name), exclusive);
    stats.publish();
    open_render_stream_tracked(device, name, exclusive, render, errors, stats, None)
}

pub(super) fn open_render_stream_tracked<F>(
    device: &Device,
    name: &str,
    exclusive: bool,
    mut render: F,
    errors: std::sync::mpsc::Sender<OutputError>,
    stats: Arc<OutputStats>,
    preferred_rate: Option<u32>,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    if exclusive {
        #[cfg(windows)]
        {
            let endpoint = device.id().map_err(|e| e.to_string())?.id().to_string();
            let options = ExclusiveOptions {
                source_rate: preferred_rate.unwrap_or(OUT_SAMPLE_RATE),
                preferred_rate,
                ..ExclusiveOptions::default()
            };
            return exclusive::open_with_options(endpoint, name.to_string(), render, errors, stats, options);
        }
        #[cfg(not(windows))]
        return Err("WASAPI 独占仅支持 Windows".into());
    }
    open_shared_tracked(device, name, move |data, _| render(data), errors, stats)
}

/// 独占设备是否接受给定采样率（任一 PCM 容器布局），供引擎在开场前选择
/// 会话采样率。调用线程需已进入 COM MTA；非 Windows 恒为 false。
#[cfg(windows)]
pub fn exclusive_rate_supported(device: &Device, rate: u32) -> bool {
    if !(8_000..=768_000).contains(&rate) {
        return false;
    }
    let Ok(endpoint) = device.id() else {
        return false;
    };
    exclusive::rate_supported(&endpoint.id().to_string(), rate)
}
#[cfg(not(windows))]
pub fn exclusive_rate_supported(_device: &Device, _rate: u32) -> bool {
    false
}

/// 固定输出格式：立体声 48 kHz
const OUT_CHANNELS: u16 = 2;
const OUT_SAMPLE_RATE: u32 = 48000;

pub fn diagnostics() -> serde_json::Value {
    super::output_stats::diagnostics()
}
pub fn device_id(device: &Device) -> Option<String> {
    device.id().ok().map(|id| id.to_string())
}

/// 独占避让错误的标记：设备上有其他进程的活跃渲染会话，接管会使其静音。
/// 引擎据此统一回退共享模式并给出对应提示。
pub const EXCLUSIVE_YIELD_MARKER: &str = "其他应用正在播放";

/// 枚举端点上其他进程的活跃渲染会话，区分“真的在出声”（独占会截断）
/// 与“挂着会话但静音”（可安全忽略）。调用线程需已进入 COM MTA。
#[cfg(windows)]
pub fn other_active_sessions(endpoint: &str) -> (Vec<u32>, Vec<u32>) {
    exclusive::other_active_sessions(endpoint)
}
#[cfg(not(windows))]
pub fn other_active_sessions(_endpoint: &str) -> (Vec<u32>, Vec<u32>) {
    (Vec::new(), Vec::new())
}

/// 按设备名关键词判断蓝牙端点（属性透传缺失时的回退判断）。
pub fn name_is_bluetooth(name: &str) -> bool {
    name.to_lowercase().contains("bluetooth") || name.contains("蓝牙")
}

/// 设备传输类型：`"bluetooth"` 或 `"other"`。蓝牙驱动通常只支持固定采样率且
/// 经常拒绝独占模式，引擎据此在独占失败时自动回退共享。
#[cfg(windows)]
pub(super) fn device_transport(device: &IMMDevice) -> &'static str {
    use windows::Win32::Devices::FunctionDiscovery::{
        PKEY_Device_EnumeratorName, PKEY_Device_FriendlyName,
    };
    // 蓝牙端点的底层枚举器是 BTHENUM；部分驱动不透传该属性，回退按友好名判断。
    if endpoint_property(device, &PKEY_Device_EnumeratorName)
        .is_some_and(|value| value.eq_ignore_ascii_case("BTHENUM"))
        || endpoint_property(device, &PKEY_Device_FriendlyName)
            .is_some_and(|value| name_is_bluetooth(&value))
    {
        "bluetooth"
    } else {
        "other"
    }
}

/// 按端点 ID 探测设备传输类型。调用线程必须已进入 COM MTA。
#[cfg(windows)]
pub(super) fn endpoint_transport(endpoint: &str) -> &'static str {
    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(enumerator) => enumerator,
            Err(_) => return "other",
        };
    let wide: Vec<u16> = endpoint.encode_utf16().chain(Some(0)).collect();
    match unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) } {
        Ok(device) => device_transport(&device),
        Err(_) => "other",
    }
}

#[cfg(windows)]
fn endpoint_property(device: &IMMDevice, key: &windows::Win32::Foundation::PROPERTYKEY) -> Option<String> {
    unsafe {
        let properties = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = properties.GetValue(key).ok()?;
        let text = PropVariantToBSTR(&value).ok().map(|b| b.to_string());
        let _ = PropVariantClear(&mut value);
        text
    }
}

pub fn endpoint_present(id: &str) -> bool {
    cpal::default_host()
        .output_devices()
        .ok()
        .is_some_and(|mut devices| devices.any(|device| device_id(&device).as_deref() == Some(id)))
}

/// Enter MTA before CPAL's default STA initialization. Some Windows headset drivers
/// initialize their audio client as MTA and otherwise fail with RPC_E_CHANGED_MODE.
/// Keep this guard on the output thread until its streams and devices are dropped.
pub struct OutputApartment {
    #[cfg(windows)]
    initialized: bool,
    _thread: std::marker::PhantomData<*mut ()>,
}
impl OutputApartment {
    pub fn enter() -> Self {
        Self {
            #[cfg(windows)]
            initialized: unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                )
                .is_ok()
            },
            _thread: std::marker::PhantomData,
        }
    }
}
impl Drop for OutputApartment {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.initialized {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

/// 列出所有输出设备名（设置页下拉框）
pub fn list_devices() -> Vec<String> {
    // Tauri requests can run on STA. Enumerate WASAPI devices on MTA as well.
    std::thread::spawn(|| {
        let _apartment = OutputApartment::enter();
        list_devices_inner()
    })
    .join()
    .unwrap_or_default()
}

/// 列出所有渲染端点的 (端点 ID, 设备名)。引擎巡检据此做端点 diff，
/// 识别新接入的设备。调用线程需已进入 COM MTA。
pub fn list_endpoints() -> Vec<(Option<String>, String)> {
    cpal::default_host()
        .output_devices()
        .ok()
        .map(|devices| {
            devices
                .map(|device| (device_id(&device), device_name(&device)))
                .collect()
        })
        .unwrap_or_default()
}
fn list_devices_inner() -> Vec<String> {
    let host = cpal::default_host();
    match host.output_devices() {
        Ok(devs) => devs.map(|d| device_name(&d)).collect(),
        Err(_) => Vec::new(),
    }
}

/// 按偏好（设备名）解析设备；找不到回退系统默认
pub fn resolve_device(preferred: Option<&str>) -> Option<(Device, String)> {
    resolve_device_excluding(preferred, None)
}

/// 同 [`resolve_device`]，但跳过 `exclude` 指定的端点 ID。
///
/// 用于热插拔与死端点规避：端点仍被系统枚举（蓝牙待机、驱动悬空）但流已经
/// 打不开时，默认指针或同名端点会把它再次选出来，输出重新开在死端点上。
/// 排除后按名解析取其余同名端点，再退系统默认，最后取第一个可用设备。
pub fn resolve_device_excluding(
    preferred: Option<&str>,
    exclude: Option<&str>,
) -> Option<(Device, String)> {
    let host = cpal::default_host();
    let entries: Vec<(Option<String>, String, String, Device)> = host
        .output_devices()
        .ok()?
        .map(|device| {
            let name = device_name(&device);
            let id = device_id(&device);
            let display = format!("{device}");
            (id, name, display, device)
        })
        .collect();
    let default_id = host.default_output_device().and_then(|d| device_id(&d));
    let picked = select_endpoint(&entries, default_id.as_deref(), preferred, exclude)?;
    let (_, _, _, device) = entries.into_iter().nth(picked)?;
    let name = device_name(&device);
    Some((device, name))
}

/// 纯选择策略（便于单测）：优先按名解析（跳过被排除端点，历史存档里按显示
/// 文本保存的设备名同样参与匹配）；否则取系统默认端点；默认端点被排除时取
/// 第一个其余端点；没有默认信息时取第一个端点。
fn select_endpoint<T>(
    entries: &[(Option<String>, String, String, T)],
    default_id: Option<&str>,
    preferred: Option<&str>,
    exclude: Option<&str>,
) -> Option<usize> {
    if let Some(name) = preferred.filter(|name| !name.is_empty()) {
        let matches = |id: Option<&str>, entry_name: &str, display: &str| {
            (entry_name == name || display == name) && id == exclude
        };
        if let Some(index) = entries.iter().position(|(id, entry_name, display, _)| {
            (entry_name == name || display == name) && id.as_deref() != exclude
        }) {
            return Some(index);
        }
        // 首选名字只命中了正在规避的端点：这是打开失败后的临时封锁，不是设备被拔掉。
        // 此时落到其它可用端点（保持用户的独占设置），否则重连会被规避期锁死 30 秒。
        let only_excluded = exclude.is_some()
            && entries
                .iter()
                .any(|(id, entry_name, display, _)| matches(id.as_deref(), entry_name, display));
        if !only_excluded {
            // 真正的“设备不在枚举里”仍然返回 None，由热插拔兜底接管。
            return None;
        }
    }
    if let Some(dead) = exclude {
        if default_id == Some(dead) {
            return entries
                .iter()
                .position(|(id, _, _, _)| id.as_deref() != Some(dead));
        }
    }
    entries
        .iter()
        .position(|(id, _, _, _)| id.as_deref() == default_id)
        .or((!entries.is_empty()).then_some(0))
}

#[cfg(test)]
mod select_endpoint_tests {
    use super::*;

    fn entries() -> Vec<(Option<String>, String, String, u8)> {
        vec![
            (Some("ep-default".into()), "扬声器".into(), "display-0".into(), 0),
            (Some("ep-usb".into()), "USB DAC".into(), "display-1".into(), 1),
            (Some("ep-bt".into()), "蓝牙耳机".into(), "display-2".into(), 2),
        ]
    }

    #[test]
    fn default_endpoint_is_chosen_by_id_without_preference() {
        assert_eq!(select_endpoint(&entries(), Some("ep-usb"), None, None), Some(1));
        assert_eq!(select_endpoint(&entries(), None, None, None), Some(0));
        assert_eq!(select_endpoint::<u8>(&[], None, None, None), None);
    }

    #[test]
    fn excluded_default_falls_to_first_other_endpoint() {
        assert_eq!(
            select_endpoint(&entries(), Some("ep-bt"), None, Some("ep-bt")),
            Some(0),
            "默认端点刚死掉时必须落到其余设备，而不是再开死端点"
        );
        // 非默认端点被排除不影响默认选择
        assert_eq!(
            select_endpoint(&entries(), Some("ep-default"), None, Some("ep-bt")),
            Some(0)
        );
        assert_eq!(
            select_endpoint(&entries(), Some("ep-default"), None, Some("ep-default")),
            Some(1),
            "只有默认端点被排除时落到第一个其余端点"
        );
    }

    #[test]
    fn named_lookup_skips_excluded_endpoint_then_falls_back() {
        assert_eq!(
            select_endpoint(&entries(), Some("ep-default"), Some("蓝牙耳机"), None),
            Some(2)
        );
        // 命名端点只是被临时规避：落到系统默认，而不是把自己锁死到规避期结束
        assert_eq!(
            select_endpoint(&entries(), Some("ep-default"), Some("蓝牙耳机"), Some("ep-bt")),
            Some(0)
        );
        // 没有任何同名端点时仍返回 None，留给热插拔兜底识别“设备真的不在”
        assert_eq!(
            select_endpoint(&entries(), Some("ep-default"), Some("不存在"), Some("ep-bt")),
            None
        );
        // 历史存档的显示文本设备名同样匹配
        assert_eq!(
            select_endpoint(&entries(), Some("ep-default"), Some("display-2"), None),
            Some(2)
        );
        assert_eq!(select_endpoint(&entries(), None, Some("不存在"), None), None);
    }
}

fn device_name(device: &Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| format!("{device}"))
}

/// 在指定设备上打开立体声输出流；`callback` 由调用方构造（捕获播放环形缓冲等）。
/// 失败返回 None。
pub fn open_stream<F>(
    device: &Device,
    device_name: &str,
    callback: F,
    errors: std::sync::mpsc::Sender<OutputError>,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32], &cpal::OutputCallbackInfo) + Send + 'static,
{
    let stats = OutputStats::new(Some(device_name), false);
    stats.publish();
    open_shared_tracked(device, device_name, callback, errors, stats)
}
fn open_shared_tracked<F>(
    device: &Device,
    device_name: &str,
    mut callback: F,
    errors: std::sync::mpsc::Sender<OutputError>,
    stats: Arc<OutputStats>,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32], &cpal::OutputCallbackInfo) + Send + 'static,
{
    let render_stats = stats.clone();
    let error_stats = stats.clone();
    let config = StreamConfig {
        channels: OUT_CHANNELS,
        sample_rate: OUT_SAMPLE_RATE,
        buffer_size: cpal::BufferSize::Default,
    };
    match device.build_output_stream::<f32, _, _>(
        config,
        move |data, info| {
            let start = Instant::now();
            callback(data, info);
            render_stats.callback(
                data.len() / 2,
                start.elapsed().as_micros() as u64,
                data.len() as u64 * 1_000_000 / 2 / OUT_SAMPLE_RATE as u64,
            );
        },
        move |e| {
            let message = format!("音频输出中断：{e}，请重新连接设备。");
            error_stats.fail(&message);
            let _ = errors.send(OutputError {
                session_id: error_stats.id,
                message,
            });
        },
        None,
    ) {
        Ok(stream) => {
            stream.play().map_err(|e| {
                let message = format!("无法启动音频设备：{e}");
                stats.fail(&message);
                message
            })?;
            stats.update(serde_json::json!({"state":"connected","mode":"shared","format":{"encoding":"float","container_bits":32,"valid_bits":32,"descriptor":"cpal"}}));
            Ok(OutputHandle {
                stream: OutputStream::Shared(stream, stats.clone()),
                device_name: device_name.to_string(),
                sample_rate: OUT_SAMPLE_RATE,
                stats,
            })
        }
        Err(e) => {
            let message = format!("无法打开音频输出：{e}");
            stats.fail(&message);
            Err(message)
        }
    }
}
