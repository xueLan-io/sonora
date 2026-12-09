// 动效工具：JS 编排动画的唯一入口。
// 原则：进入用 ease-out，退出用 ease-in 且更短；位移不超过 24px，每层只动一个主属性；
// 所有入口先检查 reduce-motion，CSS 侧由 design-system.css 的全局降级规则兜底。

// 与 design-system.css 的 --ease-out/--ease-in/--ease-spring token 保持同值。
export const EASE_OUT = "cubic-bezier(.18,.6,.22,1)";
export const EASE_IN = "cubic-bezier(.45,.05,.65,.2)";
export const EASE_SPRING = "cubic-bezier(.34,1.56,.64,1)";

// 2026-12-08 动效令牌（与 design-system.css 同值）。新增动效一律只用
// opacity / transform / clip-path，禁止 width / height / top / left 参与动画。
export const DUR_FLICK = 110;   // 轻档视图落定（--dur-flick）
export const DUR_MICRO = 140;  // hover、按下、工具条落位（--dur-micro）
export const DUR_STD = 220;    // 视图入场、滑块、揭示（--dur-std）
export const DUR_ENTER = 260;  // 列表 stagger 单项（--dur-enter）
export const EASE_ENTER = "cubic-bezier(.16,1,.3,1)";
export const EASE_EXIT = "cubic-bezier(.3,0,.8,.4)";
export const EASE_SLIDE = "cubic-bezier(.25,.8,.25,1)";
export const DY_S = 8;
export const DY_M = 12;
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

/** 首屏可见内容的交错入场（不触碰虚拟列表的 reconcile 逻辑）。
 *  cap 16 / 步进 12ms：16 个 12ms 只铺到 180ms，最后一批仍在首屏可感范围内。 */
export function stagger(nodes, { duration = 280, dy = 9, step = 12, cap = 16, delay = 0 } = {}) {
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

// ---------- 内容编排（CSS class 驱动）----------
// 契约：JS 只挂/摘 class，不逐元素写 style。批次与 delay 全在 motion.css。
// 编排 class 在动画周期结束后自动摘掉，所以筛选 / 搜索 / 分页重建的 DOM 不会重跑入场。
// 批次 3 的最后一项：delay 80ms + 11×10ms 步进 + 260ms 单项时长 = 450ms。
// class 必须活到整批播完，否则 animation-fill-mode:both 的行会中途被打断并跳到终态。
const CHOREO_STEPS = 11, CHOREO_STEP_MS = 10, CHOREO_DELAY = 80;
const CHOREO_TOTAL = CHOREO_DELAY + CHOREO_STEPS * CHOREO_STEP_MS + DUR_ENTER;
const choreoTimers = new WeakMap();

export function runChoreography(root) {
  if (!root?.classList) return false;
  clearChoreography(root);
  if (!motionAllowed()) return false; // reduce-motion：直接出现
  root.classList.add("choreo");
  const timer = setTimeout(() => {
    root.classList.remove("choreo");
    choreoTimers.delete(root);
  }, CHOREO_TOTAL + 20);
  choreoTimers.set(root, timer);
  return true;
}

export function clearChoreography(root) {
  if (!root?.classList) return;
  const timer = choreoTimers.get(root);
  if (timer) clearTimeout(timer);
  choreoTimers.delete(root);
  root.classList.remove("choreo");
  // 视图 deactivate 时逐节点清理新增项 class，保证下次激活编排干净。
  const added = root.querySelectorAll?.(".choreo-add");
  if (added?.forEach) added.forEach(node => node.classList?.remove("choreo-add"));
}

/** 数据变化（筛选 / 搜索 / 分页）只淡入新增项，不重跑整屏 stagger。 */
export function markAdded(nodes) {
  if (!motionAllowed()) return;
  const list = Array.from(nodes || []);
  for (const node of list) node?.classList?.add("choreo-add");
  setTimeout(() => {
    for (const node of list) node?.classList?.remove("choreo-add");
  }, DUR_MICRO + 20);
}

/** 内容渲染统一入口：视图激活的编排窗口内由 CSS 接管，什么都不做；
 *  窗口外（筛选 / 搜索 / 分页 / 异步数据晚到）只淡入新增项，不重跑位移编排。
 *  这样 render/refresh 无论被谁调用都不需要自己判断"是不是刚进这个页"。 */
export function contentEntrance(nodes, container) {
  if (!container || !motionAllowed()) return false;
  const view = container.closest?.(".view.choreo");
  if (view) return false; // CSS 编排已接管首屏
  markAdded(nodes);
  return true;
}

/** 文本替换：上移淡出 → 下移淡入，合计 200ms（与封面交叉淡入同长）；内容未变化时静默。
 *  文字不做真正的两行重叠交叉——两串字叠在一起会糊，短促的淡出/淡入在 200ms 内观感等价。 */
const textPending = new WeakMap();
export function swapText(node, text, { dy = DY_S, out = 90, duration = 110 } = {}) {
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
    { duration: out, easing: EASE_EXIT, fill: "forwards" },
  );
  const settle = () => {
    if (textPending.get(node) !== entry) return;
    node.textContent = entry.text;
    entry.phase = "in";
    anim.cancel();
    const incoming = animateMotion(node,
      [{ opacity: 0, transform: `translateY(${dy}px)` }, { opacity: 1, transform: "none" }],
      { duration, easing: EASE_ENTER },
    );
    const done = () => { if (textPending.get(node) === entry) textPending.delete(node); };
    incoming.finished.then(done, done);
  };
  anim.finished.then(settle, () => { if (textPending.get(node) === entry) textPending.delete(node); });
  return true;
}

