// 默认应用精简窗：只呈现窗口 + 简化底部播放条，无侧边栏、无完整播放条。
// 播放会话与 Rust 引擎共享；视频画面沿用 video-window 的 surface 单消费者握手。
import { api, invoke, convertFileSrc } from "./api.js";
import { createVideoSurface } from "./video-surface.js";
import { VideoTransport } from "./video-transport.js";
import { initIcons, setIcon } from "./icons.js";
import { fmtTime } from "./ui.js";

const $ = (selector) => document.querySelector(selector);
const win = $("#launch-window");
const canvas = $("#lw-canvas");
const surface = createVideoSurface(canvas);
const SPEEDS = [0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4];
const currentWindow = () => window.__TAURI__.window.getCurrentWindow();
const isVideoPath = (path) =>
  /\.(mp4|m4v|webm|mkv|mov|avi|wmv|flv|f4v|ts|mts|m2ts|m2v|mpeg|mpg|vob|ogv|3gp|3g2|asf|rm|rmvb|divx|mxf)$/i.test(path || "");
const isSubtitlePath = (path) => /\.(srt|ass)$/i.test(path || "");

let mode = "audio";
let shown = false;
let audioState = null;
let audioAt = 0;
let transport = null;
let frame = 0;
let seeking = null;
let settings = {};
let lastCover = "";
const CHROME_IDLE_MS = 2800;
let idleTimer = 0;
let fullscreen = false;

initIcons();

// 禁用浏览器默认右键菜单（保存图像/另存为等）；视频详情菜单以后再做。
document.addEventListener("contextmenu", (event) => {
  event.preventDefault();
  event.stopPropagation();
}, true);
$("#lw-speed").replaceChildren(
  ...SPEEDS.map((value) => {
    const option = document.createElement("option");
    option.value = String(value);
    option.textContent = `${value}×`;
    return option;
  }),
);

function setStatus(text) {
  const node = $("#lw-status");
  if (node.textContent !== (text || "")) node.textContent = text || "";
}

/** 进入闲置态：收起视频周边（标题栏/底栏/中央键/标题条）。
 *  不再用 CSS 隐藏系统光标：WebView2 Runtime 152+ 的光标隐藏状态可能卡死
 *  （见 BROWSER_ARGS 的 HideCursorWhileTyping 说明），全屏覆盖整屏后表现为
 *  「鼠标消失/动不了」；光标保持可见，控件仍按闲置计时收起。 */
function enterChromeIdle() {
  if (!shown || mode !== "video") return;
  win.classList.add("chrome-idle");
}

/** 进入用户活动：展开视频周边（标题栏/底栏/中央键/标题条）并重置独立闲置计时器。 */
function wakeChrome() {
  if (!shown || mode !== "video") return;
  win.classList.remove("chrome-idle");
  clearTimeout(idleTimer);
  idleTimer = setTimeout(() => {
    idleTimer = 0;
    // 暂停或拖动进度时保持控件常驻，和常见播放器一致。
    if (shown && mode === "video" && transport && !transport.paused && !seeking) enterChromeIdle();
  }, CHROME_IDLE_MS);
}

/** 离开视频模式或窗口隐藏：清闲置计时器并恢复周边可见。 */
function stopChromeIdle() {
  clearTimeout(idleTimer);
  idleTimer = 0;
  win.classList.remove("chrome-idle");
}

/** 播放/暂停图标只在播放器内核确认状态后刷新（paintAudio / paintVideo 调用），
 *  点击处理不做乐观翻转，命令失败或延迟时图标不会先变再弹回。 */
function paintTransportIcons(playing, { toggleLabel, stageLabel } = {}) {
  const icon = playing ? "pause" : "play";
  const toggle = $("#lw-toggle");
  setIcon(toggle, icon, { silent: true });
  const toggleText = toggleLabel || (playing ? "暂停" : "播放");
  toggle.setAttribute("aria-label", toggleText);
  toggle.title = `${toggleText} (Space / K)`;
  const stage = $("#lw-stage-play");
  setIcon(stage, icon, { silent: true });
  const stageText = stageLabel || (playing ? "暂停" : "播放");
  stage.setAttribute("aria-label", stageText);
  stage.title = stageText;
}

