//! Copy-on-write tag storage. The source is never opened for writing by Lofty.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::id3::v2::{Frame, Id3v2Tag, Id3v2Version};
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use lofty::probe::Probe;
// S128：track()/disk() 等 accessor 方法都在 Accessor trait 上
use lofty::tag::{Accessor, ItemKey, Tag, TagExt, TagItem, TagType};
use sha2::{Digest, Sha256};

const CHUNK_SIZE: usize = 1024 * 1024;
const MAX_COVER_SIZE: usize = 8 * 1024 * 1024;
static PATH_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
static EDIT_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Fingerprint {
    pub size: u64,
    pub modified_ns: u128,
    pub sha256: String,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub writable: bool,
    pub reason: Option<String>,
    pub lyrics: Option<String>,
    pub cover: Option<Vec<u8>>,
    /// 作曲（S128：标签编辑器需要显示/编辑；曲库模型不带此字段，直接读文件）
    pub composer: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct WriteRequest {
    pub path: PathBuf,
    pub expected: Fingerprint,
    pub sources: Vec<(PathBuf, Fingerprint)>,
    pub lyrics: Option<String>,
    pub cover: Option<Vec<u8>>,
    pub backup_id: String,
}

#[derive(Clone, Debug)]
pub struct WriteOutcome {
    pub backup_path: PathBuf,
    pub warnings: Vec<String>,
}

fn cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("已取消，原文件未替换".into())
    } else {
        Ok(())
    }
}

fn modified_ns(metadata: &fs::Metadata) -> Result<u128, String> {
    metadata
        .modified()
        .map_err(|e| format!("无法读取文件修改时间: {e}"))?
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_nanos())
        .map_err(|e| format!("文件修改时间早于 Unix 纪元，无法安全校验: {e}"))
}

pub fn fingerprint(path: &Path, cancel: &AtomicBool) -> Result<Fingerprint, String> {
    cancelled(cancel)?;
    let mut file = File::open(path).map_err(|e| format!("无法读取 {}: {e}", path.display()))?;
    let before = file.metadata().map_err(|e| format!("读取文件信息失败: {e}"))?;
    if !before.is_file() {
        return Err(format!("不是普通文件: {}", path.display()));
    }
    let modified = modified_ns(&before)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK_SIZE];
    let mut size = 0u64;
    loop {
        cancelled(cancel)?;
        let count = file.read(&mut buffer).map_err(|e| format!("计算文件指纹失败: {e}"))?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        size += count as u64;
    }
    cancelled(cancel)?;
    let after = file.metadata().map_err(|e| format!("读取文件信息失败: {e}"))?;
    let named = fs::metadata(path).map_err(|e| format!("文件在校验时发生变化: {e}"))?;
    if size != before.len()
        || after.len() != before.len()
        || modified_ns(&after)? != modified
        || named.len() != before.len()
        || modified_ns(&named)? != modified
    {
        return Err("文件在计算指纹期间发生变化，请重新预览".into());
    }
    Ok(Fingerprint { size, modified_ns: modified, sha256: format!("{:x}", hash.finalize()) })
}

/// Canonical paths share a process-wide mutex; poisoning does not disable future writes.
/// Callers must not recursively acquire this lock for the same path.
pub fn with_path_lock<T>(path: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let key = fs::canonicalize(path).map_err(|e| format!("无法定位 {}: {e}", path.display()))?;
    #[cfg(windows)]
    let key = PathBuf::from(key.to_string_lossy().to_lowercase());
    let mutex = {
        let mut locks = PATH_LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
            .lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        locks.retain(|_, lock| lock.strong_count() != 0);
        if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(Mutex::new(()));
            locks.insert(key, Arc::downgrade(&lock));
            lock
        }
    };
    let _guard = mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f()
}

fn parse_options() -> ParseOptions {
    ParseOptions::new()
        .read_properties(false)
        .read_cover_art(true)
        .implicit_conversions(false)
        .parsing_mode(ParsingMode::Strict)
}

