// Wallpaper Engine scene 壁纸的轻量运行时：WebGL2 分层平面 + 视差 + 时间动画。
// 资源由 Rust 的 prepare_scene_wallpaper 从 scene.pkg 解出到 data_dir/scenes/<id>/，
// 前端只读取 manifest.json 与纹理文件，不接触 pkg/tex 二进制格式。
// 复杂效果（自定义 shader/粒子脚本/puppet 骨骼/文本层）按能力降级，manifest.partial 为 true。
//
// 坐标：manifest 里的 origin / size 都是场景像素（左上为原点、y 向下），
// 父级变换已在 Rust 侧合成，这里只负责铺到画布（cover，保持比例）。

import { convertFileSrc } from "./api.js";
import { fitCover, pixelTransform, parallaxOffset } from "./scene-math.js";

const canvasId = "wallpaper-scene";
/// 纹理长边上限：7680×4320 的原图直接上传要 132 MB，降到 4096 足够显示且省一大截显存。
const MAX_TEXTURE_SIDE = 3072;
// 独立的提示/赞助图层（不是烤进主图的水印）。只匹配这些词，避免误删正文图层。
const PROMO_LAYER = /(提示框|提示层|赞助|sponsor|preview|预览图|二维码|关注|打赏)/i;
/// 动态壁纸不需要 60fps，30fps 的 CPU/GPU 占用明显更低。
const FRAME_INTERVAL = 1000 / 30;

const VERT = `#version 300 es
in vec2 a_pos;
in vec2 a_uv;
uniform vec2 u_size;
uniform vec2 u_center;
uniform float u_angle;
uniform vec2 u_pxScale;
uniform vec2 u_pxOffset;
uniform vec2 u_parallax;
out vec2 v_uv;
void main() {
  vec2 p = a_pos - 0.5;
  float c = cos(u_angle);
  float s = sin(u_angle);
  vec2 r = vec2(p.x * c - p.y * s, p.x * s + p.y * c) + 0.5;
  vec2 px = (r - 0.5) * u_size + u_center + u_parallax;
  gl_Position = vec4(px * u_pxScale + u_pxOffset, 0.0, 1.0);
  v_uv = a_uv;
}`;

const FRAG = `#version 300 es
precision mediump float;
in vec2 v_uv;
uniform sampler2D u_tex;
uniform vec4 u_tint;
uniform float u_time;
uniform int u_effect;
uniform int u_keyOn;
uniform vec4 u_keyColor; // rgb = 键色，a = tolerance
uniform float u_keyFuzz;
uniform float u_keyAlpha;
uniform int u_keyInvert;
out vec4 fragColor;
void main() {
  vec2 uv = v_uv;
  if (u_effect == 1) { // 轻微水波（近似 waterflow / waterwaves）
    uv.x += sin(uv.y * 9.0 + u_time * 0.6) * 0.004;
    uv.y += cos(uv.x * 7.0 + u_time * 0.45) * 0.003;
  }
  vec4 c = texture(u_tex, uv);
  if (u_keyOn == 1) {
    // 与 WE 的 colorkey.frag 同一套公式：把键色附近的像素抠成透明。
    float delta = abs(u_keyColor.r - c.r) + abs(u_keyColor.g - c.g) + abs(u_keyColor.b - c.b);
    float keep = smoothstep(0.001, 0.002 + u_keyFuzz, delta - u_keyColor.a);
    if (u_keyInvert == 1) keep = 1.0 - keep;
    c.a *= mix(u_keyAlpha, 1.0, keep);
  }
  float brightness = 1.0;
  if (u_effect == 2) brightness = 0.94 + 0.06 * sin(u_time * 1.1); // 呼吸
  fragColor = vec4(c.rgb * u_tint.rgb * brightness, c.a * u_tint.a);
}`;

let current = null;
let paused = false;

function createCanvas() {
  let canvas = document.getElementById(canvasId);
  if (!canvas) {
    canvas = document.createElement("canvas");
    canvas.id = canvasId;
    canvas.className = "wallpaper-scene";
    canvas.setAttribute("aria-hidden", "true");
    document.body.prepend(canvas);
  }
  return canvas;
}

