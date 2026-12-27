import { createPlayerSync } from "./player-sync.js";
import { startOnboarding } from "./onboarding.js";
import { shouldShowWhatsNew, seedVersionIfMissing, startWhatsNew } from "./whats-new.js";
import { initIcons } from "./icons.js";
import { initThemedControls } from "./themed-controls.js";
import { initDesignSystem } from "./design-system.js";
import { initMetadataTasks } from "./metadata-batch.js";
import { api, call, invoke } from "./api.js";
import {
  $,
  $$,
  el,
  toast,
  applyTheme,
  initModal,
  initContextMenu,
} from "./ui.js";
import { store, setTracks, setSettings, refreshPluginsAvailable } from "./store.js";
import { Visualizer } from "./visualizer.js";
import { dynamicTheme } from "./theme.js";
import { libraryView, initDragDrop, importPaths } from "./views/library.js";
import { playlistsView } from "./views/playlists.js";
import { initListeningHealth } from "./listening-health.js";
import { equalizerView } from "./views/equalizer.js";
import { eqDevicesView } from "./views/eq-devices.js";
import { castView } from "./views/cast.js";
import { settingsView } from "./views/settings.js";
import { playerView } from "./player.js";
import { initWindowChrome } from "./window-chrome.js";
import { restoreAppearance } from "./appearance.js";
import { initCollections } from "./views/collections.js";
import { rankingView } from "./views/ranking.js";
import { mediaView } from "./views/media.js";
import { repairView } from "./views/repair.js";
import { initVideoPlayback, playVideo, loadVideoSubtitle } from "./video-playback.js";
import { mediaKind } from "./video-math.js";
import { initVideoHistory } from "./video-history-ui.js";
import {
  arrive, setHiddenFade, viewTransition, clearViewLayer, discardShared,
  runChoreography, clearChoreography,
} from "./motion.js";
import { initMiddleScroll } from "./middle-scroll.js";

window.addEventListener("unhandledrejection", (event) => {
  event.preventDefault();
  if (!event.reason?.reported)
    toast(event.reason?.message || String(event.reason), "error");
});

