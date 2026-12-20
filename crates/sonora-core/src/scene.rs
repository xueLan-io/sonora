//! Wallpaper Engine scene 壁纸运行时资源准备：解包 PKG、解析 TEXV0005、
//! 把场景图与纹理导出为 WebView 可消费的中间资源。
//!
//! 只解析格式、不修改壁纸包，也不分发任何素材。格式参考 MIT 许可项目
//! repkg-rs / dsh-use-wallpaper 的公开格式说明，未复制其源码。
//! 本机实测：PKG 魔数为 `PKGV0018`（也兼容 0001），TEX 全为 TEXV0005。

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::error::{AppError, AppResult};

const MAX_PKG_BYTES: u64 = 800 * 1024 * 1024;
const MAX_TEX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PNG_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 10000;
const MAX_MIPS: usize = 256;
/// 裸 RGBA 贴图长边上限（与前端 scene-renderer 的 MAX_TEXTURE_SIDE 对齐）。
/// 3072 对 1080p / 1440p 画布足够；4096 会让一张 8K 壁纸的单层占到 64 MB。
const MAX_TEXTURE_SIDE: u32 = 3072;

/// TEX 解出的基础纹理（mip0），像素统一为 RGBA8888，交给 WebGL2 上传。
#[derive(Debug, Clone, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneTexture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub data: Vec<u8>,
}

/// 纹理在清单中的元数据（不含像素数据），供前端按尺寸上传纹理。
#[derive(Debug, Clone, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneTextureRef {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format: String,
}

impl From<&SceneTexture> for SceneTextureRef {
    fn from(t: &SceneTexture) -> Self {
        Self { name: t.name.clone(), width: t.width, height: t.height, format: t.format.clone() }
    }
}

/// 色键（chroma key）参数：把纯色背景的视频贴图抠成透明（缪缪红幕之类的图层）。
#[derive(Debug, Clone, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneColorKey {
    pub color: [f32; 3],
    pub tolerance: f32,
    pub fuzziness: f32,
    pub alpha: f32,
    pub invert: bool,
}

/// 场景中的一个图像对象：父级变换已合成，origin 是场景像素坐标里的图层中心，
/// size 是最终像素尺寸（对象 size × 自身与父级 scale），负值代表镜像。
#[derive(Debug, Clone, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneLayer {
    pub id: u32,
    pub name: String,
    pub parent: Option<u32>,
    pub image: String,
    /// 图层中心（场景像素，左上为原点）。
    pub origin: [f32; 2],
    /// 图层最终尺寸（场景像素）。
    pub size: [f32; 2],
    /// 绕 Z 轴旋转角度（度）。
    pub angle: f32,
    pub alpha: f32,
    pub brightness: f32,
    /// 图层颜色乘数（0..1），同时叠加 brightness。
    pub color: [f32; 3],
    pub parallax_depth: [f32; 2],
    pub texture: String,
    pub blend: String,
    pub effects: Vec<String>,
    pub color_key: Option<SceneColorKey>,
}

/// 材质解析结果：贴图 + 混合方式（取第一个真正带贴图的 pass）。
#[derive(Debug, Clone)]
struct MaterialRef {
    texture: String,
    blend: String,
}

/// 因能力不足没有画出来的对象统计：用于告诉用户「这个壁纸为什么不会动 / 为什么不成人形」。
#[derive(Debug, Clone, Default, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneSkipped {
    #[serde(default)]
    pub puppet: u32,
    #[serde(default)]
    pub particle: u32,
    #[serde(default)]
    pub text: u32,
    #[serde(default)]
    pub other: u32,
}

impl SceneSkipped {
    fn total(&self) -> u32 {
        self.puppet + self.particle + self.text + self.other
    }
    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.puppet > 0 { parts.push(format!("{} 个骨骼部件", self.puppet)); }
        if self.particle > 0 { parts.push(format!("{} 个粒子层", self.particle)); }
        if self.text > 0 { parts.push(format!("{} 个文本层", self.text)); }
        if self.other > 0 { parts.push(format!("{} 个其它层", self.other)); }
        parts.join("、")
    }
}

#[derive(Debug, Clone, serde::Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneManifest {
    /// 清单格式版本：资源字段变化时递增，前端据此触发重新解包。
    pub version: u32,
    pub id: String,
    pub title: String,
    /// manifest.json 的绝对路径，前端据此读取纹理并写入设置。
    pub manifest_path: String,
    pub width: u32,
    pub height: u32,
    pub clear_color: [f32; 3],
    pub ambient_color: [f32; 3],
    pub bloom: bool,
    pub layers: Vec<SceneLayer>,
    #[serde(default)]
    pub particles: Option<Vec<ParticleSystem>>,
    pub textures: Vec<SceneTextureRef>,
    /// 未还原的对象统计（骨骼 / 粒子 / 文本 / 其它）。
    #[serde(default)]
    pub skipped: SceneSkipped,
    pub partial: bool,
    pub note: String,
}

fn u32le(buf: &[u8], at: usize) -> Option<u32> {
    let s = buf.get(at..at + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn i32le(buf: &[u8], at: usize) -> Option<i32> {
    u32le(buf, at).map(|v| v as i32)
}

fn ascii(buf: &[u8], at: usize, len: usize) -> Option<&str> {
    let s = buf.get(at..at + len)?;
    std::str::from_utf8(s).ok()
}

/// 解析三元组字符串 `x y z`（WE 的 origin/scale/angles 都是这种格式）。
fn triple(raw: &str) -> [f32; 3] {
    let mut it = raw.split_whitespace().filter_map(|s| s.parse::<f32>().ok());
    [it.next().unwrap_or(0.0), it.next().unwrap_or(0.0), it.next().unwrap_or(0.0)]
}

fn prop_triple(value: Option<&Value>, default: [f32; 3]) -> [f32; 3] {
    match value {
        Some(Value::String(s)) => triple(s),
        Some(Value::Array(a)) => {
            let mut out = default;
            for (i, v) in a.iter().take(3).enumerate() {
                out[i] = v.as_f64().unwrap_or(default[i] as f64) as f32;
            }
            out
        }
        Some(Value::Object(_)) => prop_triple(value.and_then(|v| v.get("value")), default),
        _ => default,
    }
}

fn prop_num(value: Option<&Value>, default: f32) -> f32 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(default as f64) as f32,
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        Some(Value::Object(_)) => prop_num(value.and_then(|v| v.get("value")), default),
        _ => default,
    }
}

/// `visible` 可能是 bool、0/1，也可能是 `{user|script, value}`；拿不到就按可见处理。
fn prop_bool(value: Option<&Value>, default: bool) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !matches!(s.trim(), "false" | "0" | ""),
        Some(Value::Object(_)) => prop_bool(value.and_then(|v| v.get("value")), default),
        _ => default,
    }
}

