import { lyricPosition, lyricSeek, lineTiming, nextWordBoundary, wordProgress } from "./lyric-timing.js";
import { lyricDisplay } from "./lyric-data.js";
import { initIcons, setIcon } from "./icons.js";
import { createPlayerSync } from "./player-sync.js";
import { createPlaybackClock } from "./playback-clock.js";
import { applyLyricStyle } from "./desktop-lyrics-style.js";
import { arrive } from "./motion.js";

const invoke = window.__TAURI__.core.invoke;
const $ = id => document.getElementById(id);
let state, settings, lyrics, trackId, revision = 0, lyricKey = "", active = -2;
// 全屏前台（游戏/演示）时进入游戏模式：关阴影滤镜、保持变化感知自绘，见 setGameFullscreen。
let gameFullscreen = false;
let frame = 0, slowFrame, words = [], timing, alive = true, timer, settingsTimer, unlistenGame;
// 上次渲染的歌词时间轴位置与“是否有字正在填充”——变化感知调度的依据。
let lastTime = 0, lastChanging = false, lastProgress = [];
let writes = Promise.resolve();
let hovered = false, keyboard = false;
let lastStyle = "";
const presentationClock = createPlaybackClock();
let paintedLine = "";
// “降低桌面歌词刷新率”与“逐字渐变”开关：节流 rAF 循环或退化为整行渲染。
const lowRefresh = () => !!settings?.desktop_lyrics?.low_refresh;
const wordGradient = () => settings?.desktop_lyrics?.word_gradient !== false;
const wordMode = () => (wordGradient() ? settings?.word_mode || "auto" : "line");
function paintFocus() {
  // 穿透状态下由 Rust 侧光标轮询（desktop-lyrics-wake）接管显隐：指针落在工具条
  // 上时窗口临时恢复事件接收并发出 inside=true，离开时发出 inside=false；
  // 非穿透时沿用 pointerenter/leave。歌词文本区在穿透下保持不可交互。
  const onlyLyrics = !(hovered || keyboard);
  document.body.classList.toggle("lyrics-only", onlyLyrics);
  for (const id of ["desktop-tools", "desktop-resize"])
    $(id).inert = onlyLyrics;
}
window.addEventListener("blur", () => { keyboard = false; paintFocus(); });
document.documentElement.addEventListener("pointerenter", () => { hovered = true; paintFocus(); });
document.documentElement.addEventListener("pointerleave", () => { hovered = false; keyboard = false; paintFocus(); });
// 错误横幅按通道记账：state/settings/lyrics 各通道恢复送达时只清自己留下的
// 横幅。此前只有工具栏操作成功才隐藏——一次瞬时超时就永久糊在窗口上，而
// 关闭重开只是隐藏+挂起（不销毁 WebView），横幅原样带回。
let bannerChannel = "";
const showBanner = (message, channel) => { bannerChannel = channel; $("desktop-error").textContent = message; $("desktop-error").hidden = false; };
const fail = error => showBanner(error?.message || String(error), "misc");
const failSync = error => showBanner(error?.message || String(error), "state");
const failSettings = error => showBanner(error?.message || String(error), "settings");
const failLyrics = error => showBanner(error?.message || String(error), "lyrics");
const clearBanner = channel => { if (bannerChannel === channel) { bannerChannel = ""; $("desktop-error").hidden = true; } };
const act = async task => { try { await task(); bannerChannel = ""; $("desktop-error").hidden = true; } catch (error) { fail(error); } };
function patch(changes) {
  const operation = writes.catch(() => {}).then(async () => {
    const saved = await invoke("set_desktop_lyrics", { patch: changes });
    if (settings) settings.desktop_lyrics = saved;
    paintSettings();
  });
  writes = operation;
  return operation;
}
function paintSettings() {
  paintFocus();
  const config = settings?.desktop_lyrics || {}, vertical = config.layout === "vertical";
  document.body.dataset.layout = vertical ? "vertical" : "horizontal";
  document.body.classList.toggle("locked", !!config.locked);
  document.body.classList.toggle("reduce-motion", !!settings?.reduce_motion);
  // 翻译行默认跟随已唱渐变（Same palette, faded）；关闭后使用自定义纯色。
  document.body.classList.toggle("translation-follow", config.translation_follow !== false);
  const light = settings?.theme === "light" || (settings?.theme === "system" && matchMedia("(prefers-color-scheme: light)").matches);
  document.documentElement.dataset.theme = light ? "light" : "dark";
  const size = vertical ? config.vertical_font_size || 22 : config.font_size || 30;
  document.body.style.setProperty("--dl-font", `${size}px`);
  applyLyricStyle(document.body, config);
  const styleKey = JSON.stringify([config, settings?.lyric_mode]);
  if (styleKey !== lastStyle) { lastStyle = styleKey; requestAnimationFrame(measureWords); }
  setIcon($("desktop-lock"), config.locked ? "lock-keyhole" : "lock-open");
  $("desktop-lock").setAttribute("aria-pressed", String(!!config.locked));
  $("desktop-lock").setAttribute("aria-label", config.locked ? "解锁位置" : "锁定位置");
  $("desktop-lock").title = config.locked ? "解锁位置" : "锁定位置";
  // 当前歌词没有译文时禁用双语开关，避免点了没反应。
  const hasTranslation = !!lyrics?.translations?.length;
  $("desktop-bilingual").setAttribute("aria-pressed", String(settings?.lyric_mode === "bilingual"));
  $("desktop-bilingual").disabled = !hasTranslation;
  $("desktop-bilingual").title = hasTranslation
    ? (settings?.lyric_mode === "bilingual" ? "隐藏译文" : "显示译文")
    : "当前歌词没有译文，可在主窗歌词设置中下载其他版本";
  $("desktop-bilingual").setAttribute("aria-label", hasTranslation
    ? (settings?.lyric_mode === "bilingual" ? "隐藏译文" : "显示译文")
    : "当前歌词没有译文");
  const recovery = settings?.global_shortcuts?.lyrics || "Ctrl+Alt+L";
  const through = !!config.click_through;
  $("desktop-through").setAttribute("aria-pressed", String(through));
  $("desktop-through").title = through
    ? `退出点击穿透 · ${recovery} 亦可`
    : `开启点击穿透 · ${recovery} 或托盘菜单可恢复`;
  setIcon($("desktop-play"), state?.playing ? "pause" : "play");
  $("desktop-play").setAttribute("aria-label", state?.playing ? "暂停" : "播放");
  $("desktop-play").title = state?.playing ? "暂停" : "播放";
  ["desktop-prev", "desktop-play", "desktop-next"].forEach(id => { $(id).disabled = !!state?.control_owner || (!state?.track && !state?.queue?.length); });
}
initIcons();
$("desktop-main").onclick = () => act(() => invoke("show_main"));
document.addEventListener("contextmenu", event => event.preventDefault());
document.addEventListener("selectstart", event => event.preventDefault());
document.addEventListener("keydown", event => {
  if (event.key === "F5" || ((event.ctrlKey || event.metaKey) && ["r", "p", "s"].includes(event.key.toLowerCase()))) event.preventDefault();
  if (event.key === "Tab") { keyboard = true; paintFocus(); }
  if (event.key === "Escape") { keyboard = false; hovered = false; document.activeElement?.blur(); paintFocus(); }
  if (event.code === "Space" && !event.target.closest("input,select,button")) { event.preventDefault(); act(() => invoke("toggle")); }
});
$("desktop-drag").addEventListener("pointerdown", event => { if (event.button === 0 && !settings?.desktop_lyrics?.locked) { event.preventDefault(); getSelection()?.removeAllRanges(); act(() => invoke("move_desktop_lyrics")); } });
$("desktop-resize").addEventListener("pointerdown", event => { if (event.button === 0 && !settings?.desktop_lyrics?.locked) { event.preventDefault(); act(() => window.__TAURI__.window.getCurrentWindow().startResizeDragging(settings?.desktop_lyrics?.layout === "vertical" ? "SouthEast" : "East")); } });
$("desktop-close").onclick = () => act(() => patch({ enabled: false }));
$("desktop-lock").onclick = () => act(() => patch({ locked: !settings?.desktop_lyrics?.locked }));
$("desktop-through").onclick = () => act(() => patch({ click_through: !settings?.desktop_lyrics?.click_through }));
$("desktop-style").onclick = () => act(() => invoke("open_desktop_lyrics_settings"));
for (const [id, command] of [["desktop-prev", "prev"], ["desktop-play", "toggle"], ["desktop-next", "next"]]) $(id).onclick = () => act(() => invoke(command));
$("desktop-bilingual").onclick = () => act(async () => {
  settings = await invoke("patch_settings", { patch: { lyric_mode: settings?.lyric_mode === "bilingual" ? "original" : "bilingual" } });
  active = -2; paintSettings(); render();
});
function measureWords() {
  const text = $("desktop-text");
  text.style.setProperty("--dl-text-width", `${text.scrollWidth}px`);
  text.style.setProperty("--dl-text-height", `${text.scrollHeight}px`);
  words.forEach(node => {
    node.style.setProperty("--word-left", `${node.offsetLeft}px`);
    node.style.setProperty("--word-top", `${node.offsetTop}px`);
  });
}
const observer = new ResizeObserver(measureWords);
observer.observe($("desktop-line"));
// 工具条矩形上报（视口逻辑坐标）：穿透唤醒轮询据此判断指针是否落在工具条上。
// 工具条隐藏用的是 visibility（布局仍在），几何随时可测。
function reportToolbar() {
  const rect = $("desktop-tools").getBoundingClientRect();
  invoke("desktop_lyrics_toolbar_rect", { rect: [rect.x, rect.y, rect.width, rect.height] }).catch(() => {});
}
const toolbarObserver = new ResizeObserver(reportToolbar);
toolbarObserver.observe($("desktop-tools"));
reportToolbar();
for (const id of ["desktop-line", "desktop-translation"]) $(id).addEventListener("wheel", event => {
  event.preventDefault();
  if (settings?.desktop_lyrics?.layout === "vertical") $(id).scrollTop += event.deltaY;
  else $(id).scrollLeft += event.deltaX || event.deltaY;
}, { passive: false });

