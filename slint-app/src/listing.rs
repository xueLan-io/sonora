//! 曲库列表规则：与原版 `app/js/library-data.js`（matches / sortTracks / visibleTracks）
//! 和 `app/js/list-selection.js`（createSelection）同口径的纯逻辑实现。
//! 不依赖 UI，排序下拉、批量勾选、可选列都走这里；改规则时两侧一起改。
//! （模块名不叫 library：main.rs 里 `sonora_core::library` 已占用这个名字。）

use std::collections::HashMap;

use sonora_core::library;
use sonora_core::models::{Track, TrackStats};

/// 排序字段：顺序、键名与原版 `#library-sort` 的 option 一致。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SortKey {
    #[default]
    Default,
    Title,
    Album,
    Duration,
    PlayCount,
    Rating,
    Quality,
}

impl SortKey {
    pub const ALL: [SortKey; 7] = [
        SortKey::Default,
        SortKey::Title,
        SortKey::Album,
        SortKey::Duration,
        SortKey::PlayCount,
        SortKey::Rating,
        SortKey::Quality,
    ];

    pub fn from_index(index: i32) -> SortKey {
        Self::ALL
            .get(index.max(0) as usize)
            .copied()
            .unwrap_or(SortKey::Default)
    }

    pub fn index(self) -> i32 {
        Self::ALL.iter().position(|key| *key == self).unwrap_or(0) as i32
    }

    /// 下拉里的显示名（原版 option 文案）。
    pub fn label(self) -> &'static str {
        match self {
            SortKey::Default => "默认排序",
            SortKey::Title => "歌曲名",
            SortKey::Album => "专辑",
            SortKey::Duration => "时长",
            SortKey::PlayCount => "播放次数",
            SortKey::Rating => "评分",
            SortKey::Quality => "音质",
        }
    }

    /// 悬停提示（原版 updateSortLabel 的 hints；「默认排序」随分类变）。
    pub fn hint(self, recent: bool) -> &'static str {
        match self {
            SortKey::Default => {
                if recent {
                    "最近播放的在前"
                } else {
                    "最新添加的在前"
                }
            }
            SortKey::Title => "按歌曲名排列",
            SortKey::Album => "按专辑名、碟号和曲序排列",
            SortKey::Duration => "时长从短到长",
            SortKey::PlayCount => "播放次数从多到少",
            SortKey::Rating => "评分从高到低，同分按播放次数",
            SortKey::Quality => "音质从高到低，依次比较无损、采样率、位深、码率",
        }
    }

    /// 方向箭头是否翻转：播放次数 / 评分 / 音质是「从多到少 / 从高到低」。
    pub fn descending(self) -> bool {
        matches!(self, SortKey::PlayCount | SortKey::Rating | SortKey::Quality)
    }

    /// 持久化键（与原版 option 的 value 一致）。
    pub fn key(self) -> &'static str {
        match self {
            SortKey::Default => "default",
            SortKey::Title => "title",
            SortKey::Album => "album",
            SortKey::Duration => "duration_ms",
            SortKey::PlayCount => "play_count",
            SortKey::Rating => "rating",
            SortKey::Quality => "quality",
        }
    }

    pub fn from_key(key: &str) -> Option<SortKey> {
        Self::ALL.iter().copied().find(|sort| sort.key() == key)
    }
}

/// 曲库的三个分类入口（音乐库 / 我喜欢 / 最近播放），各有独立的搜索词与排序。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Collection {
    All,
    Favorites,
    Recent,
}

impl Collection {
    /// 对应侧栏视图号：6 我喜欢、7 最近播放，其余都是音乐库。
    pub fn for_view(view: i32) -> Collection {
        match view {
            6 => Collection::Favorites,
            7 => Collection::Recent,
            _ => Collection::All,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Collection::All => 0,
            Collection::Favorites => 1,
            Collection::Recent => 2,
        }
    }

    /// 持久化键（原版 collectionSorts / collectionStates 的对象键）。
    pub fn storage_key(self) -> &'static str {
        match self {
            Collection::All => "all",
            Collection::Favorites => "favorites",
            Collection::Recent => "recent",
        }
    }
}