/// LZ4 block 解压：输出大小已知，逐 sequence 拷贝到 out。
fn lz4_decompress_block(src: &[u8], out_len: usize) -> AppResult<Vec<u8>> {
    let mut out = vec![0u8; out_len];
    let (mut ip, mut op) = (0usize, 0usize);
    while ip < src.len() {
        let token = src[ip];
        ip += 1;
        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                let b = *src.get(ip).ok_or_else(|| AppError::Decode("LZ4 字面长度截断".into()))?;
                ip += 1;
                lit_len += b as usize;
                if b != 255 { break; }
            }
        }
        if lit_len > src.len().saturating_sub(ip) || op + lit_len > out_len {
            return Err(AppError::Decode("LZ4 字面数据越界".into()));
        }
        out[op..op + lit_len].copy_from_slice(&src[ip..ip + lit_len]);
        ip += lit_len;
        op += lit_len;
        if ip == src.len() { break; }
        if ip + 2 > src.len() {
            return Err(AppError::Decode("LZ4 偏移字段截断".into()));
        }
        let offset = u16::from_le_bytes([src[ip], src[ip + 1]]) as usize;
        ip += 2;
        if offset == 0 || offset > op {
            return Err(AppError::Decode("LZ4 非法回退偏移".into()));
        }
        let mut match_len = (token & 0x0f) as usize + 4;
        if (token & 0x0f) == 15 {
            loop {
                let b = *src.get(ip).ok_or_else(|| AppError::Decode("LZ4 匹配长度截断".into()))?;
                ip += 1;
                match_len += b as usize;
                if b != 255 { break; }
            }
        }
        if op + match_len > out_len {
            return Err(AppError::Decode("LZ4 匹配越界".into()));
        }
        for _ in 0..match_len {
            out[op] = out[op - offset];
            op += 1;
        }
    }
    if op != out_len {
        return Err(AppError::Decode(format!("LZ4 解压长度不符：{op} != {out_len}")));
    }
    Ok(out)
}

/// DXT1/3/5 块解压为 RGBA8888。
fn decode_dxt(block: &[u8], width: u32, height: u32, dxt1: bool) -> AppResult<Vec<u8>> {
    // 尺寸来自 mip 记录，异常值必须挡在乘法之前。
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err(AppError::Decode(format!("DXT 尺寸异常 {width}x{height}")));
    }
    let block_size = if dxt1 { 8 } else { 16 };
    let blocks_x = (w + 3) / 4;
    let blocks_y = (h + 3) / 4;
    let needed = blocks_x * blocks_y * block_size;
    if block.len() < needed {
        return Err(AppError::Decode("DXT 数据不足".into()));
    }
    fn expand_565(v: u16) -> (u8, u8, u8) {
        // 必须用 u16 计算：u8 下 `r * 255` 会溢出（debug panic / release 回绕成错色）。
        let r = ((v >> 11) & 0x1f) as u16;
        let g = ((v >> 5) & 0x3f) as u16;
        let b = (v & 0x1f) as u16;
        (((r * 255 + 15) / 31) as u8, ((g * 255 + 31) / 63) as u8, ((b * 255 + 15) / 31) as u8)
    }
    fn blend(a: u8, b: u8, wa: u16, wb: u16, div: u16) -> u8 {
        ((a as u16 * wa + b as u16 * wb) / div) as u8
    }
    let mut out = vec![0u8; w * h * 4];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let boff = (by * blocks_x + bx) * block_size;
            let blk = &block[boff..boff + block_size];
            // 关键：DXT5 的块布局是「8 字节 alpha 在前、8 字节颜色在后」，
            // 按 DXT1 的顺序读会把 alpha 当颜色解出一片噪点。
            let color_at = if dxt1 { 0 } else { 8 };
            let c0 = u16::from_le_bytes([blk[color_at], blk[color_at + 1]]);
            let c1 = u16::from_le_bytes([blk[color_at + 2], blk[color_at + 3]]);
            let (r0, g0, b0) = expand_565(c0);
            let (r1, g1, b1) = expand_565(c1);
            let idx = u32::from_le_bytes([
                blk[color_at + 4],
                blk[color_at + 5],
                blk[color_at + 6],
                blk[color_at + 7],
            ]);
            let four_color = c0 > c1;
            let c2 = if four_color {
                (blend(r0, r1, 2, 1, 3), blend(g0, g1, 2, 1, 3), blend(b0, b1, 2, 1, 3))
            } else {
                (blend(r0, r1, 1, 1, 2), blend(g0, g1, 1, 1, 2), blend(b0, b1, 1, 1, 2))
            };
            let c3 = if four_color {
                (blend(r1, r0, 2, 1, 3), blend(g1, g0, 2, 1, 3), blend(b1, b0, 2, 1, 3))
            } else {
                (0, 0, 0)
            };
            // DXT5 的 3 bit alpha 索引 + 插值表。
            let mut alpha_table = [255u8; 8];
            let alpha_bits;
            if dxt1 {
                alpha_bits = 0u64;
            } else {
                let (a0, a1) = (blk[0], blk[1]);
                alpha_bits = u64::from_le_bytes([blk[2], blk[3], blk[4], blk[5], blk[6], blk[7], 0, 0]);
                alpha_table[0] = a0;
                alpha_table[1] = a1;
                if a0 > a1 {
                    for i in 1..7u32 {
                        alpha_table[i as usize + 1] = (((7 - i) * a0 as u32 + i * a1 as u32) / 7) as u8;
                    }
                } else {
                    for i in 1..5u32 {
                        alpha_table[i as usize + 1] = (((5 - i) * a0 as u32 + i * a1 as u32) / 5) as u8;
                    }
                    alpha_table[6] = 0;
                    alpha_table[7] = 255;
                }
            }
            for py in 0..4usize {
                for px in 0..4usize {
                    let x = bx * 4 + px;
                    let y = by * 4 + py;
                    if x >= w || y >= h {
                        continue;
                    }
                    let pixel = py * 4 + px;
                    let code = ((idx >> (2 * pixel)) & 3) as usize;
                    let (r, g, b) = match code {
                        0 => (r0, g0, b0),
                        1 => (r1, g1, b1),
                        2 => c2,
                        _ => c3,
                    };
                    let a = if dxt1 {
                        if !four_color && code == 3 { 0 } else { 255 }
                    } else {
                        alpha_table[((alpha_bits >> (3 * pixel)) & 7) as usize]
                    };
                    let off = (y * w + x) * 4;
                    out[off] = r;
                    out[off + 1] = g;
                    out[off + 2] = b;
                    out[off + 3] = a;
                }
            }
        }
    }
    Ok(out)
}

/// 盒式下采样：8K 贴图（7680×4320 = 132 MB）在 WebView 里上传代价太大，
/// 解码后先缩到 4096 长边，磁盘、显存和加载时间一起省。
fn downscale_rgba(src: &[u8], width: u32, height: u32, max_side: u32) -> (Vec<u8>, u32, u32) {
    let longest = width.max(height);
    if longest <= max_side || width == 0 || height == 0 {
        return (src.to_vec(), width, height);
    }
    let ratio = max_side as f64 / longest as f64;
    let nw = ((width as f64 * ratio).round() as u32).max(1);
    let nh = ((height as f64 * ratio).round() as u32).max(1);
    let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];
    for y in 0..nh {
        let sy0 = (y as u64 * height as u64 / nh as u64) as u32;
        let sy1 = (((y as u64 + 1) * height as u64 / nh as u64) as u32).max(sy0 + 1).min(height);
        for x in 0..nw {
            let sx0 = (x as u64 * width as u64 / nw as u64) as u32;
            let sx1 = (((x as u64 + 1) * width as u64 / nw as u64) as u32).max(sx0 + 1).min(width);
            let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in sy0..sy1 {
                let row = (sy as usize) * (width as usize) * 4;
                for sx in sx0..sx1 {
                    let i = row + (sx as usize) * 4;
                    if i + 3 >= src.len() {
                        continue;
                    }
                    r += src[i] as u32;
                    g += src[i + 1] as u32;
                    b += src[i + 2] as u32;
                    a += src[i + 3] as u32;
                    n += 1;
                }
            }
            let o = ((y as usize) * (nw as usize) + x as usize) * 4;
            if n == 0 {
                continue;
            }
            out[o] = (r / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (b / n) as u8;
            out[o + 3] = (a / n) as u8;
        }
    }
    (out, nw, nh)
}

