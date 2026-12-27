//! Sonora 数据模型（前后端共享的序列化结构）
use serde::{Deserialize, Serialize};

/// 资料库中的一首歌曲
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Track {
    /// 稳定 ID；旧记录保留原 ID，新记录使用内容 SHA-256。
    pub id: String,
    pub path: String,
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub file_modified_ms: Option<u64>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<i64>,
    pub track_no: Option<i64>,
    pub disc_no: Option<i64>,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    /// 格式标签：MP3 / FLAC / AAC / WAV / OGG / ALAC / DSF / DFF / APE ...
    pub format: String,
    /// 封面缓存文件（PNG/JPEG 路径）
    pub cover_path: Option<String>,
    pub file_size: u64,
    /// 加入资料库的时间（unix 秒）
    pub date_added: i64,
    /// 当前是否有可用解码器
    pub supported: bool,
    /// CUE 分轨：本虚拟曲目在音频文件内的起始偏移（毫秒；0 = 普通整轨）
    #[serde(default)]
    pub cue_start_ms: u64,
    /// ReplayGain 轨道增益（dB，来自标签；None = 未标注）
    #[serde(default)]
    pub replay_gain_db: Option<f64>,
    /// ReplayGain 轨道峰值（线性幅度 0..2，用于防削波上限）
    #[serde(default)]
    pub replay_gain_peak: Option<f64>,
}

/// 曲目实测响度（EBU R128 / ReplayGain 2.0），存独立表 `loudness`。
/// 仅在曲目缺少 ReplayGain/R128 标签时作为播放增益的回退来源，不修改音频文件与曲目记录。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct LoudnessMeasurement {
    /// 综合响度（LUFS；EBU R128 绝对门限 -70）
    pub lufs: f64,
    /// 真峰值（线性幅度，1.0 = 0 dBTP）
    pub true_peak: f64,
    /// 测量时曲目记录的修改时间（毫秒）；文件被替换后据此判定测量过期
    #[serde(default)]
    pub file_modified_ms: Option<u64>,
}

impl LoudnessMeasurement {
    /// ReplayGain 2.0 / EBU R128 参考目标响度。
    pub const TARGET_LUFS: f64 = -18.0;

    /// 以 −18 LUFS 为目标的增益（dB）；正数表示提升，负数表示衰减。
    pub fn replay_gain_db(&self) -> f64 {
        Self::TARGET_LUFS - self.lufs
    }
}

/// 播放统计
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct TrackStats {
    #[serde(default)]
    pub favorite: bool,
    pub play_count: u64,
    pub skip_count: u64,
    /// 评分 0-5（0 表示未评分）
    pub rating: u8,
    /// 最近一次播放（unix 秒）
    pub last_played: i64,
}

#[cfg(test)]
mod stats_compat_tests {
    #[test]
    fn existing_stats_load_without_favorite_field() {
        let stats: super::TrackStats =
            serde_json::from_str(r#"{"play_count":2,"skip_count":0,"rating":4,"last_played":123}"#)
                .unwrap();
        assert!(!stats.favorite);
        assert_eq!(stats.play_count, 2);
        assert_eq!(stats.rating, 4);
    }
}

/// 智能歌单规则
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SmartRule {
    /// artist | album | genre | year | rating | playCount | format | added | title
    pub field: String,
    /// contains | equals | gt | lt | gte | lte | inLastDays
    pub op: String,
    pub value: String,
    pub limit: u32,
    /// title | artist | album | added | playCount | rating | year
    pub sort_by: String,
    /// asc | desc
    pub order: String,
}

/// 播放列表（含智能歌单）
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub track_ids: Vec<String>,
    #[serde(default)]
    pub pinned_track_ids: Vec<String>,
    #[serde(default)]
    pub excluded_track_ids: Vec<String>,
    pub created: i64,
    pub is_smart: bool,
    #[serde(default)]
    pub rule: Option<SmartRule>,
    /// 歌单自己的封面（data/covers 下的内容寻址文件）；None = 未上传独立封面。
    #[serde(default)]
    pub cover_path: Option<String>,
    /// 引用歌单内某一首歌的封面作为歌单封面（不改那首歌）。
    /// 优先级：cover_path > cover_track_id > 第一首曲目的封面。
    #[serde(default)]
    pub cover_track_id: Option<String>,
}

