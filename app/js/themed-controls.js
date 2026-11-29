import { el } from "./ui.js";
import { icon } from "./icons.js";
import { motionAllowed, EASE_IN } from "./motion.js";

// Keep the real select as the form/state owner; render its choices in the app theme.
export function initThemedControls(root = document) {
  const controls = new Map();
  let popup = null;
  const close = (restore = false) => {
    if (!popup) return;
    const old = popup; popup = null;
    old.button.setAttribute("aria-expanded", "false");
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      old.panel.remove();
      if (restore && old.button.isConnected) old.button.focus();
    };
    if (old.panel.matches(":popover-open") && motionAllowed() && old.panel.getClientRects().length) {
      old.panel.style.pointerEvents = "none";
      old.panel.animate(
        [{ opacity: 1, transform: "none" }, { opacity: 0, transform: "translateY(5px) scale(.99)" }],
        { duration: 140, easing: EASE_IN, fill: "forwards" },
      ).finished.then(finish, finish);
      setTimeout(finish, 220); // 动画被任何路径打断时兜底完成清理
      return;
    }
    finish();
  };
  const sync = (select, button) => {
    const label = select.selectedOptions[0]?.textContent || "请选择";
    const name = select.getAttribute("aria-label") || select.labels?.[0]?.textContent?.trim() || select.id || "选项";
    if (button.firstElementChild.textContent !== label) button.firstElementChild.textContent = label;
    button.disabled = select.disabled;
    button.hidden = select.hidden;
    button.title = select.title || name;
    button.setAttribute("aria-label", `${name}：${label}`);
  };
  const open = (select, button) => {
    if (popup?.button === button) { close(true); return; }
    close();
    const list = el("div", { class: "themed-select-options", role: "listbox", "aria-label": select.getAttribute("aria-label") || "选择选项" });
    const panel = el("div", { class: "themed-select-popup", popover: "auto" }, list);
    const options = [...select.options].map(option => el("button", {
      class: "themed-select-option", type: "button", role: "option", disabled: option.disabled || option.parentElement?.disabled,
      hidden: option.hidden, "aria-selected": String(option.selected), onclick: () => {
        select.value = option.value;
        select.dispatchEvent(new Event("input", { bubbles: true }));
        select.dispatchEvent(new Event("change", { bubbles: true }));
        sync(select, button); close(true);
      },
    }, el("span", {}, option.textContent, option.title ? el("small", { class: "themed-select-hint" }, option.title) : null), option.selected ? icon("check") : null));
    // A child auto-popover must stay inside its parent. Appending to body would
    // dismiss the lyric/settings popover and destroy the select before selection.
    list.append(...options); (button.closest(":popover-open, dialog[open]") || document.fullscreenElement || document.body).append(panel);
    popup = { panel, button }; button.setAttribute("aria-expanded", "true");
    panel.showPopover();
    const rect = button.getBoundingClientRect();
    panel.style.minWidth = `${Math.min(Math.max(rect.width, 190), innerWidth - 24)}px`;
    const box = panel.getBoundingClientRect();
    panel.style.left = `${Math.max(12, Math.min(rect.left, innerWidth - box.width - 12))}px`;
    panel.style.top = `${Math.max(12, rect.bottom + box.height + 8 < innerHeight ? rect.bottom + 6 : rect.top - box.height - 6)}px`;
    panel.addEventListener("toggle", event => { if (event.newState === "closed" && popup?.panel === panel) close(); });
    const enabled = options.filter(option => !option.disabled && !option.hidden);
    const focus = options[select.selectedIndex];
    (focus && !focus.disabled ? focus : enabled[0])?.focus({ preventScroll: true });
    let search = "", searchedAt = 0;
    panel.onkeydown = event => {
      const index = enabled.indexOf(document.activeElement);
      const next = event.key === "ArrowDown" ? (index + 1) % enabled.length : event.key === "ArrowUp" ? (index - 1 + enabled.length) % enabled.length : event.key === "Home" ? 0 : event.key === "End" ? enabled.length - 1 : null;
      if (next !== null) { event.preventDefault(); enabled[next]?.focus(); }
      else if (event.key === "Escape" || event.key === "Tab") { if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); } close(true); }
      else if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && event.key !== " ") {
        search = (performance.now() - searchedAt > 800 ? "" : search) + event.key.toLocaleLowerCase(); searchedAt = performance.now();
        enabled.find(option => option.textContent.toLocaleLowerCase().startsWith(search))?.focus();
      }
    };
  };
  const scan = () => {
    root.querySelectorAll("select:not([multiple])").forEach(select => {
      if (controls.has(select)) return;
      const button = el("button", { type: "button", class: "themed-select", "aria-haspopup": "listbox", "aria-expanded": "false", onclick: () => open(select, button) }, el("span"), icon("chevron-down"));
      select.classList.add("themed-select-source"); select.tabIndex = -1; select.setAttribute("aria-hidden", "true");
      select.after(button); controls.set(select, button); sync(select, button);
      select.addEventListener("change", () => sync(select, button));
      button.onkeydown = event => { if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) { event.preventDefault(); open(select, button); } };
    });
    for (const [select, button] of controls) {
      if (!select.isConnected) { button.remove(); controls.delete(select); }
      else sync(select, button);
    }
    if (popup && (!popup.button.isConnected || popup.button.disabled)) close();
  };
  const observer = new MutationObserver(scan); observer.observe(root, { childList: true, subtree: true });
  scan();
  const timer = setInterval(scan, 400);
  window.addEventListener("resize", () => close());
  document.addEventListener("modal-opening", () => close());
  window.addEventListener("pagehide", () => { clearInterval(timer); observer.disconnect(); close(); }, { once: true });
}