/// 解析 TEXV0005，返回 mip0 解码后的 RGBA8888 纹理。
fn parse_tex(name: &str, buf: &[u8]) -> AppResult<SceneTexture> {
    if buf.len() < 63 || ascii(buf, 0, 9) != Some("TEXV0005\0") || ascii(buf, 9, 9) != Some("TEXI0001\0") {
        return Err(AppError::Decode(format!("{name} 不是 TEXV0005")));
    }
    let format = i32le(buf, 18).ok_or_else(|| AppError::Decode("TEX format 截断".into()))?;
    let flags = i32le(buf, 22).unwrap_or(0);
    let container_at = (34..=64)
        .find(|&at| matches!(ascii(buf, at, 8), Some("TEXB0001" | "TEXB0002" | "TEXB0003" | "TEXB0004")))
        .ok_or_else(|| AppError::Decode(format!("{name} 找不到 TEXB 容器")))?;
    let container = ascii(buf, container_at, 8).unwrap_or("");
    let v3 = container == "TEXB0003" || container == "TEXB0004";
    let width = u32le(buf, container_at - 12).unwrap_or(0);
    let height = u32le(buf, container_at - 8).unwrap_or(0);
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return Err(AppError::Decode(format!("{name} 纹理尺寸异常 {width}x{height}")));
    }

    let mut pos = container_at + 9;
    let image_count = i32le(buf, pos).ok_or_else(|| AppError::Decode("imageCount 截断".into()))?;
    pos += 4;
    if image_count <= 0 || image_count > 64 {
        return Err(AppError::Decode("imageCount 异常".into()));
    }
    let mut image_format = -1i32;
    let v4_ext = if v3 {
        image_format = i32le(buf, pos).unwrap_or(-1);
        pos += 4;
        if container == "TEXB0004" {
            let ext = i32le(buf, pos).unwrap_or(0) == 1;
            pos += 4;
            ext
        } else { false }
    } else { false };

    let mip_count = i32le(buf, pos).ok_or_else(|| AppError::Decode("mipCount 截断".into()))?;
    pos += 4;
    if mip_count <= 0 || mip_count > MAX_MIPS as i32 {
        return Err(AppError::Decode("mipCount 异常".into()));
    }
    if v4_ext {
        if pos + 8 > buf.len() { return Err(AppError::Decode("V4 扩展截断".into())); }
        pos += 8;
        while pos < buf.len() && buf[pos] != 0 { pos += 1; }
        pos += 5;
    }
    let extra = if (flags & 0x40) != 0
        && i32le(buf, pos + 8) != Some(0)
        && i32le(buf, pos + 12) == Some(0)
        && pos + 24 <= buf.len()
    { 4 } else { 0 };
    pos += extra;
    let field_len = if v3 { 20 } else { 12 };
    if pos + field_len > buf.len() { return Err(AppError::Decode("mip 记录截断".into())); }
    let mw = u32le(buf, pos).unwrap_or(0);
    let mh = u32le(buf, pos + 4).unwrap_or(0);
    let is_lz4 = if v3 { i32le(buf, pos + 8).unwrap_or(0) } else { 0 };
    let decompressed = if v3 { i32le(buf, pos + 12).unwrap_or(0) } else { 0 };
    let bytes_len = i32le(buf, pos + 16).unwrap_or(0);
    pos += field_len;
    if mw == 0 || mh == 0 || mw > 16384 || mh > 16384 || bytes_len <= 0 || pos as usize + bytes_len as usize > buf.len() {
        return Err(AppError::Decode(format!("mip 数据异常：{mw}x{mh} {bytes_len} 字节")));
    }
    let payload = &buf[pos..pos + bytes_len as usize];
    let raw = if is_lz4 != 0 {
        if decompressed <= 0 || decompressed as usize > MAX_TEX_BYTES as usize {
            return Err(AppError::Decode("TEX 解压声明异常".into()));
        }
        lz4_decompress_block(payload, decompressed as usize)?
    } else {
        payload.to_vec()
    };

    // 有些 scene 贴图其实是 MP4 视频（例如昼夜循环背景）：载荷是标准 MP4 容器，
    // 按 RGBA 解码会得到一张错色且长度不对的图，必须原样交给前端用 <video> 播。
    if raw.len() > 12 && &raw[4..8] == b"ftyp" {
        return Ok(SceneTexture {
            name: name.to_string(),
            width: mw,
            height: mh,
            format: "mp4".into(),
            data: raw,
        });
    }

    // 内嵌编码图片（FreeImage 枚举）：PNG=13 / JPEG=2 / WEBP=... 直接透传字节，
    // 前端用 createImageBitmap 解码，避免 Rust 侧引入图像库。
    let encoded = image_format == 13 || image_format == 2;
    let (out_w, out_h, pixels) = if encoded {
        (mw, mh, raw)
    } else {
        let expected = match format {
            0 => (mw as usize) * (mh as usize) * 4,
            1 => (mw as usize) * (mh as usize),
            2 => (mw as usize) * (mh as usize) * 2,
            3 | 4 => (mw as usize / 4 + 1) * (mh as usize / 4 + 1) * 16,
            7 => (mw as usize / 4 + 1) * (mh as usize / 4 + 1) * 8,
            _ => 0,
        };
        if expected == 0 {
            return Err(AppError::Decode(format!("{name} 未知 TEX format={format}")));
        }
        let src = if raw.len() >= expected { &raw[..expected] } else { &raw[..] };
        let px = match format {
            0 => src.to_vec(),
            1 => {
                let mut out = vec![255u8; (mw as usize) * (mh as usize) * 4];
                for (i, &v) in src.iter().enumerate().take((mw as usize) * (mh as usize)) {
                    out[i * 4..i * 4 + 3].fill(v);
                }
                out
            }
            2 => {
                let mut out = vec![255u8; (mw as usize) * (mh as usize) * 4];
                for i in 0..(mw as usize) * (mh as usize) {
                    out[i * 4] = src.get(i * 2).copied().unwrap_or(0);
                    out[i * 4 + 1] = src.get(i * 2 + 1).copied().unwrap_or(0);
                    out[i * 4 + 2] = 0;
                }
                out
            }
            4 => decode_dxt(src, mw, mh, false)?, // DXT5
            7 => decode_dxt(src, mw, mh, true)?,  // DXT1
            _ => unreachable!(),
        };
        (mw, mh, px)
    };
    // 非编码（裸像素）纹理按长边上限收一次；PNG/JPEG 由浏览器解码，不在这里动。
    let (pixels, out_w, out_h) = if encoded {
        (pixels, out_w, out_h)
    } else {
        downscale_rgba(&pixels, out_w, out_h, MAX_TEXTURE_SIDE)
    };
    let label = match format {
        0 => "rgba8888", 1 => "r8", 2 => "rg88", 4 => "dxt5", 7 => "dxt1",
        6 => return Err(AppError::Decode(format!("{name} DXT3 暂不支持"))),
        other => return Err(AppError::Decode(format!("{name} 未知 format {other}"))),
    };
    let fmt = if encoded {
        match image_format { 13 => "png", 2 => "jpeg", other => return Err(AppError::Decode(format!("{name} 未知编码 {other}"))) }
    } else { label };
    Ok(SceneTexture { name: name.to_string(), width: out_w, height: out_h, format: fmt.to_string(), data: pixels })
}

