// 设置视图：深浅模式 / 输出设备 / 音乐文件夹

import { api, call, coverSrc, bindCoverFallback } from "../api.js";
import { $, $$, el, toast, fmtTime, applyTheme, openModal, closeModal, confirmDialog } from "../ui.js";
import { icon } from "../icons.js";
import { store } from "../store.js";
import { dynamicTheme } from "../theme.js";
import { updateSettings, updateFolders } from "../settings-state.js";
import { songsInFolder, containedFolders } from "../folder-scope.js";
import { restoreAppearance, opacityForStrength, strengthForOpacity } from "../appearance.js";
import { configureDesktop } from "../desktop-controls.js";
import { initSettingsLayout } from "../settings-layout.js";
import { initWallpaperSettings } from "../wallpaper-settings.js";
import { initSystemExperience } from "../system-experience.js";
import { initPluginsSettings } from "../plugins-settings.js";
import { getPlaybackSyncReport } from "../main.js";
import { toolSection, toolNote } from "../tool-ui.js";

export const settingsView = {
  async init() {
    initSettingsLayout();
    initAppearanceControls();
    initSystemExperience().catch(error => toast(String(error), "error"));
    initPluginsSettings().catch(error => toast(String(error), "error"));
    document.addEventListener("settings-restored", () => {
      const s = store.settings;
      $("#set-theme").value = s.theme;
      $("#set-viz").checked = s.viz_enabled;
      $("#set-device").value = s.output_device || "";
      const policySel = $("#set-device-policy");
      if (policySel && !policySel.disabled) policySel.value = s.device_switch_policy || "smart";
      const mappingSel = $("#set-channel-mapping");
      if (mappingSel && !mappingSel.disabled) mappingSel.value = s.channel_mapping || "auto";
      restoreAppearance();
      dynamicTheme.reapply();
      document.dispatchEvent(new CustomEvent("player-render"));
    });
    // 主题
    $("#set-theme").value = store.settings?.theme ?? "dark";
    $("#set-theme").addEventListener("change", async () => {
      const theme = $("#set-theme").value;
      store.settings.theme = theme;
      await restoreAppearance();
      await updateSettings({ theme });
    });

    // 可视化开关
    const viz = $("#set-viz");
    viz.checked = store.settings?.viz_enabled ?? true;
    viz.addEventListener("change", async () => {
      await call(api.setVizEnabled, [viz.checked], null);
      store.settings.viz_enabled = viz.checked;
      await updateSettings({ viz_enabled: viz.checked });
      document.dispatchEvent(new CustomEvent("player-render"));
    });

    // 输出设备
    const deviceSel = $("#set-device");
    const devices = await call(api.listAudioDevicesDetailed, [], () => []);
    const current = await call(api.currentOutputDevice, [], () => null);
    // S203：插孔空置 / 已断开但仍被系统枚举的端点照旧列出，但置灰不可选；
    // 用户的设备偏好若已不在枚举里也补一行置灰项，偏好本身不丢。
    const deviceEntries = (list) => {
      const entries = (list ?? []).map(([name, live]) => [name, !!live]);
      const preferred = store.settings.output_device || "";
      if (preferred && !entries.some(([name]) => name === preferred)) entries.push([preferred, false]);
      return entries;
    };
    const paintDeviceOptions = (entries) => {
      deviceSel.replaceChildren(el("option", { value: "" }, "跟随系统默认"),
        ...entries.map(([name, live]) => el("option", { value: name, disabled: !live }, live ? name : `${name}（未连接）`)));
    };
    paintDeviceOptions(deviceEntries(devices));
    deviceSel.value = store.settings.output_device || "";
    $("#device-status").textContent = `当前输出：${current || "正在连接…"}`;
    let deviceRefresh = 0;
    const refreshDevices = async () => {
      if (!$("#view-settings").classList.contains("active") || document.hidden) return;
      const request = ++deviceRefresh;
      const [detailed, output] = await Promise.all([api.listAudioDevicesDetailed(), api.audioOutputStatus()]);
      if (request !== deviceRefresh || deviceSel.disabled || $("#set-wasapi-exclusive")?.disabled) return;
      const actual = output.state === "connected" ? output.device : null;
      const preferred = store.settings.output_device || "";
      const entries = deviceEntries(detailed);
      if (document.activeElement !== deviceSel) {
        // 签名带上 disabled：设备从"接入"变"空置"时选项内容没变，也必须重画才能置灰。
        const signature = JSON.stringify([...deviceSel.options].map(o => [o.value, o.disabled]));
        if (signature !== JSON.stringify([["", false], ...entries.map(([name, live]) => [name, !live])])) paintDeviceOptions(entries);
        deviceSel.value = preferred;
      }
      const stateLabel = output.state === "suspended" ? "MV 正在使用音频设备" : output.state === "opening" ? "正在连接…" : actual || "暂未连接，可重新连接";
      const modeLabel = output.state === "connected" ? ` · ${output.mode === "wasapi-exclusive" ? "WASAPI 独占" : "共享模式"}` : "";
      const transportHint = output.device_transport === "bluetooth" ? " · 蓝牙设备" : "";
      // 独占失败落共享：直接说明原因，不再承诺“正在自动恢复”（模式只在边界切换）。
      const failure = output.exclusive_failure_reason || output.exclusive_recovery_state?.reason;
      const failureHint = failure ? ` · 独占不可用：${failure}` : "";
      const activity = output.state !== "connected" ? "" : !store.player?.playing ? " · 已暂停" : output.callback_recent ? " · 输出正常" : "";
      const statusNode = $("#device-status");
      statusNode.textContent = `当前输出：${stateLabel}${modeLabel}${preferred && actual !== preferred && output.state !== "suspended" ? ` · 期望：${preferred}` : ""}${output.error ? ` · ${output.error}` : activity}${transportHint}${failureHint}`;
      const strip = statusNode.closest(".signal-strip");
      if (strip) {
        strip.dataset.state = output.state;
        strip.dataset.mode = output.mode === "wasapi-exclusive" ? "exclusive" : "shared";
        const live = strip.querySelector(".signal-live");
        if (live) live.textContent = output.sample_rate ? `${(output.sample_rate / 1000).toFixed(1)} kHz` : output.state === "connected" ? "LIVE" : "—";
      }
    };
    const deviceTimer = setInterval(() => refreshDevices().catch(() => {}), 2000);
    window.addEventListener("pagehide", () => clearInterval(deviceTimer), { once: true });
    window.addEventListener("focus", () => refreshDevices().catch(() => {}));
    document.addEventListener("audio-output-refresh", () => { ++deviceRefresh; refreshDevices().catch(() => {}); });
    deviceSel.addEventListener("change", async () => {
      ++deviceRefresh;
      const selected = deviceSel.value || null;
      deviceSel.disabled = true;
      $("#device-status").textContent = "正在切换输出设备…";
      try { await updateSettings({ output_device: selected }); }
      catch (error) { if (!error.reported) toast(String(error), "error"); }
      finally { deviceSel.disabled = false; deviceSel.value = store.settings.output_device || ""; refreshDevices().catch(() => {}); }
    });
    $("#device-reconnect").onclick = async event => {
      const button = event.currentTarget; button.disabled = true;
      ++deviceRefresh;
      $("#device-status").textContent = "正在重新连接输出…";
      try { await api.reconnectAudioOutput(); }
      catch (error) { if (!error.reported) toast(String(error), "error"); }
      finally { button.disabled = false; setTimeout(() => refreshDevices().catch(() => {}), 500); }
    };

    // 新设备接入策略：smart = 记忆中的设备自动接管（默认），always = 即插即用，manual = 关闭
    const policySel = $("#set-device-policy");
    if (policySel) {
      policySel.value = store.settings.device_switch_policy || "smart";
      policySel.addEventListener("change", async () => {
        policySel.disabled = true;
        try { await updateSettings({ device_switch_policy: policySel.value }); }
        catch (error) { if (!error.reported) toast(String(error), "error"); }
        finally { policySel.disabled = false; policySel.value = store.settings.device_switch_policy || "smart"; }
      });
    }

    // 声道映射：auto = 独占下按设备布局逐声道直通/下混，stereo = 一律折立体声。
    // 改动会触发输出重连（布局只在开会话时协商）。
    const channelSel = $("#set-channel-mapping");
    if (channelSel) {
      channelSel.value = store.settings.channel_mapping || "auto";
      channelSel.addEventListener("change", async () => {
        channelSel.disabled = true;
        $("#device-status").textContent = "正在按新的声道映射重连输出…";
        try { await updateSettings({ channel_mapping: channelSel.value }); }
        catch (error) { if (!error.reported) toast(String(error), "error"); }
        finally {
          channelSel.disabled = false;
          channelSel.value = store.settings.channel_mapping || "auto";
          setTimeout(() => refreshDevices().catch(() => {}), 500);
        }
      });
    }

    // 卷积校正：选择 WAV 脉冲响应后引擎立即重建管线；状态取自播放状态广播。
    const firStatus = $("#set-fir-status");
    let firSummary = null;
    const renderFir = () => {
      if (!firStatus) return;
      const summary = store.player?.fir || firSummary;
      const path = store.settings?.fir_path || "";
      if (summary) {
        // 归一增益小于 1 说明频响峰值超过 0 dBFS，引擎已整体收敛
        const cut = summary.applied_gain < 0.999
          ? `，已收 ${(20 * Math.log10(summary.applied_gain)).toFixed(1)} dB 防削波`
          : "";
        firStatus.textContent = `${summary.name}：${summary.taps} 抽头 / ${summary.rate} Hz / ${summary.channels} 声道 · 延迟 ${summary.latency_ms.toFixed(0)} ms${cut}`;
        return;
      }
      if (path && store.settings?.fir_enabled) {
        firStatus.textContent = `${path.split(/[\\/]/).pop()}（未生效，点“重新应用”）`;
        return;
      }
      firStatus.textContent = "未启用";
    };
    if ($("#set-fir-pick")) {
      $("#set-fir-pick").addEventListener("click", async () => {
        firStatus.textContent = "正在读取脉冲响应…";
        try {
          const summary = await call(api.pickFirCorrection, [], null);
          if (summary) { firSummary = summary; toast("卷积校正已启用"); }
        } catch (error) { if (!error.reported) toast(String(error), "error"); }
        renderFir();
      });
      $("#set-fir-apply").addEventListener("click", async () => {
        const path = store.settings?.fir_path;
        if (!path) { toast("还没有选择脉冲响应", "error"); return; }
        firStatus.textContent = "正在应用卷积校正…";
        try { firSummary = await call(api.applyFirCorrection, [path], null); }
        catch (error) { if (!error.reported) toast(String(error), "error"); }
        renderFir();
      });
      $("#set-fir-clear").addEventListener("click", async () => {
        try { await call(api.clearFirCorrection, [], null); firSummary = null; }
        catch (error) { if (!error.reported) toast(String(error), "error"); }
        renderFir();
      });
      call(api.firCorrectionStatus, [], () => null).then(summary => { firSummary = summary; renderFir(); });
      document.addEventListener("player-render", renderFir);
      document.addEventListener("settings-changed", renderFir);
      renderFir();
    }

    // 关于
    const info = await call(api.engineInfo, [], () => null);
    if (info) {
      $("#about-info").textContent =
        `声屿 Sonora v${info.version} · 输出采样率 ${info.out_sample_rate} Hz · ` +
        "格式、版权与使用说明见“格式与帮助”；本地更新和文件关联见“更新与集成”。";
    }

    document.addEventListener("folders-changed", loadFolders);
    document.addEventListener("library-refreshed", loadFolders);
    await loadFolders();
  },
};

