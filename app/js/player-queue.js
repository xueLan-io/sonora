import { $, el, fmtTime, toast, flashOnArrive, showContextMenu } from "./ui.js";
import { api, call, coverSrc, bindCoverFallback, fadeInCover } from "./api.js";
import { store, trackById } from "./store.js";
import { icon } from "./icons.js";
import { closeFloating, showFloating, actionList } from "./floating-panel.js";
import { reconcileRows } from "./virtual-rows.js";
import { toggleFavorite } from "./views/library-browser.js";
import { playlistSubmenu } from "./views/playlists.js";
import { queueActions } from "./queue-actions.js";
import { openTrackDetails, openRatingDialog } from "./song-actions.js";
import { artistCreditNodes } from "./artist-credits.js";
import { animateListeningLayout, syncListeningLayout, motionAllowed } from "./listening-layout.js";
import { eqBadge, syncEqBadges } from "./eq-badge.js";
import { EASE_IN, EASE_OUT } from "./motion.js";

const ROW_HEIGHT = 66, selected = new Set(), rowCache = new Map();
let queueKey = "", locateOnOpen = false, state, info, editBar, editing = false, drag, dragFrame, tracks, lastPlaying = null;
const act = (action, keys = [], before = null) => call(api.playbackAction, [action, keys, before]).then(next => { updateQueue(next); return next; });
const button = (text, onclick) => el("button", { class: "btn", onclick }, text);

export function initQueue(isFull) {
  syncQueueHost();
  ["#btn-queue", "#npf-queue"].forEach(id => $(id).addEventListener("click", toggleQueue));
  // 队列增删（右键“下一首播放/加入队列末尾”、菜单操作）后主动拉一次快照：
  // 播放状态事件在暂停/静默期不一定立刻到达，靠它刷新会“有时等切歌才冒出”。
  document.addEventListener("queue-changed", () => { refreshQueue(); });
  $("#btn-queue-close").onclick = () => { closeQueue(); $(isFull() ? "#npf-queue" : "#btn-queue").focus(); };
  $("#queue-more").onclick = event => openQueueMenu(event.currentTarget);
  info = el("p", { class: "queue-info" });
  editBar = el("div", { class: "queue-toolbar", hidden: true, "aria-label": "批量编排队列" },
    button("选择待播", () => {
      const upcoming = (state?.queue_keys || []).slice(state?.track ? state.queue_index + 1 : 0);
      const all = upcoming.every(key => selected.has(key)); selected.clear();
      if (!all) upcoming.forEach(key => selected.add(key)); renderQueueRows();
    }), button("移除所选", () => act("remove", [...selected]).then(() => { selected.clear(); renderQueueRows(); })),
    button("移到下一首", () => move("next")), button("上移", () => move("up")), button("下移", () => move("down")),
    button("完成", () => setEditing(false)));
  $("#queue-body").before(info, editBar);
  const wrap = $("#queue-body"); let frame = 0;
  wrap.addEventListener("scroll", () => { if (!frame) frame = requestAnimationFrame(() => { frame = 0; renderQueueRows(); }); }, { passive: true });
  wrap.addEventListener("pointermove", event => { if (drag) { drag.y = event.clientY; event.preventDefault(); } });
  const finishDrag = event => {
    if (!drag || event.pointerId !== drag.pointer) return;
    const saved = drag; drag = null; cancelAnimationFrame(dragFrame); wrap.classList.remove("queue-dragging");
    wrap.querySelectorAll(".drop-before").forEach(node => node.classList.remove("drop-before"));
    if (event.type === "pointerup" && saved.moved) act("move", saved.keys, saved.before);
  };
  wrap.addEventListener("pointerup", finishDrag); wrap.addEventListener("pointercancel", finishDrag);
  document.addEventListener("favorite-changed", paintFavorites);
  new ResizeObserver(() => renderQueueRows()).observe(wrap);
}