function compile(gl, type, source) {
  const shader = gl.createShader(type);
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const msg = gl.getShaderInfoLog(shader);
    gl.deleteShader(shader);
    throw new Error(`着色器编译失败：${msg}`);
  }
  return shader;
}

function makeProgram(gl) {
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl, gl.VERTEX_SHADER, VERT));
  gl.attachShader(program, compile(gl, gl.FRAGMENT_SHADER, FRAG));
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(`着色器链接失败：${gl.getProgramInfoLog(program)}`);
  }
  return program;
}

function uploadTexture(gl, source, width, height) {
  const tex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, tex);
  // 裸像素必须走带 width/height 的 8 参数重载：TypedArray 不带尺寸，
  // 用 6 参数重载会直接 "Overload resolution failed"。
  if (ArrayBuffer.isView(source) || source instanceof ArrayBuffer) {
    const bytes = source instanceof Uint8Array
      ? source
      : new Uint8Array(source.buffer ?? source, source.byteOffset ?? 0, source.byteLength);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, bytes);
  } else {
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
  }
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  return { tex, width, height };
}

function canvas2d(width, height) {
  const el = document.createElement("canvas");
  el.width = width;
  el.height = height;
  return el;
}

/** 超过上限的位图先等比缩小，避免大尺寸壁纸把显存撑爆。 */
function shrinkBitmap(bitmap, maxSide) {
  const width = bitmap.width;
  const height = bitmap.height;
  if (Math.max(width, height) <= maxSide) return bitmap;
  const ratio = maxSide / Math.max(width, height);
  const w = Math.max(1, Math.round(width * ratio));
  const h = Math.max(1, Math.round(height * ratio));
  const out = canvas2d(w, h);
  out.getContext("2d").drawImage(bitmap, 0, 0, w, h);
  return out;
}

function shrinkRaw(bytes, width, height, maxSide) {
  if (Math.max(width, height) <= maxSide) return { source: bytes, width, height };
  const ratio = maxSide / Math.max(width, height);
  const w = Math.max(1, Math.round(width * ratio));
  const h = Math.max(1, Math.round(height * ratio));
  const src = canvas2d(width, height);
  const ctx = src.getContext("2d");
  const image = ctx.createImageData(width, height);
  image.data.set(bytes.subarray(0, width * height * 4));
  ctx.putImageData(image, 0, 0);
  const out = canvas2d(w, h);
  const outCtx = out.getContext("2d");
  outCtx.drawImage(src, 0, 0, w, h);
  return { source: outCtx.getImageData(0, 0, w, h).data, width: w, height: h };
}

async function loadBitmap(src) {
  const res = await fetch(src);
  if (!res.ok) throw new Error(`纹理读取失败：${res.status}`);
  const blob = await res.blob();
  if (typeof createImageBitmap === "function") return createImageBitmap(blob);
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error(`纹理解码失败：${src}`));
    img.src = URL.createObjectURL(blob);
  });
}

async function loadTexture(gl, src, maxSide) {
  // 视频贴图（昼夜循环等）：用 <video> 解码，每帧把画面贴到纹理上。
  if (/\.mp4$/i.test(src)) return loadVideoTexture(gl, src);
  // Rust 导出的裸 RGBA 纹理把尺寸写在文件名里（name_WxH.rgba）。
  const raw = /_(\d+)x(\d+)\.rgba$/i.exec(src);
  if (raw) {
    const width = Number(raw[1]);
    const height = Number(raw[2]);
    if (width <= 0 || height <= 0) throw new Error("纹理尺寸缺失");
    const res = await fetch(src);
    if (!res.ok) throw new Error(`纹理读取失败：${res.status}`);
    const bytes = new Uint8Array(await res.arrayBuffer());
    if (bytes.byteLength < width * height * 4) throw new Error("纹理数据不完整");
    const scaled = shrinkRaw(bytes, width, height, maxSide);
    return uploadTexture(gl, scaled.source, scaled.width, scaled.height);
  }
  const bitmap = await loadBitmap(src);
  try {
    const scaled = shrinkBitmap(bitmap, maxSide);
    return uploadTexture(gl, scaled, scaled.width, scaled.height);
  } finally {
    if (typeof bitmap.close === "function") bitmap.close();
  }
}

