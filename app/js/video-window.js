// 视频独立小窗：只做"显示 + 最小控制"，播放会话和音频始终在 Rust 引擎里，
// 所以收回主窗不需要重新加载，位置/暂停/字幕/倍速都还在。
//
// 生命周期（与 Rust 侧预创建配套）：窗口在应用启动时就建好并隐藏，本页随之常驻。
// 没有会话时进入待命（只显示"等待播放视频"），绝不自动关窗——自动关窗会让
// "预创建 + show/hide" 退化回"每次重建 WebView2"，那正是卡死的来源。
// 收到 video-window-shown 才开始握手：取 snapshot → 启动 surface → video_window_ready。
import { api, invoke } from "./api.js";
import { createVideoSurface } from "./video-surface.js";
import { VideoTransport } from "./video-transport.js";
import { initIcons, setIcon } from "./icons.js";
import { fmtTime } from "./ui.js";

const $ = (selector) => document.querySelector(selector);
const stage = $("#vw");
const canvas = $("#vw-canvas");
const surface = createVideoSurface(canvas);
const SPEEDS = [0.5, 0.75, 1, 1.25, 1.5, 2, 3, 4];

let transport = null;
let pinned = true;
let frame = 0;
let idleTimer = 0;
let seeking = null;
let standby = true;
let last = { percent: -1, time: "", status: "", paused: null, volume: -1, speed: "" };

initIcons();

// 禁用浏览器默认右键菜单（保存图像/另存为等）；视频详情菜单以后再做。
document.addEventListener("contextmenu", (event) => {
  event.preventDefault();
  event.stopPropagation();
}, true);
$("#vw-speed").replaceChildren(
  ...SPEEDS.map((value) => {
    const option = document.createElement("option");
    option.value = String(value);
    option.textContent = `${value}×`;
    return option;
  }),
);

function setStatus(text) {
  if (text === last.status) return;
  last.status = text;
  $("#vw-status").textContent = text;
}

function resetView() {
  last = { percent: -1, time: "", status: "", paused: null, volume: -1, speed: "" };
  $("#vw-title").textContent = "MV";
  $("#vw-fill").style.width = "0%";
  $("#vw-thumb").style.left = "0%";
  $("#vw-time").textContent = "0:00 / 0:00";
  $("#vw-seek").setAttribute("aria-valuenow", "0");
  $("#vw-seek").setAttribute("aria-valuemax", "0");
  $("#vw-seek").setAttribute("aria-valuetext", "0:00 / 0:00");
  stage.classList.remove("vw-paused");
}

/** 待命：窗口在，但没有可播的会话。保留拖动/收回按钮，收起传输控件。 */
function enterStandby(message = "等待播放视频") {
  standby = true;
  surface.stop();
  transport?.dispose();
  transport = null;
  cancelAnimationFrame(frame);
  frame = 0;
  seeking = null;
  $("#vw-speed").disabled = true;
  resetView();
  stage.classList.add("vw-standby");
  setStatus(message);
}

