//! 封面取色 → 听歌页场景配色。
//!
//! 逻辑逐条移植自原版 `app/js/color.js` 的 `coverTones` / `scenePalette`：
//! 先在 OKLab 空间做加权聚类，得到封面的主色/次色，再按明暗主题生成
//! `--scene-base / --scene-soft / --scene-accent / --scene-lyric / --scene-record`
//! 五个场景色。Slint 侧只负责把这些颜色铺到页面上。

use slint::Color;

#[derive(Clone, Copy, Default)]
pub struct Rgb {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

#[derive(Clone, Copy)]
struct Hsl {
    h: f32,
    s: f32,
    l: f32,
}

#[derive(Clone, Copy)]
struct Tone {
    l: f32,
    c: f32,
    h: f32,
}

#[derive(Clone, Copy, Default)]
pub struct Tones {
    pub primary: Rgb,
    pub secondary: Rgb,
}

/// 页面最终使用的五个颜色（其余场景色只参与推导）。
#[derive(Clone, Copy)]
pub struct ScenePalette {
    pub base: Color,
    pub soft: Color,
    pub accent: Color,
    pub lyric: Color,
    pub record: Color,
}

fn clamp(value: f32, low: f32, high: f32) -> f32 {
    value.max(low).min(high)
}

fn gray(value: f32) -> Rgb {
    Rgb {
        r: value,
        g: value,
        b: value,
    }
}

fn luminance(color: Rgb) -> f32 {
    let channel = |value: f32| {
        let v = clamp(value, 0.0, 255.0) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    channel(color.r) * 0.2126 + channel(color.g) * 0.7152 + channel(color.b) * 0.0722
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let x = luminance(a);
    let y = luminance(b);
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

fn rgb_to_hsl(color: Rgb) -> Hsl {
    let r = clamp(color.r, 0.0, 255.0) / 255.0;
    let g = clamp(color.g, 0.0, 255.0) / 255.0;
    let b = clamp(color.b, 0.0, 255.0) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let l = (max + min) / 2.0;
    let mut h = 0.0;
    let mut s = 0.0;
    if delta > 0.0 {
        s = delta / (1.0 - (2.0 * l - 1.0).abs());
        h = (if max == r {
            ((g - b) / delta + 6.0) % 6.0
        } else if max == g {
            (b - r) / delta + 2.0
        } else {
            (r - g) / delta + 4.0
        }) / 6.0;
    }
    Hsl { h, s, l }
}

fn hsl_to_rgb(hsl: Hsl) -> Rgb {
    let f = |n: f32| {
        let k = (n + hsl.h * 12.0) % 12.0;
        let a = hsl.s * hsl.l.min(1.0 - hsl.l);
        255.0 * (hsl.l - a * (k - 3.0).min(9.0 - k).min(1.0).max(-1.0))
    };
    Rgb {
        r: f(0.0),
        g: f(8.0),
        b: f(4.0),
    }
}

// OKLab 逆变换：给感知空间的 L/a/b（或 LCH）拿回 sRGB。
fn oklab_to_rgb(lab: [f32; 3]) -> Rgb {
    let l_ = lab[0] + 0.396_337_78 * lab[1] + 0.215_803_76 * lab[2];
    let m_ = lab[0] - 0.105_561_346 * lab[1] - 0.063_854_17 * lab[2];
    let s_ = lab[0] - 0.089_484_18 * lab[1] - 1.291_485_5 * lab[2];
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    let linear = [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_93 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ];
    let gamma = |v: f32| {
        let v = clamp(v, 0.0, 1.0);
        255.0 * if v <= 0.003_130_8 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    Rgb {
        r: gamma(linear[0]),
        g: gamma(linear[1]),
        b: gamma(linear[2]),
    }
}

fn oklab(color: Rgb) -> [f32; 3] {
    let linear = |value: f32| {
        let v = clamp(value, 0.0, 255.0);
        if v <= 10.314_75 {
            v / 3294.6
        } else {
            ((v / 255.0 + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = linear(color.r);
    let g = linear(color.g);
    let b = linear(color.b);
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn ok_tone(color: Rgb) -> Tone {
    let [l, a, b] = oklab(color);
    Tone {
        l,
        c: (a * a + b * b).sqrt(),
        h: b.atan2(a),
    }
}

fn lch_rgb(tone: Tone) -> Rgb {
    oklab_to_rgb([
        tone.l,
        tone.c * tone.h.cos(),
        tone.c * tone.h.sin(),
    ])
}

fn lab_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

#[derive(Clone, Copy)]
struct Point {
    color: Rgb,
    w: f32,
    lab: [f32; 3],
}

#[derive(Clone, Copy, Default)]
struct Acc {
    w: f32,
    r: f32,
    g: f32,
    b: f32,
}

/// 加权主色：按 4bit 分桶 → OKLab 距离最远的桶作为初始聚类中心 →
/// 10 轮 k-means → 合并感知上相邻的色族 → 取面积最大的色族。
fn representative_color(data: &[u8]) -> Option<Rgb> {
    // 与 JS Map 一致保留色桶首次出现顺序，避免随机遍历改变聚类结果。
    let mut bins = Vec::<Acc>::new();
    let mut indices = std::collections::HashMap::<u32, usize>::new();
    for pixel in data.chunks_exact(4) {
        let weight = pixel[3] as f32 / 255.0;
        if weight < 0.1 {
            continue;
        }
        let (r, g, b) = (pixel[0], pixel[1], pixel[2]);
        let key = ((r as u32 >> 4) << 8) | ((g as u32 >> 4) << 4) | (b as u32 >> 4);
        let index = *indices.entry(key).or_insert_with(|| {
            bins.push(Acc::default());
            bins.len() - 1
        });
        let entry = &mut bins[index];
        entry.w += weight;
        entry.r += r as f32 * weight;
        entry.g += g as f32 * weight;
        entry.b += b as f32 * weight;
    }

    let points: Vec<Point> = bins
        .into_iter()
        .filter(|acc| acc.w > 0.0)
        .map(|acc| {
            let color = Rgb {
                r: acc.r / acc.w,
                g: acc.g / acc.w,
                b: acc.b / acc.w,
            };
            Point {
                color,
                w: acc.w,
                lab: oklab(color),
            }
        })
        .collect();
    if points.is_empty() {
        return None;
    }

    let mut centers: Vec<Point> = vec![*points
        .iter()
        .reduce(|a, b| if a.w >= b.w { a } else { b })
        .unwrap()];
    let target = 5.min(points.len());
    while centers.len() < target {
        let candidate = points
            .iter()
            .map(|point| {
                let nearest = centers
                    .iter()
                    .map(|center| lab_distance(point.lab, center.lab))
                    .fold(f32::INFINITY, f32::min);
                (*point, point.w * nearest)
            })
            .reduce(|a, b| if a.1 >= b.1 { a } else { b });
        match candidate {
            Some((point, score)) if score > 0.0 => centers.push(point),
            _ => break,
        }
    }

    let mut clusters: Vec<Acc> = vec![Acc::default(); centers.len()];
    for _ in 0..10 {
        for cluster in clusters.iter_mut() {
            *cluster = Acc::default();
        }
        for point in &points {
            let mut index = 0;
            for (i, center) in centers.iter().enumerate() {
                if lab_distance(point.lab, center.lab)
                    < lab_distance(point.lab, centers[index].lab)
                {
                    index = i;
                }
            }
            let cluster = &mut clusters[index];
            cluster.w += point.w;
            cluster.r += point.color.r * point.w;
            cluster.g += point.color.g * point.w;
            cluster.b += point.color.b * point.w;
        }
        for (i, cluster) in clusters.iter().enumerate() {
            if cluster.w <= 0.0 {
                continue;
            }
            let color = Rgb {
                r: cluster.r / cluster.w,
                g: cluster.g / cluster.w,
                b: cluster.b / cluster.w,
            };
            centers[i] = Point {
                color,
                w: cluster.w,
                lab: oklab(color),
            };
        }
    }

    // 合并感知上相邻的色族，避免同一块颜色被拆成多个小族。
    let mut families: Vec<Point> = Vec::new();
    for (index, cluster) in clusters.iter().enumerate() {
        if cluster.w <= 0.0 {
            continue;
        }
        let center = centers[index];
        if let Some(family) = families
            .iter_mut()
            .find(|family| lab_distance(family.lab, center.lab) < 0.008)
        {
            let total = family.w + cluster.w;
            family.color.r = (family.color.r * family.w + center.color.r * cluster.w) / total;
            family.color.g = (family.color.g * family.w + center.color.g * cluster.w) / total;
            family.color.b = (family.color.b * family.w + center.color.b * cluster.w) / total;
            family.w = total;
            family.lab = oklab(family.color);
        } else {
            families.push(Point {
                color: center.color,
                w: cluster.w,
                lab: center.lab,
            });
        }
    }

    families
        .iter()
        .reduce(|a, b| if a.w >= b.w { a } else { b })
        .map(|family| family.color)
}

/// 主色 + 可能有辨识度的次色（面积不足 12% 时不单独取色）。
pub fn cover_tones(data: &[u8]) -> Option<Tones> {
    let primary = representative_color(data)?;
    let base = oklab(primary);
    let total = data.len() / 4;
    let mut secondary_pixels: Vec<u8> = Vec::new();
    for pixel in data.chunks_exact(4) {
        if pixel[3] < 128 {
            continue;
        }
        let color = Rgb {
            r: pixel[0] as f32,
            g: pixel[1] as f32,
            b: pixel[2] as f32,
        };
        if lab_distance(oklab(color), base) > 0.025 && rgb_to_hsl(color).s > 0.18 {
            secondary_pixels.extend_from_slice(pixel);
        }
    }
    let secondary = if secondary_pixels.len() / 4 >= (total as f32 * 0.12) as usize {
        representative_color(&secondary_pixels).unwrap_or(primary)
    } else {
        primary
    };
    Some(Tones { primary, secondary })
}

/// 读取封面文件并缩到 48×48 再取色；失败时返回 `None`（页面走中性色）。
pub fn tones_from_path(path: &str) -> Option<Tones> {
    let image = image::open(path).ok()?;
    let resized = image::imageops::resize(
        &image.to_rgba8(),
        48,
        48,
        image::imageops::FilterType::Triangle,
    );
    cover_tones(resized.as_raw())
}

fn readable_color(source: Hsl, saturation: f32, lightness: f32, dark: bool) -> Rgb {
    let at = |l: f32| {
        hsl_to_rgb(Hsl {
            h: source.h,
            s: (source.s * saturation).min(0.62),
            l: clamp(l, 0.0, 1.0),
        })
    };
    let mut l = lightness;
    for _ in 0..100 {
        let value = at(l);
        let primary_ok = contrast(if dark { gray(245.0) } else { gray(33.0) }, value) >= 4.8;
        let secondary_ok = contrast(if dark { gray(208.0) } else { gray(85.0) }, value) >= 3.2;
        if primary_ok && secondary_ok {
            return value;
        }
        l += if dark { -0.01 } else { 0.01 };
        if !(0.0..=1.0).contains(&l) {
            break;
        }
    }
    at(l)
}

fn readable_lch(tone: Tone) -> Rgb {
    let mut tone = tone;
    let mut hex = lch_rgb(tone);
    for _ in 0..8 {
        if contrast(gray(33.0), hex) >= 4.8 && contrast(gray(85.0), hex) >= 3.2 {
            break;
        }
        tone.c *= 0.78;
        hex = lch_rgb(tone);
    }
    hex
}

fn to_slint(color: Rgb) -> Color {
    Color::from_rgb_u8(
        clamp(color.r, 0.0, 255.0).round() as u8,
        clamp(color.g, 0.0, 255.0).round() as u8,
        clamp(color.b, 0.0, 255.0).round() as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_palette_is_repeatable_and_ignores_transparent_pixels() {
        let mut pixels = Vec::new();
        for i in 0..2304 {
            let color = match i % 5 {
                0 | 1 => [40, 150, 170, 255],
                2 => [230, 80, 130, 255],
                3 => [220, 180, 80, 255],
                _ => [25, 28, 30, 255],
            };
            pixels.extend_from_slice(&color);
        }
        let expected = cover_tones(&pixels).unwrap();
        let expected_scene = scene_palette(Some(&expected), true);
        for _ in 0..30 {
            let actual = cover_tones(&pixels).unwrap();
            assert_eq!(to_slint(actual.primary), to_slint(expected.primary));
            assert_eq!(to_slint(actual.secondary), to_slint(expected.secondary));
            assert_eq!(scene_palette(Some(&actual), true).base, expected_scene.base);
        }
        assert_eq!(to_slint(expected.primary), Color::from_rgb_u8(40, 150, 170));
        pixels.extend_from_slice(&[255, 0, 0, 0]);
        assert_eq!(to_slint(cover_tones(&pixels).unwrap().primary), to_slint(expected.primary));
        assert!(cover_tones(&[255, 0, 0, 0]).is_none());
    }
}

/// 生成页面场景色。`None` 对应原版没有封面时的中性灰。
pub fn scene_palette(tones: Option<&Tones>, dark: bool) -> ScenePalette {
    let tone = tones
        .map(|tones| rgb_to_hsl(tones.primary))
        .unwrap_or(Hsl {
            h: 0.0,
            s: 0.0,
            l: 0.0,
        });
    let wash = tones
        .map(|tones| rgb_to_hsl(tones.secondary))
        .unwrap_or(Hsl {
            h: 0.0,
            s: 0.0,
            l: 0.0,
        });

    if dark {
        let record = hsl_to_rgb(Hsl {
            h: if tone.s > 0.08 { tone.h } else { wash.h },
            s: (tone.s.max(wash.s) * 1.18).min(0.7),
            l: 0.64,
        });
        ScenePalette {
            base: to_slint(readable_color(tone, 0.78, 0.23, true)),
            soft: to_slint(readable_color(wash, 0.7, 0.30, true)),
            accent: to_slint(gray(224.0)),
            lyric: to_slint(gray(245.0)),
            record: to_slint(record),
        }
    } else {
        let ink = ok_tone(tones.map(|t| t.primary).unwrap_or(gray(128.0)));
        let ink_wash = ok_tone(
            tones
                .map(|t| t.secondary)
                .or_else(|| tones.map(|t| t.primary))
                .unwrap_or(gray(128.0)),
        );
        let record = hsl_to_rgb(Hsl {
            h: if tone.s > 0.08 { tone.h } else { wash.h },
            s: (tone.s.max(wash.s) * 1.18).min(0.7),
            l: 0.5,
        });
        ScenePalette {
            base: to_slint(readable_lch(Tone {
                l: 0.945,
                c: (ink.c * 0.55).min(0.028),
                h: ink.h,
            })),
            soft: to_slint(lch_rgb(Tone {
                l: 0.86,
                c: (ink_wash.c * 0.9).min(0.075),
                h: ink_wash.h,
            })),
            accent: to_slint(gray(56.0)),
            lyric: to_slint(gray(33.0)),
            record: to_slint(record),
        }
    }
}
