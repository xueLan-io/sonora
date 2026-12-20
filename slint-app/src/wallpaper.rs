use crate::{AppWindow, Db, Settings};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use sonora_core::scene::SceneManifest;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod particles;
mod rig;
type Frame = SharedPixelBuffer<Rgba8Pixel>;
#[derive(Default)]
struct Pipeline {
    process: Mutex<Option<Child>>,
    latest: Mutex<Option<Result<Frame, String>>>,
    stopped: std::sync::atomic::AtomicBool,
}
struct Playback(Arc<Pipeline>);
impl Drop for Playback {
    fn drop(&mut self) {
        self.0
            .stopped
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(mut child) = self.0.process.lock().unwrap().take() {
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

fn dimensions(w: u32, h: u32, limit: u32) -> Result<(u32, u32), String> {
    if w == 0 || h == 0 {
        return Err("壁纸尺寸无效".into());
    }
    let scale = (limit as f64 / w.max(h) as f64).min(1.);
    Ok((
        ((w as f64 * scale) as u32 & !1).max(2),
        ((h as f64 * scale) as u32 & !1).max(2),
    ))
}
fn video_input(cmd: &mut Command, path: &Path) {
    cmd.args([
        "-stream_loop",
        "-1",
        "-threads",
        "3",
        "-protocol_whitelist",
        "file,pipe",
        "-i",
    ])
    .arg(path);
}

// 用同一条滤镜链合成场景，输入文件名只作为独立参数传入。
fn scene(
    temp: &mut Vec<tempfile::NamedTempFile>,
    cmd: &mut Command,
    path: &Path,
    limit: u32,
    rigs: &mut Vec<rig::Rig>,
    systems: &mut Vec<sonora_core::scene::ParticleSystem>,
    folder: Option<&Path>,
) -> Result<(u32, u32, String, bool), String> {
    let bytes = std::fs::read(path).map_err(|_| "找不到场景清单")?;
    let m: SceneManifest = serde_json::from_slice(&bytes).map_err(|_| "清单不兼容，请重新导入")?;
    if !(2..=3).contains(&m.version) {
        return Err("请重新导入场景".into());
    }
    let dir = path
        .parent()
        .unwrap()
        .join("textures")
        .canonicalize()
        .map_err(|_| "场景纹理目录缺失")?;
    let (w, h) = dimensions(m.width, m.height, limit)?;
    let mut assets = folder.and_then(sonora_core::scene::motion_assets);
    *systems = m
        .particles
        .or_else(|| assets.as_mut().map(|a| std::mem::take(&mut a.particles)))
        .unwrap_or_default();
    let scale = w as f32 / m.width as f32;
    for sys in systems.iter_mut() {
        for i in 0..2 {
            sys.origin[i] *= scale;
            sys.scale[i] *= scale;
        }
    }
    let rgb = |color: [f32; 3]| color.map(|v| (v.clamp(0., 1.) * 255.) as u8);
    let [r, g, b] = rgb(m.clear_color);
    let mut graph = format!("color=c=0x{r:02x}{g:02x}{b:02x}:s={w}x{h}:r=24,format=rgba[b0];");
    let mut n = 0;
    let mut animated = false;
    for l in &m.layers {
        if l.alpha <= 0.
            || [
                "提示框",
                "提示层",
                "赞助",
                "sponsor",
                "preview",
                "预览图",
                "二维码",
                "关注",
                "打赏",
            ]
            .iter()
            .any(|s| l.name.to_lowercase().contains(s))
        {
            continue;
        }
        let Ok(p) = dir.join(&l.texture).canonicalize() else {
            continue;
        };
        if p.parent() != Some(&dir) || !p.is_file() {
            continue;
        }
        let sx = (l.size[0].abs() * scale).round() as u32;
        let sy = (l.size[1].abs() * scale).round() as u32;
        if sx == 0 || sy == 0 || sx > 4096 || sy > 4096 {
            continue;
        }
        if let Some((_, model, clip, rate)) = assets
            .as_ref()
            .and_then(|a| a.rigs.iter().find(|r| r.0 == l.id))
        {
            let pixels = match p.extension().and_then(|e| e.to_str()) {
                Some("rgba") => m
                    .textures
                    .iter()
                    .find(|t| t.name == l.texture && t.width <= 4096 && t.height <= 4096)
                    .and_then(|t| {
                        if p.metadata().ok()?.len() != t.width as u64 * t.height as u64 * 4 {
                            return None;
                        }
                        Some((std::fs::read(&p).ok()?, t.width, t.height))
                    }),
                Some("png" | "webp" | "jpg") => image::open(&p)
                    .ok()
                    .map(|img| (img.to_rgba8().into_raw(), img.width(), img.height())),
                _ => None,
            };
            if let Some(mesh) = pixels.and_then(|(data, tw, th)| {
                rig::Rig::load(model, *clip, *rate, l, &data, tw, th, scale)
            }) {
                rigs.push(mesh);
                animated = true;
                continue;
            }
        }
        match p.extension().and_then(|s| s.to_str()) {
            Some("mp4") => {
                video_input(cmd, &p);
                animated = true;
            }
            Some("rgba") => {
                let Some(t) = m.textures.iter().find(|t| t.name == l.texture) else {
                    continue;
                };
                if !(1..=16384).contains(&t.width)
                    || !(1..=16384).contains(&t.height)
                    || p.metadata().map(|v| v.len()).unwrap_or(0)
                        != t.width as u64 * t.height as u64 * 4
                {
                    continue;
                }
                cmd.args([
                    "-f",
                    "rawvideo",
                    "-pixel_format",
                    "rgba",
                    "-video_size",
                    &format!("{}x{}", t.width, t.height),
                    "-i",
                ])
                .arg(p);
            }
            Some("png" | "jpg" | "webp") => {
                // 随包 FFmpeg 未启用 PNG 解码，静态贴图由 image 预缩放。
                let Ok(bitmap) = image::open(p) else { continue };
                let raw = bitmap
                    .resize_exact(sx, sy, image::imageops::FilterType::Triangle)
                    .into_rgba8();
                let mut file = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
                std::io::Write::write_all(&mut file, raw.as_raw()).map_err(|e| e.to_string())?;
                cmd.args([
                    "-f",
                    "rawvideo",
                    "-pixel_format",
                    "rgba",
                    "-video_size",
                    &format!("{sx}x{sy}"),
                    "-i",
                ])
                .arg(file.path());
                temp.push(file);
            }
            _ => continue,
        }
        graph += &format!("[{n}:v]scale={sx}:{sy},format=rgba");
        if l.size[0] < 0. {
            graph += ",hflip"
        }
        if l.size[1] < 0. {
            graph += ",vflip"
        }
        if l.angle != 0. {
            let a = l.angle.to_radians();
            graph += &format!(",rotate={a}:ow=rotw({a}):oh=roth({a}):c=none")
        }
        if let Some(key) = &l.color_key {
            let [r, g, b] = rgb(key.color);
            graph += &format!(
                ",colorkey=0x{r:02x}{g:02x}{b:02x}:{}:{}",
                key.tolerance.clamp(0.01, 1.),
                key.fuzziness.clamp(0., 1.)
            );
            if key.invert {
                graph += ",lut=a=negval"
            }
            if key.alpha > 0. {
                graph += &format!(",lut=a='val+(255-val)*{}'", key.alpha.clamp(0., 1.))
            }
        }
        let [r, g, b] = l.color.map(|v| (v * l.brightness).clamp(0., 2.));
        graph += &format!(
            ",colorchannelmixer=rr={r}:gg={g}:bb={b}:aa={}[l{n}];",
            l.alpha.clamp(0., 1.)
        );
        let x = l.origin[0] * scale;
        let y = l.origin[1] * scale;
        // 不做任何整层位移：原版 WebGL 的 water 效果是 UV 微扰（近似水波），
        // parallax 是随鼠标的视差，都不会平移图层本身。这里若给水波层加
        // sin(t) 位移，两份相同人物图层会错位漂移，出现“重影/半透明”。
        graph+=&format!("[b{n}][l{n}]overlay=x='{x}-overlay_w/2':y='{y}-overlay_h/2':format=rgb[b{}];",n+1);
        n += 1;
        if n >= 48 {
            break;
        }
    }
    if n == 0 && rigs.is_empty() && systems.is_empty() {
        return Err("没有可用的场景图层".into());
    }
    Ok((w, h, format!("{graph}[b{n}]null"), animated))
}

fn decode(
    state: &Pipeline,
    path: &Path,
    kind: &str,
    blur: u32,
    folder: Option<&Path>,
    limit: u32,
) -> Result<(), String> {
    if kind == "picture" {
        // 静态背景图按窗口长边给足分辨率（至少 1920），避免 4K 屏上被放大发糊。
        let side = limit.max(1920);
        let bitmap = image::open(path)
            .map_err(|_| "无法读取背景图")?
            .thumbnail(side, side)
            .into_rgba8();
        let frame = Frame::clone_from_slice(bitmap.as_raw(), bitmap.width(), bitmap.height());
        *state.latest.lock().unwrap() = Some(Ok(frame));
        return Ok(());
    }
    let mut temp = Vec::new();
    let mut cmd = sonora_core::media_compat::command()?;
    cmd.args(["-loglevel", "error", "-filter_complex_threads", "2"]);
    let mut rigs = Vec::new();
    let mut systems = Vec::new();
    let (w, h, mut graph, moving) = if kind == "scene" {
        scene(
            &mut temp,
            &mut cmd,
            path,
            limit,
            &mut rigs,
            &mut systems,
            folder,
        )?
    } else {
        let (w, h) = crate::video_shots::resolution(path).ok_or("无法识别视频")?;
        video_input(&mut cmd, path);
        let (w, h) = dimensions(w, h, limit)?;
        (w, h, format!("[0:v]fps=24,scale={w}:{h}"), true)
    };
    let particles = particles::Particles::new(&systems)?;
    let moving = moving || particles.is_some();
    if blur > 0 {
        graph += &format!(",gblur=sigma={}:steps=2", blur as f32 * w as f32 / 4000.);
    }
    graph += ",format=rgba[out]";
    cmd.args(["-filter_complex", &graph, "-map", "[out]", "-an", "-sn"]);
    if !moving {
        cmd.args(["-frames:v", "1"]);
    }
    cmd.args(["-threads", "1", "-f", "rawvideo", "pipe:1"])
        .stdout(Stdio::piped())
        .stdin(Stdio::null());
    let mut stdout = {
        let mut slot = state.process.lock().unwrap();
        if state.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Ok(());
        }
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let stdout = child.stdout.take().unwrap();
        *slot = Some(child);
        stdout
    };
    let epoch = Instant::now();
    loop {
        let start = Instant::now();
        let mut frame = Frame::new(w, h);
        stdout
            .read_exact(frame.make_mut_bytes())
            .map_err(|_| "解码失败，请检查壁纸文件")?;
        for mesh in &rigs {
            mesh.draw(&mut frame, epoch.elapsed().as_secs_f32());
        }
        if let Some(fx) = &particles {
            fx.draw(&mut frame, epoch.elapsed().as_secs_f32());
        }
        *state.latest.lock().unwrap() = Some(Ok(frame));
        if !moving {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs_f64(1. / 24.).saturating_sub(start.elapsed()));
    }
}

fn start(path: PathBuf, kind: String, blur: u32, folder: Option<PathBuf>, limit: u32) -> Playback {
    let state = Arc::<Pipeline>::default();
    let handle = Playback(state.clone());
    std::thread::spawn(move || {
        if let Err(e) = decode(&state, &path, &kind, blur, folder.as_deref(), limit) {
            *state.latest.lock().unwrap() = Some(Err(e));
        }
        if let Some(mut child) = state.process.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    });
    handle
}

fn cached(dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if let Some(name) = p.file_name() {
        let local = if name == "manifest.json" {
            p.parent()
                .and_then(Path::file_name)
                .map(|id| dir.join("scenes").join(id).join(name))
        } else {
            Some(dir.join("backgrounds").join(name))
        };
        if let Some(found) = local.filter(|p| p.is_file()) {
            return found;
        }
    }
    p.to_owned()
}

/// 缩图转 Slint Image（新手引导封面岛等小图共用）。
pub fn thumbnail_image(img: &image::DynamicImage, side: u32) -> slint::Image {
    let img = img.thumbnail(side, side).into_rgba8();
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    );
    slint::Image::from_rgba8(buf)
}

/// 壁纸类型的中文名（标题下「视频 · 已缓存 N 张」提示用，S198）。
pub fn kind_label(kind: &str) -> &'static str {    match kind {
        "video" => "视频",
        "picture" => "图片",
        "scene" => "场景",
        _ => "壁纸",
    }
}

