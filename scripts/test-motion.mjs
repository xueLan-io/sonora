import { test } from "node:test";
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const motion = await import(process.env.SONORA_MOTION_SOURCE
  ? pathToFileURL(process.env.SONORA_MOTION_SOURCE).href : "../app/js/motion.js");
const tick = async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); };

class Animation {
  constructor(frames) {
    this.frames = frames;
    this.finished = new Promise((resolve, reject) => { this.resolve = resolve; this.reject = reject; });
  }
  finish() { this.resolve(); }
  cancel() { this.cancelled = true; this.reject(new Error("cancelled")); }
}
class Classes {
  constructor() { this.names = new Set(); }
  add(...names) { names.forEach(name => this.names.add(name)); }
  remove(...names) { names.forEach(name => this.names.delete(name)); }
  toggle(name, on) { if (on === undefined ? this.names.has(name) : !on) this.names.delete(name); else this.names.add(name); }
  contains(name) { return this.names.has(name); }
}
class Node {
  constructor() {
    this.style = { pointerEvents: "", cssText: "" };
    this.dataset = {}; this.attributes = {}; this.animations = [];
    this.children = []; this.hidden = false; this.isConnected = true; this.textContent = "A";
    this.box = { left: 10, top: 20, width: 100, height: 100 };
    this.classList = new Classes();
  }
  animate(frames) { const a = new Animation(frames); this.animations.push(a); return a; }
  getClientRects() { return this.hidden ? [] : [this.box]; }
  getBoundingClientRect() { return this.box; }
  getAttribute(key) { return this.attributes[key] ?? null; }
  setAttribute(key, value) { this.attributes[key] = value; }
  removeAttribute(key) { delete this.attributes[key]; }
  set src(value) { this.setAttribute("src", value); }
  get src() { return this.getAttribute("src"); }
  after(node) { node.parentElement = this.parentElement; this.parentElement.children.push(node); }
  append(node) { node.parentElement = this; this.children.push(node); }
  remove() { this.isConnected = false; if (this.parentElement) this.parentElement.children = this.parentElement.children.filter(n => n !== this); }
  addEventListener() {}
  querySelector() { return this.children.find(n => n.tagName === "IMG") || null; }
  querySelectorAll(selector) {
    if (selector === ".choreo-add") return this.children.filter(n => n.classList.contains("choreo-add"));
    return this.children.filter(n => n.className === "cover-ghost");
  }
  closest(selector) {
    // 真实 closest() 会按当前 class 状态匹配；祖先摘掉 .choreo 后必须返回 null。
    if (selector === ".view.choreo" && this.choreoAncestor?.classList.contains("choreo")) {
      return this.choreoAncestor;
    }
    return null;
  }
}
const body = new Node();
const probes = [];
const flags = { reduce: false };
globalThis.document = {
  documentElement: { classList: { contains: name => name === "reduce-motion" && flags.reduce } },
  body, createElement: () => new Node(),
};
globalThis.matchMedia = () => ({ matches: false });
globalThis.getComputedStyle = node => ({ transform: node.baseTransform || "none", opacity: "1", objectFit: "contain", objectPosition: "50% 50%", borderRadius: node.baseRadius || "0px" });
globalThis.Image = class extends Node {
  constructor() { super(); this.promise = new Promise(resolve => { this.decoded = resolve; }); probes.push(this); }
  decode() { return this.promise; }
};
const image = () => { const img = new Node(); img.tagName = "IMG"; img.parentElement = new Node(); return img; };

test("a title reverting during its outgoing animation never commits the stale title", async () => {
  const n = new Node();
  motion.swapText(n, "B");
  motion.swapText(n, "A");
  n.animations[0].finish(); await tick();
  assert.equal(n.textContent, "A");
});

test("frequent identical state refreshes do not restart a pending title transition", async () => {
  const n = new Node();
  motion.swapText(n, "B");
  motion.swapText(n, "B");
  assert.equal(n.animations.length, 1);
  n.animations[0].finish(); await tick();
  assert.equal(n.textContent, "B");
  n.animations.at(-1).finish(); await tick();
});

