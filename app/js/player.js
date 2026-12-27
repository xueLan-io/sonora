import { initQueue,toggleQueue,closeQueue,updateQueue,syncQueueHost } from "./player-queue.js";
import { initListeningLayout, motionAllowed } from "./listening-layout.js";
import { initPlayerExtras, paintVolume } from "./player-extras.js";
import { arrive, swapText, swapCover, stagger, contentEntrance, flyCover, cancelCoverFlight, animateMotion, EASE_IN, DUR_ENTER, DY_M } from "./motion.js";
import { importTrackLyrics, fileActions, openRatingDialog } from "./song-actions.js";
import { artistCreditNodes } from "./artist-credits.js";
import { openArtist, openAlbum } from "./views/collections.js";
import { icon, setIcon } from "./icons.js";
import { audioQualityTier, qualityBadge } from "./quality-badge.js";
import { LyricFollow } from "./lyric-follow.js";
import { api, call, convertFileSrc } from "./api.js";
import { $, $$, el, toast, fmtTime, hideContextMenu, showContextMenu, openModal, closeModal } from "./ui.js";
import { store, trackById, pluginsUsable } from "./store.js";
import { dynamicTheme } from "./theme.js";
import { updateSettings } from "./settings-state.js";
import { toggleFavorite } from "./views/library-browser.js";
import { isInterlude, lyricDisplay } from "./lyric-data.js";
import { openLyricsDownload } from "./lyrics-download.js";
import { openCoverEditor } from "./covers.js";
import { openRelocation } from "./relocation.js";
import { windowAction, nativeWindow } from "./window-chrome.js";
import { navigate } from "./main.js";
import { lyricPosition, lyricSeek, lineTiming, wordProgress } from "./lyric-timing.js";
import { videoPlayerState, videoAction } from "./video-playback.js";
import { letterPhrases, letterDensity, letterClarity, letterPreview, letterDepth } from "./letter-layout.js";
import { riverSlot, riverStride, riverFit, riverGroupsWeighted, riverSegments, RIVER_X } from "./river-layout.js";
import { showFloating, closeFloating, actionList } from "./floating-panel.js";
import { openTools, openSound, openBackground } from "./playback-experience.js";
import { createPlaybackClock } from "./playback-clock.js";
import { createLyricScroller } from "./lyric-scroll.js";

let lyricMode = "original";
let lyricSecondary = "translation";
let romajiAvailable = false;
let timingMode = "auto";
try { if (localStorage.getItem("sonora.wordMode") === "line") timingMode = "line"; } catch {}
try { const saved = localStorage.getItem("sonora.lyricMode"); if (["original","bilingual"].includes(saved)) lyricMode = saved; else if (saved === "translation") lyricMode = "bilingual"; } catch {}

// ---- 覆盖全屏（真·系统全屏，非窗口最大化）：纯净播放，仅保留 退出全屏/上一首/播放暂停/下一首 ----
let coverIdleTimer = 0;
const coverOn = () => document.body.classList.contains("cover-fullscreen");
function paintCoverButton() {
  const button = $("#npf-cover-fullscreen");
  if (!button) return;
  const label = coverOn() ? "退出全屏" : "覆盖全屏";
  setIcon(button, coverOn() ? "minimize" : "maximize");
  button.title = label;
  button.setAttribute("aria-label", label);
}
// 鼠标/按键静止 3 秒后淡出控件并隐藏光标，移动鼠标或按键立即恢复
function coverWake() {
  if (!coverOn()) return;
  $("#np-full").classList.remove("npf-idle");
  clearTimeout(coverIdleTimer);
  coverIdleTimer = setTimeout(() => $("#np-full").classList.add("npf-idle"), 3000);
}
function coverCleanup() {
  clearTimeout(coverIdleTimer);
  document.body.classList.remove("cover-fullscreen");
  $("#np-full").classList.remove("npf-idle");
}
async function setCoverFullscreen(on) {
  try {
    if (on) await document.documentElement.requestFullscreen();
    else if (document.fullscreenElement) await document.exitFullscreen();
  } catch {
    // 元素全屏被拒（WebView/预览环境权限）时退回原生窗口全屏
    const win = nativeWindow();
    if (!win) return;
    await win.setFullscreen(on).catch(() => {});
  }
  if (on) { closeQueue(); coverWake(); } else coverCleanup();
  paintCoverButton();
}
// Esc 等途径退出元素全屏后统一在这里收尾（图标/类名回退）
document.addEventListener("fullscreenchange", () => {
  const on = !!document.fullscreenElement;
  document.body.classList.toggle("cover-fullscreen", on);
  if (on) coverWake(); else coverCleanup();
  paintCoverButton();
});

const MODES = [
  ["sequential", "arrow-right", "顺序播放"],
  ["shuffle", "shuffle", "随机播放"],
  ["repeat-one", "repeat-1", "单曲循环"],
  ["repeat-list", "repeat", "列表循环"],
];
let visualizers = [],
  full = false,
  lyrics = null,
  lyricTrack = null,
  lyricVersion = 0,
  lastLyric = -2,
  notice = null,
  seekPreview = null,
  returnFocus = null;
