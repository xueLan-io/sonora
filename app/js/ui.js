// DOM 辅助、Toast、模态框、右键菜单、格式化
import { decorateDialog } from "./design-system.js";
import { motionAllowed, EASE_IN } from "./motion.js";
import { icon } from "./icons.js";
import { ToastQueue } from "./toast-model.js";

export const $ = (sel, root = document) => root.querySelector(sel);
export const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

/** 创建元素 */
export function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (k === "class") node.className = v;
    else if (k === "dataset") Object.assign(node.dataset, v);
    else if (k === "style") node.style.cssText = v;
    else if (k.startsWith("on"))
      node.addEventListener(k.slice(2).toLowerCase(), v);
    else if (k === "checked" || k === "disabled" || k === "hidden")
      node[k] = Boolean(v);
    else if (v !== null && v !== undefined) node.setAttribute(k, v);
  }
  for (const c of children) {
    if (c === null || c === undefined) continue;
    node.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return node;
}

/** 定位反馈：给行加一次性 locate-flash 类（motion.css），动画结束即移除。
 *  行可能尚未渲染进虚拟窗口，由 flashOnArrive 保证先等滚动落定再找行。 */
export function flashLocateRow(row) {
  if (!row) return;
  row.classList.remove("locate-flash");
  void row.offsetWidth; // 强制重启动画：同一次定位里重复触发也能从头播
  row.classList.add("locate-flash");
  row.addEventListener("animationend", () => row.classList.remove("locate-flash"), { once: true });
}

/** 滚动落定后闪烁目标行。instant 用于瞬时跳转（双 rAF 等行渲染）；
 *  smooth 用于平滑滚动（scrollend，行已在视口时无 scrollend 事件，用超时兜底）。
 *  行可能尚未渲染或恰逢列表重建被换掉：未命中时不标记完成，留给
 *  下一帧/scrollend/超时重试——这正是“定位要点两次”的来源之一。 */
export function flashOnArrive(container, selector, { smooth = false } = {}) {
  let done = false;
  let attempts = 3;
  const run = () => {
    if (done) return;
    const row = container.querySelector(selector);
    if (!row && attempts-- > 0) return;
    done = true;
    flashLocateRow(row);
  };
  if (!smooth || !motionAllowed()) {
    requestAnimationFrame(() => requestAnimationFrame(run));
    requestAnimationFrame(() => requestAnimationFrame(run));
    return;
  }
  container.addEventListener("scrollend", run, { once: true });
  setTimeout(run, 700);
  setTimeout(run, 1200);
}

/** 毫秒 -> m:ss / h:mm:ss */
export function fmtTime(ms) {
  if (!ms || ms < 0 || !Number.isFinite(ms)) return "0:00";
  const total = Math.floor(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = h > 0 ? String(m).padStart(2, "0") : String(m);
  return h > 0
    ? `${h}:${mm}:${String(s).padStart(2, "0")}`
    : `${m}:${String(s).padStart(2, "0")}`;
}

/** 字节 -> 可读大小 */
export function fmtSize(bytes) {
  if (!bytes) return "";
  const units = ["B", "KB", "MB", "GB"];
  let v = bytes,
    u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u++;
  }
  return `${u === 0 ? v : v.toFixed(1)} ${units[u]}`;
}

/** 评分 -> 星标 */
export function fmtRating(rating) {
  if (!rating) return "";
  return `${rating} / 5`;
}

// ---------- Toast ----------
// 队列策略（同类合并、最多 3 条可见、超出折叠、留最近 20 条）在 toast-model.js；
// 这里只管 DOM 与计时，并保留既有语义：错误可复制、动作按钮、错误驻留 8 秒、悬停暂停；
// 另支持每条 × 手动关闭（活动条走 expire 仍可查，历史行走 remove 彻底抹掉）与历史一键清空。
const toastQueue = new ToastQueue();
/** seq -> { node, textNode, countNode } */
const toastNodes = new Map();
const toastTimers = new Map();
let toastPanel = null;
let toastPanelOpen = false;
// 只有用户主动 × 关过提示才保留「查看最近提示」入口；自动到期仍保持右下角干净。
let toastHistoryHint = false;

