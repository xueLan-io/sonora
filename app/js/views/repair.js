import { api, call } from "../api.js";
import { $, el, toast, confirmDialog } from "../ui.js";
import { refreshLibrary } from "../main.js";
import { openRelocation } from "../relocation.js";
import { store } from "../store.js";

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
          $("#repair-summary").textContent = `正在扫描并匹配文件… ${progress.done}/${progress.total} · ${progress.current}`;
        else if (progress.cancelling)
          $("#repair-summary").textContent = "正在取消…";
      };
      const poller = setInterval(tick, 250);
      try {
        const folder = await call(api.pickFolder); if (!folder) return;
        $("#repair-summary").textContent = "正在扫描并匹配文件…";
        const report = await call(api.repairLibrary, [folder]);
        $("#repair-summary").textContent = report.cancelled
          ? `已取消：候选目录共 ${report.scanned} 个文件，未应用任何修复`
          : `扫描总数 ${report.scanned} · 原失效 ${report.missing} · 匹配修复 ${report.matched} · 匹配失败 ${report.failed}${report.errors.length ? ` · 扫描错误 ${report.errors.length}` : ""}`;
        render(report.rows, report.errors); await refreshLibrary(); toast(report.cancelled ? "修复扫描已取消，未更改任何记录" : report.report_path ? `修复报告已保存：${report.report_path}` : "修复已执行，请查看报告中的保存错误", report.report_path || report.cancelled ? "info" : "error");
      } finally {
        clearInterval(poller);
        button.disabled = false;
      }
    };
    initTidy();
  },
  async refresh() { const rows = await call(api.getMissingTracks); $("#repair-summary").textContent = ""; render(rows); },
};

function initTidy() {
  let pending = 0;
  const pollTidy = async () => {
    const progress = await api.getScanProgress().catch(() => null);
    if (!progress?.active || progress.kind !== "tidy") return;
    $("#tidy-summary").textContent = `正在整理… ${progress.done}/${progress.total} · ${progress.current}`;
  };
  const run = async execute => {
    $("#tidy-start").disabled = true;
    $("#tidy-execute").disabled = true;
    $("#tidy-cancel").disabled = !execute;
    const poller = setInterval(pollTidy, 250);
    try {
      $("#tidy-summary").textContent = execute ? "正在合并记录并清理文件…" : "正在生成整理报告…";
      const report = await call(api.tidyLibrary, [[], execute]);
      const actionable = report.rows.filter(row => ["merge", "quality", "source"].includes(row.kind) && row.status === "pending").length;
      pending = execute ? 0 : actionable;
      $("#tidy-summary").textContent = report.cancelled
        ? "已取消：本次未应用任何操作"
        : `范围内音频 ${report.scanned} · 同曲组 ${report.groups} · 已合并记录 ${report.merged_records} · 回收站文件 ${report.recycled_files} · 加密源 ${report.recycled_sources}${report.failed ? ` · 失败 ${report.failed}` : ""}${report.errors.length ? ` · 错误 ${report.errors.length}` : ""}`;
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
    el("h3", {}, `${kind[row.kind] || row.kind} · ${row.title}`),
    row.winner_path ? el("div", { class: "repair-path" }, el("span", { class: "muted small" }, "保留"), el("code", {}, row.winner_path), el("span", { class: "muted small" }, row.winner_quality)) : null,
    el("div", { class: "repair-path" }, el("span", { class: "muted small" }, row.kind === "dangling" ? "路径" : "清理"), el("code", {}, row.loser_path), row.loser_quality ? el("span", { class: "muted small" }, row.loser_quality) : null),
    el("p", { class: row.status === "failed" ? "path-error" : "muted small" }, `${status[row.status] || row.status}${row.reason ? "：" + row.reason : ""}`))));
  if (!report.rows.length) root.append(el("div", { class: "empty-state show" }, el("p", {}, "没有可整理的重复内容"), el("p", { class: "muted" }, "每首歌只有一个版本时，这里不会列出任何操作。")));
  if (report.errors.length) root.append(el("details", {}, el("summary", {}, `整理提示（${report.errors.length}）`), ...report.errors.map(e => el("p", { class: "muted small" }, e))));
}
function render(rows, errors = []) {
  const root = $("#repair-report");
  root.replaceChildren(...rows.map(row => el("article", { class: "repair-row" },
    el("h3", {}, row.title),
    el("div", { class: "repair-path" }, el("span", { class: "muted small" }, "原路径"), el("code", {}, row.original_path)),
    el("div", { class: "repair-path" }, el("span", { class: "muted small" }, "新路径"), el("code", {}, row.new_path || "—")),
    el("p", { class: row.status === "repaired" ? "muted small" : "path-error" }, row.status === "repaired" ? "已修复" : row.reason || "未找到文件"),
    row.status !== "repaired" ? el("button", { class: "btn", onclick: () => openRelocation(store.trackMap.get(row.id)) }, "单曲重新定位") : null)));
  if (!rows.length) root.append(el("div", { class: "empty-state show" }, el("p", {}, "没有失效歌曲"), el("p", { class: "muted" }, "文件移动、重命名或删除后，可在此重新检查并批量修复。")));
  if (errors.length) root.append(el("details", {}, el("summary", {}, `扫描失败原因（${errors.length}）`), ...errors.map(e => el("p", { class: "path-error" }, e))));
}
