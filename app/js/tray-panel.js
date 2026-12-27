import { initIcons, setIcon } from "./icons.js";

const invoke = window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);
const hide = () => invoke("hide_tray_panel").catch(() => {});
initIcons();

const paint = (state = {}) => {
  const track = state.track;
  const title = track?.title || "暂无播放";
  const artist = track ? track.artist || "未知歌手" : "右键托盘图标打开";
  const label = $("tp-title");
  label.textContent = title;
  label.title = track ? `${title} · ${artist}` : title;
  const credit = $("tp-artist");
  credit.textContent = artist;
  credit.title = artist;
  const enabled = !state.control_owner && (!!state.track || !!state.queue?.length);
  for (const id of ["tp-prev", "tp-toggle", "tp-next"]) $(id).disabled = !enabled;
  setIcon($("tp-toggle"), state.playing ? "pause" : "play", { silent: true });
  $("tp-toggle").title = state.playing ? "暂停" : "播放";
  $("tp-toggle").setAttribute("aria-label", state.playing ? "暂停" : "播放");
};
invoke("get_player_state").then(paint).catch(() => {});
window.__TAURI__.event
  .listen("player-state", (event) => paint(event.payload))
  .catch(() => {});

const act = async (task) => {
  try { await task(); } catch { /* the panel closes regardless */ }
  hide();
};
const action = (name) => () => act(() => invoke("tray_action", { action: name }));
$("tp-prev").addEventListener("click", action("prev"));
$("tp-toggle").addEventListener("click", action("toggle"));
$("tp-next").addEventListener("click", action("next"));
$("tp-show").addEventListener("click", () => act(() => invoke("show_main_window")));
$("tp-lyrics").addEventListener("click", () => act(() => invoke("tray_recover_lyrics")));
$("tp-exit").addEventListener("click", () => act(() => invoke("exit_app")));

let blurTimer, armedUntil = 0;
// 重新唤起时先撤掉上一轮残留的 blur 定时器：WebView2 挂起会冻结 JS 计时器，
// 恢复后旧定时器立刻带着过期上下文醒来，而 set_focus 还没落到页面，
// document.hasFocus() 仍是 false —— 这就是右键偶发"打开后立马闪关"。
// 焦点落定前给一段免收起窗口，期间连新的 blur 也不排队。
const arm = () => { clearTimeout(blurTimer); blurTimer = undefined; armedUntil = performance.now() + 400; };
const scheduleHide = () => {
  clearTimeout(blurTimer);
  blurTimer = undefined;
  if (performance.now() < armedUntil) return;
  blurTimer = setTimeout(() => {
    blurTimer = undefined;
    if (document.hasFocus() || performance.now() < armedUntil) return;
    hide();
  }, 180);
};
window.addEventListener("blur", scheduleHide);
window.addEventListener("focus", arm);
// 面板宿主窗口由隐藏转可见时，visibilitychange 早于焦点事件到达。
document.addEventListener("visibilitychange", () => { if (!document.hidden) arm(); });
window.__TAURI__.event.listen("tray-panel-shown", arm).catch(() => {});
window.addEventListener("keydown", (event) => {
  if (event.key === "Escape") { event.preventDefault(); clearTimeout(blurTimer); blurTimer = undefined; armedUntil = 0; hide(); }
});