let pendingSeek = null, seekSerial = 0, renderedState;
const follows = new Map();
// F10 换曲时清除各进度条上的悬停时间预览。
const seekHoverHiders = new Set();
const wordRows = new Map();
let lyricTimings = [], wordFrame = 0, clockPosition = 0;
// 歌词首屏交错只在「切歌 / 换歌词版本」跑一次；校准延迟、切换显示方式等重建只淡入新行。
let lyricEntranceKey = "";
let followBlockedUntil = 0;
const presentationClock = createPlaybackClock();
let listeningAnimations = [], fullExit = null;
function lyricClockPosition() {
  if (!pendingSeek) return presentationClock.read();
  return Math.min(store.player?.duration_ms || Infinity, pendingSeek.target +
    (store.player?.playing ? Math.max(0, performance.now() - pendingSeek.at) * (store.player.speed || 1) : 0));
}
export const playerView = {
  init(viz) {
    visualizers = viz;
    try { if(!localStorage.getItem("sonora.lyricSettingsMigrated")){
      const patch={};if(localStorage.getItem("sonora.wordMode"))patch.word_mode=timingMode;if(localStorage.getItem("sonora.lyricMode"))patch.lyric_mode=lyricMode;
      if(Object.keys(patch).length)updateSettings(patch).then(()=>localStorage.setItem("sonora.lyricSettingsMigrated","1")).catch(()=>{});
      else localStorage.setItem("sonora.lyricSettingsMigrated","1");
    }}catch{}

    lyricMode = store.settings.lyric_mode || lyricMode;
    lyricSecondary = store.settings.lyric_secondary || "translation";
    timingMode = store.settings.word_mode || timingMode;
    initPlayerExtras();
    document.addEventListener("fullscreen-mode-changed", () => {
      follows.get("#lyric-drum")?.controller.reset();
      updateLyrics(); syncWordAnimation();
      if (store.settings.fullscreen_mode === "river") syncRiverLayout(activeLyric());
      else clearRiverInlineStyles(); // 行高钉住与字号反解只属于落川
      visualizers.forEach(v => v.resize());
      // 换背景模式是整页重排：直接落到当前句，不做滑动。
      scrollLyric("#lyric-drum", activeLyric(), { instant: true });
      document.dispatchEvent(new CustomEvent("player-render"));
    });
    // 落川列距随窗口尺寸（vw 字号）变化，resize 后重量测；鼓自身高度变化
    // （全屏层开合、compact 头部、遮挡恢复）由 ResizeObserver 兜底——window
    // resize 事件覆盖不到"元素从 display:none 变为可见"的场景。
    let riverResizeFrame = 0;
    const riverResync = () => {
      cancelAnimationFrame(riverResizeFrame);
      riverResizeFrame = requestAnimationFrame(() => syncRiverLayout(activeLyric()));
    };
    window.addEventListener("resize", () => {
      if (store.settings.fullscreen_mode !== "river" || !lyrics?.is_synced) return;
      riverResync();
    });
    new ResizeObserver(() => {
      if (store.settings.fullscreen_mode !== "river" || !lyrics?.is_synced) return;
      riverResync();
    }).observe($("#lyric-drum"));
    document.addEventListener("video-state-changed", () => { if (store.audioPlayer) playerView.onState(store.audioPlayer); });
    document.addEventListener("lyrics-display-changed", () => {
      const changed = lyricMode !== store.settings.lyric_mode || lyricSecondary !== store.settings.lyric_secondary || timingMode !== store.settings.word_mode;
      lyricMode = store.settings.lyric_mode; lyricSecondary = store.settings.lyric_secondary || "translation"; timingMode = store.settings.word_mode;
      if (changed) { renderLyrics(); updateLyrics(); }
      syncWordAnimation();
    });
    document.addEventListener("close-listening", () => toggleFull(false));
    document.addEventListener("settings-restored", () => { lyricMode = store.settings.lyric_mode; lyricSecondary = store.settings.lyric_secondary || "translation"; timingMode = store.settings.word_mode; renderLyrics(); syncWordAnimation(); });
    window.__TAURI__.event.listen("open-current-lyrics", () => toggleFull(true));
    window.__TAURI__.event.listen("lyrics-changed", event => document.dispatchEvent(new CustomEvent("lyrics-changed", { detail: event.payload })));
    // 歌手名按 credit 逐段渲染为链接（artist-credits.js），点击由 collections 全局委托处理；
    // 全屏页内点击会先派发 close-listening 收起全屏再跳页。
    $("#npf-album").addEventListener("click", () => { if (store.player?.track) { toggleFull(false); openAlbum(store.player.track.album, store.player.track.album_artist); } });
    [
      ["#btn-play", api.toggle],
      ["#btn-prev", api.prev],
      ["#btn-next", api.next],
      ["#npf-play", api.toggle],
      ["#npf-prev", api.prev],
      ["#npf-next", api.next],
    ].forEach(([id, fn]) => $(id).addEventListener("click", () => {
      if (store.videoPlayback) videoAction(fn === api.prev ? "prev" : fn === api.next ? "next" : "toggle");
      else call(fn);
    }));
    ["#btn-mode", "#npf-mode"].forEach((id) =>
      $(id).addEventListener("click", cycleMode),
    );
    ["#volume", "#npf-volume"].forEach((id) => {
      const input = $(id);
      input.setAttribute("aria-label", "音量");
      input.addEventListener("input", () => {
        const v = Number(input.value);
        if (store.videoPlayback) { store.videoPlayback.element.volume = v; return; }
        input.title = `音量 ${Math.round(v * 100)}%`;
        scheduleVolume(v);
      });
      input.addEventListener("change", async () => {
        clearTimeout(volumeTimer);
        const v = Number(input.value);
        if (store.videoPlayback) { store.videoPlayback.element.volume = v; return; }
        await call(api.setVolume, [v]);
        await updateSettings({ volume: v, ...(v > 0 ? { muted: false } : {}) });
      });
    });
    $("#np-open").addEventListener("click", () => store.videoPlayback ? navigate("video") : toggleFull(true));
    ["#btn-npf-close", "#btn-npf-close-bottom"].forEach(id => $(id).addEventListener("click", () => toggleFull(false)));
    $("#npf-cover-fullscreen").addEventListener("click", () => setCoverFullscreen(!coverOn()));
    ["pointermove", "pointerdown", "keydown"].forEach(type =>
      $("#np-full").addEventListener(type, coverWake, { passive: true }));
    ["#np-favorite", "#npf-favorite"].forEach((id) =>
      $(id).addEventListener("click", event => {
        if (store.player?.track) toggleFavorite(store.player.track.id, event.currentTarget);
      }),
    );
    document.addEventListener("favorite-changed", () => updateFavorites());
    $("#btn-lyrics-close").addEventListener("click", () => {
      $("#lyrics-panel").hidden = true;
      $("#btn-lyrics").setAttribute("aria-expanded", "false");
      $("#btn-lyrics").focus();
    });
    initListeningLayout(closeQueue);
    initQueue(()=>full);
    document.addEventListener("queue-layout-changed", () => requestAnimationFrame(() => {
      visualizers.forEach(v => v.resize());
      // 封面收起/展开后歌词区高度变了，等一帧量到新高度再对齐当前句。
      if (full && !follows.get("#lyric-drum")?.controller.manual) scrollLyric("#lyric-drum", activeLyric(), { instant: true });
    }));
    bindSeek("#seek-bar", "#seek-fill", "#seek-thumb");
    bindSeek("#npf-seek-bar", "#npf-seek-fill", "#npf-seek-thumb");
    bindLyrics("#lyrics-body", "#lyrics-return-current");
    bindLyrics("#lyric-drum", "#npf-return-current");
    $("#panel-lyric-mode").addEventListener("change", event => {
      const value = event.target.value;
      if (value === "romaji") setLyricMode("bilingual", "romaji");
      else setLyricMode(value, "translation");
    });
    ["#npf-lyric-settings", "#panel-lyric-settings"].forEach(id => $(id).addEventListener("click", openLyricSettings));
    $("#npf-translation").addEventListener("click", () => {
      const on = lyricMode === "bilingual" && lyricSecondary === "translation";
      setLyricMode(on ? "original" : "bilingual", "translation");
    });
    // 「音」与「译」共用副轨总开关，二选一（同时点亮会互相清掉）。
    // 没有罗马音轨时不禁用：点击给出明确原因，避免看起来像功能失效。
    $("#npf-romaji").addEventListener("click", () => {
      if (!romajiAvailable) {
        toast("当前歌词没有罗马音副轨：需要歌词内嵌罗马音标记，或同目录放 .romaji.lrc 文件。", "info", 5000);
        return;
      }
      const on = lyricMode === "bilingual" && lyricSecondary === "romaji";
      setLyricMode(on ? "original" : "bilingual", "romaji");
    });
    ["#npf-download-lyrics", "#panel-download-lyrics"].forEach(id => $(id).addEventListener("click", () => openLyricsDownload(store.player?.track)));
    // 插件停用/缺席时同步置灰播放页的快速下载入口（与菜单、右键入口保持一致）
    const syncOnlineLyricsButtons = () => {
      const ok = pluginsUsable();
      for (const id of ["#npf-download-lyrics", "#panel-download-lyrics"]) {
        const button = $(id);
        if (!button) continue;
        button.disabled = !ok;
        const label = ok ? "快速下载歌词" : "需要扩展插件（设置 → 插件管理）";
        button.title = label;
        button.setAttribute("aria-label", label);
      }
    };
    syncOnlineLyricsButtons();
    document.addEventListener("plugins-availability-changed", syncOnlineLyricsButtons);
    $("#btn-relocate").addEventListener("click", () => openRelocation(store.player?.track));

    ["#npf-more", "#btn-player-more"].forEach(id => $(id).addEventListener("click", event => openPlayerMenu(event.currentTarget)));
    document.addEventListener("open-player-menu", () => openPlayerMenu());
    document.addEventListener("lyrics-changed", event => {
      if (event.detail !== store.player?.track?.id) return;
      lyricTrack = null; lyricVersion++; ensureLyrics();
    });
    document.addEventListener("keydown", keyboard);
    document.addEventListener("visibilitychange", () => {
      syncWordAnimation();
      if (document.hidden) return;
      // 后台期间可能已切歌/推进到新的一句、动画被挂起：回到前台立即落位，
      // 不再等下一句或几秒后的自动读秒。
      const state = follows.get("#lyric-drum");
      if (full && state && !state.controller.manual) scrollLyric("#lyric-drum", activeLyric(), { instant: true });
    });
    let layoutFrame = 0;
    window.addEventListener("resize", () => {
      cancelAnimationFrame(layoutFrame);
      layoutFrame = requestAnimationFrame(() => {
        const follow = follows.get("#lyric-drum");
        if (full && !follow?.controller.manual) scrollLyric("#lyric-drum", activeLyric(), { instant: true });
      });
    });
    matchMedia("(prefers-reduced-motion: reduce)").addEventListener("change", () => {
      updateLyrics(); syncWordAnimation(); document.dispatchEvent(new CustomEvent("player-render"));
    });
    window.addEventListener("pagehide", () => cancelAnimationFrame(wordFrame), { once: true });
    updateFavorites();
  },
  onState(state) {
    store.audioPlayer = state;
    state = videoPlayerState(state);
    // Only a completed render can become the comparison baseline. A transient
    // exception during a track handoff must retry its title/lyrics next time.
    const previous = renderedState;
    store.player = state;
    const changed = !previous || previous.track?.id !== state.track?.id || previous.track?.path !== state.track?.path;
    if (!changed && previous.track?.cover_path !== state.track?.cover_path) {
      updateTrack(state.track); dynamicTheme.update(state.track);
    }
    if (changed || (pendingSeek && (Math.abs(state.position_ms - pendingSeek.target) < 1200 || performance.now() - pendingSeek.at > 5000))) {
      pendingSeek = null; seekPreview = null;
      seekHoverHiders.forEach((hide) => hide());
    }
    // A stale polling response must not move lyrics back while a seek is in flight.
    clockPosition = pendingSeek ? lyricClockPosition() : presentationClock.sync(state);
    if (changed) {
      updateTrack(state.track);
      dynamicTheme.update(state.track);
      lyricVersion++;
      lyrics = null;
      lyricTrack = null;
      lastLyric = -2;
      follows.forEach((f) => {
        f.scroller.cancel();
        f.controller.reset();
      });
      // 新歌从头来：直接归零，不等歌词读回来再滑。
      ["#lyric-drum", "#lyrics-body"].forEach(id => { $(id).scrollTop = 0; });
      followBlockedUntil = 0;
      renderLyrics();
      $("#npf-return-current").hidden = true;
      $("#lyrics-return-current").hidden = true;
      if (full || !$("#lyrics-panel").hidden) ensureLyrics();
    }
    const ready = Boolean(state.track || state.queue?.length);
    [
      ["#btn-play", state.playing],
      ["#npf-play", state.playing],
    ].forEach(([id, playing]) => {
      const b = $(id);
      setIcon(b, playing ? "pause" : "play");
      b.setAttribute("aria-label", playing ? "暂停" : "播放");
      b.disabled = !ready;
    });
    ["#btn-prev", "#btn-next", "#npf-prev", "#npf-next"].forEach(
      (id) => ($(id).disabled = !ready),
    );
    document.body.classList.toggle("npf-paused", !state.playing);
    const entry = MODES.find(([m]) => m === state.mode) || MODES[0];
    ["#btn-mode", "#npf-mode"].forEach((id) => {
      setIcon($(id), entry[1]);
      $(id).title = entry[2];
      $(id).setAttribute("aria-label", entry[2]);
    });
    ["#btn-mute", "#npf-mute"].forEach((id) => {
      setIcon($(id), state.muted ? "volume-x" : "volume-2");
      $(id).setAttribute("aria-label", `调整音量（右键静音${state.muted ? "，已静音" : ""}）`);
      $(id).setAttribute("aria-pressed", String(state.muted));
    });
    ["#volume", "#npf-volume"].forEach((id) => {
      const input = $(id);
      if (document.activeElement !== input)
        input.value = String(state.volume ?? 0.8);
      input.title = `音量 ${Math.round((state.volume ?? 0.8) * 100)}%`;
    });
    paintVolume(state.volume ?? .8);
    ["#btn-sound", "#npf-sound"].forEach(id => { $(id).textContent = !state.eq_enabled || state.eq?.every(v => v === 0) ? "标准" : "音效"; });
    if (changed || previous?.playing !== state.playing) document.dispatchEvent(new CustomEvent("player-track-changed"));
    const position = state.track ? (seekPreview ?? state.position_ms) : 0,
      duration = state.duration_ms || 0;
    [
      [
        "#time-current",
        "#time-total",
        "#seek-bar",
        "#seek-fill",
        "#seek-thumb",
      ],
      [
        "#npf-time-current",
        "#npf-time-total",
        "#npf-seek-bar",
        "#npf-seek-fill",
        "#npf-seek-thumb",
      ],
    ].forEach(([current, total, bar, fill, thumb]) => {
      $(current).textContent = fmtTime(position);
      $(total).textContent = fmtTime(duration);
      const pct = duration
        ? Math.max(0, Math.min(100, (position / duration) * 100))
        : 0;
      // 只写 transform：逐帧更新不触发布局，也不加过渡（否则永远滞后 200ms）。
      $(fill).style.transform = `scaleX(${pct / 100})`;
      $(thumb).style.left = `${pct}%`;
      $(bar).setAttribute("aria-valuemax", String(duration));
      $(bar).setAttribute("aria-valuenow", String(position));
      $(bar).setAttribute(
        "aria-valuetext",
        `${fmtTime(position)} / ${fmtTime(duration)}`,
      );
      $(bar).setAttribute("aria-disabled", String(!duration));
    });
    $("#badge-speed").hidden = Math.abs((state.speed ?? 1) - 1) < 0.01;
    $("#badge-speed").textContent = `${(state.speed ?? 1).toFixed(2)}×`;
    $("#badge-ab").hidden = !state.ab_loop;
    $("#badge-sleep").hidden = !state.sleep_timer;
    if (state.sleep_timer)
      $("#badge-sleep").textContent = fmtTime(state.sleep_timer * 1000);
    $("#silent-badge").hidden = Boolean(state.output_device);
    if (state.notice && state.notice !== notice) toast(state.notice, "error");
    notice = state.notice;
    $("#btn-relocate").hidden = !state.notice?.includes("文件已移动");
    updateLyrics();
    syncWordAnimation();
    updateQueue(state);
    updateFavorites();
    document.dispatchEvent(new CustomEvent("playback-state"));
    if (previous?.playing !== state.playing)
      document.dispatchEvent(new CustomEvent("player-render"));
    renderedState = state;
  },
  onSpectrum(bars) {
    visualizers.forEach((v) => v.push(bars));
  },
  wantsSpectrum() {
    return full && !store.settings?.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches;
  },
};
function updateTrack(track) {
  const title = track?.title || "选择一首歌曲开始听歌",
    artist = track?.artist || "",
    album = track?.album || "";
  ["#np-title", "#npf-lyrics-title"].forEach((id) => {
    swapText($(id), title);
    $(id).title = title;
  });
  ["#np-artist", "#npf-lyrics-artist"].forEach((id) => {
    const node = $(id);
    if (node.dataset.creditKey !== artist) {
      node.dataset.creditKey = artist;
      node.replaceChildren(...artistCreditNodes(artist || "未知歌手", { className: "entity-link" }));
    }
  });
  swapText($("#npf-album"), album);
  const coverUrl = track?.cover_path ? convertFileSrc(track.cover_path) : "";
  ["#np-cover", "#npf-lyrics-cover"].forEach((id) => {
    const img = $(id);
    img.onerror = () => {
      img.hidden = true;
    };
    swapCover(img, coverUrl);
  });
  const tier = audioQualityTier(track);
  const npQuality = $("#np-quality");
  if (npQuality.dataset.tier !== (tier || "")) {
    npQuality.dataset.tier = tier || "";
    const miniBadge = qualityBadge(track, 20);
    npQuality.replaceChildren(...(miniBadge ? [miniBadge] : []));
  }
  const tags = $("#npf-tags");
  const tagKey = JSON.stringify([tier, track?.format, track?.sample_rate, track?.bit_depth]);
  if (tags.dataset.tagKey !== tagKey) {
    tags.dataset.tagKey = tagKey;
    const badge = qualityBadge(track, 20);
    tags.replaceChildren(
      ...(badge ? [badge] : []),
      ...[
        track?.format,
        track?.sample_rate
          ? `${(track.sample_rate / 1000).toFixed(1)} kHz`
          : null,
        track?.bit_depth ? `${track.bit_depth}-bit` : null,
      ]
        .filter(Boolean)
        .map((t) => el("span", { class: "npf-tag" }, t)),
    );
    arrive(tags, { duration: 220, dy: 4 });
  }
}
function updateFavorites() {
  const track = store.player?.track,
    favorite = track && store.stats.get(track.id)?.favorite;
  ["#np-favorite", "#npf-favorite"].forEach((id) => {
    const b = $(id);
    b.disabled = !track || track.id.startsWith("video:");
    setIcon(b, "heart");
    b.classList.toggle("is-favorite", Boolean(favorite));
    b.setAttribute("aria-pressed", String(Boolean(favorite)));
    b.setAttribute(
      "aria-label",
      favorite ? "取消收藏当前歌曲" : "收藏当前歌曲",
    );
  });
}
let volumeTimer;
function scheduleVolume(v) {
  clearTimeout(volumeTimer);
  volumeTimer = setTimeout(() => call(api.setVolume, [v]), 70);
}
async function cycleMode() {
  const i = MODES.findIndex(([m]) => m === store.player?.mode);
  const next = MODES[(i + 1) % MODES.length][0];
  await call(api.setMode, [next]);
  await updateSettings({ mode: next });
}
function toggleFull(force) {
  const next = force ?? !full;
  if (next && store.videoPlayback) { navigate("video"); return; }
  if (next === full) return;
  closeFloating(false);
  full = next;
  const root = $("#np-full");
  const interruptedOpacity = fullExit ? getComputedStyle(root).opacity : null;
  const previousExit = fullExit;
  fullExit = null;
  previousExit?.cancel();
  listeningAnimations.forEach(animation => animation?.cancel());
  listeningAnimations = [];
  cancelCoverFlight();
  root.style.pointerEvents = "";
  $("#app").inert = full;
  document.body.classList.toggle("listening-open", full);
  syncQueueHost();
  if (full) {
    returnFocus = document.activeElement;
    root.hidden = false;
    hideContextMenu();
    $("#lyrics-panel").hidden = true;
    $("#btn-lyrics").setAttribute("aria-expanded", "false");
    // 重新打开全屏页视为全新视图：清除上一次的手动浏览状态，立即回跟当前句，
    // 避免“打开不自动同步 / 干等数秒才拉回”的残留体验。
    follows.get("#lyric-drum")?.scroller.cancel();
    follows.get("#lyric-drum")?.controller.follow();
    requestAnimationFrame(() => visualizers.forEach((v) => v.resize()));
    updateTrack(store.player?.track);
    ensureLyrics();
    lastLyric = -2;
    updateLyrics();
    // 全屏层刚获得真实高度：落川此前若在隐藏态被渲染过（鼓高 0 量不了），
    // 打开瞬间必须重算，否则烤进行内的垃圾断列会一直挂着。
    if (store.settings.fullscreen_mode === "river") syncRiverLayout(activeLyric());
    // 封面从播放条原位飞入全屏位置（FLIP）；无封面或降低动效时整体淡入
    const flight = flyCover($("#np-cover"), $("#npf-lyrics-cover"));
    if (interruptedOpacity !== null) listeningAnimations.push(animateMotion(root,
      [{ opacity: interruptedOpacity }, { opacity: 1 }], { duration: 150 }));
    else if (!flight) listeningAnimations.push(arrive(root, { duration: 240 }));
    [".npf-top", ".npf-panes", ".npf-bottom"].forEach((selector, i) =>
      listeningAnimations.push(arrive($(selector, root), { duration: 280, dy: 10, delay: 60 + i * 70 })));
    paintCoverButton();
    $("#btn-npf-close").focus();
  } else {
    $("#npf-background-panel").hidePopover();
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    coverCleanup();
    $("#app").inert = false;
    // 封面飞回播放条，页面同时淡出后隐藏
    flyCover($("#npf-lyrics-cover"), $("#np-cover"), { reverse: true });
    if (motionAllowed()) {
      root.style.pointerEvents = "none";
      const veil = fullExit = animateMotion(root, [{ opacity: 1 }, { opacity: 0 }], { duration: 150, easing: EASE_IN, fill: "forwards" });
      veil.finished.then(() => {
        if (fullExit !== veil || full) return;
        fullExit = null;
        root.hidden = true;
        root.style.pointerEvents = "";
        veil.cancel();
      }, () => {});
    } else root.hidden = true;
    if (returnFocus?.isConnected) returnFocus.focus();
  }
  document.dispatchEvent(new CustomEvent("player-render"));
  syncWordAnimation();
}
function keyboard(e) {
  if (
    e.defaultPrevented ||
    !$("#modal-mask").hidden ||
    document.querySelector(":popover-open") ||
    !$("#context-menu").hidden
  )
    return;
  if (e.key === "Escape" && document.fullscreenElement) return; // 浏览器先退出覆盖全屏，fullscreenchange 统一收尾
  if (e.key === "Escape") {
    if (!$("#queue-panel").hidden) {
      e.preventDefault();
      closeQueue();
      $(full ? "#npf-queue" : "#btn-queue").focus();
      return;
    }
    if (!$("#lyrics-panel").hidden) {
      e.preventDefault();
      $("#lyrics-panel").hidden = true;
      $("#btn-lyrics").setAttribute("aria-expanded", "false");
      $("#btn-lyrics").focus();
      return;
    }
    if (full) {
      e.preventDefault();
      toggleFull(false);
    }
    return;
  }
  if (full && e.key === "Tab") {
    const nodes = $$(
      "button:not(:disabled),[tabindex='0'],input,select",
      $("#np-full"),
    ).filter((n) => n.getClientRects().length);
    if (e.shiftKey && document.activeElement === nodes[0]) {
      e.preventDefault();
      nodes.at(-1)?.focus();
    } else if (!e.shiftKey && document.activeElement === nodes.at(-1)) {
      e.preventDefault();
      nodes[0]?.focus();
    }
    return;
  }
  if (e.target.matches("input,textarea,select,[contenteditable='true']"))
    return;
  if (
    e.code === "Space" &&
    !e.target.closest("button,[role='slider'],tr[data-id]")
  ) {
    e.preventDefault();
    if (store.videoPlayback) videoAction("toggle");
    else if (store.player?.track || store.player?.queue?.length) call(api.toggle);
  } else if (e.ctrlKey && e.code === "ArrowRight") {
    e.preventDefault();
    if (store.videoPlayback) videoAction("next"); else call(api.next);
  } else if (e.ctrlKey && e.code === "ArrowLeft") {
    e.preventDefault();
    if (store.videoPlayback) videoAction("prev"); else call(api.prev);
  } else if (!e.ctrlKey && !e.altKey && !e.metaKey && (e.code === "ArrowLeft" || e.code === "ArrowRight")) {
    // 视频页的 ←/→ 已在 video-controls.js 捕获阶段处理并 stopPropagation，这里只管音频。
    if (store.videoPlayback) return;
    e.preventDefault();
    const delta = (e.code === "ArrowRight" ? 5 : -5) * 1000;
    const duration = Number(store.player?.duration_ms || 0);
    const target = Math.max(0, Math.min(duration || Infinity, Number(store.player?.position_ms || 0) + delta));
    call(api.seek, [Math.round(target)]);
  } else if (!e.ctrlKey && !e.altKey && !e.metaKey && (e.code === "ArrowUp" || e.code === "ArrowDown")) {
    if (store.videoPlayback) return; // 视频页已由 videoShortcut 处理
    e.preventDefault();
    const step = e.code === "ArrowUp" ? 0.05 : -0.05;
    const next = Math.max(0, Math.min(1, Math.round((Number(store.settings?.volume ?? 0.8) + step) * 100) / 100));
    call(api.setVolume, [next]);
    updateSettings({ volume: next, ...(next > 0 ? { muted: false } : {}) });
  } else if (!e.ctrlKey && !e.altKey && !e.metaKey && e.code === "KeyM" && !store.videoPlayback) {
    e.preventDefault();
    const muted = !store.settings?.muted;
    call(api.setMuted, [muted]);
    updateSettings({ muted });
  } else if (!e.ctrlKey && !e.altKey && !e.metaKey && e.code === "KeyF" && !store.videoPlayback) {
    e.preventDefault();
    toggleFull(!full);
  } else if (e.ctrlKey && e.code === "KeyL" && !full) {
    e.preventDefault();
    $(".library-search-control").classList.add("search-open");
    $("#library-search-toggle").setAttribute("aria-expanded", "true");
    $("#library-search").focus();
  }
}