/** 前景封面交叉淡入：旧图以幽灵层盖在新图上，新图解码完成后幽灵层淡出。
 *  2026-12-08：200ms，新图同步做 scale(.96→1) 落定（只用 opacity / transform）。 */
const coverRequests = new WeakMap();
export function swapCover(img, url, { duration = 200 } = {}) {
  if (!img) return;
  const next = url || "";
  const previous = coverRequests.get(img);
  if (previous?.url === next) return;
  previous?.dispose();
  const request = { url: next, dispose() { clearTimeout(request.timer); request.animation?.cancel(); request.landing?.cancel(); request.ghost?.remove(); } };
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
    // 新封面轻微放大落定；目标保持原位，不参与 FLIP 的 transform 通道。
    if (img.getClientRects().length) {
      request.landing = img.animate(
        [{ opacity: 0, transform: "scale(.96)" }, { opacity: 1, transform: "none" }],
        { duration, easing: EASE_ENTER },
      );
      request.landing.finished.catch(() => {});
    }
  };
  const probe = new Image();
  probe.src = next;
  // 解码完成再换图，避免闪白；异常或超时则直接切换
  Promise.race([
    Promise.resolve(probe.decode?.()).catch(() => {}),
    new Promise((resolve) => { request.timer = setTimeout(resolve, 800); }),
  ]).then(reveal);
}

// ---------- 共享元素（FLIP） ----------
// 一个 primitive 同时服务「播放条封面 ↔ 全屏页封面」「专辑卡/歌单卡 → 详情页头图」：
// 量出两端的矩形、圆角与图片内容，用一个幽灵层从起点飞成终点，落地即移除。
// 目标节点全程保持可见——隐藏它会露出底下的占位图标（2026-10-24 回归）。

const radiusOf = (value, fallback = "0px") => {
  if (typeof value === "number" && Number.isFinite(value)) return `${value}px`;
  if (typeof value === "string" && value.trim()) return value.trim();
  return fallback;
};

/** 量取一个「封面槽」：node 可以是 <img>，也可以是内部含 <img> 的容器（推荐容器：
 *  圆角与裁切在容器上）。返回快照而非元素——视图一旦 display:none 就再也量不出尺寸。 */
export function measureShared(node, { radius } = {}) {
  if (!node?.getBoundingClientRect || node.hidden) return null;
  const box = node.getBoundingClientRect();
  if (!(box.width >= 8 && box.height >= 8)) return null;
  const img = node.tagName === "IMG" ? node : node.querySelector?.("img");
  const src = img?.getAttribute?.("src");
  if (!src) return null;
  const style = getComputedStyle(node);
  const imageStyle = img && img !== node ? getComputedStyle(img) : style;
  return {
    src,
    box: { left: box.left, top: box.top, width: box.width, height: box.height },
    radius: radiusOf(radius, radiusOf(style.borderRadius)),
    objectFit: imageStyle.objectFit && imageStyle.objectFit !== "fill" ? imageStyle.objectFit : style.objectFit || "cover",
    objectPosition: imageStyle.objectPosition || "50% 50%",
    at: performance.now(),
  };
}

let sharedFlight = null;
export function cancelSharedElement() { sharedFlight?.cancel(); sharedFlight = null; }
/** 旧名：播放条封面飞行与共享元素共用同一条幽灵层，取消语义也必须共用。 */
export function cancelCoverFlight() { cancelSharedElement(); }

// 点击瞬间就得量好来源矩形：进入详情页后旧视图马上会被隐藏或降为覆盖层。
let staged = null;
export function stageShared(node, { radius, kind = "" } = {}) {
  staged = measureShared(node, { radius });
  if (staged) { staged.at = performance.now(); staged.kind = kind; }
  return staged;
}
/** 取用暂存的来源快照。kind 必须匹配，且不能超过 maxAge——快照描述的是"刚刚这一次点击"，
 *  隔了一次别的导航再用，只会把封面飞向一个早已无关的位置。
 *  宽限从 700ms 收到 320ms：留够"点击 → 渲染完成"的时间，又不给陈旧快照可乘之机。 */
