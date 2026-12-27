//! 应用状态与持久化设置。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::audio::AudioEngine;
use crate::db::Db;
use crate::eq_profiles::{infer_device_kind, legacy_id, EqProfile, EqScope, EqSelection};
use crate::dlnacast::{CastServer, Renderer};

/// 共享应用状态（Tauri manage）
pub struct AppState {
    pub db: std::sync::Arc<Db>,
    pub engine: AudioEngine,
    pub cast: Mutex<CastServer>,
    /// 当前 DLNA 投送目标
    pub active_cast: Mutex<Option<(Renderer, String)>>,
    /// 扫描进度（前端轮询）
    pub scan_progress: Arc<Mutex<ScanProgress>>,
    /// 扫描/修复取消标志：cancel_scan 置位，当前任务在下一个文件检查点停止并自动复位
    pub scan_cancel: Arc<std::sync::atomic::AtomicBool>,
    pub settings_lock: Arc<Mutex<()>>,
    /// 关闭到托盘的内存镜像：窗口关闭处理器运行在事件循环上，绝不能同步读 redb，
    /// 否则长写事务（元数据批量写/播放会话保存）会把整个 UI 线程堵死——
    /// 表现为托盘唤不出、退不出、音乐还在放。
    pub close_to_tray: Arc<std::sync::atomic::AtomicBool>,
    pub native_drop: Mutex<NativeDrop>,
    pub data_dir: PathBuf,
    pub covers_dir: PathBuf,
    pub mounts_dir: PathBuf,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct NativeDrop {
    pub active: bool,
    pub paths: Vec<String>,
}

/// 扫描进度快照
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ScanProgress {
    pub active: bool,
    pub done: usize,
    pub total: usize,
    pub current: String,
    /// 任务类别：import=导入扫描，repair=修复扫描；空值按导入处理
    #[serde(default)]
    pub kind: String,
    /// 用户已请求取消，任务将在下一个检查点停止
    #[serde(default)]
    pub cancelling: bool,
}

/// 网络挂载记录
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct MountInfo {
    pub share: String,
    pub mount_point: String,
    pub kind: String, // smb | nfs
}

/// 已导入的 Wallpaper Engine 壁纸（媒体文件已复制到应用 backgrounds 目录）
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct WallpaperSettings {
    /// 缓存条目的稳定 id（媒体内容哈希或场景目录哈希）
    pub id: String,
    /// picture | video | scene
    pub kind: String,
    pub title: String,
    pub media_path: String,
    pub source_folder: Option<String>,
    /// 来源目录里的预览图，仅用于缩略图
    pub preview_path: Option<String>,
    /// 预览图的修改时间（Unix 秒），前端据此判定缩略图缓存是否过期
    pub preview_modified: Option<u64>,
}

impl Default for WallpaperSettings {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: String::new(),
            title: String::new(),
            media_path: String::new(),
            source_folder: None,
            preview_path: None,
            preview_modified: None,
        }
    }
}