async function main() {
  initIcons();
  initWindowChrome();
  initModal();
  initContextMenu();
  initDragDrop();
  initMiddleScroll();
  initRouter();
  const settings = await api.getSettings();
  setSettings(settings);
  syncSidebarItems();
  refreshPluginsAvailable();
  await restoreAppearance();
  dynamicTheme.init(settings);
  libraryView.init();
  playlistsView.init();
  initCollections();
  rankingView.init();
  mediaView.init();
  initVideoPlayback();
  initVideoHistory();
  document.addEventListener("keydown", async event => {
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "o") { event.preventDefault(); const path = await call(api.pickVideo); if (path) playVideo(path, path.split(/[\\/]/u).at(-1)); }
  });
  repairView.init();
  $("#btn-library-repair").addEventListener("click", () => navigate("repair"));
  window.__TAURI__.event.listen("settings-updated", event => {
    const { patch, settings: saved } = event.payload;
    // 输出设备变化后引擎自动套用/恢复了设备曲线：声音换了曲线要说一声，不能让用户莫名其妙。
    const eqMatch = event.payload.eq_auto_match;
    if (eqMatch) {
      toast(eqMatch.restored
        ? `「${eqMatch.device}」没有匹配的设备曲线，已切回${eqMatch.profile ? `「${eqMatch.profile}」` : "自定义 EQ"}`
        : `已为「${eqMatch.device}」套用设备曲线「${eqMatch.profile}」`, "info");
    }
    // 点击穿透开启后歌词窗收不到任何点击，主动告知恢复途径（托盘菜单 / 全局快捷键）
    if (patch.desktop_lyrics) {
      const wasThrough = store.settings.desktop_lyrics?.click_through;
      const nowThrough = saved.desktop_lyrics?.click_through;
      if (!wasThrough && nowThrough) {
        const shortcut = saved.global_shortcuts?.lyrics || "Ctrl+Alt+L";
        toast(`桌面歌词已开启点击穿透：可从托盘菜单或 ${shortcut} 恢复鼠标操作`, "info", 8000);
      }
    }
    for (const key of Object.keys(patch)) store.settings[key] = saved[key];
    if (patch.plugin_enable) refreshPluginsAvailable();
    document.dispatchEvent(new CustomEvent("lyrics-display-changed"));
    document.dispatchEvent(new CustomEvent("desktop-settings-changed"));
    document.dispatchEvent(new CustomEvent("settings-changed"));
    document.documentElement.classList.toggle("reduce-motion", !!store.settings.reduce_motion);
  });
  castView.init();
  eqDevicesView.init();
  await Promise.all([equalizerView.init(), settingsView.init()]);
  initThemedControls();
  initDesignSystem();
  initMetadataTasks();
  const visualizers = [new Visualizer($("#npf-spectrum"))];
  playerView.init(visualizers);
  initListeningHealth();
  startRenderLoop(visualizers);
  startPollers();
  await refreshLibrary();
  await playlistsView.refresh();
  // 冷启动进精简窗时主窗是隐藏的：此时不弹更新页/新手引导（用户根本看不见），
  // 等下次打开主窗再按正常口径展示。
  const compactStart = await api.launchWindowActive().catch(() => false);
  if (!compactStart) {
    // 版本更新页只在升级后弹一次；新安装静默记录版本。
    // 老用户首次升到带此逻辑的版本：onboarding_done 已为 true，不会重复看新手引导。
    if (shouldShowWhatsNew()) startWhatsNew();
    else {
      seedVersionIfMissing();
      if (!store.settings.onboarding_done) startOnboarding();
    }
  }
  window.__TAURI__.event.listen("launch-window-open-main", () => {
    if (store.videoPlayback) navigate("video");
  }).catch(() => {});
  poll(async () => {
    const paths = await api.takeOpenFiles();
    for (const path of paths) {
      if (mediaKind(path) === "subtitle") await loadVideoSubtitle(path);
      else if (mediaKind(path) === "video") await playVideo(path, path.split(/[\\/]/u).at(-1));
      else { await importPaths([path]); const track = store.tracks.find(track => track.path === path); if (track?.supported) await api.playTracks([track.id], 0); }
    }
  }, 350);
}

/** 侧边栏分页自定义：设置里关闭的分页即时从左侧消失；当前页被关掉则回到音乐库。 */
export function syncSidebarItems() {
  const enabled = store.settings?.sidebar_items;
  if (!Array.isArray(enabled)) return;
  for (const button of $$("#sidebar [data-view], #sidebar [data-collection]")) {
    const key = button.dataset.view || button.dataset.collection;
    if (key === "settings") continue;
    button.hidden = !enabled.includes(key);
  }
  // 只处理"当前页恰好是刚被关掉的侧栏项"。详情页（album/artist/playlist/video）、
  // 设置族与修复页并不由 sidebar_items 控制，任何一次 settings-changed（例如视频
  // 里切倍速会写 video 偏好）都不该把它们当成"分页被关掉"而跳回音乐库——
  // 那会派发 view-changed，正在播放的视频被判定为离开分页并缩成小窗。
  const active = store.activeView;
  const hiddenActive = $$("#sidebar [data-view], #sidebar [data-collection]").some(
    (b) => (b.dataset.view || b.dataset.collection) === active && b.hidden,
  );
  if (active && hiddenActive) navigate("library");
}
document.addEventListener("settings-changed", syncSidebarItems);

let settingsReturn = "library";
export function returnFromSettings() { navigate(settingsReturn); }

