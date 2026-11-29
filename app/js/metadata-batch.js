import { api } from "./api.js";
import { $, el, openModal, closeModal, toast } from "./ui.js";
import { toolSection, toolNote } from "./tool-ui.js";
import { trackById, pluginsUsable } from "./store.js";
import { refreshLibrary } from "./main.js";
import { openLyricsDownload } from "./lyrics-download.js";
import { openCoverEditor } from "./covers.js";

const labels = { saved: "已保存", skipped: "已有，保留", review: "需手动核对", failed: "失败", cancelled: "已取消", pending: "等待", running: "查询中" };
let taskTimer, taskActive = false;
function updateTaskEntry(p) {
  const entry = $("#metadata-batch-report");
  if (!entry) return;
  entry.hidden = !p?.active;
  taskActive = !!p?.active;
  entry.textContent = p?.active ? `补全中 ${p.done || 0}/${p.rows?.length || 0}` : "补全任务";
  entry.title = "查看正在进行的歌词或封面补全";
}
export function initMetadataTasks() {
  $("#metadata-batch-history").onclick = () => openMetadataBatch();
  const pollTask = async () => {
    clearTimeout(taskTimer);
    try { const p = await api.metadataBatchProgress(); updateTaskEntry(p); if (p.active) taskTimer = setTimeout(pollTask, 1800); }
    catch { if (taskActive) taskTimer = setTimeout(pollTask, 3000); }
  };
  document.addEventListener("metadata-task-started", pollTask);
  pollTask();
  window.addEventListener("pagehide", () => clearTimeout(taskTimer), { once: true });
}

