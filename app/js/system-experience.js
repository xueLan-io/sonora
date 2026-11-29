import { api } from "./api.js";
import { $, el, toast, openModal, confirmDialog } from "./ui.js";
import { store } from "./store.js";
import { formatTags } from "./tool-ui.js";
import { startOnboarding } from "./onboarding.js";

const errorText = error => error?.message || String(error);
const action = async (button, work) => {
  button.disabled = true;
  try { await work(); } catch (error) { toast(errorText(error), "error"); }
  finally { button.disabled = false; }
};
const card = (parent, title, ...children) => {
  const section = el("section", { class: "settings-card" }, el("h2", {}, title), ...children);
  parent.append(section); return section;
};
const note = text => el("p", { class: "muted small" }, text);
const button = (label, id, handler) => el("button", { class: "btn", id, onclick: event => action(event.currentTarget, handler) }, label);

export async function initSystemExperience() {
  const integration = $("#settings-integration"), help = $("#settings-help");
  const status = el("p", { class: "small", id: "integration-status", role: "status" }, "正在读取注册状态…");
  const legacyRow = el("div", { class: "option-row", id: "legacy-cleanup-row", hidden: true });
  const refresh = async () => {
    const info = await api.integrationStatus();
    status.textContent = `${info.audio ? "音乐已注册" : "音乐未注册到当前目录"} · ${info.video ? "视频已注册" : "视频未注册到当前目录"}`;
    if (!info.audio && !info.video && info.registered_command) status.append(el("br"), "检测到旧位置的注册，请重新注册修复。");
    if (info.legacy?.length) status.append(el("br"), `检测到 ${info.legacy.length} 项旧版本残留注册（指向旧目录或旧版本的痕迹，不影响当前使用）。`);
    status.title = [info.exe, ...(info.legacy || [])].filter(Boolean).join("\n");
    legacyRow.replaceChildren();
    legacyRow.hidden = !info.legacy?.length;
    if (info.legacy?.length) legacyRow.append(button("清理旧版残留", "cleanup-legacy", async () => {
      const removed = await api.cleanupLegacy();
      await refresh();
      toast(`已清理 ${removed} 项旧版残留`);
    }));
  };
  card(integration, "Windows 文件关联", status,
    note("让声屿出现在右键“打开方式”中，仅注册当前用户，无需管理员权限。注册后可到 Windows 默认应用选择默认播放器。"),
    el("div", { class: "option-row" },
      button("注册音乐和视频", "register-player", async () => { await api.registerPlayer(true, true); await refresh(); toast("已注册，可在打开方式中选择声屿"); }),
      button("仅注册音乐", "register-audio", async () => { await api.registerPlayer(true, false); await refresh(); toast("音乐已注册"); }),
      button("Windows 默认应用", "default-apps", api.openDefaultApps),
      button("移除声屿注册", "unregister-player", () => confirmDialog("移除文件关联", "移除声屿的音乐和视频注册，保留程序、音乐和个人资料。", async () => { await api.unregisterPlayer(); await refresh(); toast("已移除声屿注册"); }))
    ), legacyRow, note("首次注册后留在此目录使用；原地更新会保持关联。整个目录移动后，重新注册即可修复路径。"));

  const updateStatus = el("p", { class: "small", id: "local-update-status", role: "status" }, "正在读取版本…");
  const preview = el("div", { class: "update-preview", id: "update-preview", hidden: true });
  const install = button("重启并更新", "install-local-update", () => confirmDialog("重启并更新", "播放器将退出，备份当前资料并在原目录更新程序，完成后重新打开。请先结束导入、标签编辑、解密或视频转换。", api.installLocalUpdate, "退出并更新"));
  install.hidden = true;
  card(integration, "本地更新", updateStatus,
    note("首次解压并注册，以后选择 .sonora-update.zip 更新包即可。保留音乐库、歌单、收藏、歌词、播放记录和设置，更新前自动备份资料。"),
    el("div", { class: "option-row" }, button("选择本地更新包", "inspect-local-update", async () => {
      preview.hidden = true; install.hidden = true;
      updateStatus.textContent = "正在选择并校验更新包…";
      try {
        const info = await api.inspectLocalUpdate();
        if (!info) { updateStatus.textContent = "已取消选择，尚未更新。"; return; }
        preview.replaceChildren(el("strong", {}, `${info.current} → ${info.version}`), el("p", {}, info.notes), note(`${info.files} 个文件 · ${(info.bytes / 1024 / 1024).toFixed(1)} MB · 完整性校验通过`));
        preview.hidden = false; install.hidden = false;
        updateStatus.textContent = "更新包已准备好，确认后才会退出安装。";
      } catch (error) { updateStatus.textContent = `未更新：${errorText(error)}`; throw error; }
    }), install), preview,
    note("请选择可信来源的声屿专用更新包。当前使用文件完整性校验，尚无发布者数字签名；完整便携 ZIP 不能直接作为更新包。"));
  const cache = card(integration, "存储与恢复", note("data 保存个人资料；.sonora-backups 保存本地更新前的资料和旧程序。原音乐文件保留在你选择的位置。"),
    button("清理视频兼容缓存", "clear-video-cache", () => {
      if (store.videoPlayback) { toast("请先关闭当前视频，再清理缓存", "error"); return; }
      confirmDialog("清理视频兼容缓存", "只删除兼容播放产生的视频缓存。原视频、音乐、封面和歌词保留；下次兼容播放时会重新转换。", async () => { await api.clearVideoCache(); toast("视频兼容缓存已清理"); });
    }));
  const paths = note(""); paths.classList.add("settings-path"); cache.append(paths);
  const lastUpdate = note(""); lastUpdate.setAttribute("role", "status"); cache.append(lastUpdate);
  const refreshUpdateResult = async () => {
    const info = await api.localUpdateStatus();
    lastUpdate.textContent = info.result ? (info.result.ok ? `上次更新成功：${info.result.version}。备份：${info.result.backup}` : `上次更新未完成：${info.result.error}`) : "";
    return info;
  };
  try {
    const info = await refreshUpdateResult();
    updateStatus.textContent = `当前版本 ${info.version} · ${info.portable ? "绿色便携版" : "开发 / 非便携运行，本地更新需完整便携目录"}`;
    paths.textContent = `当前目录：${info.directory}`;
    await refresh();
  } catch (error) { status.textContent = `暂时无法读取状态：${errorText(error)}`; }
  // The helper publishes its result after the new process reports ready.
  window.addEventListener("focus", () => { refreshUpdateResult().catch(() => {}); });
  $("#settings-tab-integration")?.addEventListener("click", () => { refreshUpdateResult().catch(() => {}); });

  const capability = await api.formatCapabilities().catch(() => ({ compat: false, audio: [], video: [] }));
  const search = el("input", { type: "search", placeholder: "搜索格式或功能，例如 APE、HEVC、歌词", "aria-label": "搜索格式说明", id: "format-search" });
  const list = el("div", { class: "format-list", id: "format-list" });
  const formats = [
    ["常见音频", "MP3 / MP2 / MP1 / FLAC / WAV / AIFF / AAC / M4A（含 ALAC）/ OGG Vorbis / CAF", "优先原生解码，兼容组件补充未覆盖的编码。"],
    ["扩展音频", "APE / WMA / WavPack（WV）/ Musepack（MPC）/ TTA / TAK / Opus / Speex（SPX）/ M4B / AC3 / EAC3 / DTS / AMR / AU / SND / RA / MKA", capability.compat ? "随包兼容组件已就绪；以文件实际编码和组件能力为准。" : "当前缺少兼容组件，需完整便携包或更新包中的 media 目录。"],
    ["DSD", "DSF / DFF", "原始 DSD 经现有解码器转为 PCM；DST 压缩 DFF 不承诺支持，不是原生 DSD 输出。"],
    ["视频容器", (capability.video || []).map(v => v.toUpperCase()).join(" / "), "由随包视频内核直接播放。拖入或双击临时播放，MV 页添加文件或扫描后入库；两种方式都会保存续播位置。"],
    ["视频编码", "H.264 / HEVC（H.265）/ AV1 / VP8 / VP9 / MPEG-2 / MPEG-4 / WMV / VC-1 / RealVideo", "支持多音轨切换、内嵌字幕及外挂 SRT / ASS。实际播放取决于编码和文件完整性；画面输出最高 1080p，暂不提供光盘菜单或 HDR 色彩管理。"],
    ["视频字幕", "内嵌字幕 / SRT / ASS", "字幕菜单可调整大小、颜色。入库 MV 优先内嵌字幕，无内嵌时读取歌曲与该 MV 关联的外挂字幕；歌曲 LRC 不会套用到 MV。"],
    ["歌词", "LRC / YRC / 已解密 QRC / TTML / 内嵌歌词", "支持双语与真实逐字；无逐字时间时可按行或模拟逐字显示。在线搜索需要网络，保存后的歌词可以离线使用。"],
    ["标签写入", "以现有标签编辑器和文件容器支持为准", "能播放不等于可写标签；不支持写入时显示错误，原文件保留。兼容组件不参与原文件标签改写。"],
    ["无重编码剪辑", "WAV PCM / 浮点、MP3 Layer III、原生 FLAC、AAC-LC ADTS", "输出新文件；不扩展到所有可播放格式。M4A / MP4、HE-AAC、DST 等不在原生剪辑范围。"],
    ["内容与声道限制", "DRM / 损坏文件 / 多声道 / 加密音乐", "不绕过 DRM。音乐输出仍按单声道/双声道处理，超过双声道的音乐明确拒绝；视频兼容播放转换为立体声。音乐解密另有本地客户端和权限条件。"],
  ];
  const paint = () => {
    const q = search.value.trim().toLowerCase(); const rows = formats.filter(row => row.join(" ").toLowerCase().includes(q));
    list.replaceChildren(...rows.map(([name, extensions, hint]) => el("article", { class: "format-row" }, el("strong", {}, name), formatTags(extensions.split(/\s*\/\s*/u)), note(hint))));
    if (!rows.length) list.append(note("没有匹配的格式说明。"));
  }; search.oninput = paint; paint();
  card(help, "格式能力", note(`媒体兼容组件${capability.compat ? "已就绪" : "未就绪"}。扩展名表示可尝试打开的入口，实际播放取决于编码、文件完整性和权限。`), search, list);
  const faq = card(help, "使用指南",
    el("div", { class: "option-row" },
      el("button", { class: "btn primary", onclick: () => startOnboarding() }, "重新查看新手引导")));
  faq.lastElementChild.classList.add("onboarding-replay-row");
  for (const [title, content] of [
    ["第一次使用", "先解压完整目录到可写位置，双击 Sonora.exe；从“导入音乐”添加文件或文件夹。需要双击文件用声屿打开时，到“更新与集成”注册并选择 Windows 默认应用。"],
    ["更新与迁移", "以后在原目录导入专用更新包，不需要重复注册。搬到另一台电脑时复制整个目录及 data；仅拷贝 EXE 不会带走个人资料。外部音乐也要一起搬移或重新定位。"],
    ["歌曲移动或改名", "保留原库后重新扫描新位置，或使用“失效修复”。内容指纹会尽量恢复原歌曲身份及收藏/歌单；不要先删除旧记录再导入。"],
    ["视频没有画面或声音", "请保留完整便携包中的 media 目录，检查视频音量、静音和音轨选择。视频会暂停音乐并接管声音；关闭视频后可返回音乐。损坏文件、DRM 或特殊编码仍可能无法播放。"],
    ["播放无声或设备切换", "在“播放”选择输出设备并重连，核对 Windows 音量、单声道和音效增强。无设备时会暂停，设备恢复后手动继续。"],
    ["歌词、封面与联网", "本地播放不联网；在线歌词和封面查询会发送歌名/歌手等查询信息。下载结果存入本地，重启后保留；随音频保存的旁车文件有助于迁移恢复。"],
    ["退出、托盘与快捷键", "“后台与快捷键”设置关闭行为；启用关闭到托盘后，点叉不会退出，可用托盘菜单真正退出。快捷键默认按你的保存配置生效。"],
  ]) faq.append(el("details", { class: "help-item" }, el("summary", {}, title), note(content)));
  card(help, "版权与第三方许可",
    note("Sonora 原创代码与界面采用 MIT 许可；第三方组件各自遵循原许可证。"),
    note("音乐、歌词、封面和视频的版权归原权利人所有。软件不提供这些内容的授权；导入、查询、解密或导出不改变原有权利。"),
    button("查看第三方声明", "third-party-notices", async () => {
      const response = await fetch("./THIRD-PARTY-NOTICES.md"); if (!response.ok) throw Error("第三方声明文件缺失，请使用完整便携包");
      openModal("第三方版权与许可", el("pre", { class: "legal-text" }, await response.text()));
    }), note("完整许可文本和组件清单位于 licenses、media 和 qkkdecrypt/licenses。FFmpeg 的完整对应源码及重建脚本随 media/FFmpeg-corresponding-source.zip 提供。"));
}