function setMode(next) {
  mode = next;
  win.classList.toggle("is-video", next === "video");
  if (next === "video") wakeChrome();
  else stopChromeIdle();
}

function audioPosition() {
  if (!audioState) return 0;
  const base = Number(audioState.position_ms || 0) / 1000;
  return audioState.playing && !audioState.control_owner
    ? base + Math.max(0, (performance.now() - audioAt) / 1000)
    : base;
}

function paintAudio() {
  const state = audioState;
  const track = state?.track;
  const title = track?.title || "暂无播放";
  const sub = track ? [track.artist, track.album].filter(Boolean).join(" · ") : "通过文件关联打开音乐或视频";
  if ($("#lw-title").textContent !== title) $("#lw-title").textContent = title;
  if ($("#lw-sub").textContent !== sub) $("#lw-sub").textContent = sub;
  $("#lw-file").textContent = title;
  $("#lw-kind").textContent = "音频";

  const cover = track?.cover_path ? convertFileSrc(track.cover_path) : "";
  if (cover !== lastCover) {
    lastCover = cover;
    const img = $("#lw-cover-img");
    if (cover) {
      img.src = cover;
      img.hidden = false;
      $("#lw-cover-fallback").hidden = true;
    } else {
      img.hidden = true;
      img.removeAttribute("src");
      $("#lw-cover-fallback").hidden = false;
    }
  }
  const playing = Boolean(state?.playing) && !state?.control_owner;
  win.classList.toggle("playing", playing);
  paintTransportIcons(playing);
  $("#lw-state").textContent = track ? "临时播放，不写入音乐库" : "等待播放";

  const duration = Number(state?.duration_ms || 0) / 1000;
  const position = Math.min(duration || Infinity, audioPosition());
  paintProgress(position, duration);
  const volume = state ? Number(state.volume ?? settings.volume ?? 0.8) : Number(settings.volume ?? 0.8);
  const muted = state ? Boolean(state.muted) : Boolean(settings.muted);
  paintVolume(volume, muted);
}

function paintProgress(position, duration) {
  const pct = duration > 0 ? Math.min(100, Math.max(0, (position / duration) * 100)) : 0;
  $("#lw-fill").style.width = `${pct}%`;
  $("#lw-time").textContent = `${fmtTime(position * 1000)} / ${fmtTime(duration * 1000)}`;
  $("#lw-seek").setAttribute("aria-valuemax", String(Math.round(duration)));
  $("#lw-seek").setAttribute("aria-valuenow", String(Math.round(position)));
}

function paintVolume(volume, muted) {
  $("#lw-vol").value = String(Math.round(Math.max(0, Math.min(1, volume)) * 100));
  setIcon($("#lw-mute"), muted || volume <= 0 ? "mute" : "vol", { silent: true });
  $("#lw-mute").setAttribute("aria-label", muted ? "取消静音" : "静音");
}

function paintVideo() {
  const state = transport?.state;
  if (!state) return;
  const title = state.title || "视频";
  if ($("#lw-title").textContent !== title) $("#lw-title").textContent = title;
  if ($("#lw-video-title").textContent !== title) $("#lw-video-title").textContent = title;
  $("#lw-file").textContent = title;
  $("#lw-kind").textContent = "视频";

  const duration = transport.duration || 0;
  const position = seeking ?? transport.currentTime;
  paintProgress(position, duration);
  const playing = !transport.paused;
  win.classList.toggle("playing", playing);
  paintTransportIcons(playing, {
    toggleLabel: playing ? "暂停视频" : "播放视频",
  });
  const speeds = SPEEDS.map(String);
  const speed = String(transport.playbackRate);
  if (speeds.includes(speed)) $("#lw-speed").value = speed;
  paintVolume(transport.volume, transport.muted);
}

function reportSurface() {
  if (!transport) return;
  const rect = canvas.getBoundingClientRect();
  const scale = window.devicePixelRatio || 1;
  transport
    .command("surface", {
      width: Math.round(rect.width * scale),
      height: Math.round(rect.height * scale),
    })
    .catch(() => {});
}

