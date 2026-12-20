//! 输出设备枚举与流创建。
//!
//! 输出形状（声道布局 / 采样率 / 容器）由 [`OutputPlan`] 决定：共享模式固定
//! 立体声 48 kHz 交给 Windows 混音器；独占模式按计划里的布局协商设备格式并
//! 转换 PCM 容器。失败返回错误，由引擎恢复原配置或暂停保留位置。

// device_name/sample_rate 字段预留给设置页展示
#![allow(dead_code)]

pub use super::output_stats::OutputError;
use super::format::{OutputPlan, SpeakerLayout};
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
    fn endpoint_availability_probe_is_safe() {
        let _apartment = OutputApartment::enter();
        // 不断言真假：驱动支持插孔状态时给布尔，不支持时按可用，且绝不 panic。
        for (id, name, live) in list_endpoints_with_state() {
            let _ = (name, live);
            if let Some(id) = id.as_deref() {
                let _ = endpoint_jack_connected(id);
                let _ = endpoint_available(id);
            }
        }
        let _ = list_devices_detailed();
    }

    #[test]
    fn direct_routes_do_not_resolve_to_default_wasapi() {
        let _apartment = OutputApartment::enter();
        for prefix in [ASIO, USB] {
            let target = format!("{prefix}Sonora-missing-device-91ff54");
            assert!(direct_device(&target));
            assert!(resolve_device(Some(&target)).is_none());
        }
        assert!(!direct_device("Headphones (USB DAC)"));
    }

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
    /// 本会话实际使用的声道布局；引擎据此核对环形缓冲的帧长。
    pub layout: SpeakerLayout,
    pub stats: Arc<OutputStats>,
}

