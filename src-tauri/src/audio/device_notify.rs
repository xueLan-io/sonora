//! 设备变更通知：把 Windows 音频端点事件转成引擎巡检的即时唤醒信号。
//!
//! 注册 IMMNotificationClient 后，任何渲染端点的增删、状态变化或默认设备
//! 切换都会置位信号；引擎主循环每轮（3ms）检查并立即巡检，把原本最长 2 秒
//! 的设备轮询延迟降到毫秒级。必须在已进入 COM MTA 的线程上安装，守卫保活
//! 到线程结束（Drop 时反注册）。安装失败时返回空守卫，引擎按原有 2 秒轮询
//! 兜底，不阻塞启动。

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// 设备变更信号；`take` 消费一次置位（连续多次置位合并为一次巡检）。
#[derive(Clone, Default)]
pub struct DeviceChangeSignal(Arc<AtomicBool>);

impl DeviceChangeSignal {
    pub fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
    fn raise(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// 安装端点通知。任何失败都降级为空守卫（纯轮询），绝不阻塞引擎启动。
pub fn install() -> (DeviceNotifyGuard, DeviceChangeSignal) {
    #[cfg(windows)]
    {
        match try_install() {
            Ok(pair) => pair,
            Err(_) => (DeviceNotifyGuard { client: None }, DeviceChangeSignal::default()),
        }
    }
    #[cfg(not(windows))]
    {
        (DeviceNotifyGuard, DeviceChangeSignal::default())
    }
}

#[cfg(windows)]
fn try_install() -> Result<(DeviceNotifyGuard, DeviceChangeSignal), String> {
    use windows::Win32::Media::Audio::{IMMDeviceEnumerator, IMMNotificationClient, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    let signal = DeviceChangeSignal::default();
    let client: IMMNotificationClient = EndpointNotifier { signal: signal.clone() }.into();
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|e| e.to_string())?;
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }
        .map_err(|e| e.to_string())?;
    Ok((DeviceNotifyGuard { client: Some(client) }, signal))
}

/// 保活通知客户端并在 Drop 时反注册。
#[cfg(windows)]
pub struct DeviceNotifyGuard {
    client: Option<windows::Win32::Media::Audio::IMMNotificationClient>,
}
#[cfg(windows)]
impl Drop for DeviceNotifyGuard {
    fn drop(&mut self) {
        let Some(client) = self.client.take() else {
            return;
        };
        use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator};
        use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
        let enumerator: Result<IMMDeviceEnumerator, _> =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
        if let Ok(enumerator) = enumerator {
            let _ = unsafe { enumerator.UnregisterEndpointNotificationCallback(&client) };
        }
    }
}

#[cfg(not(windows))]
pub struct DeviceNotifyGuard;

#[cfg(windows)]
#[windows::core::implement(windows::Win32::Media::Audio::IMMNotificationClient)]
struct EndpointNotifier {
    signal: DeviceChangeSignal,
}

#[cfg(windows)]
impl windows::Win32::Media::Audio::IMMNotificationClient_Impl for EndpointNotifier_Impl {
    fn OnDeviceStateChanged(
        &self,
        _: &windows::core::PCWSTR,
        _: windows::Win32::Media::Audio::DEVICE_STATE,
    ) -> windows::core::Result<()> {
        self.signal.raise();
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &windows::core::PCWSTR) -> windows::core::Result<()> {
        self.signal.raise();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &windows::core::PCWSTR) -> windows::core::Result<()> {
        self.signal.raise();
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: windows::Win32::Media::Audio::EDataFlow,
        role: windows::Win32::Media::Audio::ERole,
        _: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        use windows::Win32::Media::Audio::{eConsole, eMultimedia, eRender};
        // 只关心本应用会用到的渲染默认设备（console/multimedia 角色）。
        if flow == eRender && (role == eConsole || role == eMultimedia) {
            self.signal.raise();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _: &windows::core::PCWSTR,
        _: &windows::Win32::Foundation::PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_raise_and_take_are_idempotent_per_consume() {
        let signal = DeviceChangeSignal::default();
        assert!(!signal.take());
        signal.raise();
        assert!(signal.take());
        assert!(!signal.take(), "一次置位只能消费一次");
        signal.raise();
        signal.raise();
        assert!(signal.take());
        assert!(!signal.take(), "连续多次置位合并为一次巡检");
    }
}