fn write_options(version: Option<Id3v2Version>) -> WriteOptions {
    WriteOptions::new()
        .remove_others(false)
        .respect_read_only(true)
        .lossy_text_encoding(false)
        .use_id3v23(version == Some(Id3v2Version::V3))
        .parse_options(parse_options())
}

fn read_tagged(path: &Path) -> Result<TaggedFile, String> {
    // Probe the bytes, including for the .tmp copy; never trust its extension.
    let file = File::open(path).map_err(|e| format!("无法读取 {}: {e}", path.display()))?;
    Probe::new(file).options(parse_options()).guess_file_type()
        .map_err(|e| format!("探测音频失败: {e}"))?
        .read().map_err(|e| format!("无法无损读取标签 {}: {e}", path.display()))
}

fn target_type(format: FileType) -> Result<TagType, String> {
    let tag = match format {
        FileType::Mpeg | FileType::Wav => TagType::Id3v2,
        FileType::Flac | FileType::Vorbis | FileType::Opus => TagType::VorbisComments,
        FileType::Mp4 => TagType::Mp4Ilst,
        _ => return Err(format!("{format:?} 尚无经过保留校验的写入策略")),
    };
    if !format.tag_support(tag).is_writable() {
        return Err(format!("Lofty 不支持写入 {format:?} 的 {tag:?} 标签"));
    }
    Ok(tag)
}

fn native_id3(path: &Path, format: FileType) -> Result<Option<Id3v2Tag>, String> {
    let mut file = File::open(path).map_err(|e| format!("读取 ID3 失败: {e}"))?;
    match format {
        FileType::Mpeg => lofty::mpeg::MpegFile::read_from(&mut file, parse_options())
            .map(|f| f.id3v2().cloned()),
        FileType::Wav => lofty::iff::wav::WavFile::read_from(&mut file, parse_options())
            .map(|f| f.id3v2().cloned()),
        _ => return Ok(None),
    }.map_err(|e| format!("无法完整保留 ID3 帧: {e}"))
}

fn check_id3_version(tag: Option<&Id3v2Tag>) -> Result<(), String> {
    if tag.is_some_and(|t| t.original_version() == Id3v2Version::V2) {
        return Err("ID3v2.2 只能升级写入，无法保留原版本，已拒绝修改".into());
    }
    Ok(())
}

fn lyrics_key(tag: &Tag) -> ItemKey {
    if tag.tag_type() == TagType::Id3v2 { ItemKey::UnsyncLyrics } else { ItemKey::Lyrics }
}

fn lyric_identity(tag: &Tag) -> ([u8; 3], String) {
    let items: Vec<_> = tag.get_items(ItemKey::UnsyncLyrics).collect();
    let preferred = items.iter().copied()
        .find(|i| i.description().is_empty() && matches!(i.lang(), b"XXX" | b"und"))
        .or_else(|| items.iter().copied().find(|i| i.description().is_empty()))
        .or_else(|| items.first().copied());
    preferred.map(|i| (*i.lang(), i.description().to_owned()))
        .unwrap_or((*b"XXX", String::new()))
}

fn lyric_value(tag: &Tag) -> Option<String> {
    let key = lyrics_key(tag);
    if key == ItemKey::UnsyncLyrics {
        let (lang, description) = lyric_identity(tag);
        tag.get_items(key).find(|i| *i.lang() == lang && i.description() == description)
            .and_then(|i| i.value().text()).map(str::to_owned)
    } else {
        tag.get_string(key).or_else(|| tag.get_string(ItemKey::UnsyncLyrics)).map(str::to_owned)
    }
}

