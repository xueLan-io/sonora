// 动效工具：JS 编排动画的唯一入口。
// 原则：进入用 ease-out，退出用 ease-in 且更短；位移不超过 12px；
// 所有入口先检查 reduce-motion，CSS 侧由 design-system.css 的全局降级规则兜底。

// 与 design-system.css 的 --ease-out/--ease-in/--ease-spring token 保持同值。
export const EASE_OUT = "cubic-bezier(.18,.6,.22,1)";
export const EASE_IN = "cubic-bezier(.45,.05,.65,.2)";
export const EASE_SPRING = "cubic-bezier(.34,1.56,.64,1)";
const REDUCE = "(prefers-reduced-motion: reduce)";
const ownedAnimations = new WeakMap();

// Cancel only animations owned by this module. Cancelling an entire subtree also
// cancels CSS record rotations and unrelated lyric/cover transitions.
export function cancelMotion(node, channel = "surface") {
  const channels = ownedAnimations.get(node);
  const animation = channels?.get(channel);
  channels?.delete(channel);
  animation?.cancel();
}

export function animateMotion(node, frames, options, channel = "surface") {
  if (!node?.animate) return null;
  cancelMotion(node, channel);
  const channels = ownedAnimations.get(node) || new Map();
  ownedAnimations.set(node, channels);
  const animation = node.animate(frames, options);
  channels.set(channel, animation);
  const forget = () => { if (channels.get(channel) === animation) channels.delete(channel); };
  animation.finished.then(forget, forget);
  return animation;
}

export function motionAllowed() {
  return !document.documentElement.classList.contains("reduce-motion") &&
    !matchMedia(REDUCE).matches;
}

/** 入场：淡入 + 轻微位移。dy 为负时从上方进入。 */
export function arrive(node, { duration = 240, dy = 8, delay = 0 } = {}) {
  if (!node?.animate) return null;
  const running = ownedAnimations.get(node)?.has("surface");
  const current = running ? getComputedStyle(node) : null;
  const from = current ? { opacity: current.opacity, transform: current.transform } : null;
  cancelMotion(node);
  if (!motionAllowed()) return null;
  const base = getComputedStyle(node).transform;
  return animateMotion(node,
    [from || { opacity: 0, transform: `translateY(${dy}px) ${base === "none" ? "" : base}` }, { opacity: 1, transform: base }],
    { duration, easing: EASE_OUT, delay, fill: "backwards" },
  );
}

/** 首屏可见内容的交错入场（不触碰虚拟列表的 reconcile 逻辑） */
export function stagger(nodes, { duration = 280, dy = 9, step = 15, cap = 10, delay = 0 } = {}) {
  if (!motionAllowed()) return;
  let seen = 0;
  for (const node of nodes) {
    if (seen >= cap) break;
    arrive(node, { duration, dy, delay: delay + seen * step });
    ++seen;
  }
}

/** 弹跳反馈：收藏、关键状态切换 */
export function pop(node, { scale = 1.2, duration = 300 } = {}) {
  if (!node?.animate || !motionAllowed()) return;
  cancelMotion(node);
  const base = getComputedStyle(node).transform;
  animateMotion(node, [
    { transform: base, easing: EASE_OUT },
    { transform: `${base === "none" ? "" : base} scale(${scale})`, offset: .4, easing: EASE_IN },
    { transform: base },
  ], { duration });
}

/** 文本替换：上移淡出 → 下移淡入；内容未变化时静默 */
const textPending = new WeakMap();
export function swapText(node, text, { dy = 5, out = 110, duration = 170 } = {}) {
  if (!node) return false;
  const pending = textPending.get(node);
  if (pending?.text === text) return false;
  if (!node.animate || !motionAllowed() || !node.getClientRects().length || node.textContent === text) {
    textPending.delete(node);
    cancelMotion(node);
    node.textContent = text;
    return false;
  }
  if (pending?.phase === "out") { pending.text = text; return false; }
  const entry = { text, phase: "out" };
  textPending.set(node, entry);
  const anim = animateMotion(node,
    [{ opacity: 1, transform: "none" }, { opacity: 0, transform: `translateY(${-dy}px)` }],
    { duration: out, easing: EASE_IN, fill: "forwards" },
  );
  const settle = () => {
    if (textPending.get(node) !== entry) return;
    node.textContent = entry.text;
    entry.phase = "in";
    anim.cancel();
    const incoming = animateMotion(node,
      [{ opacity: 0, transform: `translateY(${dy}px)` }, { opacity: 1, transform: "none" }],
      { duration, easing: EASE_OUT },
    );
    const done = () => { if (textPending.get(node) === entry) textPending.delete(node); };
    incoming.finished.then(done, done);
  };
  anim.finished.then(settle, () => { if (textPending.get(node) === entry) textPending.delete(node); });
  return true;
}

