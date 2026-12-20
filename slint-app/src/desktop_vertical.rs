//! 竖版桌面歌词（原版 `writing-mode: vertical-rl; text-orientation: mixed`）离屏排版。
//!
//! Slint 没有竖排（writing-mode）与文字旋转，这里用 Skia 把整列按原版竖版规则画成带 alpha 的
//! 位图：文字从上到下排、原文列在右 / 译文列在左（Slint 侧两列并排居中）、中韩文直立、
//! 拉丁字母与数字顺时针侧转 90°、逐词已唱渐变（按词切片出独立位图，Slint 侧按词进度裁切
//! 顶→底显示）、描边与阴影、字距 .08em。
//!
//! 画布按物理像素（逻辑尺寸 × 系统缩放）渲染且每个字步进取整到物理像素，Slint 按 1:1 显示。

use skia_safe::{
    gradient::{Colors, Gradient, Interpolation},
    Canvas, Color4f, Font, FontMgr, FontStyle, Paint, PaintStyle, Point, Surface, TileMode, Typeface,
};
use std::sync::OnceLock;

/// 原版 desktop-lyrics.css 竖版口径。
const ORIG_LINE_HEIGHT: f32 = 1.35;
const TRANS_LINE_HEIGHT: f32 = 1.4;
/// `letter-spacing: .08em`
const LETTER_SPACING: f32 = 0.08;
/// 原版 text-shadow `0 1px 2px #000a` 的近似（与横向 Slint 版同口径：下移 1px、#000000a8）
const SHADOW_ALPHA: f32 = 0xa8 as f32 / 255.0;
/// `--dl-translation-opacity: .82`
const TRANS_FOLLOW_OPACITY: f32 = 0.82;
/// 译文描边宽度 = 主行 × .7
const TRANS_STROKE_SCALE: f32 = 0.7;

/// Slint 颜色 → Skia Color4f。
pub fn color4(c: slint::Color) -> Color4f {
    Color4f::new(
        c.red() as f32 / 255.0,
        c.green() as f32 / 255.0,
        c.blue() as f32 / 255.0,
        c.alpha() as f32 / 255.0,
    )
}

/// 当前样式快照（来自 DesktopLyrics 窗口属性）。
pub struct VStyle {
    pub font_size: f32,
    pub translation_size: f32,
    pub unsung: Color4f,
    pub sung: [Color4f; 3],
    pub sung_gradient: bool,
    pub gradient_angle: f32,
    pub outline: Color4f,
    pub outline_width: f32,
    pub shadow: bool,
    pub translation: Color4f,
    pub translation_follow: bool,
    pub scale: f32,
}

pub struct WordArt {
    /// 该词在列内容坐标里的顶（逻辑 px）与高。
    pub top: f32,
    pub height: f32,
    /// 该词区域的已唱渐变字位图（宽 = 列宽，高 = 词高）。
    pub image: slint::Image,
}

pub struct VerticalArt {
    pub orig_base: slint::Image,
    pub orig_words: Vec<WordArt>,
    pub orig_w: f32,
    pub orig_h: f32,
    pub trans_image: Option<slint::Image>,
    pub trans_w: f32,
    pub trans_h: f32,
    /// 每个词层的（top, height）逻辑值，主循环做滚动定位用。
    pub word_spans: Vec<(f32, f32)>,
}

struct FontSet {
    latin_bold: Option<Typeface>,
    latin_regular: Option<Typeface>,
    cjk_bold: Option<Typeface>,
    cjk_regular: Option<Typeface>,
}

fn fonts() -> &'static FontSet {
    static FONTS: OnceLock<FontSet> = OnceLock::new();
    FONTS.get_or_init(|| {
        let dir = std::path::PathBuf::from(
            std::env::var_os("WINDIR").unwrap_or_else(|| std::ffi::OsString::from("C:\\Windows")),
        )
        .join("Fonts");
        let mgr = FontMgr::new();
        let load = |names: &[&str]| -> Option<Typeface> {
            for name in names {
                if let Ok(bytes) = std::fs::read(dir.join(name)) {
                    if let Some(face) = mgr.new_from_bytes(&bytes, 0) {
                        return Some(face);
                    }
                }
            }
            None
        };
        // 原版 fallback 链 "Segoe UI", "Microsoft YaHei UI", ...：600 用 Segoe UI Semibold / 雅黑 Bold，
        // 译文 500 用 Segoe UI Regular / 雅黑 Regular。
        FontSet {
            latin_bold: load(&["seguisb.ttf", "segoeuib.ttf"])
                .or_else(|| mgr.legacy_make_typeface("Segoe UI", FontStyle::bold())),
            latin_regular: load(&["segoeui.ttf"]).or_else(|| {
                mgr.legacy_make_typeface("Segoe UI", FontStyle::normal())
            }),
            cjk_bold: load(&["msyhbd.ttc", "msyhbd.ttf", "simhei.ttf"])
                .or_else(|| mgr.legacy_make_typeface("Microsoft YaHei", FontStyle::bold())),
            cjk_regular: load(&["msyh.ttc", "msyh.ttf", "simsun.ttc"])
                .or_else(|| mgr.legacy_make_typeface("Microsoft YaHei", FontStyle::normal())),
        }
    })
}