/// Preserve the language/description of the selected USLT and every other USLT.
/// Empty text removes only the selected target. Whitespace and LRC text are otherwise exact.
pub fn set_lyrics(tag: &mut Tag, text: &str) -> Result<(), String> {
    if text.contains('\0') {
        return Err("歌词包含 NUL，无法保证跨格式精确回读".into());
    }
    let key = lyrics_key(tag);
    if key != ItemKey::UnsyncLyrics {
        if text.is_empty() {
            tag.remove_key(key);
        } else if !tag.insert_text(key, text.to_owned()) {
            return Err(format!("{:?} 不支持歌词字段 {key:?}", tag.tag_type()));
        }
        return Ok(());
    }
    let (lang, description) = lyric_identity(tag);
    let retained: Vec<TagItem> = tag.get_items(key)
        .filter(|i| *i.lang() != lang || i.description() != description).cloned().collect();
    if text.is_empty() {
        tag.remove_key(key);
    } else {
        if !tag.insert_text(key, text.to_owned()) {
            return Err("ID3v2 无法写入 UnsyncLyrics".into());
        }
        let mut inserted: Vec<_> = tag.take(key).collect();
        let item = inserted.first_mut().ok_or("无法创建 USLT 歌词字段")?;
        item.set_lang(lang);
        item.set_description(description);
        for item in inserted {
            if !tag.push(item) { return Err("无法保留歌词字段".into()); }
        }
    }
    for item in retained {
        if !tag.push(item) { return Err("无法保留非目标语言歌词".into()); }
    }
    Ok(())
}

/// 单曲标签的基本字段（标题/歌手/专辑/专辑歌手/风格/年份/作曲/曲目号/碟号）。
/// 空串表示删除该字段；年份/编号解析失败时忽略（不覆盖原值）。
#[derive(Clone, Debug, Default)]
pub struct BasicTag {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub year: Option<u32>,
    /// 作曲（S128）
    pub composer: String,
    /// 曲目号 / 碟号（Some(0) 视为删除）
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
}

/// 把基本字段写进标签（供单曲标签编辑器使用；调用方负责 safe_edit 事务）。
pub fn apply_basic(tag: &mut Tag, basic: &BasicTag) -> Result<(), String> {
    use lofty::tag::Accessor;
    let set_or_remove = |tag: &mut Tag, value: &str, key: ItemKey| -> Result<(), String> {
        if value.trim().is_empty() {
            tag.remove_key(key);
        } else if !tag.insert_text(key, value.trim().to_string()) {
            return Err(format!("{:?} 不支持字段 {key:?}", tag.tag_type()));
        }
        Ok(())
    };
    tag.set_title(basic.title.trim().to_string());
    tag.set_artist(basic.artist.trim().to_string());
    tag.set_album(basic.album.trim().to_string());
    set_or_remove(tag, &basic.album_artist, ItemKey::AlbumArtist)?;
    set_or_remove(tag, &basic.genre, ItemKey::Genre)?;
    set_or_remove(tag, &basic.composer, ItemKey::Composer)?;
    if let Some(year) = basic.year {
        set_or_remove(tag, &year.to_string(), ItemKey::Year)?;
    }
    // 曲目号 / 碟号：0 视为清除；其余写 "n"（不写 total，库内无总数信息）
    let set_number = |tag: &mut Tag, value: Option<u32>, key: ItemKey| -> Result<(), String> {
        match value {
            Some(0) | None => {
                tag.remove_key(key);
                Ok(())
            }
            Some(number) => {
                if tag.insert_text(key, number.to_string()) {
                    Ok(())
                } else {
                    Err(format!("{:?} 不支持字段 {key:?}", tag.tag_type()))
                }
            }
        }
    };
    set_number(tag, basic.track_no, ItemKey::TrackNumber)?;
    set_number(tag, basic.disc_no, ItemKey::DiscNumber)?;
    Ok(())
}

pub fn validate_cover(bytes: &[u8]) -> Result<Picture, String> {
    if bytes.len() > MAX_COVER_SIZE {
        return Err("封面不得超过 8 MiB".into());
    }
    let mut picture = Picture::from_reader(&mut std::io::Cursor::new(bytes))
        .map_err(|e| format!("无效封面图片: {e}"))?;
    let info = match picture.mime_type() {
        Some(MimeType::Jpeg) => PictureInformation::from_jpeg(bytes),
        Some(MimeType::Png) => PictureInformation::from_png(bytes),
        _ => return Err("封面仅支持 JPEG 或 PNG".into()),
    }.map_err(|e| format!("封面图片头无效: {e}"))?;
    if info.width == 0 || info.height == 0 {
        return Err("封面图片尺寸无效".into());
    }
    picture.set_pic_type(PictureType::CoverFront);
    Ok(picture)
}