#[cfg(test)]
mod playlist_compat_tests {
    #[test]
    fn existing_playlist_without_cover_field_loads_as_none() {
        let pl: super::Playlist = serde_json::from_str(
            r#"{"id":"p","name":"老歌单","track_ids":["t"],"created":1,"is_smart":false}"#,
        )
        .unwrap();
        assert_eq!(pl.name, "老歌单");
        assert_eq!(pl.cover_path, None);
    }

    #[test]
    fn cover_path_round_trips_through_json() {
        let pl = super::Playlist {
            id: "p".into(),
            cover_path: Some(r"D:\data\covers\a.png".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&pl).unwrap();
        let back: super::Playlist = serde_json::from_str(&json).unwrap();
        assert_eq!(back.cover_path, pl.cover_path);
    }
}

/// 播放器完整状态快照（推送到前端）
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PlayerState {
    /// Monotonic engine publication order shared by events and snapshot reads.
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub queue_keys: Vec<String>,
    #[serde(default)]
    pub queue_history: Vec<String>,
    #[serde(default)]
    pub undo_seconds: u64,
    #[serde(default)]
    pub pending_a: Option<u64>,
    #[serde(default)]
    pub stop_condition: String,
    #[serde(default)]
    pub control_owner: String,
    #[serde(default)]
    pub status: String,
    pub track: Option<Track>,
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f64,
    pub muted: bool,
    /// sequential | shuffle | repeat-one | repeat-list
    pub mode: String,
    pub speed: f64,
    pub eq: [f64; 10],
    pub eq_enabled: bool,
    pub crossfade_ms: u32,
    pub gapless: bool,
    /// AB 区间循环 (起点, 终点) 毫秒
    pub ab_loop: Option<(u64, u64)>,
    /// 睡眠定时剩余秒数
    pub sleep_timer: Option<u64>,
    pub queue: Vec<String>,
    pub queue_index: usize,
    pub output_device: Option<String>,
    /// 实际输出采样率（独占模式可跟随源采样率）
    #[serde(default)]
    pub output_rate: u32,
    /// 是否处于无重采样的 Bit-Perfect 独占会话
    #[serde(default)]
    pub bit_perfect: bool,
    /// 当前启用的卷积校正摘要（未启用为 None）
    #[serde(default)]
    pub fir: Option<crate::audio::fir::FirSummary>,
    /// 引擎级错误信息（如无输出设备）
    pub notice: Option<String>,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            revision: 0,
            queue_keys: vec![],
            queue_history: vec![],
            undo_seconds: 0,
            pending_a: None,
            stop_condition: "off".into(),
            control_owner: String::new(),
            status: "idle".into(),
            track: None,
            playing: false,
            position_ms: 0,
            duration_ms: 0,
            volume: 0.8,
            muted: false,
            mode: "sequential".into(),
            speed: 1.0,
            eq: [0.0; 10],
            eq_enabled: true,
            crossfade_ms: 0,
            gapless: true,
            ab_loop: None,
            sleep_timer: None,
            queue: Vec::new(),
            queue_index: 0,
            output_device: None,
            output_rate: 0,
            bit_perfect: false,
            fir: None,
            notice: None,
        }
    }
}

/// 前端专辑分组视图
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct AlbumGroup {
    pub album: String,
    pub artist: String,
    pub year: Option<i64>,
    pub cover_path: Option<String>,
    pub track_ids: Vec<String>,
}

/// 前端艺术家分组视图
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ArtistGroup {
    pub artist: String,
    pub track_count: usize,
    pub album_count: usize,
    pub cover_path: Option<String>,
    pub track_ids: Vec<String>,
}

/// 歌手附加资料（简介等）。歌手从曲目标签运行时推导、没有实体行，
/// 资料按小写歌手名存 redb `artist_meta` 表。
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ArtistMeta {
    #[serde(default)]
    pub bio: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "crate::models::is_zero_u64")]
    pub updated_at: u64,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}