export function takeShared({ maxAge = 320, kind = "" } = {}) {
  const snapshot = staged;
  staged = null;
  if (!snapshot) return null;
  if (kind && snapshot.kind !== kind) return null;
  if (performance.now() - snapshot.at > maxAge) return null;
  return snapshot;
}
export function discardShared() { staged = null; }

/** from 可以是元素，也可以是 measureShared/stageShared 的快照。返回动画；无法飞行时同步返回 null。 */
export function sharedElement(from, to, { duration = 340, radius, fromRadius, toRadius, settleScale = false } = {}) {
  cancelSharedElement();
  if (!to?.getBoundingClientRect) return null;
  // 快照判定不能只看 box：元素本身也可能有同名属性（测试替身就有），
  // radius 是快照独有的字符串字段。
  const snapshot = from?.box && typeof from.box.width === "number" && typeof from.radius === "string";
  const source = snapshot ? from : measureShared(from, { radius: fromRadius ?? radius });
  if (!source) return null;
  if (!motionAllowed()) return null;
  const box = to.getBoundingClientRect();
  if (!(box.width >= 8 && box.height >= 8)) return null;
  // 目标必须真的画在视口里。歌单/专辑详情会恢复上次的滚动位置，头图可能已经被滚到视口
  // 上方；此时照旧飞行，幽灵层就是朝屏幕外的右上角飞——用户 2026-12-08 报的"封面乱飞"
  // 就是这一条（滚动记忆 + 无可见性判断）。测试环境没有 window，用极大值兜底不误拦。
  const vw = globalThis.window?.innerWidth ?? 1e5;
  const vh = globalThis.window?.innerHeight ?? 1e5;
  // bottom/right 是 DOMRect 的派生属性，测试替身与某些 polyfill 只给 left/top/size；
  // 缺了就算出来，避免 `undefined <= 2` 恒为 false 把校验悄悄跳过。
  const bottom = box.bottom ?? box.top + box.height;
  const right = box.right ?? box.left + box.width;
  if (bottom <= 2 || box.top >= vh - 2 || right <= 2 || box.left >= vw - 2) return null;
  const ghost = document.createElement("img");
  ghost.className = "cover-flight";
  ghost.src = source.src;
  ghost.alt = "";
  ghost.setAttribute("aria-hidden", "true");
  Object.assign(ghost.style, {
    position: "fixed", margin: "0", zIndex: "3000", pointerEvents: "none",
    objectFit: source.objectFit, objectPosition: source.objectPosition,
    left: `${box.left}px`, top: `${box.top}px`, width: `${box.width}px`, height: `${box.height}px`,
    transformOrigin: "0 0", willChange: "transform",
  });
  document.body.append(ghost);
  const anim = ghost.animate([
    {
      transform: `translate(${source.box.left - box.left}px, ${source.box.top - box.top}px) scale(${source.box.width / box.width}, ${source.box.height / box.height})`,
      borderRadius: radiusOf(source.radius),
    },
    { transform: "none", borderRadius: radiusOf(toRadius ?? radius, radiusOf(getComputedStyle(to).borderRadius)) },
  ], { duration, easing: EASE_SLIDE });
  const flight = { cancel() { anim.cancel(); settle?.cancel(); ghost.remove(); } };
  sharedFlight = flight;
  // 落地后用 100ms 淡出幽灵再移除，避免目标与幽灵像素不对齐时闪跳。
  // 目标元素全程保持原位、保持可见；淡出期间只动幽灵的 opacity / scale。
  let settle = null;
  const finish = () => { if (sharedFlight === flight) sharedFlight = null; ghost.remove(); };
  const landed = () => {
    // 淡出的 100ms 里继续把 flight 挂在 sharedFlight 上：连续导航时新一次飞行要能
    // 取消掉正在淡出的旧幽灵，否则两帧里会出现两个 cover-flight 叠在一起。
    if (sharedFlight !== flight) { finish(); return; }
    if (!motionAllowed()) { finish(); return; }
    settle = ghost.animate(
      settleScale
        ? [{ opacity: 1, transform: "none" }, { opacity: 0, transform: "scale(1.04)" }]
        : [{ opacity: 1 }, { opacity: 0 }],
      { duration: 100, easing: EASE_EXIT, fill: "forwards" },
    );
    settle.finished.then(finish, finish);
  };
  anim.finished.then(landed, finish);
  return anim;
}

/** 全屏听歌页开合：返回 Animation；无法飞行时同步返回 null，调用方可立即回退。
 *  目标封面保持可见，幽灵层在其上方飞入/飞回——隐藏目标会让槽位闪出占位图标。 */