function animate() {
  cancelAnimationFrame(frame);
  frame = requestAnimationFrame(() => {
    paintVideo();
    if (transport && shown) animate();
  });
}

function releaseVideo() {
  surface.stop();
  transport?.dispose();
  transport = null;
  seeking = null;
  cancelAnimationFrame(frame);
  frame = 0;
}

/** 精简窗接管视频 surface：主窗停自己的渲染循环，避免同一帧被拉两份。 */
async function attachVideo(snapshot = null) {
  let snap = snapshot;
  try {
    snap = snap || (await api.videoSnapshot());
  } catch (reason) {
    setStatus(String(reason?.message || reason));
    return;
  }
  if (!snap?.session) return;
  if (transport?.state.session === snap.session) {
    // 窗口隐藏后再显示（同一视频会话）：重新展开周边并启动闲置计时。
    setMode("video");
    reportSurface();
    wakeChrome();
    return;
  }
  setMode("video");
  releaseVideo();
  setStatus("");
  transport = new VideoTransport(
    snap,
    () => {},
    (preference) => api.patchSettings(preference).catch(() => {}),
    (reason) => setStatus(String(reason?.message || reason)),
    api.controlVideo,
  );
  surface.start(snap.session);
  reportSurface();
  paintVideo();
  wakeChrome();
  animate();
  await invoke("launch_window_video_ready").catch(() => {});
}

function suspend() {
  stopChromeIdle();
  releaseVideo();
  setStatus("");
}

async function handleFiles(paths) {
  for (const path of paths || []) {
    try {
      if (isSubtitlePath(path)) {
        if (transport) await transport.command("subtitle-file", path);
        continue;
      }
      if (isVideoPath(path)) {
        const title = path.split(/[\\/]/u).at(-1) || "视频";
        const snapshot = await api.openVideo({
          path,
          title,
          bound_id: null,
          start_ms: null,
          paused: false,
          generation: Date.now(),
        });
        setMode("video");
        if (shown) await attachVideo(snapshot);
        else transport = null;
      } else {
        setMode("audio");
        releaseVideo();
        await api.playPath(path);
      }
    } catch (reason) {
      setStatus(`无法打开：${String(reason?.message || reason)}`);
    }
  }
}

function togglePlay() {
  if (mode === "video" && transport) {
    (transport.paused ? transport.play() : transport.pause()).catch(() => {});
    return;
  }
  invoke("tray_action", { action: "toggle" }).catch(() => {});
}

function stepAudio(deltaMs) {
  const duration = Number(audioState?.duration_ms || 0);
  const target = Math.max(0, Math.min(duration || Infinity, audioPosition() * 1000 + deltaMs));
  api.seek(Math.round(target)).catch(() => {});
}

function stepVideo(deltaSeconds) {
  if (transport) transport.currentTime = (seeking ?? transport.currentTime) + deltaSeconds;
}

function stepVolume(delta) {
  const current = mode === "video" && transport
    ? transport.volume
    : Number(audioState?.volume ?? settings.volume ?? 0.8);
  const next = Math.max(0, Math.min(1, Math.round((current + delta) * 100) / 100));
  setVolume(next);
}

function setVolume(value) {
  const v = Math.max(0, Math.min(1, value));
  if (mode === "video" && transport) {
    transport.volume = v;
  } else {
    api.setVolume(v).catch(() => {});
    api.patchSettings({ volume: v, muted: false }).catch(() => {});
  }
}

function toggleMute() {
  if (mode === "video" && transport) {
    transport.muted = !transport.muted;
  } else {
    const muted = !(audioState?.muted ?? settings.muted);
    api.setMuted(muted).catch(() => {});
    api.patchSettings({ muted }).catch(() => {});
  }
}