test("out-of-order image decoding cannot restore a previous song's cover", async () => {
  const n = image(); motion.swapCover(n, "A");
  motion.swapCover(n, "B"); const b = probes.at(-1);
  motion.swapCover(n, "C"); const c = probes.at(-1);
  c.decoded(); await tick();
  assert.equal(n.src, "C");
  b.decoded(); await tick();
  assert.equal(n.src, "C");
  n.parentElement.children.forEach(g => g.animations.forEach(a => a.finish())); await tick();
});

test("an old decode cannot reveal a cover after switching to a song without artwork", async () => {
  const n = image(); motion.swapCover(n, "A");
  motion.swapCover(n, "B"); const b = probes.at(-1);
  motion.swapCover(n, ""); b.decoded(); await tick();
  assert.equal(n.hidden, true);
  assert.equal(n.src, null);
});

test("a hide animation can be reversed before hidden becomes true", async () => {
  const n = new Node();
  n.style.pointerEvents = "auto";
  motion.setHiddenFade(n, true);
  motion.setHiddenFade(n, false);
  n.animations.forEach(a => a.finish()); await tick();
  assert.equal(n.hidden, false);
  assert.equal(n.style.pointerEvents, "auto");
});

test("cancellation of an old fade does not invalidate the latest hide request", async () => {
  const n = new Node();
  motion.setHiddenFade(n, true); motion.setHiddenFade(n, false); motion.setHiddenFade(n, true);
  await tick(); n.animations.at(-1).finish(); await tick();
  assert.equal(n.hidden, true);
  assert.equal(n.style.pointerEvents, "");
});

test("missing artwork reports flight fallback synchronously", () => {
  assert.equal(motion.flyCover(new Node(), new Node()), null);
});

test("reversing cover flight leaves only one temporary image", async () => {
  const source = image(), target = image(); source.src = "A"; target.src = "A";
  motion.flyCover(source, target); motion.flyCover(target, source, { reverse: true });
  assert.equal(body.children.filter(n => n.isConnected).length, 1);
  const ghost = body.children.at(-1);
  ghost.animations[0].finish(); await tick();
  assert.equal(ghost.isConnected, true, "落地后补 100ms 淡出，幽灵不能立刻消失");
  ghost.animations[1].finish(); await tick();
  assert.equal(body.children.filter(n => n.isConnected).length, 0);
});

test("entrance animation returns to the existing layout transform", () => {
  const n = new Node(); n.baseTransform = "matrix(1, 0, 0, 1, 44.8, 0)";
  motion.arrive(n);
  assert.equal(n.animations[0].frames.at(-1).transform, n.baseTransform);
});

test("shared element flies between two arbitrary rects and lands on the target", async () => {
  const thumb = new Node(); thumb.tagName = "IMG"; thumb.src = "cover.jpg";
  thumb.box = { left: 120, top: 300, width: 96, height: 96 };
  const hero = new Node();
  hero.box = { left: 40, top: 60, width: 240, height: 240 };
  const anim = motion.sharedElement(thumb, hero, { duration: 360 });
  assert.ok(anim, "a measurable pair must produce a flight");
  const ghost = body.children.at(-1);
  assert.equal(ghost.src, "cover.jpg");
  assert.equal(ghost.style.left, "40px");
  assert.equal(ghost.style.width, "240px");
  // 起点 = 两端矩形之差：位移 80/-240，缩放 96/240
  assert.match(ghost.animations[0].frames[0].transform, /translate\(80px, 240px\)/);
  assert.match(ghost.animations[0].frames[0].transform, /scale\(0\.4, 0\.4\)/);
  assert.equal(ghost.animations[0].frames.at(-1).transform, "none");
  // 目标节点必须保持原样：隐藏它会闪出底下的占位图标
  assert.equal(hero.hidden, false);
  assert.equal(hero.style.display, undefined);
  motion.cancelSharedElement();
  await tick();
  assert.equal(ghost.isConnected, false);
});

test("a second shared element cancels the first instead of stacking ghosts", () => {
  const first = image(); first.src = "A";
  const second = image(); second.src = "B";
  const hero = new Node();
  motion.sharedElement(first, hero);
  motion.sharedElement(second, hero);
  assert.equal(body.children.filter(node => node.className === "cover-flight" && node.isConnected).length, 1);
  assert.equal(body.children.at(-1).src, "B");
  motion.cancelSharedElement();
});

