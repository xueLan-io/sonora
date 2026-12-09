import { api, convertFileSrc } from "./api.js";
import { store } from "./store.js";
import { applyTheme, toast } from "./ui.js";
import { restoreWallpaper } from "./wallpaper.js";

let imageVersion = 0;
export { opacityForStrength, strengthForOpacity } from "./appearance-math.js";
export async function restoreAppearance() {
  const settings = store.settings;
  applyTheme(settings.theme);
  document.documentElement.classList.toggle("reduce-motion", !!settings.reduce_motion);
  const version = ++imageVersion;
  document.documentElement.style.removeProperty("--custom-background");
  document.documentElement.classList.remove("has-custom-background");
  const pictureWallpaperPaused = settings.wallpaper?.kind === "picture" && settings.wallpaper_enabled === false;
  if (settings.theme === "custom" && settings.background_image && !pictureWallpaperPaused) {
    const image = new Image();
    const src = convertFileSrc(settings.background_image);
    try {
      image.src = src; await image.decode();
      if (version !== imageVersion) return;
      document.documentElement.style.setProperty("--custom-background", `url(${JSON.stringify(src)})`);
      document.documentElement.classList.add("has-custom-background");
    } catch { if (version === imageVersion) toast("背景图片失效，已回退深色主题。请在设置中重新选图。", "error"); }
  }
  // 视频壁纸与静态背景互不干扰；每次恢复都会清掉上一路再决定是否启动。
  await restoreWallpaper();
}

document.addEventListener("visibilitychange", () => document.documentElement.classList.toggle("app-in-background", document.hidden));
document.addEventListener("settings-restored", restoreAppearance);