/// 解析一张壁纸的预览图来源；失败返回给界面看的原因（S199：首次加载显示占位，
/// 失败写明原因并可重试，成功即时替换，重开复用已有缩略图/缓存）。
fn preview_for(dir: &Path, w: &sonora_core::state::WallpaperSettings) -> Result<PathBuf, String> {
    let media = cached(dir, &w.media_path);
    if let Some(found) = w
        .preview_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Ok(found);
    }
    if let Some(base) = w.source_folder.as_deref().map(PathBuf::from) {
        if let Some(found) = ["preview.jpg", "preview.png", "preview.webp", "preview.gif"]
            .iter()
            .map(|f| base.join(f))
            .find(|f| f.is_file())
        {
            return Ok(found);
        }
    }
    match w.kind.as_str() {
        "video" => match crate::video_shots::cover(dir, &media) {
            Some(shot) => Ok(shot),
            None if !media.is_file() => Err("壁纸文件不存在".into()),
            None => Err("未能抽取视频封面".into()),
        },
        "picture" => {
            if media.is_file() {
                Ok(media)
            } else {
                Err("壁纸文件不存在".into())
            }
        }
        "scene" => Err("场景暂无预览".into()),
        _ => Err("该类型暂无预览".into()),
    }
}

/// 场景壁纸的预览图：场景包通常不带 preview 图，原版会渲染一帧并缓存；
/// 迁移版此前直接返回「场景暂无预览」，导致预览栏里场景壁纸永远是占位图。
/// 这里按小尺寸（长边 528，与缩略图口径一致）跑一次同一套场景管线取首帧，
/// rigs / 粒子在 t=0 叠加一次，保证构图与正式渲染一致。
fn scene_preview(dir: &Path, w: &sonora_core::state::WallpaperSettings) -> Result<Frame, String> {
    let manifest = cached(dir, &w.media_path);
    if !manifest.is_file() {
        return Err("壁纸文件不存在".into());
    }
    let folder = w.source_folder.as_deref().map(PathBuf::from);
    let mut temp = Vec::new();
    let mut cmd = sonora_core::media_compat::command()?;
    cmd.args(["-loglevel", "error", "-filter_complex_threads", "2"]);
    let mut rigs = Vec::new();
    let mut systems = Vec::new();
    let (width, height, mut graph, _) = scene(
        &mut temp,
        &mut cmd,
        &manifest,
        528,
        &mut rigs,
        &mut systems,
        folder.as_deref(),
    )?;
    graph += ",format=rgba[out]";
    cmd.args([
        "-filter_complex",
        &graph,
        "-map",
        "[out]",
        "-an",
        "-sn",
        "-frames:v",
        "1",
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "pipe:1",
    ])
    .stdout(Stdio::piped())
    .stdin(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法读取场景输出".to_string())?;
    let mut frame = Frame::new(width, height);
    let read = stdout.read_exact(frame.make_mut_bytes());
    let _ = child.kill();
    let _ = child.wait();
    read.map_err(|_| "场景预览渲染失败".to_string())?;
    for mesh in &rigs {
        mesh.draw(&mut frame, 0.);
    }
    if let Some(fx) = particles::Particles::new(&systems)? {
        fx.draw(&mut frame, 0.);
    }
    Ok(frame)
}

/// 预览帧解码：GIF 逐帧（上限 48 帧，预览栏 GIF 要动起来，对齐原版），其余图单帧。
fn preview_frames(path: &Path) -> Result<Vec<Frame>, String> {
    let is_gif = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("gif"))
        .unwrap_or(false);
    use image::AnimationDecoder;
    if is_gif {
        let file = std::fs::File::open(path).map_err(|error| format!("预览图无法读取：{error}"))?;
        let decoder =
            image::codecs::gif::GifDecoder::new(std::io::BufReader::new(file))
                .map_err(|error| format!("预览图无法读取：{error}"))?;
        let frames = decoder
            .into_frames()
            .collect_frames()
            .map_err(|error| format!("预览图无法读取：{error}"))?;
        let mut out = Vec::new();
        for frame in frames.into_iter().take(48) {
            let img = image::imageops::thumbnail(frame.buffer(), 528, 330);
            out.push(Frame::clone_from_slice(
                img.as_raw(),
                img.width(),
                img.height(),
            ));
        }
        if out.is_empty() {
            return Err("预览图没有可用帧".into());
        }
        return Ok(out);
    }
    let img = image::open(path).map_err(|error| format!("预览图无法读取：{error}"))?;
    let img = img.thumbnail(528, 330).into_rgba8();
    Ok(vec![Frame::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    )])
}

