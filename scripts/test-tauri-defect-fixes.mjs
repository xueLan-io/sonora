import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/** S015：settings-changed 不得把详情页当成「被关掉的侧栏分页」而跳回音乐库。 */
function sidebarSync() {
  const source = read("../app/js/main.js");
  const start = source.indexOf("export function syncSidebarItems()");
  const end = source.indexOf("\n}", start);
  assert.ok(start >= 0 && end > start, "syncSidebarItems 应仍在 main.js");
  return new Function("$$", "store", "navigate", `${source.slice(start, end + 2).replace("export ", "")}\nreturn syncSidebarItems;`);
}

test("S015 视频/详情页收到设置变更不会被判定为离开分页", () => {
  const buttons = [
    { dataset: { view: "library" }, hidden: false },
    { dataset: { view: "ranking" }, hidden: true },
    { dataset: { view: "mv" }, hidden: false },
    { dataset: { view: "settings" }, hidden: false },
    { dataset: { collection: "favorites" }, hidden: true },
  ];
  const store = { settings: { sidebar_items: ["library", "mv"] }, activeView: "video" };
  const went = [];
  const sync = sidebarSync()(($) => $ === "#sidebar [data-view], #sidebar [data-collection]" ? buttons : [], store, (view) => went.push(view));
  // 视频页切倍速会写 video 偏好并广播 settings-changed；详情页与设置族不受侧栏开关约束。
  for (const view of ["video", "album", "artist", "playlist", "settings", "eq-devices", "repair", "library"]) {
    store.activeView = view;
    sync();
  }
  assert.deepEqual(went, [], "详情页/设置族/可见侧栏页都不该被导航走");
  store.activeView = "ranking"; // 当前页恰好是被关掉的侧栏项
  sync();
  assert.deepEqual(went, ["library"]);
});

/** S203：断开端点在下拉里置灰，偏好设备即使不在枚举里也保留为置灰项。 */
function deviceOptions(store, sel) {
  const source = read("../app/js/views/settings.js");
  const start = source.indexOf("    const deviceEntries =");
  const end = source.indexOf("    paintDeviceOptions(deviceEntries(devices));", start);
  assert.ok(start >= 0 && end > start, "设备下拉构建逻辑应仍在 settings.js");
  const el = (tag, attrs, ...children) => ({ tag, value: attrs.value ?? "", disabled: !!attrs.disabled, text: children.join("") });
  return new Function("store", "deviceSel", "el", `${source.slice(start, end)}\nreturn { deviceEntries, paintDeviceOptions };`)(store, sel, el);
}

test("S203 已断开端点置灰且保留设备偏好", () => {
  const sel = { options: [], replaceChildren(...nodes) { this.options = nodes; } };
  const store = { settings: { output_device: "WH-1000XM5" } };
  const { deviceEntries, paintDeviceOptions } = deviceOptions(store, sel);
  const detailed = [["扬声器", true], ["WH-1000XM5", false]];
  paintDeviceOptions(deviceEntries(detailed));
  assert.equal(sel.options[1].disabled, false);
  assert.equal(sel.options[2].value, "WH-1000XM5");
  assert.equal(sel.options[2].disabled, true);
  assert.match(sel.options[2].text, /未连接/);
  // 偏好设备被完全移出枚举时也不丢，补一行置灰项。
  store.settings.output_device = "USB DAC";
  paintDeviceOptions(deviceEntries(detailed));
  assert.deepEqual(sel.options.slice(1).map((o) => [o.value, o.disabled]),
    [["扬声器", false], ["WH-1000XM5", true], ["USB DAC", true]]);
});

/** S182：从挂起恢复时旧 blur 定时器不得把刚打开的托盘面板闪关。 */
function trayPanel() {
  const source = read("../app/js/tray-panel.js").replace(/^import .*;\r?\n/gm, "");
  const listeners = {};
  const calls = [];
  let focused = false;
  const node = { textContent: "", title: "", disabled: false, addEventListener() {}, setAttribute() {} };
  const document = {
    hidden: false,
    hasFocus: () => focused,
    getElementById: () => node,
    addEventListener: (type, fn) => { listeners[`document:${type}`] = fn; },
  };
  const window = {
    addEventListener: (type, fn) => { listeners[`window:${type}`] = fn; },
    __TAURI__: {
      core: { invoke: (cmd) => { calls.push(cmd); return Promise.resolve({}); } },
      event: { listen: (name, fn) => { listeners[`tauri:${name}`] = fn; return Promise.resolve(() => {}); } },
    },
  };
  new Function("window", "document", "initIcons", "setIcon", "performance", "setTimeout", "clearTimeout", source)(
    window, document, () => {}, () => {}, performance, setTimeout, clearTimeout,
  );
  return { listeners, calls, focus: (value) => { focused = value; } };
}

test("S182 恢复后的托盘面板不被残留 blur 定时器闪关", async () => {
  const { listeners, calls, focus } = trayPanel();
  // 上一轮失焦收起时挂的定时器，被 WebView2 挂起冻结；恢复后带着旧上下文醒来。
  listeners["window:blur"]();
  listeners["tauri:tray-panel-shown"](); // 唤起时撤销旧定时器并给焦点落定留窗口
  await delay(250);
  assert.ok(!calls.includes("hide_tray_panel"), "刚唤起就被旧定时器收起 = 闪关");
  // 免收起窗口过后，真正的失焦仍然收起。
  await delay(420);
  listeners["window:blur"]();
  await delay(230);
  assert.ok(calls.includes("hide_tray_panel"), "真实失焦必须仍能收起面板");
  focus(true);
  listeners["window:focus"]();
  assert.ok(listeners["document:visibilitychange"], "隐藏转可见也应有兜底");
});