/** 错误提示停留更久；带动作的提示延长以便点击；普通提示维持轻量短驻留。 */
const toastDwell = (kind, actions) => (kind === "error" || actions?.length ? 8000 : 3200);

/** 复制完整提示文案（活动条与历史行共用），长文案被限高时也能拿到全文。 */
async function copyToastText(text, button) {
  try {
    await navigator.clipboard.writeText(text);
    button.textContent = "已复制";
  } catch {
    button.textContent = "复制失败";
  }
  button.disabled = true;
  setTimeout(() => { button.textContent = "复制"; button.disabled = false; }, 1500);
}

function toastCloseButton(seq) {
  return el("button", {
    class: "toast-close",
    type: "button",
    title: "关闭提示",
    "aria-label": "关闭提示",
    onclick: (event) => {
      event.stopPropagation();
      expireToast(seq, true);
    },
  }, "×");
}

function toastNodeFor(entry) {
  const existing = toastNodes.get(entry.seq);
  if (existing) return existing;
  const textNode = el("span", { class: "toast-text", title: entry.text }, entry.text);
  const countNode = el("span", { class: "toast-count", hidden: entry.count < 2 }, `×${entry.count}`);
  const node = el("div", { class: `toast ${entry.kind}`, dataset: { toastSeq: String(entry.seq) } }, textNode, countNode);
  if (entry.kind === "error" && !entry.actions?.length) {
    const copy = el("button", {
      class: "toast-copy",
      title: "复制完整信息",
      "aria-label": "复制完整信息",
      onclick: async (event) => {
        event.stopPropagation();
        const live = toastQueue.entries.find(item => item.seq === entry.seq) || entry;
        await copyToastText(live.text, copy);
      },
    }, "复制");
    node.append(copy);
  }
  for (const action of entry.actions ?? []) {
    node.append(el("button", {
      class: `toast-action${action.primary ? " primary" : ""}`,
      "aria-label": action.label,
      onclick: async (event) => {
        event.stopPropagation();
        try {
          await action.onclick?.();
        } catch { /* 动作自身的失败已在调用方处理 */ }
      },
    }, action.label));
  }
  node.append(toastCloseButton(entry.seq));
  if (entry.kind === "error" || entry.actions?.length) {
    node.addEventListener("mouseenter", () => clearToastTimer(entry.seq));
    node.addEventListener("mouseleave", () => scheduleToastExpiry(entry.seq, 4000));
  }
  const state = { node, textNode, countNode };
  toastNodes.set(entry.seq, state);
  return state;
}

function updateToastNode(state, entry) {
  if (state.textNode.textContent !== entry.text) {
    state.textNode.textContent = entry.text;
    state.textNode.title = entry.text;
  }
  state.countNode.textContent = `×${entry.count}`;
  state.countNode.hidden = entry.count < 2;
  state.node.classList.toggle("is-grouped", entry.count > 1);
}

function clearToastTimer(seq) {
  const timer = toastTimers.get(seq);
  if (timer) clearTimeout(timer);
  toastTimers.delete(seq);
}

function scheduleToastExpiry(seq, ms) {
  clearToastTimer(seq);
  toastTimers.set(seq, setTimeout(() => expireToast(seq), ms));
}

function dropToastNode(seq) {
  const state = toastNodes.get(seq);
  toastNodes.delete(seq);
  clearToastTimer(seq);
  if (!state) return;
  state.node.classList.add("is-leaving");
  setTimeout(() => state.node.remove(), 300);
}

function expireToast(seq, manual = false) {
  if (!toastQueue.expire(seq)) return;
  if (manual) toastHistoryHint = true;
  dropToastNode(seq);
  renderToasts();
}

