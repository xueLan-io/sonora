//! 分享图（歌单 / 排行 / 单曲）的 Skia 渲染。
//!
//! 之前这里用手写像素条画「纯色方块」代替文字，导出的 PNG 没有标题、歌名、次数，
//! 预览也只是文字列表；现在改用 Skia 真正绘制文字、封面缩略图、渐变与圆角卡片，
//! 预览与导出共用同一份渲染函数，排版对齐原版 `app/js/playlist-export.js`。
use skia_safe::{
    gradient::{Colors, Gradient, Interpolation},
    Canvas, Color4f, Data, Font, FontMgr, Image as SkImage, Paint, Rect, RRect, TileMode,
    Typeface,
};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Clone)]
pub struct ShareRow {
    pub title: String,
    pub subtitle: String,
    /// 右侧数据（"12 次" / "约 3:45"）
    pub value: String,
    pub cover: Option<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    Track,
    Playlist,
    Ranking,
}

#[derive(Clone)]
pub struct ShareSpec {
    pub kind: ShareKind,
    /// 标题（歌单名 / 曲名 / 收听排行榜）
    pub head: String,
    /// 副标题（"共 N 首 · 总时长" 之类）
    pub caption: String,
    /// 歌单简介（分享图头图下方最多三行，原版 playlistImageOf descLines）
    pub description: String,
    /// 大封面（歌单分享图头图用；排行/单曲走 rows 或文本卡）
    pub cover: Option<PathBuf>,
    /// 文本行（非排行 / 非歌单分享图用）
    pub lines: Vec<String>,
    /// 结构化条目：排行（封面 + 次数）与歌单（歌名 / 歌手·专辑 / 时长）
    pub rows: Vec<ShareRow>,
    /// 周期标签（累计榜 / 本周榜）
    pub period_label: String,
    /// 总条目数（rows 可能截断；敬单尾部提示与排行副标题用完整数）
    pub total_rows: usize,
    /// 输出文件名前缀
    pub slug: String,
    /// 主色（封面取样失败用默认蓝青）
    pub accent: [u8; 3],
    /// 单曲收听分享：收听次数（原版 playCountImageOf）
    pub play_count: u64,
    /// 单曲收听分享：可选附加说明（原版 meta，默认空）
    pub meta: String,
}

const WIDTH: f32 = 1080.0;
const PAD: f32 = 40.0;
const MAX_RANKING_ROWS: usize = 24;
const MAX_SHARE_ROWS: usize = 80;

struct Fonts {
    regular: Typeface,
    bold: Typeface,
}

fn fonts() -> Result<&'static Fonts, String> {
    static FONTS: OnceLock<Result<Fonts, String>> = OnceLock::new();
    match FONTS.get_or_init(load_fonts) {
        Ok(f) => Ok(f),
        Err(e) => Err(e.clone()),
    }
}