function initAppearanceControls() {
  const s = store.settings;
  const backgroundStatus = () => { $("#set-background-status").textContent = s.background_image ? s.background_image.split(/[\\/]/u).at(-1) : "尚未选图"; };
  backgroundStatus();
  $("#set-background-pick").onclick = async () => {
    const path = await call(api.importBackground); if (!path) return;
    await updateSettings({ theme: "custom", background_image: path }); $("#set-theme").value = "custom"; backgroundStatus(); await restoreAppearance();
  };
  $("#set-background-clear").onclick = async () => { await updateSettings({ background_image: null, theme: "dark" }); $("#set-theme").value = "dark"; backgroundStatus(); await restoreAppearance(); };
  initWallpaperSettings();
  const opacity = $("#set-opacity"); opacity.value = strengthForOpacity(s.window_opacity ?? 1);
  const opacityLabel = () => { $("#set-opacity-value").textContent = `${opacity.value}%`; };
  opacityLabel();
  let preview = Promise.resolve(), previewFailure=null, pendingOpacity = null, previewBusy = false;
  opacity.oninput = () => {
    opacityLabel(); pendingOpacity = opacityForStrength(opacity.value);
    if (previewBusy) return;
    previewBusy = true;
    preview = (async () => { while (pendingOpacity !== null) { const value = pendingOpacity; pendingOpacity = null; try { await api.setWindowOpacity(value); previewFailure = null; } catch (error) { previewFailure = error; } } previewBusy = false; })();
  };
  opacity.onchange = async () => {
    await preview;
    try{if(previewFailure)throw previewFailure;await updateSettings({ window_opacity:opacityForStrength(opacity.value) });}
    catch(error){opacity.value=strengthForOpacity(s.window_opacity??1);opacityLabel();await api.setWindowOpacity(s.window_opacity??1).catch(()=>{});if(!error.reported)toast(`透明度未应用：${error.message||error}`,"error");}
  };
  const blur = $("#set-wallpaper-blur");
  const blurValue = $("#set-wallpaper-blur-value");
  // S197：毛玻璃滑杆无级控制内容区玻璃与全屏暗幕/栏底透明度，默认更透；拖动即时生效。
  const applyBlur = value => {
    document.documentElement.style.setProperty("--wallpaper-glass-alpha", `${value}%`);
    document.documentElement.style.setProperty("--wallpaper-veil-alpha", (Number(value) / 100).toFixed(3));
  };
  const syncBlur = () => {
    const value = Number(store.settings.wallpaper_blur ?? 55);
    blur.value = value;
    blurValue.textContent = `${value}%`;
    applyBlur(value);
  };
  syncBlur();
  document.addEventListener("settings-restored", syncBlur);
  blur.oninput = () => {
    blurValue.textContent = `${blur.value}%`;
    applyBlur(blur.value);
  };
  blur.onchange = async () => {
    try { await updateSettings({ wallpaper_blur: Number(blur.value) }); }
    catch { syncBlur(); }
  };
  $("#set-reduce-motion").checked = !!s.reduce_motion;
  $("#set-reduce-motion").onchange = async event => { const reduce_motion = event.target.checked; document.documentElement.classList.toggle("reduce-motion", reduce_motion); await updateSettings({ reduce_motion }); document.dispatchEvent(new CustomEvent("lyrics-display-changed")); };
  const desktopLabels = () => { const config = s.desktop_lyrics || {}; $("#set-desktop-toggle").textContent = config.enabled ? "关闭桌面歌词" : "开启桌面歌词"; $("#set-desktop-lock").textContent = config.locked ? "解锁位置" : "锁定位置"; $("#set-desktop-through").textContent = config.click_through ? "恢复点击" : "点击穿透"; $("#set-desktop-layout").value = config.layout || "horizontal"; };
  desktopLabels(); document.addEventListener("desktop-settings-changed", desktopLabels);
  $("#set-desktop-toggle").onclick = () => configureDesktop({ enabled: !s.desktop_lyrics?.enabled });
  $("#set-desktop-lock").onclick = () => configureDesktop({ locked: !s.desktop_lyrics?.locked });
  $("#set-desktop-through").onclick = () => configureDesktop({ click_through: !s.desktop_lyrics?.click_through });
  $("#set-desktop-reset").onclick = () => configureDesktop({ x: null, y: null, enabled: true, click_through: false, locked: false });
  $("#set-desktop-layout").onchange = event => configureDesktop({ layout: event.target.value });
    const diagnostic=el("button",{class:"btn",onclick:async()=>{
      const report=await call(api.getSoundDiagnostics);if(!report)return;
      const outputReport = await call(api.audioOutputStatus);
      const syncReport = getPlaybackSyncReport();
      const details = toolNote("播放状态同步诊断", el("pre", { class: "diagnostic-json" }, JSON.stringify(syncReport, null, 2)));
      const metric = (label, value) => el("div", { class: "diagnostic-metric" }, el("small", { class: "muted" }, label), el("strong", {}, value));
      const compat = {
        device_transport: outputReport?.device_transport,
        sample_rate: outputReport?.sample_rate,
        exclusive_failure_reason: outputReport?.exclusive_failure_reason,
        exclusive_fallback: outputReport?.exclusive_fallback,
        format_attempts: outputReport?.format_attempts,
      };
      openModal("输出设备与声场核对",el("div",{},
        el("div", { class: "tool-form-grid" }, metric("实际输出",report.actual_output||"无可用设备"),metric("已选设备",report.configured_output||"系统默认"),metric("当前采样率",outputReport?.sample_rate?`${outputReport.sample_rate} Hz`:"未知"),metric("Bit-Perfect",(store.player?.bit_perfect ?? outputReport?.bit_perfect)?"无重采样独占":"未启用")),
        toolSection("声道与处理",metric("Windows 单声道",report.windows_mono===null?"无法读取，请打开系统设置核对":report.windows_mono?"已开启（会改变立体声声场）":"已关闭"),el("p",{class:"muted small"},report.enhancements),el("p",{class:"muted small"},report.stereo_policy)),
        toolSection("听感核对",el("p",{class:"muted small"},report.audition)),
        toolSection("兼容性诊断",el("p",{class:"muted small"},"独占模式的格式协商记录与失败原因。蓝牙设备通常仅支持固定采样率，建议使用共享模式以获得最佳兼容性；独占失败会自动切换至共享模式。"),el("pre",{class:"diagnostic-json"},JSON.stringify(compat,null,2))),
        toolSection("输出会话诊断",el("p",{class:"muted small"},"欠载表示供数不足；迟到仅表示回调间隔偏长。这些指标不能代替实际试听。"),el("pre",{class:"diagnostic-json"},JSON.stringify(outputReport,null,2))),details));
    }},"读取设备与声道诊断");
  // 以持久化的独占开关为准：独占但设备拒绝源采样率时 bit_perfect 为 false，
  // 不能据此判断当前是否已处于独占模式。
  const syncModeButton = () => {
    modeButton.textContent = store.settings.wasapi_exclusive ? "立即切换为共享输出" : "立即切换为独占输出";
  };
  const modeButton = el("button", { class: "btn", onclick: async () => {
    const target = !store.settings.wasapi_exclusive;
    modeButton.disabled = true;
    try {
      const settings = await call(api.switchOutputMode, [target]);
      store.settings.wasapi_exclusive = settings.wasapi_exclusive;
      syncModeButton();
      const status = await call(api.audioOutputStatus).catch(() => null);
      const rate = status?.sample_rate ? ` ${status.sample_rate} Hz` : "";
      const detail = !store.settings.wasapi_exclusive
        ? "已切换为共享输出"
        : status?.mode === "wasapi-exclusive"
          ? status?.bit_perfect
            ? `已切换为独占输出${rate}（Bit-Perfect，无重采样）`
            : `已切换为独占输出${rate}（设备未接受源采样率，已回退重采样）`
          : "独占暂不可用，已先用共享模式播放；条件满足后自动恢复独占";
      toast(detail, "info", 5000);
    } catch { /* call 已提示，输出保持原配置 */ } finally { modeButton.disabled = false; }
  } }, store.settings.wasapi_exclusive ? "立即切换为共享输出" : "立即切换为独占输出");
  document.addEventListener("settings-changed", syncModeButton);
  document.addEventListener("settings-restored", syncModeButton);
  ($("#exclusive-actions") || $("#sound-output").parentElement).append(diagnostic, modeButton);
  [["#sound-output", "sound"], ["#sound-mono", "mono"], ["#sound-enhancements", "enhancements"]].forEach(([id, page]) => $(id).onclick = () => call(api.openSoundSettings, [page]));
  document.addEventListener("settings-restored", () => {
    opacity.value = strengthForOpacity(s.window_opacity ?? 1); opacityLabel(); api.setWindowOpacity(s.window_opacity ?? 1).catch(() => {});
    $("#set-reduce-motion").checked = !!s.reduce_motion; backgroundStatus(); desktopLabels();
  });
}

