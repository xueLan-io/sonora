import { api } from "./api.js";
import { $, el, toast, openModal } from "./ui.js";
import { refreshLibrary } from "./main.js";
import { toolSection, toolNote, formatTags } from "./tool-ui.js";
import { icon } from "./icons.js";

export function isEncryptedPath(path) {
  return /\.(mflac|mgg|mmp4|kwm|kgm|kgma|kgg|vpr|ncm|kgm\.flac|vpr\.flac)$/iu.test(path);
}
const listeners = new Set();
let snapshot = null, timer = null, polling = false, refreshed = "";
const message = error => typeof error === "string" ? error : error?.message || String(error);
const displayPath = path => path?.startsWith("\\\\?\\UNC\\") ? "\\\\" + path.slice(8)
  : path?.startsWith("\\\\?\\") ? path.slice(4) : path;
async function poll() {
  if (polling) return;
  polling = true;
  clearTimeout(timer); timer = null;
  try {
    const previous = snapshot;
    snapshot = await api.getDecryptProgress();
    for (const listener of listeners) listener(snapshot);
    if (snapshot.id && !snapshot.active && refreshed !== snapshot.id) {
      refreshed = snapshot.id;
      if (snapshot.auto_import) await refreshLibrary();
      if (previous?.active && !listeners.size) toast(snapshot.current);
    }
  } catch (error) {
    for (const listener of listeners) listener(null, message(error));
  } finally {
    polling = false;
    if (listeners.size || snapshot?.active) timer = setTimeout(poll, 750);
  }
}