function openPlayerMenu(anchor) {
  const track = store.player?.track;
  const launch = task => () => { closeFloating(false); return task(); };
  const section = (title, items) => () => showFloating(title, actionList(items), { anchor, back: () => openPlayerMenu(anchor) });
  // 插件停用/缺席时在线入口置灰并说明原因，而不是点了才报错
  const lyricsOk = pluginsUsable() && !!track;
  const coversOk = pluginsUsable() && !!track;
  const root = actionList([
    { label: "播放工具", detail: "循环 · 速度 · 定时", icon: "sliders-horizontal", action: () => openTools(anchor) },
    { label: "声音与输出", detail: "设备 · 均衡器", icon: "headphones", action: () => openSound(anchor) },
    { label: "歌词", detail: "校准 · 来源 · 桌面歌词", icon: "captions", action: section("歌词", [
      { label: "歌词设置", detail: "时间校准 · 来源切换", icon: "sliders-horizontal", action: () => openLyricSettings(anchor) },
      { label: "桌面歌词", detail: store.settings.desktop_lyrics?.enabled ? "已开启" : "未开启", icon: "captions", action: launch(() => $("#btn-lyrics").click()) },
      { label: "下载 / 更换歌词", detail: lyricsOk ? undefined : "需要扩展插件（设置 → 插件管理）", icon: "download", disabled: !lyricsOk, action: launch(() => openLyricsDownload(track)) },
      { label: "导出歌词", icon: "file-text", disabled: !lyrics?.lines?.length, action: launch(() => call(api.exportLyrics, [lyrics])) },
    ]) },
    { label: "歌曲与文件", detail: "封面 · 文件位置", icon: "file-audio", disabled: !track, action: section("歌曲与文件", [
      { label: "补全 / 更换封面", detail: coversOk ? undefined : "在线搜索需要扩展插件", icon: "image-plus", action: launch(() => openCoverEditor(track)) },
      ...(track ? fileActions(track) : []).map(item => ({ ...item, action: launch(item.action) })),
    ]) },
    { label: "评分…", icon: "star", disabled: !track, action: launch(() => openRatingDialog(track)) },
    "-",
    { label: "后台控制", detail: "托盘 · 快捷键", icon: "keyboard", action: () => openBackground(anchor) },
  ]);
  showFloating("更多操作", root, { anchor });
}
function bindSeek(barId, fillId, thumbId) {
  const bar = $(barId),
    fill = $(fillId),
    thumb = $(thumbId);
  let pointer = null,
    pending = 0, dragTrack = null;
  const preview = (x) => {
    const r = bar.getBoundingClientRect(),
      pct = Math.max(0, Math.min(1, (x - r.left) / r.width));
    pending = Math.round(pct * (store.player?.duration_ms ?? 0));
    seekPreview = pending;
    paintSeekPreview(pending);
    fill.style.transform = `scaleX(${pct})`;
    thumb.style.left = `${pct * 100}%`;
  };
  // F10 悬停时间预览：只在悬停时展示气泡与位置标记，不改动播放进度；
  // 拖动、移出或换曲即清除。与拖动共用 pointermove，互不覆盖。
  const tip = el("span", { class: "seek-hover-tip", "aria-hidden": "true" });
  const tipTime = el("span", { class: "seek-hover-time" });
  const tipLyric = el("span", { class: "seek-hover-lyric" });
  tip.append(tipTime, tipLyric);
  const marker = el("span", { class: "seek-hover-marker", "aria-hidden": "true" });
  bar.append(marker, tip);
  // 悬停歌词只取原文：即便当前是双语模式，预览也不要把翻译混进小气泡。
  const lyricAt = ms => {
    const data = lyrics, lines = data?.lines;
    if (!lines?.length) return "";
    const pos = lyricPosition(data, ms);
    let i = 0;
    while (i + 1 < lines.length && lines[i + 1].time_ms <= pos) i++;
    return (lines[i]?.text || "").trim();
  };
  const hoverHide = () => {
    tip.classList.remove("show");
    marker.classList.remove("show");
  };
  const hoverShow = (x) => {
    const r = bar.getBoundingClientRect();
    const duration = store.player?.duration_ms ?? 0;
    if (!r.width || !duration) return hoverHide();
    const pct = Math.max(0, Math.min(1, (x - r.left) / r.width));
    marker.style.left = `${pct * 100}%`;
    tip.style.left = `${Math.max(4, Math.min(96, pct * 100))}%`;
    const target = Math.round(pct * duration);
    tipTime.textContent = fmtTime(target);
    tipLyric.textContent = lyricAt(target);
    tip.classList.add("show");
    marker.classList.add("show");
  };
  seekHoverHiders.add(hoverHide);
  bar.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || !store.player?.duration_ms) return;
    e.preventDefault();
    pointer = e.pointerId;
    pendingSeek = null;
    dragTrack = store.player.track?.id;
    bar.setPointerCapture(pointer);
    bar.classList.add("dragging");
    hoverHide();
    preview(e.clientX);
  });
  bar.addEventListener("pointermove", (e) => {
    if (pointer === e.pointerId) preview(e.clientX);
    else if (pointer === null) hoverShow(e.clientX);
  });
  bar.addEventListener("pointerup", async (e) => {
    if (pointer !== e.pointerId) return;
    if (dragTrack !== store.player?.track?.id) { pointer = null; seekPreview = null; return; }
    preview(e.clientX);
    pointer = null;
    bar.classList.remove("dragging");
    hoverShow(e.clientX);
    await performSeek(pending);
  });
  bar.addEventListener("pointercancel", () => {
    pointer = null;
    seekPreview = null;
    bar.classList.remove("dragging");
    hoverHide();
  });
  bar.addEventListener("lostpointercapture", () => { if (pointer !== null) { pointer = null; seekPreview = null; bar.classList.remove("dragging"); } });
  bar.addEventListener("pointerleave", hoverHide);
  bar.addEventListener("keydown", (e) => {
    if (
      !["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key) ||
      !store.player?.duration_ms
    )
      return;
    e.preventDefault();
    e.stopPropagation();
    const duration = store.player.duration_ms;
    const ms =
      e.key === "Home"
        ? 0
        : e.key === "End"
          ? duration
          : Math.max(
              0,
              Math.min(
                duration,
                (seekPreview ?? store.player.position_ms) +
                  (e.key === "ArrowRight" ? 5000 : -5000),
              ),
            );
    performSeek(ms);
  });
}
function paintSeekPreview(position) {
  const duration = store.player?.duration_ms || 0, percent = duration ? Math.max(0, Math.min(100, position / duration * 100)) : 0;
  ["", "npf-"].forEach(prefix => {
    $(`#${prefix}seek-fill`).style.transform = `scaleX(${percent / 100})`;
    $(`#${prefix}seek-thumb`).style.left = `${percent}%`;
    $(`#${prefix}time-current`).textContent = fmtTime(position);
    $(`#${prefix}seek-bar`).setAttribute("aria-valuenow", String(position));
  });
}
async function performSeek(position) {
  const target = Math.max(0, Math.min(position, Math.max(0, (store.player?.duration_ms || 0) - 200)));
  const serial = ++seekSerial;
  pendingSeek = { serial, target, at: performance.now() }; seekPreview = target; paintSeekPreview(target);
  clockPosition = target;
  presentationClock.sync({ ...store.player, position_ms: target }, true);
  updateLyrics(target); syncWordAnimation();
  try { if (store.videoPlayback) store.videoPlayback.element.currentTime = target / 1000; else await call(api.seek, [target]); }
  catch { if (pendingSeek?.serial === serial) {
    pendingSeek = null; seekPreview = null;
    clockPosition = presentationClock.sync(store.player, true);
    paintSeekPreview(clockPosition); updateLyrics(clockPosition); syncWordAnimation();
  } }
}
// 一行的进度（0–100%）：行内时间轴与悬停提示共用。
function lineProgress(index, position) {
  const from = lyrics.lines[index].time_ms,
    to = lyrics.lines[index + 1]?.time_ms ?? store.player?.duration_ms ?? from + 1;
  return Math.max(0, Math.min(100, ((lyricPosition(lyrics, position) - from) / Math.max(1, to - from)) * 100));
}
// 歌词容器的回跟：用户意图只认真实的输入事件（滚轮、触摸、方向键、中键拖拽、
// 键盘焦点移动）。scroll 事件本身不再用来猜“是不是用户在划”——自己发出的滚动、
// 后台补发的迟到事件、浏览器的滚动锚定都会触发它，靠它记账必然对不上账。
function bindLyrics(bodyId, returnId) {
  const body = $(bodyId),
    back = $(returnId),
    controller = new LyricFollow();
  const scroller = createLyricScroller({
    wrap: body,
    ratio: bodyId === "#lyric-drum" ? .41 : .5,
    rowAt: (index) => (bodyId === "#lyric-drum" ? $("#lyric-drum-inner") : body).children[index],
    // 隐藏中、歌曲开头、降低动效：不做滑动，直接落位。
    instant: () => document.hidden || clockPosition < 500 || !motionAllowed(),
  });
  const state = { controller, scroller, hintTimer: null, painted: -2 };
  follows.set(bodyId, state);
  const browse = () => {
    scroller.cancel();
    controller.browse(performance.now());
    back.hidden = !lyrics?.is_synced;
  };
  const hint = (e) => {
    const row = e.target.closest(".lyric-line");
    if (!row || !lyrics?.is_synced) return;
    // 进度条只随当前行更新；悬停到别的行时现算，时间轴照常显示。
    if (row.dataset.index && Number(row.dataset.index) !== lastLyric)
      row.style.setProperty("--line-progress", `${lineProgress(Number(row.dataset.index), lyricClockPosition())}%`);
    body.querySelectorAll(".hint").forEach((n) => n.classList.remove("hint"));
    row.classList.add("hint");
    body.classList.add("hints-visible");
    clearTimeout(state.hintTimer);
    state.hintTimer = setTimeout(
      () => body.classList.remove("hints-visible"),
      1600,
    );
  };
  body.addEventListener("pointermove", hint);
  body.addEventListener("pointerleave", () =>
    body.classList.remove("hints-visible"),
  );
  body.addEventListener("wheel", browse, { passive: true });
  body.addEventListener("touchstart", browse, { passive: true });
  // 中键拖拽平移由 middle-scroll.js 直接改 scrollTop，不经过滚轮事件。
  body.addEventListener("pointermove", (e) => { if (e.buttons & 4) browse(); });
  // 手动浏览期间，滚动事件只用来续期“还在划”：触摸惯性和原生平滑滚动会持续出事件。
  // 自己驱动的滑动不算——那不会出现在手动浏览期间。
  body.addEventListener("scroll", () => {
    if (controller.manual && !scroller.gliding) controller.lastInteraction = performance.now();
  }, { passive: true });
  body.addEventListener("pointerdown", (e) => {
    if (e.offsetX >= body.clientWidth - 16) browse();
  });
  body.addEventListener("keydown", (e) => {
    hint(e);
    if (
      ["ArrowDown", "ArrowUp", "PageDown", "PageUp", "Home", "End"].includes(
        e.key,
      )
    )
      browse();
  });
  // Tab 在歌词行之间移动焦点时，浏览器会把焦点行滚进来：这也是在浏览。
  body.addEventListener("focusin", (e) => {
    if (e.target.matches?.(":focus-visible")) browse();
  });
  back.addEventListener("click", () => {
    controller.follow();
    back.hidden = true;
    // 用当前时钟重算目标句：后台切歌后 lastLyric 可能还没跟上，
    // 按旧索引滚动等于“点了没反应”。
    const index = activeLyric();
    if (scrollLyric(bodyId, index >= 0 ? index : lastLyric)) controller.lastFollowed = index;
  });
}
async function seekLyric(index) {
  const line = lyrics?.lines[index],
    track = store.player?.track?.id;
  if (!line || !lyrics.is_synced) return;
  const target = lyricSeek(lyrics, line.time_ms, store.player?.duration_ms || Infinity);
  followBlockedUntil = performance.now() + 700;
  await performSeek(target);
  if (store.player?.track?.id !== track) return;
  // Resume explicitly: the polled snapshot can still say playing just after Pause.
  if (store.videoPlayback) { if (store.videoPlayback.element.paused) videoAction("toggle"); }
  else await call(api.resume);
  follows.forEach((f, id) => {
    f.controller.follow();
    f.controller.lastFollowed = index;
    $(
      id === "#lyric-drum" ? "#npf-return-current" : "#lyrics-return-current",
    ).hidden = true;
    scrollLyric(id, index);
  });
}
async function ensureLyrics() {
  if (store.videoPlayback) { lyricVersion++; lyricTrack = null; lyrics = null; renderLyrics("视频字幕请在视频播放器中设置"); return; }
  const id = store.player?.track?.id;
  if (!id) {
    lyrics = null;
    renderLyrics();
    return;
  }
  if (lyricTrack === id) return;
  lyricTrack = id;
  const version = ++lyricVersion;
  lyrics = null;
  renderLyrics("正在读取歌词…");
  try {
    const result = await api.getLyrics(id);
    if (version !== lyricVersion || store.player?.track?.id !== id) return;
    lyrics = result;
    lastLyric = -2;
    renderLyrics();
    updateLyrics();
  } catch (e) {
    if (version !== lyricVersion) return;
    lyricTrack = null;
    renderLyrics("歌词读取失败，请切换页面后重试");
  }
}
function setLyricMode(mode, secondary = lyricSecondary) {
  lyricMode = mode;
  lyricSecondary = secondary;
  try { localStorage.setItem("sonora.lyricMode", lyricMode); } catch {}
  updateSettings({lyric_mode:lyricMode, lyric_secondary:lyricSecondary});
  renderLyrics();
  updateLyrics();
  syncWordAnimation();
}
function renderLyrics(message) {
  const rows = lyrics?.lines || [];
  // 内容身份：曲目 + 歌词版本（切歌 / 下载新版本会变）；校准延迟与显示模式不改变它，
  // 因此那些重建不会重播整屏 stagger，只淡入新行。
  const entranceKey = `${store.player?.track?.id ?? ""}|${lyricVersion}|${message || ""}`;
  const freshLyrics = entranceKey !== lyricEntranceKey;
  lyricEntranceKey = entranceKey;
  const time = lyricPosition(lyrics, lyricClockPosition());
  lyricTimings = rows.map((_, i) => lineTiming(lyrics, i, store.player?.duration_ms, timingMode));
  wordRows.clear();
  const hasTranslation = !!lyrics?.translations?.length;
  const hasRomaji = !!lyrics?.romaji?.length;
  romajiAvailable = hasRomaji;
  const showTranslation = lyricMode === "bilingual" && lyricSecondary === "translation";
  const showRomaji = lyricMode === "bilingual" && lyricSecondary === "romaji" && hasRomaji;
  const modeSelect = $("#panel-lyric-mode");
  // 切歌后原曲没有罗马音时不把下拉框标成「原文 + 罗马音」，实际渲染的就是原文。
  const missingRomajiMode = lyricMode === "bilingual" && lyricSecondary === "romaji" && !hasRomaji;
  modeSelect.value = showRomaji ? "romaji" : missingRomajiMode ? "original" : lyricMode;
  const translationButton = $("#npf-translation");
  translationButton.disabled = !hasTranslation;
  translationButton.setAttribute("aria-pressed", String(showTranslation));
  translationButton.setAttribute("aria-label", showTranslation ? "隐藏翻译" : "显示翻译");
  translationButton.title = translationButton.disabled ? "当前歌词没有译文，可下载其他版本" : showTranslation ? "隐藏翻译" : "显示翻译";
  const romajiButton = $("#npf-romaji");
  // 不 disabled：无罗马音时仍可点击并给出原因（见 click 处理）。
  romajiButton.disabled = false;
  romajiButton.classList.toggle("is-unavailable", !hasRomaji);
  romajiButton.setAttribute("aria-disabled", String(!hasRomaji));
  romajiButton.setAttribute("aria-pressed", String(showRomaji));
  romajiButton.setAttribute("aria-label", hasRomaji ? (showRomaji ? "隐藏罗马音" : "显示罗马音") : "当前歌词没有罗马音");
  romajiButton.title = hasRomaji ? (showRomaji ? "隐藏罗马音" : "显示罗马音") : "当前歌词没有罗马音（需内嵌罗马音标记或同名 .romaji.lrc）";
  modeSelect.disabled = !hasTranslation && !hasRomaji;
  modeSelect.querySelector('option[value="bilingual"]').disabled = !hasTranslation;
  modeSelect.querySelector('option[value="romaji"]').disabled = !hasRomaji;
  [
    ["#lyrics-body", false],
    ["#lyric-drum-inner", true],
  ].forEach(([id, large]) => {
    const body = $(id);
    if (!rows.length) {
      body.replaceChildren(
        el(
          "p",
          { class: "lyrics-empty" },
          message || "暂无歌词",
          el(
            "span",
            { class: "lyrics-empty-hint" },
            "下载歌词后可离线查看",
          ),
          el("button", {class:"btn",disabled:!pluginsUsable(),title:pluginsUsable() ? undefined : "需要扩展插件（设置 → 插件管理）",onclick:()=>openLyricsDownload(store.player?.track)}, "下载歌词"),
        ),
      );
      return;
    }
    body.replaceChildren(
      ...rows.map((line, i) => {
        const display = lyricDisplay(lyrics, line, i, lyricMode, lyricSecondary);
        // S150：间奏以三颗低对比度跳动圆点代替「间奏」文字，点击不触发 seek。
        if (isInterlude(lyrics, i)) return el(
          "div",
          { class: `lyric-line interlude${large ? " lyric-main-line" : ""}`, dataset: { index: i } },
          el("span", { class: "interlude-dots", "aria-label": "间奏" },
            el("i", { class: "interlude-dot" }),
            el("i", { class: "interlude-dot" }),
            el("i", { class: "interlude-dot" })),
        );
        const textNode = () => {
          const timing = lyricTimings[i];
          // 落川保持整句单容器：均衡断列（river-col）要按列容量跨句均分，
          // 信笺才需要 letterPhrases 的句读分段。
          const phrases = large && lyrics.is_synced && store.settings.fullscreen_mode === "letter" ? letterPhrases(display.primary, timing.words) : [display.primary];
          const nodes = timing.words.map(word => {
            const node = el("span", { class: "lyric-word", "aria-hidden": "true" }, word.text);
            node.style.setProperty("--word-progress", `${(wordProgress(word, time) * 100).toFixed(2)}%`);
            node.style.setProperty("--word-reveal", letterClarity(word, time).toFixed(3));
            node.style.setProperty("--word-preview", letterPreview(word, time).toFixed(3));
            return node;
          });
          let cursor = 0;
          const original = el("span", {class:`lyric-original${phrases.length > 1 ? " letter-split" : ""}`},
            ...phrases.map(phrase => {
              const words = [];
              let length = 0;
              while (cursor < nodes.length && length < phrase.length) {
                const node = nodes[cursor++]; words.push(node); length += node.textContent.length;
              }
              return el("span", {class:"lyric-phrase"}, ...(nodes.length ? words : [phrase]));
            }));
          // One accessible sentence, regardless of how many graphemes are painted.
          original.setAttribute("aria-label", display.primary);
          return display.secondary ? [original,el("span",{class:"lyric-translation"},display.secondary)] : [original];
        };
        if (!lyrics.is_synced)
          return el("div", { class: `lyric-line plain ${display.secondary ? "bilingual" : ""}` }, ...textNode());
        const text = display.primary,
          time = fmtTime(lyricSeek(lyrics, line.time_ms, store.player?.duration_ms || Infinity));
        return el(
          "div",
          {
            class: `lyric-line ${large ? "lyric-main-line" : ""} ${display.secondary ? "bilingual" : ""}`,
            dataset: { index: i },
          },
          el(
            "span",
            { class: "lyric-cue", "aria-hidden": true },
            el("span", {}, time),
            el("span", { class: "lyric-cue-bar" }),
          ),
          el(
            "button",
            {
              class: "lyric-text",
              "aria-label": `从 ${time} 播放：${text}`,
              onclick: () => seekLyric(i),
            },
            ...textNode(),
          ),
          el(
            "button",
            {
              class: "lyric-play",
              "aria-label": `播放第 ${i + 1} 句 · ${time}`,
              onclick: () => seekLyric(i),
            },
            icon("play"),
          ),
        );
      }),
    );
    wordRows.set(id, { rows:[...body.children].map(row=>({row,words:[...row.querySelectorAll(".lyric-word")]})), active:-1 });
    // 只有新曲目 / 新歌词版本才编排首屏；其余重建（校准延迟、显示模式、设置恢复）
    // 只淡入新增行，不重跑整屏位移 stagger。
    if (freshLyrics && !message) {
      stagger([...body.children], { duration: DUR_ENTER, dy: DY_M, step: 10, cap: 12 });
    } else {
      contentEntrance([...body.children], body);
    }
  });
  // 歌词重建（切歌、换显示方式、校准延迟）后仍在跟随时，直接落到当前句：不闪一下
  // 开头，也不依赖出帧。手动浏览中则保持原位。
  if (lyrics?.is_synced) {
    const current = activeLyric();
    follows.forEach((state, id) => {
      state.painted = -2; // 行是新的，类名与进度要重新落。
      if (state.controller.manual) return;
      if (scrollLyric(id, current, { instant: true })) state.controller.lastFollowed = current;
    });
  } else follows.forEach((state) => { state.painted = -2; });
  if (store.settings.fullscreen_mode === "river") {
    riverCenter = -1; // 新歌新句：即使行序相同也重新瀑落。
    syncRiverLayout(activeLyric());
  }
  syncWordAnimation();
}
function activeLyric(position = lyricClockPosition()) {
  if (!lyrics?.is_synced || !store.player) return -1;
  const pos = lyricPosition(lyrics, position);
  let lo = 0,
    hi = lyrics.lines.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (lyrics.lines[mid].time_ms <= pos) lo = mid + 1;
    else hi = mid;
  }
  return Math.max(0, lo - 1);
}
// 落川槽位（川字三列）：主列居中，过去句在右、未来句在左（古法右起，时间向左
// 流），其余留白不显。列距按主列与邻列实际宽度量测（双语列更宽）；换主列时
// 对新句触发"瀑落"入场。
let riverCenter = -1;
// 均衡断列 + 字号反解：字号随句字数自适应（inline 写在 .lyric-text 上，元素级
// 必胜）；长句按列容量均衡分成 river-col（块流自右向左续列），文字节点顺序
// 不变，逐字填充不受影响。
// 行高钉住：槽位行是 top:5x% 的绝对定位竖排盒，shrink-to-fit 的可用高度只有
// "容器高 − top 偏移"（≈半屏），远小于列容量假设的整屏 ×.92——超出部分被
// 浏览器在任意字上强制折行，产生孤字列（主句孤出一个假名、译文孤出一两字，
// 多语言混排时断点更随机）。按真实列高把行高钉住后自然折行永不触发；译文
// 列同样均衡断列，不再孤悬。列容量与行高共用同一字宽公式（×1.12 = 字号 +
// .12em 字距），列高 ≤ 行高 ⇒ 不折行是构造保证而非巧合。
function balanceRiverColumns(row, slot, availH) {
  const phrase = row.querySelector(".lyric-phrase");
  const text = row.querySelector(".lyric-text");
  if (!phrase || !text) return;
  phrase.querySelectorAll(":scope > .river-col, :scope > .river-seg")
    .forEach(node => node.replaceWith(...node.childNodes));
  const words = [...phrase.children];
  const fit = riverFit(phrase.textContent.length, slot, availH, innerWidth);
  text.style.fontSize = `${fit.fontSize}px`;
  const advance = fit.fontSize * 1.12;
  const capacity = Math.max(3, Math.floor((availH * .92) / advance));
  let maxColChars = phrase.textContent.length;
  if (maxColChars > capacity) {
    // 断列单元：优先用既有逐字 span（保逐字填充进度）；整句歌词（无逐字
    // 节点）按感知词段现切，拉丁词不拆、CJK 按词/字。
    const units = words.length ? words
      : riverSegments(phrase.textContent).map(seg => el("span", { class: "river-seg" }, seg));
    const weights = units.map(unit => [...unit.textContent].length);
    let cursor = 0;
    for (const count of riverGroupsWeighted(weights, capacity)) {
      const col = el("span", { class: "river-col" });
      col.append(...units.slice(cursor, cursor + count));
      phrase.append(col);
      cursor += count;
    }
    maxColChars = Math.max(...[...phrase.querySelectorAll(":scope > .river-col")].map(col => col.textContent.length));
  }
  // 译文列同样均衡断列（.72em 字号下重算容量），消灭"不休"式孤字尾列。
  let trHeight = 0;
  const translation = row.querySelector(".lyric-translation");
  if (translation) {
    const trText = translation.textContent;
    const trFontSize = parseFloat(getComputedStyle(translation).fontSize) || fit.fontSize * .72;
    const trAdvance = trFontSize * 1.12;
    const trCapacity = Math.max(3, Math.floor((availH * .92) / trAdvance));
    const segments = riverSegments(trText);
    if (segments.length > trCapacity) {
      const cols = [];
      let cursor = 0;
      for (const count of riverGroupsWeighted(segments.map(seg => [...seg].length), trCapacity)) {
        const col = el("span", { class: "river-col" });
        col.append(...segments.slice(cursor, cursor + count));
        cols.push(col);
        cursor += count;
      }
      translation.replaceChildren(...cols);
    } else {
      translation.replaceChildren(trText); // 还原纯文本，避免上轮断列残留
    }
    const trCols = [...translation.querySelectorAll(":scope > .river-col")];
    // 无断列时按字数（非词段数）计列高：短句长译文时行高才够，译文不被折。
    const trMaxChars = trCols.length ? Math.max(...trCols.map(col => col.textContent.length)) : [...trText].length;
    trHeight = trMaxChars * trAdvance;
  }
  const rowHeight = Math.min(Math.max(maxColChars * advance, trHeight) * 1.02, availH * .98);
  row.style.minHeight = `${Math.round(rowHeight)}px`;
}
// 离开落川时清掉行内钉高与字号反解（两者都是元素级声明，会泄漏进其他模式）。
function clearRiverInlineStyles(rows = [...$("#lyric-drum-inner").children]) {
  for (const row of rows) {
    row.style.minHeight = "";
    row.querySelector(".lyric-text")?.style.removeProperty("font-size");
  }
}
function syncRiverLayout(active, rows = [...$("#lyric-drum-inner").children]) {
  if (store.settings.fullscreen_mode !== "river") return;
  // 鼓没有真实高度（全屏层 display:none、窗口最小化）时量不了列容量，
  // 退化值会把"逐词成列"的垃圾断列烤进行内样式；跳过，等 ResizeObserver
  // 在获得尺寸时唤醒重算。
  if (!$("#lyric-drum").clientHeight) return;
  if (!lyrics?.is_synced || active < 0) {
    // 无同步歌词：清槽位回退为静置竖排（前奏时主列缺位，画面留白也是构图）。
    rows.forEach((row) => {
      if (row.dataset.river) delete row.dataset.river;
      if (row.style.getPropertyValue("--river-x")) row.style.setProperty("--river-x", "");
      row.style.minHeight = "";
    });
    riverCenter = -1;
    return;
  }
  rows.forEach((row, i) => {
    const slot = riverSlot(i, active),
      prev = row.dataset.river || "hidden";
    if (prev === slot) return;
    row.dataset.river = slot;
    if (slot === "hidden") {
      // 原地淡出：保留离位时的 --river-x（不回中央）。
      return;
    }
    row.style.setProperty("--river-x", RIVER_X[slot]);
    if (prev === "hidden" && slot !== "center") {
      // 原地淡入：跳过 transform 过渡，避免从上次位置滑入。
      row.classList.add("river-jump");
      requestAnimationFrame(() => requestAnimationFrame(() => row.classList.remove("river-jump")));
    }
  });
  const center = rows[active];
  const neighbor = rows[active - 1] || rows[active + 1] || center;
  // 显示中的行先字号反解 + 均衡断列（主列 ≤3 列、侧列 ≤2 列），再量列距。
  const availH = $("#lyric-drum").clientHeight;
  for (const [slot, row] of [["center", center], ["right", rows[active - 1]], ["left", rows[active + 1]]]) {
    if (row) balanceRiverColumns(row, slot, availH);
  }
  // 间奏主列只有三个点，宽度远小于文本行；直接拿它算列距会把左右邻列挤到中间。
  // 量测时回退到最近的非间奏文本行，保证整段间奏期间构图不跳。
  const rowWidth = (row) =>
    row && !row.classList.contains("interlude") ? row.getBoundingClientRect().width : 0;
  const centerWidth = rowWidth(center) || rowWidth(neighbor);
  const neighborWidth = rowWidth(neighbor) || centerWidth;
  const stride = riverStride(centerWidth, neighborWidth);
  $("#np-full").style.setProperty("--river-stride", `${Math.round(stride)}px`);
  if (riverCenter !== active) {
    riverCenter = active;
    if (!store.settings?.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      center.classList.remove("river-arriving");
      void center.offsetWidth; // 重启动画
      center.classList.add("river-arriving");
      setTimeout(() => center.classList.remove("river-arriving"), 760);
    }
  }
}
// 回到某一行。instant 直接落位；否则自驱动滑动——帧被挂起或到点都会兜底落位
// （见 lyric-scroll.js）。信笺只显一句、落川主列恒居中，两者都不需要滚动。
function scrollLyric(bodyId, index, { instant = false } = {}) {
  const mode = store.settings.fullscreen_mode;
  if (bodyId === "#lyric-drum" && lyrics?.is_synced && (mode === "letter" || mode === "river")) return true;
  return follows.get(bodyId)?.scroller.moveTo(index, { instant }) ?? false;
}
function updateLyrics(position = lyricClockPosition()) {
  const active = activeLyric(position);
  lastLyric = active;
  $("#npf-spectrum").hidden = !store.settings?.viz_enabled;
  const synced = Boolean(lyrics?.is_synced),
    playing = Boolean(store.player?.playing),
    now = performance.now(),
    mode = store.settings.fullscreen_mode;
  [
    ["#lyrics-body", "#lyrics-body", "#lyrics-return-current"],
    ["#lyric-drum-inner", "#lyric-drum", "#npf-return-current"],
  ].forEach(([inner, wrap, back]) => {
    const state = follows.get(wrap);
    const rows = $(inner).children;
    // 只写会变化的四行（当前、下一句、上一个当前及其下一句）。每次状态推送都
    // 全量改类名和自定义属性，会让整列歌词跟着重新计算样式。
    const touched = state
      ? [active, active + 1, state.painted, state.painted + 1]
      : Array.from({ length: rows.length }, (_, i) => i);
    for (const i of touched) {
      const row = rows[i];
      if (!row) continue;
      row.classList.toggle("active", i === active);
      row.classList.toggle("upcoming", i === active + 1);
      if (!synced || !lyrics.lines[i]) continue;
      row
        .querySelector(".lyric-text")
        ?.setAttribute("aria-current", i === active ? "true" : "false");
      const progress = i === active ? lineProgress(i, position) : 0;
      row.style.setProperty("--line-progress", `${progress}%`);
    }
    if (state) state.painted = active;
    if (
      !state ||
      (wrap === "#lyric-drum" && synced && (mode === "letter" || mode === "river")) ||
      !$(wrap).getClientRects().length ||
      now < followBlockedUntil
    )
      return;
    if (state.controller.shouldFollow(playing, active, now)) {
      // 行还没渲染/容器不可见时滚动会落空；把已跟进标记撤回，下一次推送还能重试。
      if (!scrollLyric(wrap, active)) state.controller.lastFollowed = -2;
    } else if (!state.controller.manual) {
      // 自愈：没在手动浏览，位置却不在当前句——后台期间动画被挂起、布局变了、
      // 错过的事件，都在这里直接摆正，不用等下一句才被拉回去。
      state.scroller.reconcile(active);
    }
    $(back).hidden = !state.controller.manual || !synced;
  });
  paintWords(position);
}

