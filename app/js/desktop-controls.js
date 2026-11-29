import { api, call } from "./api.js";
import { store } from "./store.js";
import { toast, showContextMenu } from "./ui.js";

export async function configureDesktop(patch) {
  const saved = await call(api.setDesktopLyrics, [patch]);
  store.settings.desktop_lyrics = saved;
  document.dispatchEvent(new CustomEvent("desktop-settings-changed"));
  return saved;
}
export function desktopMenu(event) {
  const config = store.settings.desktop_lyrics || {};
  const rect = event.currentTarget.getBoundingClientRect();
  showContextMenu(rect.right - 210, rect.top - 220, [
    { label: config.enabled ? "关闭桌面歌词" : "开启桌面歌词", action: () => configureDesktop({ enabled: !config.enabled }) },
    { label: config.layout === "vertical" ? "切换横向歌词" : "切换竖向歌词", action: () => configureDesktop({ layout: config.layout === "vertical" ? "horizontal" : "vertical" }) },
    { label: "歌词样式与渐变配色", action: () => call(api.openDesktopLyricsSettings) },
    { label: config.locked ? "解锁位置" : "锁定位置", action: () => configureDesktop({ locked: !config.locked }) },
    { label: config.click_through ? "恢复点击" : "启用点击穿透", action: async () => { await configureDesktop({ click_through: !config.click_through }); if (!config.click_through) toast(`已穿透，按 ${store.settings.global_shortcuts?.lyrics || "Ctrl+Alt+L"} 或从托盘菜单恢复`); } },
    { label: "恢复屏内位置", action: () => configureDesktop({ enabled: true, x: null, y: null, click_through: false, locked: false }) },
  ]);
}