function renderToasts() {
  const root = $("#toast-root");
  if (!root) return;
  const snap = toastQueue.snapshot();
  const active = new Set(snap.active.map(entry => entry.seq));
  const shown = new Set(snap.visible.map(entry => entry.seq));
  for (const seq of [...toastNodes.keys()]) {
    if (!active.has(seq)) dropToastNode(seq);
    // 被折叠的条目只是从屏幕上摘下来（计时照常），腾出位置时再挂回去。
    else if (!shown.has(seq)) toastNodes.get(seq).node.remove();
  }
  for (const entry of snap.visible) {
    const state = toastNodeFor(entry);
    updateToastNode(state, entry);
    root.append(state.node); // 逐条 append 同时把顺序拉成“旧 → 新”
  }
  renderToastBacklog(snap);
  if (toastPanelOpen) renderToastPanel(snap);
}

function renderToastBacklog(snap) {
  const holder = $("#toast-backlog");
  if (!holder) return;
  const showHistory = toastHistoryHint && snap.backlog.length > 0;
  if (!snap.foldedCount && !showHistory) {
    holder.hidden = true;
    holder.replaceChildren();
    if (toastPanelOpen) closeToastPanel();
    return;
  }
  holder.hidden = false;
  const expanded = toastPanelOpen;
  let button = holder.querySelector("button");
  if (!button) {
    button = el("button", { class: "toast-backlog-button", type: "button" });
    holder.append(button);
  }
  button.textContent = expanded ? "收起提示列表"
    : snap.foldedCount ? `还有 ${snap.foldedCount} 条，点开查看`
    : `查看最近提示（${snap.backlog.length}）`;
  button.setAttribute("aria-expanded", String(expanded));
  button.onclick = () => (expanded ? closeToastPanel() : openToastPanel());
}

function toastTime(at) {
  const date = new Date(at || Date.now());
  return [date.getHours(), date.getMinutes(), date.getSeconds()].map(value => String(value).padStart(2, "0")).join(":");
}

/** 历史面板里点 ×：从队列中彻底抹掉，不再留在历史里。 */
function removeToastFromHistory(seq) {
  if (!toastQueue.remove(seq)) return;
  dropToastNode(seq);
  renderToasts();
}

/** 历史面板的「清空」：活动与历史一并清掉，同时清掉所有 DOM 与计时器。 */
function clearToasts() {
  toastHistoryHint = false;
  toastQueue.clear();
  for (const seq of [...toastNodes.keys()]) dropToastNode(seq);
  renderToasts();
}

function renderToastPanel(snap = toastQueue.snapshot()) {
  if (!toastPanel) return;
  const list = toastPanel.querySelector(".toast-panel-list");
  const title = toastPanel.querySelector(".toast-panel-title");
  if (title) title.textContent = `最近的提示（${snap.backlog.length}）`;
  if (!list) return;
  list.replaceChildren(...snap.backlog.map(entry => {
    const copy = el("button", {
      class: "toast-panel-copy", type: "button", title: "复制完整信息", "aria-label": "复制完整信息",
      onclick: (event) => { event.stopPropagation(); copyToastText(entry.text, copy); },
    }, "复制");
    return el("div", { class: `toast-panel-row ${entry.kind}`, title: entry.text },
      el("span", { class: "toast-panel-time" }, toastTime(entry.at)),
      el("span", { class: "toast-panel-text" }, entry.text),
      entry.count > 1 ? el("span", { class: "toast-panel-count" }, `×${entry.count}`) : null,
      copy,
      el("button", {
        class: "toast-close", type: "button", title: "移除这条提示", "aria-label": "移除这条提示",
        onclick: (event) => { event.stopPropagation(); removeToastFromHistory(entry.seq); },
      }, "×"));
  }));
  if (!snap.backlog.length) list.append(el("p", { class: "muted small" }, "暂时没有更多提示。"));
}