/// 为一张壁纸生成缩略图（后台线程）：成功写 preview + state=1，失败写 state=2 + 原因。
/// GIF 额外带上逐帧动画（row.frames，多帧时界面按 90ms 轮播）。
fn spawn_thumb(ui: &AppWindow, dir: &Path, rev: i32, index: usize, w: sonora_core::state::WallpaperSettings) {
    let weak = ui.as_weak();
    let dir = dir.to_owned();
    let key = w.id.clone();
    std::thread::spawn(move || {
        // 场景走实时渲染首帧，其余类型仍从预览图/封面抽取。
        let outcome: Result<(Frame, Vec<Frame>), String> = if w.kind == "scene" {
            scene_preview(&dir, &w).map(|buf| (buf, Vec::new()))
        } else {
            preview_for(&dir, &w).and_then(|path| {
                let frames = preview_frames(&path)?;
                let first = frames.first().cloned().ok_or("预览图为空")?;
                Ok((first, frames))
            })
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            use slint::Model;
            if ui.get_wallpaper_revision() != rev {
                return;
            }
            let model = ui.get_wall_items();
            let Some(mut row) = model.row_data(index) else {
                return;
            };
            if row.key.as_str() != key.as_str() {
                return;
            }
            match outcome {
                Ok((first, frames)) => {
                    row.preview = Image::from_rgba8(first);
                    row.state = 1;
                    row.note = "".into();
                    row.frames = if frames.len() > 1 {
                        ModelRc::new(VecModel::from(
                            frames.into_iter().map(Image::from_rgba8).collect::<Vec<_>>(),
                        ))
                    } else {
                        ModelRc::default()
                    };
                    if row.active && ui.get_wall_preview().size().width == 0 {
                        ui.set_wall_preview(row.preview.clone());
                    }
                }
                Err(reason) => {
                    row.preview = Image::default();
                    row.state = 2;
                    row.note = reason.into();
                    row.frames = ModelRc::default();
                }
            }
            model.set_row_data(index, row);
        });
    });
}