fn replace_front(tag: &mut Tag, picture: Picture) {
    if tag.tag_type() == TagType::Mp4Ilst {
        // MP4 covr has no picture type. Its first image is the target; later images survive.
        if tag.pictures().is_empty() {
            tag.push_picture(picture);
        } else {
            tag.set_picture(0, picture);
        }
    } else {
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(picture);
    }
}

pub fn inspect(path: &Path) -> Result<Snapshot, String> {
    let file = read_tagged(path)?;
    let format = file.file_type();
    let capability = target_type(format).and_then(|target| {
        if target == TagType::Id3v2 {
            check_id3_version(native_id3(path, format)?.as_ref())?;
        }
        if fs::metadata(path).map_err(|e| e.to_string())?.permissions().readonly() {
            return Err("文件为只读".into());
        }
        Ok(target)
    });
    let target = capability.as_ref().ok().and_then(|target| file.tag(*target));
    let tag = target.or_else(|| file.primary_tag()).or_else(|| file.tags().first());
    let lyrics = tag.and_then(lyric_value);
    let composer = tag.and_then(|tag| {
        tag.get_string(ItemKey::Composer)
            .map(|value| value.to_string())
            .filter(|value| !value.trim().is_empty())
    });
    let (track_no, disc_no) = tag
        .map(|tag| {
            // lofty 0.25：track()/disk() 返回 Option<u32>（None/0 表示缺失），
            // "N/M" 的总数在 track_total()/disk_total()，无需再解析斜杠
            let track_no = tag.track().filter(|value| *value != 0);
            let disc_no = tag.disk().filter(|value| *value != 0);
            (track_no, disc_no)
        })
        .unwrap_or((None, None));
    let cover = tag.and_then(|tag| {
        tag.pictures().iter().find(|p| p.pic_type() == PictureType::CoverFront)
            .or_else(|| tag.pictures().first()).map(|p| p.data().to_vec())
    });
    Ok(Snapshot { writable: capability.is_ok(), reason: capability.err(), lyrics, cover, composer, track_no, disc_no })
}

/// Deterministic paths for the journal. `safe_write` validates the identifier before use.
/// Resolve the parent (not the file), so this also works after a failed rename removed the target.
pub fn recovery_paths(path: &Path, backup_id: &str) -> (PathBuf, PathBuf) {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    (parent.join(format!(".sonora-tags-{backup_id}.tmp")),
     parent.join(format!(".sonora-tags-{backup_id}.bak")))
}

fn valid_backup_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 120 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn path_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("无法检查恢复文件 {}: {e}", path.display())),
    }
}

fn paths_state(path: &Path, temporary: &Path, backup: &Path) -> String {
    [ ("原路径", path), ("临时副本", temporary), ("备份", backup) ].iter()
        .map(|(name, path)| format!("{name} {} [{}]", path.display(), match path_exists(path) {
            Ok(true) => "存在", Ok(false) => "不存在", Err(_) => "状态未知",
        })).collect::<Vec<_>>().join("；")
}

fn same_items(left: &Tag, right: &Tag, key: ItemKey) -> bool {
    let mut left: Vec<_> = left.get_items(key).map(|i| format!("{i:?}")).collect();
    let mut right: Vec<_> = right.get_items(key).map(|i| format!("{i:?}")).collect();
    left.sort(); right.sort(); left == right
}

fn keys(tag: &Tag) -> Vec<ItemKey> {
    let mut keys = Vec::new();
    for item in tag.items() {
        if !keys.contains(&item.key()) { keys.push(item.key()); }
    }
    keys
}

fn id3_bytes(tag: &Id3v2Tag, version: Option<Id3v2Version>) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    tag.dump_to(&mut bytes, write_options(version).preferred_padding(0))
        .map_err(|e| format!("无法无损序列化 ID3 帧: {e}"))?;
    Ok(bytes)
}

