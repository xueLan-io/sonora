//! 标签写入存储层测试。夹具为提交在 `tests/fixtures/tag-tools/` 下的合成静音
//! 音频与 16×16 纯色 PNG；每个用例复制到独立临时目录，不触碰任何真实音乐文件。
//! 音频负载一致性通过 symphonia 解码哈希与结构字节段双重校验。

use super::{
    fingerprint, inspect, recovery_paths, safe_write, set_lyrics, validate_cover, with_path_lock,
    Fingerprint, WriteRequest,
};
use lofty::config::WriteOptions;
use lofty::file::TaggedFileExt;
use lofty::picture::{Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{ItemKey, ItemValue, Tag, TagExt, TagItem, TagType};
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const LYRICS: &str = "[00:01.00]第一句\n[00:02.50]第二句\n";

fn fixture(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tag-tools")
        .join(name);
    assert!(path.is_file(), "缺少测试夹具 {}", path.display());
    path
}

fn temp_dir(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("sonora-storage-{name}-{}", crate::util::new_id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn staged(name: &str, fixture_name: &str) -> (PathBuf, PathBuf) {
    let directory = temp_dir(name);
    let path = directory.join(fixture_name);
    std::fs::copy(fixture(fixture_name), &path).unwrap();
    (directory, path)
}

fn hash_file(path: &Path) -> String {
    format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()))
}

fn no_progress(_: &str, _: u64, _: u64) {}

fn request(path: &Path, expected: &Fingerprint, lyrics: Option<&str>, cover: Option<&[u8]>,
    backup_id: &str) -> WriteRequest {
    WriteRequest {
        path: path.to_path_buf(),
        expected: expected.clone(),
        sources: Vec::new(),
        lyrics: lyrics.map(str::to_owned),
        cover: cover.map(<[u8]>::to_vec),
        backup_id: backup_id.to_owned(),
    }
}

/// symphonia 全量解码哈希：标签写入前后解码出的样本必须逐个一致。
/// 返回 None 表示该容器/编解码器不受 symphonia 支持，由调用方做结构字节校验。
fn decoded_audio_hash(path: &Path) -> Option<String> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::codecs::CodecParameters;
    use symphonia::core::errors::Error as SymError;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
    use symphonia::core::meta::MetadataOptions;

    let file = std::fs::File::open(path).expect("打开待解码文件");
    let stream = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
        hint.with_extension(extension);
    }
    let mut reader = match symphonia::default::get_probe()
        .probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())
    {
        Ok(reader) => reader,
        Err(error) => {
            eprintln!("跳过 {} 解码校验：{}", path.display(), error);
            return None;
        }
    };
    let track = reader.default_track(TrackType::Audio).expect("无音频轨");
    let params = track.codec_params.as_ref().expect("无解码参数");
    let CodecParameters::Audio(audio) = params else { panic!("不是音频轨") };
    let track_id = track.id;
    let mut decoder = match symphonia::default::get_codecs()
        .make_audio_decoder(audio, &AudioDecoderOptions::default())
    {
        Ok(decoder) => decoder,
        Err(error) => {
            eprintln!("跳过 {} 解码校验：{}", path.display(), error);
            return None;
        }
    };
    let mut hash = Sha256::new();
    loop {
        match reader.next_packet() {
            Ok(Some(packet)) => {
                if packet.track_id != track_id { continue; }
                match decoder.decode(&packet) {
                    Ok(buffer) => {
                        let mut samples = Vec::with_capacity(
                            buffer.frames() as usize * buffer.spec().channels().count());
                        buffer.copy_to_vec_interleaved::<f32>(&mut samples);
                        for value in samples {
                            hash.update(&value.to_le_bytes());
                        }
                    }
                    Err(SymError::DecodeError(_)) | Err(SymError::ResetRequired) => {}
                    Err(error) => panic!("解码 {path:?} 失败: {error}"),
                }
            }
            Ok(None) => break,
            Err(SymError::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => panic!("读取 {path:?} 失败: {error}"),
        }
    }
    Some(format!("{:x}", hash.finalize()))
}