fn thumbnails(ui: &AppWindow, s: &Settings, dir: &Path, rev: i32) {
    let selected = s.wallpaper.as_ref().map(|v| v.id.clone());
    ui.set_wallpaper_name(
        s.wallpaper
            .as_ref()
            .map(|v| v.title.as_str())
            .unwrap_or_default()
            .into(),
    );
    ui.set_wall_preview(Image::default());
    let rows: Vec<_> = s
        .wallpapers
        .iter()
        .map(|w| crate::WallThumb {
            key: w.id.as_str().into(),
            title: w.title.as_str().into(),
            active: selected.as_ref() == Some(&w.id),
            preview: Image::default(),
            frames: ModelRc::default(),
            state: 0,
            note: "".into(),
        })
        .collect();
    ui.set_wall_items(slint::ModelRc::new(slint::VecModel::from(rows)));
    for (index, w) in s.wallpapers.iter().cloned().enumerate() {
        spawn_thumb(ui, dir, rev, index, w);
    }
}

/// 单张缩略图重试（S199）：把该行退回「生成中…」并重新走预览生成。
pub fn retry_thumb(ui: &AppWindow, db: &Db, dir: &Path, key: &str) {
    let s = Settings::load(db);
    let Some(index) = s.wallpapers.iter().position(|w| w.id == key) else {
        return;
    };
    let w = s.wallpapers[index].clone();
    let rev = ui.get_wallpaper_revision();
    {
        use slint::Model;
        let model = ui.get_wall_items();
        if let Some(mut row) = model.row_data(index) {
            if row.key.as_str() != key {
                return;
            }
            row.preview = Image::default();
            row.frames = ModelRc::default();
            row.state = 0;
            row.note = "".into();
            model.set_row_data(index, row);
        }
    }
    spawn_thumb(ui, dir, rev, index, w);
}