#[derive(Debug)]
struct PkgEntry {
    name: String,
    offset: usize,
    size: usize,
}

fn parse_pkg(buf: &[u8]) -> AppResult<(Vec<PkgEntry>, usize)> {
    if buf.len() < 16 || ascii(buf, 4, 4) != Some("PKGV") {
        return Err(AppError::Decode("不是 PKGV 容器".into()));
    }
    let mut pos = 16usize;
    let mut entries = Vec::new();
    while pos + 4 <= buf.len() {
        let name_len = u32le(buf, pos).unwrap_or(0) as usize;
        if name_len == 0 || name_len > 1024 { break; }
        let name_start = pos + 4;
        let entry_end = name_start + name_len + 8;
        if entry_end > buf.len() { break; }
        let name = ascii(buf, name_start, name_len).unwrap_or("").trim_end_matches('\0').to_string();
        let off = u32le(buf, name_start + name_len).unwrap_or(0) as usize;
        let size = u32le(buf, name_start + name_len + 4).unwrap_or(0) as usize;
        entries.push(PkgEntry { name, offset: off, size });
        pos = entry_end;
        if entries.len() > MAX_ENTRIES { break; }
    }
    let data_start = pos;
    for e in &entries {
        if data_start + e.offset + e.size > buf.len() {
            return Err(AppError::Decode(format!("PKG 条目 {} 越界", e.name)));
        }
    }
    Ok((entries, data_start))
}

fn read_entry<'a>(buf: &'a [u8], entries: &[PkgEntry], data_start: usize, name: &str) -> Option<&'a [u8]> {
    let e = entries.iter().find(|e| e.name == name)?;
    let start = data_start + e.offset;
    buf.get(start..start + e.size)
}

/// PKG 只读视图：条目索引 + 数据区起点。
struct Pkg<'a> {
    buf: &'a [u8],
    entries: Vec<PkgEntry>,
    data_start: usize,
}

impl<'a> Pkg<'a> {
    fn read(&self, name: &str) -> Option<&'a [u8]> {
        read_entry(self.buf, &self.entries, self.data_start, name)
    }

    fn has(&self, name: &str) -> bool {
        self.entries.iter().any(|e| e.name == name)
    }
}

/// 材质里写的是相对 `materials/` 的贴图名（可能不带扩展名），逐个候选落到 PKG 条目上。
fn tex_path_candidates(name: &str) -> Vec<String> {
    let name = name.trim();
    if name.ends_with(".tex") {
        return vec![name.to_string()];
    }
    let mut out = Vec::new();
    if name.contains('/') {
        out.push(format!("materials/{name}.tex"));
        out.push(format!("{name}.tex"));
    } else {
        out.push(format!("materials/{name}.tex"));
        out.push(format!("{name}.tex"));
    }
    out
}

