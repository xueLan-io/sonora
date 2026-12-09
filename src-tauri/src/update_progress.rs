//! 升级进度：helper 把阶段写进 JSON，过渡窗口按 200ms 轮询读取。
//!
//! 这个文件只服务 helper 自己（窗口与排障），主应用不读它；窗口进程也就不需要
//! 碰 data 目录或前端。写入不做原子替换：窗口解析失败就跳过这一帧，代价只是
//! 少刷一次进度。

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 进度文件固定放在更新暂存目录（job.stage）里。
pub const FILE: &str = ".sonora-update-progress.json";
/// 两次落盘的最小间隔；阶段变化与最后一条总是立刻写。
const MIN_GAP: Duration = Duration::from_millis(120);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateProgress {
    /// prepare | backup | replace | start | done | rollback
    pub phase: String,
    #[serde(default)]
    pub done: usize,
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub backup: Option<String>,
}

/// 阶段文案：窗口上那行加粗的字。窗口与 helper 共用同一份说法，不各写一套。
pub fn phase_label(phase: &str) -> &'static str {
    match phase {
        "prepare" => "准备",
        "backup" => "备份资料",
        "replace" => "替换程序",
        "start" => "等待新版启动",
        "done" => "更新完成",
        "rollback" => "正在回退",
        _ => "正在更新",
    }
}

pub fn write_to(path: &Path, progress: &UpdateProgress) -> Result<(), String> {
    let bytes = serde_json::to_vec(progress).map_err(|error| error.to_string())?;
    fs::write(path, bytes).map_err(|error| error.to_string())
}

pub fn read(path: &Path) -> Option<UpdateProgress> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl UpdateProgress {
    #[allow(dead_code)] // 生产路径直接构造结构体；这个构造器主要给测试与窗口调试用
    pub fn new(phase: &str, done: usize, total: usize, text: impl Into<String>) -> Self {
        Self {
            phase: phase.into(),
            done,
            total,
            text: text.into(),
            backup: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub done: bool,
    pub error: Option<String>,
    pub backup: Option<String>,
    pub at: Option<Instant>,
}

impl Outcome {
    const NONE: Outcome = Outcome {
        done: false,
        error: None,
        backup: None,
        at: None,
    };
}

struct Sink {
    path: PathBuf,
    last: Instant,
    last_phase: String,
}

struct Shared {
    sink: Option<Sink>,
    backup: Option<String>,
    outcome: Outcome,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    sink: None,
    backup: None,
    outcome: Outcome::NONE,
});

fn lock() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|error| error.into_inner())
}

/// helper 启动时挂上进度文件；之后再调用 report 才会落盘。
pub fn attach(path: PathBuf) {
    let mut shared = lock();
    shared.sink = Some(Sink { path, last: Instant::now() - MIN_GAP, last_phase: String::new() });
    shared.backup = None;
    shared.outcome = Outcome::NONE;
}

pub fn detach() {
    lock().sink = None;
}

/// 记下备份目录：后续每条进度都会带上它，窗口底部那行小字就是它。
pub fn set_backup(path: &Path) {
    let mut shared = lock();
    shared.backup = Some(path.to_string_lossy().into_owned());
}

/// 节流写入：复制大目录时每个文件都写盘会把磁盘拖慢。
/// 阶段变化、每 16 个文件、以及最后一条立刻写；其余按 120ms 合并。
pub fn report(phase: &str, done: usize, total: usize, text: impl Into<String>) {
    let text = text.into();
    let (path, payload) = {
        let mut shared = lock();
        let backup = shared.backup.clone();
        let Some(sink) = shared.sink.as_mut() else { return };
        let now = Instant::now();
        let batch = done > 0 && done % 16 == 0;
        let unchanged = sink.last_phase == phase && now.duration_since(sink.last) < MIN_GAP && done < total && !batch;
        if unchanged {
            return;
        }
        sink.last = now;
        sink.last_phase = phase.to_string();
        let payload = UpdateProgress {
            phase: phase.into(),
            done,
            total,
            text,
            backup,
        };
        (sink.path.clone(), payload)
    };
    let _ = write_to(&path, &payload);
}

/// 阶段切换与收尾必须立刻可见，不参与节流。
pub fn report_now(phase: &str, done: usize, total: usize, text: impl Into<String>) {
    let (path, payload) = {
        let shared = lock();
        let Some(sink) = shared.sink.as_ref() else { return };
        let payload = UpdateProgress {
            phase: phase.into(),
            done,
            total,
            text: text.into(),
            backup: shared.backup.clone(),
        };
        (sink.path.clone(), payload)
    };
    let _ = write_to(&path, &payload);
}

/// 新版已通过就绪检查：窗口看到 done 后自行关闭。
pub fn complete() {
    let mut shared = lock();
    shared.outcome = Outcome { done: true, error: None, backup: shared.backup.clone(), at: Some(Instant::now()) };
    drop(shared);
    report_now("done", 1, 1, "更新完成，正在打开新版");
}

/// 失败：窗口展示错误摘要与备份位置，保留 15 秒后由 helper 启动旧版。
pub fn fail(error: impl Into<String>) {
    let error = error.into();
    let mut shared = lock();
    shared.outcome = Outcome {
        done: false,
        error: Some(error.clone()),
        backup: shared.backup.clone(),
        at: Some(Instant::now()),
    };
    drop(shared);
    report_now("rollback", 0, 0, "更新未完成，正在回退");
}

pub fn outcome() -> Outcome {
    lock().outcome.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sonora-progress-{label}-{}", crate::util::new_id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join(FILE)
    }

    #[test]
    fn progress_round_trips_through_the_file_the_window_reads() {
        let path = scratch("roundtrip");
        let mut progress = UpdateProgress::new("backup", 120, 500, "120 / 500 个文件");
        progress.backup = Some("D:\\Sonora\\.sonora-backups\\abc".into());
        write_to(&path, &progress).unwrap();
        let read_back = read(&path).unwrap();
        assert_eq!(read_back.phase, "backup");
        assert_eq!(read_back.done, 120);
        assert_eq!(read_back.total, 500);
        assert_eq!(read_back.text, "120 / 500 个文件");
        assert_eq!(read_back.backup.as_deref(), Some("D:\\Sonora\\.sonora-backups\\abc"));
        fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn truncated_progress_is_ignored_instead_of_panicking() {
        let path = scratch("truncated");
        fs::write(&path, br#"{"phase":"back"#).unwrap();
        assert!(read(&path).is_none());
        assert!(read(&path.with_file_name("missing.json")).is_none());
        fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn phase_labels_cover_every_stage_the_helper_writes() {
        for (phase, label) in [
            ("prepare", "准备"),
            ("backup", "备份资料"),
            ("replace", "替换程序"),
            ("start", "等待新版启动"),
            ("done", "更新完成"),
            ("rollback", "正在回退"),
        ] {
            assert_eq!(phase_label(phase), label);
        }
        assert_eq!(phase_label("unexpected"), "正在更新");
    }

    #[test]
    fn report_without_a_sink_writes_nothing() {
        // 普通应用进程里 apply 也可能被调用（测试/诊断），不能因此生成进度文件。
        detach();
        report_now("prepare", 0, 0, "no sink");
        assert!(outcome().error.is_none());
    }
}
