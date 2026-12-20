//! Each device connection owns its rings and workers, which stop before replacement.
use super::format::{target_layout, MappingPolicy, SpeakerLayout};
use super::{build_renderer, make_rings, output, workers, RingIo, Shared, OUT_RATE};
use rtrb::Producer;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::Sender,
    Arc,
};

/// 会话采样率：独占模式优先跟随源采样率（Bit-Perfect）；设备不支持源采样率时
/// 选择设备真正支持的最近回退采样率（48 → 44.1 → 96 → 88.2 → 192 → 176.4 kHz），
/// 让重采样只发生在管线里一次，而不是先凑 48 kHz 再在独占线程内二次线性转换。
/// 共享模式固定默认采样率（Windows 混音器负责转换）。
pub(super) fn choose_session_rate(
    exclusive: bool,
    desired: u32,
    supports: impl Fn(u32) -> bool,
) -> u32 {
    if !exclusive {
        return OUT_RATE;
    }
    if (8_000..=768_000).contains(&desired) && supports(desired) {
        return desired;
    }
    [OUT_RATE, 44_100, 96_000, 88_200, 192_000, 176_400]
        .into_iter()
        .filter(|rate| *rate != desired)
        .find(|rate| supports(*rate))
        .unwrap_or(OUT_RATE)
}

/// 本次会话的目标声道布局。
///
/// - 共享模式一律立体声：Windows 混音器会按端点混音格式重排，多声道直达在
///   共享通道下没有意义，送六声道只会让混音器多做一次折叠。
/// - 独占模式按策略推导：`auto` 取「设备原生布局」与「源布局」中较少的那个
///   （不做上混），`stereo` 一律折到立体声。
pub(super) fn select_layout(
    exclusive: bool,
    policy: MappingPolicy,
    source: SpeakerLayout,
    device: SpeakerLayout,
) -> SpeakerLayout {
    if !exclusive {
        return SpeakerLayout::Stereo;
    }
    target_layout(source, device, policy)
}

pub(super) struct DeviceSession {
    stream: Option<output::OutputStream>,
    stop: Arc<AtomicBool>,
    workers: Vec<std::thread::JoinHandle<()>>,
    pub name: Option<String>,
    pub endpoint_id: Option<String>,
    /// 解析出的设备是否为蓝牙端点（即使流打开失败也会标记，供独占回退判断）。
    pub bluetooth: bool,
    /// 独占打开失败是否因其他进程的活跃会话避让（EXCLUSIVE_YIELD_MARKER）。
    pub other_streams: bool,
    /// 本会话环形缓冲与回调使用的采样率（独占可等于源采样率）。
    pub rate: u32,
    /// 本会话环形缓冲与回调使用的声道布局（环形缓冲的帧长由它决定）。
    pub layout: SpeakerLayout,
    /// 设备原生声道布局（多声道直达的上限；共享模式也会记录，供引擎判断）。
    pub device_layout: SpeakerLayout,
    /// 打开本会话时请求的采样率。设备回退后，相同请求无需再次重开会话。
    pub requested_rate: u32,
    /// 独占协商结果与引擎供数采样率一致：无二次重采样。
    pub bit_perfect: bool,
    pub stats: Arc<super::output_stats::OutputStats>,
}

