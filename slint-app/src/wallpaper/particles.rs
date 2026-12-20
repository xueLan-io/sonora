use super::Frame;
use serde_json::Value;
use skia_safe::{surfaces, AlphaType, BlendMode, ColorType, Data, ImageInfo, Paint, RuntimeEffect};
use sonora_core::scene::ParticleSystem;

fn number(v: &Value, d: f32) -> f32 {
    let v = v.get("value").unwrap_or(v);
    v.as_f64()
        .map(|x| x as f32)
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(d)
}
fn vector(v: &Value, d: [f32; 3]) -> [f32; 3] {
    let mut out = d;
    if let Some(s) = v.get("value").unwrap_or(v).as_str() {
        for (dst, src) in out.iter_mut().zip(s.split_whitespace()) {
            *dst = src.parse().unwrap_or(*dst);
        }
    }
    out
}
fn find<'a>(v: &'a Value, name: &str) -> &'a Value {
    v.as_array()
        .into_iter()
        .flatten()
        .find(|x| x["name"] == name)
        .unwrap_or(&Value::Null)
}
struct Sprite {
    pos: [f32; 2],
    vel: [f32; 2],
    acc: [f32; 2],
    life: f32,
    phase: f32,
    radius: f32,
    angle: f32,
    spin: f32,
    aspect: f32,
    paint: Paint,
    alpha: f32,
    fade: [f32; 2],
}
pub(super) struct Particles(Vec<Sprite>);
impl Particles {
    pub fn new(systems: &[ParticleSystem]) -> Result<Option<Self>, String> {
        if systems.is_empty() {
            return Ok(None);
        }
        let effect = RuntimeEffect::make_for_shader(
            r#"
 uniform float3 tint;
 half4 main(float2 p) {
 float a=max(0.0,1.0-dot(p,p));
 a=a*a*(0.25+0.75*a);
 return half4(tint*a,a);
 }"#,
            None,
        )?;
        let mut sprites = Vec::new();
        let mut seed = 731u32;
        let mut rand = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / 16777216.
        };
        for sys in systems {
            let c = &sys.config;
            let ov = &sys.overrides;
            let init = |n| find(&c["initializer"], n);
            let op = |n| find(&c["operator"], n);
            let range = |n, d, t| {
                let a = number(&init(n)["min"], d);
                a + (number(&init(n)["max"], a) - a) * t
            };
            let vec_range = |n, d, t: f32| {
                let a = vector(&init(n)["min"], d);
                let b = vector(&init(n)["max"], a);
                std::array::from_fn::<_, 3, _>(|i| a[i] + (b[i] - a[i]) * t)
            };
            for e in c["emitter"].as_array().into_iter().flatten().take(16) {
                let rate = number(&e["rate"], 1.) * number(&ov["rate"], 1.);
                let count = (rate * range("lifetimerandom", 2., 0.5) * number(&ov["lifetime"], 1.))
                    .ceil()
                    .min(number(&c["maxcount"], 128.))
                    .clamp(0., 256.) as usize;
                let base = vector(&e["origin"], [0.; 3]);
                let gravity = vector(&op("movement")["gravity"], [0.; 3]);
                let shaft = sys.name.contains("shaft") || sys.name.contains("rays");
                for j in 0..count.min(1536 - sprites.len()) {
                    let life = (range("lifetimerandom", 2., rand()) * number(&ov["lifetime"], 1.))
                        .clamp(0.05, 120.);
                    let v = vec_range("velocityrandom", [0.; 3], rand());
                    let theta = rand() * std::f32::consts::TAU;
                    let lo = number(&e["distancemin"], 0.);
                    let r = lo + (number(&e["distancemax"], lo) - lo) * rand().sqrt();
                    let mut offset = [r * theta.cos(), r * theta.sin()];
                    if e["name"] == "boxrandom" {
                        let min = vector(&e["distancemin"], [0.; 3]);
                        let max = vector(&e["distancemax"], [0.; 3]);
                        for i in 0..2 {
                            offset[i] = min[i] + rand() * (max[i] - min[i]);
                        }
                    }
                    let tint = vector(
                        &ov["colorn"],
                        vec_range("colorrandom", [255.; 3], rand()).map(|v| v / 255.),
                    );
                    let bytes: Vec<_> = tint
                        .iter()
                        .flat_map(|v| v.clamp(0., 1.).to_ne_bytes())
                        .collect();
                    let shader = effect
                        .make_shader(Data::new_copy(&bytes), &[], None)
                        .ok_or("particle shader")?;
                    let mut paint = Paint::default();
                    paint.set_shader(shader).set_blend_mode(BlendMode::Screen);
                    let radius = (range(
                        "sizerandom",
                        10.,
                        rand().powf(number(&init("sizerandom")["exponent"], 1.)),
                    ) * sys.scale[0].abs()
                        * number(&ov["size"], 1.)
                        * 0.5)
                        .clamp(1., 360.);
                    let fade = op("alphafade");
                    sprites.push(Sprite {
                        pos: std::array::from_fn(|i| {
                            sys.origin[i] + (base[i] + offset[i]) * sys.scale[i]
                        }),
                        vel: std::array::from_fn(|i| {
                            v[i] * sys.scale[i] * number(&ov["speed"], 1.)
                        }),
                        acc: std::array::from_fn(|i| gravity[i] * sys.scale[i]),
                        life,
                        phase: j as f32 / count as f32,
                        radius,
                        angle: sys.angle
                            + vec_range("rotationrandom", [0.; 3], rand())[2].to_degrees(),
                        spin: vec_range("angularvelocityrandom", [0.; 3], rand())[2].to_degrees(),
                        aspect: if shaft { 0.12 } else { 1. },
                        paint,
                        alpha: sys.alpha
                            * number(&ov["alpha"], 1.)
                            * range("alpharandom", 1., rand())
                            * (20. / radius).clamp(0.08, 1.),
                        fade: [
                            number(&fade["fadeintime"], 0.15).max(0.01),
                            number(&fade["fadeouttime"], 0.8).min(0.99),
                        ],
                    });
                }
            }
        }
        Ok((!sprites.is_empty()).then_some(Self(sprites)))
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
        let canvas = surface.canvas();
        for s in &self.0 {
            let u = (time / s.life + s.phase).fract();
            let t = u * s.life;
            let xy = |i: usize| s.pos[i] + t * (s.vel[i] + 0.5 * t * s.acc[i]);
            let mut paint = s.paint.clone();
            paint.set_alpha_f(
                (s.alpha * (u / s.fade[0]).min(1.).min((1. - u) / (1. - s.fade[1]))).clamp(0., 1.),
            );
            canvas.save();
            canvas
                .translate((xy(0), xy(1)))
                .rotate(s.angle + t * s.spin, None)
                .scale((s.radius * s.aspect, s.radius));
            canvas.draw_rect(skia_safe::Rect::new(-1., -1., 1., 1.), &paint);
            canvas.restore();
        }
    }
}