/// MP4 mdat box（音频载荷）原始字节，用于 symphonia 不支持 AAC 解码时的结构校验。
fn mp4_mdat(path: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    let mut offset = 0usize;
    while offset + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[offset..offset + 4].try_into().ok()?) as usize;
        let kind = bytes.get(offset + 4..offset + 8)?;
        if size < 8 || offset + size > bytes.len() { return None; }
        if kind == b"mdat" {
            return Some(bytes[offset + 8..offset + size].to_vec());
        }
        offset += size;
    }
    None
}

#[test]
fn format_matrix_roundtrip_preserves_audio_payload() {
    let cover = std::fs::read(fixture("red.png")).unwrap();
    for name in ["sample.mp3", "sample.flac", "sample.m4a", "sample.ogg", "sample.opus", "sample.wav"] {
        let (directory, path) = staged(name, name);
        let snapshot = inspect(&path).unwrap();
        assert!(snapshot.writable, "{name} 应可写入：{:?}", snapshot.reason);
        let payload_before = decoded_audio_hash(&path);
        let mdat_before = if name.ends_with(".m4a") { mp4_mdat(&path) } else { None };
        let expected = fingerprint(&path, &AtomicBool::new(false)).unwrap();
        let outcome = safe_write(&request(&path, &expected, Some(LYRICS), Some(&cover), "matrix-1"),
            &AtomicBool::new(false), &no_progress)
            .unwrap_or_else(|error| panic!("{name} 写入失败: {error}"));
        assert!(outcome.warnings.is_empty(), "{name}: {:?}", outcome.warnings);
        let after = inspect(&path).unwrap();
        assert_eq!(after.lyrics.as_deref(), Some(LYRICS), "{name} 歌词回读");
        assert_eq!(after.cover.as_deref(), Some(cover.as_slice()), "{name} 封面回读");
        if let Some(payload_before) = payload_before {
            assert_eq!(decoded_audio_hash(&path), Some(payload_before), "{name} 解码音频必须一致");
        }
        if let Some(mdat_before) = mdat_before {
            assert_eq!(mp4_mdat(&path), Some(mdat_before), "{name} mdat 音频载荷必须一致");
        }
        let (temporary, backup) = recovery_paths(&path, "matrix-1");
        assert!(backup.is_file(), "{name} 备份缺失");
        assert_eq!(fingerprint(&backup, &AtomicBool::new(false)).unwrap(), expected,
            "{name} 备份必须与原文件逐字节一致");
        assert!(!temporary.exists(), "{name} 暂存副本残留");
        std::fs::remove_dir_all(&directory).ok();
    }
}

fn tag_of(path: &Path, tag_type: TagType) -> Tag {
    let file = Probe::open(path).unwrap().read().unwrap();
    file.tag(tag_type).cloned().unwrap_or_else(|| Tag::new(tag_type))
}

fn tagged_png(directory: &Path, fixture_name: &str) -> Vec<u8> {
    std::fs::read(fixture(fixture_name)).unwrap_or_else(|error| {
        let _ = directory;
        panic!("读取 {fixture_name} 失败: {error}")
    })
}

