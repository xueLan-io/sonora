// 批 8 的 toast 队列策略：可见上限、同类合并、折叠、历史保留。
import { test } from "node:test";
import assert from "node:assert/strict";
import { ToastQueue, toastGroupKey, toastPrefix } from "../app/js/toast-model.js";

test("eight different toasts keep three visible and fold the rest into one entry point", () => {
  const queue = new ToastQueue();
  for (let i = 1; i <= 8; i++) queue.push({ text: `提示 ${i}`, kind: "info", at: i });
  const snap = queue.snapshot();
  assert.equal(snap.visible.length, 3);
  assert.deepEqual(snap.visible.map(entry => entry.text), ["提示 6", "提示 7", "提示 8"]);
  assert.equal(snap.foldedCount, 5);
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
  assert.equal(snap.visible.length, 3);
  assert.equal(snap.visible.at(-1).text, "提示 5");
  assert.equal(snap.foldedCount, 2);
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

test("remove drops a record from active or archive, and clear empties both", () => {
  const queue = new ToastQueue();
  const a = queue.push({ text: "提示 A", kind: "info", at: 1 });
  const b = queue.push({ text: "提示 B", kind: "info", at: 2 });
  queue.expire(a.seq);
  assert.ok(queue.remove(a.seq), "历史条目可移除");
  assert.ok(queue.remove(b.seq), "活动条目可移除");
  assert.equal(queue.snapshot().backlog.length, 0);
  assert.equal(queue.remove(b.seq), null);
  queue.push({ text: "提示 C", kind: "info", at: 3 });
  queue.clear();
  assert.equal(queue.snapshot().backlog.length, 0);
});

// ---- DOM 层：屏幕上最多 3 条，同错只堆一条，每条带 × 手动关闭 ----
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
  set onclick(fn) { this.listeners.click = fn ? [fn] : []; }
  get onclick() { return this.listeners.click?.[0] ?? null; }
  querySelector(selector) {
    const match = node => selector === "button"
      ? node.tagName === "button"
      : selector.startsWith(".") && node.className.includes(selector.slice(1));
    const walk = node => {
      for (const child of node.children) {
        if (match(child)) return child;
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

test("the screen shows at most three toasts plus one folded entry point", async () => {
  for (let i = 1; i <= 8; i++) toast(`不同提示 ${i}`, "info", 20);
  assert.equal(toastRoot.children.length, 3);
  const entry = toastBacklog.querySelector("button");
  assert.ok(entry, "折叠入口必须出现");
  assert.match(entry.textContent, /还有 5 条，点开查看/u);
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

// 手动关闭与历史清空（补上 mock 的 createElementNS 以覆盖历史面板的关闭图标）
document.createElementNS = tag => new FakeNode(tag);
const buttonsOf = node => node.children.flatMap(child =>
  child.tagName === "button" ? [child] : buttonsOf(child));
const click = node => (node.listeners.click ?? []).forEach(fn => fn({ stopPropagation() {} }));

test("manual close expires an active toast into history, and history supports copy / remove / clear", async () => {
  const row = toast("手动关闭：这条可以提前关掉", "info", 60000);
  const close = buttonsOf(row).find(button => button.textContent === "×");
  assert.ok(close, "活动条必须带 × 按钮");
  click(close);
  await sleep(360);
  assert.equal(toastRoot.children.length, 0);
  const backlog = toastBacklog.querySelector("button");
  assert.ok(backlog, "手动关闭后仍可在折叠入口查看历史");
  click(backlog);
  const panel = document.body.children.find(node => node.attributes?.id === "toast-panel");
  assert.ok(panel, "历史面板应出现");
  const head = panel.children.find(node => node.className.includes("toast-panel-head"));
  const clear = buttonsOf(head).find(button => button.textContent === "清空");
  assert.ok(clear, "历史面板头部应有清空按钮");
  const list = panel.children.find(node => node.className.includes("toast-panel-list"));
  assert.ok(buttonsOf(list).some(button => button.textContent === "×"), "历史行应带 ×");
  assert.ok(buttonsOf(list).some(button => button.textContent === "复制"), "历史行应可复制完整内容");
  click(clear);
  assert.equal(toastBacklog.hidden, true);
  await sleep(360);
  assert.equal(toastRoot.children.length, 0);
});