test("a staged snapshot survives the source view being hidden", () => {
  const card = new Node(); card.tagName = "IMG"; card.src = "A";
  const snapshot = motion.stageShared(card);
  card.hidden = true;
  const flown = motion.takeShared();
  assert.deepEqual(flown.box, snapshot.box);
  assert.equal(motion.takeShared(), null, "取用一次后必须清空，避免下次转场重复飞行");
});

test("an expired snapshot is discarded instead of flying to a stale spot", () => {
  const card = new Node(); card.tagName = "IMG"; card.src = "A";
  motion.stageShared(card);
  // 隔了一次别的导航再用，快照描述的已经是无关的位置；maxAge:-1 表达"已过期"。
  assert.equal(motion.takeShared({ maxAge: -1 }), null);
});

test("a target scrolled out of the viewport does not fly the cover", async () => {
  globalThis.window = { innerWidth: 900, innerHeight: 600 };
  try {
    const thumb = new Node(); thumb.tagName = "IMG"; thumb.src = "cover.jpg";
    thumb.box = { left: 120, top: 300, width: 96, height: 96 };
    const hero = new Node();
    // 歌单恢复了上次的滚动位置：头图已经被滚到视口上方，此时再飞就是朝屏幕外的右上角飞。
    hero.box = { left: 40, top: -260, width: 240, height: 240 };
    assert.equal(motion.sharedElement(thumb, hero), null);
    hero.box = { left: 40, top: 900, width: 240, height: 240 };
    assert.equal(motion.sharedElement(thumb, hero), null, "视口下方的目标同样不该飞");
    assert.equal(body.children.filter(n => n.className === "cover-flight" && n.isConnected).length, 0);
    // 视口内正常飞。
    hero.box = { left: 40, top: 60, width: 240, height: 240 };
    assert.ok(motion.sharedElement(thumb, hero));
    motion.cancelSharedElement();
    await tick();
  } finally { delete globalThis.window; }
});

test("view switch is a single-layer settle: one active view, no overlay, opacity only", async () => {
  const from = new Node(), to = new Node();
  from.classList.add("active");
  assert.equal(motion.viewTransition("push", from, to), true);
  assert.equal(to.classList.contains("active"), true);
  assert.equal(from.classList.contains("active"), false);
  // 旧层必须彻底退出绘制：没有覆盖层类，也没有任何内联坐标。
  assert.equal(from.classList.contains("view-exiting"), false);
  assert.equal(from.style.position, "");
  assert.equal(from.animations.length, 0, "旧层不播退场动画——两层同时绘制就是叠影的来源");
  // 新层只动 opacity、不含 transform：入场全程矩形都是最终值，共享元素量目标不受时序影响。
  assert.equal(to.animations.length, 1);
  assert.equal(to.animations[0].frames[0].opacity, 0.7);
  assert.equal(to.animations[0].frames.at(-1).opacity, 1);
  assert.equal(to.animations[0].frames[0].transform, undefined);
  to.animations[0].finish(); await tick();
});

test("a second switch settles the previous entry instead of stacking", () => {
  const a = new Node(), b = new Node(), c = new Node();
  a.classList.add("active");
  motion.viewTransition("push", a, b);
  motion.viewTransition("push", b, c);
  assert.equal(a.classList.contains("active"), false);
  assert.equal(b.classList.contains("active"), false, "上一轮的新层立刻让位，不能停在半透明中间态");
  assert.equal(c.classList.contains("active"), true);
  assert.equal(b.animations[0].cancelled, true, "被打断的入场必须取消，否则 opacity 停在中间值");
  assert.equal(a.style.position, "");
  assert.equal(a.classList.contains("view-exiting"), false);
});

