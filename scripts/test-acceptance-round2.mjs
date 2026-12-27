// 2026-12-26 第二轮返修回归：间奏适配全部背景模式、精简窗关闭退出、视频周边闲置隐藏与图标状态刷新。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");

test("间奏三点适配所有背景模式：主歌词行归第一列，信笺居中、落川竖排，列距量测不取间奏行", () => {
  const css = read("../app/styles.css");
  assert.match(css, /\.lyric-main-line\.interlude \.interlude-dots \{ grid-column: 1; \}/);
  assert.match(css, /#np-full\[data-fullscreen-mode="large"\] \.lyric-line\.interlude \.interlude-dots/);
  assert.match(css, /#np-full\[data-fullscreen-mode="mist"\] \.lyric-line\.interlude \.interlude-dots/);
  assert.doesNotMatch(css, /data-fullscreen-mode="star"\] \.lyric-line\.interlude/, "星轨歌词左对齐，不应把间奏点单独居中");
  assert.match(css, /#np-full\[data-fullscreen-mode="letter"\] \.lyric-main-line\.interlude \{ text-align: center; \}/);
  assert.match(css, /#np-full\[data-fullscreen-mode="river"\] \.lyric-main-line\.interlude \.interlude-dots \{ flex-direction: column;/);

  const player = read("../app/js/player.js");
  assert.match(player, /const rowWidth = \(row\) =>/);
  assert.match(player, /row && !row\.classList\.contains\("interlude"\) \? row\.getBoundingClientRect\(\)\.width : 0/);
  assert.match(player, /const centerWidth = rowWidth\(center\) \|\| rowWidth\(neighbor\);/);
  assert.match(player, /!isInterlude\(lyrics, active\)/, "信笺模式间奏时清掉上一句译文");
});

test("精简窗关闭即退出后台并停止视频/音频；主窗可见时才退化为隐藏", () => {
  const launch = read("../src-tauri/src/launch_window.rs");
  assert.match(launch, /pub fn request_close\(app: &tauri::AppHandle\)/);
  assert.match(launch, /let main_visible = app[\s\S]{0,180}is_visible\(\)/);
  assert.match(launch, /if !main_visible \{\s*crate::shutdown::request\(app\);/);
  assert.match(launch, /pub fn close_launch_window\(app: tauri::AppHandle\)/);
  const lib = read("../src-tauri/src/lib.rs");
  assert.match(lib, /launch_window::close_launch_window,/);
  assert.match(lib, /WindowEvent::CloseRequested \{ api, \.\. \} => \{[\s\S]{0,220}launch_window::request_close/);
  assert.match(read("../app/js/api.js"), /closeLaunchWindow: \(\) => invoke\("close_launch_window"\)/);
  const js = read("../app/js/launch-window.js");
  assert.match(js, /\$\("#lw-close"\)\.addEventListener\("click", \(\) => api\.closeLaunchWindow\(\)/);
  assert.doesNotMatch(js, /\$\("#lw-close"\)\.addEventListener\("click", \(\) => api\.hideLaunchWindow/);
});

test("精简窗视频周边用独立闲置计时器收起，播放/暂停图标只在状态确认后刷新", () => {
  const js = read("../app/js/launch-window.js");
  assert.match(js, /const CHROME_IDLE_MS = 2800;/);
  assert.match(js, /let idleTimer = 0;/);
  assert.match(js, /clearTimeout\(idleTimer\)/);
  assert.match(js, /win\.classList\.add\("chrome-idle"\)/);
  assert.match(js, /for \(const type of \[[\s\S]*?"pointermove",[\s\S]*?"pointerdown",[\s\S]*?\]\) \{\s*window\.addEventListener\(type, wakeChrome, \{ passive: true \}\);/);
  assert.match(js, /function stopChromeIdle\(\)/);
  assert.match(js, /stopChromeIdle\(\);\s*releaseVideo\(\);/, "隐藏/切走时清掉闲置计时器");
  const toggle = js.slice(js.indexOf("function togglePlay()"), js.indexOf("function stepAudio"));
  assert.ok(toggle.length > 0);
  assert.doesNotMatch(toggle, /setIcon|paintTransportIcons|classList/, "点击处理不乐观翻转图标，等内核状态确认后由绘制统一刷新");
  assert.match(js, /function paintTransportIcons\(playing,/);
  assert.match(js, /const playing = !transport\.paused;/);
  assert.match(js, /paintTransportIcons\(playing, \{\s*toggleLabel: playing \? "暂停视频" : "播放视频",/);

  const css = read("../app/launch-window.css");
  assert.doesNotMatch(css, /\.lw-video-frame:hover \.lw-stage-play/, "只在 hover 时显示会让中央图标永不隐藏");
  assert.match(css, /\.launch-window\.is-video:not\(\.chrome-idle\) \.lw-stage-play \{ opacity: 1; transform: none; pointer-events: auto; \}/);
  assert.match(css, /\.launch-window\.chrome-idle \.lw-titlebar \{ opacity: 0; pointer-events: none; transform: translateY\(-100%\); \}/);
  assert.match(css, /\.launch-window\.chrome-idle \.lw-bar \{ opacity: 0; pointer-events: none; transform: translateY\(100%\); \}/);
  assert.match(css, /\.launch-window\.chrome-idle \.lw-video-title \{ opacity: 0;/);
});
