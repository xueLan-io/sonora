// 生成「版本更新页」的四张实机截图（曲库 / 听歌页 / 均衡器 / 托盘面板）。
// 依赖：先启动 `node scripts/preview-server.mjs`（端口 47831），本机装有 Edge。
// 用法：node scripts/capture-release-notes.mjs [输出目录] [背景模式=halo] [none=不用真实封面]
// 通过 CDP 驱动无头 Edge 精确切换视图，截图写入 app/release-notes/。
import { spawn } from "node:child_process";
import { writeFileSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const EDGE = "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe";
const PORT = 9333;
const BASE = "http://127.0.0.1:47831/";
const OUT = resolve(process.argv[2] || fileURLToPath(new URL("../app/release-notes/", import.meta.url)));
const SCENE = process.argv[3] || "halo";
const REFERENCE = process.argv[4] !== "none";

const profile = mkdtempSync(join(tmpdir(), "sonora-cap-"));
const edge = spawn(EDGE, [
  "--headless", "--disable-gpu", "--no-sandbox", "--no-first-run",
  "--no-default-browser-check", `--user-data-dir=${profile}`,
  `--remote-debugging-port=${PORT}`, "--window-size=1600,1000",
  "--hide-scrollbars", "about:blank",
], { stdio: "ignore", windowsHide: true });

const sleep = ms => new Promise(r => setTimeout(r, ms));
async function until(fn, label, ms = 15000) {
  const t0 = Date.now();
  while (Date.now() - t0 < ms) {
    try { if (await fn()) return; } catch { /* not ready */ }
    await sleep(200);
  }
  throw new Error("timeout: " + label);
}

let ws, nextId = 0;
const pending = new Map();
function send(method, params = {}) {
  return new Promise((resolveSend, reject) => {
    const id = ++nextId;
    const timer = setTimeout(() => { pending.delete(id); reject(new Error("CDP timeout: " + method)); }, 20000);
    pending.set(id, m => { clearTimeout(timer); resolveSend(m); });
    ws.send(JSON.stringify({ id, method, params }));
  });
}
async function evaluate(expression) {
  const m = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (m.result?.exceptionDetails) throw new Error(m.result.exceptionDetails.text);
  return m.result?.result?.value;
}
async function screenshot(file, clip) {
  const params = { format: "png", captureBeyondViewport: false };
  if (clip) params.clip = clip;
  const m = await send("Page.captureScreenshot", params);
  if (!m.result?.data) throw new Error("no screenshot data for " + file);
  const bytes = Buffer.from(m.result.data, "base64");
  writeFileSync(join(OUT, file), bytes);
  console.log(`  saved ${file} (${bytes.length} bytes)`);
}
async function load(query) {
  await send("Page.navigate", { url: BASE + query });
  await until(() => evaluate(`document.readyState === "complete" && !!document.querySelector("#library-play-all")`), "page ready " + query);
  await sleep(900);
}

try {
  await until(async () => {
    const r = await fetch(`http://127.0.0.1:${PORT}/json/version`).catch(() => null);
    return !!r && r.ok;
  }, "edge devtools");

  const list = await (await fetch(`http://127.0.0.1:${PORT}/json/list`)).json();
  const target = list.find(t => t.type === "page");
  if (!target) throw new Error("no page target");
  ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  ws.onmessage = event => {
    const msg = JSON.parse(event.data);
    if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
  };
  await send("Page.enable");
  await send("Runtime.enable");
  await send("Emulation.setDeviceMetricsOverride", { width: 1600, height: 1000, deviceScaleFactor: 1, mobile: false });

  console.log("1/4 曲库页（专辑卡片）");
  await load("?visual");
  await evaluate(`document.querySelector('[data-tab="albums"]').click()`);
  await sleep(900);
  console.log("  active view:", await evaluate(`document.querySelector(".view.active")?.id`), "| tab:", await evaluate(`document.querySelector(".library-tabs .tab.active")?.dataset.tab`));
  await screenshot("library.png");

  console.log(`2/4 全屏听歌页（${SCENE}${REFERENCE ? " · 带真实封面" : ""}）`);
  await load(`?visual&scene=${SCENE}${REFERENCE ? "&reference" : ""}&start=120000`);
  await evaluate(`document.querySelector("#library-play-all").click()`);
  await sleep(700);
  await evaluate(`document.querySelector("#np-open").click()`);
  await sleep(1300);
  console.log("  np-full hidden:", await evaluate(`document.querySelector("#np-full").hidden`));
  await screenshot("now-playing.png");

  console.log("3/4 均衡器页");
  await load("?visual");
  await evaluate(`document.querySelector('[data-settings-view="equalizer"]').click()`);
  await sleep(1000);
  console.log("  active view:", await evaluate(`document.querySelector(".view.active")?.id`));
  await screenshot("equalizer.png");

  console.log("4/4 托盘快捷面板（竖版轻面板，含省略号截断）");
  // 托盘面板是独立页面，硬依赖 window.__TAURI__；preview-server 会注入 fixture shim
  // 覆盖同名属性，这里用不可写属性先占住（内联脚本的非严格赋值会静默失败）。
  await send("Page.addScriptToEvaluateOnNewDocument", { source: `
    const stub = { core: { invoke: (cmd) => {
      if (cmd === "get_player_state") return Promise.resolve({
        track: { title: "ひらひら", artist: "七音阿卡莉 (NANAOAKARI)" },
        playing: true, queue: [1, 2, 3],
      });
      return Promise.resolve();
    } }, event: { listen: () => Promise.resolve(() => {}) } };
    Object.defineProperty(window, "__TAURI__", { configurable: false, writable: false, value: stub });
  ` });
  await send("Emulation.setDeviceMetricsOverride", { width: 168, height: 264, deviceScaleFactor: 2, mobile: false });
  await send("Page.navigate", { url: BASE + "tray-panel.html" });
  await until(() => evaluate(`document.readyState === "complete" && !!document.querySelector("#tp-title")`), "tray panel ready");
  await sleep(900);
  await screenshot("tray-panel.png", { x: 0, y: 0, width: 168, height: 264, scale: 2 });
  await send("Emulation.setDeviceMetricsOverride", { width: 1600, height: 1000, deviceScaleFactor: 1, mobile: false });
  console.log("DONE ->", OUT);
} catch (err) {
  console.error("FAILED:", err.message);
  process.exitCode = 1;
} finally {
  try { ws?.close(); } catch { /* ignore */ }
  edge.kill();
  try { rmSync(profile, { recursive: true, force: true, maxRetries: 3 }); } catch { /* ignore */ }
}