/// 持久化设置（JSON 存于数据库 settings 表）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Settings {
    #[serde(default)]
    pub video: crate::video_settings::VideoSettings,
    /// 扩展插件启用表（插件名→bool；缺省视为启用），见 plugins.rs。
    #[serde(default)]
    pub plugin_enable: std::collections::HashMap<String, bool>,
    /// 新手引导是否已完成/跳过（完成或跳过都置 true，可在设置里重新查看）。
    #[serde(default)]
    pub onboarding_done: bool,
    /// 上次看到版本更新页的版本号。新安装为空（静默记录），版本变化时才弹更新页。
    #[serde(default)]
    pub last_seen_version: String,
    #[serde(default)]
    pub close_to_tray: bool,
    /// 作为默认应用双击音乐/视频文件时是否进入精简窗（左上角房子图标可回主窗）。
    #[serde(default = "default_true")]
    pub default_app_compact: bool,
    /// 聆听健康设置（存 app_settings 的 listening_health 键，不改 redb 表结构）。
    #[serde(default)]
    pub listening_health: ListeningHealthSettings,
    /// 左侧导航可见项；默认全部显示，可在 设置 → 外观 中自由开关
    #[serde(default = "default_sidebar_items")]
    pub sidebar_items: Vec<String>,
    /// 听歌页背景模式的可选集合（最多 6 项）
    #[serde(default = "default_background_modes")]
    pub background_modes: Vec<String>,
    #[serde(default)]
    pub global_shortcuts: GlobalShortcuts,
    #[serde(default)]
    pub background_image: Option<String>,
    /// 当前启用的动态壁纸；picture 走静态背景链路，video/scene 走各自渲染器
    #[serde(default)]
    pub wallpaper: Option<WallpaperSettings>,
    /// 已导入壁纸的缓存清单，切换时不必重复选择文件夹
    #[serde(default)]
    pub wallpapers: Vec<WallpaperSettings>,
    /// 动态壁纸启用开关：false 时保留缓存但停止渲染
    #[serde(default = "default_true")]
    pub wallpaper_enabled: bool,
    /// 导入弹窗里被「不再显示」的壁纸（存来源文件夹名，改名才会失效）。
    /// 只影响导入候选的展示，不影响已缓存的壁纸。
    #[serde(default)]
    pub wallpaper_blocklist: Vec<String>,
    /// 动态壁纸模式下主内容区毛玻璃不透明度（0–100，无极调节）
    #[serde(default = "default_wallpaper_blur")]
    pub wallpaper_blur: f64,
    #[serde(default = "default_speed")]
    pub window_opacity: f64,
    #[serde(default = "default_fullscreen")]
    pub fullscreen_mode: String,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default = "default_lyric_mode")]
    pub lyric_mode: String,
    /// 副轨二选一：translation（译文）| romaji（罗马音）；仅 lyric_mode=bilingual 时生效。
    #[serde(default = "default_lyric_secondary")]
    pub lyric_secondary: String,
    #[serde(default = "default_word_mode")]
    pub word_mode: String,
    #[serde(default)]
    pub desktop_lyrics: DesktopLyricsSettings,
    /// dark | light | system
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 主题色（hex）
    #[serde(default = "default_accent")]
    pub accent: String,
    /// 动态取色：用当前专辑封面主色作为主题色
    #[serde(default = "default_true")]
    pub dynamic_color: bool,
    /// 监控的音乐文件夹
    #[serde(default)]
    pub music_folders: Vec<String>,
    /// 输出设备名（空 = 系统默认）
    #[serde(default)]
    pub output_device: Option<String>,
    #[serde(default)]
    pub wasapi_exclusive: bool,
    /// 禁止独占模式的自动降级/让出（强制独占）：开启后系统音量变化、其他应用出声、
    /// 暂停或设备波动都不再自动切回共享通道；独占不可用时保持独占配置并提示用户。
    #[serde(default)]
    pub disable_exclusive_auto_switch: bool,
    #[serde(default = "default_volume")]
    pub volume: f64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_eq")]
    pub eq: [f64; 10],
    #[serde(default = "default_true")]
    pub eq_enabled: bool,
    /// 玩家保存/导入的 EQ 曲线（内置曲线来自代码目录，不写进设置）
    #[serde(default)]
    pub eq_profiles: Vec<EqProfile>,
    /// 当前生效曲线的 id；None = 手动自定义
    #[serde(default)]
    pub active_eq: Option<String>,
    /// 切换输出设备时按曲线的 match_names 自动套用
    #[serde(default = "default_true")]
    pub eq_auto_match: bool,
    /// 自动套用设备曲线前的通用选择：切到没有匹配曲线的设备时原样恢复。
    /// 只在设备曲线生效期间存在，且只由后端维护（补丁里带的值会被规范化掉）；
    /// 键始终序列化，便于 merge_patch 识别。
    #[serde(default)]
    pub eq_restore: Option<EqSelection>,
    #[serde(default)]
    pub crossfade_ms: u32,
    #[serde(default = "default_true")]
    pub gapless: bool,
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default = "default_true")]
    pub viz_enabled: bool,
    /// WebView2 硬件加速（GPU 光栅化与零拷贝）；关闭后仅在全新启动时生效
    #[serde(default = "default_true")]
    pub hardware_acceleration: bool,
    /// 响度均衡（ReplayGain）：播放时按标签增益拉平响度并防削波
    #[serde(default = "default_true")]
    pub replay_gain: bool,
    /// SMB 用户名环境变量名
    #[serde(default = "default_smb_user_env")]
    pub smb_user_env: String,
    /// SMB 密码环境变量名
    #[serde(default = "default_smb_pass_env")]
    pub smb_pass_env: String,
    /// 启动时自动扫描已监控文件夹
    #[serde(default = "default_true")]
    pub auto_scan_on_start: bool,
    /// 扫描时自动合并同一首歌的不同音质版本（保留最高音质文件的指针）
    #[serde(default = "default_true")]
    pub auto_quality_merge: bool,
    /// 输出设备切换策略：smart = 拔插/恢复时自动跟随记忆设备，manual = 仅用户手动切换
    #[serde(default = "default_device_switch_policy")]
    pub device_switch_policy: String,
    /// 声道映射：auto = 源与设备同布局时直达、源多则下混；stereo = 一律折到立体声
    #[serde(default = "default_channel_mapping")]
    pub channel_mapping: String,
    /// 卷积校正：是否启用
    #[serde(default)]
    pub fir_enabled: bool,
    /// 卷积校正：脉冲响应文件（WAV，PCM 16/24/32 或 32 位浮点）
    #[serde(default)]
    pub fir_path: String,
}

