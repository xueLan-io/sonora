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
  const playback = section("playback", "播放偏好", "只在你修改时生效，所有设置会自动保存。");
  playback.append(
    row("WASAPI 独占输出", bind("wasapi_exclusive", el("input", { id: "set-wasapi-exclusive", type: "checkbox", "aria-label": "WASAPI 独占输出" })), "独占所选设备并绕过 Windows 共享混音，按设备支持的采样率协商（48/44.1/96 kHz 等）。播放期间其他应用可能暂时无法发声；暂停后会自动让出设备，恢复播放时自动重新独占。独占失败会自动切回共享模式，并在其他应用停止、设备重连或切歌时自动切回独占，无需手动来回切换。"),
    row("播放顺序", bind("mode", selectInput("默认播放顺序", [["sequential", "顺序播放"], ["repeat-list", "列表循环"], ["repeat-one", "单曲循环"], ["shuffle", "随机播放"]]), undefined, value => api.setMode(value))),
    row("播放速度", bind("speed", selectInput("默认播放速度", [[.75, ".75×"], [1, "1× 标准"], [1.25, "1.25×"], [1.5, "1.5×"], [2, "2×"]]), Number, value => api.setSpeed(value))),
    row("无缝衔接", bind("gapless", el("input", { type: "checkbox", "aria-label": "无缝衔接" }), undefined, value => api.setGapless(value))),
    row("响度均衡（ReplayGain）", bind("replay_gain", el("input", { type: "checkbox", "aria-label": "响度均衡" })), "播放时按标签中的 ReplayGain/R128 增益拉平响度，并以曲目峰值收紧增益防止削波；无标签的曲目不受影响"),
    row("交叉淡入（毫秒）", bind("crossfade_ms", el("input", { type: "number", min: 0, max: 12000, step: 500, "aria-label": "交叉淡入毫秒" }), Number, value => { if (!Number.isFinite(value) || value < 0 || value > 12000) throw Error("请输入 0–12000 毫秒"); return api.setCrossfade(value); }), "0 为关闭；1000 毫秒等于 1 秒")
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
  $("#sound-output").closest("section").querySelector("p").textContent = "核对输出设备、系统单声道与音效增强，或导出诊断信息。";
}
