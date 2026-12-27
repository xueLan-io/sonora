// 2026-12-27 第三轮返修回归：精简窗全屏后闲置隐藏导致鼠标唤不回。
// 第八轮定稿：放弃一切系统/HTML 全屏路径，改为 Rust 把普通窗口铺满显示器并临时置顶。
// 排障结束后已拆除诊断埋点（diag 命令/心跳/看门狗/现场快照/落盘日志），只保留全屏功能。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");

test("精简窗全屏改为 Rust 铺满普通窗口，不再使用系统或 HTML 全屏 API", () => {
  const js = read("../app/js/launch-window.js");
  assert.match(js, /async function toggleFullscreen\(\)/);
  assert.match(js, /const on = await invoke\("launch_window_set_fullscreen", \{ on: !fullscreen \}\);/);
  assert.match(js, /applyFullscreen\(Boolean\(on\)\)/);
  assert.doesNotMatch(js, /requestFullscreen|exitFullscreen|fullscreenchange|fullscreenElement/, "系统/HTML 全屏会让 WebView2 丢焦点与指针事件");
  assert.doesNotMatch(js, /\.setFullscreen\(|\.isFullscreen\(/, "不再走原生窗口全屏");
  assert.match(js, /event\.key === "Escape" && fullscreen/);
  assert.match(js, /else if \(event\.key === "Escape" && fullscreen\) \{[\s\S]{0,80}toggleFullscreen\(\);/);

  const cap = JSON.parse(read("../src-tauri/capabilities/launch-window.json"));
  const perms = cap.permissions;
  assert.ok(!perms.includes("core:window:allow-set-fullscreen"));
  assert.ok(!perms.includes("core:window:allow-is-fullscreen"));
  assert.ok(!perms.includes("core:window:allow-cursor-position"), "不再依赖系统光标巡检");

  const rust = read("../src-tauri/src/launch_window.rs");
  assert.match(rust, /pub fn launch_window_set_fullscreen\(/);
  assert.match(rust, /let _ = window\.set_always_on_top\(true\);/);
  assert.match(rust, /let _ = window\.set_resizable\(false\);/);
  assert.match(rust, /window\.set_position\(PhysicalPosition::new\(position\.x, position\.y\)\)/);
  assert.match(rust, /window\.set_size\(PhysicalSize::new\(size\.width, size\.height\)\)/);
  assert.match(rust, /let _ = window\.set_always_on_top\(false\);/);
  assert.match(rust, /let _ = window\.set_resizable\(true\);/);
  assert.doesNotMatch(rust, /set_fullscreen\(Some\(Fullscreen/, "Rust 不再调用原生全屏");
});

test("闲置隐藏只收起周边，唤醒靠指针/滚轮/键盘活动，不再轮询系统光标", () => {
  const js = read("../app/js/launch-window.js");
  assert.match(js, /function enterChromeIdle\(\)/);
  assert.match(js, /win\.classList\.add\("chrome-idle"\)/);
  assert.match(js, /function wakeChrome\(\)/);
  assert.doesNotMatch(js, /cursorPosition|cursorWatch|cursorBaseline|stopCursorWatch/, "不再依赖系统光标位置巡检");

  const listeners = js.slice(js.indexOf("for (const type of ["));
  for (const type of ["pointermove", "pointerrawupdate", "mousemove", "pointerdown", "mousedown", "wheel", "touchstart"]) {
    assert.ok(listeners.includes(`"${type}"`), `缺少唤醒监听 ${type}`);
  }
  assert.match(js, /function notePointer\(\) \{\s*wakeChrome\(\);\s*\}/);
  assert.match(js, /document\.addEventListener\(type, notePointer, \{ capture: true, passive: true \}\)/);
  assert.match(js, /for \(const type of \["keydown", "focus"\]\)/);
  assert.match(js, /window\.addEventListener\(type, wakeChrome, \{ passive: true \}\)/);
});

test("精简窗闲置不隐藏系统光标，暂停/拖动进度时不收起周边", () => {
  const css = read("../app/launch-window.css");
  assert.doesNotMatch(css, /cursor:\s*none/, "精简窗不隐藏光标，避开 WebView2 光标隐藏卡死");
  assert.match(css, /\.launch-window\.chrome-idle \.lw-titlebar \{ opacity: 0; pointer-events: none; transform: translateY\(-100%\); \}/);
  assert.match(css, /\.launch-window\.chrome-idle \.lw-bar \{ opacity: 0; pointer-events: none; transform: translateY\(100%\); \}/);

  const js = read("../app/js/launch-window.js");
  assert.match(js, /if \(shown && mode === "video" && transport && !transport\.paused && !seeking\) enterChromeIdle\(\);/);
});

test("全屏态不覆盖窗口化几何，退出全屏后能恢复原尺寸", () => {
  const launch = read("../src-tauri/src/launch_window.rs");
  assert.match(launch, /pub fn remember\(window: &tauri::WebviewWindow\) \{[\s\S]{0,220}is_fullscreen_flagged\(\) \|\| window\.is_fullscreen\(\)\.unwrap_or\(false\)[\s\S]{0,80}return;/);
  assert.match(launch, /if is_fullscreen_flagged\(\) \{[\s\S]{0,160}set_fullscreen\(&window, false\);/);
});

test("精简窗窗口事件回调只用事件负载，不再同步调窗口 getter", () => {
  const lib = read("../src-tauri/src/lib.rs");
  const branch = lib.slice(lib.indexOf("if window.label() == launch_window::LABEL"), lib.indexOf('if window.label() == "desktop-lyrics"'));
  assert.match(branch, /WindowEvent::Moved\(position\) => \{\s*launch_window::note_moved\(\*position\)/);
  assert.match(branch, /WindowEvent::Resized\(size\) => \{\s*launch_window::note_resized\(\*size\)/);
  assert.doesNotMatch(branch, /get_webview_window/, "事件回调里不能重入窗口表/窗口 getter（全屏卡鼠根因候选）");
  assert.doesNotMatch(branch, /launch_window::remember/, "remember 只允许在非事件回调路径调用");

  const launch = read("../src-tauri/src/launch_window.rs");
  for (const name of ["note_moved", "note_resized"]) {
    const start = launch.indexOf(`pub fn ${name}(`);
    assert.ok(start > 0, `缺少 ${name}`);
    const body = launch.slice(start, launch.indexOf("\n}\n", start));
    assert.doesNotMatch(body, /\.is_fullscreen\(|\.outer_position\(|\.inner_size\(|\.scale_factor\(|get_webview_window/);
  }
});

test("排障诊断埋点已拆除，只保留全屏功能", () => {
  const js = read("../app/js/launch-window.js");
  assert.doesNotMatch(js, /launch_window_diag/, "不再调用诊断命令");
  assert.doesNotMatch(js, /pointerSeq/, "不再维护诊断用指针计数");
  assert.doesNotMatch(js, /hb w=\$\{window\.innerWidth\}/, "不再有全屏诊断心跳");
  assert.doesNotMatch(js, /lastResizeLog/, "不再有缩放诊断日志");
  assert.doesNotMatch(js, /addEventListener\("blur", \(\) => diag/, "不再挂诊断焦点日志");

  const lib = read("../src-tauri/src/lib.rs");
  assert.ok(!lib.includes("launch_window_diag"), "命令注册表不再暴露诊断命令");
  assert.ok(lib.includes("launch_window::launch_window_set_fullscreen"), "全屏命令保留");

  const rust = read("../src-tauri/src/launch_window.rs");
  assert.doesNotMatch(rust, /fn diag\(|launch_window_diag|launch-window-diag\.log/, "不再写诊断日志");
  assert.doesNotMatch(rust, /fn spawn_watchdog|fn system_diag|fn hwnd_info/, "不再有看门狗/系统现场快照");
  assert.doesNotMatch(rust, /fullscreen_hwnd|GetForegroundWindow|GetCursorInfo|GetGUIThreadInfo/, "不再采集窗口/光标现场");
  assert.doesNotMatch(rust, /SystemTime|UNIX_EPOCH|OpenOptions/, "不再为诊断做时间戳/文件追加写入");

  const cap = read("../src-tauri/capabilities/launch-window.json");
  assert.ok(!cap.includes("launch_window_diag"), "能力文件不残留诊断命令");

  // 全屏功能力身仍在：铺满当前显示器、退出还原冻结几何。
  assert.match(rust, /pub fn launch_window_set_fullscreen\(/);
  assert.match(rust, /pub fn note_moved\(position: PhysicalPosition<i32>\)/);
  assert.match(rust, /pub fn note_resized\(size: PhysicalSize<u32>\)/);
  assert.match(js, /async function toggleFullscreen\(\)[\s\S]{0,220}invoke\("launch_window_set_fullscreen", \{ on: !fullscreen \}\)/);
});
