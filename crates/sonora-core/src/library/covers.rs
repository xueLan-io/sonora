//! User-selected artwork lives beside the audio as well as in the profile cache.
use std::{
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    db::Db,
    error::{AppError, AppResult},
    models::Track,
};

const MAX_IMAGE: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverCandidate {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub url: String,
    pub page: String,
    pub duration_ms: u64,
    pub provider: String,
    #[serde(flatten)]
    pub quality: super::matching::MatchQuality,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CoverSearch {
    pub candidates: Vec<CoverCandidate>,
    pub warnings: Vec<String>,
}

static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Serialize)]
pub struct SavedCover {
    pub track: Track,
    pub sidecar_saved: bool,
}

pub fn sidecar_path(audio: &Path) -> PathBuf {
    let mut name = audio.as_os_str().to_owned();
    name.push(".sonora.cover");
    PathBuf::from(name)
}

fn is_image(bytes: &[u8]) -> bool {
    bytes.len() >= 32
        && (bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"\xff\xd8\xff"))
}

fn read_limited(reader: impl Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("文件过大，请选择小于 8 MiB 的封面".into());
    }
    Ok(bytes)
}

pub fn read_sidecar(audio: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(sidecar_path(audio)).ok()?;
    let bytes = read_limited(file, MAX_IMAGE).ok()?;
    is_image(&bytes).then_some(bytes)
}

/// 在线封面调用：逐个启用的具备封面能力的插件尝试，第一个成功为准。
fn cover_call(request: serde_json::Value, method: &str) -> Result<serde_json::Value, String> {
    let mut last_error = String::new();
    let plugins = crate::plugins::enabled_with_capability("cover_search");
    for plugin in &plugins {
        match plugin.call::<serde_json::Value>(method, request.clone()) {
            Ok(data) => return Ok(data),
            Err(error) => last_error = format!("{}：{error}", plugin.name),
        }
    }
    Err(if last_error.is_empty() {
        "在线封面由扩展插件提供：请将插件 dll 放入程序的 plugins 目录后重启".into()
    } else {
        last_error
    })
}

/// 在线封面检索与图片下载由扩展插件承担（`covers_search` / `covers_fetch`）；
/// 候选打分、排序与本地保存保留在核心。插件未安装时返回统一的安装提示。
pub fn search(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    source: &str,
) -> Result<CoverSearch, String> {
    if title.trim().is_empty() || title.chars().count() > 200 || artist.chars().count() > 200 {
        return Err("请填写歌名，歌名与歌手各不超过 200 字".into());
    }
    if !["all", "apple", "netease"].contains(&source) {
        return Err("未知封面来源".into());
    }
    let raw = cover_call(serde_json::json!({
        "title": title, "artist": artist, "album": album,
        "duration_ms": duration_ms, "source": source,
    }), "covers_search")?;
    let mut result: CoverSearch = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    for row in &mut result.candidates {
        row.quality = super::matching::quality(
            (title, artist, album, duration_ms),
            (&row.title, &row.artist, &row.album, row.duration_ms),
        );
    }
    rank_candidates(&mut result.candidates);
    Ok(result)
}

fn rank_candidates(rows: &mut Vec<CoverCandidate>) {
    rows.sort_by_key(|c| std::cmp::Reverse((c.quality.automatic, c.quality.score)));
    let mut seen = std::collections::HashSet::new();
    // Rank before deduplication: the first song returned for an album may be unrelated.
    rows.retain(|c| seen.insert(c.url.clone()));
    rows.truncate(24);
}

pub fn download(url: &str) -> Result<Vec<u8>, String> {
    let data = cover_call(serde_json::json!({"url": url}), "covers_fetch")?;
    let encoded = data["bytes_base64"]
        .as_str()
        .ok_or("插件未返回封面数据")?;
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| e.to_string())?;
    if !is_image(&bytes) {
        return Err("封面内容不是 JPEG 或 PNG 图片".into());
    }
    Ok(bytes)
}

