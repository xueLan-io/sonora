//! 应用状态与持久化设置。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::audio::AudioEngine;
use crate::db::Db;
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
    #[serde(default)]
    pub close_to_tray: bool,
    #[serde(default)]
    pub global_shortcuts: GlobalShortcuts,
    #[serde(default)]
    pub background_image: Option<String>,
    #[serde(default = "default_speed")]
    pub window_opacity: f64,
    #[serde(default = "default_fullscreen")]
    pub fullscreen_mode: String,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default = "default_lyric_mode")]
    pub lyric_mode: String,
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
    #[serde(default)]
    pub crossfade_ms: u32,
    #[serde(default = "default_true")]
    pub gapless: bool,
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default = "default_true")]
    pub viz_enabled: bool,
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
}

fn default_device_switch_policy() -> String {
    "smart".into()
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
fn default_word_mode() -> String {
    "auto".into()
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
fn default_speed() -> f64 {
    1.0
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
            close_to_tray: false,
            global_shortcuts: GlobalShortcuts::default(),
            background_image: None,
            window_opacity: 1.0,
            fullscreen_mode: default_fullscreen(),
            reduce_motion: false,
            lyric_mode: default_lyric_mode(),
            word_mode: default_word_mode(),
            desktop_lyrics: DesktopLyricsSettings::default(),
            theme: default_theme(),
            accent: default_accent(),
            dynamic_color: true,
            music_folders: Vec::new(),
            output_device: None,
            wasapi_exclusive: false,
            volume: default_volume(),
            muted: false,
            mode: default_mode(),
            eq: default_eq(),
            eq_enabled: true,
            crossfade_ms: 0,
            gapless: true,
            speed: default_speed(),
            viz_enabled: true,
            replay_gain: true,
            smb_user_env: default_smb_user_env(),
            smb_pass_env: default_smb_pass_env(),
            auto_scan_on_start: true,
            auto_quality_merge: true,
            device_switch_policy: default_device_switch_policy(),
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
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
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
