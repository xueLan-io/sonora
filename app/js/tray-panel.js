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

let blurTimer;
// 失焦收起留 180ms 余量（右键托盘时焦点会先跳走）；定时器可能是上一次打开
// 残留的，所以到点先复核焦点，重新唤起就不再收——否则面板会"闪一下就没了"。
const scheduleHide = () => {
  clearTimeout(blurTimer);
  blurTimer = setTimeout(() => {
    blurTimer = undefined;
    if (document.hasFocus()) return;
    hide();
  }, 180);
};
window.addEventListener("blur", scheduleHide);
window.addEventListener("focus", () => { clearTimeout(blurTimer); blurTimer = undefined; });
window.addEventListener("keydown", (event) => {
  if (event.key === "Escape") { event.preventDefault(); clearTimeout(blurTimer); blurTimer = undefined; hide(); }
});