impl DeviceSession {
    #[cfg(test)]
    pub(super) fn simulated(
        resolved: Option<&str>,
        exclusive: bool,
        other_streams: bool,
        rate: u32,
    ) -> (Producer<f32>, Self, Option<String>) {
        let layout = SpeakerLayout::Stereo;
        let (producer, _, _, _) = make_rings(rate, layout.channels() as usize);
        let stats = super::output_stats::OutputStats::new(
            resolved.filter(|_| !exclusive),
            exclusive,
        );
        let error = if exclusive || resolved.is_none() {
            Some(if other_streams {
                format!(
                    "{}：模拟独占被其他应用（PID [4242]）占用",
                    output::EXCLUSIVE_YIELD_MARKER
                )
            } else {
                "模拟设备打开失败".to_string()
            })
        } else {
            None
        };
        let bluetooth = resolved.is_some_and(output::name_is_bluetooth);
        stats.update(serde_json::json!({
            "device_transport":if bluetooth {"bluetooth"} else {"other"},
            "sample_rate":rate,
        }));
        (
            producer,
            Self {
                stream: None,
                stop: Arc::new(AtomicBool::new(false)),
                workers: Vec::new(),
                name: resolved.filter(|_| !exclusive).map(str::to_owned),
                endpoint_id: resolved
                    .filter(|_| !exclusive)
                    .map(|name| format!("endpoint-{name}")),
                bluetooth,
                other_streams,
                rate,
                layout,
                device_layout: layout,
                requested_rate: rate,
                bit_perfect: false,
                stats,
            },
            error,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        shared: Arc<Shared>,
        preferred: Option<&str>,
        exclusive: bool,
        errors: Sender<output::OutputError>,
        desired_rate: u32,
        exclude: Option<&str>,
        source_layout: SpeakerLayout,
    ) -> (Producer<f32>, Self, Option<String>) {
        let resolved = output::resolve_device_excluding(preferred, exclude);
        let stats = super::output_stats::OutputStats::new(
            resolved.as_ref().map(|(_, n)| n.as_str()).or(preferred), exclusive);
        stats.publish();
        #[cfg(windows)]
        let asio = preferred.and_then(|n| n.strip_prefix(output::ASIO)).map(|name|
            super::asio::Session::prepare(name, desired_rate, errors.clone(), stats.clone()));
        // 独占先探测设备接受哪些采样率：源采样率可用则整个会话（环形/回调/管线）
        // 都运行在该采样率上，Bit-Perfect 时不再经过独占线程内的二次重采样；
        // 否则选设备支持的最近回退采样率，让重采样只发生在管线里一次。
        let rate = choose_session_rate(exclusive, desired_rate, |rate| {
            resolved
                .as_ref()
                .is_some_and(|(device, _)| output::exclusive_rate_supported(device, rate))
        });
        #[cfg(windows)]
        let rate = asio.as_ref().and_then(|r| r.as_ref().ok()).map_or(rate, |s| s.rate);
        let policy = MappingPolicy::from_u8(shared.channel_mapping.load(std::sync::atomic::Ordering::Relaxed));
        let device_layout = resolved
            .as_ref()
            .map(|(device, _)| output::native_layout(device))
            .unwrap_or(SpeakerLayout::Stereo);
        let mut layout = select_layout(exclusive, policy, source_layout, device_layout);
        let mut layout_fallback = None;
        if layout != SpeakerLayout::Stereo
            && exclusive
            && !resolved
                .as_ref()
                .is_some_and(|(device, _)| output::exclusive_layout_supported(device, rate, layout))
        {
            // 设备不接受该环绕格式：退回立体声，宁可听感降级也不要整段没有输出。
            layout_fallback = Some(format!(
                "设备不接受 {} 独占格式，已退回立体声",
                layout.label()
            ));
            layout = SpeakerLayout::Stereo;
        }
        let channels = layout.channels() as usize;
        let (mut producer, consumer, spectrum, mut receiver) = make_rings(rate, channels);
        let mut rings = Some((consumer, spectrum));
        let mut notice = preferred.filter(|n| n.starts_with(output::USB) && resolved.is_none())
            .map(|_| "USB 输出设备不可用".to_string());
        let mut negotiated_rate = None;

        let mut name = resolved.as_ref().map(|(_, name)| name.clone());
        let endpoint_id = resolved
            .as_ref()
            .and_then(|(device, _)| output::device_id(device));
        // 蓝牙端点即使流打开失败也要标记，独占回退判断依赖它。
        let bluetooth = match resolved.as_ref() {
            Some((_, name)) if output::name_is_bluetooth(name) => true,
            Some(_) => endpoint_id
                .as_deref()
                .is_some_and(|id| output::endpoint_transport(id) == "bluetooth"),
            None => false,
        };
        stats.update(serde_json::json!({
            "endpoint_id":endpoint_id,
            "device_transport":if preferred.is_some_and(|n| n.starts_with(output::USB)) {"usb"} else if bluetooth {"bluetooth"} else {"other"},
            "sample_rate":rate,
            "layout":layout.label(),
            "channels":layout.channels(),
            "device_native_layout":device_layout.label(),
            "layout_fallback":layout_fallback,
            "bit_perfect":exclusive,
        }));
        let mut make_callback = || {
            let (consumer, spectrum) = rings.take()?;
            let callback = build_renderer(Box::new(
                RingIo::new(consumer, spectrum, shared.clone())
                    .with_rate(rate)
                    .with_channels(channels)
                    .with_stats(stats.clone()),
            ));
            Some(callback)
        };
        let stream = resolved.and_then(|(device, device_name)| {
            let callback = make_callback()?;
            match output::open_render_stream_tracked(
                &device,
                &device_name,
                exclusive,
                callback,
                errors,
                stats.clone(),
                Some(rate),
                layout,
            ) {
                Ok(handle) => {
                    negotiated_rate = Some(handle.sample_rate);
                    Some(handle.stream)
                }
                Err(error) => {
                    notice = Some(error);
                    None
                }
            }
        });
        #[cfg(windows)]
        let stream = if let Some(prepared) = asio {
            stats.update(serde_json::json!({"device_transport":"asio","bit_perfect":false}));
            match prepared.and_then(|s| s.start(Box::new(make_callback().unwrap()))) {
                Ok(s) => {
                    name = preferred.map(str::to_owned);
                    Some(output::OutputStream::Asio(s, stats.clone()))
                }
                Err(error) => {
                    notice = Some(error);
                    None
                }
            }
        } else { stream };
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        // 独占因其他进程的活跃会话避让时，引擎据此统一回退共享并提示。
        let other_streams = notice
            .as_deref()
            .is_some_and(|n| n.contains(output::EXCLUSIVE_YIELD_MARKER));
        if stream.is_none() {
            stats.fail(notice.as_deref().unwrap_or("所选输出设备不可用"));
            name = None;
            if rings.is_none() {
                let (p, consumer, spectrum, spectrum_receiver) = make_rings(rate, channels);
                producer = p;
                receiver = spectrum_receiver;
                rings = Some((consumer, spectrum));
            }
            if let Some((consumer, spectrum)) = rings {
                threads.push(workers::spawn_virtual_consumer(
                    consumer,
                    spectrum,
                    shared.clone(),
                    rate,
                    channels,
                    stop.clone(),
                ));
            }
        }
        threads.push(workers::spawn_spectrum_thread(
            receiver,
            rate,
            shared,
            stop.clone(),
        ));
        // 布局退回立体声不是错误，但要让用户知道环绕没有生效。
        if notice.is_none() {
            notice = layout_fallback;
        }
        let bit_perfect = exclusive && stream.is_some() && negotiated_rate == Some(rate);
        (
            producer,
            Self {
                stream,
                stop,
                workers: threads,
                name,
                endpoint_id,
                bluetooth,
                other_streams,
                rate,
                layout,
                device_layout,
                requested_rate: desired_rate,
                bit_perfect,
                stats,
            },
            notice,
        )
    }
}

impl Drop for DeviceSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.stream.take();
        self.stats
            .update(serde_json::json!({"state":"closed","mode":null}));
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supports(rates: &'static [u32]) -> impl Fn(u32) -> bool {
        move |rate| rates.contains(&rate)
    }