// Compare serialized content, not Frame::eq (several Lofty frames compare only their identifiers).
fn tag_signature(tag: &Tag) -> Result<Vec<Vec<u8>>, String> {
    if tag.tag_type() == TagType::Id3v2 {
        let native: Id3v2Tag = tag.clone().into();
        let mut signatures = Vec::new();
        for frame in native {
            let mut one = Id3v2Tag::new();
            one.insert(frame);
            signatures.push(id3_bytes(&one, None)?);
        }
        signatures.sort();
        return Ok(signatures);
    }
    let mut bytes = Vec::new();
    tag.dump_to(&mut bytes, write_options(None).preferred_padding(0))
        .map_err(|e| format!("无法无损序列化 {:?}: {e}", tag.tag_type()))?;
    Ok(vec![bytes])
}

fn changed_lyric_identities(before: &Tag, after: &Tag) -> Vec<([u8; 3], String)> {
    let mut identities = Vec::new();
    for item in before.get_items(ItemKey::UnsyncLyrics).chain(after.get_items(ItemKey::UnsyncLyrics)) {
        let identity = (*item.lang(), item.description().to_owned());
        if identities.contains(&identity) { continue; }
        let group = |tag: &Tag| tag.get_items(ItemKey::UnsyncLyrics)
            .filter(|i| *i.lang() == identity.0 && i.description() == identity.1)
            .map(|i| format!("{i:?}")).collect::<Vec<_>>();
        if group(before) != group(after) { identities.push(identity); }
    }
    identities
}

fn merge_id3(mut native: Id3v2Tag, before: &Tag, after: &Tag) -> Result<Id3v2Tag, String> {
    let all_keys: HashSet<_> = keys(before).into_iter().chain(keys(after)).collect();
    let mut changed_ids = HashSet::new();
    for key in all_keys {
        if key == ItemKey::UnsyncLyrics || same_items(before, after, key) { continue; }
        let id = key.map_key(TagType::Id3v2).ok_or_else(|| format!("ID3v2 无法保留字段 {key:?}"))?;
        changed_ids.insert(id);
    }
    let lyrics = changed_lyric_identities(before, after);
    native.retain(|frame| {
        if let Frame::UnsynchronizedText(frame) = frame {
            return !lyrics.iter().any(|(lang, desc)| frame.language == *lang && frame.description.as_ref() == desc);
        }
        !changed_ids.contains(frame.id().as_str())
    });
    let mut changes = Tag::new(TagType::Id3v2);
    for item in after.items() {
        let changed_lyric = item.key() == ItemKey::UnsyncLyrics && lyrics.iter()
            .any(|(lang, desc)| item.lang() == lang && item.description() == desc);
        if changed_lyric || item.key().map_key(TagType::Id3v2).is_some_and(|id| changed_ids.contains(id)) {
            if !changes.push(item.clone()) { return Err(format!("无法写入字段 {:?}", item.key())); }
        }
    }
    let additions: Id3v2Tag = changes.into();
    for frame in additions { native.insert(frame); }
    if before.pictures() != after.pictures() {
        native.retain(|frame| match frame {
            Frame::Picture(frame) => after.pictures().contains(frame.picture.as_ref()),
            _ => true,
        });
        for picture in after.pictures() {
            if !before.pictures().contains(picture) { native.insert_picture(picture.clone()); }
        }
    }
    Ok(native)
}