pub enum OutputStream {
    #[cfg(windows)]
    Asio(super::asio::Session, Arc<OutputStats>),
    Shared(Stream, Arc<OutputStats>),
    #[cfg(windows)]
    Exclusive(exclusive::ExclusiveStream, Arc<OutputStats>),
}
impl Drop for OutputStream {
    fn drop(&mut self) {
        let stats = match self {
            Self::Shared(_, stats) => stats,
            #[cfg(windows)]
            Self::Asio(_, stats) | Self::Exclusive(_, stats) => stats,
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
    /// 本次会话引擎供数的声道布局；独占必须在设备上按同一布局开流。
    pub layout: SpeakerLayout,
}
impl Default for ExclusiveOptions {
    fn default() -> Self {
        Self {
            mmcss: true,
            period_ms: 20,
            format: None,
            source_rate: OUT_SAMPLE_RATE,
            preferred_rate: None,
            layout: SpeakerLayout::Stereo,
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
    open_render_stream_tracked(
        device,
        name,
        exclusive,
        render,
        errors,
        stats,
        None,
        SpeakerLayout::Stereo,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn open_render_stream_tracked<F>(
    device: &Device,
    name: &str,
    exclusive: bool,
    mut render: F,
    errors: std::sync::mpsc::Sender<OutputError>,
    stats: Arc<OutputStats>,
    preferred_rate: Option<u32>,
    layout: SpeakerLayout,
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
                layout,
                ..ExclusiveOptions::default()
            };
            return exclusive::open_with_options(endpoint, name.to_string(), render, errors, stats, options);
        }
        #[cfg(not(windows))]
        return Err("WASAPI 独占仅支持 Windows".into());
    }
    open_shared_tracked(device, name, move |data, _| render(data), errors, stats, layout)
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

/// 独占设备是否接受「该采样率 + 该声道布局」。调用线程需已进入 COM MTA；
/// 非 Windows 恒为 false（多声道直达仅 WASAPI 独占可用）。
#[cfg(windows)]
pub fn exclusive_layout_supported(device: &Device, rate: u32, layout: SpeakerLayout) -> bool {
    if !(8_000..=768_000).contains(&rate) {
        return false;
    }
    let Ok(endpoint) = device.id() else {
        return false;
    };
    exclusive::layout_supported(&endpoint.id().to_string(), rate, layout)
}
#[cfg(not(windows))]
pub fn exclusive_layout_supported(_device: &Device, _rate: u32, _layout: SpeakerLayout) -> bool {
    false
}

/// 设备原生声道布局（端点混音格式）：多声道直达的上限。
/// 无法读取时按立体声处理，绝不假设设备能放环绕。
pub fn native_layout(device: &Device) -> SpeakerLayout {
    device
        .default_output_config()
        .ok()
        .map(|config| config.channels())
        .and_then(SpeakerLayout::from_channels)
        .unwrap_or(SpeakerLayout::Stereo)
}

/// 共享模式的默认输出采样率。声道数不再固定：由传入的 [`OutputPlan`] 布局决定。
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

/// 端点的插孔是否接着设备（S203）：`Some(true)` 已接入、`Some(false)` 驱动明确
/// 报告插孔空置、`None` 驱动不提供插孔状态（蓝牙 / USB / 虚拟声卡等）。
///
/// Windows 会把没插耳机的板载「耳机」端点和已关闭的蓝牙端点一直保留在
/// `DEVICE_STATE_ACTIVE` 枚举里，只靠 cpal 枚举分不出是否真的接了东西；这里读
/// 端点连接器的 `IKsJackDescription`（`KSJACK_DESCRIPTION::IsConnected`）。
/// 自己初始化 COM（MTA 优先，已是 STA 也能继续查），可在任意线程调用。
/// 多数消费级驱动不实现 `IKsJackDescription`（查询 E_NOINTERFACE）；失败结果按
/// 端点 ID 记入负缓存，巡检/解析设备时不再反复进 COM。
pub fn endpoint_jack_connected(id: &str) -> Option<bool> {
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        static UNSUPPORTED: OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
            OnceLock::new();
        let unsupported = UNSUPPORTED.get_or_init(Default::default);
        if unsupported
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
        {
            return None;
        }
        let probe = id.to_owned();
        let result = std::thread::spawn(move || {
            let _apartment = OutputApartment::enter();
            jack_connected_inner(&probe)
        })
        .join()
        .ok()
        .flatten();
        if result.is_none() {
            unsupported
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.to_owned());
        }
        result
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        None
    }
}

#[cfg(windows)]
fn jack_connected_inner(id: &str) -> Option<bool> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{IConnector, IDeviceTopology};
    use windows::Win32::Media::KernelStreaming::{IKsJackDescription, KSJACK_DESCRIPTION};
    // SAFETY: 调用线程已进入 COM；接口在本函数返回前释放。
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        // cpal 的 DeviceId 是 `wasapi:<端点 ID>`；MMDeviceEnumerator 只认裸端点 ID。
        let id = id.strip_prefix("wasapi:").unwrap_or(id);
        let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
        let device = enumerator.GetDevice(PCWSTR(wide.as_ptr())).ok()?;
        let topology: IDeviceTopology = device.Activate(CLSCTX_ALL, None).ok()?;
        // 端点连接器是设备拓扑里的第 0 个连接器。
        let connector: IConnector = topology.GetConnector(0).ok()?;
        let jack: IKsJackDescription = connector.cast().ok()?;
        let count = jack.GetJackCount().ok()?;
        if count == 0 {
            return None;
        }
        let mut connected = false;
        for index in 0..count {
            let mut desc = KSJACK_DESCRIPTION::default();
            jack.GetJackDescription(index, &mut desc).ok()?;
            connected |= desc.IsConnected.as_bool();
        }
        Some(connected)
    }
}