function openToastPanel() {
  if (!toastPanel) {
    const close = el("button", { class: "icon-btn", type: "button", "aria-label": "关闭提示列表", onclick: () => closeToastPanel() }, icon("x"));
    const clear = el("button", { class: "toast-panel-clear", type: "button", onclick: () => clearToasts() }, "清空");
    toastPanel = el("aside", { id: "toast-panel", class: "glass", "aria-label": "最近的提示" },
      el("div", { class: "toast-panel-head" },
        el("strong", { class: "toast-panel-title" }, "最近的提示"),
        el("div", { class: "toast-panel-head-actions" }, clear, close)),
      el("div", { class: "toast-panel-list" }));
    // 挂在 toast 停靠区里，自然叠在提示条上方，不会和展开后的条数打架。
    ($("#toast-dock") ?? document.body).append(toastPanel);
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && toastPanelOpen) { event.stopPropagation(); closeToastPanel(); }
    }, true);
    document.addEventListener("pointerdown", (event) => {
      if (!toastPanelOpen) return;
      if (event.target.closest?.("#toast-panel, #toast-backlog")) return;
      closeToastPanel();
    }, true);
  }
  toastPanelOpen = true;
  toastPanel.hidden = false;
  renderToastPanel();
  renderToasts();
}

function closeToastPanel() {
  toastPanelOpen = false;
  if (toastPanel) toastPanel.hidden = true;
  renderToastBacklog(toastQueue.snapshot());
}

export function toast(message, kind = "info", ms, actions = null) {
  const entry = toastQueue.push({ text: message, kind, actions });
  const state = toastNodeFor(entry);
  updateToastNode(state, entry);
  renderToasts();
  scheduleToastExpiry(entry.seq, ms ?? toastDwell(kind, actions));
  return state.node;
}

// 列表搜索：中文组合输入（候选字）阶段不重建结果，组字结束或普通输入时应用。
export function bindListSearch(input, apply) {
  let composing = false;
  input.addEventListener("compositionstart", () => { composing = true; });
  input.addEventListener("compositionend", () => {
    composing = false;
    apply(input.value);
  });
  input.addEventListener("input", () => {
    if (composing || input.composing) return;
    apply(input.value);
  });
}

// ---------- 模态框 ----------
let modalOnClose = null;
let modalReturnFocus = null;
let modalGuard = null;
let dismissWarning = null;
let modalClosing = null;

export function openModal(title, bodyNode, { onClose, isDirty, isBusy } = {}) {
  if (!$("#modal-mask").hidden && !closeModal({ replacing: true })) return false;
  document.dispatchEvent(new CustomEvent("modal-opening"));
  hideContextMenu();
  modalReturnFocus ??= document.activeElement;
  $("#modal-title").textContent = title;
  const body = $("#modal-body");
  body.innerHTML = "";
  body.append(bodyNode);
  decorateDialog(title, bodyNode);
  $("#modal-mask").hidden = false;
  modalOnClose = onClose ?? null;
  modalGuard = { isDirty, isBusy, bodyNode };
  $("#app").inert = true;
  $("#np-full").inert = true;
  requestAnimationFrame(() => {
    if (bodyNode.isConnected) ($("input, textarea, select, button", bodyNode) ?? $("#modal-close")).focus();
  });
  return true;
}