#[derive(Default)]
struct Renderer {
    folder: Option<PathBuf>,
    reduced: bool,
    revision: Option<i32>,
    blur: u32,
    due: Option<Instant>,
    active: Option<Playback>,
    loaded: bool,
    source: Option<(PathBuf, String)>,
    fallback: Option<PathBuf>,
    title: String,
    failed: bool,
    // 渲染器健壮性：此前读帧失败一次就 failed=true，壁纸要改设置才恢复。
    // 现在连续失败 3 次才判死，中间按 1.5s 退避自动重试（ffmpeg 管道瞬断、
    // 切设备时的短暂抖动都不该让壁纸永久黑屏）。
    attempts: u32,
    retry_at: Option<Instant>,
}
impl Renderer {
    fn tick(&mut self, ui: &AppWindow, db: &Db, dir: &Path) {
        let rev = ui.get_wallpaper_revision();
        // S192：毛玻璃不再是壁纸帧的 gblur（需要重启 ffmpeg 解码、等防抖），
        // 改由界面层按 ui.blur 实时混合；这里每次都按清晰帧解码。
        let blur = 0u32;
        if self.revision != Some(rev) {
            *self = Self::default();
            self.revision = Some(rev);
            ui.set_wallpaper_frame(Image::default());
            let s = Settings::load(db);
            thumbnails(ui, &s, dir, rev);
            ui.set_bg_image_name(
                s.background_image
                    .as_deref()
                    .and_then(|p| Path::new(p).file_name())
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
            );
            let enabled = s.wallpaper_enabled && s.wallpaper.is_some();
            ui.set_wallpaper_text(if enabled { "已启用" } else { "未启用" }.into());
            // S198：标题下的「类型 · 已缓存 N 张」——类型取当前壁纸种类。
            ui.set_wallpaper_kind(
                s.wallpaper
                    .as_ref()
                    .map(|w| kind_label(&w.kind))
                    .unwrap_or("")
                    .into(),
            );
            self.fallback = s
                .background_image
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|v| cached(dir, v));
            self.title = "尚未导入壁纸".into();
            if let Some(w) = s.wallpaper {
                self.folder = w.source_folder.map(PathBuf::from);
                self.title = w.title;
                let p = cached(dir, &w.media_path);
                if self.fallback.as_ref() == Some(&p) {
                    self.fallback = None;
                }
                if enabled {
                    self.source = Some((p, w.kind));
                } else {
                    self.title += " · 已停用";
                }
            }
            self.blur = blur;
            ui.set_wallpaper_info(self.title.as_str().into());
        }
        let hidden = !ui.window().is_visible()
            || ui.window().is_minimized()
            || ui.get_video_theater()
            || (ui.get_listening() && ui.get_bg_mode() != 9);
        let reduced =
            ui.get_reduce_motion() && self.source.as_ref().is_some_and(|(_, k)| k != "picture");
        let dynamic = self.source.is_some() && !reduced && !self.failed;
        if self.reduced != reduced {
            self.reduced = reduced;
            self.loaded = false;
            ui.set_wallpaper_frame(Image::default());
        }
        if hidden {
            if !self.loaded && self.active.is_none() {
                return;
            }
            self.active = None;
            self.loaded = false;
            ui.set_wallpaper_frame(Image::default());
            return;
        }
        if !self.loaded {
            // 退避窗口内不重启管线，避免 41ms 一次的重试风暴
            if let Some(at) = self.retry_at {
                if Instant::now() < at {
                    return;
                }
                self.retry_at = None;
            }
            self.active = None;
            self.loaded = true;
            let source = self
                .source
                .clone()
                .filter(|_| dynamic)
                .or_else(|| self.fallback.clone().map(|p| (p, "picture".into())));
            if let Some((path, kind)) = source {
                // 壁纸清晰度对齐原版：原版 scene 走 WebGL 按窗口×DPR 渲染、视频壁纸用
                // 原生 <video> 按源分辨率铺满；Slint 版此前统一限 1280（4K→720p）再被
                // 铺满 1322×862 放大 1.2 倍，观感发糊。这里按窗口物理长边 ×1.25 取
                // 解码上限（1280–2560）。S192 起毛玻璃在界面层实时叠加，不再降分辨率。
                let win_px = ui.window().size();
                let long_phys = win_px.width.max(win_px.height) as f32;
                let limit = ((long_phys * 1.25).ceil() as u32).clamp(1280, 2560);
                self.active = Some(start(
                    path,
                    kind.clone(),
                    0,
                    self.folder.clone(),
                    limit,
                ));
            } else {
                ui.set_wallpaper_frame(Image::default());
            }
            if !self.failed {
                ui.set_wallpaper_info(
                    format!(
                        "{}{}",
                        self.title,
                        if reduced {
                            " · 减少动态效果，已暂停"
                        } else {
                            ""
                        }
                    )
                    .into(),
                );
            }
        }
        let result = self
            .active
            .as_ref()
            .and_then(|v| v.0.latest.lock().unwrap().take());
        match result {
            Some(Ok(frame)) => {
                self.attempts = 0;
                self.retry_at = None;
                if dynamic && self.source.as_ref().is_some_and(|(_, k)| k == "scene") {
                    ui.set_wallpaper_info("场景 · 内置渲染".into());
                }
                let frame = Image::from_rgba8(frame);
                if dynamic {
                    ui.set_wall_preview(frame.clone());
                }
                ui.set_wallpaper_frame(frame)
            }
            Some(Err(e)) => {
                self.active = None;
                ui.set_wallpaper_frame(Image::default());
                if dynamic {
                    self.attempts += 1;
                    self.loaded = false;
                    if self.attempts >= 3 {
                        self.failed = true;
                        ui.set_wallpaper_info(format!("{} · {e}", self.title).into());
                    } else {
                        self.retry_at = Some(Instant::now() + Duration::from_millis(1500));
                        ui.set_wallpaper_info(
                            format!("{} · 渲染重试中（{}/3）", self.title, self.attempts).into(),
                        );
                    }
                } else {
                    ui.set_wallpaper_info(format!("{} · {e}", self.title).into());
                }
            }
            None => {}
        }
    }
}
pub fn install(ui: &AppWindow, db: Arc<Db>, dir: PathBuf) -> Timer {
    let timer = Timer::default();
    let ui = ui.as_weak();
    let renderer = std::cell::RefCell::new(Renderer::default());
    timer.start(TimerMode::Repeated, Duration::from_millis(41), move || {
        if let Some(ui) = ui.upgrade() {
            renderer.borrow_mut().tick(&ui, &db, &dir);
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires SONORA_RIG_FOLDER"]
    fn workshop_motion() {
        let folder = PathBuf::from(std::env::var_os("SONORA_RIG_FOLDER").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let m = sonora_core::scene::prepare_scene_sync(
            folder.to_str().unwrap(),
            dir.path().to_str().unwrap(),
        )
        .unwrap();
        let mut rigs = Vec::new();
        let mut systems = Vec::new();
        let mut cmd = sonora_core::media_compat::command().unwrap();
        let (w, h, _, _) = scene(
            &mut Vec::new(),
            &mut cmd,
            Path::new(&m.manifest_path),
            800,
            &mut rigs,
            &mut systems,
            Some(&folder),
        )
        .unwrap();
        eprintln!("rigs {} systems {}", rigs.len(), systems.len());
        assert!(rigs.len() >= 2);
        let mut first = Frame::new(w, h);
        let mut second = Frame::new(w, h);
        for mesh in rigs {
            mesh.draw(&mut first, 0.);
            mesh.draw(&mut second, 1.3);
        }
        assert_ne!(first.as_bytes() == second.as_bytes(), true);
        let fx = particles::Particles::new(&systems).unwrap().unwrap();
        let mut blank = Frame::new(w, h);
        fx.draw(&mut blank, 0.4);
        assert!(blank.as_bytes().iter().any(|&b| b != 0));
    }
    #[test]
    fn bounded_frames() {
        assert_eq!(dimensions(3840, 2160, 1280).unwrap(), (1280, 720));
        assert!(dimensions(0, 800, 800).is_err());
    }
    #[test]
    #[ignore = "requires SONORA_WALLPAPER_FIXTURES and bundled ffmpeg"]
    fn render_fixtures() {
        for p in std::env::split_paths(&std::env::var_os("SONORA_WALLPAPER_FIXTURES").unwrap()) {
            let kind = match p.extension().unwrap().to_str().unwrap() {
                "json" => "scene",
                "mp4" => "video",
                _ => "picture",
            };
            let profile = tempfile::tempdir().unwrap();
            let input = if kind == "video" {
                let list = crate::wallpaper_import::scan(p.parent().unwrap()).unwrap();
                let item = list
                    .iter()
                    .find(|item| Path::new(&item.folder) == p.canonicalize().unwrap())
                    .unwrap();
                let imported =
                    crate::wallpaper_import::import(Path::new(&item.folder), profile.path())
                        .unwrap();
                PathBuf::from(imported.media_path)
            } else {
                p.clone()
            };
            let playback = start(input, kind.into(), 55, None, 1280);
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut first = None;
            loop {
                assert!(Instant::now() < deadline, "timeout {p:?}");
                if let Some(frame) = playback.0.latest.lock().unwrap().take() {
                    let frame = frame.unwrap();
                    let pixels = frame.as_bytes();
                    assert!(pixels.chunks_exact(4).any(|v| v != &pixels[..4]));
                    if kind == "picture" || first.as_ref().is_some_and(|v: &Vec<u8>| v != pixels) {
                        break;
                    }
                    first = Some(pixels.to_vec());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let state = playback.0.clone();
            drop(playback);
            assert!(state.process.lock().unwrap().is_none());
            eprintln!("rendered {p:?}");
        }
    }
}
