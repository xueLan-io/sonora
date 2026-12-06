// 设置视图：深浅模式 / 输出设备 / 音乐文件夹

import { api, call, convertFileSrc } from "../api.js";
import { $, $$, el, toast, applyTheme, openModal, closeModal, confirmDialog } from "../ui.js";
import { store } from "../store.js";
import { dynamicTheme } from "../theme.js";
import { updateSettings, updateFolders } from "../settings-state.js";
import { restoreAppearance, opacityForStrength, strengthForOpacity } from "../appearance.js";
import { configureDesktop } from "../desktop-controls.js";
import { initSettingsLayout } from "../settings-layout.js";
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
    const devices = await call(api.listAudioDevices, [], () => []);
    const current = await call(api.currentOutputDevice, [], () => null);
    deviceSel.innerHTML = "";
    deviceSel.append(el("option", { value: "" }, "系统默认"));
    (devices ?? []).forEach((d) => {
      deviceSel.append(el("option", { value: d }, d));
    });
    deviceSel.value = store.settings.output_device || "";
    $("#device-status").textContent = `当前输出：${current || "正在连接…"}`;
    let deviceRefresh = 0;
    const refreshDevices = async () => {
      if (!$("#view-settings").classList.contains("active") || document.hidden) return;
      const request = ++deviceRefresh;
      const [available, output] = await Promise.all([api.listAudioDevices(), api.audioOutputStatus()]);
      if (request !== deviceRefresh || deviceSel.disabled || $("#set-wasapi-exclusive")?.disabled) return;
      const actual = output.state === "connected" ? output.device : null;
      const preferred = store.settings.output_device || "";
      const names = preferred && !available.includes(preferred) ? [...available, preferred] : available;
      if (document.activeElement !== deviceSel) {
        if (JSON.stringify([...deviceSel.options].map(o => o.value)) !== JSON.stringify(["", ...names])) {
          deviceSel.replaceChildren(el("option", { value: "" }, "跟随系统默认"), ...names.map(name => el("option", { value: name }, available.includes(name) ? name : `${name}（未连接）`)));
        }
        deviceSel.value = preferred;
      }
      const stateLabel = output.state === "suspended" ? "MV 正在使用音频设备" : output.state === "opening" ? "正在连接…" : actual || "暂未连接，可重新连接";
      const modeLabel = output.state === "connected" ? ` · ${output.mode === "wasapi-exclusive" ? "WASAPI 独占" : "共享模式"}` : "";
      const transportHint = output.device_transport === "bluetooth" ? " · 蓝牙设备" : "";
      // 独占失败落共享：直接说明原因，不再承诺“正在自动恢复”（模式只在边界切换）。
      const failure = output.exclusive_failure_reason || output.exclusive_recovery_state?.reason;
      const failureHint = failure ? ` · 独占不可用：${failure}` : "";
      const activity = output.state !== "connected" ? "" : !store.player?.playing ? " · 已暂停" : output.callback_recent ? " · 输出正常" : "";
      $("#device-status").textContent = `当前输出：${stateLabel}${modeLabel}${preferred && actual !== preferred && output.state !== "suspended" ? ` · 期望：${preferred}` : ""}${output.error ? ` · ${output.error}` : activity}${transportHint}${failureHint}`;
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

    // 音乐文件夹
    $("#btn-add-folder").addEventListener("click", async () => {
      const picked = await api.pickFolder();
      if (!picked) return;
      await updateFolders(picked);
      await loadFolders();
    });

    // 关于
    const info = await call(api.engineInfo, [], () => null);
    if (info) {
      $("#about-info").textContent =
        `声屿 Sonora v${info.version} · 输出采样率 ${info.out_sample_rate} Hz · ` +
        "格式、版权与使用说明见“格式与帮助”；本地更新和文件关联见“更新与集成”。";
    }

    document.addEventListener("folders-changed", loadFolders);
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
  const wallpaperStatus = () => {
    const wallpaper = store.settings?.wallpaper;
    const kindLabel = wallpaper?.kind === "video" ? "视频" : wallpaper?.kind === "scene" ? "场景" : "图片";
    $("#set-wallpaper-status").textContent = wallpaper?.title
      ? `${wallpaper.title}（${kindLabel}）`
      : "尚未导入";
    $("#set-wallpaper-clear").disabled = !wallpaper;
  };
  wallpaperStatus();
  document.addEventListener("settings-restored", wallpaperStatus);
  document.addEventListener("settings-changed", wallpaperStatus);
  $("#set-wallpaper-import").onclick = async () => {
    const button = $("#set-wallpaper-import");
    button.disabled = true;
    try {
      const root = await call(api.pickFolder);
      if (!root) return;
      const candidates = await call(api.scanWallpapers, [root]);
      if (!candidates?.length) {
        toast("这个文件夹里没有找到 Wallpaper Engine 壁纸（需包含 project.json）", "error");
        return;
      }
      const rows = candidates.map(candidate => {
        const preview = el("img", { class: "wallpaper-option-preview", alt: "" });
        if (candidate.preview) api.coverDataUrl(candidate.preview).then(url => { preview.src = url; }).catch(() => { preview.remove(); });
        const kindLabel = candidate.kind === "video" ? "视频 · 应用内静音循环"
          : candidate.kind === "scene" ? "场景 · 实时渲染（复杂效果部分还原）"
          : "图片 · 静态背景";
        const note = candidate.supported
          ? el("small", { class: "muted" }, kindLabel)
          : el("small", { class: "muted" }, candidate.reason || "暂不支持");
        const use = el("button", { class: "btn primary", disabled: !candidate.supported, onclick: async () => {
          try {
            let wallpaperSettings;
            if (candidate.kind === "scene") {
              const manifest = await call(api.prepareScene, [candidate.folder]);
              // scene 的 media_path 指向解包出来的 manifest.json（含相对 textures 目录）。
              wallpaperSettings = {
                kind: "scene",
                title: manifest.title || candidate.title,
                media_path: manifest.manifestPath || manifest.manifest_path || "",
                source_folder: candidate.folder,
              };
            } else {
              const imported = await call(api.importWallpaper, [candidate.folder]);
              wallpaperSettings = {
                kind: imported.kind,
                title: imported.title,
                media_path: imported.mediaPath,
                source_folder: candidate.folder,
              };
            }
            if (!wallpaperSettings.media_path) throw new Error("壁纸资源路径为空");
            const patch = {
              wallpaper: wallpaperSettings,
              theme: "custom",
              background_image: wallpaperSettings.kind === "picture" ? wallpaperSettings.media_path : null,
            };
            await updateSettings(patch);
            $("#set-theme").value = "custom";
            backgroundStatus();
            await restoreAppearance();
            wallpaperStatus();
            toast(`已导入壁纸：${wallpaperSettings.title}`, "info", 5000);
            closeModal();
          } catch { /* call / updateSettings 已经提示 */ }
        } }, "使用这张");
        return el("div", { class: "wallpaper-option" },
          candidate.preview ? preview : el("span", { class: "wallpaper-option-empty" }, "无预览"),
          el("div", { class: "wallpaper-option-meta" }, el("strong", {}, candidate.title), note),
          use);
      });
      openModal("选择动态壁纸", el("div", { class: "wallpaper-picker" }, ...rows));
    } catch { /* call 已经提示 */ }
    finally { button.disabled = false; }
  };
  $("#set-wallpaper-clear").onclick = async () => {
    const previous = store.settings?.wallpaper;
    const patch = { wallpaper: null };
    if (previous?.kind === "picture") { patch.background_image = null; patch.theme = "dark"; }
    await updateSettings(patch);
    $("#set-theme").value = store.settings.theme;
    backgroundStatus();
    await restoreAppearance();
    wallpaperStatus();
    toast("已清除动态壁纸");
  };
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
  $("#sound-output").parentElement.append(diagnostic, modeButton);
  [["#sound-output", "sound"], ["#sound-mono", "mono"], ["#sound-enhancements", "enhancements"]].forEach(([id, page]) => $(id).onclick = () => call(api.openSoundSettings, [page]));
  document.addEventListener("settings-restored", () => {
    opacity.value = strengthForOpacity(s.window_opacity ?? 1); opacityLabel(); api.setWindowOpacity(s.window_opacity ?? 1).catch(() => {});
    $("#set-reduce-motion").checked = !!s.reduce_motion; backgroundStatus(); desktopLabels();
  });
}

async function loadFolders() {
  const wrap = $("#folder-list");
  wrap.innerHTML = "";
  const folders = store.settings?.music_folders ?? [];
  if (!folders.length) {
    wrap.append(el("p", { class: "muted small" }, "尚未添加监控文件夹"));
    return;
  }
  folders.forEach((f) => {
    wrap.append(
      el(
        "div",
        { class: "folder-item" },
        el("span", { class: "f-path" }, f),
        el(
          "button",
          {
            class: "btn",
            onclick: async () => {
              const result = await call(api.scanFolder, [f], (m) =>
                toast(m, "error"),
              );
              if (result) {
                toast(`扫描完成：新增 ${result.added}，更新 ${result.updated}`);
                const { refreshLibrary } = await import("../main.js");
                await refreshLibrary();
              }
            },
          },
          "重新扫描",
        ),
        el(
          "button",
          {
            class: "btn danger",
            onclick: () =>
              confirmDialog(
                "移除文件夹",
                `停止监控「${f}」？（资料库中的曲目记录保留）`,
                async () => {
                  await updateFolders(f, true);
                  await loadFolders();
                },
              ),
          },
          "移除",
        ),
      ),
    );
  });
}
