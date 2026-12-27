import { api, call } from "../api.js";
import { $, el, toast, confirmDialog } from "../ui.js";
import { icon } from "../icons.js";
import { refreshLibrary } from "../main.js";
import { openRelocation } from "../relocation.js";
import { updateFolders } from "../settings-state.js";
import { store } from "../store.js";

// 失效行支持勾选后共用一次文件夹选择，逐条重定位。
const relocationSelection = new Set();

async function batchRelocateSelected() {
  const ids = [...relocationSelection];
  if (!ids.length) return;
  const folder = await call(api.pickFolder, ["repair-folder"]);
  if (!folder) return;
  let done = 0, failed = 0;
  for (const id of ids) {
    try { await call(api.relocateTrack, [id, folder], () => {}); done++; }
    catch { failed++; }
  }
  await updateFolders(folder);
  await refreshLibrary();
  await repairView.refresh();
  toast(`已重新定位 ${done} 首${failed ? `，失败 ${failed} 首` : ""}`, failed ? "error" : "info");
}

// 概览区统一成「指标条 + 注释条」，不再让统计数字裸奔在标题下方。
function paintSummary(id, text, metrics = []) {
  $(id).replaceChildren(
    ...(metrics.length ? [el("div", { class: "repair-metrics" }, ...metrics.map(([label, value, tone]) =>
      el("span", { class: `repair-metric${tone ? ` ${tone}` : ""}` }, el("strong", {}, String(value)), el("small", {}, label))))] : []),
    text ? el("div", { class: "card-note" }, icon("circle-help"), el("span", {}, text)) : null,
  );
}
const statusBadge = (text, tone = "", title = "") =>
  el("span", { class: `badge repair-status ${tone}`, title: title || null }, text);

export const repairView = {
  init() {
    $("#repair-refresh").onclick = () => repairView.refresh();
    $("#repair-start").onclick = async event => {
      const button = event.currentTarget; button.disabled = true;
      // F18 修复扫描与导入共用进度通道：页内轮询显示已处理量与当前文件
      const tick = async () => {
        const progress = await api.getScanProgress().catch(() => null);
        if (!progress?.active) return;
        if (progress.kind === "repair")
          paintSummary("#repair-summary", `正在扫描并匹配文件… ${progress.done}/${progress.total} · ${progress.current}`);
        else if (progress.cancelling)
          paintSummary("#repair-summary", "正在取消…");
      };
      const poller = setInterval(tick, 250);
      try {
        const folder = await call(api.pickFolder, ["repair-folder"]); if (!folder) return;
        paintSummary("#repair-summary", "正在扫描并匹配文件…");
        const report = await call(api.repairLibrary, [folder]);
        paintSummary("#repair-summary",
          report.cancelled ? "已取消：候选目录已扫描，但未应用任何修复。" : "扫描完成，结果见下方列表。",
          report.cancelled ? [] : [
            ["扫描文件", report.scanned], ["原失效", report.missing],
            ["已修复", report.matched, "good"], ["未匹配", report.failed, report.failed ? "bad" : ""],
            ...(report.errors.length ? [["扫描错误", report.errors.length, "bad"]] : []),
          ]);
        render(report.rows, report.errors); await refreshLibrary(); toast(report.cancelled ? "修复扫描已取消，未更改任何记录" : report.report_path ? `修复报告已保存：${report.report_path}` : "修复已执行，请查看报告中的保存错误", report.report_path || report.cancelled ? "info" : "error");
      } finally {
        clearInterval(poller);
        button.disabled = false;
      }
    };
    initTidy();
  },
  async refresh() { const rows = await call(api.getMissingTracks); paintSummary("#repair-summary", rows.length ? `发现 ${rows.length} 首失效歌曲，可重新扫描匹配或单曲定位。` : "仓库已检查完毕，当前没有失效歌曲。"); render(rows); },
};

function initTidy() {
  let pending = 0;
  const pollTidy = async () => {
    const progress = await api.getScanProgress().catch(() => null);
    if (!progress?.active || progress.kind !== "tidy") return;
    paintSummary("#tidy-summary", `正在整理… ${progress.done}/${progress.total} · ${progress.current}`);
  };
  const run = async execute => {
    $("#tidy-start").disabled = true;
    $("#tidy-execute").disabled = true;
    $("#tidy-cancel").disabled = !execute;
    const poller = setInterval(pollTidy, 250);
    try {
      paintSummary("#tidy-summary", execute ? "正在合并记录并清理文件…" : "正在生成整理报告…");
      const report = await call(api.tidyLibrary, [[], execute]);
      const actionable = report.rows.filter(row => ["merge", "quality", "source"].includes(row.kind) && row.status === "pending").length;
      pending = execute ? 0 : actionable;
      paintSummary("#tidy-summary",
        report.cancelled ? "已取消：本次未应用任何操作。" : execute ? "整理完成，结果见下方列表。" : "报告已生成，请核对下列操作后再执行。",
        report.cancelled ? [] : [
          ["音频", report.scanned], ["同曲组", report.groups],
          ...(report.fingerprints_computed ? [["新算声纹", report.fingerprints_computed]] : []),
          ["合并记录", report.merged_records, "good"],
          ["移入回收站", report.recycled_files + report.recycled_sources],
          ...(report.failed ? [["失败", report.failed, "bad"]] : []),
          ...(report.errors.length ? [["提示", report.errors.length]] : []),
        ]);
      renderTidy(report);
      $("#tidy-execute").disabled = execute || report.cancelled || pending === 0;
      if (execute) {
        await refreshLibrary();
        toast(report.cancelled ? "整理已取消" : `整理完成：合并 ${report.merged_records} 条 · 回收站 ${report.recycled_files + report.recycled_sources} 项`, "info");
      } else if (pending) {
        toast(`发现 ${pending} 项可整理操作，核对无误后点“执行”`, "info");
      }
    } finally {
      clearInterval(poller);
      $("#tidy-start").disabled = false;
      $("#tidy-cancel").disabled = true;
    }
  };
  $("#tidy-start").onclick = () => run(false);
  $("#tidy-execute").onclick = () => {
    if (!pending) return;
    confirmDialog("库整理", `将合并重复记录，并把 ${pending} 项冗余文件/加密源移入回收站（可恢复）。继续吗？`, () => run(true));
  };
  $("#tidy-cancel").onclick = () => { api.cancelScan().catch(() => {}); };
}