export function closeModal({ force = false, replacing = false } = {}) {
  if (modalClosing) { modalClosing.finish(!replacing); return true; }
  if ($("#modal-mask").hidden) return true;
  if (!force && modalGuard?.isBusy?.()) return false;
  if (!force && modalGuard?.isDirty?.()) {
    if (dismissWarning) return false;
    const editor = modalGuard.bodyNode, previousFocus = document.activeElement;
    const cancel = () => {
      warning.remove(); editor.inert = false; dismissWarning = null;
      if (previousFocus?.isConnected) previousFocus.focus();
    };
    const keep = el("button", { class: "btn", onclick: cancel }, "继续编辑");
    const warning = el("div", { class: "unsaved-warning", role: "alert", tabindex: -1 },
      el("p", {}, "有未保存的修改，确定放弃吗？"),
      el("div", { class: "modal-actions" }, keep,
        el("button", { class: "btn danger", onclick: () => closeModal({ force: true }) }, "放弃修改")));
    editor.inert = true;
    $("#modal-body").append(warning);
    dismissWarning = cancel;
    keep.focus();
    return false;
  }
  dismissWarning = null;
  modalGuard = null;
  const mask = $("#modal-mask");
  const onClose = modalOnClose;
  modalOnClose = null;
  const entry = { timer: null, finish(restore = !replacing) {
    if (modalClosing !== entry) return;
    modalClosing = null;
    clearTimeout(entry.timer);
    mask.removeEventListener("animationend", ended);
    mask.hidden = true;
    mask.classList.remove("modal-closing");
    delete mask.dataset.closing;
    $("#app").inert = !$("#np-full").hidden;
    $("#np-full").inert = false;
    const focus = modalReturnFocus;
    if (restore) modalReturnFocus = null;
    onClose?.();
    if (restore && mask.hidden && focus?.isConnected) focus.focus();
  } };
  const ended = event => { if (event.target === mask && event.animationName === "veil-exit") entry.finish(); };
  modalClosing = entry;
  if (!replacing && motionAllowed()) {
    mask.dataset.closing = "1";
    mask.classList.add("modal-closing");
    entry.timer = setTimeout(() => entry.finish(), 200);
    mask.addEventListener("animationend", ended);
  } else entry.finish();
  return true;
}

export function formDirtyCheck(body) {
  const values = () => JSON.stringify($$("input, textarea, select", body).map(node =>
    [node.value, node.type === "checkbox" || node.type === "radio" ? node.checked : null]));
  const original = values();
  return () => values() !== original;
}

export function bindSingleLineSubmit(body, button) {
  let composing = false;
  body.addEventListener("compositionstart", () => { composing = true; });
  body.addEventListener("compositionend", () => { composing = false; });
  body.addEventListener("keydown", e => {
    if (e.key !== "Enter" || e.isComposing || composing || e.keyCode === 229 || e.repeat) return;
    if (!e.target.matches("input:not([type=checkbox]):not([type=radio]):not([type=button])")) return;
    e.preventDefault();
    if (!button.disabled) button.click();
  });
}

export function initModal() {
  $("#modal-close").addEventListener("click", closeModal);
  $("#modal-mask").addEventListener("click", (e) => {
    if (e.target === e.currentTarget) closeModal();
  });
  document.addEventListener(
    "keydown",
    (e) => {
      if ($("#modal-mask").hidden) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopImmediatePropagation();
        if (dismissWarning) dismissWarning(); else closeModal();
      }
      if (e.key === "Tab") {
        const nodes = $$(
          "button:not(:disabled), input:not(:disabled), textarea, select, [tabindex='0']",
          $("#modal"),
        ).filter(node => !node.closest("[inert]") && node.getClientRects().length);
        const first = nodes[0],
          last = nodes.at(-1);
        if (e.shiftKey && document.activeElement === first) {
          e.preventDefault();
          last?.focus();
        } else if (!e.shiftKey && document.activeElement === last) {
          e.preventDefault();
          first?.focus();
        }
      }
    },
    true,
  );
}

// ---------- 右键菜单 ----------
/** 去掉首尾与连续的分隔线：调用方按段拼 "-" 时，空段会叠出两条线。 */
function tidyRows(items) {
  const rows = [];
  for (const item of items) {
    if (item === "-") {
      if (!rows.length || rows.at(-1) === "-") continue;
      rows.push("-");
    } else rows.push(item);
  }
  while (rows.at(-1) === "-") rows.pop();
  return rows;
}