function paintFullscreenButton() {
  const button = $("#lw-fullscreen");
  if (!button) return;
  setIcon(button, fullscreen ? "minimize" : "maximize", { silent: true });
  const label = fullscreen ? "退出全屏" : "全屏";
  button.title = `${label} (F)`;
  button.setAttribute("aria-label", label);
  win.classList.toggle("is-fullscreen", fullscreen);
  // 全屏态取消标题栏的原生拖拽：全屏里不应再触发移动窗口的原生拖拽循环。
  const drag = $(".lw-drag");
  if (drag) {
    if (fullscreen) drag.removeAttribute("data-tauri-drag-region");
    else drag.setAttribute("data-tauri-drag-region", "");
  }
}

function applyFullscreen(on) {
  fullscreen = Boolean(on);
  paintFullscreenButton();
  // 切换全屏会改变窗口尺寸：先显示一轮周边并重新计时。
  if (shown && mode === "video") wakeChrome();
}

/** 全屏由 Rust 侧把普通窗口铺满当前显示器并临时置顶实现，既不调原生 `setFullscreen`，
 *  也不走 WebView2 HTML 元素全屏——此前这两条系统全屏路径都会在几秒后让 WebView 失去焦点、
 *  停止派发指针事件（窗口化 / 内嵌播放均无此问题）。窗口态铺屏保留普通窗口的输入与焦点行为。
 *  Rust 进入前冻结窗口化几何，退出/隐藏时按冻结值还原并恢复置顶、可缩放。 */
async function toggleFullscreen() {
  try {
    const on = await invoke("launch_window_set_fullscreen", { on: !fullscreen });
    applyFullscreen(Boolean(on));
  } catch { /* 全屏命令失败时保持当前状态 */ }
}

function seekFromPointer(event) {
  const rect = event.currentTarget.getBoundingClientRect();
  const ratio = Math.max(0, Math.min(1, (event.clientX - rect.left) / Math.max(1, rect.width)));
  if (mode === "video" && transport) {
    transport.currentTime = ratio * (transport.duration || 0);
  } else {
    api.seek(Math.round(ratio * Number(audioState?.duration_ms || 0))).catch(() => {});
  }
}

function seekByKey(event) {
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
  event.preventDefault();
  event.stopPropagation();
  const delta = event.key === "ArrowRight" ? 5 : -5;
  if (mode === "video") stepVideo(delta);
  else stepAudio(delta * 1000);
}

// ---- 控件 ----
$("#lw-open-main").addEventListener("click", () => invoke("launch_window_open_main").catch(() => {}));
$("#lw-min").addEventListener("click", () => currentWindow().minimize().catch(() => {}));
$("#lw-max").addEventListener("click", () => currentWindow().toggleMaximize().catch(() => {}));
// 关闭即退出：默认应用场景没有可见主窗，后台不该留一个继续出声的进程。
$("#lw-close").addEventListener("click", () => api.closeLaunchWindow().catch(() => {}));
$("#lw-toggle").addEventListener("click", togglePlay);
$("#lw-stage-play").addEventListener("click", togglePlay);
$("#lw-prev").addEventListener("click", () => invoke("tray_action", { action: "prev" }).catch(() => {}));
$("#lw-next").addEventListener("click", () => invoke("tray_action", { action: "next" }).catch(() => {}));
$("#lw-mute").addEventListener("click", toggleMute);
$("#lw-vol").addEventListener("input", (event) => setVolume(Number(event.target.value) / 100));
$("#lw-speed").addEventListener("change", (event) => {
  if (transport) transport.playbackRate = Number(event.target.value);
});
$("#lw-fullscreen").addEventListener("click", toggleFullscreen);
$("#lw-seek").addEventListener("click", seekFromPointer);
$("#lw-seek").addEventListener("keydown", seekByKey);