    #[test]
    fn exclusive_session_rate_follows_supported_source_rate() {
        let all = supports(&[44_100, 48_000, 88_200, 96_000, 176_400, 192_000]);
        assert_eq!(choose_session_rate(true, 44_100, &all), 44_100);
        assert_eq!(choose_session_rate(true, 96_000, &all), 96_000);
        assert_eq!(choose_session_rate(true, 192_000, &all), 192_000);
    }

    #[test]
    fn unsupported_source_rate_falls_back_to_a_supported_rate() {
        // 仅支持 44.1 kHz 的蓝牙端点：源 48 kHz 时不能强行留 48 kHz 再二次转换
        let only_441 = supports(&[44_100]);
        assert_eq!(choose_session_rate(true, 48_000, &only_441), 44_100);
        assert_eq!(choose_session_rate(true, 96_000, &only_441), 44_100);
        // 48 kHz 可用时优先 48 kHz，再退 44.1 kHz
        assert_eq!(choose_session_rate(true, 96_000, &supports(&[44_100, 48_000])), 48_000);
        assert_eq!(choose_session_rate(true, 96_000, &supports(&[44_100])), 44_100);
        // 设备什么都不支持：保持默认，由独占线程给出明确失败
        assert_eq!(choose_session_rate(true, 96_000, supports(&[])), OUT_RATE);
    }