function paintWords(position) {
  const active = activeLyric(position), time = lyricPosition(lyrics, position);
  const timing = lyricTimings[active];
  const fullRoot = $("#np-full");
  const reveal = !!lyrics?.is_synced && timingMode !== "line" && !!store.player?.playing && !store.settings?.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (fullRoot.dataset.wordReveal !== String(reveal)) fullRoot.dataset.wordReveal = String(reveal);
  if (store.settings.fullscreen_mode === "letter") {
    const line = lyrics?.lines[active];
    const display = line ? lyricDisplay(lyrics, line, active, lyricMode, lyricSecondary) : null;
    const density = display ? letterDensity(display.primary, display.secondary) : "normal";
    if (fullRoot.dataset.lyricDensity !== density) fullRoot.dataset.lyricDensity = density;
  }
  const label = !lyrics?.is_synced ? "行显示" : timing?.level === "native" ? "原生逐字" : timing?.level === "simulated" ? "模拟逐字" : "行高亮";
  const delay = lyrics?.user_delay_ms || 0;
  const status = $("#lyric-timing-status");
  const statusText = lyrics?.lines.length ? `${label}${delay ? ` · 延迟 ${delay > 0 ? "+" : ""}${(delay/1000).toFixed(1)}s` : ""}` : "";
  if (status.textContent !== statusText) status.textContent = statusText;
  for (const [id, cached] of wordRows) {
    if (!$(id).getClientRects().length) continue;
    if (cached.active !== active) {
      const previous = cached.rows[cached.active]?.row;
      previous?.classList.remove("active");
      previous?.querySelector(".lyric-text")?.setAttribute("aria-current", "false");
      const row = cached.rows[active]?.row;
      row?.classList.add("active");
      row?.querySelector(".lyric-text")?.setAttribute("aria-current", "true");
      cached.active = active;
      cached.rows.forEach(({row}, i) => row.classList.toggle("upcoming", i === active + 1));
      if (id === "#lyric-drum-inner") {
        if (store.settings.fullscreen_mode === "river") syncRiverLayout(active);
        let translation = $("#letter-translation");
        if (!translation) { translation = el("div", { id: "letter-translation", "aria-live": "off" }); $("#lyric-drum").append(translation); }
        const text = lyrics?.lines[active] && !isInterlude(lyrics, active)
          ? lyricDisplay(lyrics, lyrics.lines[active], active, lyricMode, lyricSecondary).secondary
          : "";
        if (translation.textContent !== text) {
          translation.textContent = text;
          if (!store.settings.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches) translation.animate([{ opacity: 0, transform: "translateY(-6px)" }, { opacity: 1, transform: "none" }], { duration: 250 });
        }
      }
      if (id === "#lyric-drum-inner" && store.settings.fullscreen_mode === "letter") $("#lyric-drum").scrollTop = 0;
    }
    if (id === "#lyric-drum-inner" && store.settings.fullscreen_mode === "letter") {
      const row = cached.rows[active]?.row, line = lyrics?.lines[active];
      const motion = lyrics?.is_synced && !store.settings?.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches;
      if (row && line) {
        const next = lyrics.lines.slice(active + 1).find(item => item.time_ms > line.time_ms)?.time_ms;
        const depth = motion ? letterDepth(line.time_ms, next ?? store.player?.duration_ms ?? line.time_ms + 4000, time) : { scale: 1, opacity: 1 };
        if (!store.player?.playing) depth.opacity = 1;
        row.style.setProperty("--letter-scale", depth.scale.toFixed(4));
        row.style.setProperty("--letter-opacity", depth.opacity.toFixed(4));
      }
    }
    cached.rows[active]?.words.forEach((node, i) => {
      if (!timing?.words[i]) return;
      const progress = wordProgress(timing.words[i], time);
      const value = `${(progress*100).toFixed(2)}%`;
      if (node.style.getPropertyValue("--word-progress") !== value) node.style.setProperty("--word-progress", value);
      if (id === "#lyric-drum-inner" && store.settings.fullscreen_mode === "letter") {
        const clarity = letterClarity(timing.words[i], time).toFixed(3);
        if (node.style.getPropertyValue("--word-reveal") !== clarity) node.style.setProperty("--word-reveal", clarity);
        const preview = letterPreview(timing.words[i], time).toFixed(3);
        if (node.style.getPropertyValue("--word-preview") !== preview) node.style.setProperty("--word-preview", preview);
      }
    });
  }
}