pub fn read_image(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = read_limited(
        std::fs::File::open(path).map_err(|e| e.to_string())?,
        MAX_IMAGE,
    )?;
    if !is_image(&bytes) {
        return Err("请选择 JPEG 或 PNG 图片".into());
    }
    Ok(bytes)
}

// ── 缩略图 ────────────────────────────────────────────────────────────────
// 列表行和专辑网格不需要原图。原图常见 1000–3000px，解码后每张 4–36 MB；
// 百来张就能把 Chromium 的图像解码缓存（桌面硬上限 256 MiB）连同 DOM 里
// pinned 的位图一起撑满——实测主窗渲染器 404 MB 与此吻合。
// 这里按长边 96 / 320 各存一档，前端按用途取；播放页与封面编辑器继续用原图。
pub const THUMB_SIZES: [u32; 2] = [96, 320];
const THUMB_QUALITY: u8 = 82;

/// `covers/<hash>.jpg` → `covers/thumbs/<hash>_<size>.jpg`
pub fn thumb_path(cover: &Path, size: u32) -> Option<PathBuf> {
    let parent = cover.parent()?;
    // 误把 thumbs 里的文件再套一层 thumbs 时直接拒绝
    if parent.file_name().is_some_and(|name| name == "thumbs") {
        return None;
    }
    let stem = cover.file_stem()?.to_string_lossy().into_owned();
    Some(parent.join("thumbs").join(format!("{stem}_{size}.jpg")))
}

fn write_thumb(cover: &Path, size: u32) -> Option<PathBuf> {
    let target = thumb_path(cover, size)?;
    if target.is_file() {
        return Some(target);
    }
    let bytes = std::fs::read(cover).ok()?;
    // JPEG/PNG 之外的格式（或损坏文件）返回 Err，前端会回退原图
    let decoded = image::load_from_memory(&bytes).ok()?;
    let thumb = decoded.thumbnail(size, size).to_rgb8();
    std::fs::create_dir_all(target.parent()?).ok()?;
    // 先写临时文件再改名：前端可能正读到一半，不能让它看到残缺的 JPEG。
    let temporary = target.with_extension("jpg.tmp");
    let written = (|| -> Option<()> {
        let file = std::fs::File::create(&temporary).ok()?;
        let mut writer = std::io::BufWriter::new(file);
        {
            let mut encoder =
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, THUMB_QUALITY);
            encoder.encode_image(&thumb).ok()?;
        }
        std::io::Write::flush(&mut writer).ok()?;
        Some(())
    })();
    if written.is_none() {
        let _ = std::fs::remove_file(&temporary);
        return None;
    }
    std::fs::rename(&temporary, &target).ok()?;
    Some(target)
}

/// 幂等：缺哪档补哪档。失败静默（前端回退原图，不影响可用性）。
pub fn ensure_thumbs(cover: &Path) {
    for &size in &THUMB_SIZES {
        let missing = thumb_path(cover, size).is_some_and(|path| !path.is_file());
        if missing {
            let _ = write_thumb(cover, size);
        }
    }
}

/// 老库回填：遍历封面缓存目录，只处理缺缩略图的文件。
/// 每张之间留一点间隔，避免首次启动时解码线程把磁盘 IO 打满。
pub fn backfill(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut done = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
            continue;
        }
        let missing = THUMB_SIZES
            .iter()
            .any(|&size| thumb_path(&path, size).is_some_and(|p| !p.is_file()));
        if !missing {
            continue;
        }
        ensure_thumbs(&path);
        done += 1;
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    done
}

pub fn assign(db: &Db, covers: &Path, id: &str, bytes: &[u8]) -> AppResult<SavedCover> {
    let _guard = WRITE_LOCK
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let track = db.track(id)?.ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    crate::tag_tools::storage::with_path_lock(Path::new(&track.path), || {
        assign_inner(db, covers, id, bytes).map_err(|e| e.to_string())
    }).map_err(AppError::Other)
}

