import { $, el, toast } from "./ui.js";
import { icon } from "./icons.js";
import { api, call } from "./api.js";
import { store } from "./store.js";
import { updateSettings } from "./settings-state.js";
import { createBackgroundForm } from "./playback-experience.js";
import { applyFullscreenMode } from "./player-extras.js";
import { configureDesktop } from "./desktop-controls.js";
import { navigate, returnFromSettings } from "./main.js";
import { listeningModes } from "./listening-modes.js";
import { DEFAULT_HEALTH, healthSettings } from "./listening-health.js";
import { arrive } from "./motion.js";

// 缩略图用图符化的简化画面：每种模式给一个一眼可辨的主体，避免十张都是紫底方块。
// 与听歌页共用 .mode-preview 命名，但设置页单独画缩略图（见 card-design.css .mode-choice .mode-preview）。
const MODE_THUMB = {
  cover:  { i: "", b: "歌词" },
  large:  { b: "歌词", em: "下一句" },
  vinyl:  { em: "", i: "" },
  disc:   { em: "", i: "" },
  halo:   { i: "", b: "歌词" },
  letter: { i: "", b: "歌词" },
  river:  { i: "", em: "", b: "歌词" },
  mist:   { b: "歌词" },
  star:   { em: "", i: "", b: "歌词" },
  skin:   { i: "", b: "歌词" },
};
function modeThumb(key) {
  const parts = MODE_THUMB[key] || MODE_THUMB.cover;
  return el("span", { class: `mode-preview thumb-symbol preview-${key}`, "aria-hidden": "true" },
    ...Object.entries(parts).map(([tag, text]) => el(tag, {}, text)));
}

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
      // 分页切换只是换一块面板：100ms 透明度即可，位移会显得拖沓。
      if (showing) arrive(page, { duration: 100, dy: 0 });
    }
    for (const tab of tabs.children) { const selected = tab.dataset.category === key; tab.setAttribute("aria-selected", String(selected)); tab.tabIndex = selected ? 0 : -1; }
    const subtitle = $("#settings-subtitle");
    if (subtitle) { subtitle.textContent = subtitles[key] || ""; subtitle.hidden = !subtitles[key]; }
    const wallpaperRail = $("#view-settings .settings-shell > .wallpaper-rail");
    // 外观页才显示预览；用户主动收起过则保持收起（由 wallpaper-settings 维护 dataset.collapsed）。
    if (wallpaperRail) wallpaperRail.hidden = key !== "appearance" || wallpaperRail.dataset.collapsed === "true";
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
      try { if (apply) await apply(value); await updateSettings({ [key]: value }); if (key === "fullscreen_mode") applyFullscreenMode(); document.dispatchEvent(new CustomEvent("lyrics-display-changed"));       if (key === "wasapi_exclusive") {
        // 独占失败会静默落到共享模式。只报原因不够：共享会话此时可能已经错乱，
        // 继续播就是无声/杂音，所以暂停并给一条能直接重试的通用提示。
        try {
          const output = await api.audioOutputStatus();
          const failed = output?.exclusive_fallback;
          if (failed) {
            const wasPlaying = !!store.player?.playing;
            if (wasPlaying) await api.pause().catch(() => {});
            const reason = failed.reason || failed.notice || "设备或驱动不接受独占";
            const deviceStatus = document.querySelector("#device-status");
            if (deviceStatus) deviceStatus.textContent = `独占未启用：${reason}`;
            toast(`独占模式未能启用：${reason}${wasPlaying ? "。已暂停播放。" : "。"}`, "error", 12000, [
              { label: "重试", primary: true, onclick: async () => {
                try {
                  await api.reconnectAudioOutput();
                  if (wasPlaying) await api.resume();
                  toast("正在重新连接输出…", "info", 4000);
                } catch (error) { toast(String(error?.message || error), "error"); }
              } },
              { label: "忽略", onclick: () => {} },
            ]);
          }
        } catch { /* 诊断读取失败不影响切换结果 */ }
      } }
      catch (error) { if (!error.reported) toast(String(error), "error"); input.blur(); sync(); }
      finally { input.disabled = false; input.blur(); sync(); if (key === "wasapi_exclusive") document.dispatchEvent(new CustomEvent("audio-output-refresh")); }
    };
    return input;
  };
  // 保留隐藏 select 承接 bind 的持久化与校验，界面改成就近可点的缩略图网格。
  const style = bind("fullscreen_mode", selectInput("默认听歌背景", listeningModes));
  style.hidden = true;
  pages.appearance.firstElementChild.append(style);
  const styleGrid = el("div", { class: "mode-choice-grid", role: "radiogroup", "aria-label": "默认听歌背景", tabindex: "0", title: "左右滑动查看全部模式" });
  styleGrid.onwheel = event => {
    if (Math.abs(event.deltaY) <= Math.abs(event.deltaX)) return;
    styleGrid.scrollLeft += event.deltaY;
    event.preventDefault();
  };
  styleGrid.onkeydown = event => {
    const choices = [...styleGrid.children];
    const at = choices.indexOf(document.activeElement);
    const next = ["ArrowRight", "ArrowDown"].includes(event.key) ? Math.min(choices.length - 1, at + 1)
      : ["ArrowLeft", "ArrowUp"].includes(event.key) ? Math.max(0, at - 1) : null;
    if (next !== null && next !== at) { event.preventDefault(); choices[next].focus(); choices[next].scrollIntoView({ inline: "nearest", block: "nearest" }); }
  };
  const paintStyle = () => {
    const current = store.settings.fullscreen_mode;
    styleGrid.replaceChildren(...listeningModes.map(([key, label]) => el("button", {
      class: `mode-choice ${key === current ? "is-active" : ""}`,
      type: "button", role: "radio", "aria-checked": String(key === current),
      title: label,
      onclick: () => { style.value = key; style.dispatchEvent(new Event("change")); },
    }, modeThumb(key), el("span", { class: "mode-choice-label" }, label))));
  };
  paintStyle();
  document.addEventListener("settings-changed", paintStyle);
  document.addEventListener("settings-restored", paintStyle);
  pages.appearance.firstElementChild.append(el("div", { class: "mode-choice-wrap" },
    el("span", { class: "setting-label" }, "默认听歌背景"),
    el("small", { class: "muted small" }, "也可在听歌页右上角随时切换"),
    styleGrid));
  // ✨ 背景模式勾选：改成锚在按钮下的普通浮层，页面滚动时跟着走，不再“跟随屏幕”。
  const MAX_BACKGROUND = 6;
  const bgList = el("div", { class: "mode-pick-list", id: "bg-mode-picker", role: "group", "aria-label": "选择背景模式", hidden: true });
  const bgTrigger = el("button", { class: "btn mode-pick-trigger", type: "button", "aria-expanded": "false", "aria-controls": "bg-mode-picker" });
  const placePick = () => {
    if (bgList.hidden) return;
    // 下方放不下就贴着按钮向上展开，避免浮层被播放条挡住。
    const anchor = bgTrigger.getBoundingClientRect();
    // 底部播放条占约 84px，算进安全区，浮层才不会被压在它下面。
    const below = innerHeight - anchor.bottom - 96;
    bgList.classList.toggle("is-upward", below < Math.min(bgList.offsetHeight, 420) && anchor.top > below);
  };
  const setPickOpen = open => {
    bgList.hidden = !open;
    bgTrigger.setAttribute("aria-expanded", String(open));
    if (open) {
      placePick();
      bgList.querySelector("input")?.focus({ preventScroll: true });
    }
  };
  window.addEventListener("resize", placePick);
  window.addEventListener("scroll", placePick, true);
  bgTrigger.onclick = event => { event.stopPropagation(); setPickOpen(bgList.hidden); };
  document.addEventListener("click", event => { if (!bgList.hidden && !event.target.closest(".mode-pick")) setPickOpen(false); });
  document.addEventListener("keydown", event => {
    if (event.key === "Escape" && !bgList.hidden) { setPickOpen(false); bgTrigger.focus(); }
  });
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
      return el("label", { class: "mode-pick-row" }, box, modeThumb(key), el("span", {}, label));
    }));
  };
  paintBackground();
  document.addEventListener("settings-changed", paintBackground);
  pages.appearance.firstElementChild.append(el("div", { class: "mode-pick" },
    el("span", { class: "setting-label" }, "启用的背景模式"),
    el("small", { class: "muted small" }, "在下拉里逐项勾选，最多 6 项；听歌页只展示勾选的模式"),
    el("div", { class: "mode-pick-anchor" }, bgTrigger, bgList)));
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
  // 播放页重排：原来一整张「音频」卡拆成输出链路 / 独占金属卡 / 声音对照 / 播放偏好。
  // 状态从设备下拉下方的一行小字提升为链路面板，声音对照紧随其后，基准就是这条链路。
  const audioCard = pages.playback.firstElementChild;
  const deviceRow = $("#set-device").closest(".option-row");
  const policyRow = $("#set-device-policy").closest(".option-row");
  const visibilityRow = $("#set-viz").closest(".option-row");
  // 这几个按钮本来在声音对照 details 里，会被 replaceChildren 摘掉，先把引用留住。
  const soundButtons = [$("#sound-output"), $("#sound-mono"), $("#sound-enhancements")];
  const status = $("#device-status");
  const signalStrip = el("div", { class: "signal-strip" },
    el("span", { class: "signal-dot", "aria-hidden": "true" }),
    el("div", { class: "signal-body" }, el("span", { class: "signal-caption" }, "实时输出链路"), status),
    el("span", { class: "signal-live" }, "LIVE"));
  audioCard.replaceChildren(
    el("h2", {}, "输出链路"),
    el("p", { class: "muted small" }, "设备选择、切换策略与声道映射；改动会自动重连输出。"),
    deviceRow, signalStrip, policyRow, $("#device-policy-hint"),
    $("#set-channel-mapping").closest(".option-row"), $("#channel-mapping-hint"), visibilityRow);

  const metal = section("playback", "WASAPI 独占输出", "绕过 Windows 混音器，由应用直接向设备供数。");
  metal.classList.add("metal-card");
  const exclusiveToggle = bind("wasapi_exclusive", el("input", { id: "set-wasapi-exclusive", type: "checkbox", "aria-label": "独占输出" }));
  exclusiveToggle.addEventListener("change", () => {
    metal.classList.remove("is-lit");
    void metal.offsetWidth;
    metal.classList.add("is-lit");
  });
  metal.append(
    row("独占输出", exclusiveToggle, el("span", {}, "开启后绕过 Windows 混音；设备不接受源采样率时自动回退重采样，失败则继续用共享模式。")),
    el("div", { class: "metal-actions", id: "exclusive-actions" }));

  const compare = section("playback", "声音对照", "同一首 FLAC、同一设备与音量，先关掉 EQ 与交叉淡入，再与 Foobar2000 对照。");
  compare.append(el("div", { class: "option-row compare-actions" }, ...soundButtons));

  const playback = section("playback", "播放偏好", "改完自动存，不用点保存。");
  const loudnessStatus = el("small", { id: "loudness-status" }, "正在读取响度分析状态…");
  const loudnessButton = el("button", { id: "scan-loudness", type: "button", class: "btn" }, icon("audio-lines"), "分析缺失响度");
  const loudnessRow = el("div", { class: "setting-row loudness-row" },
    el("span", { class: "setting-label" }, "曲目响度分析", el("small", {}, "为没有 ReplayGain/R128 标签的曲目实测响度（EBU R128，目标 −18 LUFS）；结果只存入资料库，不改动音乐文件")),
    el("div", { class: "loudness-action" }, loudnessButton, loudnessStatus));
  let loudnessBusy = false;
  const refreshLoudnessStatus = async () => {
    if (loudnessBusy) return;
    try {
      const s = await api.getLoudnessStatus();
      if (!s) return;
      loudnessStatus.textContent = s.missing > 0
        ? `待分析 ${s.missing} 首 · 已有标签 ${s.tagged} 首${s.measured ? ` · 已实测 ${s.measured} 首` : ""}`
        : (s.total ? `已齐全 · 标签 ${s.tagged} 首 / 实测 ${s.measured} 首` : "资料库暂无曲目");
      loudnessButton.disabled = s.missing === 0;
    } catch { loudnessStatus.textContent = "读取响度状态失败"; }
  };
  loudnessButton.addEventListener("click", async () => {
    if (loudnessBusy) return;
    loudnessBusy = true;
    loudnessButton.disabled = true;
    try {
      const r = await api.scanLoudness();
      if (r.cancelled) toast(`已取消响度分析：本次新增 ${r.measured} 首`);
      else if (r.failed) toast(`响度分析完成：新增 ${r.measured} 首，${r.failed} 首无法测量（损坏、过短或近乎静音）`, "error");
      else toast(r.measured ? `响度分析完成：新增 ${r.measured} 首` : "没有需要分析的曲目");
    } catch (error) {
      toast(String(error), "error");
    } finally {
      loudnessBusy = false;
      await refreshLoudnessStatus();
    }
  });
  void refreshLoudnessStatus();
  document.addEventListener("library-refreshed", refreshLoudnessStatus);
  playback.append(
    row("播放顺序", bind("mode", selectInput("默认播放顺序", [["sequential", "顺序播放"], ["repeat-list", "列表循环"], ["repeat-one", "单曲循环"], ["shuffle", "随机播放"]]), undefined, value => api.setMode(value))),
    row("播放速度", bind("speed", selectInput("默认播放速度", [[.75, ".75×"], [1, "1× 标准"], [1.25, "1.25×"], [1.5, "1.5×"], [2, "2×"]]), Number, value => api.setSpeed(value))),
    row("无缝衔接", bind("gapless", el("input", { type: "checkbox", "aria-label": "无缝衔接" }), undefined, value => api.setGapless(value))),
    row("响度均衡（ReplayGain）", bind("replay_gain", el("input", { type: "checkbox", "aria-label": "响度均衡" })), "播放时按标签中的 ReplayGain/R128 增益拉平响度，并以曲目峰值收紧增益防止削波；无标签的曲目会回退到下方的实测响度"),
    loudnessRow,
    row("交叉淡入（毫秒）", bind("crossfade_ms", el("input", { type: "number", min: 0, max: 12000, step: 500, "aria-label": "交叉淡入毫秒" }), Number, value => { if (!Number.isFinite(value) || value < 0 || value > 12000) throw Error("请输入 0–12000 毫秒"); return api.setCrossfade(value); }), "0 为关闭；1000 毫秒等于 1 秒"),
    row("硬件加速", bind("hardware_acceleration", el("input", { type: "checkbox", "aria-label": "硬件加速" })), "用显卡渲染界面，通常更顺；花屏或透明窗异常时关掉试试。改完要从托盘彻底退出再开，收进托盘不算重启")
  );
  const lyrics = section("lyrics", "听歌页歌词", "决定默认语言与逐字方式；单首校准在听歌页“歌词设置”里。");
  lyrics.querySelector("h2").prepend(icon("captions"));
  pages.lyrics.prepend(lyrics);
  lyrics.append(
    row("显示语言", bind("lyric_mode", selectInput("默认歌词语言", [["original", "原文"], ["bilingual", "原文 + 翻译"]]))),
    row("双语副轨", bind("lyric_secondary", selectInput("双语模式的副轨", [["translation", "译文"], ["romaji", "罗马音"]]))),
    row("高亮方式", bind("word_mode", selectInput("默认歌词高亮", [["auto", "逐字优先"], ["line", "整行高亮"]])), "逐字优先使用原时间点；普通 LRC 自动模拟，无时间点时整行显示")
  );
  const desktop = $("#set-desktop-toggle").closest("section");
  desktop.querySelector("h2").prepend(icon("captions"));
  desktop.querySelector("h2").after(el("div", { class: "card-note" }, icon("circle-help"),
    el("span", {}, "独立透明窗悬浮在桌面上播放；锁定、穿透与位置都在这里调整。")));
  // 桌面歌词的五个按钮原本裸在 option-row 里，收进一张带标题的小底板。
  const desktopTools = desktop.querySelector(".option-row");
  if (desktopTools) {
    const tools = el("div", { class: "control-cluster" },
      el("span", { class: "control-cluster-head" }, icon("sliders-horizontal"), "窗口控制"),
      ...[...desktopTools.children]);
    desktopTools.replaceWith(tools);
  }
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
  desktop.append(el("div", { class: "card-actions" },
    el("button", { class: "btn", onclick: () => call(api.openDesktopLyricsSettings) }, icon("sliders-horizontal"), "歌词样式与渐变配色")));
  // 后台与快捷键：整页平铺，不再把表单藏进下拉小窗。
  const background = section("background", "后台控制", "关闭窗口的行为与全局快捷键都摊在这一页，改完点保存即可。");
  background.querySelector("h2").prepend(icon("keyboard"));
  const form = createBackgroundForm();
  background.append(form.root);
  // 聆听健康：轻量护耳提醒，不打断播放、不擅自改音量。
  const healthCard = section("playback", "聆听健康", "不打断播放的轻量护耳提醒，设置自动保存。");
  healthCard.querySelector("h2").prepend(icon("heart"));
  const breakSelect = selectInput("连续聆听提醒", [
    [0, "关闭"], [30, "30 分钟"], [45, "45 分钟"], [60, "60 分钟"], [90, "90 分钟"],
  ]);
  const highVolume = el("input", { type: "checkbox", "aria-label": "高音量保护" });
  const volumeCap = el("input", { type: "checkbox", "aria-label": "音量上限 85%" });
  const syncHealth = () => {
    const value = { ...DEFAULT_HEALTH, ...healthSettings(store.settings) };
    breakSelect.value = String(value.break_minutes);
    highVolume.checked = value.high_volume_alert;
    volumeCap.checked = value.volume_cap_enabled;
  };
  syncHealth();
  document.addEventListener("settings-changed", syncHealth);
  document.addEventListener("settings-restored", syncHealth);
  const patchHealth = async (patch) => {
    try {
      await updateSettings({ listening_health: { ...healthSettings(store.settings), ...patch } });
      document.dispatchEvent(new CustomEvent("listening-health-changed"));
    } catch { syncHealth(); }
  };
  breakSelect.onchange = () => patchHealth({ break_minutes: Number(breakSelect.value) });
  highVolume.onchange = () => patchHealth({ high_volume_alert: highVolume.checked });
  volumeCap.onchange = () => patchHealth({ volume_cap_enabled: volumeCap.checked });
  healthCard.append(
    row("连续聆听提醒", breakSelect, "播放中累计，暂停超 2 分钟重置；到点后等当前歌播完或暂停时轻提示，不掐歌"),
    row("高音量保护", highVolume, "音量高于 80% 连续播放 3 分钟，只轻提示一次"),
    row("音量上限 85%", volumeCap, "默认关闭；开启后不擅自改当前音量，仅限制之后的调节"),
  );
  const libraryCard = pages.library.firstElementChild;
  libraryCard.querySelector("h2").prepend(icon("music"));
  libraryCard.querySelector("h2").after(el("div", { class: "card-note" }, icon("circle-help"),
    el("span", {}, "左侧每张卡就是一个监控目录：路径过长时省略显示，鼠标悬停可看完整路径。")));
  const scanPolicy = el("div", { class: "scan-policy" },
    el("span", { class: "control-cluster-head" }, icon("refresh-cw"), "扫描策略"),
    row("启动时扫描监控文件夹", bind("auto_scan_on_start", el("input", { type: "checkbox", "aria-label": "启动时扫描监控文件夹" })), "下次启动生效，保留现有歌曲和歌单"),
    row("同曲自动按音质合并", bind("auto_quality_merge", el("input", { type: "checkbox", "aria-label": "同曲自动按音质合并" })), "发现同一首歌的不同版本时，库里只保留音质最高的一条；歌单、收藏与播放统计自动并入"));
  libraryCard.querySelector(".card-note").after(scanPolicy);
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
          badge("version", "0.7.1", "#0976a6"),
          badge("license", "MIT", "#4c1"))),
      aboutInfo,
      el("div", { class: "about-links" },
        link("GitHub", "https://github.com/xueLan-io/sonora", "external-link"),
        link("MIT License", "https://github.com/xueLan-io/sonora/blob/main/LICENSE", "file-text"),
        link("插件 SDK", "https://github.com/xueLan-io/sonora/blob/main/docs/插件%20SDK%20文档.md", "puzzle")));
  }
}