export function showContextMenu(x, y, items) {
  const menu = $("#context-menu");
  hideContextMenu(false);
  menu.dataset.contextMenu = "true";
  // 指针打开的菜单不画焦点环（首个按钮会被自动聚焦），键盘一按就恢复可见焦点。
  menu.dataset.input = "pointer";
  menu.innerHTML = "";
  // Win11 风格：高频动作收成顶部一排图标，其余竖排。图标条本身算一段，
  // 因此下面不再补分隔线（以前这里补一条、调用方又给一条，菜单顶部出现双线）。
  const tiles = items.filter(item => item && item !== "-" && item.tile);
  const rows = tidyRows(items.filter(item => !(item && item.tile)));
  if (tiles.length) {
    const strip = el("div", { class: "menu-tiles", role: "group", "aria-label": "常用操作" });
    for (const item of tiles) {
      const button = el("button", {
        type: "button",
        class: "menu-tile",
        role: "menuitem",
        disabled: item.disabled,
        title: item.label,
        "aria-label": item.label,
      }, item.icon ? icon(item.icon) : el("span", { class: "menu-tile-fallback" }, item.label.slice(0, 1)), el("span", { class: "menu-tile-label" }, item.shortLabel || item.label));
      if (item.children) {
        button.setAttribute("aria-haspopup", "menu");
        button.setAttribute("aria-expanded", "false");
        const open = () => openSubmenu(button, resolveChildren(item), menu);
        button.addEventListener("pointerenter", open);
        button.addEventListener("click", open);
        button.addEventListener("keydown", e => { if (e.key === "ArrowRight") { e.preventDefault(); open(); document.querySelector(".context-submenu button:not(:disabled)")?.focus(); } });
      } else {
        button.addEventListener("pointerenter", () => closeSubmenu());
        button.addEventListener("click", () => {
          hideContextMenu();
          Promise.resolve().then(() => item.action?.()).catch(e => { if (!e.reported) toast(String(e), "error"); });
        });
      }
      strip.append(button);
    }
    menu.append(strip);
    if (rows.length) menu.append(el("div", { class: "menu-separator" }));
  }
  for (const item of rows) {
    if (item === "-") {
      menu.append(el("div", { class: "menu-separator" }));
      continue;
    }
    const label = el("span", { class: "menu-item-main" },
      item.icon ? icon(item.icon) : null,
      el("span", { class: "menu-item-label" }, item.label));
    const row = el(
      "button",
      {
        type: "button",
        role: "menuitem",
        class: `menu-item ${item.danger ? "danger" : ""} ${item.section ? "menu-section-start" : ""}`,
        disabled: item.disabled,
      },
      label,
      item.children ? el("span", { class: "submenu-arrow", "aria-hidden": true }, "›") : null,
    );
    if (item.children) {
      row.setAttribute("aria-haspopup", "menu");
      row.setAttribute("aria-expanded", "false");
      const open = () => openSubmenu(row, resolveChildren(item));
      row.addEventListener("pointerenter", open);
      row.addEventListener("click", open);
      row.addEventListener("keydown", e => { if (e.key === "ArrowRight") { e.preventDefault(); open(); document.querySelector(".context-submenu button:not(:disabled)")?.focus(); } });
      menu.append(row);
      continue;
    }
    row.addEventListener("pointerenter", () => closeSubmenu());
    row.addEventListener("click", () => {
      hideContextMenu();
      Promise.resolve()
        .then(() => item.action?.())
        .catch((e) => {
          if (!e.reported) toast(String(e), "error");
        });
    });
    menu.append(row);
  }
  menu.hidden = false;
  delete menu.dataset.closing;
  menu.style.maxHeight = `${Math.max(80, innerHeight - 16)}px`;
  menu.scrollTop = 0;
  // 防止溢出屏幕
  const rect = menu.getBoundingClientRect();
  const px = Math.max(8, Math.min(x, window.innerWidth - rect.width - 8));
  const py = Math.max(8, Math.min(y, window.innerHeight - rect.height - 8));
  menu.style.left = `${px}px`;
  menu.style.top = `${py}px`;
  // 缩放入场以点击点为原点：被钳制到另一侧时改用对侧原点
  menu.style.transformOrigin = `${px < x - 2 ? "right" : "left"} ${py < y - 2 ? "bottom" : "top"}`;
  menuReturnFocus = document.activeElement;
  menu.querySelector("button:not(:disabled)")?.focus();
}