// 视图深度只决定"前进还是返回"，不参与渲染：main.js 仍是唯一导航真源。
// 同深度＝平级切换（replace 交叉溶解），变深＝push，变浅＝pop。
const VIEW_DEPTH = {
  library: 0, ranking: 0, mv: 0, playlists: 0,
  album: 1, artist: 1, playlist: 1, video: 1, repair: 1,
  equalizer: 2, cast: 2, "eq-devices": 3,
};
// 设置族不是「进入下一层内容」，而是一次模式切换：整页位移既慢又没有方向意义，
// 还会让 settings-open 的布局翻转和退场动画叠在一起。进出与内部一律交叉淡入。
const SETTINGS_VIEWS = ["settings", "equalizer", "eq-devices", "cast"];
// 层级推进（歌曲行 → 详情、MV 卡片 → 视频页、歌单 → 详情）走重档：inset 擦入 + FLIP。
// 平级导航（音乐库 ↔ 收听排行 ↔ MV ↔ 我喜欢）走轻档：只靠内容编排出节奏。
const DETAIL_VIEWS = ["album", "artist", "playlist", "video"];
function transitionMode(from, to) {
  if (SETTINGS_VIEWS.includes(from) || SETTINGS_VIEWS.includes(to)) return "replace";
  const before = VIEW_DEPTH[from] ?? 0;
  const after = VIEW_DEPTH[to] ?? 0;
  if (after > before) return "push";
  if (after < before) return "pop";
  return "replace";
}
function transitionTier(from, to) {
  return DETAIL_VIEWS.includes(to) || DETAIL_VIEWS.includes(from) ? "heavy" : "light";
}

// ---------- 侧栏选中滑块 ----------
// 滑块是 #sidebar 容器级的单个绝对定位元素，只覆盖常驻主导航（音乐库/收听排行/MV/
// 我喜欢/最近播放/设置）。歌单区在独立滚动容器里，保留原有的 .nav-item.active 背景，
// 避免滑块跟着滚动坐标漂移。首帧用现有背景兜底（slider 初始 opacity 0），不会闪。
let sliderFrame = 0, sliderTimer = 0;
export function syncNavSlider() {
  const sidebar = $("#sidebar"), slider = $("#nav-slider");
  if (!sidebar || !slider) return;
  const target = $$("#sidebar > #nav > .nav-item.active, #sidebar > .sidebar-collection > .nav-item.active, #sidebar > #sidebar-footer > .nav-item.active")[0];
  // 歌单详情页高亮的是滚动区里的 .sidebar-playlist，此时不显示滑块。
  if (!target) { slider.classList.remove("on"); return; }
  const box = target.getBoundingClientRect();
  const base = sidebar.getBoundingClientRect();
  const y = box.top - base.top;
  if (!(box.height >= 8) || !Number.isFinite(y)) { slider.classList.remove("on"); return; }
  if (!slider.classList.contains("on")) {
    // 首次就位不做动画：否则滑块会从侧栏顶端滑下来。下一帧起才允许过渡。
    slider.classList.add("no-transition", "on", "moving");
    slider.style.transform = `translateY(${Math.round(y)}px)`;
    setSliderHeight(slider, box);
    cancelAnimationFrame(sliderFrame);
    sliderFrame = requestAnimationFrame(() => {
      slider.classList.remove("no-transition", "moving");
    });
    return;
  }
  // 动画期间才挂 will-change，transitionend 后移除，避免常驻合成层。
  slider.classList.add("moving");
  slider.style.transform = `translateY(${Math.round(y)}px)`;
  setSliderHeight(slider, box);
  clearTimeout(sliderTimer);
  const clear = () => slider.classList.remove("moving");
  slider.addEventListener("transitionend", clear, { once: true });
  sliderTimer = setTimeout(clear, 260);
}
/** height 是滑块的静态尺寸（CSS 只过渡 transform / opacity），不参与动画；相同就不写，
 *  避免每次导航都触发一次无谓的布局。 */
