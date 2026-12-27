// 2026-12-26 验收返修回归：S218 预览空白、S195 动态壁纸黑边、罗马音副轨按钮、默认应用精简窗。
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");

test("S218 文件夹预览不再引用已删除的 MAX_FOLDER_TRACKS（否则渲染抛 ReferenceError 整块空白）", () => {
  const source = read("../app/js/views/settings.js");
  assert.doesNotMatch(source, /\bMAX_FOLDER_TRACKS\b/, "残留引用会让 renderFolderTracks 直接抛错");
  const start = source.indexOf("function renderFolderTracks(folder)");
  const end = source.indexOf("\nasync function loadFolders", start);
  assert.ok(start >= 0 && end > start);
  const body = source.slice(start, end);
  assert.match(body, /songs\.forEach\(\(track\) => list\.append\(/, "应遍历全部曲目而不是截断前 60 首");
});

test("S195 动态壁纸视频铺满窗口（cover）而不是 contain 留黑边", () => {
  const css = read("../app/features.css");
  const rule = css.match(/#wallpaper-video\.wallpaper-video\{[^}]*\}/);
  assert.ok(rule, "应保留 #wallpaper-video.wallpaper-video 规则");
  assert.match(rule[0], /object-fit:cover/);
  assert.doesNotMatch(rule[0], /object-fit:contain/);
});

test("罗马音副轨：缺轨时不禁用，点击给出原因；按钮有时间标签不遮挡的间距", () => {
  const player = read("../app/js/player.js");
  assert.match(player, /romajiButton\.disabled = false;/);
  assert.match(player, /romajiButton\.classList\.toggle\("is-unavailable", !hasRomaji\)/);
  assert.match(player, /当前歌词没有罗马音副轨/);
  assert.doesNotMatch(player, /romajiButton\.disabled = !hasRomaji/);
  const css = read("../app/styles.css");
  assert.match(css, /\.translation-toggle\.is-unavailable/);
  assert.match(css, /#npf-romaji \{ margin-left:6px; \}/);
  const listening = read("../app/listening.css");
  const left = (selector) => Number(listening.match(new RegExp(`${selector} \\{ left: (\\d+)px; \\}`))?.[1] || 0);
  // 左侧按钮组（关闭/译/音/下载）结束于 24 + 4*32 + 3*8 = 176px；时间标签必须在其右侧。
  assert.ok(left("#npf-time-current") >= 184, "宽屏时间标签应避开第 4 个按钮");
  assert.ok(left("#npf-time-total") > left("#npf-time-current") + 30);
  const narrow = listening.match(/@media\(max-width:1100px\)[^\n]*#npf-time-current \{ left: (\d+)px; \} #npf-time-total \{ left: (\d+)px; \}/);
  assert.ok(narrow, "窄屏断点也需同步时间标签位置");
  assert.ok(Number(narrow[1]) >= 170, "窄屏时间标签应避开左侧按钮组");
});

test("默认应用精简窗：托盘常驻再次打开媒体文件也走精简窗，并在启动后复核主窗隐藏", () => {
  const lib = read("../src-tauri/src/lib.rs");
  const hook = lib.slice(lib.indexOf("tauri_plugin_single_instance::init("), lib.indexOf(".register_uri_scheme_protocol("));
  assert.match(hook, /default_app_compact/, "二次实例应按当前设置判断是否走精简窗");
  assert.match(hook, /launch_window::push_pending/, "二次实例打开媒体文件应把路径交给精简窗");
  assert.match(hook, /launch_window::show\(app, kind\)/);
  const launch = read("../src-tauri/src/launch_window.rs");
  assert.match(launch, /pub fn settle_compact_launch/);
  assert.match(launch, /main\.hide\(\)/);
});
