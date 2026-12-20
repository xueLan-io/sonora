use super::Frame;
use skia_safe::{
    images, surfaces, vertices::VertexMode, AlphaType, BlendMode, Color, ColorType, Data,
    FilterMode, ImageInfo, Paint, Point, Vertices,
};
use sonora_core::scene::SceneLayer;

#[derive(Clone, Copy)]
struct Pose([f32; 6]);
impl Pose {
    fn point(self, x: f32, y: f32) -> (f32, f32) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }
    fn then(self, parent: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [u, v, w, z, _, _] = parent.0;
        let (x, y) = parent.point(e, f);
        Self([
            u * a + w * b,
            v * a + z * b,
            u * c + w * d,
            v * c + z * d,
            x,
            y,
        ])
    }
    fn inverse(self) -> Option<Self> {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        (det.abs() > 0.00001)
            .then(|| Self([d, -b, -c, a, c * f - d * e, b * e - a * f].map(|v| v / det)))
    }
}
struct Vertex {
    xy: (f32, f32),
    weights: Vec<(usize, f32)>,
}
struct Bone {
    parent: usize,
    bind: Pose,
    keys: Vec<Pose>,
}
pub struct Rig {
    bones: Vec<Bone>,
    vertices: Vec<Vertex>,
    uv: Vec<Point>,
    indices: Vec<u16>,
    fps: f32,
    paint: Paint,
    center: (f32, f32),
    scale: (f32, f32),
    angle: f32,
}
impl Rig {
    pub fn load(
        m: &[u8],
        clip: u32,
        rate: f32,
        l: &SceneLayer,
        pixels: &[u8],
        w: u32,
        h: u32,
        scale: f32,
    ) -> Option<Self> {
        let u = |p: usize| Some(u32::from_le_bytes(m.get(p..p + 4)?.try_into().ok()?));
        let f = |p| Some(f32::from_bits(u(p)?)).filter(|x| x.is_finite());
        let skip = |p: usize| Some(p + m.get(p..)?.iter().position(|&v| v == 0)? + 1);
        let block = |s: &[u8]| m.windows(s.len()).position(|v| v == s);
        if !m.starts_with(b"MDLV0023") || pixels.len() != w as usize * h as usize * 4 {
            return None;
        }
        let start = skip(21)? + 36;
        let len = u(start - 4)? as usize;
        if len % 80 != 0 || len == 0 || start + len > m.len() {
            return None;
        }
        let mut b = block(b"MDLS0004")? + 13;
        let n = u(b)? as usize;
        b += 4;
        if !(1..=256).contains(&n) {
            return None;
        }
        let mut a = block(b"MDLA0006")? + 17;
        if u(a)? != clip {
            return None;
        }
        a = skip(skip(a + 8)?)?;
        let fps = f(a)? * rate;
        if u(a + 12)? as usize != n {
            return None;
        }
        a += 16;
        let mut bones: Vec<Bone> = Vec::new();
        for i in 0..n {
            b = skip(b)?;
            let parent = u(b + 4)? as usize;
            if u(b + 8)? != 64 || (parent >= i && parent != u32::MAX as usize) {
                return None;
            }
            let mut bind = Pose([
                f(b + 12)?,
                f(b + 16)?,
                f(b + 28)?,
                f(b + 32)?,
                f(b + 60)?,
                f(b + 64)?,
            ]);
            if parent < i {
                bind = bind.then(bones[parent].bind);
            }
            b = skip(b + 76)?;
            let bytes = u(a + 4)? as usize;
            a += 8;
            if bytes == 0 || bytes % 36 != 0 || a + bytes > m.len() {
                return None;
            }
            let mut keys = Vec::new();
            for k in (a..a + bytes).step_by(36) {
                let (sn, cs) = f(k + 20)?.sin_cos();
                let sx = f(k + 24)?;
                let sy = f(k + 28)?;
                keys.push(Pose([
                    cs * sx,
                    sn * sx,
                    -sn * sy,
                    cs * sy,
                    f(k)?,
                    f(k + 4)?,
                ]));
            }
            a += bytes;
            bones.push(Bone { parent, bind, keys });
        }
        for bone in &mut bones {
            bone.bind = bone.bind.inverse()?;
        }
        let mut vertices = Vec::new();
        let mut uv = Vec::new();
        for k in (start..start + len).step_by(80) {
            let mut weights = Vec::new();
            for j in 0..4 {
                let id = u(k + 40 + j * 4)? as usize;
                let weight = f(k + 56 + j * 4)?;
                if weight > 0. {
                    if id >= n {
                        return None;
                    }
                    weights.push((id, weight));
                }
            }
            vertices.push(Vertex {
                xy: (f(k)?, f(k + 4)?),
                weights,
            });
            uv.push(Point::new(f(k + 72)? * w as f32, f(k + 76)? * h as f32));
        }
        let end = start + len;
        let indices: Vec<_> = m
            .get(end + 4..end + 4 + u(end)? as usize)?
            .chunks_exact(2)
            .map(|x| u16::from_le_bytes([x[0], x[1]]))
            .collect();
        if indices.is_empty()
            || indices.len() % 3 != 0
            || indices.iter().any(|&i| i as usize >= vertices.len())
        {
            return None;
        }
        let info = ImageInfo::new(
            (w as i32, h as i32),
            ColorType::RGBA8888,
            AlphaType::Unpremul,
            None,
        );
        let image = images::raster_from_data(&info, Data::new_copy(pixels), w as usize * 4)?;
        let mut paint = Paint::default();
        paint
            .set_shader(image.to_shader(None, FilterMode::Linear, None)?)
            .set_alpha_f(l.alpha.clamp(0., 1.));
        Some(Self {
            bones,
            vertices,
            indices,
            uv,
            fps,
            paint,
            center: (l.origin[0] * scale, l.origin[1] * scale),
            scale: (l.size[0] * scale / w as f32, -l.size[1] * scale / h as f32),
            angle: l.angle,
        })
    }
    fn positions(&self, time: f32) -> Vec<Point> {
        let mut world = Vec::new();
        let mut skin = Vec::new();
        for bone in &self.bones {
            let t = (time * self.fps).rem_euclid(bone.keys.len() as f32);
            let i = t as usize % bone.keys.len();
            let a = bone.keys[i].0;
            let b = bone.keys[(i + 1) % bone.keys.len()].0;
            let mut pose = Pose(std::array::from_fn(|j| a[j] + (b[j] - a[j]) * t.fract()));
            if let Some(&parent) = world.get(bone.parent) {
                pose = pose.then(parent)
            }
            world.push(pose);
            skin.push(bone.bind.then(pose));
        }
        self.vertices
            .iter()
            .map(|v| {
                let (mut x, mut y) = (0., 0.);
                for &(id, w) in &v.weights {
                    let (a, b) = skin[id].point(v.xy.0, v.xy.1);
                    x += w * a;
                    y += w * b;
                }
                Point::new(x, y)
            })
            .collect()
    }
    pub fn draw(&self, frame: &mut Frame, time: f32) {
        let info = ImageInfo::new(
            (frame.width() as i32, frame.height() as i32),
            ColorType::RGBA8888,
            AlphaType::Premul,
            None,
        );
        let Some(mut surface) = surfaces::wrap_pixels(&info, frame.make_mut_bytes(), None, None)
        else {
            return;
        };
        let mesh = Vertices::new_copy(
            VertexMode::Triangles,
            &self.positions(time),
            &self.uv,
            &vec![Color::WHITE; self.uv.len()],
            Some(&self.indices),
        );
        surface
            .canvas()
            .translate(self.center)
            .rotate(self.angle, None)
            .scale(self.scale)
            // SrcOver 正常叠层；之前用 Modulate（结果 = 源 × 目标），叠在
            // 亮背景上还行，叠在暗处直接把人物乘黑/乘暗，看起来像半透明。
            .draw_vertices(&mesh, BlendMode::SrcOver, &self.paint);
    }
}
