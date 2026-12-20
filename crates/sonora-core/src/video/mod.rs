//! One native playback clock and a bounded latest-frame surface for the themed WebView UI.
pub mod mpv;
use crate::{
    db::{statistics::VideoResume, Db},
    video_settings::VideoSettings,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::c_void,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, Sender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

/// 视频扩展名白名单（与命令层共用，避免重复定义）。
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "webm", "mkv", "mov", "avi", "wmv", "flv", "f4v", "ts", "mts", "m2ts", "m2v",
    "mpeg", "mpg", "vob", "ogv", "3gp", "3g2", "asf", "rm", "rmvb", "divx", "mxf",
];

pub fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Track {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub language: String,
    pub codec: String,
    pub selected: bool,
    pub external: bool,
}
#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    pub revision: u64,
    pub session: String,
    pub id: String,
    pub path: String,
    pub title: String,
    pub indexed: bool,
    pub bound_id: Option<String>,
    pub ready: bool,
    pub paused: bool,
    pub ended: bool,
    pub seeking: bool,
    pub position: f64,
    pub duration: f64,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub tracks: Vec<Track>,
    pub buffered: Vec<[f64; 2]>,
    pub width: u32,
    pub height: u32,
    pub rotation: u32,
    pub error: Option<String>,
    pub frame_serial: u64,
    pub render_ms: f64,
    pub audio_output: String,
    pub audio_position: f64,
}
#[derive(Clone, Deserialize)]
pub struct Open {
    pub path: String,
    pub title: String,
    pub bound_id: Option<String>,
    pub start_ms: Option<u64>,
    pub paused: bool,
    pub generation: u64,
}
#[derive(Clone, Deserialize)]
pub struct Control {
    pub session: String,
    pub action: String,
    #[serde(default)]
    pub value: serde_json::Value,
}

#[derive(Default)]
pub struct Surface {
    /// 最新一帧（16 字节头 + RGBA）。用 Arc 而不是裸 Vec：HTTP 处理器只复制 Arc，
    /// 把整帧 memcpy 挪到锁外，渲染线程不会因为另一路消费者取帧而卡顿。
    pub bytes: Mutex<std::sync::Arc<Vec<u8>>>,
    pub serial: AtomicU64,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub render_us: AtomicU64,
    pub stop: AtomicBool,
}
impl Surface {
    pub fn frame(&self) -> std::sync::Arc<Vec<u8>> {
        self.bytes.lock().map(|b| b.clone()).unwrap_or_default()
    }
}
enum Message {
    Open(Open, Sender<Result<Snapshot, String>>),
    Control(Control, Sender<Result<Snapshot, String>>),
    Shutdown(Sender<()>),
}
pub struct VideoEngine {
    sender: Sender<Message>,
    pub snapshot: Arc<Mutex<Snapshot>>,
    pub surface: Arc<Surface>,
    latest: Arc<AtomicU64>,
}
type Notify = Arc<dyn Fn(&Snapshot) + Send + Sync>;