// 同一路径在不同来源里可能是 / 或 \，统一成小写 / 结尾，避免误判归属。
const folderName = path => String(path).replace(/\\/g, "/").replace(/\/+$/, "").split("/").at(-1) || path;

// 文件管理器式音乐库：左侧竖排文件夹卡，右侧滚动曲目列表。选中项跨刷新保留。
let selectedFolder = null;
// S218：文件夹预览列出全部曲目（不截断前 60 首），让大目录也能在预览里核对完整内容。

function trackCover(track) {
  const box = el("span", { class: "ft-cover" }, el("span", { class: "cover-fallback" }, icon("disc-3")));
  if (track?.cover_path) {
    const img = el("img", { src: coverSrc(track.cover_path, 320), alt: "", loading: "lazy", decoding: "async" });
    bindCoverFallback(img, track.cover_path);
    box.append(img);
  }
  return box;
}

function renderFolderTracks(folder) {
  const panel = $("#folder-track-panel");
  if (!panel) return;
  panel.innerHTML = "";
  if (!folder) {
    panel.append(el("div", { class: "folder-track-empty" }, icon("folder-open"),
      el("strong", {}, "选择一个文件夹"),
      el("span", { class: "muted small" }, "左侧点选监控目录，这里列出它包含的曲目。")));
    return;
  }
  const songs = songsInFolder(store.tracks || [], folder);
  panel.append(
    el("div", { class: "folder-detail-head" },
      el("span", { class: "folder-id" },
        el("strong", { class: "folder-name", title: folder }, folderName(folder)),
        el("span", { class: "folder-path", title: folder }, folder)),
      el("span", { class: "folder-count" }, `${songs.length} 首`),
      el("div", { class: "folder-detail-actions" },
        el("button", {
          class: "btn",
          onclick: async (event) => {
            const button = event.currentTarget; button.disabled = true;
            try {
              const result = await call(api.scanFolder, [folder], (m) => toast(m, "error"));
              if (result) {
                toast(`扫描完成：新增 ${result.added}，更新 ${result.updated}`);
                const { refreshLibrary } = await import("../main.js");
                await refreshLibrary();
              }
            } finally { button.disabled = false; }
          },
        }, icon("refresh-cw"), "重新扫描"),
        el("button", {
          class: "btn danger",
          onclick: () => confirmDialog("移除文件夹", `停止监控「${folder}」？（资料库中的曲目记录保留）`, async () => {
            if (selectedFolder === folder) selectedFolder = null;
            await updateFolders(folder, true);
            await loadFolders();
          }),
        }, icon("trash-2"), "移除"))),
  );
  if (!songs.length) {
    panel.append(el("p", { class: "cast-empty" }, "这个文件夹还没有扫到曲目，点上方「重新扫描」即可入库。"));
    return;
  }
  const list = el("div", { class: "folder-track-list" });
  songs.forEach((track) => list.append(
    el("div", { class: "folder-track" },
      trackCover(track),
      el("span", { class: "ft-info" },
        el("strong", { title: track.title || track.path }, track.title || folderName(track.path || "")),
        el("small", {}, track.artist || "")),
      el("span", { class: "ft-time" }, fmtTime(track.duration_ms)))));
  panel.append(list);
}