/// 可选列（原版 localStorage `sonora.columns`，顺序与设置面板一致）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Column {
    Genre,
    Year,
    Format,
    Rating,
}

impl Column {
    pub const ALL: [Column; 4] = [Column::Genre, Column::Year, Column::Format, Column::Rating];

    pub fn key(self) -> &'static str {
        match self {
            Column::Genre => "genre",
            Column::Year => "year",
            Column::Format => "format",
            Column::Rating => "rating",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Column::Genre => "流派",
            Column::Year => "年份",
            Column::Format => "格式",
            Column::Rating => "评分",
        }
    }

    pub fn from_key(key: &str) -> Option<Column> {
        Self::ALL.iter().copied().find(|column| column.key() == key)
    }
}

/// 搜索命中：标题 / 歌手 / 专辑 / 流派拼成一段小写文本，空格分开的每个词都要出现
/// （原版 matches）。与内核 `library::search_tracks` 的「整段子串 + 文件名」不是同一口径，
/// 那个给 Tauri 命令用，这里是列表过滤。
pub fn matches(track: &Track, query: &str) -> bool {
    let query = query.trim();
    if query.is_empty() {
        return true;
    }
    let text = [
        track.title.as_str(),
        track.artist.as_str(),
        track.album.as_str(),
        track.genre.as_str(),
    ]
    .join(" ")
    .to_lowercase();
    let needle = query.to_lowercase();
    needle.split_whitespace().all(|word| text.contains(word))
}

/// 非有限数（NaN / inf）一律当 0，保证排序是全序的。
fn number(value: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// 音质排序键：与原版 qualityOrder（及后端 `library::quality_key`）同向——
/// 无损优先，再比采样率、位深、码率、文件体积。
fn quality_order(track: &Track) -> [f64; 6] {
    let format = track.format.to_lowercase();
    let lossless = [
        "flac", "wav", "aiff", "ape", "dsd", "wavpack", "true audio", "tak", "alac", "mqa",
    ]
    .iter()
    .any(|marker| format.contains(marker));
    let sample_rate = number(track.sample_rate as f64);
    let bit_depth = number(track.bit_depth.unwrap_or(0) as f64);
    let bitrate = number(track.bitrate_kbps.unwrap_or(0) as f64);
    let tier = if ["mqa", "dsd", "dsf", "dff"]
        .iter()
        .any(|marker| format.contains(marker))
        || sample_rate >= 192_000.0
        || bit_depth >= 32.0
    {
        6.0
    } else if sample_rate > 48_000.0 || bit_depth > 16.0 {
        5.0
    } else if lossless {
        4.0
    } else if bitrate >= 256.0 {
        2.0
    } else {
        1.0
    };
    [
        tier,
        if lossless { 1.0 } else { 0.0 },
        sample_rate,
        bit_depth,
        bitrate,
        number(track.file_size as f64),
    ]
}

/// 歌名兜底顺序：按本地化排序（这里用 GB18030 字节序近似 zh-CN 排序器），再按 id。
fn name_order(a: &Track, b: &Track) -> std::cmp::Ordering {
    library::pinyin_cmp(&a.title, &b.title).then_with(|| a.id.cmp(&b.id))
}

/// 排序（原版 sortTracks）：`recent` 只影响「默认排序」——最近播放在前，否则最新添加在前。
pub fn sort_tracks(
    tracks: &mut [Track],
    stats: &HashMap<String, TrackStats>,
    sort: SortKey,
    recent: bool,
) {
    let stat = |id: &str| stats.get(id);
    let descending = |x: f64, y: f64| y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal);
    tracks.sort_by(|a, b| {
        let by_name = || name_order(a, b);
        match sort {
            SortKey::Default => {
                let key = |track: &Track| {
                    if recent {
                        number(stat(&track.id).map_or(0.0, |s| s.last_played as f64))
                    } else {
                        number(track.date_added as f64)
                    }
                };
                descending(key(a), key(b)).then_with(by_name)
            }
            SortKey::Title => library::pinyin_cmp(&a.title, &b.title).then_with(by_name),
            SortKey::Album => library::pinyin_cmp(&a.album, &b.album)
                .then_with(|| a.disc_no.unwrap_or(0).cmp(&b.disc_no.unwrap_or(0)))
                .then_with(|| a.track_no.unwrap_or(0).cmp(&b.track_no.unwrap_or(0)))
                .then_with(by_name),
            SortKey::Duration => number(a.duration_ms as f64)
                .partial_cmp(&number(b.duration_ms as f64))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(by_name),
            SortKey::PlayCount => {
                let plays = |track: &Track| {
                    number(stat(&track.id).map_or(0.0, |s| s.play_count as f64))
                };
                descending(plays(a), plays(b)).then_with(by_name)
            }
            // 评分降序，同分按播放次数，再按歌名。
            SortKey::Rating => {
                let rating = |track: &Track| {
                    number(stat(&track.id).map_or(0.0, |s| s.rating as f64))
                };
                let plays = |track: &Track| {
                    number(stat(&track.id).map_or(0.0, |s| s.play_count as f64))
                };
                descending(rating(a), rating(b))
                    .then_with(|| descending(plays(a), plays(b)))
                    .then_with(by_name)
            }
            SortKey::Quality => {
                let (qa, qb) = (quality_order(a), quality_order(b));
                for index in 0..qa.len() {
                    if qa[index] != qb[index] {
                        return descending(qa[index], qb[index]);
                    }
                }
                by_name()
            }
        }
    });
}