/// Edits and verifies only the copy. The return value identifies an effective change.
fn edit_copy(
    path: &Path, on_progress: &(dyn Fn(&str, u64, u64) + Sync),
    edit: impl FnOnce(&mut Tag) -> Result<(), String>,
) -> Result<bool, String> {
    let file = read_tagged(path)?;
    let format = file.file_type();
    let target = target_type(format)?;
    let native = if target == TagType::Id3v2 { native_id3(path, format)? } else { None };
    check_id3_version(native.as_ref())?;
    let before = if let Some(native) = &native { native.clone().into() }
        else { file.tag(target).cloned().unwrap_or_else(|| Tag::new(target)) };
    let mut desired = before.clone();
    edit(&mut desired)?;
    if desired.tag_type() != target { return Err("不允许转换标签类型".into()); }
    if tag_signature(&before)? == tag_signature(&desired)? { return Ok(false); }
    let version = native.as_ref().map(Id3v2Tag::original_version);
    let original_frames: Vec<String> = native.as_ref().map(|native| native.into_iter()
        .map(|frame| format!("{frame:?}")).collect()).unwrap_or_default();
    let expected_id3 = if target == TagType::Id3v2 {
        let desired = merge_id3(native.unwrap_or_default(), &before, &desired)?;
        desired.save_to_path(path, write_options(version))
            .map_err(|e| format!("写入临时副本 ID3 失败: {e}"))?;
        Some(desired)
    } else {
        // TagExt writes only this target, never read-only ID3 tags attached to FLAC, etc.
        desired.save_to_path(path, write_options(None))
            .map_err(|e| format!("写入临时副本标签失败: {e}"))?;
        None
    };
    OpenOptions::new().write(true).open(path).and_then(|f| f.sync_all())
        .map_err(|e| format!("同步临时副本失败: {e}"))?;
    on_progress("校验副本", 0, 1);
    let actual = read_tagged(path)?;
    if actual.file_type() != format { return Err("写后音频容器类型变化，已拒绝提交".into()); }
    let empty = Tag::new(target);
    let actual_tag = actual.tag(target).unwrap_or(&empty);
    if let Some(expected) = expected_id3 {
        let got = native_id3(path, format)?.unwrap_or_default();
        let expected_frames: Vec<_> = (&expected).into_iter().map(|frame| format!("{frame:?}")).collect();
        let mut got_frames: Vec<_> = (&got).into_iter().map(|frame| format!("{frame:?}")).collect();
        for original in &original_frames {
            if expected_frames.contains(original) {
                let position = got_frames.iter().position(|frame| frame == original)
                    .ok_or("原有非目标 ID3 帧无法精确保留，已拒绝提交")?;
                got_frames.remove(position);
            }
        }
        // Serialization equality checks flags, frame payloads, unknown frames and pictures.
        if version.is_some_and(|v| got.original_version() != v)
            || id3_bytes(&expected, version)? != id3_bytes(&got, version)?
        {
            return Err("ID3 写后校验失败：版本、歌词、图片或其他帧未被精确保留".into());
        }
    } else if tag_signature(&desired)? != tag_signature(actual_tag)? {
        return Err("写后标签校验失败：歌词、封面或无关字段发生变化".into());
    }
    // Explicitly check the requested text as well as its serialized representation.
    for key in keys(&desired).into_iter().chain(keys(&before)) {
        if !same_items(&desired, actual_tag, key) {
            return Err(format!("写后字段 {key:?} 回读不一致，已拒绝提交"));
        }
    }
    for other in file.tags().iter().filter(|tag| tag.tag_type() != target) {
        let got = actual.tag(other.tag_type()).ok_or("写后其他标签丢失")?;
        if tag_signature(other)? != tag_signature(got)? {
            return Err(format!("写后无关标签 {:?} 发生变化", other.tag_type()));
        }
    }
    Ok(true)
}

fn copy_chunks(
    path: &Path, temporary: &Path, expected: &Fingerprint, cancel: &AtomicBool,
    on_progress: &(dyn Fn(&str, u64, u64) + Sync),
) -> Result<(), String> {
    let mut source = File::open(path).map_err(|e| format!("打开原文件失败: {e}"))?;
    let mut copy = OpenOptions::new().create_new(true).read(true).write(true).open(temporary)
        .map_err(|e| format!("无法独占创建临时副本 {}: {e}", temporary.display()))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK_SIZE];
    let mut copied = 0u64;
    on_progress("复制中", 0, expected.size);
    loop {
        cancelled(cancel)?;
        let count = source.read(&mut buffer).map_err(|e| format!("读取原文件失败: {e}"))?;
        if count == 0 { break; }
        copy.write_all(&buffer[..count]).map_err(|e| format!("复制音频失败: {e}"))?;
        hash.update(&buffer[..count]);
        copied += count as u64;
        on_progress("复制中", copied, expected.size);
    }
    cancelled(cancel)?;
    if copied != expected.size || format!("{:x}", hash.finalize()) != expected.sha256 {
        return Err("原文件在复制期间发生变化，请重新预览".into());
    }
    copy.sync_all().map_err(|e| format!("同步复制文件失败: {e}"))?;
    Ok(())
}