export async function openDecrypt(initialPaths = []) {
  let info;
  try { info = await api.decryptInfo(); } catch (error) { toast(message(error), "error"); return; }
  let paths = [...new Set(initialPaths)], busy = false, choosing = false, page = 0, failedOnly = false, lastRows = "";
  const fileList = el("div", { class: "decrypt-selection muted small" });
  const output = el("input", { id: "decrypt-output", value: info.output_dir, readonly: true });
  const autoImport = el("input", { id: "decrypt-import", type: "checkbox", checked: true });
  const summary = el("p", { class: "decrypt-summary", role: "status", "aria-live": "polite" }, "选择文件或文件夹开始解密");
  const progress = el("progress", { max: 1, value: 0, "aria-label": "解密进度" });
  const current = el("p", { class: "muted small decrypt-current" });
  const errorText = el("p", { class: "decrypt-error", role: "alert" });
  const rows = el("div", { class: "decrypt-results" });
  const pagination = el("span", { class: "muted small" });
  const selectionTitle = el("span", { class: "muted small" }, "未选择文件");
  const updateSelection = () => {
    selectionTitle.textContent = paths.length ? `已选择 ${paths.length} 项` : "未选择文件";
    clear.hidden = !paths.length;
    fileList.replaceChildren(...paths.map(path => el("div", { class: "selected-file", title: displayPath(path) }, icon("file-audio"),
      el("span", {}, el("strong", {}, displayPath(path).split(/[\\/]/u).at(-1)), el("small", {}, displayPath(path))))));
    if (!paths.length) fileList.replaceChildren(icon("file-plus-2"), el("strong", {}, "添加你要转换的音乐"), el("span", {}, "选择文件，或选择文件夹批量查找"));
    start.disabled = busy || choosing || !paths.length || !info.available;
  };
  const choose = async fn => {
    if (busy || choosing) return;
    choosing = true; updateSelection();
    try { const values = await fn(); paths = [...new Set([...paths, ...values])]; updateSelection(); }
    catch (error) { toast(message(error), "error"); }
    finally { choosing = false; updateSelection(); }
  };
  const files = el("button", { class: "btn", onclick: () => choose(api.pickEncryptedFiles) }, "选择文件");
  const folder = el("button", { class: "btn", onclick: () => choose(async () => { const p = await api.pickFolder("decrypt-folder"); return p ? [p] : []; }) }, "选择文件夹");
  const clear = el("button", { class: "btn", onclick: () => { paths = []; updateSelection(); } }, "清空选择");
  const modeSource = el("input", { type: "radio", name: "decrypt-output-mode", checked: true, onchange: () => updateModeUi() });
  const modeFixed = el("input", { type: "radio", name: "decrypt-output-mode", onchange: () => updateModeUi() });
  const outputNote = el("p", { class: "muted small" });
  const updateModeUi = () => {
    const fixed = modeFixed.checked;
    output.disabled = !fixed;
    destination.disabled = !fixed;
    outputNote.textContent = fixed
      ? "歌曲集中保存到指定文件夹；加密原文件会备份到该目录的“源文件”子文件夹。已有文件不会覆盖。"
      : "解密产物直接保存到每首歌所在的文件夹，与本机的音乐文件放在一起；已有文件不会覆盖。";
  };
  const destination = el("button", { class: "btn", onclick: async () => {
    if (busy || choosing || !modeFixed.checked) return;
    choosing = true; updateSelection();
    try { const path = await api.pickFolder("decrypt-output"); if (path) output.value = path; }
    catch (error) { toast(message(error), "error"); }
    finally { choosing = false; updateSelection(); }
  } }, "更改文件夹");
  const start = el("button", { class: "btn primary", id: "decrypt-start", onclick: async () => {
    if (busy || choosing || !paths.length) return;
    busy = true; updateSelection();
    try {
      await api.startDecrypt(paths, modeFixed.checked ? output.value : "", autoImport.checked);
      page = 0; failedOnly = false; filter.checked = false; lastRows = "";
      await poll();
    } catch (error) { busy = false; updateSelection(); toast(message(error), "error"); }
  } }, "开始解密");
  const cancel = el("button", { class: "btn", id: "decrypt-cancel", disabled: true, onclick: async () => {
    cancel.disabled = true;
    try { await api.cancelDecrypt(); await poll(); }
    catch (error) { toast(message(error), "error"); cancel.disabled = false; }
  } }, "取消任务");
  const retry = el("button", { class: "btn", disabled: true, onclick: () => {
    paths = snapshot.rows.filter(row => ["failed", "cancelled"].includes(row.status)).map(row => row.source);
    updateSelection(); start.click();
  } }, "重试失败与取消项");
  const reveal = el("button", { class: "btn", onclick: async () => {
    const target = snapshot?.output_mode === "source"
      ? snapshot.rows.filter(row => row.status === "done" && row.output).at(-1)?.output
      : (snapshot?.output_dir || output.value);
    if (!target) { toast("完成后才能打开产物所在文件夹"); return; }
    try { await api.reveal(target); } catch (error) { toast(message(error), "error"); }
  } }, "打开输出位置");
  const report = el("button", { class: "btn", disabled: true, onclick: async () => {
    try { await api.reveal(snapshot.report_path); } catch (error) { toast(message(error), "error"); }
  } }, "查看完整报告");
  const filter = el("input", { type: "checkbox", onchange: () => { failedOnly = filter.checked; page = 0; lastRows = ""; render(snapshot); } });
  const previous = el("button", { class: "btn", onclick: () => { page--; lastRows = ""; render(snapshot); } }, "上一页");
  const next = el("button", { class: "btn", onclick: () => { page++; lastRows = ""; render(snapshot); } }, "下一页");
  const resultPanel = toolSection("处理结果", summary, progress, current, errorText,
    el("div", { class: "decrypt-toolbar" }, reveal, report, el("label", { class: "decrypt-checkbox" }, filter, "只看未完成项")),
    rows, el("div", { class: "decrypt-toolbar pagination" }, previous, pagination, next));
  resultPanel.hidden = true;
  const body = el("div", { class: "decrypt-workbench" },
    el("div", { class: "decrypt-formats" }, ...[["QQ 音乐", ["MFLAC", "MGG", "MMP4"]], ["酷我", ["KWM"]], ["酷狗", ["KGM", "KGMA", "VPR", "KGG"]], ["网易云", ["NCM"]]].map(([name, formats]) => el("div", { class: "decrypt-platform" }, el("strong", {}, name), formatTags(formats)))),
    !info.available ? el("p", { class: "decrypt-error" }, "未找到解密后台，请使用包含 qkkdecrypt 文件夹的完整便携包。") : null,
    el("div", { class: "decrypt-io" }, toolSection("选择音乐", el("div", { class: "tool-section-heading" }, selectionTitle, el("div", { class: "decrypt-toolbar" }, files, folder, clear)), fileList),
    toolSection("保存到",
      el("label", { class: "decrypt-checkbox" }, modeSource, "跟随源文件所在文件夹（推荐）"),
      el("label", { class: "decrypt-checkbox" }, modeFixed, "保存到指定文件夹"),
      el("div", { class: "decrypt-output" }, output, destination),
      el("label", { class: "decrypt-checkbox" }, autoImport, "完成后自动加入音乐库"), outputNote)),
    toolNote("使用条件与文件保护", el("p", {}, "QQ / 酷我需要对应客户端运行并登录；KGG 可能需要本机酷狗缓存。仅处理你有权访问的本地文件。"), el("p", {}, "输出目录已有同名文件时不会覆盖：内容一致直接复用，不一致另存新文件名。")),
    el("div", { class: "tool-submit" }, el("span", { class: "muted small" }, "关闭窗口后继续处理"), cancel, retry, start), resultPanel);
  function render(value, error) {
    if (!body.isConnected) return;
    if (error) { errorText.textContent = `读取任务失败：${error}`; return; }
    if (!value) return;
    busy = value.active;
    resultPanel.hidden = !value.id;
    cancel.hidden = !busy;
    retry.hidden = busy || !value.rows.some(row => ["failed", "cancelled"].includes(row.status));
    for (const button of [files, folder, clear, destination]) button.disabled = busy || choosing;
    for (const radio of [modeSource, modeFixed]) radio.disabled = busy;
    autoImport.disabled = busy;
    updateSelection();
    cancel.disabled = !busy || value.cancelling;
    cancel.textContent = value.cancelling ? "正在取消…" : "取消任务";
    retry.disabled = busy || !value.rows.some(row => ["failed", "cancelled"].includes(row.status));
    report.disabled = !value.report_path;
    if (value.id) {
      const completed = value.rows.filter(row => row.status === "done"), failed = value.rows.filter(row => row.status === "failed").length;
      summary.textContent = `已处理 ${value.done} / ${value.total} · 成功 ${completed.length} · 失败 ${failed} · 已入库 ${completed.filter(row => row.imported).length}`;
      progress.max = Math.max(1, value.total); progress.value = value.done;
      current.textContent = displayPath(value.current);
      if (busy) { if (value.output_mode !== "source") output.value = displayPath(value.output_dir); autoImport.checked = value.auto_import; }
    }
    errorText.textContent = value.error || "";
    const visible = value.rows.filter(row => !failedOnly || row.status !== "done");
    page = Math.max(0, Math.min(page, Math.ceil(visible.length / 50) - 1));
    const listed = visible.slice(page * 50, (page + 1) * 50), key = JSON.stringify(listed);
    if (key !== lastRows) {
      lastRows = key;
      const status = { queued: "等待", working: "处理中", done: "完成", failed: "失败", cancelled: "已取消" };
      rows.replaceChildren(...listed.map(row => el("div", { class: `decrypt-row ${row.status}` },
        el("strong", {}, `${status[row.status] || row.status} · ${row.platform}${row.reused ? " · 复用结果" : ""}${row.imported ? " · 已入库" : ""}`),
        el("div", { class: "small", title: displayPath(row.source) }, displayPath(row.source)),
        row.error ? el("div", { class: "small decrypt-error" }, row.error) : null,
        row.output ? el("div", { class: "muted small", title: displayPath(row.output) }, displayPath(row.output)) : null)));
    }
    pagination.textContent = visible.length ? `${page + 1} / ${Math.ceil(visible.length / 50)} 页` : "暂无结果";
    previous.disabled = page <= 0; next.disabled = (page + 1) * 50 >= visible.length;
  }
  updateSelection();
  updateModeUi();
  if (!openModal("音乐解密", body, { onClose: () => { listeners.delete(render); } })) return;
  listeners.add(render);
  if (snapshot) render(snapshot);
  await poll();
}