export function openMetadataBatch(ids = [], kind = "lyrics") {
  let alive = true, timer, progress, requestBusy = false, lastSignature = "", refreshed = "", started = !ids.length, revision = 0;
  const summary = el("p", { role: "status", class: "small" });
  const bar = el("progress", { value: 0, max: 1, "aria-label": "补全进度" });
  const results = el("div", { class: "metadata-results" });
  const start = el("button", { class: "btn primary", hidden: !ids.length }, `开始补全 ${ids.length} 首`);
  const cancel = el("button", { class: "btn", hidden: true }, "取消任务");
  const retry = el("button", { class: "btn", hidden: true }, "重试未完成项");
  const close = el("button", { class: "btn", onclick: () => closeModal() }, "关闭（后台继续）");
  const embed = el("input", { type: "checkbox" });
  const embedOption = el("label", { class: "metadata-embed small" }, embed, el("span", {}, kind === "lyrics"
    ? "优先使用本地同名歌词并内嵌到音频标签；缺失时在线搜索下载后同样内嵌"
    : "优先使用本地同名或约定命名的封面并内嵌到音频标签；缺失时在线搜索下载后同样内嵌"));
  // 插件停用/缺席时明确告知：本地来源照常，在线来源不可用并逐项记入结果
  const pluginsNotice = pluginsUsable() ? null : el("p", { class: "muted small", role: "status" },
    "扩展插件未启用（设置 → 插件管理）：本地来源照常工作，在线来源不可用，相关曲目会在结果中逐项标注。");
  const body = el("div", { class: "metadata-workbench" },
    toolSection("任务进度", summary, bar, embedOption, pluginsNotice, el("div", { class: "modal-actions" }, start, cancel, retry, close)),
    results,
    toolNote("匹配方式与来源", el("p", {}, "自动保存要求歌名、歌手、时长及版本匹配；不确定的结果请手动核对。关闭窗口后任务继续，取消会停止后续请求。"),
      el("p", {}, kind === "lyrics"
        ? "歌词来源：本地同名 LRC（含语言后缀）→ LRCLIB / 网易云；封面来源：本地同名或 cover/folder/front 图片 → Apple Music（日本、中国、美国）/ 网易云。"
        : "封面来源：本地同名或 cover/folder/front 图片 → Apple Music（日本、中国、美国）/ 网易云。")));
  function render(p) {
    progress = p;
    if ("active" in p) updateTaskEntry(p);
    results.hidden = !p.rows?.length;
    bar.hidden = !p.id;
    cancel.hidden = !p.active; cancel.disabled = p.cancelling;
    cancel.textContent = p.cancelling ? "正在取消，等待当前请求结束…" : "取消任务";
    start.disabled = p.active;
    retry.hidden = p.active || !p.rows?.some(r => ["failed", "cancelled", "review"].includes(r.status));
    close.textContent = p.active ? "关闭（后台继续）" : "关闭";
    const counts = Object.entries(labels).map(([key, label]) => [label, p.rows?.filter(r => r.status === key).length || 0]).filter(([, n]) => n);
    summary.textContent = p.id ? `${p.kind === "lyrics" ? "歌词" : "封面"} · ${p.current || "准备中"} · ${p.done}/${p.rows.length} · ${counts.map(([label, n]) => `${label} ${n}`).join(" / ")}${p.warning ? `；${p.warning}` : ""}` : ids.length ? `已选择 ${ids.length} 首，准备${kind === "lyrics" ? "下载歌词" : "补全封面"}` : "还没有补全任务。请在音乐库批量选择歌曲后开始。";
    bar.max = p.rows?.length || 1; bar.value = p.done || 0;
    const signature = JSON.stringify([p.active, p.rows]);
    if (signature !== lastSignature) {
      lastSignature = signature;
      results.replaceChildren(...(p.rows || []).map(row => {
        const action = el("button", { class: "btn", hidden: p.active || !["review", "failed", "cancelled"].includes(row.status), onclick: () => {
          const track = trackById(row.id);
          if (!track) return toast("歌曲已不在音乐库中", "error");
          closeModal({ force: true });
          if (p.kind === "lyrics") openLyricsDownload(track); else openCoverEditor(track);
        } }, "手动核对");
        return el("article", { class: "metadata-row" }, el("strong", {}, row.title), el("span", { class: "small muted" }, labels[row.status] || row.status), el("p", { class: "small muted" }, row.message), action);
      }));
    }
    if (p.id && !p.active && refreshed !== p.id) { refreshed = p.id; refreshLibrary().catch(e => toast(String(e), "error")); }
  }
  async function poll() {
    if (!alive) return;
    const serial = revision;
    try {
      const p = await api.metadataBatchProgress();
      if (!alive) return;
      if (serial === revision && !requestBusy) render(!started && !p.active ? { rows: [] } : p);
    } catch (e) { if (alive) summary.textContent = `读取进度失败：${e.message || e}`; }
    if (alive) timer = setTimeout(poll, 1000);
  }
  async function begin(chosen, type) {
    if (requestBusy) return;
    requestBusy = true; revision++; start.disabled = true; retry.disabled = true;
    try { const p = await api.startMetadataBatch(chosen, type, embed.checked); document.dispatchEvent(new CustomEvent("metadata-task-started")); if (alive) { started = true; start.hidden = true; render(p); } }
    catch (e) { if (alive) summary.textContent = `启动失败：${e.message || e}`; }
    finally { requestBusy = false; start.disabled = Boolean(progress?.active); retry.disabled = false; }
  }
  start.onclick = () => begin(ids, kind);
  retry.onclick = () => begin(progress.rows.filter(r => ["failed", "cancelled", "review"].includes(r.status)).map(r => r.id), progress.kind);
  cancel.onclick = async () => { try { await api.cancelMetadataBatch(progress.id); if (alive) render(await api.metadataBatchProgress()); } catch (e) { if (alive) summary.textContent = String(e); } };
  const opened = openModal(ids.length ? `批量${kind === "lyrics" ? "下载歌词" : "补全封面"}` : "补全任务与上次结果", body, { isBusy: () => requestBusy, onClose: () => { alive = false; clearTimeout(timer); } });
  if (opened) { render({ rows: [] }); poll(); }
}