/// 当前分类下可见的曲目（原版 visibleTracks）：搜索 + 分类过滤 + 排序。
pub fn visible_tracks(
    tracks: &[Track],
    stats: &HashMap<String, TrackStats>,
    collection: Collection,
    query: &str,
    sort: SortKey,
) -> Vec<Track> {
    let mut list: Vec<Track> = tracks
        .iter()
        .filter(|track| match collection {
            Collection::All => true,
            Collection::Favorites => stats.get(&track.id).is_some_and(|s| s.favorite),
            Collection::Recent => stats.get(&track.id).is_some_and(|s| s.last_played > 0),
        })
        .filter(|track| matches(track, query))
        .cloned()
        .collect();
    sort_tracks(
        &mut list,
        stats,
        sort,
        collection == Collection::Recent,
    );
    list
}

/// 批量勾选状态：全部以曲目 id 表达，列表重排 / 异步重绘时锚点与已勾选项跟着 id 走，
/// 只有真正从数据源消失的 id 才会被清掉（原版 createSelection）。
/// `ids` 保持插入顺序，与原版 `Set` 的迭代顺序一致。
#[derive(Clone, Debug, Default)]
pub struct Selection {
    ids: Vec<String>,
    anchor: Option<String>,
}

impl Selection {
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    pub fn anchor_id(&self) -> Option<&str> {
        self.anchor.as_deref()
    }

    pub fn has(&self, id: &str) -> bool {
        self.ids.iter().any(|item| item == id)
    }

    pub fn clear(&mut self) {
        self.ids.clear();
        self.anchor = None;
    }

    /// 数据源变化：只保留 `known` 认可的 id（仅离开可见窗口的勾选保留）；锚点失效则清掉。
    pub fn bind(&mut self, known: &dyn Fn(&str) -> bool) {
        self.ids.retain(|id| known(id));
        if self.anchor.as_deref().is_some_and(|anchor| !known(anchor)) {
            self.anchor = None;
        }
    }

    /// Ctrl / 复选框单击：按 id 翻转，锚点移到该曲目。返回翻转后是否选中。
    pub fn toggle(&mut self, id: &str) -> bool {
        let selected = match self.ids.iter().position(|item| item == id) {
            Some(index) => {
                self.ids.remove(index);
                false
            }
            None => {
                self.ids.push(id.to_string());
                true
            }
        };
        self.anchor = Some(id.to_string());
        selected
    }