impl VideoEngine {
    pub fn start(db: Arc<Db>, notify: Notify, audio: bool) -> Result<Self, String> {
        let (sender, receiver) = mpsc::channel();
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let surface = Arc::new(Surface::default());
        // 初始尺寸取 480×270：所有消费者（主窗、独立小窗）起来后都会按实际画布
        // 重报 surface 尺寸；这个默认值只覆盖"第一帧还没报到尺寸"的窗口，
        // 1280×720 会在握手前多拷 7 倍的数据。
        surface.width.store(480, Ordering::Relaxed);
        surface.height.store(270, Ordering::Relaxed);
        let latest = Arc::new(AtomicU64::new(0));
        let (ready, wait) = mpsc::channel();
        let (state, frames, epoch) = (snapshot.clone(), surface.clone(), latest.clone());
        std::thread::Builder::new()
            .name("sonora-video".into())
            .spawn(move || {
                let engine = match mpv::Mpv::new(audio) {
                    Ok(e) => e,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let (render_ready, render_wait) = mpsc::channel();
                let render_engine = engine.clone();
                let output = frames.clone();
                let renderer = std::thread::Builder::new()
                    .name("sonora-video-render".into())
                    .spawn(move || {
                        let render = match render_engine.renderer() {
                            Ok(r) => r,
                            Err(e) => {
                                let _ = render_ready.send(Err(e));
                                return;
                            }
                        };
                        let wake = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
                        unsafe extern "C" fn update(data: *mut c_void) {
                            let signal =
                                unsafe { &*(data as *const (Mutex<bool>, std::sync::Condvar)) };
                            if let Ok(mut flag) = signal.0.lock() {
                                *flag = true;
                                signal.1.notify_one();
                            }
                        }
                        // The wake Arc outlives the renderer and its callback registration.
                        unsafe { render.callback(update, Arc::as_ptr(&wake).cast_mut().cast()) };
                        let _ = render_ready.send(Ok(()));
                        let mut size = (0, 0);
                        let mut allocation = Vec::<u64>::new();
                        while !output.stop.load(Ordering::Acquire) {
                            let flag = wake.0.lock().unwrap();
                            let (mut flag, _) = wake
                                .1
                                .wait_timeout_while(flag, Duration::from_millis(30), |v| !*v)
                                .unwrap();
                            *flag = false;
                            drop(flag);
                            let width = output
                                .width
                                .load(Ordering::Relaxed)
                                .clamp(160, 1920)
                                .div_ceil(16)
                                * 16;
                            let height = output.height.load(Ordering::Relaxed).clamp(90, 1080);
                            let resized = size != (width, height);
                            if !render.update() && !resized {
                                continue;
                            }
                            if resized {
                                size = (width, height);
                                allocation.resize((width * height / 2) as usize + 8, 0);
                            }
                            // Align the pixel origin to 64 bytes for libswscale SIMD.
                            let offset = (64 - (allocation.as_ptr() as usize % 64)) % 64;
                            let pixels = unsafe {
                                std::slice::from_raw_parts_mut(
                                    (allocation.as_mut_ptr() as *mut u8).add(offset),
                                    (width * height * 4) as usize,
                                )
                            };
                            let started = Instant::now();
                            if render.render(width, height, pixels).is_ok() {
                                output
                                    .render_us
                                    .store(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                                let serial = output.serial.fetch_add(1, Ordering::Release) + 1;
                                let mut packet = Vec::with_capacity(16 + pixels.len());
                                packet.extend_from_slice(&width.to_le_bytes());
                                packet.extend_from_slice(&height.to_le_bytes());
                                packet.extend_from_slice(&serial.to_le_bytes());
                                packet.extend_from_slice(pixels);
                                if let Ok(mut bytes) = output.bytes.lock() {
                                    *bytes = std::sync::Arc::new(packet);
                                }
                            }
                        }
                        // Unregister while the callback's Arc is still alive.
                        drop(render);
                        drop(wake);
                    });
                match render_wait.recv_timeout(Duration::from_secs(15)) {
                    Ok(Ok(())) => {
                        let _ = ready.send(Ok(()));
                    }
                    other => {
                        frames.stop.store(true, Ordering::Release);
                        if let Ok(thread) = renderer {
                            let _ = thread.join();
                        }
                        let _ = ready.send(Err(format!("视频画面初始化失败：{other:?}")));
                        return;
                    }
                }
                let mut worker = Worker {
                    engine,
                    db,
                    state: Snapshot::default(),
                    resume: VideoResume::default(),
                    last_save: Instant::now(),
                    played: false,
                    pending_seek: None,
                    notify,
                };
                loop {
                    let mut quitting = false;
                    match receiver.recv_timeout(Duration::from_millis(80)) {
                        Ok(Message::Open(open, reply)) => {
                            let result = if open.generation < epoch.load(Ordering::Acquire) {
                                Err("已取消旧视频请求".into())
                            } else {
                                worker.open(open)
                            };
                            let _ = reply.send(result);
                        }
                        Ok(Message::Control(control, reply)) => {
                            let result = worker.control(control, &frames);
                            let _ = reply.send(result);
                        }
                        Ok(Message::Shutdown(reply)) => {
                            worker.save();
                            let _ = worker.engine.command(&["stop"]);
                            let _ = reply.send(());
                            quitting = true;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            worker.save();
                            quitting = true;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                    worker.poll();
                    worker.state.frame_serial = frames.serial.load(Ordering::Acquire);
                    worker.state.render_ms =
                        frames.render_us.load(Ordering::Relaxed) as f64 / 1000.;
                    if let Ok(mut value) = state.lock() {
                        *value = worker.state.clone();
                    }
                    (worker.notify)(&worker.state);
                    if quitting {
                        break;
                    }
                }
                frames.stop.store(true, Ordering::Release);
                if let Ok(thread) = renderer {
                    let _ = thread.join();
                }
            })
            .map_err(|e| e.to_string())?;
        wait.recv_timeout(Duration::from_secs(20))
            .map_err(|_| "视频内核启动超时")??;
        Ok(Self {
            sender,
            snapshot,
            surface,
            latest,
        })
    }
    pub fn open(&self, open: Open) -> Result<Snapshot, String> {
        self.latest.fetch_max(open.generation, Ordering::AcqRel);
        let (reply, wait) = mpsc::channel();
        self.sender
            .send(Message::Open(open, reply))
            .map_err(|_| "视频内核已停止")?;
        wait.recv_timeout(Duration::from_secs(30))
            .map_err(|_| "视频打开超时")?
    }
    pub fn control(&self, control: Control) -> Result<Snapshot, String> {
        let (reply, wait) = mpsc::channel();
        self.sender
            .send(Message::Control(control, reply))
            .map_err(|_| "视频内核已停止")?;
        wait.recv_timeout(Duration::from_secs(15))
            .map_err(|_| "视频操作超时")?
    }
    pub fn shutdown(&self) {
        let (reply, wait) = mpsc::channel();
        if self.sender.send(Message::Shutdown(reply)).is_ok() {
            let _ = wait.recv_timeout(Duration::from_secs(4));
        }
    }
}

struct Worker {
    engine: Arc<mpv::Mpv>,
    db: Arc<Db>,
    state: Snapshot,
    resume: VideoResume,
    last_save: Instant,
    played: bool,
    pending_seek: Option<(f64, Instant)>,
    notify: Notify,
}
impl Worker {
    fn open(&mut self, open: Open) -> Result<Snapshot, String> {
        self.save();
        let path = std::fs::canonicalize(&open.path).map_err(|e| e.to_string())?;
        if !path.is_file() || !is_video(&path) {
            return Err("视频路径无效".into());
        }
        let id = format!(
            "video:{}",
            crate::library::fingerprint(&path).map_err(|e| e.to_string())?
        );
        let indexed = self
            .db
            .statistics
            .videos()
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|v| v.video.id == id);
        let bound = open
            .bound_id
            .filter(|id| indexed.as_ref().is_some_and(|v| v.track_ids.contains(id)))
            .or_else(|| indexed.as_ref().and_then(|v| v.track_ids.first().cloned()));
        self.resume = self
            .db
            .statistics
            .video_resume(&id)
            .map_err(|e| e.to_string())?;
        let start = open.start_ms.unwrap_or(if self.resume.completed {
            0
        } else {
            self.resume.position_ms
        });
        let prefs = crate::state::Settings::load(&self.db).video;
        self.engine.command(&["stop"])?;
        self.engine.events();
        self.apply_preferences(&prefs)?;
        self.engine.set("pause", "yes")?;
        self.engine
            .set("start", format!("{:.3}", start as f64 / 1000.))?;
        self.engine.set("aid", "auto")?;
        self.engine.set("sid", "auto")?;
        self.engine.set("video-rotate", 0)?;
        // libmpv accepts a local path directly; no shell command or whole-file transcode.
        self.engine
            .command(&["loadfile", &path.to_string_lossy(), "replace"])?;
        self.state = Snapshot {
            session: crate::util::new_id(),
            id,
            path: open.path,
            title: open.title,
            indexed: indexed.is_some(),
            bound_id: bound,
            paused: open.paused,
            position: start as f64 / 1000.,
            volume: prefs.volume,
            muted: prefs.muted,
            speed: prefs.speed,
            ..Default::default()
        };
        self.played = false;
        self.pending_seek = None;
        Ok(self.state.clone())
    }
    fn apply_preferences(&self, p: &VideoSettings) -> Result<(), String> {
        self.engine.set("volume", p.volume * 100.)?;
        self.engine
            .set("mute", if p.muted { "yes" } else { "no" })?;
        self.engine.set("speed", p.speed)?;
        self.engine
            .set("sub-visibility", if p.subtitles { "yes" } else { "no" })?;
        self.engine.set("sub-font-size", p.subtitle_size)?;
        self.engine.set("sub-color", &p.subtitle_color)?;
        self.engine.set("sub-ass-override", "force")?;
        self.engine
            .set("keepaspect", if p.fit == "fill" { "no" } else { "yes" })?;
        self.engine
            .set("panscan", if p.fit == "cover" { 1 } else { 0 })?;
        Ok(())
    }
    fn control(&mut self, c: Control, surface: &Surface) -> Result<Snapshot, String> {
        if c.session != self.state.session || c.session.is_empty() {
            return Err("视频会话已变更".into());
        }
        let number = || {
            c.value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| "视频参数无效".to_string())
        };
        match c.action.as_str() {
            "pause" => {
                self.engine.set(
                    "pause",
                    if c.value.as_bool().unwrap_or(true) {
                        "yes"
                    } else {
                        "no"
                    },
                )?;
                self.state.paused = c.value.as_bool().unwrap_or(true);
            }
            "seek" => {
                let target = number()?.max(0.).min((self.state.duration - 0.02).max(0.));
                self.engine
                    .command(&["seek", &target.to_string(), "absolute+exact"])?;
                self.pending_seek = Some((target, Instant::now()));
                self.state.position = target;
                self.state.ended = false;
            }
            "volume" => {
                let value = number()?.clamp(0., 1.);
                self.engine.set("volume", value * 100.)?;
                self.state.volume = value;
            }
            "muted" => {
                let value = c.value.as_bool().ok_or("静音参数无效")?;
                self.engine.set("mute", if value { "yes" } else { "no" })?;
                self.state.muted = value;
            }
            "speed" => {
                self.engine.set("speed", number()?.clamp(0.25, 4.))?;
            }
            "audio" | "subtitle" => {
                let id = c.value.as_i64().ok_or("音轨参数无效")?;
                let kind = if c.action == "audio" { "audio" } else { "sub" };
                if id != 0
                    && !self
                        .state
                        .tracks
                        .iter()
                        .any(|t| t.kind == kind && t.id == id)
                {
                    return Err("所选轨道不存在".into());
                }
                self.engine.set(
                    if kind == "audio" { "aid" } else { "sid" },
                    if id == 0 { "no".into() } else { id.to_string() },
                )?;
            }
            "subtitle-file" => {
                let path = c.value.as_str().ok_or("字幕路径无效")?;
                check_subtitle(path)?;
                self.engine.command(&["sub-add", path, "select"])?;
                self.resume.external_subtitle = Some(path.into());
            }
            "rotate" => {
                // S017：libmpv 的 render API 不应用 video-rotate 属性，旋转改由消费端
                // 按 snapshot.rotation 对输出帧做 90° 步进旋转（见 slint-app main.rs）。
                let angle = number()? as u32 / 90 * 90 % 360;
                self.state.rotation = angle;
            }
            "preferences" => {
                let p: VideoSettings =
                    serde_json::from_value(c.value).map_err(|e| e.to_string())?;
                p.validate()?;
                self.apply_preferences(&p)?;
            }
            "surface" => {
                let w = c.value["width"].as_u64().unwrap_or(1280).clamp(160, 1920) as u32;
                let h = c.value["height"].as_u64().unwrap_or(720).clamp(90, 1080) as u32;
                surface.width.store(w, Ordering::Relaxed);
                surface.height.store(h, Ordering::Relaxed);
            }
            "stop" => {
                self.save();
                self.engine.command(&["stop"])?;
                self.state = Snapshot::default();
                return Ok(self.state.clone());
            }
            _ => return Err("未知视频操作".into()),
        }
        self.poll();
        self.save();
        Ok(self.state.clone())
    }
    fn poll(&mut self) {
        self.state.revision = self.state.revision.wrapping_add(1);
        for (event, error) in self.engine.events() {
            if event == 8 && !self.state.session.is_empty() {
                self.state.ready = true;
                self.state.duration = self.engine.number("duration");
                self.state.tracks = self.tracks();
                if let Some(id) = self.resume.audio_track.filter(|id| {
                    self.state
                        .tracks
                        .iter()
                        .any(|t| t.kind == "audio" && t.id == *id)
                }) {
                    let _ = self.engine.set("aid", id);
                }
                let embedded = self
                    .state
                    .tracks
                    .iter()
                    .any(|t| t.kind == "sub" && !t.external);
                if embedded {
                    let selected = self
                        .resume
                        .subtitle_track
                        .and_then(|id| {
                            self.state
                                .tracks
                                .iter()
                                .find(|t| t.kind == "sub" && !t.external && t.id == id)
                        })
                        .or_else(|| {
                            self.state
                                .tracks
                                .iter()
                                .find(|t| t.kind == "sub" && !t.external)
                        });
                    if let Some(track) = selected {
                        let _ = self.engine.set("sid", track.id);
                    }
                }
                let subtitle = if self.state.indexed {
                    if embedded {
                        None
                    } else {
                        self.state.bound_id.as_deref().and_then(|t| {
                            self.db
                                .statistics
                                .video_subtitle(&self.state.id, t)
                                .ok()
                                .flatten()
                        })
                    }
                } else {
                    self.resume.external_subtitle.clone()
                };
                if let Some(path) = subtitle.filter(|p| check_subtitle(p).is_ok()) {
                    let _ = self.engine.command(&["sub-add", &path, "select"]);
                    self.resume.external_subtitle = Some(path);
                }
                if self.state.position > self.state.duration {
                    let _ = self.engine.command(&[
                        "seek",
                        &(self.state.duration - 0.05).max(0.).to_string(),
                        "absolute+exact",
                    ]);
                }
                let _ = self
                    .engine
                    .set("pause", if self.state.paused { "yes" } else { "no" });
            }
            if event == 7 && error < 0 {
                self.state.error = Some(format!("无法打开视频（{error}）"));
                self.state.paused = true;
                self.state.ready = false;
            }
        }
        if !self.state.ready || self.state.session.is_empty() {
            return;
        }
        self.state.paused = self.engine.flag("pause");
        self.state.ended = self.engine.flag("eof-reached");
        self.state.seeking = self.engine.flag("seeking");
        self.state.position = self.engine.number("time-pos");
        self.state.duration = self.engine.number("duration");
        if let Some((target, at)) = self.pending_seek {
            if (!self.state.seeking && (self.state.position - target).abs() < 0.4)
                || at.elapsed() > Duration::from_secs(3)
            {
                self.pending_seek = None;
            } else {
                self.state.position = target;
            }
        }
        self.state.volume = self.engine.number("volume") / 100.;
        self.state.muted = self.engine.flag("mute");
        self.state.speed = self.engine.number("speed");
        self.state.audio_output = self.engine.get("current-ao").unwrap_or_default();
        self.state.audio_position = self.engine.number("audio-pts");
        self.state.width = self.engine.number("video-params/w") as u32;
        self.state.height = self.engine.number("video-params/h") as u32;
        self.state.tracks = self.tracks();
        self.state.buffered.clear();
        // This property is a node map; libmpv does not expose its entries as subproperties.
        if let Some(cache) = self
            .engine
            .get("demuxer-cache-state")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        {
            if let Some(ranges) = cache["seekable-ranges"].as_array() {
                for range in ranges.iter().take(128) {
                    if let (Some(start), Some(end)) =
                        (range["start"].as_f64(), range["end"].as_f64())
                    {
                        if start.is_finite() && end.is_finite() && end > start && start >= 0. {
                            self.state.buffered.push([start, end]);
                        }
                    }
                }
            }
        }
        if !self.state.paused {
            self.played = true;
        }
        if self.last_save.elapsed() > Duration::from_secs(2) {
            self.save();
        }
    }
    fn tracks(&self) -> Vec<Track> {
        (0..(self.engine.number("track-list/count") as usize).min(64))
            .map(|i| {
                let key = |suffix: &str| format!("track-list/{i}/{suffix}");
                Track {
                    id: self.engine.number(&key("id")) as i64,
                    kind: self.engine.get(&key("type")).unwrap_or_default(),
                    title: self.engine.get(&key("title")).unwrap_or_default(),
                    language: self.engine.get(&key("lang")).unwrap_or_default(),
                    codec: self.engine.get(&key("codec")).unwrap_or_default(),
                    selected: self.engine.flag(&key("selected")),
                    external: self.engine.flag(&key("external")),
                }
            })
            .collect()
    }
    fn save(&mut self) {
        if self.state.id.is_empty() || !self.state.ready {
            return;
        }
        self.resume.id = self.state.id.clone();
        self.resume.position_ms = (self.state.position.max(0.) * 1000.) as u64;
        self.resume.duration_ms = (self.state.duration.max(0.) * 1000.) as u64;
        self.resume.completed = self.state.ended;
        self.resume.audio_track = self
            .state
            .tracks
            .iter()
            .find(|t| t.kind == "audio" && t.selected)
            .map(|t| t.id);
        self.resume.subtitle_track = self
            .state
            .tracks
            .iter()
            .find(|t| t.kind == "sub" && t.selected)
            .map(|t| t.id);
        if let Err(error) = self
            .db
            .statistics
            .save_video_resume(&self.resume, self.played)
        {
            self.state.error = Some(format!("续播未保存：{error}"));
        }
        self.last_save = Instant::now();
    }
}

pub fn check_subtitle(path: &str) -> Result<(), String> {
    let path = Path::new(path);
    if !path.is_absolute()
        || !path.is_file()
        || !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["srt", "ass"].contains(&e.to_ascii_lowercase().as_str()))
    {
        Err("请选择存在的 SRT 或 ASS 字幕文件".into())
    } else {
        Ok(())
    }
}

#[derive(Default)]
pub struct VideoService(pub Mutex<Option<Arc<VideoEngine>>>);
impl VideoService {
    pub fn shutdown(&self) {
        if let Ok(mut engine) = self.0.lock() {
            if let Some(engine) = engine.take() {
                engine.shutdown();
            }
        }
    }
}