function syncWordAnimation() {
  cancelAnimationFrame(wordFrame); wordFrame = 0;
  const visible = !document.hidden && (full || !$("#lyrics-panel").hidden);
  // 游戏全屏时主窗被完全遮挡（透明窗不参与遮挡检测），逐字 rAF 让路，靠下一次状态推送自然恢复。
  if (!visible || store.fullscreen_game || !store.player?.playing || !lyrics?.is_synced || (timingMode === "line" && store.settings.fullscreen_mode !== "letter") || store.settings?.reduce_motion || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const tick = () => {
    paintWords(lyricClockPosition());
    wordFrame = requestAnimationFrame(tick);
  };
  wordFrame = requestAnimationFrame(tick);
}

function openLyricSettings(anchor) {
  const trackId = store.player?.track?.id;
  // 显示语言用左下角翻译开关、高亮方式自动选择（进阶项在设置页），面板只留
  // 时间校准与歌词来源——单行步进器替代“输入框+双微调+归零”三套并存。
  const status = el("p", {class:"muted small","aria-live":"polite"});
  let writes = Promise.resolve();
  const offsetMs = () => Math.round(Number(lyrics?.user_delay_ms || 0));
  const paintDelay = () => {
    const ms = offsetMs();
    delayValue.textContent = `${ms >= 0 ? "+" : "−"}${Math.abs(ms / 1000).toFixed(1)} 秒`;
    zero.hidden = ms === 0;
    const off = !lyrics?.lines?.length;
    minus.disabled = plus.disabled = zero.disabled = off;
  };
  const apply = (delta) => {
    writes = writes.catch(() => {}).then(async () => {
      if (trackId !== store.player?.track?.id) {status.textContent="歌曲已切换，请重新打开歌词设置";return;}
      try {
        lyrics = await call(api.adjustLyricsDelay,[trackId,delta]);
        if (trackId !== store.player?.track?.id) return;
        paintDelay(); renderLyrics(); updateLyrics(); status.textContent="已即时保存";
      } catch { status.textContent="保存失败，请重试"; }
    });
    return writes;
  };
  const reset = () => {
    writes = writes.catch(() => {}).then(async () => {
      if (trackId !== store.player?.track?.id) {status.textContent="歌曲已切换，请重新打开歌词设置";return;}
      try {
        lyrics = await call(api.setLyricsDelay,[trackId,0]);
        if (trackId !== store.player?.track?.id) return;
        paintDelay(); renderLyrics(); updateLyrics(); status.textContent="已归零";
      } catch { status.textContent="保存失败，请重试"; }
    });
    return writes;
  };
  // 长按连发：按住 0.4s 后每 0.12s 一步；点按仍走 click，按住期间的 click 被抑制。
  const holdRepeat = (button, fn) => {
    let timer = 0, interval = 0, held = false;
    const stop = () => { clearTimeout(timer); clearInterval(interval); timer = interval = 0; };
    button.addEventListener("pointerdown", e => {
      if (e.button !== 0 || button.disabled) return;
      held = false;
      timer = setTimeout(() => { held = true; fn(); interval = setInterval(fn, 120); }, 420);
    });
    ["pointerup", "pointerleave", "pointercancel"].forEach(type => button.addEventListener(type, stop));
    button.addEventListener("click", e => { if (held) { e.preventDefault(); held = false; } else fn(); });
  };
  const minus = el("button",{class:"btn","aria-label":"歌词提前 0.1 秒",title:"提前 0.1 秒"},"−");
  const plus = el("button",{class:"btn","aria-label":"歌词延后 0.1 秒",title:"延后 0.1 秒"},"＋");
  const delayValue = el("span",{class:"delay-value","aria-live":"polite"},"0.0 秒");
  const zero = el("button",{class:"btn","aria-label":"归零",title:"归零"},"归零");
  holdRepeat(minus, () => apply(-100));
  holdRepeat(plus, () => apply(100));
  zero.onclick = () => reset();
  paintDelay();
  const root = el("div",{class:"compact-form"},
    el("section",{class:"compact-section"},el("div",{class:"compact-section-title"},"当前歌曲 · 时间校准"),
      el("div",{class:"compact-buttons compact-stepper"},minus,delayValue,plus,zero),
      el("p",{class:"muted small"},"点按 ±0.1 秒，长按连发；范围 ±30 秒，调整即时保存。"),status),
    el("button",{class:"btn",disabled:!trackId || !pluginsUsable(),title:pluginsUsable() ? undefined : "需要扩展插件（设置 → 插件管理）",onclick:()=>{closeFloating(false);openLyricsDownload(store.player?.track);}},"歌词来源与下载…"),
    el("button",{class:"btn",disabled:!trackId,onclick:()=>{closeFloating(false);importTrackLyrics(store.player?.track);}},"导入歌词文件…"));
  const checkTrack = () => {
    if (trackId === store.player?.track?.id) return;
    root.querySelectorAll(".compact-section button").forEach(node => { node.disabled = true; });
    status.textContent = "歌曲已切换，请重新打开以校准当前歌曲";
  };
  document.addEventListener("playback-state", checkTrack);
  showFloating("歌词设置",root,{anchor,back:()=>document.dispatchEvent(new CustomEvent("open-player-menu")),onClose:()=>document.removeEventListener("playback-state",checkTrack)});
}