/// 竖排时直立（不旋转）的字符：CJK 表意文字、假名、谚文、全角形式与 CJK 标点。
fn upright(c: char) -> bool {
    matches!(
        c as u32,
        0x2E80..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE1F
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x3FFFF
    )
}

fn font_for(ch: char, bold: bool, size: f32) -> Option<Font> {
    let f = fonts();
    let tf = if upright(ch) {
        if bold { f.cjk_bold.clone() } else { f.cjk_regular.clone() }
    } else if bold {
        f.latin_bold.clone()
    } else {
        f.latin_regular.clone()
    };
    tf.map(|t| Font::from_typeface(t, size))
}

fn measure_char(ch: char, bold: bool, size: f32) -> f32 {
    if upright(ch) {
        return size;
    }
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    font_for(ch, bold, size)
        .map(|font| font.measure_str(s, None).0)
        .filter(|w| *w > 0.0)
        .unwrap_or_else(|| if ch == ' ' { size * 0.3 } else { size * 0.56 })
}

#[derive(Clone)]
struct Glyph {
    ch: char,
    /// 该字在列内容坐标里的顶（逻辑 px），已对齐到物理像素。
    y: f32,
    /// 纵向步进（含字距，已对齐物理像素）。
    adv: f32,
    /// 直立（CJK）还是顺时针侧转 90°（拉丁/数字等）。
    is_upright: bool,
}

struct BuiltColumn {
    col_w: f32,
    col_w_px: u32,
    content_h: f32,
    px_h: u32,
    glyphs: Vec<Glyph>,
    /// 每个词的 (glyph 起, 末)，与 word_texts 一一对应。
    word_ranges: Vec<(usize, usize)>,
    /// 每个词的 (顶物理像素, 高物理像素)。
    word_px: Vec<(u32, u32)>,
}

fn build_column(
    text: &str,
    word_texts: &[String],
    font_size: f32,
    bold: bool,
    line_height: f32,
    scale: f32,
) -> BuiltColumn {
    let mut segments: Vec<String> = Vec::new();
    let joined: String = word_texts.concat();
    if !word_texts.is_empty() && joined == text {
        segments.extend(word_texts.iter().cloned());
    } else if !text.is_empty() {
        segments.push(text.to_string());
    }
    let col_w_px = ((font_size * line_height * scale).round() as u32).max(1);
    let col_w = col_w_px as f32 / scale;
    let ls = font_size * LETTER_SPACING;
    let mut glyphs: Vec<Glyph> = Vec::new();
    let mut word_ranges: Vec<(usize, usize)> = Vec::new();
    let mut word_px: Vec<(u32, u32)> = Vec::new();
    let mut cursor_px: u32 = 0;
    for seg in &segments {
        let start_glyph = glyphs.len();
        let start_px = cursor_px;
        for ch in seg.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            let up = upright(ch);
            let adv_log = if up {
                font_size + ls
            } else {
                measure_char(ch, bold, font_size) + ls
            };
            let adv_px = (adv_log * scale).round().max(1.0) as u32;
            glyphs.push(Glyph {
                ch,
                y: cursor_px as f32 / scale,
                adv: adv_px as f32 / scale,
                is_upright: up,
            });
            cursor_px += adv_px;
        }
        word_ranges.push((start_glyph, glyphs.len()));
        word_px.push((start_px, cursor_px.saturating_sub(start_px)));
    }
    BuiltColumn {
        col_w,
        col_w_px,
        content_h: cursor_px as f32 / scale,
        px_h: cursor_px,
        glyphs,
        word_ranges,
        word_px,
    }
}

fn fill_paint(color: Color4f) -> Paint {
    let mut p = Paint::new(color, None);
    p.set_anti_alias(true);
    p
}

