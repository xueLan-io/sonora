// 批 8 的 toast 队列策略：可见上限、同类合并、折叠、历史保留。
import { test } from "node:test";
import assert from "node:assert/strict";
import { ToastQueue, toastGroupKey, toastPrefix } from "../app/js/toast-model.js";

test("eight different toasts keep four visible and fold the rest into one entry point", () => {
  const queue = new ToastQueue();
  for (let i = 1; i <= 8; i++) queue.push({ text: `提示 ${i}`, kind: "info", at: i });
  const snap = queue.snapshot();
  assert.equal(snap.visible.length, 4);
  assert.deepEqual(snap.visible.map(entry => entry.text), ["提示 5", "提示 6", "提示 7", "提示 8"]);
  assert.equal(snap.foldedCount, 4);
  // 展开列表要能看到全部 8 条
  assert.equal(snap.backlog.length, 8);
  assert.equal(snap.backlog[0].text, "提示 8");
});

test("the same error five times becomes one row counted five times", () => {
  const queue = new ToastQueue();
  for (let i = 0; i < 5; i++) queue.push({ text: "扫描失败：目录不可读", kind: "error", at: i });
  const snap = queue.snapshot();
  assert.equal(snap.active.length, 1);
  assert.equal(snap.visible.length, 1);
  assert.equal(snap.visible[0].count, 5);
  assert.equal(snap.visible[0].text, "扫描失败：目录不可读");
});

test("errors sharing a prefix merge across different details but never across kinds", () => {
  const queue = new ToastQueue();
  queue.push({ text: "扫描失败：找不到 project.json", kind: "error", at: 1 });
  queue.push({ text: "扫描失败：预览图缺失", kind: "error", at: 2 });
  queue.push({ text: "扫描失败：预览图缺失", kind: "info", at: 3 });
  queue.push({ text: "导入完成", kind: "info", at: 4 });
  const snap = queue.snapshot();
  assert.equal(snap.active.length, 3);
  assert.equal(snap.active[0].count, 2);
  assert.equal(snap.active[0].kind, "error");
  assert.equal(snap.active[1].kind, "info");
  assert.equal(toastPrefix("扫描失败：预览图缺失"), "扫描失败");
  assert.notEqual(toastGroupKey("error", "扫描失败：x"), toastGroupKey("info", "扫描失败：x"));
});

test("actionable toasts never merge, because each button belongs to its own message", () => {
  const queue = new ToastQueue();
  const actions = [{ label: "重试", onclick: () => {} }];
  queue.push({ text: "输出设备已切换", kind: "info", actions, at: 1 });
  queue.push({ text: "输出设备已切换", kind: "info", actions, at: 2 });
  assert.equal(queue.snapshot().active.length, 2);
});

test("memory keeps at most twenty records across active and expired toasts", () => {
  const queue = new ToastQueue();
  for (let i = 0; i < 25; i++) {
    queue.push({ text: `提示 ${i}`, kind: "info", at: i });
    if (i % 3 === 0) queue.expire(queue.snapshot().active.at(-1).seq);
  }
  const snap = queue.snapshot();
  assert.ok(snap.active.length + snap.archiveCount <= 20, `kept ${snap.active.length + snap.archiveCount}`);
  assert.equal(snap.backlog.length, snap.active.length + snap.archiveCount);
});

test("expiring one toast promotes the next folded toast instead of leaving a gap", () => {
  const queue = new ToastQueue();
  for (let i = 1; i <= 6; i++) queue.push({ text: `提示 ${i}`, kind: "info", at: i });
  const newest = queue.snapshot().visible.at(-1);
  queue.expire(newest.seq);
  const snap = queue.snapshot();
  assert.equal(snap.visible.length, 4);
  assert.equal(snap.visible.at(-1).text, "提示 5");
  assert.equal(snap.foldedCount, 1);
  assert.equal(snap.archiveCount, 1);
  assert.equal(snap.backlog[0].text, "提示 6");
});