test("six rapid switches leave exactly one active view and no overlay state", () => {
  const views = Array.from({ length: 6 }, () => new Node());
  views[0].classList.add("active");
  for (let i = 1; i < views.length; i++) {
    motion.viewTransition(i % 2 ? "push" : "pop", views[i - 1], views[i]);
    assert.equal(views.filter(view => view.classList.contains("active")).length, 1, `第 ${i} 次切换后只能有一个 .active`);
  }
  motion.settleViewTransition();
  assert.equal(views.at(-1).classList.contains("active"), true);
  assert.equal(views.filter(view => view.classList.contains("view-exiting")).length, 0);
  assert.equal(views.filter(view => view.style.position === "absolute").length, 0);
});

test("reduce-motion degrades the switch to an instant cut", () => {
  flags.reduce = true;
  try {
    const from = new Node(), to = new Node();
    from.classList.add("active");
    assert.equal(motion.viewTransition("push", from, to), true);
    assert.equal(to.classList.contains("active"), true);
    assert.equal(from.classList.contains("view-exiting"), false);
    assert.equal(from.animations.length, 0);
    assert.equal(to.animations.length, 0);
  } finally { flags.reduce = false; }
});

test("view switches have a single navigation source: the legacy swapView stays gone", () => {
  // 2026-10-24 的硬切修复删掉了 swapView/settleViewExits（两视图叠加的根因）；
  // 本轮的 viewTransition 由 navigate() 独占调用，仍不恢复"第二个导航真源"。
  assert.equal(motion.swapView, undefined);
  assert.equal(motion.settleViewExits, undefined);
  assert.equal(typeof motion.viewTransition, "function");
  assert.equal(typeof motion.clearViewLayer, "function");
});

test("stagger opens up to 16 items at a 12ms step", () => {
  const nodes = Array.from({ length: 20 }, () => new Node());
  motion.stagger(nodes);
  const animated = nodes.filter(node => node.animations.length);
  assert.equal(animated.length, 16);
  assert.equal(animated[0].animations[0].frames.length, 2);
});

// ---------- 2026-12-08 动效体系：令牌 / 轻重档 / 编排 / 新增项淡入 ----------
test("motion tokens match the CSS custom properties", () => {
  assert.equal(motion.DUR_FLICK, 110);
  assert.equal(motion.DUR_MICRO, 140);
  assert.equal(motion.DUR_STD, 220);
  assert.equal(motion.DUR_ENTER, 260);
  assert.equal(motion.EASE_ENTER, "cubic-bezier(.16,1,.3,1)");
  assert.equal(motion.EASE_EXIT, "cubic-bezier(.3,0,.8,.4)");
  assert.equal(motion.EASE_SLIDE, "cubic-bezier(.25,.8,.25,1)");
  assert.equal(motion.DY_S, 8);
  assert.equal(motion.DY_M, 12);
});

test("light tier stays a single-layer opacity settle with no transform", () => {
  const from = new Node(), to = new Node();
  from.classList.add("active");
  assert.equal(motion.viewTransition("replace", from, to, { tier: "light" }), true);
  assert.equal(to.classList.contains("active"), true);
  assert.equal(from.classList.contains("active"), false);
  assert.equal(from.animations.length, 0, "旧层不播退场动画——两层同时绘制就是叠影的来源");
  assert.equal(to.animations.length, 1);
  assert.equal(to.animations[0].frames[0].opacity, 0.7);
  assert.equal(to.animations[0].frames[0].transform, undefined);
  assert.equal(to.animations[0].frames[0].clipPath, undefined);
  motion.settleViewTransition();
});

test("heavy tier wipes in with clip-path inset: push from right, pop from left", () => {
  for (const [mode, expected] of [["push", "inset(0 0 0 100%)"], ["pop", "inset(0 100% 0 0)"]]) {
    const from = new Node(), to = new Node();
    from.classList.add("active");
    assert.equal(motion.viewTransition(mode, from, to, { tier: "heavy" }), true);
    assert.equal(from.animations.length, 0, `${mode}: 旧层同帧退出，绝不双层绘制`);
    assert.equal(to.animations.length, 1);
    const frames = to.animations[0].frames;
    assert.equal(frames[0].clipPath, expected, `${mode}: 整侧擦入方向`);
    assert.equal(frames.at(-1).clipPath, "inset(0 0 0 0)");
    assert.equal(frames[0].opacity, undefined, "重档不叠加 opacity，避免又脏又慢");
    assert.equal(frames[0].transform, undefined, "重档不含位移，共享元素量矩形不受时序影响");
    motion.settleViewTransition();
  }
});