export function flyCover(source, target, { duration = 280, reverse = false } = {}) {
  if (!source || !target || !source.animate || source.hidden || target.hidden) return null;
  return sharedElement(source, target, {
    duration,
    settleScale: !reverse,
    fromRadius: reverse ? "14px" : "8px",
    toRadius: reverse ? "8px" : "18px",
  });
}

// ---------- 整页转场：单层落定 ----------
// 任意时刻 DOM 里只有一个 .view.active 参与绘制。
//
// 2026-12-08 重写。旧实现（.view-exiting 覆盖层 + 整页位移/交叉溶解）有三个结构性缺陷，
// 全部来自"两层同时绘制"：
//   1. 两页背景都是透明的（壁纸从 body 透上来），结构差异大的页面并排时会互相透出内容，
//      观感就是"过渡叠在一起"——音乐库 / 收听排行 / MV 三页结构完全不同，最明显。
//   2. 整页位移要 240ms 才走完，用户能清楚看到中间态；而它换来的方向感并不值这个价。
//   3. 共享元素在 navigate() 同步返回后立刻量目标矩形，此时新视图还停在 translateX(100%)，
//      量到的坐标在屏幕外——幽灵层于是"往右上角飞"。
//
// 新方案只有一条规则：旧视图同一帧撤销 .active（立刻退出绘制），新视图只做 110ms 的
// 纯 opacity 落定。没有 transform，所以入场全程 getBoundingClientRect 都是最终值，
// 共享元素量目标不受时序影响。结构差异再大也不可能叠影，因为没有第二层。
//
// clearViewLayer 保留：升级后的第一帧可能还挂着旧版本写入的内联坐标，navigate() 会先清。

const VIEW_LAYER_STYLE = ["position", "left", "top", "width", "height", "margin", "zIndex", "pointerEvents", "willChange", "clipPath"];
let viewFlight = null;

/** 撤销一层视图的覆盖层状态；被打断时先结算，避免幽灵层残留。 */
export function clearViewLayer(node) {
  if (!node) return;
  cancelMotion(node, "view");
  node.classList.remove("view-exiting");
  for (const name of VIEW_LAYER_STYLE) node.style[name] = "";
}

export function settleViewTransition() {
  const flight = viewFlight;
  viewFlight = null;
  flight?.settle();
}

/** 单层落定 + 轻重两档。任意时刻只有一个 .view.active 参与绘制。
 *
 *  轻档（默认，主导航平级）：新层 110ms 纯 opacity 0.7→1，不含 transform；
 *  感知上的"转场"由内容编排层（runChoreography）承担。
 *  重档（层级推进）：新层用 clip-path inset() 整侧擦入 220ms。push 从右、pop 从左，
 *  不用 circle()——点击点与揭示区域对不上时圆形揭示会显得指向错误。
 *  WAAPI 不写内联样式，动画结束 clip-path 自然回到 CSS 值，滚动容器不会残留合成层；
 *  clearViewLayer / settleViewTransition 仍显式清 clipPath，兜住旧版本留下的内联值。
 *
 *  返回 true 表示已完成交接；reduce-motion 下返回 false 让调用方知道这是硬切。 */
export function viewTransition(mode, fromRoot, toRoot, { duration, tier = "light" } = {}) {
  settleViewTransition();
  if (!toRoot) return false;
  const same = !fromRoot || fromRoot === toRoot;
  if (!same) {
    // 先让旧层退出绘制（同一帧内完成，浏览器不会画出中间态），再让新层进场。
    clearViewLayer(fromRoot);
    fromRoot.classList.remove("active");
  }
  // 新层可能带着上一轮的内联坐标/动画：进场前统一清掉。
  clearViewLayer(toRoot);
  toRoot.classList.add("active");
  if (same || !motionAllowed()) return !same;
  const heavy = tier === "heavy";
  const frames = heavy
    ? mode === "pop"
      ? [{ clipPath: "inset(0 100% 0 0)" }, { clipPath: "inset(0 0 0 0)" }]  // 从左擦入
      : [{ clipPath: "inset(0 0 0 100%)" }, { clipPath: "inset(0 0 0 0)" }]  // 从右擦入（push / replace）
    : [{ opacity: 0.7 }, { opacity: 1 }];
  const anim = animateMotion(
    toRoot,
    frames,
    {
      duration: duration ?? (heavy ? DUR_STD : DUR_FLICK),
      easing: heavy ? EASE_ENTER : EASE_OUT,
      fill: "none",
    },
    "view",
  );
  if (!anim) return true;
  const flight = { settle() { cancelMotion(toRoot, "view"); clearViewLayer(toRoot); } };
  viewFlight = flight;
  const done = () => { if (viewFlight === flight) viewFlight = null; };
  anim.finished.then(done, done);
  return true;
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
