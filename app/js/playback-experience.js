import { parsePlaybackTime } from "./playback-time.js";
import { $, el, fmtTime, openModal, closeModal, toast } from "./ui.js";
import { api, call } from "./api.js";
import { store } from "./store.js";
import { updateSettings } from "./settings-state.js";
import { navigate } from "./main.js";
import { showFloating, closeFloating } from "./floating-panel.js";
import { icon } from "./icons.js";
import { DEFAULT_SHORTCUTS, shortcutFromEvent } from "./shortcut-capture.js";

const state = () => store.audioPlayer || store.player || {};
const button = (text, task, attrs = {}) => el("button", { class: "btn", onclick: () => Promise.resolve().then(task), ...attrs }, text);
const row = (...children) => el("div", { class: "playback-tool-row" }, ...children);
const field = (label, input) => el("label", { class: "playback-field" }, el("span", {}, label), input);
const action = (name, keys = [], before = null, number = null) => call(api.playbackAction, [name, keys, before, number]);
export function initPlaybackExperience() {
  for (const id of ["btn-sound", "npf-sound"]) {
    const sound = $(`#${id}`);
    sound.addEventListener("click", openSound);
  }
  const status = el("div", { class: "playback-notice glass", role: "status", hidden: true }, el("span"),
    button("重试", () => call(api.resume)), button("下一首", () => call(api.next)), button("输出设备", openSound));
  document.body.append(status);
  const paint = () => {
    const s = state(), error = ["loading", "output-unavailable", "track-error"].includes(s.status);
    status.hidden = (!!store.videoPlayback && s.control_owner?.startsWith("MV:")) || (!error && !s.control_owner);
    status.firstChild.textContent = s.control_owner ? `正在使用 ${s.control_owner.startsWith("MV:")?"视频":s.control_owner}，系统播放控制暂不可用` : s.status === "loading" ? `正在加载 ${s.track?.title || "歌曲"}…` : s.notice || "输出不可用，已暂停并保留位置";
    status.querySelectorAll("button").forEach(node => node.hidden = s.status === "loading" || !!s.control_owner);
    for (const id of ["seek-bar", "npf-seek-bar"]) {
      const bar = $(`#${id}`), [a, b] = s.ab_loop || [];
      bar.style.setProperty("--ab-start", `${s.duration_ms ? a / s.duration_ms * 100 : 0}%`);
      bar.style.setProperty("--ab-width", `${s.duration_ms ? (b - a) / s.duration_ms * 100 : 0}%`);
      bar.classList.toggle("has-ab", !!s.ab_loop);
    }
    $("#badge-ab").hidden = s.pending_a == null && !s.ab_loop;
    $("#badge-ab").textContent = s.ab_loop ? "AB" : "已标 A";
    const stopping = s.stop_condition && s.stop_condition !== "off";
    $("#badge-sleep").hidden = !stopping;
    if (stopping) $("#badge-sleep").textContent = s.stop_condition === "countdown" ? fmtTime((s.sleep_timer || 0) * 1000) : s.stop_condition === "current" ? "本曲后暂停" : "队列后暂停";
  };
  document.addEventListener("playback-state", paint);
}
export function openTools(anchor) {
  if (store.videoPlayback || state().control_owner) { toast("请先结束 MV、投送或试听，再使用本地播放工具"); return; }
  const trackKey = state().queue_keys?.[state().queue_index], trackId = state().track?.id;
  const check = () => {
    const s = state();
    if (s.track?.id !== trackId || s.queue_keys?.[s.queue_index] !== trackKey) throw new Error("歌曲已切换，请重新打开播放工具");
  };
  const message = el("p", { class: "muted small", role: "status" });
  const run = task => async () => { try { check(); await task(); message.textContent = ""; } catch (error) { message.textContent = error.message || String(error); } };
  const a = el("input", { type: "text", value: ((state().ab_loop?.[0] ?? state().pending_a ?? 0) / 1000).toFixed(1), "aria-label": "A 点时间，秒或分秒" });
  const b = el("input", { type: "text", value: ((state().ab_loop?.[1] || state().position_ms || 0) / 1000).toFixed(1), "aria-label": "B 点时间，秒或分秒" });
  const summary = el("output", { "aria-live": "polite" });
  const markA = button("标 A", run(async () => { const value = await call(api.markAbA); a.value = (value / 1000).toFixed(1); }));
  const markB = button("标 B 并循环", run(async () => { const value = await call(api.markAbB); b.value = (value[1] / 1000).toFixed(1); }));
  const applyAB = button("应用区间", run(async () => {
    const start = parsePlaybackTime(a.value), end = parsePlaybackTime(b.value);
    if (start == null || end == null || end <= start || end > state().duration_ms) throw new Error("请输入有效的 A / B 时间，B 须晚于 A 且不超过曲长");
    await call(api.setAbLoop, [[start, end]]);
  }));
  const speed = el("input", { type: "number", min: .25, max: 4, step: .05, value: state().speed || 1, "aria-label": "播放倍率" });
  const setSpeed = run(async () => { const value = Number(speed.value); await call(api.setSpeed, [value]); await updateSettings({ speed: value }); });
  speed.addEventListener("change", setSpeed);
  const presets = [.75, 1, 1.25, 1.5, 2].map(value => button(`${value}×`, () => { speed.value = value; return setSpeed(); }));
  const stop = el("select", { "aria-label": "停止条件" }, ...[["off", "关闭"], ["countdown", "倒计时"], ["current", "播完当前条目"], ["queue", "播完待播队列"]].map(([value, text]) => el("option", { value }, text)));
  stop.value = state().stop_condition || "off";
  const minutes = el("input", { type: "number", min: 1, max: 1440, step: 1, value: 30, "aria-label": "睡眠分钟数" });
  const timer = el("output", { "aria-live": "polite" });
  const setTimer = run(async () => {
    const value = Number(minutes.value); if (!Number.isInteger(value) || value < 1 || value > 1440) throw new Error("睡眠定时请输入 1–1440 分钟");
    await call(api.setSleepTimer, [value * 60]); stop.value = "countdown";
  });
  stop.addEventListener("change", run(async () => { if (stop.value === "countdown") await setTimer(); else await action(`stop-${stop.value}`); }));
  const jump = el("input", { type: "text", value: fmtTime(state().position_ms), placeholder: "1:23.5", "aria-label": "跳转时间" });
  const jumpTo = run(async () => {
    const value = parsePlaybackTime(jump.value);
    if (value == null || value > state().duration_ms) throw new Error("请输入曲长以内的秒数或 分:秒，可含小数");
    await action("seek", [], null, value);
  });
  jump.addEventListener("keydown", event => { if (event.key === "Enter") jumpTo(); });
  const paint = () => {
    const s = state();
    summary.textContent = s.ab_loop ? `循环 ${fmtTime(s.ab_loop[0])} – ${fmtTime(s.ab_loop[1])}` : s.pending_a != null ? `已标 A：${fmtTime(s.pending_a)}，继续播放或定位后标 B` : "未设置循环";
    timer.textContent = s.sleep_timer != null ? `剩余 ${fmtTime(s.sleep_timer * 1000)}（暂停时仍计时）` : s.stop_condition === "current" ? "当前条目结束后暂停，手动换曲取消" : s.stop_condition === "queue" ? "播到可见待播末尾暂停，增删同步更新" : "没有停止任务";
    if (document.activeElement !== stop) stop.value = s.stop_condition || "off";
  }; paint();
  const root = el("div", { class: "playback-tools" },
    el("h3", {}, "AB 区间"), summary, row(markA, markB, button("清除", run(() => call(api.setAbLoop, [null])))), row(field("A", a), field("B", b), applyAB),
    el("h3", {}, "播放速度"), row(...presets, speed),
    el("h3", {}, "停止条件"), row(stop, field("分钟", minutes), button("设置倒计时", setTimer)),
    row(...[15, 30, 60, 90].map(value => button(`${value} 分钟`, () => { minutes.value = value; return setTimer(); })), button("取消停止任务", run(() => action("stop-off")))), timer,
    el("h3", {}, "跳转到"), row(jump, button("跳转", jumpTo)), el("p", { class: "muted small" }, "进度定位保持播放或暂停；点击歌词会定位并播放。"), message,
    row(button("声音与输出", openSound), button("后台控制设置", openBackground)));
  // Four short pages share the same controls and state; no all-tools form.
  const nodes = [...root.children], pages = [], labels = ["循环", "速度", "定时", "定位"];
  let page;
  for (const node of nodes) {
    if (node.tagName === "H3") { page = el("div", { class: "playback-tool-page" }); pages.push(page); }
    page.append(node);
  }
  const tabs = el("div", { class: "floating-tabs", role: "tablist", "aria-label": "播放工具分类" });
  pages.forEach((node, i) => {
    node.hidden = i !== 0; node.setAttribute("role", "tabpanel");
    const tab = button(labels[i], () => {
      pages.forEach((p, index) => { p.hidden = index !== i; });
      [...tabs.children].forEach((t, index) => t.setAttribute("aria-selected", String(index === i)));
    }, { role: "tab", "aria-selected": String(i === 0) });
    tabs.append(tab);
  });
  tabs.addEventListener("keydown", event => {
    const buttons = [...tabs.children], index = buttons.indexOf(document.activeElement);
    const next = event.key === "ArrowRight" ? (index + 1) % buttons.length : event.key === "ArrowLeft" ? (index + buttons.length - 1) % buttons.length : event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : null;
    if (next !== null) { event.preventDefault(); buttons[next].click(); buttons[next].focus(); }
  });
  root.replaceChildren(tabs, ...pages, message);
  document.addEventListener("playback-state", paint);
  showFloating("播放工具", root, { anchor, onClose: () => document.removeEventListener("playback-state", paint), back: () => document.dispatchEvent(new CustomEvent("open-player-menu")) });
}
export async function openSound(anchor) {
  const actual = el("p", { role: "status" }, `实际输出：${state().output_device || "不可用，已暂停"}`);
  const select = el("select", { "aria-label": "期望输出设备" }, el("option", { value: "" }, "跟随系统默认"));
  const status = el("p", { class: "muted small", role: "status" });
  const refresh = async () => { const devices = await call(api.listAudioDevices); select.replaceChildren(el("option", { value: "" }, "跟随系统默认"), ...devices.map(name => el("option", { value: name }, name)));
    const preferred = store.settings.output_device || ""; if (preferred && !devices.includes(preferred)) select.append(el("option", { value: preferred }, `${preferred}（未连接）`)); select.value = preferred; };
  select.addEventListener("change", async () => { status.textContent = "正在连接…"; try { await updateSettings({ output_device: select.value || null }); status.textContent = "已提交选择，以下显示实际连接结果"; } catch { status.textContent = "设备选择未保存"; } });
  const paint = () => { actual.textContent = `实际输出：${state().output_device || "不可用，已暂停"}${state().notice ? ` · ${state().notice}` : ""}`; }; paint();
  const root = el("div", { class: "playback-tools" }, actual, field("期望输出", select), status,
    el("p", { class: "muted small" }, "设备丢失后暂停，连接恢复后请手动播放。指定设备缺失时保留选择。"),
    row(button("刷新设备", refresh), button("重新连接", () => call(api.reconnectAudioOutput)), button("Windows 声音设置", () => call(api.openSoundSettings, ["output"]))),
    row(button("均衡器与无缝 / 淡入", () => { closeFloating(false); closeModal(); document.dispatchEvent(new CustomEvent("close-listening")); navigate("equalizer"); })));
  document.addEventListener("playback-state", paint);
  showFloating("声音与输出", root, { anchor, onClose: () => document.removeEventListener("playback-state", paint), back: () => document.dispatchEvent(new CustomEvent("open-player-menu")) });
  try { await refresh(); } catch (error) { status.textContent = error.message || String(error); }
}
// 后台控制表单：`compact` 供播放器小窗使用，否则整页平铺进「后台与快捷键」分页。
// 两处共用同一份录入逻辑，避免菜单里能改、分页里改不了的分裂。
export function createBackgroundForm({ compact = false } = {}) {
  const config = { ...store.settings.global_shortcuts }, enabled = el("input", { type: "checkbox", checked: config.enabled });
  const close = el("input", { type: "checkbox", checked: store.settings.close_to_tray });
  const compactLaunch = el("input", { type: "checkbox", checked: store.settings.default_app_compact !== false });
  const labels = { toggle: "播放 / 暂停", next: "下一首", previous: "上一首", show: "找回主窗", lyrics: "解除歌词穿透 / 解锁" };
  let recording = null, disposed = false, serial = Promise.resolve(), captureSession = 0;
  const status = el("p", { class: "muted small", role: "status" });
  const registration = active => { serial = serial.catch(() => {}).then(() => api.setShortcutCapture(active)); return serial; };
  const stop = async (cancelPending = true) => {
    if (cancelPending) captureSession++;
    const key = recording; recording = null;
    if (key) { inputs[key].classList.remove("is-recording"); inputs[key].textContent = config[key]; inputs[key].setAttribute("aria-pressed", "false"); }
    await registration(false);
  };
  const inputs = Object.fromEntries(Object.keys(labels).map(key => [key, button(config[key] || DEFAULT_SHORTCUTS[key], async () => {
    const session = ++captureSession;
    await stop(false); if (disposed || session !== captureSession) return;
    try {
      await registration(true);
      if (disposed || session !== captureSession) return;
      recording = key; inputs[key].classList.add("is-recording"); inputs[key].textContent = "请按下组合键…"; inputs[key].setAttribute("aria-pressed", "true"); inputs[key].focus();
      status.textContent = "按住修饰键和主键；Esc 取消，离开窗口自动结束录入。";
    } catch (error) { status.textContent = `无法开始录入：${error.message || error}`; }
  }, { class: "shortcut-recorder", "aria-label": `录入${labels[key]}快捷键`, "aria-pressed": "false" })]));
  const capture = event => {
    if (!recording) return;
    event.preventDefault(); event.stopImmediatePropagation();
    const result = shortcutFromEvent(event); if (!result) return;
    if (result.cancel) { stop().catch(error => { status.textContent = String(error); }); status.textContent = "已取消录入"; return; }
    if (result.error) { status.textContent = result.error; return; }
    if (Object.entries(config).some(([key, value]) => key !== recording && value === result.value)) { status.textContent = "这个组合键已用于其他操作，请换一组"; return; }
    config[recording] = result.value;
    stop().then(() => { status.textContent = "已录入，点击保存生效"; }).catch(error => { status.textContent = String(error); });
  };
  const blur = () => { stop().catch(error => { status.textContent = String(error); }); };
  const save = button("保存后台设置", async () => {
    save.disabled = true;
    try { await stop(); const global_shortcuts = { ...config, enabled: enabled.checked };
      await updateSettings({ close_to_tray: close.checked, default_app_compact: compactLaunch.checked, global_shortcuts });
      status.textContent = "后台与快捷键已保存";
    } catch (error) { status.textContent = error.message || String(error); } finally { save.disabled = false; }
  }, { class: "btn primary" });
  const reset = button("恢复默认", async () => {
    await stop(); enabled.checked = false; close.checked = false; compactLaunch.checked = true; Object.assign(config, DEFAULT_SHORTCUTS);
    for (const key of Object.keys(inputs)) inputs[key].textContent = config[key];
    status.textContent = "已恢复默认，点击保存生效";
  });
  const closeRow = el("label", { class: "setting-row" },
    el("span", { class: "setting-label" }, "关闭主窗时收至托盘", el("small", {}, "点关闭按钮后程序留在托盘，再从托盘菜单打开主窗或真正退出")), close);
  const enabledRow = el("label", { class: "setting-row" },
    el("span", { class: "setting-label" }, "启用播放与主窗快捷键", el("small", {}, "系统级按键，应用不在前台也能响应；媒体键独立可用")), enabled);
  const shortcutGrid = el("div", { class: compact ? "compact-field" : "shortcut-grid" },
    el("div", { class: "shortcut-row-head" }, el("span", {}, compact ? "点击右侧，直接按下组合键" : "点击按键，直接按下组合键")),
    ...Object.entries(labels).map(([key, label]) => el("div", { class: "shortcut-row" },
      el("span", {}, label, el("small", {}, key === "lyrics" ? "始终启用" : "至少含 Ctrl / Alt / Win")), inputs[key])));
  const hint = el("p", { class: "muted small" }, "歌词恢复键始终启用；重复或系统占用的组合键会提示，保存失败保留原设置。");
  const actions = el("div", { class: "card-actions" }, save, reset);
  const compactRow = el("label", { class: "setting-row" },
    el("span", { class: "setting-label" }, "作为默认应用打开时用精简窗", el("small", {}, "双击关联的音乐或视频文件时只显示窗口与简化播放条，左上角房子图标可回主窗")), compactLaunch);
  const root = el("div", { class: compact ? "compact-form" : "bg-form" },
    closeRow, compactRow, enabledRow, el("div", { class: "shortcut-section" }, shortcutGrid), hint, actions, status);
  document.addEventListener("keydown", capture, true); window.addEventListener("blur", blur);
  const dispose = () => {
    if (disposed) return;
    disposed = true;
    document.removeEventListener("keydown", capture, true); window.removeEventListener("blur", blur);
    stop().catch(error => toast(`快捷键恢复失败：${error.message || error}`, "error"));
  };
  return { root, dispose, status };
}
export function openBackground(anchor) {
  const form = createBackgroundForm({ compact: true });
  showFloating("后台控制", form.root, { anchor, onClose: form.dispose });
}