test("expiry is idempotent and never archives the same record twice", () => {
  const queue = new ToastQueue();
  const entry = queue.push({ text: "导入完成", kind: "info", at: 1 });
  assert.ok(queue.expire(entry.seq));
  assert.equal(queue.expire(entry.seq), null);
  assert.equal(queue.snapshot().archiveCount, 1);
});

// ---- DOM 层：屏幕上最多 4 条，同错只堆一条 ----
class FakeNode {
  constructor(tag) {
    this.tagName = tag;
    this.children = [];
    this.dataset = {};
    this.style = {};
    this.hidden = false;
    this.parentNode = null;
    this._text = "";
    this._classes = new Set();
    this.attributes = {};
    this.listeners = {};
  }
  set className(value) { this._classes = new Set(String(value).split(/\s+/).filter(Boolean)); }
  get className() { return [...this._classes].join(" "); }
  get classList() {
    const set = this._classes;
    return {
      add: (...names) => names.forEach(name => set.add(name)),
      remove: (...names) => names.forEach(name => set.delete(name)),
      contains: name => set.has(name),
      toggle(name, force) {
        if (force === undefined) { set.has(name) ? set.delete(name) : set.add(name); }
        else if (force) set.add(name);
        else set.delete(name);
      },
    };
  }
  setAttribute(name, value) { this.attributes[name] = String(value); if (name === "hidden") this.hidden = true; }
  getAttribute(name) { return this.attributes[name] ?? null; }
  append(...nodes) {
    for (const node of nodes) {
      if (node === null || node === undefined) continue;
      node.remove?.();
      this.children.push(node);
      node.parentNode = this;
    }
  }
  replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
  remove() {
    if (!this.parentNode) return;
    const index = this.parentNode.children.indexOf(this);
    if (index >= 0) this.parentNode.children.splice(index, 1);
    this.parentNode = null;
  }
  get textContent() { return this.tagName === "#text" ? this._text : this.children.map(child => child.textContent).join(""); }
  set textContent(value) {
    if (this.tagName === "#text") { this._text = String(value); return; }
    this.children = [];
    this.append(Object.assign(new FakeNode("#text"), { _text: String(value) }));
  }
  addEventListener(name, fn) { (this.listeners[name] ??= []).push(fn); }
  querySelector(selector) {
    const walk = node => {
      for (const child of node.children) {
        if (selector === "button" && child.tagName === "button") return child;
        const found = walk(child);
        if (found) return found;
      }
      return null;
    };
    return walk(this);
  }
  get isConnected() { return true; }
  focus() {}
}

globalThis.Node = FakeNode;
const toastRoot = new FakeNode("div");
const toastBacklog = new FakeNode("div");
globalThis.document = {
  querySelector: selector => ({ "#toast-root": toastRoot, "#toast-backlog": toastBacklog })[selector] ?? null,
  createElement: tag => new FakeNode(tag),
  createTextNode: text => Object.assign(new FakeNode("#text"), { _text: String(text) }),
  body: new FakeNode("body"),
  addEventListener() {},
  dispatchEvent() {},
};
const { toast } = await import("../app/js/ui.js");
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

test("the screen shows at most four toasts plus one folded entry point", async () => {
  for (let i = 1; i <= 8; i++) toast(`不同提示 ${i}`, "info", 20);
  assert.equal(toastRoot.children.length, 4);
  const entry = toastBacklog.querySelector("button");
  assert.ok(entry, "折叠入口必须出现");
  assert.match(entry.textContent, /还有 4 条，点开查看/u);
  assert.equal(toastBacklog.hidden, false);
  await sleep(420);
  assert.equal(toastRoot.children.length, 0);
  assert.equal(toastBacklog.hidden, true);
});

test("five identical errors stack as one row with a counter and the copy button", async () => {
  for (let i = 0; i < 5; i++) toast("扫描失败：目录不可读", "error", 20);
  assert.equal(toastRoot.children.length, 1);
  const row = toastRoot.children[0];
  assert.match(row.textContent, /×5/u);
  assert.equal(row.className.includes("error"), true);
  const copy = row.querySelector("button");
  assert.equal(copy.textContent, "复制");
  await sleep(420);
  assert.equal(toastRoot.children.length, 0);
});