/** MP4 贴图：拉成 blob 播放，逐帧上传（比走 asset 协议的 range 请求可靠）。 */
async function loadVideoTexture(gl, src) {
  const res = await fetch(src);
  if (!res.ok) throw new Error(`视频贴图读取失败：${res.status}`);
  const blob = await res.blob();
  const url = URL.createObjectURL(blob);
  const video = document.createElement("video");
  video.src = url;
  video.muted = true;
  video.loop = true;
  video.playsInline = true;
  video.autoplay = true;
  video.preload = "auto";
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("视频贴图加载超时")), 10000);
      video.addEventListener("loadeddata", () => { clearTimeout(timer); resolve(); }, { once: true });
      video.addEventListener("error", () => { clearTimeout(timer); reject(new Error("视频贴图解码失败")); }, { once: true });
    });
    await video.play().catch(() => { /* 自动播放被拒时保留静帧 */ });
  } catch (error) {
    URL.revokeObjectURL(url);
    throw error;
  }
  const width = video.videoWidth || 1;
  const height = video.videoHeight || 1;
  const tex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, video);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  return { tex, width, height, video, objectUrl: url };
}

function effectOf(layer) {
  const names = (layer.effects || []).join(" ").toLowerCase();
  if (names.includes("water")) return 1;
  if (names.includes("pulse") || names.includes("breath")) return 2;
  return 0;
}

function stop() {
  if (current) {
    cancelAnimationFrame(current.raf);
    if (current.resize) window.removeEventListener("resize", current.resize);
    if (current.onMove) window.removeEventListener("pointermove", current.onMove);
    const gl = current.gl;
    for (const item of current.items) {
      if (item.video) {
        item.video.pause();
        item.video.removeAttribute("src");
        item.video.load();
        if (item.objectUrl) URL.revokeObjectURL(item.objectUrl);
      }
      if (gl) gl.deleteTexture(item.tex);
    }
    if (gl) {
      if (current.buffer) gl.deleteBuffer(current.buffer);
      if (current.program) gl.deleteProgram(current.program);
    }
    current = null;
  }
  document.documentElement.classList.remove("has-scene-background");
  const canvas = document.getElementById(canvasId);
  if (canvas) canvas.hidden = true;
}