fn default_device_switch_policy() -> String {
    "smart".into()
}

fn default_channel_mapping() -> String {
    "auto".into()
}

fn default_theme() -> String {
    "dark".into()
}
fn default_fullscreen() -> String {
    "large".into()
}
fn default_lyric_mode() -> String {
    "original".into()
}
fn default_lyric_secondary() -> String {
    "translation".into()
}
fn default_word_mode() -> String {
    "auto".into()
}

fn default_sidebar_items() -> Vec<String> {
    ["library", "ranking", "mv", "favorites", "recent"]
        .iter()
        .map(|item| item.to_string())
        .collect()
}

/// 听歌页背景模式最多启用 6 项；默认只开启主面板的 6 种。
fn default_background_modes() -> Vec<String> {
    ["cover", "large", "vinyl", "disc", "halo", "river"]
        .iter()
        .map(|item| item.to_string())
        .collect()
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct DesktopLyricsSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub click_through: bool,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    pub layout: String,
    pub font_size: u32,
    pub vertical_font_size: u32,
    pub width: f64,
    pub height: f64,
    pub vertical_width: f64,
    pub vertical_height: f64,
    pub color_mode: String,
    pub sung_colors: [String; 3],
    pub gradient_angle: u32,
    pub unsung_color: String,
    pub translation_color: String,
    /// 翻译行跟随已唱渐变（同一色系、略微淡化）；关闭后使用 translation_color 纯色
    #[serde(default = "default_true")]
    pub translation_follow: bool,
    pub outline_color: String,
    pub outline_width: f64,
    pub shadow: bool,
    /// 降低桌面歌词刷新率：窗口约 8fps 重绘、状态推送降到 1Hz（游戏并发时减少占用）
    #[serde(default)]
    pub low_refresh: bool,
    /// 逐字渐变；关闭后歌词按整行高亮，不再逐帧写入进度样式
    #[serde(default = "default_true")]
    pub word_gradient: bool,
}
impl Default for DesktopLyricsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            locked: false,
            click_through: false,
            x: None,
            y: None,
            layout: "horizontal".into(),
            font_size: 30,
            vertical_font_size: 22,
            width: 760.0,
            height: 106.0,
            vertical_width: 244.0,
            vertical_height: 400.0,
            color_mode: "gradient".into(),
            sung_colors: ["#69E4FF".into(), "#BBA6FF".into(), "#FFB4D5".into()],
            gradient_angle: 90,
            unsung_color: "#FFFFFF".into(),
            translation_color: "#E5E5EE".into(),
            translation_follow: true,
            outline_color: "#14131B".into(),
            outline_width: 1.0,
            shadow: true,
            low_refresh: false,
            word_gradient: true,
        }
    }
}
impl DesktopLyricsSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !["horizontal", "vertical"].contains(&self.layout.as_str())
            || !(18..=48).contains(&self.font_size)
            || !(18..=48).contains(&self.vertical_font_size)
            || ![
                (self.width, 320.0, 1600.0),
                (self.height, 60.0, 900.0),
                (self.vertical_width, 220.0, 900.0),
                (self.vertical_height, 300.0, 1600.0),
            ]
            .iter()
            .all(|(v, min, max)| v.is_finite() && v >= min && v <= max)
        {
            return Err("桌面歌词布局、字号或尺寸无效".into());
        }
        let color = |s: &str| {
            s.len() == 7
                && s.starts_with('#')
                && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        };
        if !["solid", "gradient"].contains(&self.color_mode.as_str())
            || self.gradient_angle > 360
            || !self.sung_colors.iter().all(|c| color(c))
            || ![
                &self.unsung_color,
                &self.translation_color,
                &self.outline_color,
            ]
            .iter()
            .all(|c| color(c))
            || !self.outline_width.is_finite()
            || !(0.0..=3.0).contains(&self.outline_width)
        {
            return Err("桌面歌词颜色、渐变或描边设置无效".into());
        }
        Ok(())
    }
    pub fn size_for(&self, bilingual: bool) -> (f64, f64) {
        if self.layout == "vertical" {
            (self.vertical_width, self.vertical_height)
        } else {
            // Horizontal lyrics reserve only a slim toolbar and one or two text rows.
            // Ignore legacy card heights, including profiles saved before this layout.
            let font = self.font_size as f64;
            let secondary = if bilingual {
                (font * 0.55).clamp(12.0, 24.0) * 1.4 + 4.0
            } else {
                0.0
            };
            (self.width, (38.0 + font * 1.35 + secondary).ceil())
        }
    }
}
fn default_accent() -> String {
    "#6d5df6".into()
}