pub fn assign_missing(
    db: &Db,
    covers: &Path,
    id: &str,
    bytes: &[u8],
) -> AppResult<Option<SavedCover>> {
    let _guard = WRITE_LOCK
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let track = db
        .track(id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    if has_cover(&track) {
        return Ok(None);
    }
    let path = PathBuf::from(&track.path);
    crate::tag_tools::storage::with_path_lock(&path, || {
        assign_inner(db, covers, id, bytes).map(Some).map_err(|e| e.to_string())
    }).map_err(AppError::Other)
}

pub fn has_cover(track: &Track) -> bool {
    track
        .cover_path
        .as_deref()
        .is_some_and(|p| Path::new(p).is_file())
        || sidecar_path(Path::new(&track.path)).is_file()
}

/// 批量内嵌后把封面收进资料库缓存：只更新 cover_path 指向的缓存副本，
/// 不写旁车文件（封面已内嵌进音频，旁车会反向覆盖内嵌结果）。
pub fn adopt_embedded(db: &Db, covers: &Path, id: &str, bytes: &[u8]) -> AppResult<Track> {
    let _guard = WRITE_LOCK
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    let mut track = db
        .track(id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    if bytes.len() as u64 > MAX_IMAGE || !is_image(bytes) {
        return Err(AppError::Invalid(
            "封面不是有效的 JPEG/PNG，或超过 8 MiB".into(),
        ));
    }
    track.cover_path = Some(
        super::save_cover(covers, bytes)
            .ok_or_else(|| AppError::Other("封面缓存写入失败".into()))?,
    );
    db.upsert_track(&track)?;
    Ok(track)
}

fn assign_inner(db: &Db, covers: &Path, id: &str, bytes: &[u8]) -> AppResult<SavedCover> {
    if bytes.len() as u64 > MAX_IMAGE || !is_image(bytes) {
        return Err(AppError::Invalid(
            "封面不是有效的 JPEG/PNG，或超过 8 MiB".into(),
        ));
    }
    let mut track = db
        .track(id)?
        .ok_or_else(|| AppError::NotFound("曲目不存在".into()))?;
    track.cover_path = Some(
        super::save_cover(covers, bytes)
            .ok_or_else(|| AppError::Other("封面缓存写入失败".into()))?,
    );
    let path = sidecar_path(Path::new(&track.path));
    let temporary = path.with_extension(format!("cover-{}", crate::util::new_id()));
    let sidecar_saved = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, &path)
    })()
    .is_ok();
    if !sidecar_saved {
        let _ = std::fs::remove_file(&temporary);
    }
    db.upsert_track(&track)?;
    Ok(SavedCover {
        track,
        sidecar_saved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Requires live public cover providers"]
    fn live_cover_sources_rank_and_download_japanese_and_chinese_music() {
        for (title, artist, album, duration) in [
            (
                "奥底に眠るルーツ",
                "ずっと真夜中でいいのに。",
                "ぐされ",
                263840,
            ),
            ("晴天", "周杰伦", "叶惠美", 269000),
        ] {
            let result = search(title, artist, album, duration, "all").unwrap();
            eprintln!(
                "{title}: {} results; warnings: {:?}",
                result.candidates.len(),
                result.warnings
            );
            for row in result.candidates.iter().take(4) {
                eprintln!(
                    "{} / {} / {} / {} / {} / automatic={}",
                    row.provider,
                    row.title,
                    row.artist,
                    row.album,
                    row.quality.score,
                    row.quality.automatic
                );
            }
            let row = result
                .candidates
                .iter()
                .find(|c| c.quality.automatic)
                .expect("No reliable live cover match");
            assert!(is_image(&download(&row.url).unwrap()));
            assert!(
                result
                    .candidates
                    .iter()
                    .any(|c| c.provider.starts_with("Apple")),
                "Apple source did not return candidates"
            );
            assert!(
                result.candidates.iter().any(|c| c.provider == "网易云音乐"),
                "Netease source did not return candidates"
            );
        }
    }
    #[test]
    fn best_song_metadata_is_chosen_before_deduplicating_shared_album_art() {
        let make = |title: &str| CoverCandidate {
            title: title.into(),
            artist: "Artist".into(),
            album: "Album".into(),
            url: "https://is1-ssl.mzstatic.com/shared.jpg".into(),
            page: String::new(),
            duration_ms: 200000,
            provider: "Apple".into(),
            quality: super::super::matching::quality(
                ("Target", "Artist", "Album", 200000),
                (title, "Artist", "Album", 200000),
            ),
        };
        let mut rows = vec![make("Unrelated"), make("Target")];
        rank_candidates(&mut rows);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Target");
        assert!(rows[0].quality.automatic);
    }
    #[test]
    fn rejects_large_or_non_image_sidecars() {
        assert!(read_limited(&[0; 33][..], 32).is_err());
        assert!(!is_image(b"<html>Not an image, even if named .jpg</html>"));
        assert_eq!(
            sidecar_path(Path::new("a.flac")),
            PathBuf::from("a.flac.sonora.cover")
        );
    }

    #[test]
    fn artwork_survives_rescan_restart_and_profile_change_without_audio_mutation() {
        let root = std::env::temp_dir().join(format!("sonora-cover-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let audio = root.join("sample.wav");
        let samples = vec![0u8; 88200];
        let mut wave = b"RIFF".to_vec();
        wave.extend_from_slice(&(36u32 + samples.len() as u32).to_le_bytes());
        wave.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wave.extend_from_slice(&44100u32.to_le_bytes());
        wave.extend_from_slice(&88200u32.to_le_bytes());
        wave.extend_from_slice(b"\x02\0\x10\0data");
        wave.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        wave.extend_from_slice(&samples);
        std::fs::write(&audio, &wave).unwrap();
        let db_path = root.join("profile/library.redb");
        let cache = root.join("profile/covers");
        let db = Db::open(&db_path).unwrap();
        let scan = |db: &Db, cache: &Path| {
            super::super::scan_files(db, std::slice::from_ref(&audio), cache, Default::default(), &|_, _, _| {}, &std::sync::atomic::AtomicBool::new(false))
                .unwrap()
        };
        scan(&db, &cache);
        let track = db.all_tracks().unwrap().remove(0);
        db.update_stats(&track.id, |s| {
            s.favorite = true;
            s.rating = 4;
        })
        .unwrap();
        let png = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
            0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let saved = assign(&db, &cache, &track.id, &png).unwrap();
        assert!(saved.sidecar_saved);
        assert_eq!(std::fs::read(&audio).unwrap(), wave);
        std::fs::remove_file(saved.track.cover_path.unwrap()).unwrap();
        scan(&db, &cache);
        assert_eq!(db.all_tracks().unwrap().len(), 1);
        assert_eq!(read_sidecar(&audio).unwrap(), png);
        drop(db);
        let db = Db::open(&db_path).unwrap();
        assert!(db.stats(&track.id).unwrap().favorite);
        assert_eq!(db.stats(&track.id).unwrap().rating, 4);
        drop(db);
        let other = Db::open(&root.join("other/library.redb")).unwrap();
        scan(&other, &root.join("other/covers"));
        let recovered = other.all_tracks().unwrap().remove(0);
        assert_eq!(recovered.id, track.id);
        assert_eq!(std::fs::read(recovered.cover_path.unwrap()).unwrap(), png);
        assert_eq!(std::fs::read(&audio).unwrap(), wave);
        drop(other);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// 验收：同一张封面设置给多首歌，缓存目录只新增一个文件。
    #[test]
    fn identical_artwork_is_stored_once_across_tracks() {
        let root = std::env::temp_dir().join(format!("sonora-cover-dedupe-{}", crate::util::new_id()));
        let cache = root.join("data/covers");
        std::fs::create_dir_all(&cache).unwrap();
        let db = Db::open(&root.join("library.redb")).unwrap();
        let png = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
            0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let mut paths = Vec::new();
        for index in 0..3 {
            let audio = root.join(format!("song-{index}.wav"));
            std::fs::write(&audio, format!("audio-{index}")).unwrap();
            let track = Track {
                id: format!("track-{index}"),
                path: audio.to_string_lossy().into_owned(),
                ..Default::default()
            };
            db.upsert_track(&track).unwrap();
            let saved = assign(&db, &cache, &track.id, &png).unwrap();
            paths.push(saved.track.cover_path.unwrap());
        }
        // 三首歌指向同一个绝对路径
        assert!(paths.windows(2).all(|pair| pair[0] == pair[1]), "{paths:?}");
        // 缓存目录里只有一份封面（thumbs 是目录，不计）
        let covers: Vec<_> = std::fs::read_dir(&cache)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().is_file())
            .collect();
        assert_eq!(covers.len(), 1, "同一张图只应落一份：{covers:?}");
        assert_eq!(
            std::fs::read(&paths[0]).unwrap(),
            png,
            "缓存文件内容必须与图片字节一致（内容寻址）"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn thumbs_are_generated_downscaled_and_idempotent() {
        let root = std::env::temp_dir().join(format!("sonora-thumb-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let cover = root.join("0123456789abcdef.jpg");
        // 造一张 600×400 的渐变 JPEG，模拟"原图远大于展示尺寸"的常见情况
        let source = image::RgbImage::from_fn(600, 400, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut original = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut original, 92)
            .encode_image(&source)
            .unwrap();
        std::fs::write(&cover, &original).unwrap();

        ensure_thumbs(&cover);
        for size in THUMB_SIZES {
            let path = thumb_path(&cover, size).unwrap();
            assert!(path.is_file(), "{size} 档缩略图应存在");
            let thumb = image::open(&path).unwrap();
            assert!(thumb.width() <= size && thumb.height() <= size, "长边不应超过 {size}");
            assert!(
                std::fs::metadata(&path).unwrap().len() < original.len() as u64,
                "缩略图应小于原图"
            );
        }

        // 幂等：重复调用不改文件
        let first = std::fs::read(thumb_path(&cover, 96).unwrap()).unwrap();
        ensure_thumbs(&cover);
        assert_eq!(first, std::fs::read(thumb_path(&cover, 96).unwrap()).unwrap());

        // 非图片文件不产生缩略图，也不 panic
        let broken = root.join("broken.jpg");
        std::fs::write(&broken, b"not an image").unwrap();
        ensure_thumbs(&broken);
        assert!(!thumb_path(&broken, 96).unwrap().exists());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn thumb_path_never_nests_inside_thumbs() {
        let inside = PathBuf::from("covers/thumbs/a_96.jpg");
        assert_eq!(thumb_path(&inside, 96), None);
        let normal = PathBuf::from("covers/a.jpg");
        assert_eq!(
            thumb_path(&normal, 320),
            Some(PathBuf::from("covers/thumbs/a_320.jpg"))
        );
    }

    /// 手工排查用：对真实资料目录跑一次回填。
    /// `SONORA_BACKFILL_DIR="...\data\covers" cargo test --lib --offline backfill_real_dir -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn backfill_real_dir() {
        let Ok(dir) = std::env::var("SONORA_BACKFILL_DIR") else {
            eprintln!("未设置 SONORA_BACKFILL_DIR");
            return;
        };
        let done = backfill(Path::new(&dir));
        eprintln!("回填 {done} 张：{dir}");
    }

    #[test]
    fn backfill_skips_files_that_already_have_both_sizes() {
        let root = std::env::temp_dir().join(format!("sonora-thumb-bf-{}", crate::util::new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let cover = root.join("abc.jpg");
        let source = image::RgbImage::from_fn(120, 120, |x, y| {
            image::Rgb([(x % 256) as u8, y as u8, 0])
        });
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .encode_image(&source)
            .unwrap();
        std::fs::write(&cover, &bytes).unwrap();

        assert_eq!(backfill(&root), 1, "首次应回填 1 张");
        assert_eq!(backfill(&root), 0, "补齐后不应重复处理");
        assert!(std::fs::read_dir(root.join("thumbs")).unwrap().count() >= 2);
        std::fs::remove_dir_all(root).unwrap();
    }
}