    /// 普通单击：替换为单选。
    pub fn solo(&mut self, id: &str) {
        self.ids.clear();
        self.ids.push(id.to_string());
        self.anchor = Some(id.to_string());
    }

    /// 直接设置一项（批量刷选用）；不动锚点。
    pub fn set(&mut self, id: &str, on: bool) {
        let has = self.has(id);
        if on && !has {
            self.ids.push(id.to_string());
        } else if !on && has {
            self.remove(id);
        }
    }

    /// 只移除、不动锚点（全选框「取消全选」逐行移除时用）。
    pub fn remove(&mut self, id: &str) {
        self.ids.retain(|item| item != id);
    }

    /// Shift 范围：从锚点到目标按 `listed` 的当前顺序勾选；`keep` 为 true 时追加。
    /// 锚点不在当前列表时按修饰键退化：keep 用 toggle，否则 solo（替换语义），
    /// 绝不引用过期的位置。
    pub fn range_to(&mut self, id: &str, listed: &[String], keep: bool) {
        let target = listed.iter().position(|item| item == id);
        let from = self
            .anchor
            .as_deref()
            .and_then(|anchor| listed.iter().position(|item| item == anchor));
        let (Some(target), Some(from)) = (target, from) else {
            if keep {
                self.toggle(id);
            } else {
                self.solo(id);
            }
            return;
        };
        if !keep {
            self.ids.clear();
        }
        for item in &listed[from.min(target)..=from.max(target)] {
            if !self.has(item) {
                self.ids.push(item.clone());
            }
        }
        self.anchor = Some(id.to_string());
    }

