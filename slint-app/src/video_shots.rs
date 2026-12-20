//! MV 封面与分辨率：Slint 壳的等价实现（src-tauri 的 video_shell.rs 用 Shell COM，
//! 这里退化为随包 ffmpeg 抽帧——免 windows 依赖，mkv/avi 等容器反而覆盖更全）。
//! 缓存目录与原版共用 `data/video-covers`：兼容原版 `<sha>.bmp`（路径:大小:修改时间
//! 的 sha256）与手动封面 `custom-<sha>.png`，新生成的抽帧图写 `<sha>.png`。
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// 手动指定封面（原版 set_video_thumbnail 写入的 custom: 路径哈希）。
fn custom_cover_path(data_dir: &Path, video: &Path) -> PathBuf {
    let key = format!("custom:{}", video.display());
    data_dir
        .join("video-covers")
        .join(format!("{:x}.png", Sha256::digest(key.as_bytes())))
}

/// 缩略图缓存键：与 src-tauri video_thumbnail 完全同款（路径:大小:修改时间）。
fn cache_key(video: &Path) -> Option<String> {
    let meta = std::fs::metadata(video).ok()?;
    let modified = meta
        .modified()
        .ok()
        .map(|t| format!("{t:?}"))
        .unwrap_or_default();
    Some(format!("{}:{}:{}", video.display(), meta.len(), modified))
}

/// 按 90° 步进顺时针旋转 RGBA 像素（0/90/180/270，其它角度按 0 处理）。
/// 返回 (宽, 高, RGBA 字节)。用于 S017 画面旋转（渲染 API 不吃 mpv 的 video-rotate）
/// 与「用当前帧做封面」时的同角度保存。
pub fn rotate_rgba(width: u32, height: u32, data: &[u8], rotation: u32) -> (u32, u32, Vec<u8>) {
    let rot = rotation % 360 / 90 * 90;
    if rot == 0 {
        return (width, height, data.to_vec());
    }
    let (w, h) = (width as usize, height as usize);
    let (nw, nh) = if rot == 180 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; nw * nh * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let (dx, dy) = match rot {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                _ => (y, w - 1 - x),
            };
            let dst = (dy * nw + dx) * 4;
            out[dst..dst + 4].copy_from_slice(&data[src..src + 4]);
        }
    }
    (nw as u32, nh as u32, out)
}

/// 把内核最新一帧（16 字节头 + RGBA）按当前旋转角保存为手动 MV 封面
///（自定义封面路径与 `cover()` 的 custom: 键一致，下次加载优先命中）。
pub fn save_frame_cover(
    data_dir: &Path,
    video: &Path,
    frame: &[u8],
    rotation: u32,
) -> Result<PathBuf, String> {
    if frame.len() < 16 {
        return Err("当前没有可保存的画面".into());
    }
    let width = u32::from_le_bytes(frame[0..4].try_into().map_err(|_| "帧宽无效")?);
    let height = u32::from_le_bytes(frame[4..8].try_into().map_err(|_| "帧高无效")?);
    let need = 16usize + width as usize * height as usize * 4;
    if width == 0 || height == 0 || frame.len() < need {
        return Err("当前没有可保存的画面".into());
    }
    let (rw, rh, rgba) = rotate_rgba(width, height, &frame[16..need], rotation);
    let img = image::RgbaImage::from_raw(rw, rh, rgba).ok_or("画面数据无效")?;
    let path = custom_cover_path(data_dir, video);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    img.save(&path).map_err(|e| e.to_string())?;
    Ok(path)
}

/// 恢复自动封面：删除手动封面文件即可让 `cover()` 回到原版缓存 / ffmpeg 抽帧。
pub fn reset_custom_cover(data_dir: &Path, video: &Path) -> bool {
    let path = custom_cover_path(data_dir, video);
    if path.is_file() {
        return std::fs::remove_file(&path).is_ok();
    }
    false
}

/// 取视频封面：手动封面 → 原版缓存(<sha>.bmp) → ffmpeg 抽 10% 处一帧(<sha>.png)。
/// 原版系统缩略图缓存是 BMP，Slint 的 Image::load_from_path 不认 BMP（只认 png/jpg/webp），
/// 直接返回路径会让 MV 卡片永远显示占位图；这里把旧 BMP 转存为同名 .png 后再交给界面。
pub fn cover(data_dir: &Path, video: &Path) -> Option<PathBuf> {
    if !video.is_file() {
        return None;
    }
    let custom = custom_cover_path(data_dir, video);
    if custom.is_file() {
        return Some(custom);
    }
    let key = cache_key(video)?;
    let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
    let dir = data_dir.join("video-covers");
    let legacy = dir.join(format!("{hash}.bmp"));
    let output = dir.join(format!("{hash}.png"));
    if output.is_file() {
        return Some(output);
    }
    if legacy.is_file() {
        // 原版缓存解码后重新编码成 PNG；失败则退回 ffmpeg 重新抽帧。
        if let Ok(img) = image::open(&legacy) {
            if img.save(&output).is_ok() {
                return Some(output);
            }
        }
    }
    std::fs::create_dir_all(&dir).ok()?;
    extract_frame(video, &output)?;
    output.is_file().then_some(output)
}