/// 把 (glyph 范围, 汉字/拉丁) 画到画布；画布已按物理缩放 factor 缩放（使用逻辑坐标）。
/// `y_shift` 为逻辑 px 偏移（词层单独出图时减去词顶；阴影时 +1）。
fn draw_glyph_range(
    canvas: &Canvas,
    col: &BuiltColumn,
    range: (usize, usize),
    font_size: f32,
    bold: bool,
    paint: &Paint,
    y_shift: f32,
) {
    for g in &col.glyphs[range.0..range.1] {
        let Some(font) = font_for(g.ch, bold, font_size) else {
            continue;
        };
        let (_, fm) = font.metrics();
        // 以字体行盒中心对齐字格中心（与 Slint 横向 Text 的 vertical-alignment:center 同口径）。
        let center_off = (fm.ascent + fm.descent) / 2.0;
        let cx = col.col_w / 2.0;
        let cy = g.y + g.adv / 2.0 + y_shift;
        let s = g.ch.to_string();
        let w = font.measure_str(&s, None).0;
        if g.is_upright {
            canvas.draw_str(&s, Point::new(cx - w / 2.0, cy - center_off), &font, paint);
        } else {
            // 原版 text-orientation: mixed：拉丁字母顺时针转 90°。
            canvas.save();
            canvas.translate((cx, cy));
            canvas.rotate(90.0, None);
            canvas.draw_str(&s, Point::new(-w / 2.0, -center_off), &font, paint);
            canvas.restore();
        }
    }
}

fn new_surface(px_w: u32, px_h: u32) -> Option<Surface> {
    Surface::new_raster_n32_premul((px_w as i32, px_h as i32))
}

fn surface_to_image(mut surface: Surface, px_w: u32, px_h: u32) -> slint::Image {
    let info = skia_safe::ImageInfo::new(
        (px_w as i32, px_h as i32),
        skia_safe::ColorType::RGBA8888,
        skia_safe::AlphaType::Premul,
        None,
    );
    let row = px_w as usize * 4;
    let mut buf = vec![0u8; row * px_h as usize];
    if !surface.read_pixels(&info, &mut buf, row, (0, 0)) {
        return slint::Image::default();
    }
    let buffer =
        slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&buf, px_w, px_h);
    slint::Image::from_rgba8_premultiplied(buffer)
}

/// 原版 CSS linear-gradient(angle) 在整列文字盒（列宽 × 列内容高）上的渐变 shader。
/// `y_shift`：词层单独出图时画布坐标 = 列坐标 - y_shift。
fn column_shader(col: &BuiltColumn, style: &VStyle, y_shift: f32, opacity: f32) -> Option<skia_safe::Shader> {
    if !style.sung_gradient {
        return None;
    }
    let (w, h) = (col.col_w.max(1.0), col.content_h.max(1.0));
    let theta = style.gradient_angle.to_radians();
    // CSS：0deg 向上、顺时针；屏幕 y 向下。
    let (dx, dy) = (theta.sin(), -theta.cos());
    let len = (w * dx.abs() + h * dy.abs()).max(1.0);
    let (cx, cy) = (w / 2.0, h / 2.0);
    let p0 = Point::new(cx - dx * len / 2.0, cy - dy * len / 2.0 - y_shift);
    let p1 = Point::new(cx + dx * len / 2.0, cy + dy * len / 2.0 - y_shift);
    let tint = |c: Color4f| Color4f::new(c.r, c.g, c.b, c.a * opacity);
    let colors = [tint(style.sung[0]), tint(style.sung[1]), tint(style.sung[2])];
    let gradient = Gradient::new(
        Colors::new(&colors, Some(&[0.0, 0.5, 1.0]), TileMode::Clamp, None),
        Interpolation::default(),
    );
    skia_safe::gradient::shaders::linear_gradient((p0, p1), &gradient, None::<&skia_safe::Matrix>)
}