#[cfg(windows)]
fn replace_file(path: &Path, temporary: &Path, backup: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    // Direct FFI keeps this module independent of the windows crate feature selection.
    #[link(name = "kernel32")]
    extern "system" {
        fn ReplaceFileW(replaced: *const u16, replacement: *const u16, backup: *const u16,
            flags: u32, exclude: *mut std::ffi::c_void, reserved: *mut std::ffi::c_void) -> i32;
    }
    fn wide(path: &Path) -> Result<Vec<u16>, String> {
        let mut value: Vec<_> = path.as_os_str().encode_wide().collect();
        if value.contains(&0) { return Err("文件路径包含 NUL".into()); }
        value.push(0); Ok(value)
    }
    let path_w = wide(path)?;
    let temporary_w = wide(temporary)?;
    let backup_w = wide(backup)?;
    // No IGNORE_MERGE_ERRORS: ACL/metadata failures must be reported, not hidden.
    let result = unsafe { ReplaceFileW(path_w.as_ptr(), temporary_w.as_ptr(), backup_w.as_ptr(),
        0, std::ptr::null_mut(), std::ptr::null_mut()) };
    if result == 0 { return Err(format!("ReplaceFileW 失败: {}", std::io::Error::last_os_error())); }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(path: &Path, temporary: &Path, backup: &Path) -> Result<(), String> {
    // The transaction owns an empty create_new reservation at `backup`.
    if let Err(error) = fs::rename(path, backup) {
        return Err(format!("保留原文件备份失败: {error}；备份路径可能仅为空预留"));
    }
    if let Err(error) = fs::rename(temporary, path) {
        return match fs::rename(backup, path) {
            Ok(()) => Err(format!("替换失败，已回滚原文件: {error}")),
            Err(rollback) => Err(format!("替换失败: {error}；回滚失败: {rollback}；原文件仍在备份路径")),
        };
    }
    Ok(())
}

fn transaction(
    path: &Path, expected: &Fingerprint, sources: &[(PathBuf, Fingerprint)], backup_id: &str, cancel: &AtomicBool,
    on_progress: &(dyn Fn(&str, u64, u64) + Sync),
    edit: impl FnOnce(&Path) -> Result<bool, String>,
) -> Result<Option<WriteOutcome>, String> {
    if !valid_backup_id(backup_id) { return Err("无效备份标识：仅允许 1–120 个字母、数字、横线或下划线".into()); }
    cancelled(cancel)?;
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("读取原文件信息失败: {e}"))?;
    if !metadata.file_type().is_file() { return Err("只允许修改普通音频文件，符号链接需使用其真实路径".into()); }
    if metadata.permissions().readonly() { return Err("原文件为只读，已拒绝修改".into()); }
    if &fingerprint(path, cancel)? != expected { return Err("文件指纹已变化，请重新预览；原文件未替换".into()); }
    let (temporary, backup) = recovery_paths(path, backup_id);
    if path_exists(&backup)? || path_exists(&temporary)? {
        return Err(format!("恢复路径已存在，拒绝覆盖；{}", paths_state(path, &temporary, &backup)));
    }
    let prepare = || -> Result<bool, String> {
        copy_chunks(path, &temporary, expected, cancel, on_progress)?;
        cancelled(cancel)?;
        on_progress("写入副本", 0, expected.size);
        let changed = edit(&temporary)?;
        cancelled(cancel)?;
        fs::set_permissions(&temporary, metadata.permissions()).map_err(|e| format!("复制文件权限失败: {e}"))?;
        OpenOptions::new().write(true).open(&temporary).and_then(|f| f.sync_all())
            .map_err(|e| format!("同步临时副本失败: {e}"))?;
        on_progress("校验原文件", expected.size, expected.size);
        for (source, source_expected) in sources {
            cancelled(cancel)?;
            let actual = fingerprint(source, cancel)
                .map_err(|e| format!("来源已变化，请重新预览：{}: {e}", source.display()))?;
            if actual != *source_expected {
                return Err(format!("来源已变化，请重新预览：{}", source.display()));
            }
        }
        if &fingerprint(path, cancel)? != expected { return Err("原文件在写入期间发生变化，请重新预览".into()); }
        if path_exists(&backup)? { return Err("备份路径在提交前被占用，拒绝覆盖".into()); }
        Ok(changed)
    };
    let changed = prepare().map_err(|e| format!("{e}；尚未提交；{}", paths_state(path, &temporary, &backup)))?;
    if !changed {
        fs::remove_file(&temporary).map_err(|e| format!("无变更，但临时副本清理失败: {e}"))?;
        return Ok(None);
    }
    // Cancellation is accepted up to this point. Once the commit notification is delivered,
    // always report the actual commit result, even if that callback requests cancellation.
    cancelled(cancel)?;
    on_progress("提交中", expected.size, expected.size);
    replace_file(path, &temporary, &backup)
        .map_err(|e| format!("{e}；提交状态需按恢复路径确认，恢复材料已保留；{}", paths_state(path, &temporary, &backup)))?;
    let mut warnings = Vec::new();
    let verify_cancel = AtomicBool::new(false);
    match fingerprint(&backup, &verify_cancel) {
        Ok(value) if value == *expected => {},
        Ok(_) => warnings.push("已提交，但备份指纹与预览不同；可能有外部程序在最终校验后改写，请保留备份与日志".into()),
        Err(e) => warnings.push(format!("已提交，但无法复核备份: {e}")),
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        if let Err(e) = File::open(parent).and_then(|f| f.sync_all()) {
            warnings.push(format!("文件已替换，但同步目录失败: {e}"));
        }
    }
    on_progress("已完成", expected.size, expected.size);
    Ok(Some(WriteOutcome { backup_path: backup, warnings }))
}