/// ffmpeg 从 10% 位置抽一帧，缩到 480 宽以内（原版 Shell 缩略图同为 480×270 档）。
/// 随包 ffmpeg 精简过编码器，只带 bmp/mjpeg/ppm、没有 png，所以先抽成临时 BMP，
/// 再由 image 转存 PNG 给 Slint 用。
fn extract_frame(video: &Path, output: &Path) -> Option<()> {
    let mut cmd = sonora_core::media_compat::command().ok()?;
    // 先量时长再定抽帧点：失败就退回首帧。
    let duration = probe_duration(video).unwrap_or(0.0);
    let at = if duration > 2.0 { duration * 0.1 } else { 0.0 };
    let temp = output.with_extension("tmp.bmp");
    let status = cmd
        .args(["-v", "error", "-y", "-ss", &format!("{at:.2}"), "-i"])
        .arg(video)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale='min(480,iw)':-2",
            "-c:v",
            "bmp",
            "-f",
            "image2",
        ])
        .arg(&temp)
        .status()
        .ok()?;
    if !status.success() || !temp.is_file() {
        let _ = std::fs::remove_file(&temp);
        return None;
    }
    let converted = image::open(&temp)
        .ok()
        .and_then(|img| img.save(output).ok())
        .is_some();
    let _ = std::fs::remove_file(&temp);
    converted.then_some(())
}

/// ffmpeg 没有单独的 duration 查询（ffprobe 不随包），从 `-i` 的 stderr 里
/// 解析 `Duration: 00:03:25.08`。
fn probe_duration(video: &Path) -> Option<f64> {
    let mut cmd = sonora_core::media_compat::command().ok()?;
    let output = cmd
        .arg("-i")
        .arg(video)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stderr);
    let line = text.lines().find(|l| l.contains("Duration:"))?;
    let raw = line.split("Duration:").nth(1)?;
    let raw = raw.trim().split(',').next()?.trim();
    let mut parts = raw.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

/// 视频分辨率（宽, 高）：ffmpeg 列流信息后从 `Video:` 行取 `WxH` token。
/// 与 src-tauri parse_ffmpeg_resolution 同口径（16..=8192，滤掉十六进制句柄）。
pub fn resolution(path: &Path) -> Option<(u32, u32)> {
    if !path.is_file() {
        return None;
    }
    let mut cmd = sonora_core::media_compat::command().ok()?;
    let output = cmd
        .arg("-i")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stderr);
    parse_resolution(&text)
}

pub fn parse_resolution(text: &str) -> Option<(u32, u32)> {
    for line in text.lines().filter(|line| line.contains("Video:")) {
        for token in line.split_whitespace() {
            let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != 'x');
            let Some((width, height)) = token.split_once('x') else {
                continue;
            };
            if !width.bytes().all(|b| b.is_ascii_digit())
                || !height.bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            let (Ok(width), Ok(height)) = (width.parse::<u32>(), height.parse::<u32>()) else {
                continue;
            };
            if (16..=8192).contains(&width) && (16..=8192).contains(&height) {
                return Some((width, height));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolution_parse_matches_tauri_implementation() {
        let mkv = "Stream #0:0[0x1](und): Video: h264 (High), yuv420p(progressive), 1280x720 [SAR 1:1 DAR 16:9], 30 fps";
        assert_eq!(parse_resolution(mkv), Some((1280, 720)));
        let avi = "Stream #0:0: Video: mpeg4 (Simple Profile), yuv420p, 1920x1080, 25 fps";
        assert_eq!(parse_resolution(avi), Some((1920, 1080)));
        assert_eq!(
            parse_resolution("Stream #0:0: Audio: mp3, 44100 Hz, stereo, fltp, 128 kb/s"),
            None
        );
        // 0x1 之类的十六进制句柄不算分辨率
        assert_eq!(parse_resolution("Video: h264, 0x1"), None);
    }

    #[test]
    fn rotate_rgba_turns_clockwise_and_back() {
        // 2×1 像素：A(1,2,3) B(4,5,6)
        let data = [1u8, 2, 3, 255, 4, 5, 6, 255];
        let (w, h, turned) = rotate_rgba(2, 1, &data, 90);
        assert_eq!((w, h), (1, 2));
        assert_eq!(&turned[0..4], &[1, 2, 3, 255]);
        assert_eq!(&turned[4..8], &[4, 5, 6, 255]);
        let (bw, bh, back) = rotate_rgba(w, h, &turned, 270);
        assert_eq!((bw, bh), (2, 1));
        assert_eq!(back, data);
        let (_, _, half) = rotate_rgba(2, 1, &data, 180);
        assert_eq!(half, vec![4, 5, 6, 255, 1, 2, 3, 255]);
        let (_, _, same) = rotate_rgba(2, 1, &data, 360);
        assert_eq!(same, data);
    }
}
