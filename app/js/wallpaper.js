// 动态壁纸分发：
// - video：WebView 原生 <video> 静音循环；
// - scene：WebGL2 分层平面实时渲染（scene-renderer.js）；
// - picture：由 appearance.js 的静态背景链路处理，这里只负责清场。
//
// 三档吞吐（对齐 Wallpaper Engine 的调度思路）：
//   RUNNING  可见且前台，正常解码/渲染；
//   PAUSED   被别的程序铺满屏幕 —— 停帧停解码，保留资源，回来瞬时恢复；
//   LOADING  完全不可见且可能久（全屏播放页、全屏游戏、托盘、遮挡超 60s）——
//            删纹理、释放解码器，回来重建。
// 只有 LOADING 真正把内存还给系统；PAUSED 的价值是零开销且无感。
// 遮挡先暂停、持续 60s 才卸载：避免"切一下浏览器就重建"的抖动。
import { api, convertFileSrc } from "./api.js";
import { store } from "./store.js";
import { updateSettings } from "./settings-state.js";
import { toast } from "./ui.js";
import { restoreSceneWallpaper, disposeSceneWallpaper, pauseSceneWallpaper, resumeSceneWallpaper } from "./scene-renderer.js";

const UNLOAD_AFTER_MS = 60_000;
const LOADING = 2, PAUSED = 1, RUNNING = 0;

let videoVersion = 0;
let level = LOADING;
let unloadTimer = 0;
let restoring = false;

const videoEl = () => document.getElementById("wallpaper-video");
const wallpaperKind = () => store.settings?.wallpaper?.kind;
const wallpaperEnabled = () => store.settings?.wallpaper_enabled !== false;
const wantedVideo = () => wallpaperEnabled() && wallpaperKind() === "video" && !!store.settings.wallpaper.media_path;
const wantedScene = () => wallpaperEnabled() && wallpaperKind() === "scene" && !!store.settings.wallpaper.media_path;

const reveal = (video) => {
  video.hidden = false;
  document.documentElement.classList.add("has-video-background");
};

// 这几层都完全不透明地盖住整窗，壁纸不可能被看到 —— 卸载不会露底。
// 全屏播放页（#np-full 背景 var(--scene-base)）、全屏游戏、窗口不可见，都是如此；
// fullscreen_mode === "skin" 时壁纸是皮肤的一部分，必须保留。
const hiddenByOwnUi = () =>
  document.hidden ||
  document.body.classList.contains("fullscreen-game") ||
  (document.body.classList.contains("listening-open") && store.settings?.fullscreen_mode !== "skin");

const mustUnload = () => !wallpaperEnabled() || !!store.settings?.reduce_motion || hiddenByOwnUi();
const blockedByOtherApp = () => !!store.foreground_cover;

function pauseWallpaper() {
  if (level !== RUNNING) return;
  level = PAUSED;
  const video = videoEl();
  if (video && !video.paused) video.pause();
  pauseSceneWallpaper();
}

function unloadWallpaper() {
  clearTimeout(unloadTimer);
  unloadTimer = 0;
  if (level === LOADING) return;
  level = LOADING;
  clearVideo();
  disposeSceneWallpaper();
  document.documentElement.classList.remove("has-video-background");
}

function resumeWallpaper() {
  if (level === RUNNING) return;
  if (level === LOADING) { restoreWallpaper(); return; }
  level = RUNNING;
  const video = videoEl();
  if (video?.getAttribute("src")) {
    video.play().then(() => { if (level === RUNNING) reveal(video); }).catch(() => {});
  }
  resumeSceneWallpaper();
}

// 所有信号（可见性 / 全屏 / 听歌页 / 前台覆盖 / 设置变更）都收敛到这里算档位，
// 避免各监听器各写一套状态导致互相覆盖。
function evaluate() {
  if (restoring) return;
  if (mustUnload()) { unloadWallpaper(); return; }
  if (blockedByOtherApp()) {
    pauseWallpaper();
    if (!unloadTimer && level === PAUSED) {
      unloadTimer = setTimeout(() => { unloadTimer = 0; unloadWallpaper(); }, UNLOAD_AFTER_MS);
    }
    return;
  }
  clearTimeout(unloadTimer);
  unloadTimer = 0;
  if (level === LOADING) restoreWallpaper();
  else resumeWallpaper();
}

function clearVideo() {
  const video = videoEl();
  if (!video) return;
  video.pause();
  video.removeAttribute("src");
  video.load();
  video.hidden = true;
  document.documentElement.classList.remove("has-video-background");
}

export async function restoreWallpaper() {
  if (restoring) return;
  restoring = true;
  const version = ++videoVersion;
  // 每次恢复都先彻底停掉上一路，避免切换壁纸时画面叠加/两路渲染同时跑。
  clearVideo();
  disposeSceneWallpaper();
  let ready = false;

  try {
    if (wantedScene()) {
      try {
        await restoreSceneWallpaper(store.settings.wallpaper.media_path);
        if (version !== videoVersion) { disposeSceneWallpaper(); return; }
        // scene 层的样式类由渲染器自身管理，复用 video 的可读性样式。
        document.documentElement.classList.add("has-video-background");
        ready = true;
      } catch (error) {
        // 旧版清单（字段不完整）无法正确渲染，按来源目录静默重新解包一次再重试。
        if (error?.code === "scene-manifest-outdated" && store.settings.wallpaper?.source_folder) {
          try {
            const manifest = await api.prepareScene(store.settings.wallpaper.source_folder);
            const mediaPath = manifest.manifestPath || "";
            if (!mediaPath) throw new Error("重新解包失败");
            await updateSettings({ wallpaper: { ...store.settings.wallpaper, title: manifest.title || store.settings.wallpaper.title, media_path: mediaPath } });
            await restoreSceneWallpaper(mediaPath);
            if (version !== videoVersion) { disposeSceneWallpaper(); return; }
            document.documentElement.classList.add("has-video-background");
            ready = true;
            return;
          } catch { /* 走下面的统一提示 */ }
        }
        if (version === videoVersion) {
          disposeSceneWallpaper();
          toast("场景壁纸渲染失败，已回退到静态背景。可在设置中清除或换一个壁纸。", "error");
        }
      }
      return;
    }

    if (!wantedVideo()) return;
    const video = videoEl();
    if (!video) return;
    video.src = convertFileSrc(store.settings.wallpaper.media_path);
    video.muted = true;
    video.loop = true;
    video.playsInline = true;
    try {
      await video.play();
    } catch {
      if (version === videoVersion)
        toast("动态壁纸无法播放，已回退到静态背景。可在设置中清除或换一个壁纸。", "error");
      return;
    }
    if (version !== videoVersion) { video.pause(); return; }
    reveal(video);
    ready = true;
  } finally {
    restoring = false;
    if (ready) level = RUNNING;
  }
  // 重建完成后重新算一次：加载期间可能已经被别的窗口盖住 / 已经离开听歌页。
  evaluate();
}

// visibilitychange：收托盘/最小化；player-render：听歌页开合、播放状态变化；
// fullscreen-game-changed：全屏游戏；foreground-cover-changed：别的应用铺满屏幕；
// lyrics-display-changed：设置写入（减少动态效果、背景模式）。
["visibilitychange", "player-render", "fullscreen-game-changed", "foreground-cover-changed", "lyrics-display-changed"].forEach((type) =>
  document.addEventListener(type, evaluate));