function setSliderHeight(slider, box) {
  const height = `${Math.round(box.height)}px`;
  if (slider.style.height !== height) slider.style.height = height;
}
export function navigate(view = "library") {
  const settingsViews = SETTINGS_VIEWS;
  const previousView = store.activeView;
  const wasSettings = settingsViews.includes(previousView);
  if (!wasSettings && settingsViews.includes(view)) settingsReturn = previousView || "library";
  store.activeView = view;
  const targetView = $(`#view-${view}`);
  const previousRoot = previousView && previousView !== view ? $(`#view-${previousView}`) : null;
  // 共享元素只在「卡片 → 详情」这一跳成立；切到列表/收藏/设置时把残留快照丢掉，
  // 否则下一次进歌单会拿旧卡片的矩形往右上角飞。
  if (!["album", "artist", "playlist", "video"].includes(view)) discardShared();
  // 单层落定没有整页位移，也就不需要在改布局类之前冻结旧视图矩形——
  // 留着那段只会多做一次强制同步布局，拖慢点击响应。
  // 整页切换：旧视图同一帧退出绘制，新视图只做 110ms 的纯 opacity 落定。
  // 结构差异大的两页（音乐库 / 收听排行 / MV）再也不会并排绘制，从根上没有"叠在一起"。
  const settings = settingsViews.includes(view);
  document.body.classList.toggle("settings-open", settings);
  $$(".sidebar-playlist").forEach((b) => {
    const active = view === "playlist" && b.dataset.id === store.activePlaylistId;
    b.classList.toggle("active", active);
    b.setAttribute("aria-current", active ? "page" : "false");
  });
  if (view !== "library") $$("#sidebar button[data-collection]").forEach((b) => b.classList.remove("active"));
  $$("#sidebar [data-view]").forEach((b) => {
    const active =
      b.dataset.view === (settings ? "settings" : view) && !(view === "library" && store.libraryFilter !== "all");
    b.classList.toggle("active", active);
    b.setAttribute("aria-current", active ? "page" : "false");
  });
  if (view === "library") $$("#sidebar button[data-collection]").forEach(b => b.classList.toggle("active", b.dataset.collection === store.libraryFilter));
  const settingsNav = $("#settings-nav");
  const navWasHidden = settingsNav.hidden;
  settingsNav.hidden = !settings;
  if (navWasHidden && !settingsNav.hidden) arrive(settingsNav, { duration: 200, dy: -6 });
  // 二级设备 EQ 页仍归属「均衡器」标签，导航高亮不跳到别的分页。
  const activeSettingsView = view === "eq-devices" ? "equalizer" : view;
  $$("[data-settings-view]").forEach((b) => {
    b.classList.toggle("active", b.dataset.settingsView === activeSettingsView);
    b.setAttribute(
      "aria-current",
      b.dataset.settingsView === activeSettingsView ? "page" : "false",
    );
  });
  // 单层落定：任意时刻 DOM 里只有一个 .view.active 参与绘制，没有覆盖层、没有双层溶解。
  // 上一轮可能留下内联坐标（旧版本写入），先统一清干净；deactivate 时同时摘掉编排 class。
  for (const node of $$(".view")) {
    if (node !== targetView) { clearViewLayer(node); clearChoreography(node); }
  }
  if (!targetView) { /* 未知视图：保持侧栏状态，不切页 */ }
  else if (!viewTransition(transitionMode(previousView, view), previousRoot, targetView, {
    // 设置族内部换面板与平级导航一样走轻档；只有层级推进才擦入。
    tier: transitionTier(previousView, view),
  })) {
    $$(".view").forEach((v) => v.classList.toggle("active", v === targetView));
  }
  // 编排只在视图激活时跑一次：render/refresh 由各视图自己负责，筛选/搜索/分页不重跑。
  if (targetView) runChoreography(targetView);
  syncNavSlider();
  if (view === "equalizer") requestAnimationFrame(() => equalizerView.refresh());
  if (view === "eq-devices") requestAnimationFrame(() => eqDevicesView.refresh());
  if (view === "ranking") rankingView.refresh();
  if (view === "mv") mediaView.refresh();
  if (view === "repair") repairView.refresh();
  document.dispatchEvent(new CustomEvent("view-changed", { detail: view }));
}
function initRouter() {
  // 侧栏高度/可见项变化后滑块要重新量一次（窗口缩放、侧栏项开关、歌单列表增删）。
  window.addEventListener("resize", () => syncNavSlider(), { passive: true });
  document.addEventListener("settings-changed", () => requestAnimationFrame(syncNavSlider));
  document.addEventListener("playlists-changed", () => requestAnimationFrame(syncNavSlider));
  $$("[data-settings-view]").forEach((b) =>
    b.addEventListener("click", () => navigate(b.dataset.settingsView)),
  );
  $$("#sidebar [data-view]").forEach((b) =>
    b.addEventListener("click", () => {
      if (b.dataset.view === "library") libraryView.showCollection("all");
      navigate(b.dataset.view);
    }),
  );
  $$("#sidebar button[data-collection]").forEach((b) =>
    b.addEventListener("click", () => {
      libraryView.showCollection(b.dataset.collection);
      navigate("library");
    }),
  );
}