/// 端点当前是否真的可用：插孔探测明确报告空置才算断开，取不到插孔状态按可用。
pub fn endpoint_available(id: &str) -> bool {
    endpoint_jack_connected(id) != Some(false)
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

/// 列出所有输出设备名（设置页下拉框）；只返回插孔接有设备或状态未知的端点。
pub fn list_devices() -> Vec<String> {
    list_devices_detailed()
        .into_iter()
        .filter(|(_, live)| *live)
        .map(|(name, _)| name)
        .collect()
}

/// 列出所有输出设备名及接入状态 `(名称, 是否接入)`（S203）。包括驱动仍枚举、
/// 但插孔空置的端点（第二项为 false），界面据此置灰并禁止选择。
pub fn list_devices_detailed() -> Vec<(String, bool)> {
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
    list_endpoints_with_state()
        .into_iter()
        .map(|(id, name, _)| (id, name))
        .collect()
}

/// 同 [`list_endpoints`]，附带接入状态：`false` 表示驱动仍枚举该端点但插孔
/// 明确报告空置（S203：这类端点不参与新设备接管，也不应当被解析为输出）。
pub fn list_endpoints_with_state() -> Vec<(Option<String>, String, bool)> {
    cpal::default_host()
        .output_devices()
        .ok()
        .map(|devices| {
            devices
                .map(|device| {
                    let id = device_id(&device);
                    let live = id.as_deref().is_none_or(endpoint_available);
                    (id, device_name(&device), live)
                })
                .collect()
        })
        .unwrap_or_default()
}
pub const ASIO: &str = "ASIO · ";
pub const USB: &str = "USB 独占 · ";

pub fn direct_device(name: &str) -> bool {
    name.starts_with(ASIO) || name.starts_with(USB)
}

fn is_usb(device: &Device) -> bool {
    device.description().is_ok_and(|d| d.interface_type() == cpal::InterfaceType::Usb)
}

fn list_devices_inner() -> Vec<(String, bool)> {
    let mut names = Vec::new();
    if let Ok(devices) = cpal::default_host().output_devices() {
        for device in devices {
            let name = device_name(&device);
            let live = device_id(&device).as_deref().is_none_or(endpoint_available);
            if cfg!(windows) && is_usb(&device) {
                names.push((format!("{USB}{name}"), live));
            }
            names.push((name, live));
        }
    }
    #[cfg(windows)]
    if let Ok(drivers) = maolan_asio::drivers() {
        names.extend(
            drivers
                .into_iter()
                .map(|d| (format!("{ASIO}{}", d.name), true)),
        );
    }
    names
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
    if let Some(target) = preferred.filter(|name| direct_device(name)) {
        let usb = target.strip_prefix(USB)?;
        return host.output_devices().ok()?.find(|d| {
            is_usb(d) && device_name(d) == usb &&
                device_id(d).as_deref().is_none_or(endpoint_available) &&
                exclude.is_none_or(|id| device_id(d).as_deref() != Some(id))
        }).map(|d| (d, target.to_owned()));
    }
    let entries: Vec<(Option<String>, String, String, Device)> = host
        .output_devices()
        .ok()?
        // S203：插孔空置的端点（板载耳机未插、蓝牙已断开但仍被枚举）不参与解析，
        // 否则「拔出回退可用输出」会重新落回这个死端点；偏好本身仍原样保留。
        .filter(|device| device_id(device).as_deref().is_none_or(endpoint_available))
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

/// 在指定设备上打开输出流；`callback` 由调用方构造（捕获播放环形缓冲等）。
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
    open_shared_tracked(
        device,
        device_name,
        callback,
        errors,
        stats,
        SpeakerLayout::Stereo,
    )
}
fn open_shared_tracked<F>(
    device: &Device,
    device_name: &str,
    mut callback: F,
    errors: std::sync::mpsc::Sender<OutputError>,
    stats: Arc<OutputStats>,
    layout: SpeakerLayout,
) -> Result<OutputHandle, String>
where
    F: FnMut(&mut [f32], &cpal::OutputCallbackInfo) + Send + 'static,
{
    let render_stats = stats.clone();
    let error_stats = stats.clone();
    let plan = OutputPlan::shared_stereo(OUT_SAMPLE_RATE);
    let plan = OutputPlan { layout, ..plan };
    let channels = plan.channels() as usize;
    let config = StreamConfig {
        channels: plan.channels(),
        sample_rate: OUT_SAMPLE_RATE,
        buffer_size: cpal::BufferSize::Default,
    };
    match device.build_output_stream::<f32, _, _>(
        config,
        move |data, info| {
            let start = Instant::now();
            callback(data, info);
            render_stats.callback(
                data.len() / channels,
                start.elapsed().as_micros() as u64,
                data.len() as u64 * 1_000_000 / channels as u64 / OUT_SAMPLE_RATE as u64,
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
            stats.update(serde_json::json!({"state":"connected","mode":"shared","format":plan.describe()}));
            Ok(OutputHandle {
                stream: OutputStream::Shared(stream, stats.clone()),
                device_name: device_name.to_string(),
                sample_rate: OUT_SAMPLE_RATE,
                layout: plan.layout,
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
