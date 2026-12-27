// 2026-12-27 第四轮返修回归：
// 1) 精简窗/独立视频小窗禁用浏览器默认右键菜单（保存图像等），视频详情菜单以后再做；
// 2) 控件显示侧不做过渡（避免合成节流时停在 opacity:0），全屏禁用标题栏原生拖拽；
//    第八轮起全屏改为 Rust 把普通窗口铺满显示器并临时置顶，不隐藏系统光标。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");

test("精简窗与独立视频小窗都拦截浏览器默认右键菜单", () => {
  for (const file of ["../app/js/launch-window.js", "../app/js/video-window.js"]) {
    const js = read(file);
    assert.match(
      js,
      /document\.addEventListener\("contextmenu", \(event\) => \{\s*event\.preventDefault\(\);\s*event\.stopPropagation\(\);\s*\}, true\);/,
      `${file} 需要捕获阶段拦截 contextmenu`,
    );
  }
});

test("全屏铺满样式跟随 is-fullscreen 类，显示侧不做过渡，系统光标保持可见", () => {
  const css = read("../app/launch-window.css");
  assert.doesNotMatch(css, /cursor:\s*none/, "精简窗任何状态都不隐藏系统光标");
  assert.match(css, /\.launch-window\.is-fullscreen \{ width: 100vw; height: 100vh; background: #000; \}/);
  assert.doesNotMatch(css, /:fullscreen\b/, "不再依赖系统/HTML 全屏伪类");
  assert.match(css, /\.launch-window:not\(\.chrome-idle\) \.lw-titlebar,/);
  assert.match(css, /\.launch-window\.is-video:not\(\.chrome-idle\) \.lw-stage-play \{ transition: none; \}/);
  assert.match(css, /\.launch-window\.is-fullscreen \.lw-drag \{ cursor: default; \}/);
});

test("全屏切换同步摘掉标题栏原生拖拽属性，避免全屏拖拽循环", () => {
  const js = read("../app/js/launch-window.js");
  assert.match(js, /const drag = \$\("\.lw-drag"\);/);
  assert.match(js, /if \(fullscreen\) drag\.removeAttribute\("data-tauri-drag-region"\);/);
  assert.match(js, /else drag\.setAttribute\("data-tauri-drag-region", ""\);/);
});

test("共享浏览器参数关闭 WebView2 HideCursorWhileTyping，且与主窗配置一致", () => {
  const rust = read("../src-tauri/src/commands/desktop_lyrics.rs");
  const constMatch = rust.match(/pub\(crate\) const BROWSER_ARGS: &str =\s*"([^"]+)";/);
  assert.ok(constMatch, "需要 BROWSER_ARGS 常量");
  assert.ok(
    constMatch[1].includes("--disable-features=HideCursorWhileTyping"),
    "WebView2 Runtime 152+ 光标隐藏状态卡死，需关闭 HideCursorWhileTyping",
  );
  const conf = JSON.parse(read("../src-tauri/tauri.conf.json"));
  const main = conf.app.windows.find((w) => w.label === "main");
  assert.equal(
    main.additionalBrowserArgs,
    constMatch[1],
    "主窗与动态窗浏览器参数必须完全一致（否则 0x8007139F）",
  );
});