function paint() {
  if (!transport) return;
  const state = transport.state;
  const title = state.title || "MV";
  if ($("#vw-title").textContent !== title) $("#vw-title").textContent = title;

  const duration = transport.duration || 0;
  const position = seeking ?? transport.currentTime;
  const percent = duration > 0 ? Math.min(100, (position / duration) * 100) : 0;
  if (Math.abs(percent - last.percent) > 0.05) {
    last.percent = percent;
    $("#vw-fill").style.width = `${percent}%`;
    $("#vw-thumb").style.left = `${percent}%`;
  }
  const time = `${fmtTime(position * 1000)} / ${fmtTime(duration * 1000)}`;
  if (time !== last.time) {
    last.time = time;
    $("#vw-time").textContent = time;
    $("#vw-seek").setAttribute("aria-valuemax", String(Math.round(duration)));
    $("#vw-seek").setAttribute("aria-valuenow", String(Math.round(position)));
    $("#vw-seek").setAttribute("aria-valuetext", time);
  }

  if (transport.paused !== last.paused) {
    last.paused = transport.paused;
    setIcon($("#vw-toggle"), transport.paused ? "play" : "pause");
    const label = transport.paused ? "播放" : "暂停";
    $("#vw-toggle").title = label;
    $("#vw-toggle").setAttribute("aria-label", label);
    stage.classList.toggle("vw-paused", transport.paused);
    // 暂停时始终留着控制条，不然键盘暂停后鼠标一动才看得见。
    if (transport.paused) stage.classList.remove("idle");
  }
  // 暂停/播完就停掉拉帧循环：画面停在最后一帧，不再每帧空拉一次。
  if (transport.paused || transport.ended) surface.pause(); else surface.resume();

  const level = state.muted ? 0 : state.volume;
  const volume = $("#vw-volume");
  if (document.activeElement !== volume && Math.abs(level - last.volume) > 0.001) {
    last.volume = level;
    volume.value = String(level);
    volume.style.setProperty("--fill", `${Math.round(level * 100)}%`);
  }
  const speed = String(state.speed || 1);
  if (document.activeElement !== $("#vw-speed") && speed !== last.speed) {
    last.speed = speed;
    $("#vw-speed").value = speed;
  }

  setStatus(
    state.error ||
      (!state.ready ? "正在打开视频…" : state.seeking ? "正在定位…" : state.ended ? "播放结束" : ""),
  );
}

function animate() {
  paint();
  frame = requestAnimationFrame(animate);
}

function reportSurface() {
  if (!transport) return;
  const box = canvas.getBoundingClientRect();
  if (box.width < 2 || box.height < 2) return;
  transport
    .command("surface", {
      width: Math.round(Math.min(1920, box.width * devicePixelRatio)),
      height: Math.round(Math.min(1080, box.height * devicePixelRatio)),
    })
    .catch(() => {});
}

// ---- 控件 ----
$("#vw-toggle").addEventListener("click", () => {
  if (!transport) return;
  (transport.paused ? transport.play() : transport.pause()).catch(() => {});
});
$("#vw-pin").addEventListener("click", () => {
  pinned = !pinned;
  const button = $("#vw-pin");
  button.setAttribute("aria-pressed", String(pinned));
  button.title = pinned ? "取消置顶" : "置顶小窗";
  button.setAttribute("aria-label", button.title);
  window.__TAURI__.window.getCurrentWindow().setAlwaysOnTop(pinned).catch(() => {});
});
$("#vw-return").addEventListener("click", () => invoke("return_video_window").catch(() => {}));
$("#vw-volume").addEventListener("input", (event) => {
  if (!transport) return;
  const value = Number(event.target.value);
  transport.volume = value;
  if (value > 0 && transport.muted) transport.muted = false;
  last.volume = -1;
});
$("#vw-speed").addEventListener("change", (event) => {
  if (transport) transport.playbackRate = Number(event.target.value);
});

const seek = $("#vw-seek");
const seekFrom = (clientX) => {
  const box = seek.getBoundingClientRect();
  const duration = transport?.duration || 0;
  return Math.max(0, Math.min(1, (clientX - box.left) / Math.max(1, box.width))) * duration;
};
seek.addEventListener("pointerdown", (event) => {
  if (!transport?.duration || event.button !== 0) return;
  event.preventDefault();
  seeking = seekFrom(event.clientX);
  seek.setPointerCapture(event.pointerId);
  paint();
});
seek.addEventListener("pointermove", (event) => {
  if (seeking === null || !seek.hasPointerCapture(event.pointerId)) return;
  seeking = seekFrom(event.clientX);
  paint();
});
seek.addEventListener("pointerup", (event) => {
  if (seeking === null) return;
  const target = seekFrom(event.clientX);
  seeking = null;
  seek.releasePointerCapture(event.pointerId);
  if (transport) transport.currentTime = target;
  paint();
});
seek.addEventListener("pointercancel", () => {
  seeking = null;
  paint();
});