let menuReturnFocus = null;
let menuExit = null;
let submenuTimer;
let submenuParent;
function closeSubmenu() {
  clearTimeout(submenuTimer);
  const node = document.querySelector(".context-submenu:not([data-closing])");
  submenuParent?.setAttribute("aria-expanded", "false");
  submenuParent = null;
  if (!node) return;
  node.dataset.closing = "1";
  if (motionAllowed()) {
    node.style.pointerEvents = "none";
    node.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 90, easing: EASE_IN, fill: "forwards" })
      .finished.catch(() => {}).then(() => node.remove());
  } else node.remove();
}
const resolveChildren = item => (typeof item.children === "function" ? item.children() : item.children);

function openSubmenu(parent, items, edge = null) {
  clearTimeout(submenuTimer);
  if (submenuParent === parent) return;
  closeSubmenu(); submenuParent = parent;
  parent.setAttribute("aria-expanded", "true");
  const node = el("div", { class: "context-submenu glass", role: "menu", dataset: { contextMenu: "true" }, "aria-label": parent.textContent });
  if (!items.length) items = [{ label: "暂无可添加的普通歌单", disabled: true }];
  node.append(...items.map(item => el("button", { class: "menu-item", role: "menuitem", disabled: item.disabled, onclick: () => {
    hideContextMenu();
    Promise.resolve().then(() => item.action?.()).catch(e => { if (!e.reported) toast(String(e), "error"); });
  } }, item.label)));
  document.body.append(node);
  const rect = parent.getBoundingClientRect(), box = node.getBoundingClientRect();
  // 横排图标在菜单顶部，若按图标右缘展开会盖住菜单自己的其余行——
  // 于是按父项纵向对齐、按菜单右缘横向展开（edge 传入菜单本身）。
  const spine = edge ? edge.getBoundingClientRect() : rect;
  node.style.left = `${Math.max(8, spine.right + box.width + 8 <= innerWidth ? spine.right + 3 : spine.left - box.width - 3)}px`;
  node.style.top = `${Math.max(8, Math.min(rect.top, innerHeight - box.height - 8))}px`;
  parent.onpointerleave = () => { submenuTimer = setTimeout(closeSubmenu, 240); };
  node.onpointerenter = () => clearTimeout(submenuTimer);
  node.onpointerleave = () => { submenuTimer = setTimeout(closeSubmenu, 240); };
  node.addEventListener("keydown", e => { if (e.key === "ArrowLeft") { e.preventDefault(); const target = submenuParent; closeSubmenu(); target?.focus(); } });
}
export function hideContextMenu(restore = true) {
  const hadFocus = !!document.activeElement?.closest("[data-context-menu]");
  closeSubmenu();
  const menu = $("#context-menu");
  if (menuExit) {
    if (restore) return;
    menuExit.finish();
  }
  if (menu.hidden) return;
  const entry = { animation: null, finish() {
    if (menuExit !== entry) return;
    menuExit = null;
    menu.hidden = true;
    delete menu.dataset.closing;
    menu.style.pointerEvents = "";
    entry.animation?.cancel();
  } };
  menuExit = entry;
  const finish = () => {
    entry.finish();
  };
  if (restore && motionAllowed()) {
    menu.dataset.closing = "1";
    menu.style.pointerEvents = "none";
    entry.animation = menu.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 100, easing: EASE_IN, fill: "forwards" });
    entry.animation.finished.then(finish, finish);
  } else finish();
  if (restore && hadFocus && menuReturnFocus?.isConnected)
    menuReturnFocus.focus();
}