async function loadFolders() {
  const wrap = $("#folder-list");
  wrap.innerHTML = "";
  wrap.className = "folder-explorer";
  const folders = store.settings?.music_folders ?? [];
  if (!folders.length) {
    selectedFolder = null;
    wrap.append(el("p", { class: "cast-empty" }, "尚未添加监控文件夹。添加后会自动扫描，曲目会列在右侧。"));
  }

  const rail = el("div", { class: "folder-rail" });
  folders.forEach((f) => {
    const count = songsInFolder(store.tracks || [], f).length;
    const item = el("button", {
      type: "button",
      class: `folder-item${f === selectedFolder ? " active" : ""}`,
      title: f,
      onclick: () => {
        selectedFolder = f;
        rail.querySelectorAll(".folder-item").forEach((n) => n.classList.toggle("active", n.dataset.folder === f));
        renderFolderTracks(f);
      },
      dataset: { folder: f },
    },
      el("span", { class: "folder-icon" }, icon("folder-open")),
      el("span", { class: "folder-id" },
        el("strong", { class: "folder-name" }, folderName(f)),
        el("span", { class: "folder-path" }, f)),
      el("span", { class: "folder-count" }, `${count} 首`));
    rail.append(item);
  });
  const add = el("button", { class: "folder-add", id: "btn-add-folder", onclick: async () => {
    const picked = await api.pickFolder("music-folder");
    if (!picked) return;
    await updateFolders(picked);
    await loadFolders();
  } }, icon("folder-plus"), "添加文件夹");
  rail.append(add);
  wrap.append(rail, el("div", { class: "folder-detail", id: "folder-track-panel" }));
  // 嵌套监控只是重复扫描：内层目录的曲目外层已经全收，提示停掉内层。
  // 提示放在双栏资源管理器之外（网格只有两格，塞进去会挤掉高度）。
  wrap.parentElement?.querySelector(".folder-scope-hints")?.remove();
  const hints = containedFolders(folders, store.tracks || []);
  if (hints.length) {
    const host = el("div", { class: "folder-scope-hints" }, ...hints.map(({ inner, outer, count }) =>
      el("div", { class: "folder-scope-hint" },
        icon("folder-search"),
        el("span", { class: "folder-scope-text" },
          el("strong", {}, `「${folderName(inner)}」已完全包含在「${folderName(outer)}」中`),
          el("small", { class: "muted" }, `${count} 首曲目外层已经全部收录，可以停止监控内层；曲目记录与收藏不受影响。`)),
        el("button", {
          class: "btn",
          onclick: async (event) => {
            const button = event.currentTarget;
            button.disabled = true;
            try {
              if (selectedFolder === inner) selectedFolder = outer;
              await updateFolders(inner, true);
              await loadFolders();
              toast(`已停止监控「${folderName(inner)}」`);
            } catch { button.disabled = false; }
          },
        }, "停止监控内层"))));
    wrap.before(host);
  }

  if (folders.length) {
    if (selectedFolder === null || !folders.includes(selectedFolder)) selectedFolder = folders[0];
    rail.querySelectorAll(".folder-item").forEach((n) => n.classList.toggle("active", n.dataset.folder === selectedFolder));
    renderFolderTracks(selectedFolder);
  }
}