function renderTidy(report) {
  const kind = { merge: "字节相同副本", quality: "同曲不同音质", source: "已解密的加密源", dangling: "失效记录" };
  const status = { pending: "待执行", merged: "已并入", recycled: "已移入回收站", failed: "失败", skipped: "跳过", reported: "仅提示" };
  const root = $("#tidy-report");
  root.replaceChildren(...report.rows.map(row => el("article", { class: "repair-row" },
    el("div", { class: "repair-row-head" },
      statusBadge(status[row.status] || row.status, row.status === "failed" ? "bad" : row.status === "pending" ? "warn" : "good"),
      el("h3", {}, `${kind[row.kind] || row.kind} · ${row.title}`)),
    row.winner_path ? el("div", { class: "repair-path" }, el("span", { class: "muted small" }, "保留"), el("code", {}, row.winner_path), el("span", { class: "muted small" }, row.winner_quality)) : null,
    el("div", { class: "repair-path" }, el("span", { class: "muted small" }, row.kind === "dangling" ? "路径" : "清理"), el("code", {}, row.loser_path), row.loser_quality ? el("span", { class: "muted small" }, row.loser_quality) : null),
    row.reason ? el("div", { class: "card-note" }, icon("circle-help"), el("span", {}, row.reason)) : null)));
  if (!report.rows.length) root.append(el("div", { class: "empty-state show" }, el("p", {}, "没有可整理的重复内容"), el("p", { class: "muted" }, "每首歌只有一个版本时，这里不会列出任何操作。")));
  if (report.errors.length) root.append(el("details", {}, el("summary", {}, `整理提示（${report.errors.length}）`), ...report.errors.map(e => el("p", { class: "muted small" }, e))));
}
function render(rows, errors = []) {
  const root = $("#repair-report");
  relocationSelection.clear();
  root.classList.add("compact");
  const selectable = rows.filter(row => row.status !== "repaired");

  const selectAll = el("input", { type: "checkbox", "aria-label": "全选待定位歌曲" });
  const count = el("span", { class: "muted small" }, "已选 0 首");
  const batchButton = el("button", { class: "btn", disabled: true, onclick: batchRelocateSelected },
    icon("locate-fixed"), "批量重新定位");
  const syncBatch = () => {
    const chosen = selectable.filter(row => relocationSelection.has(row.id)).length;
    count.textContent = `已选 ${chosen} 首`;
    batchButton.disabled = chosen === 0;
    selectAll.checked = selectable.length > 0 && chosen === selectable.length;
    selectAll.indeterminate = chosen > 0 && chosen < selectable.length;
    root.querySelectorAll(".repair-select").forEach(box => {
      box.checked = relocationSelection.has(box.dataset.id);
    });
  };
  selectAll.onchange = () => {
    for (const row of selectable) {
      if (selectAll.checked) relocationSelection.add(row.id);
      else relocationSelection.delete(row.id);
    }
    syncBatch();
  };
  const toolbar = selectable.length ? el("div", { class: "repair-batch-bar" },
    el("label", { class: "repair-select-all" }, selectAll, "全选"), count, batchButton) : null;

  root.replaceChildren(...(toolbar ? [toolbar] : []), ...rows.map(row => {
    const pending = row.status !== "repaired";
    const select = el("input", { class: "repair-select", type: "checkbox", dataset: { id: row.id },
      "aria-label": `选择 ${row.title}`, disabled: !pending });
    select.onchange = () => {
      if (select.checked) relocationSelection.add(row.id);
      else relocationSelection.delete(row.id);
      syncBatch();
    };
    return el("article", { class: "repair-row repair-row-compact" },
      select,
      statusBadge(pending ? "待定位" : "已修复", pending ? "warn" : "good", pending ? row.reason || "未找到文件" : ""),
      el("span", { class: "repair-row-title", title: row.title }, row.title),
      el("code", { class: "repair-inline-path", title: row.original_path }, row.original_path),
      el("code", { class: "repair-inline-path", title: row.new_path || "—" }, row.new_path || "—"),
      pending ? el("button", { class: "btn compact", title: `重新定位 ${row.title}`,
        onclick: () => openRelocation(store.trackMap.get(row.id)) }, icon("locate-fixed"), "定位") : null);
  }));
  syncBatch();
  if (!rows.length) root.append(el("div", { class: "empty-state show" }, el("p", {}, "没有失效歌曲"), el("p", { class: "muted" }, "文件移动、重命名或删除后，可在此重新检查并批量修复。")));
  if (errors.length) root.append(el("details", {}, el("summary", {}, `扫描失败原因（${errors.length}）`), ...errors.map(e => el("p", { class: "path-error" }, e))));
}
