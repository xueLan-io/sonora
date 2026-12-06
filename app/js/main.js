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
import { arrive, setHiddenFade } from "./motion.js";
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
  startRenderLoop(visualizers);
  startPollers();
  await refreshLibrary();
  await playlistsView.refresh();
  // 版本更新页只在升级后弹一次；新安装静默记录版本。
  // 老用户首次升到带此逻辑的版本：onboarding_done 已为 true，不会重复看新手引导。
  if (shouldShowWhatsNew()) startWhatsNew();
  else {
    seedVersionIfMissing();
    if (!store.settings.onboarding_done) startOnboarding();
  }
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
  const active = store.activeView;
  if (active && ![...enabled, "settings", "equalizer", "eq-devices", "cast", "playlist", "repair"].includes(active)) navigate("library");
}
document.addEventListener("settings-changed", syncSidebarItems);

let settingsReturn = "library";
export function returnFromSettings() { navigate(settingsReturn); }
export function navigate(view = "library") {
  const settingsViews = ["settings", "equalizer", "eq-devices", "cast"];
  const wasSettings = settingsViews.includes(store.activeView);
  if (!wasSettings && settingsViews.includes(view)) settingsReturn = store.activeView || "library";
  store.activeView = view;
  // 整页切换一律硬切：交叉淡出会让新旧两页短暂同屏，不同版式叠加必然重影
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
  $$(".view").forEach((v) => v.classList.toggle("active", v.id === `view-${view}`));
  if (view === "equalizer") requestAnimationFrame(() => equalizerView.refresh());
  if (view === "eq-devices") requestAnimationFrame(() => eqDevicesView.refresh());
  if (view === "ranking") rankingView.refresh();
  if (view === "mv") mediaView.refresh();
  if (view === "repair") repairView.refresh();
  document.dispatchEvent(new CustomEvent("view-changed", { detail: view }));
}
function initRouter() {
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
  const verb = p.kind === "repair" ? "正在修复扫描" : "正在导入";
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