document.addEventListener("keydown", (event) => {
  const key = event.key.toLowerCase();
  if (event.defaultPrevented || event.target.matches("input,select,textarea")) return;
  if (event.code === "Space" || key === "k") { event.preventDefault(); togglePlay(); }
  else if (event.ctrlKey && event.key === "ArrowLeft") { event.preventDefault(); invoke("tray_action", { action: "prev" }).catch(() => {}); }
  else if (event.ctrlKey && event.key === "ArrowRight") { event.preventDefault(); invoke("tray_action", { action: "next" }).catch(() => {}); }
  else if (!event.ctrlKey && event.key === "ArrowLeft") { event.preventDefault(); mode === "video" ? stepVideo(-5) : stepAudio(-5000); }
  else if (!event.ctrlKey && event.key === "ArrowRight") { event.preventDefault(); mode === "video" ? stepVideo(5) : stepAudio(5000); }
  else if (event.key === "ArrowUp") { event.preventDefault(); stepVolume(0.05); }
  else if (event.key === "ArrowDown") { event.preventDefault(); stepVolume(-0.05); }
  else if (key === "m") { event.preventDefault(); toggleMute(); }
  else if (key === "f") { event.preventDefault(); toggleFullscreen(); }
  else if (event.key === "Escape" && fullscreen) {
    event.preventDefault();
    toggleFullscreen();
  }
});

// 视频模式的周边显隐由独立闲置计时器驱动：任何指针/滚轮/键盘活动都重新展开并重新计时。
// 指针类监听走 document 捕获阶段：子元素 stopPropagation 也不会吞掉唤醒；
// 键盘/焦点仍挂 window 兜底（全屏里焦点可能停在 body 或控件上）。
function notePointer() {
  wakeChrome();
}
for (const type of [
  "pointermove",
  "pointerrawupdate",
  "mousemove",
  "pointerdown",
  "mousedown",
  "wheel",
  "touchstart",
]) {
  document.addEventListener(type, notePointer, { capture: true, passive: true });
}
for (const type of ["keydown", "focus"]) {
  window.addEventListener(type, wakeChrome, { passive: true });
}

// 窗口缩放时重报 surface 尺寸，视频保持 16:9 不拉伸。
new ResizeObserver(() => reportSurface()).observe(canvas);

// ---- 握手与启动 ----
async function onShown(payload = {}) {
  shown = true;
  // Rust 每次隐藏/退出全屏都会还原窗口化几何；这里把按钮与状态对齐回窗口态。
  applyFullscreen(false);
  // 预创建窗的页面加载可能早于 setup 转存文件，show 时再取一次兜底。
  const files = await api.takeLaunchFiles().catch(() => []);
  if (files?.length) await handleFiles(files);
  try {
    const snapshot = await api.videoSnapshot();
    if (snapshot?.session) {
      await attachVideo(snapshot);
      return;
    }
  } catch { /* 当前没有视频会话 */ }
  setMode("audio");
  paintAudio();
  if (payload?.kind === "video" && !transport) setStatus("等待打开视频");
}

async function boot() {
  const listen = window.__TAURI__.event.listen;
  listen("player-state", (event) => {
    audioState = event.payload;
    audioAt = performance.now();
    if (mode === "audio") paintAudio();
  });
  listen("video-snapshot", (event) => transport?.accept(event.payload));
  listen("launch-window-shown", (event) => { onShown(event.payload || {}).catch(() => {}); });
  listen("launch-window-hidden", () => { shown = false; applyFullscreen(false); suspend(); });
  listen("launch-window-files", (event) => { handleFiles(event.payload).catch(() => {}); });
  listen("settings-updated", (event) => {
    if (event.payload?.settings) {
      settings = event.payload.settings;
      document.documentElement.dataset.theme = settings.theme === "light" ? "light" : "dark";
      if (mode === "audio") paintAudio();
    }
  });
  try {
    settings = await api.getSettings();
    document.documentElement.dataset.theme = settings.theme === "light" ? "light" : "dark";
  } catch { /* 沿用默认深色 */ }
  audioState = await api.getPlayerState().catch(() => null);
  audioAt = performance.now();
  paintAudio();
  const files = await api.takeLaunchFiles().catch(() => []);
  if (files?.length) await handleFiles(files);
  let visible = false;
  try { visible = await currentWindow().isVisible(); } catch { /* 按隐藏处理 */ }
  if (visible) await onShown({});
}

window.addEventListener("pagehide", () => {
  clearTimeout(idleTimer);
  cancelAnimationFrame(frame);
  surface.dispose();
});

void boot().catch((error) => setStatus(String(error?.message || error)));