function setEditing(value) {
  editing = value; selected.clear(); editBar.hidden = !editing;
  $("#queue-panel").classList.toggle("queue-editing", editing);
  rowCache.clear(); renderQueueRows(); closeFloating();
}
function openQueueMenu(anchor) {
  const run = fn => () => { closeFloating(); return fn(); };
  showFloating("队列操作", actionList([
    { label: "回到当前歌曲", icon: "audio-lines", action: run(locate) },
    { label: editing ? "结束批量编排" : "批量选择与编排", icon: "list-checks", action: run(() => setEditing(!editing)) },
    { label: `撤销移除${state?.undo_seconds ? ` · ${state.undo_seconds}s` : ""}`, icon: "undo-2", disabled: !state?.undo_seconds, action: run(() => act("undo")) },
    "-", { label: "清空队列（保留当前歌曲）", icon: "trash-2", disabled: !state?.queue?.length || (!!state.track && state.queue.length === 1), action: run(async () => { await act("clear"); toast("队列已清空，当前歌曲继续播放，可在更多操作中撤销"); }) },
  ]), { anchor });
}
export function syncQueueHost() {
  const full = document.body.classList.contains("listening-open");
  const host = $(full ? "#np-full .npf-inner" : "#app"), panel = $("#queue-panel");
  if (panel.parentElement !== host) host.append(panel);
  syncListeningLayout();
  document.dispatchEvent(new CustomEvent("queue-layout-changed"));
}
function move(direction) {
  if (!state || !selected.size) return;
  const keys = state.queue_keys, indexes = keys.map((key, index) => selected.has(key) ? index : -1).filter(i => i >= 0);
  const first = Math.min(...indexes), last = Math.max(...indexes);
  const before = direction === "next" ? keys.slice(state.queue_index + 1).find(key => !selected.has(key)) : direction === "up" ? keys[Math.max(state.queue_index + 1, first - 1)] : keys[last + 2];
  return act("move", [...selected], before || null);
}
function locate(instant = false) {
  if (!state?.queue.length) return;
  const wrap = $("#queue-body");
  // 打开面板/回到当前歌曲一律瞬时落位：不再从队列第一首平滑滑到当前曲（长列表很晕）。
  const smooth = !instant && motionAllowed();
  wrap.scrollTo({
    top: Math.max(0, state.queue_index * ROW_HEIGHT - wrap.clientHeight / 2 + ROW_HEIGHT / 2),
    behavior: smooth ? "smooth" : "auto",
  });
  // 平滑滚动时不能补 renderQueueRows()：它会用发起滚动前的 scrollTop 把 wrap.scrollTop 赋回旧值，
  // 中止刚发起的平滑滚动（长队列里定位点在几千像素外，表现就是"打开不定位"）。
  // 滚动监听器会随平滑滚动逐帧重渲染虚拟窗口。
  // 瞬时定位相反：scrollTop 已同步落位，必须立刻按新位置渲染，
  // 否则目标行还没进 DOM，flashOnArrive 的两帧兜底也可能落空（"点一次没反应"）。
  const id = state.queue[state.queue_index]?.id;
  if (!smooth) renderQueueRows();
  if (id) flashOnArrive(wrap, `.queue-item[data-id="${CSS.escape(id)}"]`, { smooth });
}
let queueAnimation = null;
function setOpen(open) {
  const panel = $("#queue-panel");
  if (open === (!panel.hidden && !panel.dataset.closing)) return;
  const previous = queueAnimation;
  queueAnimation = null;
  previous?.cancel();
  delete panel.dataset.closing;
  panel.style.pointerEvents = "";
  ["#btn-queue", "#npf-queue"].forEach(id => $(id).setAttribute("aria-expanded", String(open)));
  const apply = () => {
    animateListeningLayout(() => {
      panel.hidden = !open; document.body.classList.toggle("queue-open", open); syncListeningLayout();
    });
    document.dispatchEvent(new CustomEvent("queue-layout-changed"));
  };
  if (!open && !panel.hidden && motionAllowed() && !panel.dataset.closing) {
    // 关闭与打开对称：先滑出再隐藏，期间布局不变
    panel.dataset.closing = "1";
    panel.style.pointerEvents = "none";
    const anim = queueAnimation = panel.animate(
      [{ opacity: 1, transform: "none" }, { opacity: 0, transform: "translateX(24px)" }],
      { duration: 170, easing: EASE_IN, fill: "forwards" });
    anim.finished.then(() => {
      if (queueAnimation !== anim) return;
      queueAnimation = null;
      delete panel.dataset.closing;
      panel.style.pointerEvents = "";
      apply();
      anim.cancel();
    }, () => {});
    return;
  }
  delete panel.dataset.closing;
  panel.style.pointerEvents = "";
  apply();
  if (open && motionAllowed()) queueAnimation = panel.animate([{ opacity: 0, transform: "translateX(24px)" }, { opacity: 1, transform: "none" }], { duration: 300, easing: EASE_OUT });
}
export function toggleQueue() {
  closeFloating(false); syncQueueHost();
  const panel = $("#queue-panel");
  const open = panel.hidden || !!panel.dataset.closing;
  setOpen(open); queueKey = ""; locateOnOpen = open;
  if (open) refreshQueue();
}
// 以引擎快照为准刷新队列面板；缓存 store 里的状态可能落后于刚发生的队列变更。
export function refreshQueue() {
  if ($("#queue-panel").hidden) return Promise.resolve();
  return call(api.getPlayerState).then(next => { if (next) updateQueue(next); }).catch(() => {});
}
export function closeQueue() { closeFloating(false); setOpen(false); }
export function updateQueue(next) {
  state = store.videoPlayback ? store.audioPlayer || next : next;
  if ($("#queue-panel").hidden || !state) return;
  const ids = state.queue || [], keys = state.queue_keys || [];
  for (const key of selected) if (!keys.includes(key) || (state.track && key === keys[state.queue_index])) selected.delete(key);
  $("#queue-heading").textContent = `播放队列 · ${ids.length}`;
  const upcoming = ids.slice(state.track ? state.queue_index + 1 : 0);
  const remaining = upcoming.reduce((sum, id) => sum + (trackById(id)?.duration_ms || 0), 0) + (state.track ? Math.max(0, state.duration_ms - state.position_ms) : 0);
  info.textContent = `${upcoming.length} 首待播 · 约 ${fmtTime(remaining / (state.speed || 1))}${state.mode === "shuffle" ? " · 随机顺序" : ""}`;
  const key = JSON.stringify([keys, ids, state.queue_index, !!state.track]);
  if (key !== queueKey || tracks !== store.tracks) { queueKey = key; tracks = store.tracks; rowCache.clear(); renderQueueRows(); }
  // 播放/暂停不改变队列键：行缓存复用，需单独同步均衡器的冻结状态
  if (lastPlaying !== !!state.playing) {
    lastPlaying = !!state.playing;
    syncEqBadges($("#queue-body"), lastPlaying);
  }
  if (locateOnOpen) { locateOnOpen = false; locate(true); }
}
function startDrag(event, key) {
  if (event.button !== 0) return; event.preventDefault();
  const wrap = $("#queue-body"); wrap.setPointerCapture(event.pointerId);
  drag = { pointer: event.pointerId, keys: selected.has(key) ? [...selected] : [key], y: event.clientY, initialY: event.clientY, before: key, moved: false };
  wrap.classList.add("queue-dragging");
  const tick = () => {
    if (!drag) return;
    const rect = wrap.getBoundingClientRect(), y = drag.y;
    if (Math.abs(y - drag.initialY) > 4) drag.moved = true;
    if (y < rect.top + 38) wrap.scrollTop -= 10; else if (y > rect.bottom - 38) wrap.scrollTop += 10;
    const index = Math.max(state.track ? state.queue_index + 1 : 0, Math.min(state.queue.length, Math.round((wrap.scrollTop + y - rect.top) / ROW_HEIGHT)));
    drag.before = state.queue_keys[index] || null;
    wrap.querySelectorAll(".queue-item").forEach(row => row.classList.toggle("drop-before", row.dataset.key === drag.before));
    dragFrame = requestAnimationFrame(tick);
  }; tick();
}
function paintFavorite(row, id) {
  const favorite = !!store.stats.get(id)?.favorite, control = row.querySelector(".qi-favorite");
  control.classList.toggle("is-favorite", favorite); control.setAttribute("aria-pressed", String(favorite));
  control.title = favorite ? "取消收藏" : "收藏";
  control.setAttribute("aria-label", `${control.title} ${trackById(id)?.title || ""}`);
}
function paintFavorites() { for (const row of rowCache.values()) paintFavorite(row, row.dataset.id); }
function collapseRow(row, key) {
  const run = () => act("remove", [key]).catch((error) => {
    row.getAnimations().forEach((a) => a.cancel());
    row.style.overflow = ""; row.style.pointerEvents = "";
    throw error;
  });
  if (!motionAllowed()) return run();
  row.style.pointerEvents = "none"; row.style.overflow = "hidden";
  const anim = row.animate([
    { opacity: 1, transform: "none", height: `${row.offsetHeight}px` },
    { opacity: 0, transform: "translateX(10px)", height: "0px" },
  ], { duration: 200, easing: EASE_IN, fill: "forwards" });
  return anim.finished.catch(() => {}).then(run);
}
// 队列行菜单：右键与“更多”浮层共用同一套动作（右键多一个“添加到歌单”子菜单）。
function queueRowMenu(track, key, current, { run, submenu = false } = {}) {
  const items = [
    { label: "播放这首歌", icon: "play", disabled: !key, action: run(() => act("jump", [key])) },
    ...queueActions(track ? [track.id] : []).map(item => ({ ...item, action: run(item.action) })),
    ...(submenu && track ? [playlistSubmenu([track.id])] : []),
    { label: track && store.stats.get(track.id)?.favorite ? "取消收藏" : "收藏", icon: "heart", disabled: !track, action: run(() => toggleFavorite(track.id)) },
    { label: "评分…", icon: "star", disabled: !track, action: run(() => openRatingDialog(track)) },
    { label: "歌曲详情", icon: "file-audio", disabled: !track, action: run(() => openTrackDetails(track)) },
    "-",
    { label: "从队列移除", icon: "x", disabled: current || !key, danger: true, action: run(() => act("remove", [key])) },
  ];
  return items;
}
function createRow(id, index, key) {
  const track = trackById(id), current = !!state.track && index === state.queue_index;
  const cover = el("span", { class: "qi-cover", "aria-hidden": true }, icon("disc-3"));
  if (track?.cover_path) {
    const img = el("img", { src: coverSrc(track.cover_path, 96), alt: "", loading: "eager", decoding: "async" });
    fadeInCover(img);
    bindCoverFallback(img, track.cover_path);
    cover.append(img);
  }
  const controls = el("div", { class: "qi-actions" },
    el("button", { class: "icon-btn qi-favorite", disabled: !track, dataset: { control: "favorite" }, onclick: event => toggleFavorite(id, event.currentTarget) }, icon("heart")),
    el("button", { class: "icon-btn", disabled: !track, dataset: { control: "more" }, title: "更多", "aria-label": `${track?.title || "曲目"} 更多操作`, onclick: event => {
      const run = fn => () => { closeFloating(); return fn(); };
      showFloating(track.title, actionList(queueRowMenu(track, key, current, { run })), { anchor: event.currentTarget });
    } }, icon("more-horizontal")),
    el("button", { class: "icon-btn", disabled: current || !key, dataset: { control: "remove" }, title: current ? "当前歌曲正在播放" : "从队列移除", "aria-label": `移除 ${track?.title || "失效条目"}`, onclick: () => collapseRow(row, key) }, icon("x")));
  const row = el("div", { class: `queue-item${current ? " active" : ""}`, dataset: { key: key || `unavailable-${index}`, id }, "aria-current": current ? "true" : null,
    oncontextmenu: event => {
      if (!track) return;
      event.preventDefault(); event.stopPropagation();
      const r = event.currentTarget.getBoundingClientRect();
      showContextMenu(event.clientX || r.left, event.clientY || r.bottom,
        queueRowMenu(track, key, current, { run: fn => () => fn(), submenu: true }));
    } },
    editing ? el("input", { type: "checkbox", checked: selected.has(key), disabled: current || !key, "aria-label": `选择 ${track?.title || "失效条目"}`, dataset: { control: "select" }, onchange: event => { if (event.target.checked) selected.add(key); else selected.delete(key); } }) : null,
    editing ? el("button", { class: "queue-grip", disabled: !key || (state.track && index <= state.queue_index), "aria-label": "拖动编排待播，也可用上移下移按钮", onpointerdown: event => startDrag(event, key) }, "⠿") : null,
    el("button", { class: "queue-track-button", dataset: { control: "jump" }, onclick: event => { if (event.target.closest("[data-artist]")) return; act("jump", [key]); }, disabled: !key, "aria-label": `播放 ${track?.title || "失效条目"}` },
      el("span", { class: "qi-index" }, current ? eqBadge({ playing: state.playing }) : String(index + 1)), cover,
      el("span", { class: "qi-details" }, el("span", { class: "qi-title", title: track?.title }, track?.title || "曲目已从音乐库移除"),
        el("span", { class: "qi-artist", title: track?.artist }, ...artistCreditNodes(track?.artist || "未知歌手", { tag: "span", className: "qi-artist-link entity-link" })))), controls);
  paintFavorite(row, id); return row;
}
function renderQueueRows() {
  if (!state || $("#queue-panel").hidden) return;
  const ids = state.queue || [], keys = state.queue_keys || [], wrap = $("#queue-body"), scroll = wrap.scrollTop;
  if (!ids.length) { wrap.replaceChildren(el("div", { class: "queue-empty" },
    icon("list-music"),
    el("p", { class: "queue-empty-title" }, "队列为空"),
    el("p", { class: "muted" }, "从歌曲菜单选择「下一首播放」或「加入队列末尾」"))); return; }
  const start = Math.max(0, Math.floor(scroll / ROW_HEIGHT) - 5), end = Math.min(ids.length, start + Math.ceil(wrap.clientHeight / ROW_HEIGHT) + 12);
  const active = document.activeElement, focusKey = active.closest?.(".queue-item")?.dataset.key, focusKind = active.dataset?.control;
  const rows = ids.slice(start, end).map((id, n) => {
    const index = start + n, key = keys[index], cacheKey = key || `unavailable-${index}`;
    let row = rowCache.get(cacheKey);
    if (!row) { row = createRow(id, index, key); rowCache.set(cacheKey, row); }
    const check = row.querySelector("input"); if (check) check.checked = selected.has(key);
    return row;
  });
  for (const [key, row] of rowCache) if (!rows.includes(row)) rowCache.delete(key);
  const spacer = n => el("div", { "aria-hidden": true, style: `height:${n * ROW_HEIGHT}px;flex-shrink:0` });
  reconcileRows(wrap, [...(start ? [spacer(start)] : []), ...rows, ...(end < ids.length ? [spacer(ids.length - end)] : [])]);
  // 仅当对账真的造成偏移才写回：对平滑滚动中的元素无条件赋 scrollTop（即使同值）会中止动画，
  // 表现为打开队列/回到当前歌曲时定位被吞（长队列里定位点在几千像素外，滚动永远到不了）。
  if (wrap.scrollTop !== scroll) wrap.scrollTop = scroll;
  if (focusKey && !active.isConnected) [...wrap.querySelectorAll(".queue-item")].find(row => row.dataset.key === focusKey)?.querySelector(`[data-control="${focusKind}"]`)?.focus({ preventScroll: true });
}
