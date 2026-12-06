//! Windows Open With integration and OS thumbnails; no implicit video indexing.
use crate::{
    error::{AppError, AppResult},
    state::AppState,
};
use std::sync::Mutex;
use tauri::{Manager, State};

#[derive(Default)]
pub struct OpenFiles(pub Mutex<Vec<String>>);

impl OpenFiles {
    pub fn push(&self, args: impl Iterator<Item = String>, cwd: &str) {
        if let Ok(mut files) = self.0.lock() {
            for arg in args {
                if arg.starts_with('-') {
                    continue;
                }
                let path = std::path::Path::new(&arg);
                let path = if path.is_absolute() {
                    path.to_owned()
                } else {
                    std::path::Path::new(cwd).join(path)
                };
                if path.is_file() {
                    files.push(path.to_string_lossy().into_owned());
                }
            }
        }
    }
}

#[tauri::command]
pub fn take_open_files(files: State<'_, OpenFiles>) -> AppResult<Vec<String>> {
    Ok(std::mem::take(
        &mut *files.0.lock().map_err(|e| AppError::Other(e.to_string()))?,
    ))
}

const MAX_CUSTOM_COVER: usize = 8 * 1024 * 1024;

/// 手动指定的帧封面按视频路径命名，与系统缩略图的「路径:大小:修改时间」缓存分开存放。
fn custom_cover_path(data_dir: &std::path::Path, video: &std::path::Path) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let key = format!("custom:{}", video.display());
    data_dir
        .join("video-covers")
        .join(format!("{:x}.png", Sha256::digest(key.as_bytes())))
}

fn validate_cover(bytes: &[u8]) -> AppResult<()> {
    if bytes.len() > MAX_CUSTOM_COVER
        || !(bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"\xff\xd8\xff"))
    {
        return Err(AppError::Invalid(
            "封面必须是小于 8 MiB 的 PNG / JPEG 图片".into(),
        ));
    }
    Ok(())
}

#[tauri::command]
pub async fn video_thumbnail(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> AppResult<Option<String>> {
    let path = std::path::PathBuf::from(path);
    if !path.is_file() || !super::media::is_video(&path) {
        return Ok(None);
    }
    let metadata = std::fs::metadata(&path)?;
    use sha2::{Digest, Sha256};
    let key = format!(
        "{}:{}:{:?}",
        path.display(),
        metadata.len(),
        metadata.modified().ok()
    );
    let name = format!("{:x}.bmp", Sha256::digest(key.as_bytes()));
    let dir = state.data_dir.join("video-covers");
    std::fs::create_dir_all(&dir)?;
    app.asset_protocol_scope()
        .allow_directory(&dir, true)
        .map_err(|e| AppError::Other(e.to_string()))?;
    let custom = custom_cover_path(&state.data_dir, &path);
    if custom.is_file() {
        return Ok(Some(custom.to_string_lossy().into_owned()));
    }
    let output = dir.join(name);
    tauri::async_runtime::spawn_blocking(move || {
        if output.is_file() {
            return Ok(Some(output.to_string_lossy().into_owned()));
        }
        #[cfg(windows)]
        if let Ok(bytes) = thumbnail(&path) {
            std::fs::write(&output, bytes)?;
            return Ok(Some(output.to_string_lossy().into_owned()));
        }
        Ok(None)
    })
    .await
    .map_err(|e| AppError::Other(e.to_string()))?
}

/// 把播放器当前帧保存为该视频的封面；所有调用 video_thumbnail 的界面随之更新。
#[tauri::command]
pub async fn set_video_thumbnail(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
    image: String,
) -> AppResult<Option<String>> {
    use base64::Engine;
    let path = std::path::PathBuf::from(&path);
    if !path.is_file() || !super::media::is_video(&path) {
        return Err(AppError::NotFound("视频文件不存在".into()));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(image.trim())
        .map_err(|e| AppError::Invalid(format!("封面数据无效：{e}")))?;
    validate_cover(&bytes)?;
    let dir = state.data_dir.join("video-covers");
    std::fs::create_dir_all(&dir)?;
    app.asset_protocol_scope()
        .allow_directory(&dir, true)
        .map_err(|e| AppError::Other(e.to_string()))?;
    let output = custom_cover_path(&state.data_dir, &path);
    std::fs::write(&output, &bytes)?;
    Ok(Some(output.to_string_lossy().into_owned()))
}

/// 删除手动封面，让视频回到系统缩略图 / 首帧回退。
#[tauri::command]
pub fn reset_video_thumbnail(state: State<'_, AppState>, path: String) -> AppResult<()> {
    let output = custom_cover_path(&state.data_dir, std::path::Path::new(&path));
    if output.is_file() {
        std::fs::remove_file(output)?;
    }
    Ok(())
}

#[cfg(windows)]
fn thumbnail(path: &std::path::Path) -> windows::core::Result<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        core::PCWSTR,
        Win32::{Graphics::Gdi::*, System::Com::*, UI::Shell::*},
    };
    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }
    unsafe {
        let _apartment = Apartment(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)?;
        let bitmap = item.GetImage(
            windows::Win32::Foundation::SIZE { cx: 480, cy: 270 },
            SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY,
        )?;
        struct Bitmap(HBITMAP);
        impl Drop for Bitmap {
            fn drop(&mut self) {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0 .0));
                }
            }
        }
        let _bitmap = Bitmap(bitmap);
        let mut object = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(bitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut object as *mut _ as _),
        ) == 0
        {
            return Err(windows::core::Error::from_thread());
        }
        let width = object.bmWidth.clamp(1, 1920) as u32;
        let height = object.bmHeight.unsigned_abs().clamp(1, 1080);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width as i32;
        info.bmiHeader.biHeight = height as i32;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let dc = CreateCompatibleDC(None);
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        if rows != height as i32 {
            return Err(windows::core::Error::from_thread());
        }
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        let mut bytes = Vec::with_capacity(54 + pixels.len());
        bytes.extend_from_slice(b"BM");
        bytes.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.extend_from_slice(&54u32.to_le_bytes());
        bytes.extend_from_slice(&40u32.to_le_bytes());
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&32u16.to_le_bytes());
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&pixels);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_files_keeps_unicode_and_spaces_resolves_relative_paths_and_drains_once() {
        let dir = std::env::temp_dir().join(format!("sonora-video-open-{}", crate::util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("歌曲 MV 01.webm");
        std::fs::write(&path, b"fixture").unwrap();
        let opened = OpenFiles::default();
        opened.push(
            [
                "--ignored".to_owned(),
                "missing.webm".into(),
                "歌曲 MV 01.webm".into(),
            ]
            .into_iter(),
            &dir.to_string_lossy(),
        );
        let files = std::mem::take(&mut *opened.0.lock().unwrap());
        assert_eq!(files, [path.to_string_lossy().into_owned()]);
        assert!(opened.0.lock().unwrap().is_empty());
        // Only the disposable fixtures created by this test are removed.
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
