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
class Node {
  constructor() {
    this.style = { pointerEvents: "", cssText: "" };
    this.dataset = {}; this.attributes = {}; this.animations = [];
    this.children = []; this.hidden = false; this.isConnected = true; this.textContent = "A";
    this.box = { left: 10, top: 20, width: 100, height: 100 };
    this.classList = { remove() {} };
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
  querySelectorAll() { return this.children.filter(n => n.className === "cover-ghost"); }
}
const body = new Node();
const probes = [];
globalThis.document = { documentElement: { classList: { contains: () => false } }, body, createElement: () => new Node() };
globalThis.matchMedia = () => ({ matches: false });
globalThis.getComputedStyle = node => ({ transform: node.baseTransform || "none", opacity: "1", objectFit: "contain", objectPosition: "50% 50%" });
globalThis.Image = class extends Node {
  constructor() { super(); this.promise = new Promise(resolve => { this.decoded = resolve; }); probes.push(this); }
  decode() { return this.promise; }
};
const image = () => { const img = new Node(); img.parentElement = new Node(); return img; };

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
  body.children.at(-1).animations[0].finish(); await tick();
  assert.equal(body.children.filter(n => n.isConnected).length, 0);
});

test("entrance animation returns to the existing layout transform", () => {
  const n = new Node(); n.baseTransform = "matrix(1, 0, 0, 1, 44.8, 0)";
  motion.arrive(n);
  assert.equal(n.animations[0].frames.at(-1).transform, n.baseTransform);
});

test("view switches are hard cuts: no cross-fade machinery exists", () => {
  // 交叉淡化两个不同版式的整页必然双影（2026-10-24 根治）。swapView/settleViewExits
  // 已随机制删除；若有人重新导出它们，此测试失败，防止整页过渡悄悄复活。
  assert.equal(motion.swapView, undefined);
  assert.equal(motion.settleViewExits, undefined);
});