    pub fn replace_all(&mut self, listed: &[String]) {
        self.ids = listed.to_vec();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            album: "专辑 A".into(),
            genre: "Pop".into(),
            duration_ms: 1000,
            date_added: 1,
            supported: true,
            ..Default::default()
        }
    }

    fn stats(play_count: u64, rating: u8, last_played: i64) -> TrackStats {
        TrackStats {
            play_count,
            rating,
            last_played,
            ..Default::default()
        }
    }

    fn m(pairs: &[(&str, TrackStats)]) -> HashMap<String, TrackStats> {
        pairs
            .iter()
            .map(|(id, stats)| (id.to_string(), stats.clone()))
            .collect()
    }

    fn titles(list: &[Track]) -> Vec<&str> {
        list.iter().map(|t| t.title.as_str()).collect()
    }

    #[test]
    fn every_word_must_appear_somewhere() {
        let t = track("a", "夜に駆ける", "YOASOBI");
        assert!(matches(&t, ""));
        assert!(matches(&t, "  "));
        assert!(matches(&t, "yoasobi 夜"));
        // 「专辑」「流派」也参与匹配
        assert!(matches(&t, "pop"));
        assert!(!matches(&t, "yoasobi 晴る"));
    }

    #[test]
    fn default_sort_is_newest_first_but_recent_first_in_recent() {
        let mut tracks = vec![track("a", "A", ""), track("b", "B", ""), track("c", "C", "")];
        tracks[0].date_added = 10;
        tracks[1].date_added = 30;
        tracks[2].date_added = 20;
        let stats = m(&[("a", stats(0, 0, 5)), ("c", stats(0, 0, 9))]);
        sort_tracks(&mut tracks, &stats, SortKey::Default, false);
        assert_eq!(titles(&tracks), ["B", "C", "A"]);
        sort_tracks(&mut tracks, &stats, SortKey::Default, true);
        // 最近播放在前；没播过的落在后面
        assert_eq!(titles(&tracks), ["C", "A", "B"]);
    }

    #[test]
    fn rating_sort_breaks_ties_on_play_count() {
        let tracks = vec![
            track("a", "甲", ""),
            track("b", "乙", ""),
            track("c", "丙", ""),
        ];
        let stats = m(&[
            ("a", stats(1, 4, 0)),
            ("b", stats(9, 4, 0)),
            ("c", stats(99, 5, 0)),
        ]);
        let list = visible_tracks(&tracks, &stats, Collection::All, "", SortKey::Rating);
        assert_eq!(titles(&list), ["丙", "乙", "甲"]);
    }

    #[test]
    fn collection_filter_follows_stats() {
        let tracks = vec![track("a", "甲", ""), track("b", "乙", ""), track("c", "丙", "")];
        let stats = m(&[
            ("a", TrackStats { favorite: true, last_played: 3, ..Default::default() }),
            ("b", TrackStats { last_played: 7, ..Default::default() }),
        ]);
        let fav = visible_tracks(&tracks, &stats, Collection::Favorites, "", SortKey::Default);
        assert_eq!(titles(&fav), ["甲"]);
        let recent = visible_tracks(&tracks, &stats, Collection::Recent, "", SortKey::Default);
        assert_eq!(titles(&recent), ["乙", "甲"]);
    }

    #[test]
    fn quality_order_prefers_lossless_then_rate() {
        let mut mp3 = track("m", "MP3", "");
        mp3.format = "MP3".into();
        mp3.bitrate_kbps = Some(320);
        let mut flac = track("f", "FLAC", "");
        flac.format = "FLAC".into();
        flac.sample_rate = 44_100;
        let mut hires = track("h", "HiRes", "");
        hires.format = "FLAC".into();
        hires.sample_rate = 96_000;
        let tracks = vec![mp3, flac, hires];
        let list = visible_tracks(&tracks, &HashMap::new(), Collection::All, "", SortKey::Quality);
        assert_eq!(titles(&list), ["HiRes", "FLAC", "MP3"]);
    }

    #[test]
    fn sort_keys_round_trip_through_storage_keys() {
        for key in SortKey::ALL {
            assert_eq!(SortKey::from_key(key.key()), Some(key));
            assert_eq!(SortKey::from_index(key.index()), key);
        }
        assert_eq!(SortKey::from_key("nope"), None);
        assert_eq!(SortKey::from_index(99), SortKey::Default);
        // 只有「从多到少 / 从高到低」的三项翻转方向箭头
        let descending: Vec<SortKey> =
            SortKey::ALL.iter().copied().filter(|k| k.descending()).collect();
        assert_eq!(descending, [SortKey::PlayCount, SortKey::Rating, SortKey::Quality]);
    }

    #[test]
    fn selection_follows_ids_not_positions() {
        let listed = ["a", "b", "c", "d"].map(String::from);
        let mut selection = Selection::default();
        // 锚点 a → shift 点 c：勾上 a..c
        selection.toggle("a");
        selection.range_to("c", &listed, false);
        assert_eq!(selection.ids(), &["a", "b", "c"]);
        assert_eq!(selection.anchor_id(), Some("c"));
        // 追加范围：c → b（锚点随之落到 b）
        selection.range_to("b", &listed, true);
        assert_eq!(selection.ids(), &["a", "b", "c"]);
        assert_eq!(selection.anchor_id(), Some("b"));
        // 把锚点挪到 c：翻转两次，集合不变
        selection.toggle("c");
        selection.toggle("c");
        assert_eq!(selection.anchor_id(), Some("c"));
        // 数据源里 c 没了：只清 c，锚点失效
        selection.bind(&|id| id != "c");
        assert_eq!(selection.ids(), &["a", "b"]);
        assert_eq!(selection.anchor_id(), None);
        // 锚点丢失后 shift 退化为单选 / 翻转（锚点落到点中的那首）
        selection.range_to("d", &listed, false);
        assert_eq!(selection.ids(), &["d"]);
        assert_eq!(selection.anchor_id(), Some("d"));
        // 锚点 d → shift 点 b：追加 b..d 整段（c 也勾上）
        selection.range_to("b", &listed, true);
        assert_eq!(selection.ids(), &["d", "b", "c"]);
        // 全选 / 取消全选 / 清空
        selection.replace_all(&listed);
        assert_eq!(selection.len(), 4);
        selection.remove("a");
        selection.remove("b");
        selection.set("c", false);
        assert_eq!(selection.ids(), &["d"]);
        selection.set("a", true);
        assert_eq!(selection.ids(), &["d", "a"]);
        selection.clear();
        assert!(selection.is_empty());
    }
}