function render() {
  const time = lyricPosition(lyrics, presentationClock.read());
  let index = -1;
  if (lyrics?.is_synced) { const lines = lyrics.lines; let lo = 0, hi = lines.length; while (lo < hi) { const mid = (lo + hi) >>> 1; if (lines[mid].time_ms <= time) lo = mid + 1; else hi = mid; } index = lines.length ? Math.max(0, lo - 1) : -1; }
  else if (lyrics?.lines?.length) index = -3;
  if (index !== active) {
    active = index; words = []; timing = null; lastProgress = [];
    const line = lyrics?.lines?.[index];
    if (line) {
      timing = lineTiming(lyrics, index, state?.duration_ms, wordMode());
      const translation = lyricDisplay(lyrics, line, index, settings?.lyric_mode || "original", settings?.lyric_secondary || "translation").secondary || "";
      const key = JSON.stringify([trackId, index, line.text, translation, timing.words]);
      if (key === paintedLine) { words = [...$("desktop-text").querySelectorAll(".desktop-word")]; }
      else {
      paintedLine = key;
      const original = document.createDocumentFragment();
      if (timing.words.length) for (const word of timing.words) { const span = document.createElement("span"); span.className = "desktop-word"; span.textContent = word.text; span.dataset.text = word.text; words.push(span); original.append(span); }
      else original.append(line.text);
      $("desktop-text").replaceChildren(original);
      // 整行模式的渐变由 ::after 覆盖层绘制，文字内容经 data-text 供 attr() 读取。
      $("desktop-text").dataset.text = words.length ? "" : line.text;
      document.body.classList.toggle("line-mode", !words.length);
      $("desktop-translation-text").textContent = translation;
      // 跟随渐变的覆盖层用 attr(data-text) 取内容，纯色回退仍读 textContent。
      $("desktop-translation-text").dataset.text = translation;
      $("desktop-line").scrollLeft = $("desktop-line").scrollTop = 0;
      $("desktop-translation").scrollLeft = $("desktop-translation").scrollTop = 0;
      measureWords();
      arrive($("desktop-text"), { duration: 220, dy: 8 });
      }
    } else { paintedLine = ""; document.body.classList.remove("line-mode"); $("desktop-text").dataset.text = ""; $("desktop-translation-text").textContent = ""; $("desktop-translation-text").dataset.text = ""; $("desktop-text").textContent = index === -3 ? "纯文本歌词 · 返回主窗阅读整首" : state?.track ? (lyrics ? "♪" : state.track.title) : "暂无播放"; }
  }
  // 逐字进度 diff 写入：终态（0%/100%）只写一次，画面未变的帧零样式失效、零 present。
  lastChanging = false;
  if (words.length && timing?.words?.length) {
    for (let i = 0; i < words.length; i++) {
      const raw = (time - timing.words[i].time_ms) / Math.max(1, timing.words[i].duration_ms);
      if (raw > 0 && raw < 1) lastChanging = true;
      const progress = Math.round(wordProgress(timing.words[i], time) * 1000) / 10;
      if (lastProgress[i] !== progress) { lastProgress[i] = progress; words[i].style.setProperty("--word-progress", `${progress}%`); }
    }
  }
  if (words.length) {
    const vertical = settings?.desktop_lyrics?.layout === "vertical";
    const i = timing.words.findIndex(word => word.time_ms + word.duration_ms > time);
    const word = words[i < 0 ? words.length - 1 : i];
    const line = $("desktop-line"), translation = $("desktop-translation");
    const target = vertical ? Math.max(0, word.offsetTop - line.clientHeight * .45) : Math.max(0, word.offsetLeft - line.clientWidth * .45);
    const scrolled = vertical ? line.scrollTop : line.scrollLeft;
    if (Math.abs(target - scrolled) > .5) { if (vertical) line.scrollTop = target; else line.scrollLeft = target; }
    const progress = vertical ? line.scrollTop / Math.max(1, line.scrollHeight - line.clientHeight) : line.scrollLeft / Math.max(1, line.scrollWidth - line.clientWidth);
    const follow = progress * (vertical ? translation.scrollHeight - translation.clientHeight : translation.scrollWidth - translation.clientWidth);
    const translated = vertical ? translation.scrollTop : translation.scrollLeft;
    if (Math.abs(follow - translated) > .5) { if (vertical) translation.scrollTop = follow; else translation.scrollLeft = follow; }
  }
}
function animation() {
  cancelAnimationFrame(frame); frame = 0;
  clearTimeout(slowFrame); slowFrame = undefined;
  // game-mode 契约：只关掉最贵的阴影与装饰动效，自绘仍走变化感知调度——
  // 早前“进游戏就停循环、只靠 250ms 状态推送重绘”会让歌词掉到约 4fps，
  // 与设置页“游戏全屏已默认流畅自绘”的说明相悖。
  if (document.hidden || !state?.playing || settings?.word_mode === "line" || !wordGradient() || settings?.reduce_motion || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const tick = () => { render(); schedule(); };
  const schedule = () => {
    // 降低刷新率：约 8fps 定时重绘，明确的极限省电选项。
    if (lowRefresh()) { slowFrame = setTimeout(tick, 120); return; }
    // 变化感知调度：有字正在填充→rAF 全速（透明置顶窗在活跃期吃满刷新率，
    // 每帧只有 1-2 个字的差量写入，成本可控）；静止→定点唤醒到下一个字/行边界，
    // 间奏与句间零样式写入、零 present，不再靠压帧率换占用。
    if (lastChanging) frame = requestAnimationFrame(tick);
    else slowFrame = setTimeout(tick, idleWakeMs());
  };
  schedule();
}
// 静止时距下一次内容必然变化（字开始/结束、行切换）的毫秒数；无边界用 4s 兜底，
// 250ms 状态推送本来也会驱动 render，diff 为空即无 present。
function idleWakeMs() {
  const nextLine = lyrics?.is_synced && active >= 0 ? lyrics.lines?.[active + 1]?.time_ms : undefined;
  const boundary = Math.min(nextWordBoundary(timing, lastTime), Number.isFinite(nextLine) ? nextLine : Infinity);
  const wait = Number.isFinite(boundary) ? presentationClock.msUntil(lyricSeek(lyrics, boundary)) : Infinity;
  return Number.isFinite(wait) ? Math.max(16, wait) : 4000;
}
function setGameFullscreen(value) {
  value = !!value;
  if (value === gameFullscreen) return;
  gameFullscreen = value;
  document.body.classList.toggle("game-mode", gameFullscreen);
  animation();
}
async function loadLyrics(id) {
  const version = ++revision;
  const loaded = id ? await invoke("get_lyrics", { id }) : null;
  if (alive && version === revision && id === trackId) { lyrics = loaded; active = -2; clearBanner("lyrics"); paintSettings(); render(); }
}
const sync = createPlayerSync({
  read: () => invoke("get_player_state"),
  render: next => {
    if (!alive) return;
    // 状态通道恢复送达：清掉自己留下的"等待连接恢复"横幅。
    clearBanner("state");
    const prev = state;
    state = next; presentationClock.sync(next);
    if (next.track?.id !== trackId) { trackId = next.track?.id; revision++; lyrics = null; active = -2; }
    // 250ms 节流推送只推进时钟与渲染；工具条/标题等状态面仅在可见状态真正变化时重刷。
    if (!prev || prev.playing !== next.playing || prev.track?.id !== next.track?.id
      || prev.control_owner !== next.control_owner || prev.queue?.length !== next.queue?.length) {
      $("desktop-main").title = next.track ? [next.track.title, next.track.artist].filter(Boolean).join(" · ") : "返回主窗";
      paintSettings();
    }
    render(); animation();
  },
  onTrack: loadLyrics,
  onError: failLyrics,
});
let lastSettingsJson = "";
async function pollSettings() {
  try {
    const config = await invoke("get_settings");
    if (!alive) return;
    clearBanner("settings");
    const key = `${config.lyric_mode}|${config.word_mode}|${config.desktop_lyrics?.low_refresh}|${config.desktop_lyrics?.word_gradient}`;
    if (key !== lyricKey) { lyricKey = key; active = -2; }
    // 兜底轮询只在设置真的变化时才重绘，隐藏窗口不再每 2s 空转一整套样式写入。
    const json = JSON.stringify(config);
    const changed = json !== lastSettingsJson;
    settings = config; lastSettingsJson = json;
    if (changed) { paintSettings(); render(); animation(); }
  } catch (error) { failSettings(error); }
  // settings-updated 事件是主通道；此轮询只是兜底，放慢以减少空转 IPC。
  if (alive) settingsTimer = setTimeout(pollSettings, 2000);
}
async function poll() {
  // 节流推送正常到达时跳过主动轮询，仅在事件流中断时充当看门狗。
  if (Date.now() - lastPush > 2500) {
    try { await sync.poll(); } catch (error) { failSync(error); }
  }
  if (alive) timer = setTimeout(poll, document.hidden ? 2000 : 1000);
}
let unlisten;
let unlistenState;
let unlistenSettings;
let unlistenWake;
let lastPush = 0;
window.__TAURI__.event.listen("settings-updated", event => {
  settings = event.payload.settings;
  active = -2; paintSettings(); render(); animation();
}).then(dispose => { if (alive) unlistenSettings = dispose; else dispose(); }).catch(fail);
// 引擎对歌词窗口单独推送节流后的状态（desktop-lyrics-state）；
// player-state 全速率广播不再订阅，避免透明窗口被全量状态轰炸。
window.__TAURI__.event.listen("desktop-lyrics-state", event => {
  lastPush = Date.now();
    try { sync.push(event.payload); } catch (error) { failSync(error); }
}).then(dispose => { if (alive) unlistenState = dispose; else dispose(); }).catch(fail);
window.__TAURI__.event.listen("lyrics-changed", event => { if (event.payload === trackId) loadLyrics(trackId).catch(failLyrics); }).then(dispose => { if (alive) unlisten = dispose; else dispose(); }).catch(fail);
window.__TAURI__.event.listen("fullscreen-game", event => setGameFullscreen(event.payload)).then(dispose => { if (alive) unlistenGame = dispose; else dispose(); }).catch(fail);
// 穿透唤醒翻转（Rust 侧光标轮询）：指针进入/离开工具条矩形。穿透下窗口收不到
// enter/leave，这里补齐工具条的显隐与可点状态。
window.__TAURI__.event.listen("desktop-lyrics-wake", event => {
  hovered = !!event.payload;
  paintFocus();
}).then(dispose => { if (alive) unlistenWake = dispose; else dispose(); }).catch(fail);
// 启动时先对齐一次当前全屏状态，避免错过窗口创建前发生的状态翻转。
invoke("get_fullscreen_game").then(setGameFullscreen).catch(() => {});
document.addEventListener("visibilitychange", () => { animation(); if (!document.hidden) sync.poll().catch(failSync); });
window.addEventListener("pagehide", () => { alive = false; clearTimeout(timer); clearTimeout(settingsTimer); clearTimeout(slowFrame); cancelAnimationFrame(frame); observer.disconnect(); toolbarObserver.disconnect(); unlisten?.(); unlistenState?.(); unlistenSettings?.(); unlistenWake?.(); unlistenGame?.(); });
pollSettings();
poll();