fn default_volume() -> f64 {
    0.8
}
fn default_mode() -> String {
    "sequential".into()
}
fn default_eq() -> [f64; 10] {
    [0.0; 10]
}
fn default_true() -> bool {
    true
}

/// 聆听健康：轻量、不打断；具体计时与提醒由前端 app/js/listening-health.js 驱动。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct ListeningHealthSettings {
    /// 连续聆听提醒间隔（分钟）：0=关闭，可选 30/45/60/90。
    pub break_minutes: u32,
    /// >80% 音量连续播放 3 分钟时轻提示一次。
    pub high_volume_alert: bool,
    /// 默认关闭：开启后新的音量调节不超过 volume_cap，不擅自改当前音量。
    pub volume_cap_enabled: bool,
    pub volume_cap: f64,
}
impl Default for ListeningHealthSettings {
    fn default() -> Self {
        Self {
            break_minutes: 60,
            high_volume_alert: true,
            volume_cap_enabled: false,
            volume_cap: 0.85,
        }
    }
}
fn default_speed() -> f64 {
    1.0
}
fn default_wallpaper_blur() -> f64 {
    55.0
}
fn default_smb_user_env() -> String {
    "SONORA_SMB_USER".into()
}
fn default_smb_pass_env() -> String {
    "SONORA_SMB_PASS".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            video: Default::default(),
            plugin_enable: std::collections::HashMap::new(),
            onboarding_done: false,
            last_seen_version: String::new(),
            close_to_tray: false,
            default_app_compact: true,
            listening_health: ListeningHealthSettings::default(),
            sidebar_items: default_sidebar_items(),
            background_modes: default_background_modes(),
            global_shortcuts: GlobalShortcuts::default(),
            background_image: None,
            wallpaper: None,
            wallpapers: Vec::new(),
            wallpaper_enabled: true,
            wallpaper_blocklist: Vec::new(),
            wallpaper_blur: default_wallpaper_blur(),
            window_opacity: 1.0,
            fullscreen_mode: default_fullscreen(),
            reduce_motion: false,
            lyric_mode: default_lyric_mode(),
            lyric_secondary: default_lyric_secondary(),
            word_mode: default_word_mode(),
            desktop_lyrics: DesktopLyricsSettings::default(),
            theme: default_theme(),
            accent: default_accent(),
            dynamic_color: true,
            music_folders: Vec::new(),
            output_device: None,
            wasapi_exclusive: false,
            disable_exclusive_auto_switch: false,
            volume: default_volume(),
            muted: false,
            mode: default_mode(),
            eq: default_eq(),
            eq_enabled: true,
            eq_profiles: Vec::new(),
            active_eq: None,
            eq_auto_match: true,
            eq_restore: None,
            crossfade_ms: 0,
            gapless: true,
            speed: default_speed(),
            viz_enabled: true,
            hardware_acceleration: true,
            replay_gain: true,
            smb_user_env: default_smb_user_env(),
            smb_pass_env: default_smb_pass_env(),
            auto_scan_on_start: true,
            auto_quality_merge: true,
            device_switch_policy: default_device_switch_policy(),
            channel_mapping: default_channel_mapping(),
            fir_enabled: false,
            fir_path: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct GlobalShortcuts {
    pub enabled: bool,
    pub toggle: String,
    pub next: String,
    pub previous: String,
    pub show: String,
    pub lyrics: String,
}
impl Default for GlobalShortcuts {
    fn default() -> Self {
        Self {
            enabled: false,
            toggle: "Ctrl+Alt+Space".into(),
            next: "Ctrl+Alt+Right".into(),
            previous: "Ctrl+Alt+Left".into(),
            show: "Ctrl+Alt+Home".into(),
            lyrics: "Ctrl+Alt+L".into(),
        }
    }
}

impl Settings {
    pub fn load(db: &Db) -> Self {
        db.get_setting("app_settings")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .map(|mut raw| {
                migrate_legacy_eq(&mut raw);
                sanitize_eq_state(serde_json::from_value(raw).unwrap_or_default())
            })
            .unwrap_or_default()
    }

    /// 当前生效的曲线是否为设备曲线（解析不到的引用不算）。
    pub fn on_device_curve(&self) -> bool {
        self.active_eq
            .as_deref()
            .and_then(|id| crate::eq_profiles::resolve(id, &self.eq_profiles))
            .is_some_and(|profile| profile.scope == EqScope::Device)
    }

    /// 切换到一组 EQ 选择，并维护“套用设备曲线前的通用选择”：
    /// 通用 → 设备时记下被顶掉的选择，设备 → 通用时清掉，设备 → 设备保持不变。
    /// `active_eq` 解析不到时按“自定义”处理，不写入悬空引用。
    pub fn select_eq(&mut self, gains: [f64; 10], active_eq: Option<String>) {
        let previous = EqSelection {
            gains: self.eq,
            active_eq: self.active_eq.clone(),
        };
        let was_device = self.on_device_curve();
        self.eq = gains;
        self.active_eq =
            active_eq.filter(|id| crate::eq_profiles::resolve(id, &self.eq_profiles).is_some());
        match (was_device, self.on_device_curve()) {
            (false, true) => self.eq_restore = Some(previous),
            (_, false) => self.eq_restore = None,
            (true, true) => {}
        }
    }

    /// 补丁只改了 eq / active_eq 时，按迁移前的状态补齐 eq_restore（与 `select_eq` 同一套规则）。
    pub fn settle_eq_restore(&mut self, previous: &Settings) {
        match (previous.on_device_curve(), self.on_device_curve()) {
            (false, true) => {
                self.eq_restore = Some(EqSelection {
                    gains: previous.eq,
                    active_eq: previous.active_eq.clone(),
                })
            }
            (_, false) => self.eq_restore = None,
            (true, true) => {}
        }
    }
}

/// EQ 的坏数据不应让设置打不开：悬空的 active_eq 退回“自定义”，
/// 越界的可恢复选择直接丢弃，免得它卡住之后的设置写入。
fn sanitize_eq_state(mut settings: Settings) -> Settings {
    if settings
        .active_eq
        .as_deref()
        .is_some_and(|id| crate::eq_profiles::resolve(id, &settings.eq_profiles).is_none())
    {
        settings.active_eq = None;
    }
    if settings.eq_restore.as_ref().is_some_and(|selection| {
        selection
            .gains
            .iter()
            .any(|gain| !gain.is_finite() || gain.abs() > crate::eq_profiles::EQ_GAIN_LIMIT)
    }) {
        settings.eq_restore = None;
    }
    settings
}

/// 旧版两个 map（预设名 → 增益）在反序列化之前合并进 eq_profiles，并从原始 JSON 删除。
fn migrate_legacy_eq(raw: &mut serde_json::Value) {
    let Some(object) = raw.as_object_mut() else {
        return;
    };
    let legacy_presets = object.remove("eq_custom_presets");
    let legacy_devices = object.remove("eq_device_profiles");
    let has_profiles = object
        .get("eq_profiles")
        .and_then(|v| v.as_array())
        .is_some_and(|list| !list.is_empty());
    if has_profiles {
        return;
    }
    let mut profiles: Vec<EqProfile> = Vec::new();
    for (legacy, scope) in [
        (&legacy_presets, EqScope::Universal),
        (&legacy_devices, EqScope::Device),
    ] {
        let Some(map) = legacy.as_ref().and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, value) in map {
            let Some(gains) = gains_from_value(value) else {
                continue;
            };
            profiles.push(EqProfile {
                id: legacy_id(scope, name),
                name: name.clone(),
                scope,
                source: crate::eq_profiles::EqSource::User,
                gains,
                device_kind: if scope == EqScope::Device {
                    Some(infer_device_kind(name))
                } else {
                    None
                },
                match_names: Vec::new(),
                note: String::new(),
            });
        }
    }
    if !profiles.is_empty() {
        if let Ok(value) = serde_json::to_value(profiles) {
            object.insert("eq_profiles".into(), value);
        }
    }
}

