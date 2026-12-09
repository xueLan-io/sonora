import { api } from "./api.js";
import { $, el, toast, openModal, closeModal, confirmDialog } from "./ui.js";
import { store } from "./store.js";
import { formatTags } from "./tool-ui.js";
import { startOnboarding } from "./onboarding.js";
import { startWhatsNew } from "./whats-new.js";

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

// 退出更新时先盖一层遮罩：命令一返回进程就开始收尾，没有遮罩看起来就是“点了没反应”。
let exitMask = null;
function showUpdateExitMask() {
  if (!exitMask) {
    exitMask = el("div", { class: "update-exit-mask", role: "alertdialog", "aria-modal": "true", "aria-label": "正在退出并更新" },
      el("div", { class: "update-exit-card glass" },
        el("strong", {}, "正在退出，请勿重新打开"),
        el("p", { class: "muted small" }, "马上会出现更新窗口；程序替换完成后会自动打开新版，资料与缓存都会保留。")));
    document.body.append(exitMask);
  }
  exitMask.hidden = false;
  $("#app").inert = true;
}
function hideUpdateExitMask() {
  if (exitMask) exitMask.hidden = true;
  $("#app").inert = false;
}
/** 让遮罩先画出来再发退出命令；失败时收起遮罩，不把界面留在“正在退出”上。 */
async function installWithMask() {
  showUpdateExitMask();
  await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
  try {
    await api.installLocalUpdate();
  } catch (error) {
    hideUpdateExitMask();
    throw error;
  }
}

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
  const install = button("重启并更新", "install-local-update", () => confirmDialog("重启并更新", "播放器将退出，备份当前资料并在原目录更新程序，完成后重新打开。请先结束导入、标签编辑、解密或视频转换。", installWithMask, "退出并更新"));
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
  // ---- 存储与恢复：资料包 ----
  const packageStatus = el("p", { class: "small", id: "package-status", role: "status" }, "正在统计资料体积…");
  const packageTable = el("div", { class: "package-table", id: "package-table", role: "table", "aria-label": "资料体积明细" });
  const coreToggle = el("input", { type: "checkbox", checked: true, disabled: true });
  const sceneToggle = el("input", { type: "checkbox", id: "package-scenes", checked: true, onchange: () => updateEstimate() });
  const decryptToggle = el("input", { type: "checkbox", id: "package-decrypted", checked: true, onchange: () => updateEstimate() });
  const sceneLabel = el("span", {}, "包含场景壁纸解包结果");
  const decryptLabel = el("span", {}, "包含解密后的音频副本");
  const packageToggles = el("div", { class: "package-toggles" },
    el("label", { title: "曲库、统计、歌词、封面、设置与背景始终包含" }, coreToggle, "核心资料（必选）"),
    el("label", {}, sceneToggle, sceneLabel),
    el("label", {}, decryptToggle, decryptLabel));
  const packageEstimate = el("p", { class: "small", id: "package-estimate" }, "正在估算体积…");
  const exportButton = el("button", { class: "btn primary", id: "package-export" }, "导出资料包");
  const importButton = el("button", { class: "btn", id: "package-import" }, "从资料包恢复");
  const openButton = el("button", { class: "btn", id: "package-open-dir" }, "打开数据目录");
  const cancelButton = el("button", { class: "btn", id: "package-cancel", hidden: true }, "取消");
  const progressBar = el("progress", { max: 1, value: 0, "aria-label": "资料包进度" });
  const progressText = el("span", { class: "muted small", id: "package-progress-text" });
  const packageProgress = el("div", { class: "package-progress", id: "package-progress", hidden: true }, progressBar, progressText);
  const packageResult = el("div", { class: "small package-result", id: "package-result", role: "status" });
  const restartText = el("span", { class: "small", id: "package-restart-text" });
  const restartRow = el("div", { class: "option-row", id: "package-restart", hidden: true },
    restartText, el("button", { class: "btn primary", id: "package-exit", onclick: () => api.exitApp() }, "退出声屿"));
  const lastRestore = el("p", { class: "small muted", id: "package-last-restore" });
  const totalRow = el("div", { class: "package-row total" }, el("span", {}, "合计（按当前开关）"), el("span", {}, ""), el("span", {}, ""));
  let packageInfo = null, packageBusy = false, pollTimer = null, hasScenes = false, hasDecrypted = false;

  const formatBytes = bytes => {
    if (!Number.isFinite(bytes) || bytes <= 0) return "0 MB";
    if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
    if (bytes >= 100 * 1024 ** 2) return `${Math.round(bytes / 1024 ** 2)} MB`;
    if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
    return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  };
  const fileName = path => String(path || "").split(/[\\/]/u).filter(Boolean).pop() || "";
  const LABELS = {
    decrypted: "解密后的音频副本", scenes: "场景壁纸解包结果", covers: "封面", lyrics: "歌词",
    backgrounds: "背景图片", mounts: "网络挂载", "library.redb": "曲库（redb）",
    "library.stats.sqlite": "统计（sqlite）", "decrypt-reports": "解密报告", "tidy-reports": "整理报告",
    "video-covers": "视频封面", "clip-previews": "剪辑预览", "decrypt-work": "解密临时目录",
    "metadata-batch-last.json": "批量补全记录"
  };
  const labelOf = name => LABELS[name] || `data/${name}`;
  const bucket = name => (packageInfo?.rows || []).find(row => !row.excluded && row.name.toLowerCase() === name);
  const scenesBytes = () => Math.max(0, (packageInfo?.estimates?.with_scenes || 0) - (packageInfo?.estimates?.core || 0));
  const decryptedBytes = () => Math.max(0, (packageInfo?.estimates?.with_decrypted || 0) - (packageInfo?.estimates?.core || 0));
  const selectedBytes = () => {
    if (!packageInfo) return 0;
    return packageInfo.estimates.core
      + (sceneToggle.checked ? scenesBytes() : 0)
      + (decryptToggle.checked ? decryptedBytes() : 0);
  };
  const selectedFiles = () => {
    if (!packageInfo) return 0;
    return Math.max(0, packageInfo.total_files
      - (sceneToggle.checked ? 0 : (bucket("scenes")?.files || 0))
      - (decryptToggle.checked ? 0 : (bucket("decrypted")?.files || 0)));
  };
  const selectedSeconds = () => {
    if (!packageInfo) return 0;
    const s = packageInfo.estimate_seconds || {};
    if (sceneToggle.checked && decryptToggle.checked) return s.all || 0;
    if (sceneToggle.checked) return s.with_scenes || 0;
    if (decryptToggle.checked) return s.with_decrypted || 0;
    return s.core || 0;
  };
  const updateEstimate = () => {
    if (!packageInfo) return;
    const seconds = selectedSeconds();
    totalRow.children[1].textContent = `${selectedFiles()} 个`;
    totalRow.children[2].textContent = formatBytes(selectedBytes());
    packageEstimate.textContent = `预计 ${formatBytes(selectedBytes())} · ${seconds <= 1 ? "不到 1 秒" : `约 ${seconds} 秒`}`;
  };
  const setBusy = busy => {
    packageBusy = busy;
    exportButton.disabled = busy;
    importButton.disabled = busy;
    openButton.disabled = busy;
    sceneToggle.disabled = busy || !hasScenes;
    decryptToggle.disabled = busy || !hasDecrypted;
  };
  const PHASES = { scan: "统计文件", manifest: "写入清单", write: "写入", hash: "计算校验值", verify: "校验", extract: "解包", finalize: "收尾" };
  const paintProgress = progress => {
    if (!progress || (!progress.active && !progress.result && !progress.error)) {
      packageProgress.hidden = true; cancelButton.hidden = true; return;
    }
    packageProgress.hidden = false;
    const ratio = progress.total ? progress.done / progress.total
      : progress.bytes_total ? progress.bytes_done / progress.bytes_total : 0;
    progressBar.value = progress.active ? Math.max(0.02, Math.min(1, ratio)) : 1;
    const action = progress.kind === "import" ? "恢复" : "导出";
    if (!progress.active) progressText.textContent = progress.error ? `${action}未完成` : `${action}完成`;
    else {
      const current = progress.current ? ` · ${fileName(progress.current)}` : "";
      progressText.textContent = `${action}${PHASES[progress.phase] || "处理中"}${current}${progress.total ? ` · ${progress.done}/${progress.total}` : ""}${progress.cancelling ? " · 正在取消…" : ""}`;
    }
    cancelButton.hidden = !progress.active;
    cancelButton.disabled = Boolean(progress.cancelling);
  };
  const stopPoll = () => { if (pollTimer) { clearInterval(pollTimer); pollTimer = null; } };
  const poll = async () => {
    try {
      const progress = await api.dataPackageProgress();
      paintProgress(progress);
      if (!progress.active) stopPoll();
    } catch { stopPoll(); }
  };
  const startPoll = () => {
    stopPoll();
    packageProgress.hidden = false;
    cancelButton.hidden = false;
    cancelButton.disabled = false;
    pollTimer = setInterval(poll, 500);
    poll();
  };
  const renderPackage = info => {
    const rows = (info.rows || []).filter(row => !row.excluded);
    const sceneRow = rows.find(row => row.name.toLowerCase() === "scenes");
    const decryptRow = rows.find(row => row.name.toLowerCase() === "decrypted");
    hasScenes = Boolean(sceneRow?.bytes);
    hasDecrypted = Boolean(decryptRow?.bytes);
    if (!hasScenes) sceneToggle.checked = false;
    if (!hasDecrypted) decryptToggle.checked = false;
    sceneLabel.textContent = `包含场景壁纸解包结果（${formatBytes(sceneRow?.bytes || 0)}）`;
    decryptLabel.textContent = `包含解密后的音频副本（${formatBytes(decryptRow?.bytes || 0)}）`;
    sceneToggle.disabled = packageBusy || !hasScenes;
    decryptToggle.disabled = packageBusy || !hasDecrypted;
    packageTable.replaceChildren(
      el("div", { class: "package-row head" }, el("span", {}, "项目"), el("span", {}, "文件"), el("span", {}, "体积")),
      ...rows.map(row => el("div", { class: "package-row" },
        el("span", { title: `data/${row.name}` }, labelOf(row.name)),
        el("span", {}, `${row.files} 个`),
        el("span", {}, formatBytes(row.bytes)))),
      totalRow);
    updateEstimate();
    packageStatus.textContent = rows.length ? `data 里共 ${info.total_files} 个文件，${formatBytes(info.total_bytes)}；data/webview 与统计库的临时文件不参与打包。` : "data 目前是空的，导出的资料包只含清单与目录结构。";
    restartRow.hidden = !info.pending;
    if (info.pending) {
      restartText.textContent = `资料包已校验并暂存（${info.pending.files} 个文件 · ${formatBytes(info.pending.bytes)}）。重启后旧数据会保留为 ${info.pending.before}。`;
      packageStatus.textContent = "恢复已就绪，退出声屿后重新打开即完成替换。";
    }
    lastRestore.textContent = info.last_restore
      ? (info.last_restore.ok
        ? `上次恢复：${info.last_restore.at} 完成${info.last_restore.before ? `，旧数据保留为 ${fileName(info.last_restore.before)}` : ""}${info.last_restore.relocated ? `，重写 ${info.last_restore.relocated} 处路径` : ""}。`
        : `上次恢复未完成：${info.last_restore.error}`)
      : "";
  };
  const loadInfo = async () => {
    const info = await api.dataPackageInfo();
    packageInfo = info;
    renderPackage(info);
    return info;
  };
  const runJob = async work => {
    packageResult.replaceChildren();
    setBusy(true);
    startPoll();
    try { await work(); }
    catch (error) { if (!error?.reported) toast(errorText(error), "error"); }
    finally {
      setBusy(false);
      stopPoll();
      await poll();
      await loadInfo().catch(error => { packageStatus.textContent = `无法读取资料体积：${errorText(error)}`; });
    }
  };
  exportButton.onclick = () => runJob(async () => {
    const result = await api.exportDataPackage({ includeScenes: sceneToggle.checked, includeDecrypted: decryptToggle.checked });
    if (!result || result.cancelled) { packageStatus.textContent = "已取消导出，没有生成资料包。"; return; }
    packageStatus.textContent = "资料包已导出";
    const seconds = ((result.elapsed_ms || 0) / 1000).toFixed(1);
    packageResult.replaceChildren(
      el("span", {}, `已导出 ${result.files} 个文件 · ${formatBytes(result.bytes)} · ${fileName(result.path)} · ${seconds} 秒`),
      el("br"),
      el("span", { class: "package-hash", title: "同目录另有同名 .sha256 校验文件" }, `SHA-256 ${result.sha256}`));
    toast("资料包已导出");
  });
  const runImport = () => runJob(async () => {
    const result = await api.importDataPackage();
    if (!result || result.cancelled) { packageStatus.textContent = "已取消恢复，现有数据没有改动。"; return; }
    restartRow.hidden = false;
    restartText.textContent = `已校验并暂存 ${result.files} 个文件 · ${formatBytes(result.bytes)}。退出声屿后重新打开即完成替换；旧数据会保留为 ${result.before}。`;
    packageStatus.textContent = "恢复已就绪，等待重启";
    toast("资料包已就绪，重启后生效");
  });
  importButton.onclick = () => confirmDialog("从资料包恢复",
    "将用资料包里的资料替换当前 data。旧数据会保留为 data.before-restore-<时间>，确认无误后可手动删除。恢复完成后需要重启声屿才会生效。",
    () => { runImport(); }, "选择资料包");
  openButton.onclick = () => api.openDataDir().catch(error => toast(errorText(error), "error"));
  cancelButton.onclick = () => {
    cancelButton.disabled = true;
    api.cancelDataPackage().catch(() => {});
  };
  // 统一缓存清理：先列出体积与条目，勾选 + 二次确认后才执行，全部走回收站。
  const openCacheCleanup = async () => {
    let report;
    try { report = await api.cacheReport(); }
    catch (error) { toast(`无法读取缓存体积：${errorText(error)}`, "error"); return; }
    const picked = new Set();
    const confirmBox = el("input", { type: "checkbox", id: "cache-clean-ack" });
    const cleanButton = el("button", { class: "btn danger primary", disabled: true }, "清理选中项");
    const sync = () => {
      const selected = report.items.filter(item => picked.has(item.id));
      const bytes = selected.reduce((sum, item) => sum + (item.removableBytes || 0), 0);
      const files = selected.reduce((sum, item) => sum + (item.removableFiles || 0), 0);
      cleanButton.disabled = !confirmBox.checked || !selected.length;
      cleanButton.textContent = selected.length
        ? `清理 ${selected.length} 项（${files} 个文件 · ${formatBytes(bytes)}）`
        : "清理选中项";
    };
    const row = item => {
      const empty = !item.removableFiles;
      const box = el("input", {
        type: "checkbox",
        checked: item.defaultChecked && !empty,
        disabled: empty,
        onchange: event => {
          if (event.currentTarget.checked) picked.add(item.id); else picked.delete(item.id);
          sync();
        },
      });
      if (box.checked) picked.add(item.id);
      const size = el("span", { class: "cache-clean-size" },
        `${item.files} 个 · ${formatBytes(item.bytes)}`,
        item.removableFiles !== item.files
          ? el("em", {}, empty ? "没有可清理的旧文件" : `可清理 ${item.removableFiles} 个 · ${formatBytes(item.removableBytes)}`)
          : null);
      return el("label", { class: `cache-clean-row${item.sensitive ? " is-sensitive" : ""}${empty ? " is-empty" : ""}` },
        box,
        el("span", { class: "cache-clean-label" }, el("strong", {}, item.label), el("small", {}, item.note)),
        size);
    };
    confirmBox.onchange = sync;
    const body = el("div", { class: "cache-clean" },
      el("p", { class: "muted small" }, report.items.length ? "下面都是可以从原始文件重建的缓存。选中后清理，不会改动曲库、统计、歌单、设置，也不碰你的音乐文件。" : "暂无可清理的缓存。"),
      el("div", { class: "cache-clean-warning", role: "alert" },
        el("strong", {}, "清理后无法自动恢复"),
        el("p", {}, report.trashNote),
        el("p", {}, "歌词版本需要重新搜索下载；场景壁纸要重新导入源包解包；解密产物如果删掉，只能回到原始加密文件重新解密。")),
      el("div", { class: "cache-clean-list" }, ...report.items.map(row)),
      el("label", { class: "cache-clean-ack" }, confirmBox,
        el("span", {}, "我知道这些内容会被删除，并且确认不再需要（上面的红色提示已读）")),
      el("div", { class: "modal-actions" },
        el("button", { class: "btn", onclick: () => closeModal() }, "取消"),
        cleanButton));
    cleanButton.onclick = async () => {
      const ids = [...picked];
      if (!ids.length || !confirmBox.checked) return;
      cleanButton.disabled = true;
      confirmBox.disabled = true;
      let result;
      try { result = await api.cleanCache(ids); }
      catch (error) { toast(`清理失败：${errorText(error)}`, "error"); cleanButton.disabled = false; confirmBox.disabled = false; return; }
      closeModal({ force: true });
      const failed = result.items.filter(item => !item.ok);
      if (result.files) toast(`已清理 ${result.files} 个文件 · ${formatBytes(result.bytes)}（已移入回收站）`, "info", 5000);
      else if (!failed.length) toast("没有需要清理的文件", "info");
      for (const item of failed) toast(`${item.label}未清理：${item.error}`, "error", 6000);
      loadInfo().catch(() => {});
      document.dispatchEvent(new CustomEvent("cache-cleaned", { detail: result }));
    };
    openModal("清理缓存", body);
    sync();
  };
  const cache = card(integration, "存储与恢复",
    note("data 保存个人资料；.sonora-backups 保存本地更新前的资料和旧程序。原音乐文件保留在你选择的位置。"),
    packageStatus, packageTable, packageToggles, packageEstimate,
    el("div", { class: "option-row" }, exportButton, importButton, openButton, cancelButton),
    packageProgress, packageResult, restartRow, lastRestore,
    el("div", { class: "option-row" },
      button("清理缓存…", "open-cache-cleanup", openCacheCleanup),
      button("清理视频兼容缓存", "clear-video-cache", () => {
        if (store.videoPlayback) { toast("请先关闭当前视频，再清理缓存", "error"); return; }
        confirmDialog("清理视频兼容缓存", "只删除兼容播放产生的视频缓存。原视频、音乐、封面和歌词保留；下次兼容播放时会重新转换。", async () => { await api.clearVideoCache(); toast("视频兼容缓存已清理"); });
      })),
    note("「清理缓存」列出所有可重建的缓存体积（封面、歌词版本、场景解包、解密工作区等），勾选并确认后才执行；文件进回收站，不会直接删除。"));
  // 逐目录统计要遍历整份 data（可能上 GB），等用户真的打开这一页再算。
  $("#settings-tab-integration")?.addEventListener("click", () => {
    if (!packageBusy) loadInfo().catch(error => { packageStatus.textContent = `无法读取资料体积：${errorText(error)}`; });
  });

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
    ["常见音频", "MP3 / MP2 / MP1 / FLAC / WAV / AIFF / AAC / M4A（含 ALAC）/ OGG Vorbis / CAF", "直接就能放。"],
    ["扩展音频", "APE / WMA / WavPack（WV）/ Musepack（MPC）/ TTA / TAK / Opus / Speex（SPX）/ M4B / AC3 / EAC3 / DTS / AMR / AU / SND / RA / MKA", capability.compat ? "兼容组件已就位，认得住这些格式。" : "缺兼容组件，换完整便携包就有了。"],
    ["DSD", "DSF / DFF", "转成 PCM 播放；DST 压缩的 DFF 暂时放不了。"],
    ["视频容器", (capability.video || []).map(v => v.toUpperCase()).join(" / "), "由随包视频内核直接播放。拖入或双击临时播放，MV 页添加文件或扫描后入库；两种方式都会保存续播位置。"],
    ["视频编码", "H.264 / HEVC（H.265）/ AV1 / VP8 / VP9 / MPEG-2 / MPEG-4 / WMV / VC-1 / RealVideo", "多音轨和外挂字幕都能切。画面最高 1080p，光盘菜单和 HDR 还没做。"],
    ["视频字幕", "内嵌字幕 / SRT / ASS", "字幕菜单可调整大小、颜色。入库 MV 优先内嵌字幕，无内嵌时读取歌曲与该 MV 关联的外挂字幕；歌曲 LRC 不会套用到 MV。"],
    ["歌词", "LRC / YRC / 已解密 QRC / TTML / 内嵌歌词", "支持双语与真实逐字；无逐字时间时可按行或模拟逐字显示。在线搜索需要网络，保存后的歌词可以离线使用。"],
    ["标签写入", "以现有标签编辑器和文件容器支持为准", "写不了会报错，原文件不会被动过。"],
    ["无重编码剪辑", "WAV PCM / 浮点、MP3 Layer III、原生 FLAC、AAC-LC ADTS", "直接裁出新的文件，不重编码。M4A / MP4、HE-AAC、DST 暂不支持。"],
    ["内容与声道限制", "DRM / 损坏文件 / 多声道 / 加密音乐", "不碰 DRM。音乐按单声道/双声道输出，超过两声道的会拒播；音乐解密走本地客户端。"],
  ];
  const paint = () => {
    const q = search.value.trim().toLowerCase(); const rows = formats.filter(row => row.join(" ").toLowerCase().includes(q));
    list.replaceChildren(...rows.map(([name, extensions, hint]) => el("article", { class: "format-row" }, el("strong", {}, name), formatTags(extensions.split(/\s*\/\s*/u)), note(hint))));
    if (!rows.length) list.append(note("没有匹配的格式说明。"));
  }; search.oninput = paint; paint();
  card(help, "格式能力", note(`兼容组件${capability.compat ? "已就位" : "缺失"}。下面列出的都能试着打开。`), search, list);
  const faq = card(help, "使用指南",
    el("div", { class: "option-row" },
      el("button", { class: "btn primary", onclick: () => startWhatsNew() }, "查看本版更新"),
      el("button", { class: "btn", onclick: () => startOnboarding() }, "重看新手引导")));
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
    }), note("完整许可文本和组件清单位于 licenses、media 和 qkkdecrypt/licenses。FFmpeg 与 libmpv 的完整对应源码及重建脚本随同版本发行附件提供，见 media/SOURCES-EXTERNAL.md。"));
}
