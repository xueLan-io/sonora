//! Explicit, cancellable compatibility conversion. Originals are read-only.
use crate::{
    error::{AppError, AppResult},
    state::AppState,
};
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{Manager, State};

#[derive(Clone, Default, serde::Serialize)]
pub struct Progress {
    pub active: bool,
    pub path: String,
    pub seconds: f64,
    pub output: Option<String>,
    pub error: Option<String>,
    pub cancelled: bool,
}
#[derive(Clone, Default)]
pub struct VideoJobs {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}
impl VideoJobs {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn active(&self) -> bool {
        self.progress.lock().map(|p| p.active).unwrap_or(true)
    }
    pub fn stop(&self) {
        self.cancel();
        for _ in 0..30 {
            if !self.active() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}
pub fn cache_key(path: &Path) -> AppResult<String> {
    use sha2::{Digest, Sha256};
    let m = std::fs::metadata(path)?;
    Ok(format!(
        "{:x}",
        Sha256::digest(
            format!(
                "compat-h264-v1:{}:{}:{:?}",
                path.display(),
                m.len(),
                m.modified().ok()
            )
            .as_bytes()
        )
    ))
}
pub fn convert(path: &Path, output: &Path, jobs: &VideoJobs) -> Result<(), String> {
    let partial = output.with_extension("part.mp4");
    let mut cmd = crate::media_compat::command()?;
    cmd.args(["-v", "error", "-protocol_whitelist", "file,pipe", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-sn",
            "-dn",
            "-vf",
            "scale=w='min(1920,iw)':h=-2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "20",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-ac",
            "2",
            "-movflags",
            "+faststart",
            "-progress",
            "pipe:1",
            "-nostats",
            "-y",
        ])
        .arg(&partial);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().ok_or("无法读取兼容转换进度")?;
    let progress = jobs.progress.clone();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(value) = line
                .strip_prefix("out_time_us=")
                .and_then(|s| s.parse::<f64>().ok())
            {
                if let Ok(mut p) = progress.lock() {
                    p.seconds = value / 1_000_000.0;
                }
            }
        }
    });
    let outcome = loop {
        if jobs.cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            break Err("已取消兼容转换".to_owned());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                break if status.success() {
                    Ok(())
                } else {
                    Err("无法兼容此视频：可能损坏、DRM 加密或缺少可解码视频轨".to_owned())
                }
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(150)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(e.to_string());
            }
        }
    };
    let _ = reader.join();
    if let Err(error) = outcome {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    if std::fs::metadata(&partial)
        .map_err(|e| e.to_string())?
        .len()
        < 100
    {
        let _ = std::fs::remove_file(&partial);
        return Err("转换结果为空".into());
    }
    std::fs::rename(&partial, output).map_err(|e| e.to_string())?;
    Ok(())
}
#[tauri::command]
pub fn start_video_compat(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    jobs: State<'_, VideoJobs>,
    path: String,
) -> AppResult<()> {
    if let Err(message) = crate::data_package::ensure_not_packaging(&app) {
        return Err(AppError::Invalid(message));
    }
    let path = PathBuf::from(path).canonicalize()?;
    if !super::media::is_video(&path) || !path.is_file() {
        return Err(AppError::Invalid("请选择本地视频文件".into()));
    }
    let mut p = jobs
        .progress
        .lock()
        .map_err(|e| AppError::Other(e.to_string()))?;
    if p.active {
        return Err(AppError::Invalid("请先完成或取消当前视频转换".into()));
    }
    let cache = state.data_dir.join("video-cache");
    std::fs::create_dir_all(&cache)?;
    let output = cache.join(format!("{}.mp4", cache_key(&path)?));
    app.asset_protocol_scope()
        .allow_directory(&cache, false)
        .map_err(|e| AppError::Other(e.to_string()))?;
    jobs.cancel.store(false, Ordering::Relaxed);
    *p = Progress {
        active: true,
        path: path.to_string_lossy().into_owned(),
        ..Default::default()
    };
    drop(p);
    let jobs = jobs.inner().clone();
    std::thread::spawn(move || {
        let result = if output.is_file() {
            Ok(())
        } else {
            convert(&path, &output, &jobs)
        };
        if let Ok(mut p) = jobs.progress.lock() {
            p.active = false;
            p.cancelled = jobs.cancel.load(Ordering::Relaxed);
            match result {
                Ok(()) if !p.cancelled => p.output = Some(output.to_string_lossy().into_owned()),
                Ok(()) => {}
                Err(error) => p.error = Some(error),
            }
        }
    });
    Ok(())
}
#[tauri::command]
pub fn video_compat_progress(jobs: State<'_, VideoJobs>) -> AppResult<Progress> {
    jobs.progress
        .lock()
        .map(|p| p.clone())
        .map_err(|e| AppError::Other(e.to_string()))
}
#[tauri::command]
pub fn cancel_video_compat(jobs: State<'_, VideoJobs>) {
    jobs.cancel();
}
#[tauri::command]
pub fn clear_video_cache(state: State<'_, AppState>, jobs: State<'_, VideoJobs>) -> AppResult<()> {
    if jobs.active() {
        return Err(AppError::Invalid("请先取消兼容转换并停止视频播放".into()));
    }
    let dir = state.data_dir.join("video-cache");
    if dir.exists() {
        crate::local_update::no_links(&dir).map_err(AppError::Other)?;
        // 与统一清理入口一致：进回收站（不可用时改放 data/.trash），不直接抹掉。
        crate::util::discard(&state.data_dir, &dir).map_err(AppError::Other)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compat_converts_hevc_legacy_video_and_cancels_without_changing_originals() {
        let dir = std::env::temp_dir().join(format!(
            "sonora-video-compat-test-{}",
            crate::util::new_id()
        ));
        std::fs::create_dir(&dir).unwrap();
        for (ext, codec) in [
            ("hevc10.mkv", "fixture"),
            ("av1.mkv", "fixture"),
            ("vp9.webm", "fixture"),
            ("avi", "mpeg4"),
            ("wmv", "wmv2"),
            ("ts", "mpeg2video"),
        ] {
            let path = dir.join(format!("视频 01.{ext}"));
            if codec == "fixture" {
                std::fs::copy(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fixtures/media")
                        .join(ext),
                    &path,
                )
                .unwrap();
            } else {
                let mut cmd = crate::media_compat::command().unwrap();
                cmd.args([
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=s=96x64:r=12:d=0.8",
                    "-c:v",
                    codec,
                ]);
                assert!(cmd.arg(&path).status().unwrap().success());
            }
            let original = crate::local_update::hash(&path).unwrap();
            let output = dir.join(format!("{ext}-compatible.mp4"));
            convert(&path, &output, &VideoJobs::default()).unwrap();
            assert!(output.metadata().unwrap().len() > 100);
            assert_eq!(crate::local_update::hash(&path).unwrap(), original);
            assert!(crate::media_compat::command()
                .unwrap()
                .args(["-v", "error", "-i"])
                .arg(&output)
                .args(["-f", "null", "-"])
                .status()
                .unwrap()
                .success());
            let jobs = VideoJobs::default();
            jobs.cancel();
            let canceled = dir.join(format!("{ext}-cancel.mp4"));
            assert!(convert(&path, &canceled, &jobs).is_err());
            assert!(!canceled.exists());
            assert!(!canceled.with_extension("part.mp4").exists());
        }
        crate::local_update::no_links(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
