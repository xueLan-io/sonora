//! Keep the event loop running while one background worker saves and stops playback.
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};
use tauri::Manager;

const RUNNING: u8 = 0;
const CLEANING: u8 = 1;
const READY: u8 = 2;

#[derive(Clone, Default)]
pub(crate) struct Shutdown {
    phase: Arc<AtomicU8>,
}

impl Shutdown {
    fn ready(&self) -> bool {
        self.phase.load(Ordering::Acquire) == READY
    }

    fn request(
        &self,
        cleanup: impl FnOnce() + Send + 'static,
        finish: impl FnOnce() + Send + 'static,
    ) -> bool {
        if self
            .phase
            .compare_exchange(RUNNING, CLEANING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        let shutdown = self.clone();
        match std::thread::Builder::new()
            .name("sonora-shutdown".into())
            .spawn(move || {
                cleanup();
                shutdown.phase.store(READY, Ordering::Release);
                finish();
            }) {
            Ok(_) => true,
            Err(error) => {
                self.phase.store(RUNNING, Ordering::Release);
                eprintln!("无法启动退出清理线程：{error}");
                false
            }
        }
    }
}

pub(crate) fn ready(app: &tauri::AppHandle) -> bool {
    app.state::<Shutdown>().ready()
}

pub(crate) fn request(app: &tauri::AppHandle) {
    let shutdown = app.state::<Shutdown>().inner().clone();
    let cleanup_app = app.clone();
    let finish_app = app.clone();
    shutdown.request(
        move || {
            // Preserve the established order: save and stop video before audio saves
            // the queue and drains the listening-statistics writer.
            if let Some(video) = cleanup_app.try_state::<crate::video::VideoService>() {
                video.shutdown();
            }
            if let Some(jobs) = cleanup_app.try_state::<crate::commands::video_compat::VideoJobs>()
            {
                jobs.stop();
            }
            if let Some(jobs) = cleanup_app.try_state::<crate::decrypt::DecryptJobs>() {
                jobs.cancel();
            }
            if let Some(state) = cleanup_app.try_state::<crate::state::AppState>() {
                state.engine.shutdown();
            }
        },
        move || {
            finish_app.exit(0);
            // exit(0) 只是向事件循环投递请求；若循环已被堵死（历史偶发：事件循环
            // 上的同步数据库读写撞上长写事务），请求永远不会被处理，进程变成
            // "退不出、唤不出、音乐还在放"的僵尸。清理已完成、数据已落盘，
            // 强制退出是最后的保底。
            std::thread::Builder::new()
                .name("sonora-exit-watchdog".into())
                .spawn(|| {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    std::process::exit(0);
                })
                .ok();
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{mpsc, Barrier};
    use std::time::Duration;

    #[test]
    fn request_returns_while_cleanup_waits_and_finish_observes_ready() {
        let shutdown = Shutdown::default();
        assert!(!shutdown.ready());
        let (started, start_wait) = mpsc::channel();
        let (release, release_wait) = mpsc::channel();
        let (finished, finish_wait) = mpsc::channel();
        let finish_state = shutdown.clone();
        assert!(shutdown.request(
            move || {
                started.send(()).unwrap();
                release_wait.recv().unwrap();
            },
            move || finished.send(finish_state.ready()).unwrap(),
        ));
        start_wait.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!shutdown.ready());
        assert!(!shutdown.request(
            || panic!("duplicate cleanup"),
            || panic!("duplicate finish")
        ));
        assert!(finish_wait.try_recv().is_err());
        release.send(()).unwrap();
        assert!(finish_wait.recv_timeout(Duration::from_secs(2)).unwrap());
        assert!(shutdown.ready());
        assert!(!shutdown.request(
            || panic!("cleanup after exit"),
            || panic!("finish after exit")
        ));
    }

    #[test]
    fn concurrent_requests_start_only_one_cleanup_and_finish() {
        const REQUESTS: usize = 12;
        let shutdown = Shutdown::default();
        let barrier = Arc::new(Barrier::new(REQUESTS));
        let cleanups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let finishes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (finished, finish_wait) = mpsc::channel();
        let mut requests = Vec::new();
        for _ in 0..REQUESTS {
            let shutdown = shutdown.clone();
            let barrier = barrier.clone();
            let cleanups = cleanups.clone();
            let finishes = finishes.clone();
            let finished = finished.clone();
            requests.push(std::thread::spawn(move || {
                barrier.wait();
                shutdown.request(
                    move || {
                        cleanups.fetch_add(1, Ordering::SeqCst);
                    },
                    move || {
                        finishes.fetch_add(1, Ordering::SeqCst);
                        finished.send(()).unwrap();
                    },
                )
            }));
        }
        let accepted = requests
            .into_iter()
            .map(|request| usize::from(request.join().unwrap()))
            .sum::<usize>();
        finish_wait.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(accepted, 1);
        assert_eq!(cleanups.load(Ordering::SeqCst), 1);
        assert_eq!(finishes.load(Ordering::SeqCst), 1);
        assert!(shutdown.ready());
    }
}