pub fn safe_write(
    request: &WriteRequest, cancel: &AtomicBool,
    on_progress: &(dyn Fn(&str, u64, u64) + Sync),
) -> Result<WriteOutcome, String> {
    with_path_lock(&request.path, || {
        if request.lyrics.is_none() && request.cover.is_none() { return Err("没有请求标签变更".into()); }
        let cover = request.cover.as_deref().map(validate_cover).transpose()?;
        transaction(&request.path, &request.expected, &request.sources, &request.backup_id, cancel, on_progress, |copy| {
            edit_copy(copy, on_progress, |tag| {
                if let Some(lyrics) = &request.lyrics { set_lyrics(tag, lyrics)?; }
                if let Some(picture) = cover { replace_front(tag, picture); }
                Ok(())
            })
        })?.ok_or_else(|| "请求未产生变更，未替换原文件".into())
    })
}

/// The legacy tag editor uses the same mutex and copy/verify/replace transaction.
/// Backups remain beside the audio; this function never recursively locks the path.
pub fn safe_edit(path: &Path, edit: impl FnOnce(&mut Tag) -> Result<(), String>) -> Result<(), String> {
    with_path_lock(path, || {
        let cancel = AtomicBool::new(false);
        let expected = fingerprint(path, &cancel)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_nanos();
        let id = format!("edit-{}-{now}-{}", std::process::id(), EDIT_ID.fetch_add(1, Ordering::Relaxed));
        let outcome = transaction(path, &expected, &[], &id, &cancel, &|_, _, _| {}, |copy| edit_copy(copy, &|_, _, _| {}, edit))?;
        if let Some(outcome) = outcome {
            if !outcome.warnings.is_empty() {
                return Err(format!("标签已提交，备份 {}；{}", outcome.backup_path.display(), outcome.warnings.join("；")));
            }
        }
        Ok(())
    })
}

#[cfg(test)]
#[path = "storage_tests.rs"]
mod storage_tests;