// One request per poller at a time. Slow responses cannot pile up or arrive out of order.
function poll(task, interval) {
  let alive = true,
    timer;
  const tick = async () => {
    try {
      await task();
    } catch {
      /* transient errors handled by the state poller */
    }
    if (alive)
      timer = setTimeout(
        tick,
        typeof interval === "function" ? interval() : interval,
      );
  };
  tick();
  window.addEventListener(
    "pagehide",
    () => {
      alive = false;
      clearTimeout(timer);
    },
    { once: true },
  );
}
let playbackSync;
const syncHistoryKey = "sonora.playbackSyncHistory";
export function getPlaybackSyncReport() {
  let history = [];
  try { history = JSON.parse(localStorage.getItem(syncHistoryKey) || "[]"); } catch {}
  return { capturedAt: Date.now(), current: playbackSync?.diagnostics(), history,
    ui: { track: store.player?.track?.id, title: $("#np-title")?.textContent, position: Number($("#seek-bar")?.getAttribute("aria-valuenow")), hidden: document.hidden } };
}
function saveSyncDiagnostic(reason) {
  try {
    const report = getPlaybackSyncReport();
    localStorage.setItem(syncHistoryKey, JSON.stringify([...report.history.slice(-31), { reason, at: report.capturedAt, ...report.current, ui: report.ui }]));
  } catch { /* Storage restrictions must not interrupt playback updates. */ }
}
function startPollers() {
  let errors = 0,
    disconnected = false;
  const sync = playbackSync = createPlayerSync({
    read: () => api.getPlayerState(),
    render: state => {
      playerView.onState(state);
      for (const view of [libraryView, playlistsView]) {
        try { view.onPlayer(state); } catch (error) { console.error("列表播放标记刷新失败", error); }
      }
      if (disconnected) toast("播放引擎已重新连接");
      errors = 0; disconnected = false;
    },
    onTrack: async id => {
      saveSyncDiagnostic("track");
      const stats = await api.getStats(id);
      store.stats.set(id, stats);
      document.dispatchEvent(new CustomEvent("favorite-changed", { detail: id }));
      if (store.libraryFilter === "recent") libraryView.refresh();
    },
    onError: error => console.error("播放附加信息刷新失败", error),
  });
  window.__TAURI__.event.listen("player-state", event => {
    try { sync.push(event.payload); } catch (error) { console.error("播放状态刷新失败", error); saveSyncDiagnostic("render-error"); }
  }).then(dispose => window.addEventListener("pagehide", dispose, { once: true }))
    .catch(error => { console.error("播放事件连接失败，使用轮询", error); saveSyncDiagnostic("event-error"); });
  // 游戏全屏：主窗整体被遮挡（透明窗不参与遮挡检测，动画照常烧 GPU）。
  // 置 body.fullscreen-game 暂停全部 CSS 动画，rAF/频谱轮询见各自闸口。
  const setFullscreenGame = value => {
    value = !!value;
    if (value === store.fullscreen_game) return;
    store.fullscreen_game = value;
    document.body.classList.toggle("fullscreen-game", value);
    document.dispatchEvent(new CustomEvent("fullscreen-game-changed"));
  };
  window.__TAURI__.event.listen("fullscreen-game", event => setFullscreenGame(event.payload))
    .then(dispose => window.addEventListener("pagehide", dispose, { once: true }))
    .catch(error => console.error("全屏检测事件连接失败", error));
  invoke("get_fullscreen_game").then(setFullscreenGame).catch(() => {});
  // 前台覆盖：别的程序铺满屏幕时暂停/延时卸载动态壁纸（透明主窗的遮挡
  // Chromium 自己判不出来，由 Rust 侧按前台窗口覆盖率给出信号）。
  const setForegroundCover = value => {
    value = !!value;
    if (value === store.foreground_cover) return;
    store.foreground_cover = value;
    document.dispatchEvent(new CustomEvent("foreground-cover-changed", { detail: value }));
  };
  window.__TAURI__.event.listen("foreground-cover", event => setForegroundCover(event.payload))
    .then(dispose => window.addEventListener("pagehide", dispose, { once: true }))
    .catch(error => console.error("前台覆盖检测事件连接失败", error));
  invoke("get_foreground_cover").then(setForegroundCover).catch(() => {});
  const readState = async () => {
      try {
        await sync.poll();
      } catch {
        ++errors;
        if (errors === 1 || errors === 5) saveSyncDiagnostic("read-error");
        if (errors === 5 && Date.now() - sync.diagnostics().lastRenderAt > 5000) {
          disconnected = true;
          toast("暂时无法连接播放引擎，请稍候或重启应用", "error");
        }
      }
  };
  window.addEventListener("focus", readState);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) readState(); });
  window.addEventListener("pagehide", () => saveSyncDiagnostic("pagehide"), { once: true });
  // 引擎每次状态变化都会主动推送；轮询只是丢事件时的兜底。推送正常时把轮询
  // 放宽到 1 秒——否则每次播放状态都要整页重算两遍（推送一遍、轮询再来一遍）。
  poll(
    readState,
    () => {
      if (document.hidden) return 1200;
      const sync = playbackSync.diagnostics();
      return Date.now() - sync.lastEventAt < 1500 && !sync.outstanding ? 1000 : 300;
    },
  );
  poll(
    async () => {
      if (
        document.hidden ||
        store.fullscreen_game ||
        !store.player?.playing ||
        !store.settings?.viz_enabled
      )
        return;
      if (!playerView.wantsSpectrum()) return;
      const bars = await api.getSpectrum();
      if (bars?.length) playerView.onSpectrum(bars);
    },
    () =>
      document.hidden ||
      store.fullscreen_game ||
      !store.player?.playing ||
      !store.settings?.viz_enabled
        ? 800
        : 50,
  );
  poll(async () => {
    if (!document.hidden && store.playlists.some(p => p.is_smart)) await playlistsView.refresh();
  }, 3000);
  let wasActive = false;
  poll(async () => {
    const p = await api.getScanProgress();
    showScanProgress(p);
    if (wasActive && !p.active) await refreshLibrary();
    wasActive = p.active;
    const drop = await api.getNativeDrop();
    setHiddenFade($("#drop-overlay"), !drop.active, { duration: 180 });
    if (drop.paths.length) {
      const audio = drop.paths.filter(path => mediaKind(path) === "audio");
      if (audio.length) importPaths(audio);
      for (const path of drop.paths.filter(path => mediaKind(path) === "video")) await playVideo(path, path.split(/[\\/]/u).at(-1));
      for (const path of drop.paths.filter(path => mediaKind(path) === "subtitle")) await loadVideoSubtitle(path);
    }
  }, 250);
}
function startRenderLoop(visualizers) {
  let frame = 0;
  const render = () => {
    frame = 0;
    if (
      document.hidden ||
      store.fullscreen_game ||
      !store.player?.playing ||
      !store.settings?.viz_enabled ||
      !playerView.wantsSpectrum()
    ) {
      visualizers.forEach((v) => v.clear());
      return;
    }
    visualizers.forEach((v) => {
      if (v.canvas.getClientRects().length) v.draw();
    });
    frame = requestAnimationFrame(render);
  };
  const resume = () => {
    if (!frame) frame = requestAnimationFrame(render);
  };
  document.addEventListener("visibilitychange", resume);
  document.addEventListener("player-render", resume);
  document.addEventListener("lyrics-display-changed", resume);
  document.addEventListener("settings-restored", resume);
  document.addEventListener("fullscreen-game-changed", resume);
  window.addEventListener("pagehide", () => cancelAnimationFrame(frame), {
    once: true,
  });
  resume();
}
function showScanProgress(p) {
  let node = $("#scan-progress");
  if (!p?.active) {
    node?.remove();
    return;
  }
  if (!node) {
    node = el(
      "div",
      { class: "scan-progress", id: "scan-progress", role: "status" },
      el("div"),
      el(
        "div",
        { class: "sp-bar" },
        el("div", { class: "sp-fill", id: "sp-fill" }),
      ),
      el("div", { class: "sp-current", id: "sp-current" }),
    );
    // F16 导入/修复扫描可取消：取消在下一个文件检查点生效
    node.append(el("button", {
      class: "btn sp-cancel",
      id: "scan-cancel",
      onclick: async (e) => {
        e.currentTarget.disabled = true;
        try { await api.cancelScan(); } catch { e.currentTarget.disabled = false; }
      },
    }, "取消"));
    document.body.append(node);
  }
  // F18 修复扫描与导入共用进度通道，按 kind 区分文案
  const verb = p.kind === "repair" ? "正在修复扫描" : p.kind === "loudness" ? "正在分析响度" : "正在导入";
  node.firstElementChild.textContent = p.cancelling
    ? `正在取消 ${p.done}/${p.total}…`
    : `${verb} ${p.done}/${p.total}`;
  const cancelBtn = $("#scan-cancel");
  if (cancelBtn) cancelBtn.disabled = !!p.cancelling;
  $("#sp-fill").style.width = `${(p.done / Math.max(1, p.total)) * 100}%`;
  $("#sp-current").textContent = p.current;
}
let refreshVersion = 0;
export async function refreshLibrary() {
  const version = ++refreshVersion;
  const [tracks, albums, artists, stats] = await Promise.all([
    api.getTracks(),
    api.getAlbums(),
    api.getArtists(),
    api.getAllStats(),
  ]);
  if (version !== refreshVersion) return;
  setTracks(tracks);
  store.albums = albums;
  store.artists = artists;
  store.stats = new Map(Object.entries(stats));
  libraryView.refresh();
  equalizerView.refresh();
  await playlistsView.refresh();
  // 音乐库设置里的文件夹卡片需要曲目数与前几首预览，曲目是异步载入的。
  document.dispatchEvent(new CustomEvent("library-refreshed"));
}
main().catch((error) => {
  const panel = el(
    "div",
    { class: "startup-error", role: "alert" },
    el("h2", {}, "启动未完成"),
    el("p", {}, error.message || String(error)),
    el(
      "button",
      { class: "btn primary", onclick: () => location.reload() },
      "重新加载",
    ),
  );
  document.body.append(panel);
});