/** 前景封面交叉淡入：旧图以幽灵层盖在新图上，新图解码完成后幽灵层淡出 */
const coverRequests = new WeakMap();
export function swapCover(img, url, { duration = 320 } = {}) {
  if (!img) return;
  const next = url || "";
  const previous = coverRequests.get(img);
  if (previous?.url === next) return;
  previous?.dispose();
  const request = { url: next, dispose() { clearTimeout(request.timer); request.animation?.cancel(); request.ghost?.remove(); } };
  coverRequests.set(img, request);
  img.dataset.coverUrl = next;
  const apply = () => {
    if (next) { img.hidden = false; if (img.getAttribute("src") !== next) img.src = next; }
    else { img.hidden = true; img.removeAttribute("src"); }
  };
  if (!next || !img.animate || !motionAllowed() || !img.getAttribute("src") || img.hidden) { apply(); return; }
  const reveal = () => {
    clearTimeout(request.timer);
    if (coverRequests.get(img) !== request) return;
    const prev = img.getAttribute("src");
    if (!motionAllowed() || !prev || !img.getClientRects().length) { apply(); return; }
    const ghost = document.createElement("img");
    request.ghost = ghost;
    ghost.className = "cover-ghost";
    ghost.alt = "";
    ghost.setAttribute("aria-hidden", "true");
    ghost.src = prev;
    ghost.addEventListener("error", () => ghost.remove(), { once: true });
    const hostStyle = getComputedStyle(img);
    ghost.style.objectFit = hostStyle.objectFit;
    ghost.style.objectPosition = hostStyle.objectPosition;
    img.after(ghost);
    apply();
    const anim = request.animation = ghost.animate([{ opacity: 1 }, { opacity: 0 }], { duration, easing: EASE_OUT, fill: "forwards" });
    anim.finished.catch(() => {}).then(() => ghost.remove());
  };
  const probe = new Image();
  probe.src = next;
  // 解码完成再换图，避免闪白；异常或超时则直接切换
  Promise.race([
    Promise.resolve(probe.decode?.()).catch(() => {}),
    new Promise((resolve) => { request.timer = setTimeout(resolve, 800); }),
  ]).then(reveal);
}

let coverFlight = null;
export function cancelCoverFlight() { coverFlight?.cancel(); coverFlight = null; }

/** 全屏听歌页开合：返回 Animation；无法飞行时同步返回 null，调用方可立即回退。
 *  目标封面保持可见，幽灵层在其上方飞入/飞回——隐藏目标会让槽位闪出占位图标。 */
export function flyCover(source, target, { duration = 420, reverse = false } = {}) {
  cancelCoverFlight();
  if (!source || !target || !source.animate || !motionAllowed() || source.hidden || target.hidden) return null;
  const from = source.getBoundingClientRect();
  const to = target.getBoundingClientRect();
  const src = source.getAttribute("src");
  if (!src || from.width < 8 || from.height < 8 || to.width < 8 || to.height < 8)
    return null;
  const ghost = document.createElement("img");
  ghost.className = "cover-flight";
  ghost.src = src;
  ghost.alt = "";
  ghost.setAttribute("aria-hidden", "true");
  Object.assign(ghost.style, {
    position: "fixed", margin: "0", zIndex: "3000", pointerEvents: "none", objectFit: getComputedStyle(target).objectFit,
    left: `${to.left}px`, top: `${to.top}px`, width: `${to.width}px`, height: `${to.height}px`,
    transformOrigin: "0 0",
  });
  document.body.append(ghost);
  const anim = ghost.animate([
    {
      transform: `translate(${from.left - to.left}px, ${from.top - to.top}px) scale(${from.width / to.width}, ${from.height / to.height})`,
      borderRadius: reverse ? "14px" : "8px",
    },
    { transform: "none", borderRadius: reverse ? "8px" : "18px" },
  ], { duration, easing: reverse ? EASE_IN : EASE_OUT });
  const flight = { cancel() { anim.cancel(); ghost.remove(); } };
  coverFlight = flight;
  const finish = () => { ghost.remove(); if (coverFlight === flight) coverFlight = null; };
  anim.finished.then(finish, finish);
  return anim;
}

const hideFades = new WeakMap();
/** hidden 属性驱动的双向淡入淡出：状态不变时无操作，重新展示可打断退出 */
export function setHiddenFade(node, hidden, { duration = 160 } = {}) {
  if (!node) return;
  const running = hideFades.get(node);
  if (running?.hidden === hidden || (!running && node.hidden === hidden)) return;
  const opacity = running ? getComputedStyle(node).opacity : hidden ? 1 : 0;
  hideFades.delete(node);
  running?.animation.cancel();
  const pointerEvents = running?.pointerEvents ?? node.style.pointerEvents;
  node.style.pointerEvents = pointerEvents;
  if (!node.animate || !motionAllowed()) { node.hidden = hidden; return; }
  node.hidden = false;
  const animation = animateMotion(node, [{ opacity }, { opacity: hidden ? 0 : 1 }], { duration, easing: hidden ? EASE_IN : EASE_OUT, fill: "forwards" }, "visibility");
  const entry = { hidden, animation, pointerEvents };
  hideFades.set(node, entry);
  if (hidden) {
    node.style.pointerEvents = "none";
  }
  const finish = () => {
    if (hideFades.get(node) !== entry) return;
    hideFades.delete(node);
    node.hidden = hidden;
    node.style.pointerEvents = pointerEvents;
    animation.cancel();
  };
  animation.finished.then(finish, finish);
}
