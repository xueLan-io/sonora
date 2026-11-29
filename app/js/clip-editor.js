import { api, convertFileSrc } from "./api.js";
import { store } from "./store.js";
import { el, openModal, fmtTime } from "./ui.js";
import { icon, setIcon } from "./icons.js";
import { clamp, clipRange, moveClipRange, clipView, parseClipTime, formatClipTime, waveformPeaks } from "./clip-selection.js";

export function openClipEditor(track) {
  if (!track) return;
  const extension = track.path.split(".").at(-1).toLowerCase();
  let duration = Math.max(1, track.duration_ms || 1), range = { a: 0, b: duration }, view = { from: 0, to: duration };
  const player = store.player || {};
  const initialLoop = player.track?.id === track.id && player.ab_loop?.[1] > player.ab_loop?.[0];
  if (initialLoop) range = clipRange(...player.ab_loop, duration);
  let head = player.track?.id === track.id ? clamp(player.position_ms || 0, 0, duration) : 0;
  let session, wave, closed = false, busy = false, exporting = false, playing = false, looping = false;
  let drag = null, previewSerial = 0, frame = 0, playStart = 0, resumable = false, report = null;
  let bounds = null, boundsError = null, boundsSerial = 0, boundsTimer, boundsJob = null, boundsPending = false;
  let restore = null, pausePromise = null;
  const history = [], audio = new Audio(), events = new AbortController();
  audio.preload = "auto";
  audio.volume = clamp(player.muted ? 0 : player.volume ?? .8, 0, 1);
  const button = (name, label, action, className = "clip-icon") => el("button", { type: "button", class: className, title: label, "aria-label": label, onclick: action }, icon(name));
  const notice = el("p", { class: "clip-notice", role: "status", hidden: true });
  const message = text => { if (closed) return; notice.textContent = text || ""; notice.hidden = !text; };
  const run = task => Promise.resolve().then(task).catch(error => { message(error?.message || String(error)); });
  const undoButton = button("undo-2", "撤销", () => { if (!history.length) return; stop(); range = history.pop(); changed(); });
  const zoomButton = button("scan-line", "放大选区", () => { const pad = Math.max(250, (range.b - range.a) * .12); view = clipView(range.a - pad, range.b + pad, duration); draw(); });
  const allButton = button("maximize-2", "查看整曲", () => { view = { from: 0, to: duration }; draw(); });
  const file = el("div", { class: "clip-file" }, el("strong", {}, track.title), el("span", {}, `${extension.toUpperCase()} · ${fmtTime(duration)}`));
  const ruler = el("div", { class: "clip-ruler", "aria-label": "时间尺" });
  const canvas = el("canvas", { class: "clip-canvas", "aria-hidden": true });
  const region = el("div", { class: "clip-region" });
  const playhead = el("div", { class: "clip-head" });
  const handleA = button("grip-vertical", "选区起点，左右键微调", null, "clip-handle");
  const handleB = button("grip-vertical", "选区终点，左右键微调", null, "clip-handle");
  const moveHandle = button("grip-vertical", "拖动移动选区", null, "clip-move");
  handleA.dataset.handle = "a"; handleB.dataset.handle = "b"; moveHandle.dataset.handle = "move";
  const waveArea = el("div", { class: "clip-wave", role: "group", "aria-label": "音频波形，拖动选择片段" }, region, canvas, playhead, handleA, handleB, moveHandle);
  const retry = el("button", { type: "button", class: "btn", hidden: true, onclick: () => run(load) }, "重试");
  const loading = el("div", { class: "clip-loading", role: "status" }, el("span", {}, "正在生成波形…"), retry);
  const wavebox = el("div", { class: "clip-wavebox" }, ruler, waveArea, loading);
  const field = key => {
    const id = `clip-${key}`, label = key === "a" ? "起点" : "终点";
    const input = el("input", { id, type: "text", value: formatClipTime(range[key]), spellcheck: false, "aria-label": `选区${label}时间` });
    const mark = button(key === "a" ? "arrow-right" : "arrow-left", `将播放位置设为${label}`, () => setBoundary(key, head), "clip-mark");
    return { input, node: el("div", { class: "clip-time" }, el("div", {}, el("label", { for: id }, label), mark), input) };
  };
  const startField = field("a"), endField = field("b"), fields = { a: startField.input, b: endField.input };
  const selected = el("output", { class: "clip-duration", "aria-live": "polite" });
  const position = el("span", { class: "clip-position" }, formatClipTime(head, 1));
  const playButton = button("play", "试听选区", () => run(togglePreview), "clip-play");
  const loopButton = button("repeat", "循环试听", () => { looping = !looping; audio.loop = looping; loopButton.setAttribute("aria-pressed", String(looping)); }, "clip-icon");
  loopButton.setAttribute("aria-pressed", "false");
  const listenStart = el("button", { type: "button", class: "clip-text", onclick: () => run(() => play(range.a, Math.min(range.b, range.a + 3000))) }, "听开头");
  const listenEnd = el("button", { type: "button", class: "clip-text", onclick: () => run(() => play(Math.max(range.a, range.b - 3000), range.b)) }, "听结尾");
  const exportButton = el("button", { type: "button", class: "clip-export", onclick: () => run(exportRange) }, icon("arrow-up-right"), "导出片段");
  const alignment = el("span", { class: "clip-alignment" });
  const details = el("details", { class: "clip-details", hidden: true }, el("summary", {}, alignment), el("div", { class: "clip-detail-body" }));
  const result = el("div", { class: "clip-result", hidden: true });
  const editor = el("div", { class: "clip-editor" },
    el("div", { class: "clip-header" }, file, el("div", { class: "clip-edit-tools" }, undoButton, zoomButton, allButton)),
    wavebox,
    el("div", { class: "clip-times" }, startField.node, selected, endField.node), details, notice,
    el("div", { class: "clip-footer" }, el("div", { class: "clip-transport" }, playButton, position, loopButton), el("div", { class: "clip-audition" }, listenStart, listenEnd), exportButton), result);

  const push = () => { history.push({ ...range }); if (history.length > 50) history.shift(); };
  function setBoundary(key, value) {
    if (!wave || exporting) return;
    push(); stop();
    range[key] = Math.round(key === "a" ? clamp(value, 0, range.b - 1) : clamp(value, range.a + 1, duration));
    changed();
  }
  function changed() { bounds = null; boundsError = null; Object.values(fields).forEach(input => input.removeAttribute("aria-invalid")); result.hidden = true; message(""); paint(); scheduleBounds(); }
  function paint() {
    if (closed) return;
    for (const key of ["a", "b"]) if (document.activeElement !== fields[key]) fields[key].value = formatClipTime(range[key]);
    const text = `${((range.b - range.a) / 1000).toFixed(1)} 秒`;
    if (selected.textContent !== text) selected.textContent = text;
    undoButton.disabled = !history.length || exporting;
    [zoomButton, allButton, playButton, loopButton, listenStart, listenEnd, exportButton, ...Object.values(fields)].forEach(node => { node.disabled = !wave || exporting; });
    exportButton.disabled ||= Object.values(fields).some(input => input.getAttribute("aria-invalid") === "true");
    exportButton.textContent = exporting ? "正在导出…" : "";
    if (!exporting) exportButton.append(icon("arrow-up-right"), "导出片段");
    const percent = value => clamp((value - view.from) / (view.to - view.from) * 100, 0, 100);
    const a = percent(range.a), b = percent(range.b);
    region.style.left = `${a}%`; region.style.width = `${b - a}%`;
    handleA.style.left = `${a}%`; handleB.style.left = `${b}%`; moveHandle.style.left = `${(a + b) / 2}%`;
    moveHandle.hidden = !wave || b - a < 8;
    handleA.hidden = !wave || range.a < view.from || range.a > view.to;
    handleB.hidden = !wave || range.b < view.from || range.b > view.to;
    region.hidden = !wave;
    paintHead(); drawWave();
  }
  function paintHead() {
    position.textContent = formatClipTime(head, 1);
    playhead.hidden = !wave || head < view.from || head > view.to;
    playhead.style.left = `${clamp((head - view.from) / (view.to - view.from) * 100, 0, 100)}%`;
  }
  function drawWave() {
    if (!wave || closed) return;
    const width = waveArea.clientWidth, height = waveArea.clientHeight;
    if (!width || !height) return;
    const ratio = Math.min(2, devicePixelRatio || 1);
    canvas.width = Math.round(width * ratio); canvas.height = Math.round(height * ratio);
    const ctx = canvas.getContext("2d");
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    ctx.fillStyle = getComputedStyle(canvas).color;
    const peaks = waveformPeaks(wave, view.from, view.to, Math.ceil(width / 3));
    for (let i = 0; i < peaks.length; i++) {
      const t = view.from + (view.to - view.from) * i / peaks.length;
      ctx.globalAlpha = t >= range.a && t <= range.b ? .85 : .28;
      const h = Math.max(1, peaks[i] * (height - 16));
      ctx.fillRect(i * 3, (height - h) / 2, 1.5, h);
    }
  }
  function draw() {
    const count = waveArea.clientWidth < 380 ? 3 : 5;
    ruler.replaceChildren(...Array.from({ length: count }, (_, i) => el("span", {}, formatClipTime(view.from + (view.to - view.from) * i / (count - 1), 0))));
    paint();
  }
  function stop(reset = true) {
    previewSerial++; playing = false; busy = false; audio.pause(); cancelAnimationFrame(frame); frame = 0;
    if (reset) { resumable = false; audio.removeAttribute("src"); audio.load(); }
    setIcon(playButton, "play"); playButton.setAttribute("aria-label", "试听选区"); playButton.title = "试听选区";
  }
  function startClock() {
    playing = true; busy = false; resumable = true;
    setIcon(playButton, "pause"); playButton.setAttribute("aria-label", "暂停试听"); playButton.title = "暂停试听";
    const tick = () => { if (!playing || closed) return; head = playStart + audio.currentTime * 1000; paintHead(); frame = requestAnimationFrame(tick); }; tick();
  }
  async function togglePreview() {
    if (busy) { stop(); return; }
    if (playing) { stop(false); return; }
    if (resumable && !audio.ended) {
      const serial = previewSerial;
      try {
        await pauseMain();
        if (closed || serial !== previewSerial) return;
        await audio.play();
        if (!closed && serial === previewSerial) startClock();
      } catch (error) { if (serial === previewSerial) { stop(); throw error; } }
    } else await play(range.a, range.b);
  }
  async function pauseMain() {
    if (pausePromise) return pausePromise;
    pausePromise = (async () => {
      const current = await api.getPlayerState();
      if (!closed && current.playing) {
        restore = { id: current.track?.id, position: current.position_ms, speed: current.speed };
        await api.pause();
      }
      if (!closed && session) await api.playbackAction("owner-on", [], `试听:${session}`);
    })().finally(() => { pausePromise = null; });
    return pausePromise;
  }
  async function play(from, to, output = false) {
    if (!wave || !session || closed || exporting) return;
    stop(); const serial = previewSerial; busy = true;
    setIcon(playButton, "square"); playButton.setAttribute("aria-label", "取消试听");
    try {
      await pauseMain();
      if (closed || serial !== previewSerial) return;
      if (!output && from === range.a && to === range.b) {
        await updateBounds();
        if (boundsError) throw boundsError;
        if (bounds) { from = Math.max(0, bounds.actual_start_ms); to = Math.min(duration, bounds.actual_end_ms); }
      }
      const path = await api.previewClip(session, Math.floor(from), Math.ceil(to), output);
      if (closed || serial !== previewSerial) return;
      audio.src = convertFileSrc(path); audio.loop = looping;
      playStart = output ? report.actual_start_ms : from;
      await audio.play();
      if (closed) { audio.pause(); return; }
      if (serial !== previewSerial) return;
      message(""); startClock();
    } catch (error) { if (serial === previewSerial) { stop(); throw error; } }
  }
  audio.addEventListener("ended", () => { head = playStart + audio.currentTime * 1000; stop(); paintHead(); });
  audio.addEventListener("error", () => { if (audio.error && audio.getAttribute("src") && !closed) { stop(); message("无法试听此片段，请重试"); } });
  audio.addEventListener("timeupdate", () => { if (playing) { head = playStart + audio.currentTime * 1000; paintHead(); } });

  function scheduleBounds() { clearTimeout(boundsTimer); boundsSerial++; details.hidden = true; boundsPending = true; boundsTimer = setTimeout(() => run(updateBounds), 350); }
  async function updateBounds() {
    clearTimeout(boundsTimer);
    if (boundsJob) { await boundsJob; return updateBounds(); }
    if (!wave || closed || !session || !boundsPending) return;
    boundsPending = false;
    const serial = boundsSerial, a = range.a, b = range.b;
    boundsJob = (async () => {
      try {
        const response = await api.clipBounds(session, a, b);
        if (closed || serial !== boundsSerial) return;
        bounds = response; boundsError = null;
        const moved = Math.abs(response.actual_start_ms - a) >= 1 || Math.abs(response.actual_end_ms - b) >= 1;
        details.hidden = !moved && !response.warnings?.length;
        alignment.textContent = moved ? `实际 ${formatClipTime(response.actual_start_ms)} – ${formatClipTime(response.actual_end_ms)}` : "格式说明";
        details.querySelector(".clip-detail-body").replaceChildren(...(response.warnings || []).map(text => el("p", {}, text)));
      } catch (error) { if (!closed && serial === boundsSerial) { boundsError = error; message(error?.message || String(error)); } }
      finally { boundsJob = null; }
    })();
    await boundsJob;
    if (boundsPending && !closed) return updateBounds();
  }
  async function exportRange() {
    if (!wave || exporting || Object.values(fields).some(input => input.getAttribute("aria-invalid") === "true")) return;
    stop(); exporting = true; paint();
    try {
      await updateBounds(); if (boundsError) throw boundsError;
      const nextReport = await api.clipAudio(track.id, range.a, range.b, session);
      if (closed || !nextReport) return;
      report = nextReport;
      const name = report.output.split(/[\\/]/u).at(-1);
      const preview = el("button", { type: "button", class: "clip-text", onclick: () => run(() => play(0, Math.ceil(report.duration_ms), true)) }, icon("play"), "试听");
      const reveal = button("folder-search", "打开所在目录", () => run(() => api.reveal(report.output)));
      const extra = el("details", { class: "clip-output-details" }, el("summary", {}, "导出详情"),
        el("p", {}, `实际 ${formatClipTime(report.actual_start_ms)} – ${formatClipTime(report.actual_end_ms)}`),
        el("p", {}, report.verification), ...(report.warnings || []).map(text => el("p", {}, text)),
        el("textarea", { class: "full-path", readonly: true, rows: 2, "aria-label": "剪辑输出路径" }, report.output));
      result.replaceChildren(el("div", { class: "clip-result-row" }, icon("file-audio"), el("div", { class: "clip-result-name", title: report.output }, el("span", {}, name), el("small", {}, `${(report.duration_ms / 1000).toFixed(1)} 秒 · ${report.format.toUpperCase()}`)), preview, reveal), extra);
      result.hidden = false; message("");
    } finally { exporting = false; paint(); }
  }
  const timeAt = event => clamp(view.from + (event.clientX - waveArea.getBoundingClientRect().left) / waveArea.clientWidth * (view.to - view.from), 0, duration);
  waveArea.addEventListener("pointerdown", event => {
    if (!wave || exporting || event.button !== 0) return;
    event.preventDefault(); stop();
    const key = event.target.closest("[data-handle]")?.dataset.handle;
    drag = { key, x: event.clientX, t: timeAt(event), range: { ...range }, moved: false, pointer: event.pointerId };
    waveArea.setPointerCapture(event.pointerId);
    if (!key) { head = drag.t; paintHead(); }
  });
  waveArea.addEventListener("pointermove", event => {
    if (!drag || event.pointerId !== drag.pointer) return;
    const t = timeAt(event);
    if (Math.abs(event.clientX - drag.x) < 2 && !drag.moved) return;
    if (!drag.moved) { push(); drag.moved = true; }
    if (drag.key === "a") range.a = Math.round(clamp(t, 0, range.b - 1));
    else if (drag.key === "b") range.b = Math.round(clamp(t, range.a + 1, duration));
    else if (drag.key === "move") range = moveClipRange(drag.range, t - drag.t, duration);
    else range = clipRange(drag.t, t, duration);
    paint();
  });
  const finishDrag = () => { if (drag?.moved) changed(); drag = null; };
  waveArea.addEventListener("pointerup", finishDrag); waveArea.addEventListener("pointercancel", finishDrag);
  [handleA, handleB].forEach((handle, i) => handle.addEventListener("keydown", event => {
    if (!["ArrowLeft", "ArrowRight"].includes(event.key)) return;
    event.preventDefault(); setBoundary(i ? "b" : "a", range[i ? "b" : "a"] + (event.key === "ArrowRight" ? 1 : -1) * (event.shiftKey ? 1000 : 100));
  }));
  moveHandle.addEventListener("keydown", event => {
    if (!["ArrowLeft", "ArrowRight"].includes(event.key) || !wave || exporting) return;
    event.preventDefault(); push(); stop(); range = moveClipRange(range, (event.key === "ArrowRight" ? 1 : -1) * (event.shiftKey ? 1000 : 100), duration); changed();
  });
  Object.entries(fields).forEach(([key, input]) => {
    const commit = () => {
      const value = parseClipTime(input.value);
      if (value === null || value < 0 || value > duration || (key === "a" ? value >= range.b : value <= range.a)) {
        input.setAttribute("aria-invalid", "true"); message("请填写有效时间，终点须晚于起点"); paint(); return;
      }
      input.removeAttribute("aria-invalid"); if (value !== range[key]) { push(); stop(); range[key] = value; changed(); } else { message(""); paint(); }
      input.value = formatClipTime(range[key]);
    };
    input.addEventListener("change", commit);
    input.addEventListener("keydown", event => { if (event.key === "Enter") { event.preventDefault(); commit(); } });
  });
  waveArea.addEventListener("wheel", event => {
    if (!wave || exporting) return;
    event.preventDefault();
    if (event.ctrlKey || event.metaKey) {
      const anchor = timeAt(event), scale = event.deltaY > 0 ? 1.35 : 1 / 1.35;
      view = clipView(anchor - (anchor - view.from) * scale, anchor + (view.to - anchor) * scale, duration);
    } else {
      const shift = (event.deltaX || event.deltaY) / 500 * (view.to - view.from); view = clipView(view.from + shift, view.to + shift, duration);
    }
    draw();
  }, { passive: false });
  editor.addEventListener("keydown", event => {
    if (event.target.matches("input,textarea,select") || !wave || exporting) return;
    if (event.code === "Space") { event.preventDefault(); run(togglePreview); }
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "z") { event.preventDefault(); undoButton.click(); }
    if (event.key.toLowerCase() === "i") { event.preventDefault(); setBoundary("a", head); }
    if (event.key.toLowerCase() === "o") { event.preventDefault(); setBoundary("b", head); }
  });
  const observer = new ResizeObserver(draw);
  async function load() {
    if (closed) return;
    retry.hidden = true; loading.hidden = false; loading.firstElementChild.textContent = "正在生成波形…";
    try {
      if (!session) {
        const opened = await api.openClipSession(track.id);
        if (closed) { await api.closeClipSession(opened); return; }
        session = opened;
      }
      const loaded = await api.loadClipWaveform(session);
      if (closed) return;
      wave = loaded; duration = Math.max(1, Math.ceil(wave.duration_ms));
      range = initialLoop ? clipRange(range.a, Math.min(range.b, duration), duration) : { a: 0, b: duration };
      view = { from: 0, to: duration }; head = clamp(head, 0, duration);
      loading.hidden = true; message(""); draw(); scheduleBounds();
    } catch (error) {
      if (closed) return;
      loading.firstElementChild.textContent = error?.message || String(error); retry.hidden = false;
    }
  }
  function cleanup() {
    closed = true; stop(); events.abort(); observer.disconnect(); clearTimeout(boundsTimer);
    audio.removeAttribute("src"); audio.load();
    if (session) api.closeClipSession(session).catch(() => {});
    Promise.resolve(pausePromise).then(async () => {
      if (session) await api.playbackAction("owner-off", [], `试听:${session}`);
      if (!restore) return;
      const current = await api.getPlayerState();
      if (!current.playing && current.track?.id === restore.id && Math.abs(current.position_ms - restore.position) < 750 && current.speed === restore.speed) await api.resume();
    }).catch(() => {});
  }
  if (!openModal("剪取片段", editor, { onClose: cleanup, isBusy: () => exporting })) { cleanup(); return; }
  observer.observe(waveArea);
  document.addEventListener("theme-changed", draw, { signal: events.signal });
  document.addEventListener("visibilitychange", () => { if (!document.hidden && playing) { head = playStart + audio.currentTime * 1000; paintHead(); } }, { signal: events.signal });
  window.addEventListener("pagehide", cleanup, { once: true, signal: events.signal });
  paint(); run(load);
}