fn load_fonts() -> Result<Fonts, String> {
    let dir = PathBuf::from(
        std::env::var_os("WINDIR").unwrap_or_else(|| std::ffi::OsString::from("C:\\Windows")),
    )
    .join("Fonts");
    let mgr = FontMgr::new();
    let load = |names: &[&str]| -> Option<Typeface> {
        for name in names {
            let path = dir.join(name);
            if let Ok(bytes) = std::fs::read(&path) {
                if let Some(face) = mgr.new_from_bytes(&bytes, 0) {
                    return Some(face);
                }
            }
        }
        None
    };
    let regular = load(&["msyh.ttc", "msyh.ttf", "simhei.ttf", "simsun.ttc"])
        .or_else(|| mgr.legacy_make_typeface("Microsoft YaHei", skia_safe::FontStyle::normal()))
        .ok_or_else(|| "找不到可用的中文字体（msyh.ttc / simhei.ttf）".to_string())?;
    let bold = load(&["msyhbd.ttc", "msyhbd.ttf", "msyh.ttc", "simhei.ttf"])
        .or_else(|| mgr.legacy_make_typeface("Microsoft YaHei", skia_safe::FontStyle::bold()))
        .unwrap_or_else(|| regular.clone());
    Ok(Fonts { regular, bold })
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color4f {
    Color4f::new(
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a,
    )
}

fn fill_paint(color: Color4f) -> Paint {
    let mut p = Paint::new(color, None);
    p.set_anti_alias(true);
    p
}

/// 从封面取主色：缩到 8×8 后求平均，失败用默认蓝青。
pub fn accent_from_cover(path: Option<&Path>) -> [u8; 3] {
    let Some(path) = path else {
        return [120, 190, 220];
    };
    let Ok(img) = image::open(path) else {
        return [120, 190, 220];
    };
    let small = img.thumbnail(8, 8).to_rgb8();
    let mut sum = [0u32; 3];
    let mut n = 0u32;
    for px in small.pixels() {
        sum[0] += px[0] as u32;
        sum[1] += px[1] as u32;
        sum[2] += px[2] as u32;
        n += 1;
    }
    if n == 0 {
        return [120, 190, 220];
    }
    let c = [
        (sum[0] / n) as u8,
        (sum[1] / n) as u8,
        (sum[2] / n) as u8,
    ];
    if c[0] as u32 + c[1] as u32 + c[2] as u32 > 24 {
        c
    } else {
        [120, 190, 220]
    }
}

fn draw_backdrop(canvas: &Canvas, width: f32, height: f32, accent: [u8; 3]) {
    let [ar, ag, ab] = accent;
    let start = rgba(
        (ar as f32 * 0.26 + 8.0).round() as u8,
        (ag as f32 * 0.26 + 10.0).round() as u8,
        (ab as f32 * 0.26 + 14.0).round() as u8,
        1.0,
    );
    let end = rgba(15, 17, 23, 1.0);
    let colors = [start, end];
    let gradient = Gradient::new(
        Colors::new(&colors, None, TileMode::Clamp, None),
        Interpolation::default(),
    );
    if let Some(shader) = skia_safe::gradient::shaders::linear_gradient(
        ((0.0, 0.0), (width, height)),
        &gradient,
        None::<&skia_safe::Matrix>,
    ) {
        let mut paint = fill_paint(rgba(15, 17, 23, 1.0));
        paint.set_shader(shader);
        canvas.draw_rect(Rect::from_xywh(0.0, 0.0, width, height), &paint);
    } else {
        let paint = fill_paint(rgba(15, 17, 23, 1.0));
        canvas.draw_rect(Rect::from_xywh(0.0, 0.0, width, height), &paint);
    }

    // 右上角径向强调色光晕
    let cx = width - 200.0;
    let cy = 110.0f32.min(height * 0.2);
    let radius = width.max(height) * 0.55;
    let glow = [rgba(ar, ag, ab, 0.16), rgba(ar, ag, ab, 0.0)];
    let gradient = Gradient::new(
        Colors::new(&glow, None, TileMode::Clamp, None),
        Interpolation::default(),
    );
    if let Some(shader) = skia_safe::gradient::shaders::radial_gradient(
        ((cx, cy), radius),
        &gradient,
        None::<&skia_safe::Matrix>,
    ) {
        let mut paint = fill_paint(rgba(0, 0, 0, 0.0));
        paint.set_shader(shader);
        canvas.draw_rect(Rect::from_xywh(0.0, 0.0, width, height), &paint);
    }
}

fn draw_card(canvas: &Canvas, width: f32, height: f32) {
    let rect = Rect::from_xywh(PAD, PAD, width - PAD * 2.0, height - PAD * 2.0);
    let rrect = RRect::new_rect_xy(rect, 22.0, 22.0);
    canvas.draw_rrect(rrect, &fill_paint(rgba(255, 255, 255, 1.0).with_a(0.045)));
    let mut stroke = fill_paint(rgba(255, 255, 255, 1.0).with_a(0.10));
    stroke.set_style(skia_safe::PaintStyle::Stroke);
    stroke.set_stroke_width(1.0);
    canvas.draw_rrect(rrect, &stroke);
}

trait WithAlpha {
    fn with_a(self, alpha: f32) -> Color4f;
}
impl WithAlpha for Color4f {
    fn with_a(mut self, alpha: f32) -> Color4f {
        self.a = alpha;
        self
    }
}

fn draw_round_rect(
    canvas: &Canvas,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    color: Color4f,
) {
    let rect = Rect::from_xywh(x, y, w, h);
    canvas.draw_round_rect(rect, radius, radius, &fill_paint(color));
}

fn clip_text(font: &Font, text: &str, max_width: f32) -> String {
    if font.measure_str(text, None).0 <= max_width {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let mut trial = out.clone();
        trial.push(ch);
        trial.push('…');
        if font.measure_str(&trial, None).0 > max_width {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() && !text.is_empty() {
        // 极窄时至少保留一个字符
        out = text.chars().next().map(|c| c.to_string()).unwrap_or_default();
    }
    out.push('…');
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    canvas: &Canvas,
    fonts: &Fonts,
    text: &str,
    x: f32,
    baseline: f32,
    size: f32,
    bold: bool,
    color: Color4f,
    max_width: Option<f32>,
) -> f32 {
    let tf = if bold {
        fonts.bold.clone()
    } else {
        fonts.regular.clone()
    };
    let font = Font::from_typeface(tf, size);
    let shown = match max_width {
        Some(max) => clip_text(&font, text, max),
        None => text.to_string(),
    };
    let paint = fill_paint(color);
    canvas.draw_str(&shown, (x, baseline), &font, &paint);
    font.measure_str(&shown, None).0
}

fn draw_text_right(
    canvas: &Canvas,
    fonts: &Fonts,
    text: &str,
    right: f32,
    baseline: f32,
    size: f32,
    bold: bool,
    color: Color4f,
) {
    let tf = if bold {
        fonts.bold.clone()
    } else {
        fonts.regular.clone()
    };
    let font = Font::from_typeface(tf, size);
    let width = font.measure_str(text, None).0;
    let paint = fill_paint(color);
    canvas.draw_str(text, (right - width, baseline), &font, &paint);
}

fn draw_cover(
    canvas: &Canvas,
    fonts: &Fonts,
    path: Option<&Path>,
    title: &str,
    x: f32,
    y: f32,
    size: f32,
    radius: f32,
    accent: [u8; 3],
) {
    let rect = Rect::from_xywh(x, y, size, size);
    let rrect = RRect::new_rect_xy(rect, radius, radius);
    canvas.save();
    canvas.clip_rrect(rrect, None, true);
    canvas.draw_rect(rect, &fill_paint(rgba(255, 255, 255, 0.10)));
    let drawn = path
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| SkImage::from_encoded(Data::new_copy(&bytes)))
        .map(|img| {
            let iw = img.width() as f32;
            let ih = img.height() as f32;
            if iw <= 0.0 || ih <= 0.0 {
                return;
            }
            let ratio = (size / iw).min(size / ih);
            let dw = iw * ratio;
            let dh = ih * ratio;
            let dst = Rect::from_xywh(x + (size - dw) / 2.0, y + (size - dh) / 2.0, dw, dh);
            let mut paint = Paint::default();
            paint.set_anti_alias(true);
            canvas.draw_image_rect(&img, None, dst, &paint);
        })
        .is_some();
    if !drawn {
        // 无封面：主色半透明底 + 标题首字，避免一片空白
        let tint = fill_paint(rgba(accent[0], accent[1], accent[2], 0.55));
        canvas.draw_rect(rect, &tint);
        let ch: String = title
            .trim()
            .chars()
            .next()
            .map(|c| c.to_uppercase().collect())
            .unwrap_or_else(|| "♪".to_string());
        let tf = fonts.bold.clone();
        let font = Font::from_typeface(tf, size * 0.42);
        let (w, _) = font.measure_str(&ch, None);
        let paint = fill_paint(rgba(255, 255, 255, 0.86));
        canvas.draw_str(
            &ch,
            (x + (size - w) / 2.0, y + size * 0.50 + size * 0.15),
            &font,
            &paint,
        );
    }
    canvas.restore();
}

fn draw_watermark(
    canvas: &Canvas,
    fonts: &Fonts,
    x_right: f32,
    baseline: f32,
    show: bool,
) {
    if !show {
        return;
    }
    draw_text_right(
        canvas,
        fonts,
        "SONORA 声屿",
        x_right,
        baseline,
        16.0,
        false,
        rgba(255, 255, 255, 0.42),
    );
}

fn render_ranking(
    canvas: &Canvas,
    fonts: &Fonts,
    spec: &ShareSpec,
    watermark: bool,
    width: f32,
) -> f32 {
    let accent = spec.accent;
    let [ar, ag, ab] = accent;
    let shown = spec.rows.len().min(MAX_RANKING_ROWS);
    let row_h = 74.0f32;
    let header_h = 244.0f32;
    let overflow = spec.rows.len() > shown;
    // 原版 rankingImageOf：高度不随「仅展示前 24 名」提示额外增加，提示画在底部留白里
    let height = header_h + shown as f32 * row_h + 84.0;
    let right_x = width - PAD - 32.0;

    draw_backdrop(canvas, width, height, accent);
    draw_card(canvas, width, height);

    draw_text(
        canvas,
        fonts,
        "收听排行榜",
        PAD + 40.0,
        150.0,
        46.0,
        true,
        rgba(255, 255, 255, 1.0),
        None,
    );
    draw_text(
        canvas,
        fonts,
        &format!(
            "{} · {} 首上榜歌曲",
            if spec.period_label.is_empty() {
                "累计榜"
            } else {
                spec.period_label.as_str()
            },
            spec.total_rows.max(spec.rows.len())
        ),
        PAD + 40.0,
        190.0,
        20.0,
        false,
        rgba(ar, ag, ab, 0.92),
        Some(right_x - PAD - 40.0),
    );
    let divider = fill_paint(rgba(255, 255, 255, 1.0).with_a(0.12));
    canvas.draw_rect(
        Rect::from_xywh(PAD + 40.0, 218.0, right_x - PAD - 40.0, 1.0),
        &divider,
    );

    for (i, row) in spec.rows.iter().take(shown).enumerate() {
        let y = header_h + i as f32 * row_h;
        if i % 2 == 0 {
            draw_round_rect(
                canvas,
                PAD + 24.0,
                y,
                width - (PAD + 24.0) * 2.0,
                row_h - 6.0,
                10.0,
                rgba(255, 255, 255, 1.0).with_a(0.035),
            );
        }
        let rank_color = if i < 3 {
            rgba(ar, ag, ab, 0.95)
        } else {
            rgba(255, 255, 255, 0.45)
        };
        draw_text(
            canvas,
            fonts,
            &format!("{:02}", i + 1),
            PAD + 40.0,
            y + 34.0,
            if i < 3 { 22.0 } else { 18.0 },
            true,
            rank_color,
            None,
        );
        draw_cover(
            canvas,
            fonts,
            row.cover.as_deref(),
            &row.title,
            PAD + 96.0,
            y + 7.0,
            52.0,
            10.0,
            accent,
        );
        let text_max = (right_x - 190.0) - (PAD + 164.0);
        draw_text(
            canvas,
            fonts,
            &row.title,
            PAD + 164.0,
            y + 27.0,
            19.0,
            false,
            rgba(255, 255, 255, 1.0),
            Some(text_max),
        );
        draw_text(
            canvas,
            fonts,
            &row.subtitle,
            PAD + 164.0,
            y + 53.0,
            15.0,
            false,
            rgba(255, 255, 255, 0.55),
            Some(text_max),
        );
        draw_text_right(
            canvas,
            fonts,
            &row.value,
            right_x,
            y + 40.0,
            20.0,
            true,
            rgba(ar, ag, ab, 0.95),
        );
    }

    if overflow {
        draw_text(
            canvas,
            fonts,
            &format!("仅展示前 {} 名", MAX_RANKING_ROWS),
            PAD + 40.0,
            header_h + shown as f32 * row_h + 22.0,
            14.0,
            false,
            rgba(255, 255, 255, 0.42),
            None,
        );
    }
    draw_watermark(
        canvas,
        fonts,
        right_x,
        height - PAD - 28.0,
        watermark,
    );
    height
}

/// 歌单简介折行：16px 常规、按 660 宽逐字折行、最多 3 行（原版 wrapText）。
fn playlist_desc_lines(fonts: &Fonts, text: &str) -> Vec<String> {
    let tf = fonts.regular.clone();
    let font = Font::from_typeface(tf, 16.0);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for ch in text.trim().chars() {
        let mut trial = line.clone();
        trial.push(ch);
        if font.measure_str(&trial, None).0 > 660.0 && !line.is_empty() {
            lines.push(line);
            line = String::new();
            if lines.len() == 3 {
                return lines;
            }
        }
        line.push(ch);
    }
    if !line.is_empty() && lines.len() < 3 {
        lines.push(line);
    }
    lines
}

fn playlist_divider_y(desc_lines: &[String]) -> f32 {
    let bottom = 40.0f32 + 32.0 + 280.0 + 28.0;
    let desc = 40.0f32 + 32.0 + 52.0 + 42.0 + 34.0
        + if desc_lines.is_empty() {
            0.0
        } else {
            desc_lines.len() as f32 * 26.0 - 10.0
        }
        + 22.0;
    bottom.max(desc)
}

/// 歌单分享图：对齐原版 playlistImageOf —— 280 封面 + 标题/元信息/简介 + 歌曲行（序号、歌名、
/// 歌手·专辑、时长），最多完整展示 80 首，超出给尾部提示。与导出 PNG 共用同一函数。
fn render_playlist(
    canvas: &Canvas,
    fonts: &Fonts,
    spec: &ShareSpec,
    watermark: bool,
    width: f32,
) -> f32 {
    let accent = spec.accent;
    let [ar, ag, ab] = accent;
    let cover_size = 280.0f32;
    let cover_x = PAD + 32.0;
    let cover_y = PAD + 32.0;
    let text_x = cover_x + cover_size + 36.0;
    let right_x = width - PAD - 32.0;
    let text_max = right_x - text_x;
    let title_y = cover_y + 52.0;
    let meta_y = title_y + 42.0;
    let desc_y = meta_y + 34.0;
    // 简介：16px 常规，按 660 宽逐字折行，最多 3 行（原版 wrapText）
    let desc_lines = playlist_desc_lines(fonts, &spec.description);
    let divider_y = playlist_divider_y(&desc_lines);
    let row_top = divider_y + 30.0;
    let row_h = 46.0f32;
    let shown = spec.rows.len().min(MAX_SHARE_ROWS);
    let total = spec.total_rows.max(spec.rows.len());
    let tail = total > shown;
    let height = row_top + shown as f32 * row_h + if tail { 36.0 } else { 0.0 } + 84.0;

    draw_backdrop(canvas, width, height, accent);
    draw_card(canvas, width, height);
    draw_cover(
        canvas,
        fonts,
        spec.cover.as_deref(),
        &spec.head,
        cover_x,
        cover_y,
        cover_size,
        16.0,
        accent,
    );

    draw_text(
        canvas,
        fonts,
        &spec.head,
        text_x,
        title_y,
        38.0,
        true,
        rgba(255, 255, 255, 1.0),
        Some(text_max),
    );
    draw_text(
        canvas,
        fonts,
        &spec.caption,
        text_x,
        meta_y,
        18.0,
        false,
        rgba(255, 255, 255, 0.62),
        Some(text_max),
    );
    for (i, line) in desc_lines.iter().enumerate() {
        draw_text(
            canvas,
            fonts,
            line,
            text_x,
            desc_y + i as f32 * 26.0,
            16.0,
            false,
            rgba(255, 255, 255, 0.45),
            Some(660.0),
        );
    }
    canvas.draw_rect(
        Rect::from_xywh(cover_x, divider_y, right_x - cover_x, 1.0),
        &fill_paint(rgba(255, 255, 255, 1.0).with_a(0.12)),
    );

    let rank_x = PAD + 40.0;
    let title_x = rank_x + 48.0;
    let artist_x = 560.0f32;
    for (i, row) in spec.rows.iter().take(shown).enumerate() {
        let y = row_top + i as f32 * row_h + 30.0;
        if i % 2 == 0 {
            draw_round_rect(
                canvas,
                PAD + 24.0,
                y - 27.0,
                width - (PAD + 24.0) * 2.0,
                42.0,
                10.0,
                rgba(255, 255, 255, 1.0).with_a(0.035),
            );
        }
        draw_text(
            canvas,
            fonts,
            &format!("{:02}", i + 1),
            rank_x,
            y,
            14.0,
            true,
            rgba(ar, ag, ab, 0.85),
            None,
        );
        draw_text(
            canvas,
            fonts,
            &row.title,
            title_x,
            y,
            18.0,
            false,
            rgba(255, 255, 255, 1.0),
            Some(artist_x - title_x - 24.0),
        );
        draw_text(
            canvas,
            fonts,
            &row.subtitle,
            artist_x,
            y,
            15.0,
            false,
            rgba(255, 255, 255, 0.55),
            Some(right_x - artist_x - 24.0),
        );
        draw_text_right(
            canvas,
            fonts,
            &row.value,
            right_x,
            y,
            14.0,
            false,
            rgba(255, 255, 255, 0.65),
        );
    }
    if tail {
        draw_text(
            canvas,
            fonts,
            &format!("还有 {} 首，完整清单可导出文本", total - shown),
            rank_x,
            row_top + shown as f32 * row_h + 18.0,
            14.0,
            false,
            rgba(255, 255, 255, 0.42),
            Some(right_x - rank_x),
        );
    }
    draw_watermark(canvas, fonts, right_x, height - PAD - 28.0, watermark);
    height
}

/// 居中对齐绘制（textAlign=center 的 Skia 版）：先按 max_width 省略，再按实际宽度算起点。
#[allow(clippy::too_many_arguments)]
fn draw_text_center(
    canvas: &Canvas,
    fonts: &Fonts,
    text: &str,
    center_x: f32,
    baseline: f32,
    size: f32,
    bold: bool,
    color: Color4f,
    max_width: Option<f32>,
) -> f32 {
    let tf = if bold {
        fonts.bold.clone()
    } else {
        fonts.regular.clone()
    };
    let font = Font::from_typeface(tf, size);
    let shown = match max_width {
        Some(max) => clip_text(&font, text, max),
        None => text.to_string(),
    };
    let width = font.measure_str(&shown, None).0;
    let paint = fill_paint(color);
    canvas.draw_str(&shown, (center_x - width / 2.0, baseline), &font, &paint);
    width
}

/// 单曲收听分享：对齐原版 playCountImageOf —— 1080×980，居中大封面 420、
/// 「我的收听记录」、歌名 / 歌手、「我听了这首歌 N 次」、可选 meta，右下可选水印。
fn render_track(
    canvas: &Canvas,
    fonts: &Fonts,
    spec: &ShareSpec,
    watermark: bool,
    width: f32,
) -> f32 {
    let accent = spec.accent;
    let [ar, ag, ab] = accent;
    let height = 980.0f32;
    let center_x = width / 2.0;

    draw_backdrop(canvas, width, height, accent);
    draw_card(canvas, width, height);

    draw_text_center(
        canvas,
        fonts,
        "我的收听记录",
        center_x,
        PAD + 64.0,
        18.0,
        false,
        rgba(255, 255, 255, 0.55),
        None,
    );
    draw_cover(
        canvas,
        fonts,
        spec.cover.as_deref(),
        &spec.head,
        (width - 420.0) / 2.0,
        150.0,
        420.0,
        26.0,
        accent,
    );
    let max_w = width - 180.0;
    draw_text_center(
        canvas,
        fonts,
        &spec.head,
        center_x,
        668.0,
        44.0,
        true,
        rgba(255, 255, 255, 1.0),
        Some(max_w),
    );
    draw_text_center(
        canvas,
        fonts,
        &spec.caption,
        center_x,
        716.0,
        24.0,
        false,
        rgba(255, 255, 255, 0.62),
        Some(max_w),
    );
    draw_text_center(
        canvas,
        fonts,
        &format!("我听了这首歌 {} 次", spec.play_count),
        center_x,
        826.0,
        56.0,
        true,
        rgba(ar, ag, ab, 0.95),
        Some(max_w),
    );
    if !spec.meta.trim().is_empty() {
        draw_text_center(
            canvas,
            fonts,
            &spec.meta,
            center_x,
            872.0,
            18.0,
            false,
            rgba(255, 255, 255, 0.45),
            Some(max_w),
        );
    }
    draw_watermark(
        canvas,
        fonts,
        width - PAD - 32.0,
        height - PAD - 28.0,
        watermark,
    );
    height
}

/// 渲染分享图：返回 RGB 位图（1080 宽，高度随条目数）。
pub fn render(spec: &ShareSpec, watermark: bool) -> Result<image::RgbImage, String> {
    let fonts = fonts()?;
    let accent = spec.accent;
    let _ = accent;
    // 先按内容估算高度（render_ranking/render_playlist/render_track 内部会算同一份）
    let height: f32 = match spec.kind {
        ShareKind::Ranking => {
            let shown = spec.rows.len().min(MAX_RANKING_ROWS);
            244.0 + shown as f32 * 74.0 + 84.0
        }
        ShareKind::Playlist => {
            let shown = spec.rows.len().min(MAX_SHARE_ROWS);
            let tail = spec.total_rows.max(spec.rows.len()) > shown;
            let desc_lines = playlist_desc_lines(fonts, &spec.description);
            let divider_y = playlist_divider_y(&desc_lines);
            30.0 + divider_y + shown as f32 * 46.0 + if tail { 36.0 } else { 0.0 } + 84.0
        }
        ShareKind::Track => 980.0,
    };
    let h = height.ceil() as i32;
    let w = WIDTH as i32;
    let mut surface = skia_safe::Surface::new_raster_n32_premul((w, h))
        .ok_or_else(|| "无法创建画布".to_string())?;
    {
        let canvas = surface.canvas();
        let used = match spec.kind {
            ShareKind::Ranking => render_ranking(canvas, fonts, spec, watermark, WIDTH),
            ShareKind::Playlist => render_playlist(canvas, fonts, spec, watermark, WIDTH),
            ShareKind::Track => render_track(canvas, fonts, spec, watermark, WIDTH),
        };
        debug_assert!((used - height).abs() < 0.5);
        let _ = used;
    }
    let info = skia_safe::ImageInfo::new(
        (w, h),
        skia_safe::ColorType::RGBA8888,
        skia_safe::AlphaType::Premul,
        None,
    );
    let row_bytes = w as usize * 4;
    let mut buf = vec![0u8; row_bytes * h as usize];
    if !surface.read_pixels(&info, &mut buf, row_bytes, (0, 0)) {
        return Err("读取画布像素失败".into());
    }
    let mut out = Vec::with_capacity(w as usize * h as usize * 3);
    for chunk in buf.chunks_exact(4) {
        out.extend_from_slice(&chunk[0..3]);
    }
    image::RgbImage::from_raw(w as u32, h as u32, out)
        .ok_or_else(|| "分享图位图尺寸不匹配".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking_share_renders_real_text() {
        let spec = ShareSpec {
            kind: ShareKind::Ranking,
            head: "收听排行榜".into(),
            caption: "累计榜 · 3 首上榜歌曲".into(),
            description: String::new(),
            cover: None,
            lines: Vec::new(),
            rows: vec![
                ShareRow {
                    title: "晴天".into(),
                    subtitle: "周杰伦".into(),
                    value: "12 次".into(),
                    cover: None,
                },
                ShareRow {
                    title: "夜曲".into(),
                    subtitle: "周杰伦".into(),
                    value: "8 次".into(),
                    cover: None,
                },
            ],
            period_label: "累计榜".into(),
            total_rows: 2,
            slug: "test-ranking".into(),
            accent: [120, 190, 220],
            play_count: 0,
            meta: String::new(),
        };
        let img = render(&spec, true).expect("render ranking share");
        assert_eq!(img.width(), 1080);
        let out = std::env::temp_dir().join("sonora-share-test.png");
        img.save(&out).expect("save sample");
        // 文字应当真正画进图里，而不是只有色块：检查标题区域存在多种亮度
        let mut bright = 0;
        for y in 90..170 {
            for x in 70..420 {
                let p = img.get_pixel(x, y);
                if p[0] > 180 && p[1] > 180 && p[2] > 180 {
                    bright += 1;
                }
            }
        }
        assert!(bright > 500, "标题文字像素太少：{bright}");
    }

    #[test]
    fn playlist_share_renders_cover_rows_and_watermark() {
        let spec = ShareSpec {
            kind: ShareKind::Playlist,
            head: "深夜循环".into(),
            caption: "2 首歌曲 · 7:30".into(),
            description: "写作业时听的歌单".into(),
            cover: None,
            lines: Vec::new(),
            rows: vec![
                ShareRow {
                    title: "晴天".into(),
                    subtitle: "周杰伦 · 叶惠美".into(),
                    value: "4:29".into(),
                    cover: None,
                },
                ShareRow {
                    title: "夜曲".into(),
                    subtitle: "周杰伦 · 十一月的萧邦".into(),
                    value: "3:01".into(),
                    cover: None,
                },
            ],
            period_label: String::new(),
            total_rows: 2,
            slug: "test-playlist".into(),
            accent: [120, 190, 220],
            play_count: 0,
            meta: String::new(),
        };
        let with = render(&spec, true).expect("render playlist share");
        assert_eq!(with.width(), 1080);
        // 30 + divider 380 + 2×46 + 84 = 586
        assert_eq!(with.height(), 586);
        let without = render(&spec, false).expect("render playlist without watermark");
        assert_eq!(without.height(), 586);
        assert_ne!(with.as_raw(), without.as_raw(), "水印开关应改变输出像素");
        let mut bright = 0;
        for y in 88..150 {
            for x in 380..960 {
                let p = with.get_pixel(x, y);
                if p[0] > 180 && p[1] > 180 && p[2] > 180 {
                    bright += 1;
                }
            }
        }
        assert!(bright > 300, "标题文字像素太少：{bright}");
    }

    #[test]
    fn track_share_matches_play_count_layout() {
        let spec = ShareSpec {
            kind: ShareKind::Track,
            head: "晴天".into(),
            caption: "周杰伦".into(),
            description: String::new(),
            cover: None,
            lines: Vec::new(),
            rows: Vec::new(),
            period_label: String::new(),
            total_rows: 0,
            slug: "test-track".into(),
            accent: [120, 190, 220],
            play_count: 42,
            meta: String::new(),
        };
        let with = render(&spec, true).expect("render track share");
        assert_eq!(with.width(), 1080);
        assert_eq!(with.height(), 980);
        let without = render(&spec, false).expect("render track share no watermark");
        assert_eq!(without.height(), 980);
        assert_ne!(with.as_raw(), without.as_raw(), "水印开关应改变输出像素");
        // 标题 / 次数行居中区域应有明亮文字像素
        let mut bright = 0;
        for y in 630..700 {
            for x in 200..880 {
                let p = with.get_pixel(x, y);
                if p[0] > 180 && p[1] > 180 && p[2] > 180 {
                    bright += 1;
                }
            }
        }
        assert!(bright > 300, "标题文字像素太少：{bright}");
        let mut accent_px = 0;
        for y in 780..840 {
            for x in 150..930 {
                let p = with.get_pixel(x, y);
                if p[0] > 70 && p[2] > 120 {
                    accent_px += 1;
                }
            }
        }
        assert!(accent_px > 300, "收听次数行像素太少：{accent_px}");
        let _ = std::env::temp_dir();
    }
}