export async function restoreSceneWallpaper(mediaPath) {
  stop();
  paused = false;
  if (!mediaPath) return;
  const manifest = await fetch(convertFileSrc(mediaPath)).then((r) => {
    if (!r.ok) throw new Error(`清单读取失败：${r.status}`);
    return r.json();
  });

  if (Number(manifest.version || 0) < 2) {
    // 旧版清单没有 size / 合成后的父级变换，画出来是错位的；交给上层重新解包。
    const error = new Error("场景壁纸数据是旧版本，需要重新解包");
    error.code = "scene-manifest-outdated";
    throw error;
  }

  const canvas = createCanvas();
  const gl = canvas.getContext("webgl2", {
    alpha: false,
    antialias: false,
    depth: false,
    powerPreference: "low-power",
    preserveDrawingBuffer: false,
  });
  if (!gl) throw new Error("当前环境不支持 WebGL2，无法显示场景壁纸");

  const program = makeProgram(gl);
  const buffer = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
  // 两个三角形：v0 v1 v2 / v2 v3 v0。顶点数必须正好 6 个，否则会读到缓冲区外的野数据，
  // 画出一条歪斜的色块。
  gl.bufferData(
    gl.ARRAY_BUFFER,
    new Float32Array([
      0, 0, 0, 0, 1, 0, 1, 0, 1, 1, 1, 1,
      1, 1, 1, 1, 0, 1, 0, 1, 0, 0, 0, 0,
    ]),
    gl.STATIC_DRAW,
  );
  // 纹理首行对应画面顶部：Rust 导出的裸 RGBA 与 PNG 都按这个顺序。
  gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);

  const sep = mediaPath.includes("\\") ? "\\" : "/";
  const base = mediaPath.slice(0, mediaPath.lastIndexOf(sep));
  const join = (name) => convertFileSrc(`${base}${sep}textures${sep}${name}`);
  const maxSide = Math.min(gl.getParameter(gl.MAX_TEXTURE_SIZE) || MAX_TEXTURE_SIDE, MAX_TEXTURE_SIDE);

  const items = [];
  const failed = [];
  let hiddenPromo = 0;
  for (const layer of manifest.layers || []) {
    if (!layer.texture) continue;
    if (Number(layer.alpha) <= 0.01) continue;
    // 作者常把「提示框 / 关注 / 赞助」做成独立小图层叠在画面上，自动剔除。
    // 只匹配独立图层的名称；主图里烤进去的水印（如「…有水印横屏」）保留，否则整张壁纸会消失。
    if (PROMO_LAYER.test(layer.name || "")) { hiddenPromo += 1; continue; }
    try {
      const loaded = await loadTexture(gl, join(layer.texture), maxSide);
      items.push({ layer, ...loaded });
    } catch (error) {
      failed.push(`${layer.name || layer.texture}: ${error.message || error}`);
    }
  }
  if (hiddenPromo) console.info(`场景壁纸：已隐藏 ${hiddenPromo} 个提示/赞助图层`);
  if (failed.length) console.warn(`场景壁纸：${failed.length} 个图层未能加载`, failed.join("；"));
  if (!items.length) {
    gl.deleteBuffer(buffer);
    gl.deleteProgram(program);
    throw new Error(failed.length ? `纹理全部加载失败（${failed[0]}）` : "场景里没有可渲染的图层");
  }

  const pointer = { x: 0.5, y: 0.5 };
  const onMove = (e) => {
    pointer.x = e.clientX / Math.max(1, window.innerWidth);
    pointer.y = e.clientY / Math.max(1, window.innerHeight);
  };
  window.addEventListener("pointermove", onMove, { passive: true });

  const loc = {
    pos: gl.getAttribLocation(program, "a_pos"),
    uv: gl.getAttribLocation(program, "a_uv"),
    size: gl.getUniformLocation(program, "u_size"),
    center: gl.getUniformLocation(program, "u_center"),
    angle: gl.getUniformLocation(program, "u_angle"),
    pxScale: gl.getUniformLocation(program, "u_pxScale"),
    pxOffset: gl.getUniformLocation(program, "u_pxOffset"),
    parallax: gl.getUniformLocation(program, "u_parallax"),
    tex: gl.getUniformLocation(program, "u_tex"),
    tint: gl.getUniformLocation(program, "u_tint"),
    time: gl.getUniformLocation(program, "u_time"),
    effect: gl.getUniformLocation(program, "u_effect"),
    keyOn: gl.getUniformLocation(program, "u_keyOn"),
    keyColor: gl.getUniformLocation(program, "u_keyColor"),
    keyFuzz: gl.getUniformLocation(program, "u_keyFuzz"),
    keyAlpha: gl.getUniformLocation(program, "u_keyAlpha"),
    keyInvert: gl.getUniformLocation(program, "u_keyInvert"),
  };

  const state = { gl, program, buffer, items, manifest, raf: 0, pointer, onMove, lastDrawn: 0 };
  current = state;

  const resize = () => {
    const dpr = Math.min(window.devicePixelRatio || 1, 1.5);
    canvas.width = Math.max(1, Math.floor(window.innerWidth * dpr));
    canvas.height = Math.max(1, Math.floor(window.innerHeight * dpr));
    gl.viewport(0, 0, canvas.width, canvas.height);
  };
  resize();
  state.resize = resize;
  window.addEventListener("resize", resize);

  canvas.hidden = false;
  document.documentElement.classList.add("has-scene-background");

  const start = performance.now();
  const draw = (now) => {
    const cw = canvas.width;
    const ch = canvas.height;
    if (!cw || !ch) return;
    const view = fitCover(manifest.width, manifest.height, cw, ch);
    const { pxScale, pxOffset } = pixelTransform(view, cw, ch);
    const t = (now - start) / 1000;
    const cc = manifest.clearColor || [0, 0, 0];
    gl.clearColor(cc[0] || 0, cc[1] || 0, cc[2] || 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.enable(gl.BLEND);
    gl.useProgram(program);
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.enableVertexAttribArray(loc.pos);
    gl.vertexAttribPointer(loc.pos, 2, gl.FLOAT, false, 16, 0);
    gl.enableVertexAttribArray(loc.uv);
    gl.vertexAttribPointer(loc.uv, 2, gl.FLOAT, false, 16, 8);
    gl.uniform1i(loc.tex, 0);
    gl.uniform2f(loc.pxScale, pxScale[0], pxScale[1]);
    gl.uniform2f(loc.pxOffset, pxOffset[0], pxOffset[1]);

    for (const item of items) {
      const layer = item.layer;
      const shift = parallaxOffset(layer, view, pointer);
      const color = layer.color || [1, 1, 1];
      const brightness = Number(layer.brightness) || 1;
      const additive = /add/i.test(layer.blend || "");
      gl.blendFunc(gl.SRC_ALPHA, additive ? gl.ONE : gl.ONE_MINUS_SRC_ALPHA);
      gl.uniform2f(loc.size, layer.size[0], layer.size[1]);
      gl.uniform2f(loc.center, layer.origin[0], layer.origin[1]);
      gl.uniform1f(loc.angle, ((Number(layer.angle) || 0) * Math.PI) / 180);
      gl.uniform2f(loc.parallax, shift[0], shift[1]);
      gl.uniform4f(loc.tint, color[0] * brightness, color[1] * brightness, color[2] * brightness, layer.alpha ?? 1);
      gl.uniform1f(loc.time, t);
      gl.uniform1i(loc.effect, effectOf(layer));
      const key = layer.colorKey;
      gl.uniform1i(loc.keyOn, key ? 1 : 0);
      if (key) {
        const keyColor = key.color || [1, 1, 1];
        gl.uniform4f(loc.keyColor, keyColor[0], keyColor[1], keyColor[2], Number(key.tolerance) || 0);
        gl.uniform1f(loc.keyFuzz, Number(key.fuzziness) || 0);
        gl.uniform1f(loc.keyAlpha, Number(key.alpha) || 0);
        gl.uniform1i(loc.keyInvert, key.invert ? 1 : 0);
      }
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, item.tex);
      if (item.video && item.video.readyState >= 2) {
        // 视频贴图每帧重传（HAVE_CURRENT_DATA 起才有可上传的画面）。
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, item.video);
      }
      gl.drawArrays(gl.TRIANGLES, 0, 6);
    }
  };

  const frame = (now) => {
    if (current !== state) return;
    state.raf = requestAnimationFrame(frame);
    if (paused) return;
    if (now - state.lastDrawn < FRAME_INTERVAL) return;
    state.lastDrawn = now;
    draw(now);
  };
  state.frame = frame;
  // 先画一帧，避免首帧排队期间露出 canvas 的底色。
  draw(start);
  state.lastDrawn = start;
  if (!paused) state.raf = requestAnimationFrame(frame);
}

export function pauseSceneWallpaper() {
  paused = true;
  if (current) {
    cancelAnimationFrame(current.raf);
    current.raf = 0;
    for (const item of current.items) if (item.video) item.video.pause();
  }
}

export function resumeSceneWallpaper() {
  if (!current) return;
  paused = false;
  for (const item of current.items) if (item.video) item.video.play().catch(() => {});
  if (!current.raf) current.raf = requestAnimationFrame(current.frame);
}

export function disposeSceneWallpaper() {
  stop();
}