export function initContextMenu() {
  document.addEventListener(
    "click",
    (e) => {
      if (!e.target.closest("[data-context-menu]")) hideContextMenu();
    },
    true,
  );
  document.addEventListener(
    "contextmenu",
    (e) => {
      e.preventDefault();
      if (!e.target.closest("[data-context-menu]")) hideContextMenu();
    },
    true,
  );
  document.addEventListener("keydown", (e) => {
    if (e.key === "F5" || ((e.ctrlKey || e.metaKey) && ["r", "p", "s"].includes(e.key.toLowerCase()))) { e.preventDefault(); return; }
    const activeMenu = e.target.closest?.("[data-context-menu]");
    if (!activeMenu) return;
    activeMenu.dataset.input = "key";
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      hideContextMenu();
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
    e.preventDefault();
    const buttons = $$("button:not(:disabled)", activeMenu);
    const i = buttons.indexOf(document.activeElement);
    const n =
      e.key === "Home"
        ? 0
        : e.key === "End"
          ? buttons.length - 1
          : (i + (e.key === "ArrowDown" ? 1 : -1) + buttons.length) %
            buttons.length;
    buttons[n]?.focus();
  });
}

// ---------- 对话框回调里的校验 ----------
/** 提示后抛出“已报告”的错误：promptDialog / confirmDialog / actionButton 会让对话框保持打开。 */
export function rejectDialog(message) {
  toast(message, "error");
  const error = new Error(message);
  error.reported = true;
  throw error;
}

// ---------- 确认对话框 ----------
export function confirmDialog(title, message, onOk, okLabel = "确定") {
  const body = el(
    "div",
    {},
    el("p", { style: "font-size:13px;line-height:1.6" }, message),
    el(
      "div",
      { class: "modal-actions" },
      el("button", { class: "btn", onclick: closeModal }, "取消"),
      el(
        "button",
        {
          class: "btn primary",
          onclick: async (e) => {
            const button = e.currentTarget;
            button.disabled = true;
            try {
              await onOk();
              if (button.isConnected) closeModal();
            } catch (error) {
              if (!error.reported) toast(String(error), "error");
              button.disabled = false;
            }
          },
        },
        okLabel,
      ),
    ),
  );
  openModal(title, body);
}

// ---------- 输入对话框 ----------
export function promptDialog(
  title,
  label,
  defaultValue,
  onOk,
  placeholder = "",
) {
  let busy = false;
  const input = el("input", {
    id: "prompt-value",
    type: "text",
    value: defaultValue ?? "",
    placeholder,
  });
  const body = el(
    "div",
    {},
    el(
      "div",
      { class: "form-row" },
      el("label", { for: "prompt-value" }, label),
      input,
    ),
    el(
      "div",
      { class: "modal-actions" },
      el("button", { class: "btn", onclick: closeModal }, "取消"),
      el(
        "button",
        {
          class: "btn primary",
          onclick: async (e) => {
            if (busy) return;
            const v = input.value.trim();
            if (!v) {
              input.focus();
              return;
            }
            const button = e.currentTarget;
            busy = true;
            button.disabled = true;
            try {
              await onOk(v);
              if (button.isConnected) closeModal({ force: true });
            } catch (error) {
              if (!error.reported) toast(String(error), "error");
              button.disabled = false;
            } finally { busy = false; }
          },
        },
        "确定",
      ),
    ),
  );
  bindSingleLineSubmit(body, $(".btn.primary", body));
  openModal(title, body, { isDirty: formDirtyCheck(body), isBusy: () => busy });
  setTimeout(() => {
    if (input.isConnected) input.focus();
  }, 50);
}

// ---------- 主题 ----------
export function applyTheme(theme) {
  const root = document.documentElement;
  root.dataset.theme = theme === "light" ? "light" : "dark";
  for (const key of [...root.style])
    if (key.startsWith("--accent") || key.startsWith("--dyn"))
      root.style.removeProperty(key);
  document.dispatchEvent(new CustomEvent("theme-changed"));
}
