import { $, $$, el } from "./ui.js";
import { setIcon } from "./icons.js";

export const nativeWindow = () => window.__TAURI__?.window?.getCurrentWindow?.();
export async function windowAction(action) {
  const win = nativeWindow();
  if (!win) return;
  if (action === "minimize") await win.minimize();
  if (action === "maximize") await win.toggleMaximize();
  if (action === "close") await win.close();
}
export function initWindowChrome() {
  $$("[data-window-action]").forEach(button => button.addEventListener("click", () => windowAction(button.dataset.windowAction)));
  for (const drag of $$("#titlebar-drag, .npf-top")) {
  drag.addEventListener("pointerdown", event => {
    if (document.body.classList.contains("cover-fullscreen")) return; // 覆盖全屏：不可拖动窗口
    if (event.target.closest("button, input, select, [popover], summary")) return;
    if (event.button === 0 && event.detail < 2) nativeWindow()?.startDragging();
  });
  drag.addEventListener("dblclick", event => {
    if (document.body.classList.contains("cover-fullscreen")) return;
    if (!event.target.closest("button, input, select, [popover], summary")) windowAction("maximize");
  });
  }
  const win = nativeWindow();
  if (win) {
    for (const direction of ["North","NorthEast","East","SouthEast","South","SouthWest","West","NorthWest"]) {
      const edge=el("div",{class:`window-resize edge-${direction}`,"aria-hidden":"true"});
      edge.addEventListener("pointerdown", event=>{
        if(event.button===0){event.preventDefault();win.startResizeDragging(direction);}
      });
      document.body.append(edge);
    }
    const sync = async () => {
      const maximized = await win.isMaximized();
      document.body.classList.toggle("window-maximized", maximized);
      for (const button of $$("[data-window-action=maximize]")) {
      // 图标随窗口状态切换：square=最大化，copy=两叠加方块（Windows 还原形态）
      setIcon(button, maximized ? "copy" : "square");
      button.setAttribute("aria-label", maximized ? "还原窗口" : "最大化窗口");
      button.title = maximized ? "还原窗口" : "最大化窗口";
      }
    };
    sync();
    win.onResized(sync);
  }
}
