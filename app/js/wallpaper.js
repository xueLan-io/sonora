// 动态壁纸分发：
// - video：WebView 原生 <video> 静音循环；
// - scene：WebGL2 分层平面实时渲染（scene-renderer.js）；
// - picture：由 appearance.js 的静态背景链路处理，这里只负责清场。
import { api, convertFileSrc } from "./api.js";
import { store } from "./store.js";
import { updateSettings } from "./settings-state.js";
import { toast } from "./ui.js";
import { restoreSceneWallpaper, disposeSceneWallpaper, pauseSceneWallpaper, resumeSceneWallpaper } from "./scene-renderer.js";

let videoVersion = 0;
const videoEl = () => document.getElementById("wallpaper-video");
const wallpaperKind = () => store.settings?.wallpaper?.kind;
const wantedVideo = () => wallpaperKind() === "video" && !!store.settings.wallpaper.media_path;
const wantedScene = () => wallpaperKind() === "scene" && !!store.settings.wallpaper.media_path;

const reveal = (video) => {
  video.hidden = false;
  document.documentElement.classList.add("has-video-background");
};
// 画面被完全盖住、或窗口不可见时不该继续解码/渲染——这是动态壁纸最主要的开销。
const wallpaperShouldPlay = () =>
  (wantedVideo() || wantedScene()) &&
  !store.settings?.reduce_motion &&
  !document.hidden &&
  !document.body.classList.contains("fullscreen-game") &&
  !(document.body.classList.contains("listening-open") && store.settings.fullscreen_mode !== "skin");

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
  const version = ++videoVersion;
  // 每次恢复都先彻底停掉上一路，避免切换壁纸时画面叠加/两路渲染同时跑。
  clearVideo();
  disposeSceneWallpaper();

  if (wantedScene()) {
    try {
      await restoreSceneWallpaper(store.settings.wallpaper.media_path);
      if (version !== videoVersion) { disposeSceneWallpaper(); return; }
      if (!wallpaperShouldPlay()) pauseSceneWallpaper();
      // scene 层的样式类由渲染器自身管理，复用 video 的可读性样式。
      document.documentElement.classList.add("has-video-background");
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
          if (!wallpaperShouldPlay()) pauseSceneWallpaper();
          document.documentElement.classList.add("has-video-background");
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
    if (wallpaperShouldPlay()) await video.play();
    else video.pause();
  } catch {
    if (version === videoVersion)
      toast("动态壁纸无法播放，已回退到静态背景。可在设置中清除或换一个壁纸。", "error");
    return;
  }
  if (version !== videoVersion) { video.pause(); return; }
  if (wallpaperShouldPlay()) reveal(video);
}

// 按可见性暂停/续播，不重新加载资源。
function syncPlayback() {
  if (wantedScene()) {
    if (!wallpaperShouldPlay()) pauseSceneWallpaper();
    else resumeSceneWallpaper();
    return;
  }
  const video = videoEl();
  if (!video || !video.getAttribute("src")) return;
  if (!wallpaperShouldPlay()) {
    if (!video.paused) video.pause();
    return;
  }
  video.play().then(() => { if (wallpaperShouldPlay()) reveal(video); }).catch(() => {});
}
// visibilitychange：收托盘/最小化；player-render：听歌页开合、播放状态变化；
// fullscreen-game-changed：全屏游戏；lyrics-display-changed：设置写入（减少动态效果、背景模式）。
["visibilitychange", "player-render", "fullscreen-game-changed", "lyrics-display-changed"].forEach((type) =>
  document.addEventListener(type, syncPlayback));