/// 模型 -> 材质 -> 第一个真正带贴图的 pass。WE 里模型名、材质名与贴图名常常互不相同
/// （例如 `models/泡水灵梦.json` 的贴图是 `materials/人物 无星空.tex`），只按同名匹配会丢掉大量图层。
fn resolve_material(pkg: &Pkg, image: &str) -> Option<MaterialRef> {
    if let Some(bytes) = pkg.read(image) {
        if let Ok(model) = serde_json::from_slice::<Value>(bytes) {
            if let Some(material) = model.get("material").and_then(|v| v.as_str()) {
                if let Some(mat_bytes) = pkg.read(material) {
                    if let Ok(mat) = serde_json::from_slice::<Value>(mat_bytes) {
                        if let Some(passes) = mat.get("passes").and_then(|v| v.as_array()) {
                            for pass in passes {
                                let mut texture = None;
                                for t in pass
                                    .get("textures")
                                    .and_then(|v| v.as_array())
                                    .into_iter()
                                    .flatten()
                                {
                                    if let Some(name) = t.as_str() {
                                        if let Some(path) =
                                            tex_path_candidates(name).into_iter().find(|p| pkg.has(p))
                                        {
                                            texture = Some(path);
                                            break;
                                        }
                                    }
                                }
                                if let Some(texture) = texture {
                                    let blend = pass
                                        .get("blending")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("translucent")
                                        .to_string();
                                    return Some(MaterialRef { texture, blend });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // 退回旧规则：模型与贴图同名。
    let stem = image.rsplit('/').next()?.trim_end_matches(".json");
    let cand = format!("materials/{stem}.tex");
    pkg.has(&cand).then(|| MaterialRef { texture: cand, blend: "translucent".into() })
}

/// scene.json 里的一个对象（容器的变换要传给子级，因此无贴图的对象也要保留）。
#[derive(Debug, Clone)]
struct SceneObject {
    id: u32,
    parent: Option<u32>,
    name: String,
    image: String,
    origin: [f32; 3],
    scale: [f32; 3],
    angle: f32,
    size: Option<[f32; 2]>,
    alpha: f32,
    brightness: f32,
    color: [f32; 3],
    parallax: [f32; 2],
    visible: bool,
    align: String,
    material: Option<MaterialRef>,
    effects: Vec<String>,
    color_key: Option<SceneColorKey>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ParticleSystem {
    pub origin: [f32; 3],
    pub scale: [f32; 3],
    pub angle: f32,
    pub alpha: f32,
    pub overrides: Value,
    pub config: Value,
    pub name: String,
}

// Read older imports without replacing textures in a live profile.
pub struct MotionAssets {
    pub particles: Vec<ParticleSystem>,
    pub rigs: Vec<(u32, Vec<u8>, u32, f32)>,
}
pub fn motion_assets(folder: &Path) -> Option<MotionAssets> {
    let path = folder.join("scene.pkg");
    if path.metadata().ok()?.len() > MAX_PKG_BYTES { return None; }
    let bytes = std::fs::read(path).ok()?;
    let (entries, data_start) = parse_pkg(&bytes).ok()?;
    let pkg = Pkg { buf: &bytes, entries, data_start };
    let scene = serde_json::from_slice(pkg.read("scene.json")?).ok()?;
    let mut rigs = Vec::new();
    let scene: Value = scene;
    for o in scene["objects"].as_array().into_iter().flatten() {
        let Some(anim) = o["animationlayers"].as_array().and_then(|a| a.iter().find(|x| prop_bool(x.get("visible"), true))) else { continue };
        let Some(model) = o["image"].as_str().and_then(|p|pkg.read(p)).and_then(|b|serde_json::from_slice::<Value>(b).ok()) else {continue};
        let Some(raw) = model["puppet"].as_str().and_then(|p|pkg.read(p)).filter(|b|b.len()<=4_000_000) else {continue};
        rigs.push((o["id"].as_u64()? as u32,raw.to_vec(),anim["animation"].as_u64()? as u32,prop_num(anim.get("rate"),1.0)));
        if rigs.len()>=16 {break;}
    }
    Some(MotionAssets {particles:particle_systems(&scene, &pkg), rigs})
}

fn particle_systems(scene: &Value, pkg: &Pkg) -> Vec<ParticleSystem> {
    let objects = parse_objects(scene, pkg);
    let mut result = Vec::new();
    for obj in scene["objects"].as_array().into_iter().flatten() {
        let Some(path) = obj["particle"].as_str() else { continue };
        let Some(i) = objects.iter().position(|o| Some(u64::from(o.id)) == obj["id"].as_u64()) else { continue };
        let (origin, scale, angle, alpha, visible) = compose(&objects, i);
        if !visible || alpha <= 0.0 { continue; }
        let mut queue = vec![path.to_owned()];
        let mut seen = std::collections::HashSet::new();
        while let Some(name) = queue.pop() {
            if result.len() >= 64 { return result; }
            if seen.len() >= 16 || !seen.insert(name.clone()) { continue; }
            let Some(config) = pkg.read(&name).filter(|b| b.len() <= 65536)
                .and_then(|b| serde_json::from_slice::<Value>(b).ok()) else { continue };
            queue.extend(config["children"].as_array().into_iter().flatten().take(16)
                .filter_map(|v| v["name"].as_str().map(str::to_owned)));
            result.push(ParticleSystem { origin, scale, angle, alpha, name, config, overrides: obj["instanceoverride"].clone() });
        }
    }
    result
}

fn parse_objects(scene: &Value, pkg: &Pkg) -> Vec<SceneObject> {
    let Some(objects) = scene.get("objects").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(objects.len());
    for obj in objects {
        let Some(id) = obj.get("id").and_then(|v| v.as_u64()) else { continue };
        let image = obj.get("image").and_then(|v| v.as_str()).unwrap_or("");
        let angles = prop_triple(obj.get("angles"), [0.0; 3]);
        let size = obj.get("size").and_then(|v| match v {
            Value::String(s) => {
                let t = triple(s);
                Some([t[0], t[1]])
            }
            Value::Object(_) => {
                let t = prop_triple(Some(v), [0.0; 3]);
                (t[0] != 0.0 || t[1] != 0.0).then_some([t[0], t[1]])
            }
            _ => None,
        });
        let effects = obj
            .get("effects")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|e| e.get("file").and_then(|f| f.as_str()))
                    .filter(|f| !f.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let color_key = obj
            .get("effects")
            .and_then(|v| v.as_array())
            .and_then(|list| {
                list.iter().find(|e| {
                    e.get("file")
                        .and_then(|f| f.as_str())
                        .map(|f| f.to_ascii_lowercase().contains("colorkey"))
                        .unwrap_or(false)
                })
            })
            .and_then(|e| e.get("passes"))
            .and_then(|v| v.as_array())
            .and_then(|p| p.first())
            .and_then(|p| p.get("constantshadervalues"))
            .map(|c| SceneColorKey {
                color: prop_triple(c.get("color"), [1.0, 1.0, 1.0]),
                tolerance: prop_num(c.get("tolerance"), 0.1),
                fuzziness: prop_num(c.get("fuzziness"), 0.0),
                alpha: prop_num(c.get("alpha"), 0.0),
                invert: prop_bool(c.get("invert"), false),
            });
        let material = if image.is_empty() { None } else { resolve_material(pkg, image) };
        out.push(SceneObject {
            id: id as u32,
            parent: obj.get("parent").and_then(|v| v.as_u64()).map(|v| v as u32),
            name: obj.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            image: image.to_string(),
            origin: prop_triple(obj.get("origin"), [0.0; 3]),
            scale: prop_triple(obj.get("scale"), [1.0; 3]),
            angle: angles[2],
            size,
            alpha: prop_num(obj.get("alpha"), 1.0),
            brightness: prop_num(obj.get("brightness"), 1.0),
            color: prop_triple(obj.get("color"), [1.0; 3]),
            parallax: {
                let p = prop_triple(obj.get("parallaxDepth"), [1.0, 1.0, 0.0]);
                [p[0], p[1]]
            },
            visible: prop_bool(obj.get("visible"), true),
            align: obj.get("alignment").and_then(|v| v.as_str()).unwrap_or("center").to_string(),
            material,
            effects,
            color_key,
        });
    }
    out
}

/// 向上合成父级变换：子级 origin 相对父级中心，scale / alpha 相乘，角度相加；
/// 父级不可见时整支都不可见。父级缺失或成环时按当前层结束。
fn compose(objects: &[SceneObject], idx: usize) -> ([f32; 3], [f32; 3], f32, f32, bool) {
    let me = &objects[idx];
    let (mut origin, mut scale, mut angle, mut alpha, mut visible) =
        (me.origin, me.scale, me.angle, me.alpha, me.visible);
    let mut parent = me.parent;
    for _ in 0..32 {
        let Some(pid) = parent else { break };
        let Some(p) = objects.iter().find(|o| o.id == pid) else { break };
        origin = [
            p.origin[0] + p.scale[0] * origin[0],
            p.origin[1] + p.scale[1] * origin[1],
            origin[2],
        ];
        scale = [p.scale[0] * scale[0], p.scale[1] * scale[1], scale[2]];
        angle += p.angle;
        alpha *= p.alpha;
        visible &= p.visible;
        parent = p.parent;
    }
    (origin, scale, angle, alpha, visible)
}

/// 对齐方式决定 origin 是中心还是边角，统一换算成中心点。
fn aligned_center(origin: [f32; 3], size: [f32; 2], align: &str) -> [f32; 2] {
    let (mut x, mut y) = (origin[0], origin[1]);
    match align {
        "left" | "top_left" | "bottom_left" => x += size[0].abs() / 2.0,
        "right" | "top_right" | "bottom_right" => x -= size[0].abs() / 2.0,
        _ => {}
    }
    match align {
        "top" | "top_left" | "top_right" => y += size[1].abs() / 2.0,
        "bottom" | "bottom_left" | "bottom_right" => y -= size[1].abs() / 2.0,
        _ => {}
    }
    [x, y]
}

/// 把 scene 对象整理成可绘制的图层：解析材质贴图、剔除隐藏层、合成父级变换、补尺寸。
fn build_layers(
    scene: &Value,
    pkg: &Pkg,
    texture_map: &[(String, String)],
    texture_dims: &[(String, [u32; 2])],
) -> (Vec<SceneLayer>, SceneSkipped) {
    let objects = parse_objects(scene, pkg);
    let mut layers = Vec::new();
    let mut skipped = SceneSkipped::default();
    for (i, obj) in objects.iter().enumerate() {
        let Some(mat) = obj.material.as_ref() else {
            // 没有贴图的对象：容器不必统计，骨骼/粒子/文本才是用户看到的「没还原」。
            let lower = obj.image.to_ascii_lowercase();
            if lower.contains("models/") || lower.contains("puppet") {
                skipped.puppet += 1;
            } else if lower.contains("particles/") || lower.contains("particle") {
                skipped.particle += 1;
            } else if lower.contains("text") || lower.contains("font") {
                skipped.text += 1;
            } else if !obj.image.is_empty() {
                skipped.other += 1;
            }
            continue;
        };
        let (origin, scale, angle, alpha, visible) = compose(&objects, i);
        if !visible || alpha <= 0.001 {
            continue;
        }
        let file = texture_map
            .iter()
            .find(|(original, _)| original == &mat.texture)
            .map(|(_, out)| out.clone());
        let Some(texture) = file else {
            skipped.other += 1;
            continue;
        };
        let base = obj.size.or_else(|| {
            texture_dims
                .iter()
                .find(|(name, _)| name == &mat.texture)
                .map(|(_, d)| [d[0] as f32, d[1] as f32])
        });
        let Some(base) = base else {
            skipped.other += 1;
            continue;
        };
        // 负 scale 表示镜像，保留符号交给着色器翻转。
        let size = [base[0] * scale[0], base[1] * scale[1]];
        if size[0].abs() < 0.5 || size[1].abs() < 0.5 {
            continue;
        }
        let center = aligned_center(origin, size, &obj.align);
        layers.push(SceneLayer {
            id: obj.id,
            name: obj.name.clone(),
            parent: obj.parent,
            image: obj.image.clone(),
            origin: center,
            size,
            angle,
            alpha: alpha.min(1.0),
            brightness: obj.brightness,
            color: obj.color,
            parallax_depth: obj.parallax,
            texture,
            blend: mat.blend.clone(),
            effects: obj.effects.clone(),
            color_key: obj.color_key.clone(),
        });
    }
    (layers, skipped)
}

/// 同步解包逻辑，命令与测试共用。
pub fn prepare_scene_sync(folder: &str, data_dir: &str) -> AppResult<SceneManifest> {
    {
        let folder = std::fs::canonicalize(folder)?;
        let project: Value = serde_json::from_slice(&std::fs::read(folder.join("project.json"))?)
            .map_err(|e| AppError::Decode(format!("project.json 格式错误：{e}")))?;
        let pkg_path = folder.join("scene.pkg");
        if pkg_path.metadata()?.len() > MAX_PKG_BYTES { return Err(AppError::Invalid("scene.pkg 超过 800 MB".into())); }
        let pkg_bytes = std::fs::read(&pkg_path)?;
        if pkg_bytes.len() as u64 > MAX_PKG_BYTES {
            return Err(AppError::Invalid("scene.pkg 超过 800 MB".into()));
        }
        let (entries, data_start) = parse_pkg(&pkg_bytes)?;

        let scene_raw = read_entry(&pkg_bytes, &entries, data_start, "scene.json")
            .ok_or_else(|| AppError::NotFound("PKG 内没有 scene.json".into()))?;
        let scene: Value = serde_json::from_slice(scene_raw)
            .map_err(|e| AppError::Decode(format!("scene.json 格式错误：{e}")))?;

        let id = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let title = project.get("title").and_then(|v| v.as_str()).unwrap_or(&id).to_string();
        let general = scene.get("general");
        let clear_color = prop_triple(general.and_then(|g| g.get("clearcolor")), [0.0; 3]);
        let ambient_color = prop_triple(general.and_then(|g| g.get("ambientcolor")), [0.0; 3]);
        let bloom = general.and_then(|g| g.get("bloom")).and_then(|v| v.as_bool()).unwrap_or(false);
        // 画布尺寸以正交投影为准：scene.json 的 general 通常没有 width/height，
        // 4K 壁纸若按 1920×1080 兜底会让所有坐标缩到 1/2 或 1/4。
        let ortho = general.and_then(|g| g.get("orthogonalprojection"));
        let width = prop_num(ortho.and_then(|o| o.get("width")), 1920.0).max(1.0) as u32;
        let height = prop_num(ortho.and_then(|o| o.get("height")), 1080.0).max(1.0) as u32;
        let pkg = Pkg { buf: &pkg_bytes, entries, data_start };

        let out_dir = Path::new(&data_dir).join("scenes").join(&id);
        std::fs::create_dir_all(&out_dir)?;
        let tex_dir = out_dir.join("textures");
        // 重新导入时清掉上次的产物，避免换了格式后留下孤儿文件。
        if tex_dir.exists() {
            let _ = std::fs::remove_dir_all(&tex_dir);
        }
        std::fs::create_dir_all(&tex_dir)?;

        let mut textures = Vec::new();
        let mut texture_map: Vec<(String, String)> = Vec::new();
        let mut texture_dims: Vec<(String, [u32; 2])> = Vec::new();
        for e in pkg.entries.iter().filter(|e| e.name.ends_with(".tex")) {
            if e.size as u64 > MAX_TEX_BYTES { continue; }
            let raw = pkg.read(&e.name).unwrap_or_default();
            match parse_tex(&e.name, raw) {
                Ok(tex) => {
                    if tex.data.len() as u64 > MAX_PNG_BYTES * 8 { continue; }
                    let ext = match tex.format.as_str() {
                        "png" => "png",
                        "jpeg" => "jpg",
                        "mp4" => "mp4",
                        _ => "rgba",
                    };
                    // raw 纹理必须在文件名带上尺寸，WebGL 才能按字节上传（PNG/JPEG 自带尺寸）。
                    let file_name = if ext == "rgba" {
                        format!("{}_{}x{}.rgba", e.name.trim_end_matches(".tex").replace(['/', '\\'], "_"), tex.width, tex.height)
                    } else {
                        format!("{}.{}", e.name.trim_end_matches(".tex").replace(['/', '\\'], "_"), ext)
                    };
                    std::fs::write(tex_dir.join(&file_name), &tex.data)?;
                    texture_map.push((e.name.clone(), file_name.clone()));
                    texture_dims.push((e.name.clone(), [tex.width, tex.height]));
                    textures.push(SceneTexture { name: file_name, ..tex });
                }
                Err(_) => continue,
            }
        }
        let (layers, skipped) = build_layers(&scene, &pkg, &texture_map, &texture_dims);
        let texture_refs: Vec<SceneTextureRef> = textures.iter().map(SceneTextureRef::from).collect();
        let manifest_path = out_dir.join("manifest.json");
        let partial = skipped.total() > 0 || layers.is_empty();
        let note = if skipped.total() == 0 {
            "所有平面图层与色键已按原效果渲染；自定义着色器与脚本不支持".to_string()
        } else {
            format!(
                "平面图层与色键已还原；未还原：{}（骨骼/粒子/文本需要专门的渲染器）",
                skipped.summary()
            )
        };
        let manifest = SceneManifest {
            version: 3,
            id,
            title,
            manifest_path: manifest_path.to_string_lossy().into_owned(),
            width,
            height,
            clear_color,
            ambient_color,
            bloom,
            layers,
            particles: Some(particle_systems(&scene, &pkg)),
            textures: texture_refs,
            skipped,
            partial,
            note,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| AppError::Decode(format!("manifest 序列化失败：{e}")))?;
        std::fs::write(&manifest_path, manifest_bytes)?;
        Ok(manifest)
    }
}

/// 同步实现，命令与测试共用；校验顺序：单段名字 → 一级子目录 → 真实位于 scenes 根内。
pub fn remove_scene_dir(data_dir: &Path, id: &str) -> Result<(), String> {
    let id = id.trim();
    if id.is_empty() || id.chars().count() > 128 {
        return Err("场景 id 无效".into());
    }
    if id == "." || id == ".." || id.contains(['/', '\\']) || id.contains(':') {
        return Err("只能删除场景缓存下的一级目录".into());
    }
    let root = data_dir.join("scenes");
    let target = root.join(id);
    let root = std::fs::canonicalize(&root).map_err(|e| format!("无法读取场景缓存目录：{e}"))?;
    let target =
        std::fs::canonicalize(&target).map_err(|e| format!("场景解包结果不存在：{e}"))?;
    // 建链（junction/symlink）会把删除引到 scenes 之外，前缀校验对 canonical 结果生效。
    if target.parent() != Some(root.as_path()) {
        return Err("只能删除场景缓存下的一级目录".into());
    }
    if !target.is_dir() {
        return Err("场景缓存不是目录".into());
    }
    crate::util::discard(data_dir, &target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_removal_only_touches_first_level_directories() {
        let root = std::env::temp_dir().join(format!("sonora-scene-rm-{}", crate::util::new_id()));
        let data = root.join("data");
        let scene = data.join("scenes").join("2920360563");
        std::fs::create_dir_all(scene.join("textures")).unwrap();
        std::fs::write(scene.join("manifest.json"), b"{}").unwrap();
        std::fs::create_dir_all(data.join("backgrounds")).unwrap();
        std::fs::write(data.join("backgrounds/x.png"), b"png").unwrap();

        // 空名、穿越、多级路径、盘符一律拒绝，且不能碰到 scenes 之外的文件。
        for bad in ["", "..", "../backgrounds", r"..\backgrounds", "2920360563/textures", r"C:\Windows"] {
            assert!(remove_scene_dir(&data, bad).is_err(), "{bad} 不该被接受");
        }
        assert!(data.join("backgrounds/x.png").is_file());

        remove_scene_dir(&data, "2920360563").unwrap();
        assert!(!scene.exists(), "解包目录应被移走");
        assert!(data.join("backgrounds/x.png").is_file(), "场景之外的壁纸缓存不能被牵连");
        assert!(remove_scene_dir(&data, "2920360563").is_err(), "已删除的目录应报错，而不是静默成功");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn lz4_decompresses_literal_and_match() {
        // token 0x50: 高 4 位=5 个字面量，低 4 位=0 表示匹配长度=4（无扩展字节）
        // offset=5 → 回退到输出起点拷贝 abcd，得到 "abcdeabcd"（9 字节）
        let block = [0x50u8, b'a', b'b', b'c', b'd', b'e', 5, 0];
        let out = lz4_decompress_block(&block, 9).unwrap();
        assert_eq!(&out, b"abcdeabcd");
    }

    #[test]
    fn lz4_rejects_zero_offset() {
        let block = [0x10u8, b'a', 0, 0];
        assert!(lz4_decompress_block(&block, 5).is_err());
    }

    #[test]
    fn pkg_parse_rejects_bad_magic() {
        assert!(parse_pkg(b"not a pkg file at all").is_err());
    }

    #[test]
    fn triple_parses_we_format() {
        assert_eq!(triple("960.00000 540.00000 0.00000"), [960.0, 540.0, 0.0]);
        assert_eq!(triple("1 2"), [1.0, 2.0, 0.0]);
    }

    #[test]
    fn script_placeholder_props_expose_value() {
        let alpha: Value = serde_json::from_str(r#"{"script":"...","value":0.5}"#).unwrap();
        let visible: Value = serde_json::from_str(r#"{"user":{"condition":"0"},"value":false}"#).unwrap();
        let scale: Value = serde_json::from_str(r#"{"script":"...","value":"2.0 3.0 1.0"}"#).unwrap();
        assert_eq!(prop_num(Some(&alpha), 1.0), 0.5);
        assert!(!prop_bool(Some(&visible), true));
        assert_eq!(prop_triple(Some(&scale), [1.0; 3]), [2.0, 3.0, 1.0]);
        // 没有 value 的对象按默认值处理，不能把结构体当零值。
        assert_eq!(prop_triple(None, [1.0; 3]), [1.0; 3]);
        assert!(prop_bool(None, true));
    }

    fn test_object(id: u32, parent: Option<u32>, origin: [f32; 3], scale: [f32; 3]) -> SceneObject {
        SceneObject {
            id,
            parent,
            name: String::new(),
            image: String::new(),
            origin,
            scale,
            angle: 0.0,
            size: Some([100.0, 100.0]),
            alpha: 1.0,
            brightness: 1.0,
            color: [1.0; 3],
            parallax: [1.0, 1.0],
            visible: true,
            align: "center".into(),
            material: None,
            effects: Vec::new(),
            color_key: None,
        }
    }

    #[test]
    fn child_transform_is_relative_to_parent() {
        let mut parent = test_object(1, None, [1920.0, 1080.0, 0.0], [2.0, 2.0, 1.0]);
        parent.alpha = 0.5;
        let child = test_object(2, Some(1), [10.0, 20.0, 0.0], [1.0, 1.0, 1.0]);
        let objects = vec![parent, child];
        let (origin, scale, _angle, alpha, visible) = compose(&objects, 1);
        assert_eq!(origin[0], 1940.0);
        assert_eq!(origin[1], 1120.0);
        assert_eq!(scale[0], 2.0);
        assert_eq!(alpha, 0.5);
        assert!(visible);
    }

    #[test]
    fn hidden_parent_hides_children() {
        let mut parent = test_object(1, None, [0.0; 3], [1.0; 3]);
        parent.visible = false;
        let child = test_object(2, Some(1), [0.0; 3], [1.0; 3]);
        let (_, _, _, _, visible) = compose(&[parent, child], 1);
        assert!(!visible, "父级隐藏时子级不该被画出来");
    }

    #[test]
    fn alignment_converts_edge_origin_to_center() {
        assert_eq!(aligned_center([0.0, 0.0, 0.0], [100.0, 50.0], "left"), [50.0, 0.0]);
        assert_eq!(aligned_center([0.0, 0.0, 0.0], [100.0, 50.0], "right"), [-50.0, 0.0]);
        assert_eq!(aligned_center([0.0, 0.0, 0.0], [100.0, 50.0], "top"), [0.0, 25.0]);
        assert_eq!(aligned_center([7.0, 9.0, 0.0], [100.0, 50.0], "center"), [7.0, 9.0]);
    }

    #[test]
    fn material_texture_names_resolve_to_pkg_entries() {
        let cands = tex_path_candidates("人物 无星空");
        assert_eq!(cands[0], "materials/人物 无星空.tex");
        let nested = tex_path_candidates("masks/abc");
        assert_eq!(nested[0], "materials/masks/abc.tex");
        let explicit = tex_path_candidates("materials/x.tex");
        assert_eq!(explicit, vec!["materials/x.tex".to_string()]);
    }

    /// 本机集成校验：读真实 scene.pkg，验证 PKG 索引与 TEX 解码。
    /// 依赖本机创意工坊目录，故默认 ignored；用 `--ignored` 手动运行。
    #[test]
    #[ignore]
    fn decode_real_workshop_pkg() {
        let folder = Path::new(r"D:\SteamLibrary\steamapps\workshop\content\431960\2920360563");
        if !folder.exists() { return; }
        let pkg = std::fs::read(folder.join("scene.pkg")).unwrap();
        let (entries, ds) = parse_pkg(&pkg).unwrap();
        assert!(entries.len() > 10, "只解析到 {} 个条目", entries.len());
        let scene_raw = read_entry(&pkg, &entries, ds, "scene.json").unwrap();
        let scene: Value = serde_json::from_slice(scene_raw).unwrap();
        assert!(scene.get("objects").and_then(|v| v.as_array()).map(|a| !a.is_empty()).unwrap_or(false));
        let mut ok = 0;
        for e in entries.iter().filter(|e| e.name.ends_with(".tex")) {
            let raw = read_entry(&pkg, &entries, ds, &e.name).unwrap();
            if let Ok(t) = parse_tex(&e.name, raw) {
                assert!(t.width > 0 && t.height > 0 && !t.data.is_empty());
                ok += 1;
            }
        }
        assert!(ok > 0, "没有解出任何纹理");
        eprintln!("PKG 条目 {} 个，成功解码纹理 {} 张", entries.len(), ok);
    }

    /// 手动调试工具：把本机创意工坊里的 scene 壁纸解到固定目录，
    /// 供前端渲染截图核对（`cargo test --lib -- --ignored prepare_all`）。
    #[test]
    #[ignore]
    fn prepare_all_workshop_scenes_for_debug() {
        let root = Path::new(r"D:\SONORA 声屿\sonora\artifacts\scene-fixtures");
        for id in ["2920360563", "3212731906", "3308867900", "3326873240", "3483024526"] {
            let folder = format!(r"D:\SteamLibrary\steamapps\workshop\content\431960\{id}");
            if !Path::new(&folder).exists() {
                continue;
            }
            match prepare_scene_sync(&folder, &root.to_string_lossy()) {
                Ok(m) => eprintln!("{id}: {} 层 / {} 纹理 / {}×{}", m.layers.len(), m.textures.len(), m.width, m.height),
                Err(e) => eprintln!("{id}: 失败 {e}"),
            }
        }
    }

    #[test]
    fn dxt5_block_decodes_alpha_first_layout() {
        // DXT5：a0=255,a1=0 + 6 字节 alpha 索引，然后才是颜色。
        let mut block = [0u8; 16];
        block[0] = 255; // a0
        block[1] = 0; // a1
        // 颜色 c0 = 纯红(0xF800)，c1 = 纯蓝(0x001F)，索引全 0 → 全部取 c0。
        block[8] = 0x00;
        block[9] = 0xF8;
        block[10] = 0x1F;
        block[11] = 0x00;
        let px = decode_dxt(&block, 4, 4, false).unwrap();
        assert_eq!(&px[0..4], &[255, 0, 0, 255], "DXT5 应解出红色且 alpha 来自 alpha 块");
    }

    #[test]
    fn dxt1_block_uses_color_only_layout() {
        let mut block = [0u8; 8];
        block[0] = 0x00;
        block[1] = 0xF8; // c0 红
        block[2] = 0x1F;
        block[3] = 0x00; // c1 蓝
        let px = decode_dxt(&block, 4, 4, true).unwrap();
        assert_eq!(&px[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn downscale_keeps_aspect_and_averages() {
        // 8×4 纯色 → 4×2：值保持不变，比例不变。
        let src = vec![10u8; 8 * 4 * 4];
        let (out, w, h) = downscale_rgba(&src, 8, 4, 4);
        assert_eq!((w, h), (4, 2));
        assert!(out.iter().all(|&v| v == 10));
        assert_eq!(out.len(), 4 * 2 * 4);
        // 未超上限时原样返回。
        let (same, w2, h2) = downscale_rgba(&src, 8, 4, 4096);
        assert_eq!((w2, h2), (8, 4));
        assert_eq!(same.len(), src.len());
    }

    #[test]
    fn dxt_rejects_absurd_dimensions() {
        let block = [0u8; 16];
        // 尺寸异常要在乘法前挡住，不能因 u32 溢出 panic。
        assert!(decode_dxt(&block, 100000, 100000, false).is_err());
    }

    /// 端到端：真实壁纸 -> manifest + 纹理文件落盘，校验前端所需的产物完整。
    #[test]
    #[ignore]
    fn prepare_real_scene_end_to_end() {
        let folder = r"D:\SteamLibrary\steamapps\workshop\content\431960\2920360563";
        let out_root = std::env::temp_dir().join("sonora-scene-test");
        if !Path::new(folder).exists() { return; }
        let manifest = prepare_scene_sync(folder, &out_root.to_string_lossy()).unwrap();
        assert!(!manifest.layers.is_empty(), "没有可用的场景层");
        assert!(!manifest.textures.is_empty(), "没有可用纹理");
        // 画布尺寸必须取正交投影，否则 4K 壁纸的坐标会整体错位。
        assert_eq!((manifest.width, manifest.height), (1920, 1080));
        // scene.json 里 visible=false 的 nira 图层不该被画出来（否则画面多一个人物）。
        assert!(!manifest.layers.iter().any(|l| l.id == 32), "隐藏图层被画出来了");
        for layer in &manifest.layers {
            assert!(layer.size[0].abs() > 1.0 && layer.size[1].abs() > 1.0, "图层 {} 尺寸异常：{:?}", layer.name, layer.size);
            assert!(layer.alpha > 0.0);
        }
        let bg = manifest.layers.iter().find(|l| l.name == "bg2").expect("缺少背景层");
        // 对象自带 size，不能用贴图/全屏尺寸兜底。
        assert_eq!(bg.size, [2420.0, 1580.0]);
        assert_eq!(bg.origin, [960.0, 540.0]);
        assert!(Path::new(&manifest.manifest_path).is_file(), "manifest 未落盘");
        let tex_dir = Path::new(&manifest.manifest_path).parent().unwrap().join("textures");
        for t in &manifest.textures {
            let file = tex_dir.join(&t.name);
            assert!(file.is_file(), "纹理未落盘：{}", t.name);
            assert!(std::fs::metadata(&file).unwrap().len() > 0, "空纹理：{}", t.name);
        }
        // 每个场景层引用的纹理文件必须真实存在，否则前端画不出画面。
        for layer in &manifest.layers {
            let file = tex_dir.join(&layer.texture);
            assert!(file.is_file(), "场景层 {} 引用的纹理不存在：{}", layer.name, layer.texture);
        }
        eprintln!("manifest={} layers={} textures={}", manifest.manifest_path, manifest.layers.len(), manifest.textures.len());
        let _ = std::fs::remove_dir_all(&out_root);
    }
}
