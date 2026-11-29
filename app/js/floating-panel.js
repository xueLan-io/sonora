import { $, el, hideContextMenu, toast } from "./ui.js";
import { icon } from "./icons.js";
import { motionAllowed, EASE_IN } from "./motion.js";

let active = null;
export function closeFloating(restore = true) { active?.close(restore); }
document.addEventListener("modal-opening", () => closeFloating(false));
document.addEventListener("close-listening", () => closeFloating(false));
export function showFloating(title, content, { anchor, onClose, back } = {}) {
  anchor = anchor?.currentTarget || anchor;
  if (!(anchor instanceof HTMLElement) || !anchor.getClientRects().length)
    anchor = active?.anchor || $(!$("#np-full").hidden ? "#npf-more" : "#btn-player-more");
  closeFloating(false);
  hideContextMenu(false);
  const close = el("button", { class: "icon-btn", "aria-label": "关闭浮层", title: "关闭" }, icon("x"));
  const header = el("header", { class: "floating-heading" },
    back ? el("button", { class: "icon-btn", "aria-label": "返回更多操作", onclick: back }, icon("arrow-left")) : null,
    el("h3", {}, title), close);
  const panel = el("section", { class: "floating-panel", popover: "auto", role: "dialog", "aria-label": title }, header, content);
  document.body.append(panel);
  let disposed = false;
  const position = () => {
    const r = anchor?.getBoundingClientRect() || { right: innerWidth - 16, top: 16, bottom: 52 };
    const box = panel.getBoundingClientRect();
    panel.style.left = `${Math.max(12, Math.min(r.right - box.width, innerWidth - box.width - 12))}px`;
    panel.style.top = `${Math.max(12, Math.min(r.top > innerHeight / 2 ? r.top - box.height - 10 : r.bottom + 10, innerHeight - box.height - 12))}px`;
  };
  const instance = { anchor, close(restore = true) {
    if (disposed) return;
    disposed = true;
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      // hidePopover 仅在仍处于打开态时调用：轻拂关闭路径（toggle closed）里已关闭，再调会抛异常中断清理
      if (panel.isConnected && panel.matches(":popover-open")) panel.hidePopover();
      panel.remove(); observer.disconnect(); window.removeEventListener("resize", position);
      anchor?.setAttribute("aria-expanded", "false");
      if (active === instance) active = null;
      onClose?.();
      if (restore && anchor?.isConnected && anchor.getClientRects().length) anchor.focus();
    };
    if (panel.matches(":popover-open")) {
      // 先播退场再 hidePopover；轻拂关闭由 toggle 事件兜底，超时兜底保证任何路径都能完成清理
      if (motionAllowed() && panel.getClientRects().length) {
        panel.style.pointerEvents = "none";
        panel.animate(
          [{ opacity: 1, transform: "none" }, { opacity: 0, transform: "translateY(6px) scale(.985)" }],
          { duration: 150, easing: EASE_IN, fill: "forwards" },
        ).finished.then(finish, finish);
        setTimeout(finish, 240);
        return;
      }
      panel.hidePopover();
    }
    finish();
  } };
  const observer = new ResizeObserver(position);
  close.onclick = () => instance.close();
  panel.addEventListener("toggle", event => { if (event.newState === "closed") instance.close(); });
  panel.addEventListener("keydown", event => {
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); instance.close(); }
  });
  active = instance;
  anchor?.setAttribute("aria-haspopup", "dialog"); anchor?.setAttribute("aria-expanded", "true");
  panel.showPopover(); position(); observer.observe(panel); window.addEventListener("resize", position);
  requestAnimationFrame(() => { if (!disposed) (content.querySelector("button, input, select") || close).focus({ preventScroll: true }); });
  return panel;
}

export function actionList(items) {
  return el("div", { class: "floating-actions" }, ...items.map(item => item === "-"
    ? el("hr")
    : el("button", { class: "floating-action", disabled: item.disabled, onclick: () => Promise.resolve().then(item.action).catch(e => { if (!e.reported) toast(String(e), "error"); }) },
      icon(item.icon || "arrow-right"), el("span", {}, item.label), item.detail ? el("small", {}, item.detail) : null)));
}
