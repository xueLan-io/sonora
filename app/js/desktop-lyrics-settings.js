import { initIcons } from "./icons.js";
import { initThemedControls } from "./themed-controls.js";
import { applyLyricStyle, lyricStyleDefaults, lyricPalettes } from "./desktop-lyrics-style.js";

const $ = id => document.getElementById(id);
const invoke = window.__TAURI__.core.invoke;
const currentWindow = window.__TAURI__.window.getCurrentWindow();
let settings, player, lyrics, alive = true, timer, writes = Promise.resolve(), pending = 0, lyricRevision = 0;
const disposers = [];
const fail = error => { $("style-status").textContent = error?.message || String(error); $("style-status").dataset.error = "true"; };
function queue(task) {
  pending++;
  $("style-status").textContent = "正在保存…";
  $("style-status").dataset.error = "false";
  writes = writes.catch(() => {}).then(task).then(() => {
    $("style-status").textContent = "已保存";
  }).catch(error => { fail(error); throw error; }).finally(() => { pending--; });
  writes.catch(() => {});
  return writes;
}
function patch(changes) {
  settings.desktop_lyrics = { ...settings.desktop_lyrics, ...changes };
  paint();
  return queue(async () => {
    await invoke("set_desktop_lyrics", { patch: changes });
  });
}
function setting(changes) {
  Object.assign(settings, changes); paint();
  return queue(() => invoke("patch_settings", { patch: changes }));
}
function setValue(id, value) { if (document.activeElement !== $(id)) $(id).value = value; }
function paint() {
  if (!settings) return;
  const c = { ...lyricStyleDefaults, ...settings.desktop_lyrics };
  applyLyricStyle($("style-preview-line"), c);
  applyLyricStyle($("style-preview-translation"), c);
  const light = settings.theme === "light" || (settings.theme === "system" && matchMedia("(prefers-color-scheme: light)").matches);
  document.documentElement.dataset.theme = light ? "light" : "dark";
  setValue("style-layout", c.layout);
  setValue("style-font", c.layout === "vertical" ? c.vertical_font_size : c.font_size);
  $("style-font-value").textContent = $("style-font").value;
  $("style-width").min = c.layout === "vertical" ? 220 : 320;
  $("style-width").max = c.layout === "vertical" ? 900 : 1600;
  setValue("style-width", c.layout === "vertical" ? c.vertical_width : c.width);
  $("style-width-value").textContent = Math.round(Number($("style-width").value));
  $("style-bilingual").checked = settings.lyric_mode === "bilingual";
  // 没有译文时禁用“显示翻译”，避免点了没反应。
  $("style-bilingual").disabled = !lyrics?.translations?.length;
  $("style-bilingual").title = lyrics?.translations?.length ? "" : "当前歌词没有译文，可在主窗歌词设置中下载其他版本";
  setValue("style-color-mode", c.color_mode);
  setValue("style-angle", c.gradient_angle);
  c.sung_colors.forEach((color, i) => { setValue(`style-sung-${i}`, color); $("style-sung-" + i).disabled = c.color_mode === "solid" && i > 0; });
  setValue("style-unsung", c.unsung_color); setValue("style-translation", c.translation_color); setValue("style-outline", c.outline_color);
  // 翻译跟随已唱渐变（默认开）：预览与歌词窗同步切换覆盖层，自定义纯色在此模式下置灰。
  const translationFollow = c.translation_follow !== false;
  document.body.classList.toggle("translation-follow", translationFollow);
  $("style-translation-follow").checked = translationFollow;
  $("style-translation").disabled = translationFollow;
  setValue("style-outline-width", c.outline_width); $("style-outline-value").textContent = c.outline_width;
  $("style-shadow").checked = c.shadow;
  $("style-locked").checked = c.locked;
  $("style-through").checked = c.click_through;
  $("style-angle").disabled = c.color_mode === "solid";
  for (const [i, button] of [...$("style-palettes").children].entries()) button.setAttribute("aria-pressed", String(c.color_mode === "gradient" && c.sung_colors.every((color, j) => color.toLowerCase() === lyricPalettes[i].colors[j].toLowerCase())));
  const volume = Math.round((player?.muted ? 0 : player?.volume ?? settings.volume) * 100);
  setValue("style-volume", volume); $("style-volume-value").textContent = `${$("style-volume").value}%`;
  const delay = (lyrics?.user_delay_ms || 0) / 1000;
  $("style-offset").textContent = `${delay > 0 ? "+" : ""}${delay.toFixed(1)} 秒`;
  for (const id of ["style-earlier", "style-offset", "style-later"]) $(id).disabled = !lyrics;
  $("style-recovery").textContent = `${settings.global_shortcuts?.lyrics || "Ctrl+Alt+L"} 解除穿透和位置锁定，也可从托盘菜单恢复。锁定位置后仍可点击工具条解锁。`;
}
initIcons();
initThemedControls();
const close = async () => { await writes.catch(() => {}); await currentWindow.close(); };
$("style-close").onclick = () => close().catch(fail);
document.querySelector(".style-heading").addEventListener("pointerdown", event => { if (!event.target.closest("button")) currentWindow.startDragging().catch(fail); });
document.addEventListener("keydown", event => { if (event.key === "Escape") close().catch(fail); });
$("style-layout").onchange = () => patch({ layout: $("style-layout").value });
$("style-bilingual").onchange = () => setting({ lyric_mode: $("style-bilingual").checked ? "bilingual" : "original" });
$("style-font").oninput = () => { $("style-font-value").textContent = $("style-font").value; };
$("style-font").onchange = () => patch({ [settings.desktop_lyrics.layout === "vertical" ? "vertical_font_size" : "font_size"]: Number($("style-font").value) });
$("style-width").oninput = () => { $("style-width-value").textContent = $("style-width").value; };
$("style-width").onchange = () => patch({ [settings.desktop_lyrics.layout === "vertical" ? "vertical_width" : "width"]: Number($("style-width").value) });
for (const [id, key] of [["style-color-mode", "color_mode"], ["style-unsung", "unsung_color"], ["style-translation", "translation_color"], ["style-outline", "outline_color"]]) $(id).onchange = () => patch({ [key]: $(id).value });
$("style-translation-follow").onchange = () => patch({ translation_follow: $("style-translation-follow").checked });
for (let i = 0; i < 3; i++) $("style-sung-" + i).onchange = () => { const colors = [...settings.desktop_lyrics.sung_colors]; colors[i] = $("style-sung-" + i).value; patch({ sung_colors: colors }); };
for (const id of ["style-unsung", "style-translation", "style-outline", "style-sung-0", "style-sung-1", "style-sung-2"]) $(id).addEventListener("input", () => {
  const preview = { ...settings.desktop_lyrics, sung_colors: [0, 1, 2].map(i => $("style-sung-" + i).value), unsung_color: $("style-unsung").value, translation_color: $("style-translation").value, outline_color: $("style-outline").value };
  applyLyricStyle($("style-preview-line"), preview); applyLyricStyle($("style-preview-translation"), preview);
});
$("style-angle").onchange = () => patch({ gradient_angle: Number($("style-angle").value) });
$("style-outline-width").oninput = () => { $("style-outline-value").textContent = $("style-outline-width").value; applyLyricStyle($("style-preview-line"), { ...settings.desktop_lyrics, outline_width: Number($("style-outline-width").value) }); };
$("style-outline-width").onchange = () => patch({ outline_width: Number($("style-outline-width").value) });
for (const [id, key] of [["style-shadow", "shadow"], ["style-locked", "locked"], ["style-through", "click_through"]]) $(id).onchange = () => patch({ [key]: $(id).checked });
$("style-volume").oninput = () => { $("style-volume-value").textContent = `${$("style-volume").value}%`; };
$("style-volume").onchange = () => queue(async () => {
  const volume = Number($("style-volume").value) / 100;
  await invoke("set_volume", { volume }); await invoke("set_muted", { muted: false });
  await invoke("patch_settings", { patch: { volume, muted: false } });
});
for (const [id, delta] of [["style-earlier", -100], ["style-later", 100], ["style-offset", null]]) $(id).onclick = () => {
  const track = player?.track?.id;
  if (!track) return;
  queue(async () => { const loaded = await invoke(delta === null ? "set_lyrics_delay" : "adjust_lyrics_delay", delta === null ? { id: track, delayMs: 0 } : { id: track, delta }); if (track === player?.track?.id) { lyrics = loaded; paint(); } });
};
$("style-reset").onclick = () => patch({ ...lyricStyleDefaults });
lyricPalettes.forEach(palette => {
  const button = document.createElement("button"); button.className = "palette"; button.title = palette.name; button.setAttribute("aria-label", palette.name); button.setAttribute("aria-pressed", "false"); button.style.background = `linear-gradient(90deg,${palette.colors.join(",")})`;
  button.onclick = () => patch({ color_mode: "gradient", sung_colors: palette.colors }); $("style-palettes").append(button);
});
async function refresh() {
  // 窗口隐藏（歌词窗关闭/样式面板收起后常驻后台）时跳过整轮 IPC 与重绘。
  if (document.hidden) { if (alive) timer = setTimeout(refresh, 2000); return; }
  try {
    const [config, next] = await Promise.all([invoke("get_settings"), invoke("get_player_state")]);
    if (!alive) return;
    if (!pending) settings = config;
    if (next.track?.id !== player?.track?.id) {
      lyrics = null;
      const id = next.track?.id, version = ++lyricRevision;
      if (id) invoke("get_lyrics", { id }).then(loaded => { if (alive && version === lyricRevision) { lyrics = loaded; paint(); } }).catch(fail);
    }
    player = next; paint();
  } catch (error) { fail(error); }
  if (alive) timer = setTimeout(refresh, 800);
}
for (const name of ["settings-updated", "lyrics-changed"]) window.__TAURI__.event.listen(name, event => {
  if (name === "settings-updated" && !pending) { settings = event.payload.settings; paint(); }
  if (name === "lyrics-changed" && event.payload === player?.track?.id) { const id = event.payload; invoke("get_lyrics", { id }).then(loaded => { if (id === player?.track?.id) { lyrics = loaded; paint(); } }).catch(fail); }
}).then(dispose => { if (alive) disposers.push(dispose); else dispose(); }).catch(fail);
window.addEventListener("pagehide", () => { alive = false; clearTimeout(timer); disposers.forEach(dispose => dispose()); });
refresh();