let clickTimer = 0;
canvas.addEventListener("click", () => {
  clearTimeout(clickTimer);
  clickTimer = setTimeout(() => {
    if (!transport) return;
    (transport.paused ? transport.play() : transport.pause()).catch(() => {});
  }, 180);
});
canvas.addEventListener("dblclick", () => clearTimeout(clickTimer));

document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    event.preventDefault();
    invoke("return_video_window").catch(() => {});
    return;
  }
  if (event.target.closest?.("input,select")) return;
  if (!transport) return;
  if (event.key === " " || event.key.toLowerCase() === "k") {
    event.preventDefault();
    (transport.paused ? transport.play() : transport.pause()).catch(() => {});
  }
  if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
    event.preventDefault();
    transport.currentTime = transport.currentTime + (event.key === "ArrowRight" ? 5 : -5);
  }
});

// 播放中自动隐藏控制条（鼠标静止 2.2 秒）。
function wake() {
  stage.classList.remove("idle");
  clearTimeout(idleTimer);
  idleTimer = setTimeout(() => {
    if (transport && !transport.paused && !seeking) stage.classList.add("idle");
  }, 2200);
}
document.addEventListener("pointermove", wake);
document.addEventListener("focusin", wake);

// 窗口尺寸变了要重报 surface 尺寸（Rust 侧按这个尺寸做 fit），
// 否则画面会被直接拉伸。主窗在小窗存在时不再上报，避免两边抢。
new ResizeObserver(() => reportSurface()).observe(canvas);

// ---- 握手与待命 ----
/** 小窗被真正显示出来（或页面加载时已经是可见状态）才接管画面。 */
async function attach() {
  let snapshot = null;
  try {
    snapshot = await api.videoSnapshot();
  } catch (reason) {
    enterStandby(String(reason?.message || reason));
    return;
  }
  if (!snapshot?.session) { enterStandby("等待播放视频"); return; }
  if (transport?.state.session === snapshot.session && !standby) return;
  standby = false;
  stage.classList.remove("vw-standby");
  $("#vw-speed").disabled = false;
  transport?.dispose();
  transport = new VideoTransport(
    snapshot,
    paint,
    () => {},
    (reason) => setStatus(String(reason?.message || reason)),
    api.controlVideo,
  );
  surface.start(snapshot.session);
  reportSurface();
  paint();
  cancelAnimationFrame(frame);
  frame = requestAnimationFrame(animate);
  // 握手：主窗只有收到这个事件才会停掉自己的渲染循环，避免同一帧被拉两份。
  await invoke("video_window_ready").catch(() => {});
}

/** 窗口隐藏：停掉 rAF/拉帧并回到待命，下次 show 重新握手。 */
function suspend() {
  enterStandby("等待播放视频");
  stage.classList.remove("idle");
}

async function boot() {
  // 先挂监听再判断可见性：预创建的小窗在启动时是隐藏的，
  // 若"显示"事件早于监听注册就会漏掉整次握手。
  window.__TAURI__.event.listen("video-snapshot", (event) => transport?.accept(event.payload));
  window.__TAURI__.event.listen("video-window-shown", () => { attach().catch(() => {}); });
  window.__TAURI__.event.listen("video-window-hidden", suspend);
  enterStandby();
  let visible = false;
  try {
    visible = await window.__TAURI__.window.getCurrentWindow().isVisible();
  } catch { /* 取不到可见性就按隐藏处理，等 video-window-shown */ }
  if (visible) await attach();
}

window.addEventListener("pagehide", () => {
  cancelAnimationFrame(frame);
  clearTimeout(idleTimer);
  clearTimeout(clickTimer);
  surface.dispose();
});

boot();