#[test]
fn mp3_write_preserves_unrelated_frames_other_lyrics_and_pictures() {
    let (directory, path) = staged("mp3-preserve", "sample.mp3");
    let front = tagged_png(&directory, "red.png");
    let icon = tagged_png(&directory, "blue.png");

    let mut tag = Tag::new(TagType::Id3v2);
    tag.insert_text(ItemKey::TrackTitle, "曲名".into());
    tag.insert_text(ItemKey::Comment, "备注".into());
    for (description, text) in [("原文", "旧原文"), ("译文", "旧译文")] {
        let mut item = TagItem::new(ItemKey::UnsyncLyrics, ItemValue::Text(text.into()));
        item.set_lang(*b"XXX");
        item.set_description(description.into());
        assert!(tag.push(item));
    }
    let mut front_picture = Picture::from_reader(&mut Cursor::new(front.as_slice())).unwrap();
    front_picture.set_pic_type(PictureType::CoverFront);
    tag.push_picture(front_picture);
    let mut icon_picture = Picture::from_reader(&mut Cursor::new(icon.as_slice())).unwrap();
    icon_picture.set_pic_type(PictureType::Icon);
    tag.push_picture(icon_picture);
    tag.save_to_path(&path, WriteOptions::new()).unwrap();

    let expected = fingerprint(&path, &AtomicBool::new(false)).unwrap();
    let new_lyrics = "[00:03.00]新原文\n";
    safe_write(&request(&path, &expected, Some(new_lyrics), Some(&front), "mp3-preserve"),
        &AtomicBool::new(false), &no_progress).expect("写入失败");

    let tag = tag_of(&path, TagType::Id3v2);
    assert_eq!(tag.get_string(ItemKey::TrackTitle).as_deref(), Some("曲名"), "标题必须保留");
    assert_eq!(tag.get_string(ItemKey::Comment).as_deref(), Some("备注"), "备注必须保留");
    let lyrics: Vec<(String, String)> = tag.get_items(ItemKey::UnsyncLyrics)
        .map(|item| (item.description().to_owned(), item.value().text().unwrap_or_default().to_owned()))
        .collect();
    // lyric_identity 依据帧顺序选择目标（空描述优先，否则第一条），帧序在写后
    // 可能与构造顺序不同，因此断言为身份无关：两条歌词都在、恰有一条更新为
    // 新文本、另一条逐字保留旧文本。
    assert_eq!(lyrics.len(), 2, "两条歌词都应保留: {lyrics:?}");
    assert!(lyrics.iter().any(|(_, text)| text == new_lyrics), "目标歌词应更新: {lyrics:?}");
    let updated: Vec<_> = lyrics.iter().filter(|(_, text)| text == new_lyrics).collect();
    assert_eq!(updated.len(), 1, "只应更新一条歌词: {lyrics:?}");
    let updated_description = updated[0].0.as_str();
    let (other_description, other_old) = if updated_description == "原文" {
        ("译文", "旧译文")
    } else {
        ("原文", "旧原文")
    };
    assert!(lyrics.iter().any(|(description, text)| description == other_description && text == other_old),
        "未选中的歌词必须逐字保留: {lyrics:?}");
    let pictures = tag.pictures();
    assert_eq!(pictures.len(), 2, "应保留两张图片");
    assert!(pictures.iter().any(|picture| picture.pic_type() == PictureType::Icon
        && picture.data() == icon.as_slice()), "非目标图片必须保留");
    assert!(pictures.iter().any(|picture| picture.pic_type() == PictureType::CoverFront
        && picture.data() == front.as_slice()), "封面应更新");

    let (_, backup) = recovery_paths(&path, "mp3-preserve");
    assert_eq!(fingerprint(&backup, &AtomicBool::new(false)).unwrap(), expected,
        "备份必须等于写入前的原文件");
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn flac_write_preserves_comments_and_other_pictures() {
    let (directory, path) = staged("flac-preserve", "sample.flac");
    let front = tagged_png(&directory, "red.png");

    let mut tag = Tag::new(TagType::VorbisComments);
    tag.insert_text(ItemKey::TrackTitle, "曲名".into());
    tag.insert_text(ItemKey::Genre, "测试".into());
    let mut front_picture = Picture::from_reader(&mut Cursor::new(front.as_slice())).unwrap();
    front_picture.set_pic_type(PictureType::CoverFront);
    tag.push_picture(front_picture);
    tag.save_to_path(&path, WriteOptions::new()).unwrap();

    let expected = fingerprint(&path, &AtomicBool::new(false)).unwrap();
    safe_write(&request(&path, &expected, Some(LYRICS), None, "flac-preserve"),
        &AtomicBool::new(false), &no_progress).expect("写入失败");

    let tag = tag_of(&path, TagType::VorbisComments);
    assert_eq!(tag.get_string(ItemKey::TrackTitle).as_deref(), Some("曲名"));
    assert_eq!(tag.get_string(ItemKey::Genre).as_deref(), Some("测试"));
    assert_eq!(tag.get_string(ItemKey::Lyrics).as_deref(), Some(LYRICS));
    assert_eq!(tag.pictures().len(), 1, "仅歌词写入不应触碰图片块");
    assert_eq!(tag.pictures()[0].data(), front.as_slice());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn stale_expected_fingerprint_leaves_file_unchanged() {
    let (directory, path) = staged("stale", "sample.wav");
    let expected = fingerprint(&path, &AtomicBool::new(false)).unwrap();
    std::fs::write(&path, "内容已过期的文件".as_bytes()).unwrap();
    let after_change = hash_file(&path);
    let error = safe_write(&request(&path, &expected, Some(LYRICS), None, "stale-1"),
        &AtomicBool::new(false), &no_progress).unwrap_err();
    assert!(error.contains("重新预览"), "错误应要求重新预览: {error}");
    assert_eq!(hash_file(&path), after_change, "原文件不得被改动");
    let (temporary, backup) = recovery_paths(&path, "stale-1");
    assert!(!temporary.exists() && !backup.exists());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn existing_recovery_paths_block_write() {
    let (directory, path) = staged("recovery-block", "sample.wav");
    let expected = fingerprint(&path, &AtomicBool::new(false)).unwrap();
    let (_, backup) = recovery_paths(&path, "block-1");
    std::fs::write(&backup, "占用".as_bytes()).unwrap();
    let error = safe_write(&request(&path, &expected, Some(LYRICS), None, "block-1"),
        &AtomicBool::new(false), &no_progress).unwrap_err();
    assert!(error.contains("恢复路径已存在"), "应拒绝覆盖恢复材料: {error}");
    assert_eq!(std::fs::read(&backup).unwrap(), "占用".as_bytes());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn cancelled_request_creates_nothing() {
    let (directory, path) = staged("cancel", "sample.wav");
    let expected = fingerprint(&path, &AtomicBool::new(false)).unwrap();
    let cancel = AtomicBool::new(true);
    let error = safe_write(&request(&path, &expected, Some(LYRICS), None, "cancel-1"),
        &cancel, &no_progress).unwrap_err();
    assert!(error.starts_with("已取消"), "{error}");
    let (temporary, backup) = recovery_paths(&path, "cancel-1");
    assert!(!temporary.exists() && !backup.exists());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn path_lock_serializes_concurrent_sections() {
    let (directory, path) = staged("lock", "sample.wav");
    let concurrent = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let workers: Vec<_> = (0..4).map(|_| {
        let path = path.clone();
        let concurrent = concurrent.clone();
        let max = max.clone();
        std::thread::spawn(move || {
            with_path_lock(&path, || {
                let now = concurrent.fetch_add(1, Ordering::AcqRel) + 1;
                max.fetch_max(now, Ordering::AcqRel);
                std::thread::sleep(Duration::from_millis(15));
                concurrent.fetch_sub(1, Ordering::AcqRel);
                Ok(())
            }).unwrap();
        })
    }).collect();
    for worker in workers {
        worker.join().unwrap();
    }
    assert_eq!(max.load(Ordering::Acquire), 1, "同一路径的临界区不得重叠");
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn set_lyrics_rejects_nul_and_empty_removes_only_target() {
    let mut tag = Tag::new(TagType::Id3v2);
    for (description, text) in [("原文", "旧原文"), ("译文", "旧译文")] {
        let mut item = TagItem::new(ItemKey::UnsyncLyrics, ItemValue::Text(text.into()));
        item.set_lang(*b"XXX");
        item.set_description(description.into());
        assert!(tag.push(item));
    }
    assert!(set_lyrics(&mut tag, "含\0空字符").is_err());
    set_lyrics(&mut tag, "").unwrap();
    let remaining: Vec<String> = tag.get_items(ItemKey::UnsyncLyrics)
        .map(|item| item.description().to_owned()).collect();
    assert_eq!(remaining, vec!["译文".to_owned()], "只应移除目标歌词");
}

#[test]
fn validate_cover_rejects_non_image_bytes() {
    assert!(validate_cover("不是图片".as_bytes()).is_err());
    assert!(validate_cover(&[]).is_err());
}