test("an interrupted wipe clears clipPath and leaves no inline residue", () => {
  const from = new Node(), to = new Node();
  from.classList.add("active");
  to.style.clipPath = "inset(0 0 0 40%)"; // 模拟旧版本留下的内联值
  motion.viewTransition("push", from, to, { tier: "heavy" });
  motion.settleViewTransition();
  assert.equal(to.style.clipPath, "");
  assert.equal(to.style.willChange, "");
  assert.equal(to.classList.contains("view-exiting"), false);
});

test("reduce-motion skips the heavy wipe entirely", () => {
  flags.reduce = true;
  try {
    const from = new Node(), to = new Node();
    from.classList.add("active");
    motion.viewTransition("push", from, to, { tier: "heavy" });
    assert.equal(to.animations.length, 0);
    assert.equal(to.classList.contains("active"), true);
    motion.settleViewTransition();
  } finally { flags.reduce = false; }
});

test("choreography is a single class on the view root and clears itself", () => {
  const root = new Node();
  assert.equal(motion.runChoreography(root), true);
  assert.equal(root.classList.contains("choreo"), true, "JS 只挂 class，不逐元素写 style");
  const child = new Node();
  child.classList.add("choreo-add");
  root.append(child);
  motion.clearChoreography(root);
  assert.equal(root.classList.contains("choreo"), false);
  assert.equal(child.classList.contains("choreo-add"), false, "deactivate 时子节点编排 class 一并清理");
});

test("reduce-motion does not add the choreography class", () => {
  flags.reduce = true;
  try {
    const root = new Node();
    assert.equal(motion.runChoreography(root), false);
    assert.equal(root.classList.contains("choreo"), false);
  } finally { flags.reduce = false; }
});

test("contentEntrance lets CSS choreograph the first screen, fades later data only", () => {
  const view = new Node();
  view.classList.add("choreo");
  const nodes = Array.from({ length: 3 }, () => new Node());
  const container = new Node();
  container.choreoAncestor = view;
  // 激活窗口内：CSS 已接管首屏，JS 不额外播动画
  assert.equal(motion.contentEntrance(nodes, container), false);
  assert.equal(nodes.filter(n => n.classList.contains("choreo-add")).length, 0);
  // 窗口外（筛选 / 搜索 / 分页）：只淡入新增项
  view.classList.remove("choreo");
  assert.equal(motion.contentEntrance(nodes, container), true);
  assert.equal(nodes.filter(n => n.classList.contains("choreo-add")).length, 3);
  for (const node of nodes) node.classList.remove("choreo-add");
});

test("markAdded is a no-op under reduce-motion", () => {
  flags.reduce = true;
  try {
    const node = new Node();
    motion.markAdded([node]);
    assert.equal(node.classList.contains("choreo-add"), false);
  } finally { flags.reduce = false; }
});

test("a shared element fades its ghost out after landing instead of blinking off", async () => {
  const thumb = new Node(); thumb.tagName = "IMG"; thumb.src = "cover.jpg";
  thumb.box = { left: 10, top: 20, width: 60, height: 60 };
  const hero = new Node();
  hero.box = { left: 40, top: 60, width: 240, height: 240 };
  motion.sharedElement(thumb, hero, { duration: 240, settleScale: true });
  const ghost = body.children.at(-1);
  assert.equal(ghost.animations.length, 1, "飞行期间只有一条动画");
  ghost.animations[0].finish(); await tick();
  assert.equal(ghost.animations.length, 2, "落地后补一条 100ms 淡出");
  const fade = ghost.animations[1];
  assert.equal(fade.frames[0].opacity, 1);
  assert.equal(fade.frames.at(-1).opacity, 0);
  assert.match(fade.frames.at(-1).transform, /scale\(1\.04\)/, "全屏页封面带轻微放大收尾");
  assert.equal(ghost.isConnected, true, "淡出期间幽灵还在，避免像素不对齐闪跳");
  fade.finish(); await tick();
  assert.equal(ghost.isConnected, false, "淡出结束才移除");
});