fn render_base(col: &BuiltColumn, style: &VStyle, bold: bool, font_size: f32, translation: bool) -> slint::Image {
    let px_w = col.col_w_px;
    let px_h = col.px_h.max(1);
    let Some(mut surface) = new_surface(px_w, px_h) else {
        return slint::Image::default();
    };
    {
        let canvas = surface.canvas();
        canvas.clear(Color4f::new(0.0, 0.0, 0.0, 0.0));
        canvas.scale((style.scale, style.scale));
        // 1) 阴影：整列下移 1px（横向 Slint 版同口径）
        if style.shadow {
            let paint = fill_paint(Color4f::new(0.0, 0.0, 0.0, SHADOW_ALPHA));
            draw_glyph_range(canvas, col, (0, col.glyphs.len()), font_size, bold, &paint, 1.0);
        }
        // 2) 描边：居中外扩 0.5px（原版 -webkit-text-stroke + paint-order: stroke fill）
        let stroke_w = if translation {
            style.outline_width * TRANS_STROKE_SCALE
        } else {
            style.outline_width
        };
        if stroke_w > 0.0 {
            let mut paint = fill_paint(style.outline);
            paint.set_style(PaintStyle::Stroke);
            paint.set_stroke_width(stroke_w);
            draw_glyph_range(canvas, col, (0, col.glyphs.len()), font_size, bold, &paint, 0.0);
        }
        // 3) 字面填充：原文 = 未唱色（已唱层单独叠）；译文 = 跟随渐变(82% 不透明) 或自定义纯色
        let mut paint = fill_paint(Color4f::new(1.0, 1.0, 1.0, 1.0));
        if translation {
            if style.translation_follow {
                match column_shader(col, style, 0.0, TRANS_FOLLOW_OPACITY) {
                    Some(shader) => {
                        paint.set_shader(shader);
                    }
                    None => paint = fill_paint(style.sung[0]),
                }
            } else {
                paint = fill_paint(style.translation);
            }
        } else {
            paint = fill_paint(style.unsung);
        }
        draw_glyph_range(canvas, col, (0, col.glyphs.len()), font_size, bold, &paint, 0.0);
    }
    surface_to_image(surface, px_w, px_h)
}

fn render_word_layer(col: &BuiltColumn, index: usize, style: &VStyle, bold: bool) -> slint::Image {
    let px_w = col.col_w_px;
    let (start_px, h_px) = col.word_px[index];
    let px_h = h_px.max(1);
    let Some(mut surface) = new_surface(px_w, px_h) else {
        return slint::Image::default();
    };
    {
        let canvas = surface.canvas();
        canvas.clear(Color4f::new(0.0, 0.0, 0.0, 0.0));
        canvas.scale((style.scale, style.scale));
        let y_shift = start_px as f32 / style.scale;
        let mut paint = fill_paint(style.sung[0]);
        if let Some(shader) = column_shader(col, style, y_shift, 1.0) {
            paint.set_shader(shader);
        }
        let range = col.word_ranges[index];
        draw_glyph_range(canvas, col, range, style.font_size, bold, &paint, -y_shift);
    }
    surface_to_image(surface, px_w, px_h)
}

/// 生成竖版整幅：原文列（未唱底图 + 每词已唱渐变切片）与译文列（整列一张）。
pub fn render(
    line: &str,
    translation: &str,
    word_texts: &[String],
    show_translation: bool,
    style: &VStyle,
) -> VerticalArt {
    let orig = build_column(line, word_texts, style.font_size, true, ORIG_LINE_HEIGHT, style.scale);
    let orig_base = render_base(&orig, style, true, style.font_size, false);
    let mut orig_words: Vec<WordArt> = Vec::with_capacity(orig.word_ranges.len());
    let mut word_spans: Vec<(f32, f32)> = Vec::with_capacity(orig.word_ranges.len());
    for index in 0..orig.word_ranges.len() {
        let (top_px, h_px) = orig.word_px[index];
        let top = top_px as f32 / style.scale;
        let height = h_px as f32 / style.scale;
        orig_words.push(WordArt {
            top,
            height,
            image: render_word_layer(&orig, index, style, true),
        });
        word_spans.push((top, height));
    }
    let orig_w = orig.col_w;
    let orig_h = orig.content_h;

    if show_translation && !translation.is_empty() {
        let trans = build_column(
            translation,
            &[],
            style.translation_size,
            false,
            TRANS_LINE_HEIGHT,
            style.scale,
        );
        let trans_image = render_base(&trans, style, false, style.translation_size, true);
        VerticalArt {
            orig_base,
            orig_words,
            orig_w,
            orig_h,
            trans_image: Some(trans_image),
            trans_w: trans.col_w,
            trans_h: trans.content_h,
            word_spans,
        }
    } else {
        VerticalArt {
            orig_base,
            orig_words,
            orig_w,
            orig_h,
            trans_image: None,
            trans_w: 0.0,
            trans_h: 0.0,
            word_spans,
        }
    }
}