fn gains_from_value(value: &serde_json::Value) -> Option<[f64; 10]> {
    let array = value.as_array()?;
    if array.len() != 10 {
        return None;
    }
    let mut gains = [0.0f64; 10];
    for (slot, item) in gains.iter_mut().zip(array) {
        *slot = item.as_f64()?;
    }
    Some(gains)
}

#[cfg(test)]
mod eq_migration_tests {
    use super::*;

    #[test]
    fn legacy_eq_maps_migrate_into_unified_profiles() {
        let mut raw: serde_json::Value = serde_json::from_str(
            r#"{
                "eq_custom_presets": {"我的流行":[1,2,0,0,0,0,0,0,0,0]},
                "eq_device_profiles": {"AirPods Pro":[0,1,0,0,0,0,0,0,0,0]}
            }"#,
        )
        .unwrap();
        migrate_legacy_eq(&mut raw);
        assert!(raw.get("eq_custom_presets").is_none());
        assert!(raw.get("eq_device_profiles").is_none());
        let settings: Settings = serde_json::from_value(raw).unwrap();
        assert_eq!(settings.eq_profiles.len(), 2);
        let universal = settings
            .eq_profiles
            .iter()
            .find(|p| p.scope == EqScope::Universal)
            .unwrap();
        assert_eq!(universal.id, "user:u:我的流行");
        let device = settings
            .eq_profiles
            .iter()
            .find(|p| p.scope == EqScope::Device)
            .unwrap();
        assert_eq!(device.id, "user:d:AirPods Pro");
        assert_eq!(
            device.device_kind,
            Some(crate::eq_profiles::DeviceKind::Earbuds)
        );
    }

    fn device_profile(id: &str, name: &str, keywords: &[&str]) -> EqProfile {
        EqProfile {
            id: id.into(),
            name: name.into(),
            scope: EqScope::Device,
            source: crate::eq_profiles::EqSource::User,
            gains: [1.0; 10],
            device_kind: Some(crate::eq_profiles::DeviceKind::Earbuds),
            match_names: keywords.iter().map(|k| k.to_string()).collect(),
            note: String::new(),
        }
    }

    #[test]
    fn selecting_a_device_curve_stashes_the_general_choice_and_restoring_clears_it() {
        let mut settings = Settings::default();
        settings.eq = [3.0; 10];
        settings.eq_profiles = vec![
            device_profile("user:d:1", "AirPods", &["airpods"]),
            device_profile("user:d:2", "音箱", &["speaker"]),
        ];
        // 自定义 → 设备曲线：记下被顶掉的自定义选择。
        settings.select_eq([1.0; 10], Some("user:d:1".into()));
        assert_eq!(settings.eq_restore.as_ref().map(|s| s.gains), Some([3.0; 10]));
        assert_eq!(settings.eq_restore.as_ref().and_then(|s| s.active_eq.clone()), None);
        // 设备 → 设备：保持第一次记下的通用选择。
        settings.select_eq([1.0; 10], Some("user:d:2".into()));
        assert_eq!(settings.eq_restore.as_ref().map(|s| s.gains), Some([3.0; 10]));
        // 设备 → 自定义：清掉。
        settings.select_eq([3.0; 10], None);
        assert!(settings.eq_restore.is_none());
        // 悬空引用按“自定义”落盘，不会写出无法解析的 active_eq。
        settings.select_eq([3.0; 10], Some("user:d:missing".into()));
        assert_eq!(settings.active_eq, None);
        assert!(!settings.on_device_curve());
    }

    #[test]
    fn patches_settle_restore_from_the_pre_patch_state() {
        let mut base = Settings::default();
        base.eq = [3.0; 10];
        base.eq_profiles = vec![device_profile("user:d:1", "AirPods", &["airpods"])];
        let ten = |value: f64| serde_json::to_value([value; 10]).unwrap();
        // 只带 eq + active_eq 的补丁：进入设备曲线时自动补齐 eq_restore。
        let applied = merge(
            base.clone(),
            serde_json::json!({"eq": ten(1.0), "active_eq": "user:d:1"}),
        );
        assert_eq!(applied.eq_restore.as_ref().map(|s| s.gains), Some([3.0; 10]));
        // 在设备曲线上只拖滑杆：eq_restore 原样保留。
        let tweaked = merge(applied.clone(), serde_json::json!({"eq": ten(4.0)}));
        assert_eq!(tweaked.eq_restore.as_ref().map(|s| s.gains), Some([3.0; 10]));
        // 离开设备曲线：清掉。
        let back = merge(tweaked, serde_json::json!({"active_eq": null}));
        assert!(back.eq_restore.is_none());
        // 与 EQ 无关的补丁不碰 eq_restore。
        let mut volume = base.clone();
        volume.eq_restore = None;
        let other = merge(volume, serde_json::json!({"volume": 0.8}));
        assert!(other.eq_restore.is_none());
    }

    fn merge(mut settings: Settings, patch: serde_json::Value) -> Settings {
        let previous = settings.clone();
        let mut value = serde_json::to_value(&settings).unwrap();
        for (key, item) in patch.as_object().unwrap() {
            value[key] = item.clone();
        }
        settings = serde_json::from_value(value).unwrap();
        settings.settle_eq_restore(&previous);
        settings
    }

    #[test]
    fn load_sanitizes_dangling_and_out_of_range_eq_state() {
        let mut settings = Settings::default();
        settings.active_eq = Some("user:d:deleted".into());
        settings.eq_restore = Some(EqSelection {
            gains: [99.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            active_eq: None,
        });
        let settings = sanitize_eq_state(settings);
        assert_eq!(settings.active_eq, None);
        assert!(settings.eq_restore.is_none());
        // 合法的可恢复选择原样保留。
        let mut valid = Settings::default();
        valid.eq_restore = Some(EqSelection { gains: [3.0; 10], active_eq: None });
        assert!(sanitize_eq_state(valid).eq_restore.is_some());
    }
}

