import { $, el, toast } from "./ui.js";
import { icon } from "./icons.js";
import { api, call } from "./api.js";
import { store } from "./store.js";
import { updateSettings } from "./settings-state.js";
import { openBackground } from "./playback-experience.js";
import { applyFullscreenMode } from "./player-extras.js";
import { configureDesktop } from "./desktop-controls.js";
import { navigate, returnFromSettings } from "./main.js";
import { listeningModes } from "./listening-modes.js";
import { arrive } from "./motion.js";

export function initSettingsLayout() {
  const panel = $("#view-settings .settings-panel");
  panel.className = "settings-panel settings-shell";
  const categories = [
    ["appearance", "外观", "palette"], ["playback", "播放", "play"],
    ["lyrics", "歌词", "captions"], ["plugins", "插件管理", "puzzle"],
    ["library", "音乐库", "music"], ["background", "后台与快捷键", "keyboard"],
    ["integration", "更新与集成", "download"], ["help", "格式与帮助", "circle-help"],
    ["system", "系统与关于", "settings"],
  ];
  // 每个分页一句副标题，随侧栏选中态更新（常用在上、关于殿底）。
  const subtitles = {
    appearance: "主题、背景与听歌页视觉。",
    playback: "输出方式、播放顺序与响度。",
    lyrics: "歌词显示、桌面歌词与在线来源。",
    plugins: "扩展插件的加载、开关与导入。",
    library: "监控文件夹、扫描与合并策略。",
    background: "托盘行为与全局快捷键。",
    integration: "文件关联、更新与投送共享。",
    help: "格式能力、使用指南与版权说明。",
    system: "存储维护与应用信息。",
  };
  const pages = Object.fromEntries(categories.map(([key]) => [key, el("div", { class: "settings-page", id: `settings-${key}`, role: "tabpanel", "aria-labelledby": `settings-tab-${key}` })]));
  const mapping = { "外观": "appearance", "桌面歌词": "lyrics", "音频": "playback", "声音对照": "system", "视频默认应用": "system", "音乐文件夹": "library", "关于": "system" };
  let card;
  for (const node of [...panel.children]) {
    if (node.tagName === "H2") { card = el("section", { class: "settings-card" }); pages[mapping[node.textContent] || "system"].append(card); }
    card?.append(node);
  }
  const tabs = el("nav", { class: "settings-tabs", role: "tablist", "aria-label": "设置分类", "aria-orientation": "vertical" });
  const select = key => {
    for (const [name, page] of Object.entries(pages)) {
      const showing = page.hidden && name === key;
      page.hidden = name !== key;
      if (showing) arrive(page, { duration: 200, dy: 6 });
    }
    for (const tab of tabs.children) { const selected = tab.dataset.category === key; tab.setAttribute("aria-selected", String(selected)); tab.tabIndex = selected ? 0 : -1; }
    const subtitle = $("#settings-subtitle");
    if (subtitle) { subtitle.textContent = subtitles[key] || ""; subtitle.hidden = !subtitles[key]; }
  };
  for (const [key, label, glyph] of categories) tabs.append(el("button", { id: `settings-tab-${key}`, role: "tab", "aria-controls": `settings-${key}`, dataset: { category: key }, onclick: () => { navigate("settings"); select(key); $("#view-settings h1").textContent = label; } }, icon(glyph), label));
  tabs.onkeydown = event => {
    const list = [...tabs.children], index = list.indexOf(document.activeElement);
    const next = ["ArrowDown", "ArrowRight"].includes(event.key) ? (index + 1) % list.length : ["ArrowUp", "ArrowLeft"].includes(event.key) ? (index + list.length - 1) % list.length : event.key === "Home" ? 0 : event.key === "End" ? list.length - 1 : null;
    if (next !== null) { event.preventDefault(); list[next].click(); list[next].focus(); }
  };
  const navigation = $("#settings-nav");
  navigation.querySelector('[data-settings-view="settings"]').remove();
  const extra = el("div", { class: "settings-extra-nav" }, ...navigation.children);
  navigation.replaceChildren(el("button", { class: "settings-back", onclick: returnFromSettings }, icon("arrow-left"), "返回音乐"), el("h2", {}, "设置"), tabs, extra);
  $("#sidebar").append(navigation);
  panel.replaceChildren(el("div", { class: "settings-content" }, ...Object.values(pages)));
  $("#view-settings h1").textContent = "外观";
  select("appearance");
  const section = (page, title, note) => {
    const card = el("section", { class: "settings-card" }, el("h2", {}, title), note ? el("p", { class: "muted small" }, note) : null); pages[page].append(card); return card;
  };
  const row = (label, control, hint) => el("label", { class: "setting-row" }, el("span", { class: "setting-label" }, label, hint ? el("small", {}, hint) : null), control);
  const selectInput = (name, options) => el("select", { "aria-label": name }, ...options.map(([value, label]) => el("option", { value }, label)));
  const bind = (key, input, parse = value => value, apply) => {
    const sync = () => { if (document.activeElement !== input) { if (input.type === "checkbox") input.checked = !!store.settings[key]; else { const value = store.settings[key]; if (key === "speed" && ![...input.options].some(option => Number(option.value) === value)) input.append(el("option", { value }, `${value}×`)); input.value = value; } } };
    sync(); document.addEventListener("settings-restored", sync); document.addEventListener("settings-changed", sync);
    input.onchange = async () => {
      const value = parse(input.type === "checkbox" ? input.checked : input.value);
      input.disabled = true;
      if (key === "wasapi_exclusive") { input.checked = !!store.settings[key]; const status = document.querySelector("#device-status"); if (status) status.textContent = "正在切换输出模式…"; }
      try { if (apply) await apply(value); await updateSettings({ [key]: value }); if (key === "fullscreen_mode") applyFullscreenMode(); document.dispatchEvent(new CustomEvent("lyrics-display-changed")); if (key === "wasapi_exclusive") {
        // 独占在蓝牙设备上失败会自动落地共享模式，把原因即时告知用户。
        try {
          const output = await api.audioOutputStatus();
          if (output?.exclusive_fallback?.notice) toast(output.exclusive_fallback.notice, "info", 5200);
        } catch { /* 诊断读取失败不影响切换结果 */ }
      } }
      catch (error) { if (!error.reported) toast(String(error), "error"); input.blur(); sync(); }
      finally { input.disabled = false; input.blur(); sync(); if (key === "wasapi_exclusive") document.dispatchEvent(new CustomEvent("audio-output-refresh")); }
    };
    return input;
  };
  const style = selectInput("默认听歌背景", listeningModes);
  pages.appearance.firstElementChild.append(row("默认听歌背景", bind("fullscreen_mode", style), "也可在听歌页右上角随时切换"));
  // ✨ 背景模式勾选：下拉里逐项勾选，最多 6 项；听歌页只显示勾选的模式。
  const MAX_BACKGROUND = 6;
  const bgList = el("div", { class: "mode-pick-list", id: "bg-mode-picker", popover: "auto", role: "group", "aria-label": "选择背景模式" });
  const bgTrigger = el("button", { class: "btn mode-pick-trigger", type: "button", popovertarget: "bg-mode-picker" });
  // 原生 popover 默认落在顶层中央；锚到触发按钮下面，不要飞到左上角。
  const placePick = () => {
    if (!bgList.matches(":popover-open")) return;
    const anchor = bgTrigger.getBoundingClientRect();
    const width = bgList.offsetWidth, height = bgList.offsetHeight;
    bgList.style.left = `${Math.max(12, Math.min(anchor.left, innerWidth - width - 12))}px`;
    bgList.style.top = `${Math.min(anchor.bottom + 6, innerHeight - height - 12)}px`;
  };
  bgList.addEventListener("toggle", placePick);
  window.addEventListener("resize", placePick);
  const paintBackground = () => {
    const picked = Array.isArray(store.settings.background_modes) ? store.settings.background_modes : [];
    bgTrigger.textContent = `已选 ${picked.length}/${MAX_BACKGROUND} 项`;
    bgList.replaceChildren(...listeningModes.map(([key, label]) => {
      const box = el("input", { type: "checkbox", "aria-label": label });
      box.checked = picked.includes(key);
      box.disabled = !box.checked && picked.length >= MAX_BACKGROUND;
      box.onchange = async () => {
        const next = [...picked];
        if (box.checked) {
          if (next.length >= MAX_BACKGROUND) { box.checked = false; return; }
          next.push(key);
        } else {
          const index = next.indexOf(key);
          if (index >= 0) next.splice(index, 1);
        }
        if (!next.length) { box.checked = true; toast("至少保留一种背景模式", "error"); return; }
        const patch = { background_modes: next };
        if (!next.includes(store.settings.fullscreen_mode)) patch.fullscreen_mode = next[0];
        try { await updateSettings(patch); } catch { paintBackground(); }
      };
      return el("label", { class: "mode-pick-row" }, box, el("span", {}, label));
    }));
  };
  paintBackground();
  document.addEventListener("settings-changed", paintBackground);
  pages.appearance.firstElementChild.append(el("div", { class: "mode-pick" },
    el("span", { class: "setting-label" }, "启用的背景模式"),
    el("small", { class: "muted small" }, "在下拉里逐项勾选，最多 6 项；听歌页只展示勾选的模式"),
    bgTrigger, bgList));
  // ✨ 侧边栏分页自定义：开关即时生效，设置入口永远保留。
  const sidebarItems = [["library", "音乐库"], ["ranking", "收听排行"], ["mv", "MV"], ["favorites", "我喜欢"], ["recent", "最近播放"]];
  const sidebarSection = section("appearance", "侧边栏分页", "按需隐藏左侧入口；“设置”不受影响，随时可以改回来。");
  const sidebarBoxes = sidebarItems.map(([, label]) => el("input", { type: "checkbox", "aria-label": label }));
  const syncSidebar = () => {
    const enabled = store.settings.sidebar_items;
    sidebarBoxes.forEach((box, i) => {
      box.checked = !Array.isArray(enabled) || enabled.includes(sidebarItems[i][0]);
    });
  };
  syncSidebar();
  document.addEventListener("settings-changed", syncSidebar);
  const commitSidebar = async () => {
    const enabled = sidebarItems.filter((_, i) => sidebarBoxes[i].checked).map(([key]) => key);
    if (!enabled.length) { toast("至少保留一个分页", "error"); syncSidebar(); return; }
    try { await updateSettings({ sidebar_items: enabled }); } catch { syncSidebar(); }
  };
  sidebarBoxes.forEach((box, i) => {
    box.onchange = commitSidebar;
    sidebarSection.append(row(sidebarItems[i][1], box));
  });
  const playback = section("playback", "播放偏好", "改完自动存，不用点保存。");
  playback.append(
    row("独占输出", bind("wasapi_exclusive", el("input", { id: "set-wasapi-exclusive", type: "checkbox", "aria-label": "独占输出" })), el("span", {}, "独占所选设备，绕过 Windows 混音。失败会用共享模式继续放，原因显示在下方。")),
    row("播放顺序", bind("mode", selectInput("默认播放顺序", [["sequential", "顺序播放"], ["repeat-list", "列表循环"], ["repeat-one", "单曲循环"], ["shuffle", "随机播放"]]), undefined, value => api.setMode(value))),
    row("播放速度", bind("speed", selectInput("默认播放速度", [[.75, ".75×"], [1, "1× 标准"], [1.25, "1.25×"], [1.5, "1.5×"], [2, "2×"]]), Number, value => api.setSpeed(value))),
    row("无缝衔接", bind("gapless", el("input", { type: "checkbox", "aria-label": "无缝衔接" }), undefined, value => api.setGapless(value))),
    row("响度均衡（ReplayGain）", bind("replay_gain", el("input", { type: "checkbox", "aria-label": "响度均衡" })), "播放时按标签中的 ReplayGain/R128 增益拉平响度，并以曲目峰值收紧增益防止削波；无标签的曲目不受影响"),
    row("交叉淡入（毫秒）", bind("crossfade_ms", el("input", { type: "number", min: 0, max: 12000, step: 500, "aria-label": "交叉淡入毫秒" }), Number, value => { if (!Number.isFinite(value) || value < 0 || value > 12000) throw Error("请输入 0–12000 毫秒"); return api.setCrossfade(value); }), "0 为关闭；1000 毫秒等于 1 秒"),
    row("硬件加速", bind("hardware_acceleration", el("input", { type: "checkbox", "aria-label": "硬件加速" })), "用显卡渲染界面，通常更顺；花屏或透明窗异常时关掉试试。改完要从托盘彻底退出再开，收进托盘不算重启")
  );
  const lyrics = section("lyrics", "听歌页歌词");
  pages.lyrics.prepend(lyrics);
  lyrics.append(
    row("显示语言", bind("lyric_mode", selectInput("默认歌词语言", [["original", "原文"], ["bilingual", "原文 + 翻译"]]))),
    row("高亮方式", bind("word_mode", selectInput("默认歌词高亮", [["auto", "逐字优先"], ["line", "整行高亮"]])), "逐字优先使用原时间点；普通 LRC 自动模拟，无时间点时整行显示"),
    el("p", { class: "muted small" }, "单首歌词的时间校准与来源切换在听歌页右上角“歌词设置”中。")
  );
  const desktop = $("#set-desktop-toggle").closest("section");
  const font = el("input", { type: "number", min: 18, max: 48, step: 1, "aria-label": "桌面歌词字号" });
  const syncFont = () => { const s = store.settings.desktop_lyrics; font.value = s?.layout === "vertical" ? s.vertical_font_size : s?.font_size || 30; };
  syncFont(); document.addEventListener("desktop-settings-changed",syncFont);
  font.onchange = async () => { const value = Number(font.value); if (!Number.isInteger(value) || value < 18 || value > 48) { syncFont(); toast("字号范围为 18–48", "error"); return; } try { await configureDesktop({ [store.settings.desktop_lyrics?.layout === "vertical" ? "vertical_font_size" : "font_size"]: value }); } catch { syncFont(); } };
  desktop.append(row("桌面歌词字号", font, "横向与竖向分别保存"));
  // 降低刷新率 / 关闭逐字渐变：播放时减少透明歌词窗口的重绘与 IPC 压力
  const lowRefresh = el("input", { type: "checkbox", "aria-label": "降低桌面歌词刷新率" });
  const gradient = el("input", { type: "checkbox", "aria-label": "逐字渐变" });
  const syncLyricsToggles = () => { lowRefresh.checked = !!store.settings.desktop_lyrics?.low_refresh; gradient.checked = store.settings.desktop_lyrics?.word_gradient !== false; };
  syncLyricsToggles(); document.addEventListener("desktop-settings-changed", syncLyricsToggles); document.addEventListener("settings-changed", syncLyricsToggles);
  lowRefresh.onchange = async () => { try { await configureDesktop({ low_refresh: lowRefresh.checked }); } catch { syncLyricsToggles(); } };
  gradient.onchange = async () => { try { await configureDesktop({ word_gradient: gradient.checked }); } catch { syncLyricsToggles(); } };
  desktop.append(row("降低桌面歌词刷新率", lowRefresh, "极限省电：歌词约 8fps 重绘、状态推送降到 1 秒一次。游戏全屏已默认流畅自绘，一般无需开启"));
  desktop.append(row("逐字渐变", gradient, "关闭后歌词按整行高亮，不再逐字填充，降低渲染占用"));
  desktop.append(el("button", { class: "btn", onclick: () => call(api.openDesktopLyricsSettings) }, icon("sliders-horizontal"), "歌词样式与渐变配色"));
  const background = section("background", "后台控制", "关闭窗口的行为与系统快捷键集中在这里。");
  const summary = el("p", { class: "setting-summary" });
  const paint = () => { summary.textContent = `${store.settings.close_to_tray ? "关闭后保留在托盘" : "关闭窗口即退出"} · 播放快捷键${store.settings.global_shortcuts?.enabled ? "已启用" : "未启用"} · 歌词恢复键 ${store.settings.global_shortcuts?.lyrics || "Ctrl+Alt+L"}`; };
  paint(); document.addEventListener("settings-changed",paint);
  background.append(summary, el("button", { class: "btn", onclick: openBackground }, icon("keyboard"), "关闭行为与按键录入"), el("p", { class: "muted small" }, "启用收至托盘后，可从托盘菜单打开主窗或真正退出。"));
  pages.library.firstElementChild.querySelector("h2").after(
    row("启动时扫描监控文件夹", bind("auto_scan_on_start", el("input", { type: "checkbox", "aria-label": "启动时扫描监控文件夹" })), "下次启动生效，保留现有歌曲和歌单"),
    row("同曲自动按音质合并", bind("auto_quality_merge", el("input", { type: "checkbox", "aria-label": "同曲自动按音质合并" })), "扫描发现同一首歌的不同版本时，库里只保留音质最高的一条；歌单、收藏与播放统计自动并入"),
  );
  // 精确命中设备策略提示，避免误改同 section 里其他说明文字（原先按结构猜选择器会覆盖 FLAC 段）。
  const devicePolicyHint = $("#device-policy-hint");
  if (devicePolicyHint) devicePolicyHint.textContent = "核对输出设备、系统单声道与音效增强，或导出诊断信息。";
  // ✨ 系统与关于：按 GitHub README 的视觉节奏重排——图标、标题、一句话、徽章、截图，
  // 去掉重复的文字介绍；这是应用内说明，不做宣传页。
  const aboutInfo = $("#about-info");
  if (aboutInfo) {
    const card = aboutInfo.closest(".settings-card") || aboutInfo.parentElement;
    const badge = (label, value, color) => el("span", { class: "about-badge" },
      el("span", { class: "about-badge-key", style: `background:${color}` }, label),
      el("span", { class: "about-badge-value" }, value));
    const link = (label, url, glyph) => el("a", { href: url, onclick: event => {
      event.preventDefault();
      call(api.openExternalUrl, [url]).catch(error => toast(String(error), "error"));
    } }, icon(glyph), label);
    card.replaceChildren(
      el("div", { class: "about-hero" },
        el("img", { class: "about-logo", src: "./icons/sonora-app.png", alt: "声屿图标" }),
        el("h2", {}, "声屿 · SONORA"),
        el("p", { class: "about-tagline" }, "Windows 本地音乐播放器 · Tauri 2 + Rust · WebView2"),
        el("div", { class: "about-badges" },
          badge("platform", "Windows x64", "#0078d4"),
          badge("stack", "Tauri 2 + Rust", "#24b47e"),
          badge("version", "0.6.0", "#0976a6"),
          badge("license", "MIT", "#4c1"))),
      aboutInfo,
      el("div", { class: "about-links" },
        link("GitHub", "https://github.com/xueLan-io/sonora", "external-link"),
        link("MIT License", "https://github.com/xueLan-io/sonora/blob/main/LICENSE", "file-text"),
        link("插件 SDK", "https://github.com/xueLan-io/sonora/blob/main/docs/插件%20SDK%20文档.md", "puzzle")));
  }
}