    #[test]
    fn shared_sessions_always_use_default_rate() {
        let all = supports(&[44_100, 48_000, 88_200, 96_000]);
        assert_eq!(choose_session_rate(false, 44_100, &all), OUT_RATE);
        assert_eq!(choose_session_rate(false, 96_000, &all), OUT_RATE);
    }

    #[test]
    fn out_of_range_source_rates_are_rejected() {
        let all = supports(&[44_100, 48_000]);
        assert_eq!(choose_session_rate(true, 0, &all), OUT_RATE);
        assert_eq!(choose_session_rate(true, 7999, &all), OUT_RATE);
        assert_eq!(choose_session_rate(true, 768_001, &all), OUT_RATE);
    }

    #[test]
    fn simulated_session_exposes_its_rate_for_time_mapping() {
        let (_, session, error) = DeviceSession::simulated(Some("dac"), true, false, 44_100);
        assert!(error.is_some());
        assert_eq!(session.rate, 44_100);
        assert!(!session.bit_perfect);
    }

    #[test]
    fn shared_sessions_always_ask_for_stereo() {
        // 共享通道由 Windows 混音器重排，多声道送进去只会被折回来。
        for policy in [MappingPolicy::Auto, MappingPolicy::Stereo] {
            assert_eq!(
                select_layout(false, policy, SpeakerLayout::Surround71, SpeakerLayout::Surround71),
                SpeakerLayout::Stereo
            );
        }
    }

    #[test]
    fn auto_layout_matches_the_smaller_of_source_and_device() {
        assert_eq!(
            select_layout(true, MappingPolicy::Auto, SpeakerLayout::Surround51, SpeakerLayout::Surround51),
            SpeakerLayout::Surround51,
            "同布局应逐声道直通"
        );
        assert_eq!(
            select_layout(true, MappingPolicy::Auto, SpeakerLayout::Surround51, SpeakerLayout::Stereo),
            SpeakerLayout::Stereo,
            "设备只有两只音箱时下混"
        );
        assert_eq!(
            select_layout(true, MappingPolicy::Auto, SpeakerLayout::Stereo, SpeakerLayout::Surround71),
            SpeakerLayout::Stereo,
            "不做上混：立体声源留在立体声"
        );
        assert_eq!(
            select_layout(true, MappingPolicy::Auto, SpeakerLayout::Mono, SpeakerLayout::Surround51),
            SpeakerLayout::Mono,
            "单声道源复制到全部声道，但布局仍是源布局"
        );
    }

    #[test]
    fn stereo_policy_never_opens_surround() {
        for (source, device) in [
            (SpeakerLayout::Surround51, SpeakerLayout::Surround51),
            (SpeakerLayout::Surround71, SpeakerLayout::Surround51),
            (SpeakerLayout::Stereo, SpeakerLayout::Surround71),
        ] {
            assert_eq!(
                select_layout(true, MappingPolicy::Stereo, source, device),
                SpeakerLayout::Stereo
            );
        }
    }
}