#[cfg(test)]
mod desktop_settings_tests {
    use super::*;
    #[test]
    fn old_settings_keep_new_defaults_and_round_trip_both_layouts() {
        let mut settings: DesktopLyricsSettings =
            serde_json::from_str(r#"{"enabled":true,"locked":true,"x":200,"y":300}"#).unwrap();
        assert_eq!(settings.font_size, 30);
        assert_eq!(settings.vertical_font_size, 22);
        assert_eq!(settings.size_for(true), (760.0, 106.0));
        settings.validate().unwrap();
        settings.layout = "vertical".into();
        settings.vertical_height = 480.0;
        let restored: DesktopLyricsSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.size_for(true), (244.0, 480.0));
        assert!(restored.enabled && restored.locked);
        assert_eq!(restored.x, Some(200));
    }
    #[test]
    fn invalid_sizes_fonts_and_layout_are_rejected() {
        let mut settings = DesktopLyricsSettings {
            width: f64::NAN,
            ..Default::default()
        };
        assert!(settings.validate().is_err());
        settings.width = 100.0;
        assert!(settings.validate().is_err());
        settings.width = 600.0;
        settings.font_size = 0;
        assert!(settings.validate().is_err());
        settings.font_size = 30;
        settings.layout = "diagonal".into();
        assert!(settings.validate().is_err());
    }
    #[test]
    fn legacy_card_height_never_restores_a_tall_horizontal_window() {
        let settings: DesktopLyricsSettings = serde_json::from_str(
            r#"{"enabled":true,"width":696,"height":900,"x":123,"y":456,"locked":true,"click_through":true}"#,
        ).unwrap();
        settings.validate().unwrap();
        assert_eq!(settings.size_for(false), (696.0, 79.0));
        assert_eq!(settings.size_for(true), (696.0, 106.0));
        assert_eq!((settings.x, settings.y), (Some(123), Some(456)));
        assert!(settings.locked && settings.click_through);
        for font in 18..=48 {
            let config = DesktopLyricsSettings {
                font_size: font,
                ..settings.clone()
            };
            let (_, one) = config.size_for(false);
            let (_, two) = config.size_for(true);
            assert!(one >= 38.0 + font as f64 * 1.35);
            assert!(two > one && two <= 141.0);
        }
    }
    #[test]
    fn palette_persists_and_rejects_invalid_colors_without_losing_old_preferences() {
        let mut settings = DesktopLyricsSettings::default();
        settings.sung_colors = ["#12AbCD".into(), "#123456".into(), "#fedcba".into()];
        settings.gradient_angle = 135;
        settings.outline_width = 0.5;
        settings.shadow = false;
        let restored: DesktopLyricsSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored.sung_colors, settings.sung_colors);
        assert_eq!(restored.gradient_angle, 135);
        assert!(!restored.shadow);
        for color in ["red", "#fff", "#1234567", "#ZZ0000", "url(x)"] {
            settings.unsung_color = color.into();
            assert!(settings.validate().is_err(), "{color}");
        }
        let old: GlobalShortcuts =
            serde_json::from_str(r#"{"enabled":true,"show":"Ctrl+Shift+Home"}"#).unwrap();
        assert_eq!(old.show, "Ctrl+Shift+Home");
        assert_eq!(old.lyrics, "Ctrl+Alt+L");
    }
}
