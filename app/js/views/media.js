import { api, call, convertFileSrc } from "../api.js";
import { $, el, openModal, closeModal, toast, confirmDialog, fmtTime, showContextMenu, bindListSearch } from "../ui.js";
import { matches, sortTracks } from "../library-data.js";
import { captureListFocus, restoreListFocus } from "../list-state.js";
import { PICKER_ROW_HEIGHT, pickerSortSelect, coverArt } from "./track-picker.js";
import { toolSection } from "../tool-ui.js";
import { store } from "../store.js";
import { icon } from "../icons.js";
import { playVideo, setVideoQueue } from "../video-playback.js";
export { playVideo } from "../video-playback.js";

let videos = [], refreshSequence = 0, videoProgress = new Map(), query = "";
export const mediaView = {
  init() {
    bindListSearch($("#mv-search"), () => { query = $("#mv-search").value.trim().toLocaleLowerCase(); renderVideos(); });
    $("#mv-import-menu").onclick = event => { if (event.target.closest("button")) $("#mv-import-menu").hidePopover(); };
    $("#mv-add-files").onclick = async event => {
      const button=event.currentTarget;button.disabled=true;
      try {
        const paths=await call(api.pickVideoFiles);if(!paths.length)return;
        const report=await call(api.indexVideoFiles,[paths]);
        $("#mv-status").hidden=false;
        $("#mv-status").textContent=`添加 ${report.indexed} 个视频${report.errors.length?`，失败 ${report.errors.length} 个`:""}`;
        if(report.errors.length)openModal("添加视频报告",el("div",{},...report.errors.map(e=>el("p",{class:"path-error"},e))));
        await mediaView.refresh();
      }finally{button.disabled=false;}
    };
    document.addEventListener("video-history-changed",()=>{if(store.activeView==="mv")mediaView.refresh();});
    document.addEventListener("video-cover-changed",()=>{coverCache.clear();if(store.activeView==="mv")mediaView.refresh();});
    $("#mv-scan").onclick = async event => {
      const button = event.currentTarget; button.disabled = true;
      try {
        const folder = await call(api.pickFolder); if (!folder) return;
        $("#mv-status").hidden=false;
        $("#mv-status").textContent = "正在扫描视频…";
        const report = await call(api.scanVideos, [folder]); $("#mv-status").textContent = `扫描 ${report.scanned} 个，索引 ${report.indexed} 个${report.errors.length ? `，失败 ${report.errors.length} 个` : ""}`;
        if (report.errors.length) openModal("视频扫描报告", el("div", {}, ...report.errors.map(e => el("p", { class: "path-error" }, e))));
        await mediaView.refresh();
      } finally { button.disabled = false; }
    };
    $("#mv-refresh").onclick = () => mediaView.refresh();
  },
  async refresh() {
    const sequence = ++refreshSequence;
    const [result,history] = await Promise.all([call(api.getVideos),api.videoHistory()]); if (sequence !== refreshSequence) return; videos = result;
    videoProgress = new Map(history.map(row=>[row.id,row]));
    setVideoQueue(videos);
    renderVideos();
  },
};

function renderVideos() {
    const root = $("#mv-list");
    coverObserver?.disconnect(); coverJobs.length = 0;
    root.querySelectorAll("video").forEach(video => { video.removeAttribute("src"); video.load(); });
    const visible = videos.filter(video => `${video.title} ${video.track_ids.map(id => { const track = store.trackMap.get(id); return `${track?.title || ""} ${track?.artist || ""}`; }).join(" ")}`.toLocaleLowerCase().includes(query));
    $("#mv-count").textContent = query ? `${visible.length} / ${videos.length} 个视频` : `${videos.length} 个视频`;
    root.replaceChildren(...visible.map(video => el("article", { class: `mv-card${video.available ? "" : " unavailable"}` },
      videoCover(video),
      el("div", { class: "mv-card-heading" }, el("h3", { title: video.title }, video.title),
        el("button", { class: "icon-btn", "aria-label": `${video.title} 的更多操作`, title: "绑定、文件详情与移除", onclick: event => videoMenu(video, event) }, icon("more-horizontal"))),
      el("div", { class: "mv-card-meta", title: video.available ? video.track_ids.map(id => store.trackMap.get(id)?.title || "歌曲已移除").join("、") || "可从更多操作绑定歌曲" : "文件失效，绑定保留，重新扫描可恢复" }, icon(video.available ? "link" : "triangle-alert"), video.available ? video.track_ids.length ? `已绑定 ${video.track_ids.length} 首歌曲` : "尚未绑定歌曲" : "文件失效 · 可重新扫描"),
      videoProgress.has(video.id) ? videoProgressRow(videoProgress.get(video.id)) : null)));
    if (!visible.length) root.append(el("div", { class: "empty-state show" }, icon("clapperboard"), el("p", {}, query ? "没有匹配的视频" : "还没有 MV"), el("p", { class: "muted" }, query ? "试试视频名称、歌名或歌手。" : "添加视频或扫描文件夹，之后可绑定歌曲。临时打开的视频不会加入这里。")));
}
function videoProgressRow(progress) {
  return el("div", { class: "mv-card-progress" },
    el("progress", { max: Math.max(1, progress.duration_ms || 1), value: progress.completed ? progress.duration_ms || 1 : progress.position_ms || 0, "aria-label": "视频观看进度" }),
    el("span", {}, progress.completed ? "已看完" : `续播 ${fmtTime(progress.position_ms)}`));
}
function videoMenu(video, event) {
  const rect = event.currentTarget.getBoundingClientRect();
  showContextMenu(rect.right - 190, rect.bottom + 5, [
    { label: "播放视频", disabled: !video.available, action: () => playVideo(video.path, video.title, video.track_ids[0]) },
    { label: "绑定歌曲", disabled: !video.available, action: () => chooseSong(video) },
    { label: "查看绑定与文件", action: () => videoDetails(video) }, "-",
    { label: "移除视频索引", danger: true, action: () => confirmDialog("移除视频索引", "音乐、视频文件都保留，此视频的 MV 绑定会解除。", async () => { await call(api.forgetVideo, [video.id]); await mediaView.refresh(); }) },
  ]);
}
function videoDetails(video) {
  const progress = videoProgress.get(video.id);
  openModal(`MV 详情 · ${video.title}`, el("div", {},
    !video.available ? el("p", { class: "path-error" }, "视频文件失效，请重新扫描文件夹。") : null,
    toolSection("已绑定歌曲", el("div", { class: "mv-detail-bindings" }, ...video.track_ids.map(id => el("span", { class: "badge" }, store.trackMap.get(id)?.title || "歌曲已移除"))), !video.track_ids.length ? el("p", { class: "muted small" }, "尚未绑定歌曲") : null,
      el("button", { class: "btn", disabled: !video.available, onclick: () => chooseSong(video) }, icon("link"), "绑定歌曲")),
    toolSection("文件与观看记录", el("textarea", { class: "full-path", readonly: true, rows: 2, "aria-label": "视频文件路径" }, video.path),
      el("p", { class: "muted small" }, progress ? progress.completed ? "已播放完成" : `续播 ${fmtTime(progress.position_ms)} / ${fmtTime(progress.duration_ms)}` : "尚无播放记录"))));
}

function chooseSong(video) {
  // 与添加歌曲弹窗同一套选择器：排序记忆、封面行与虚拟滚动共用。
  const failedCovers = new Set();
  const bound = new Set(videos.flatMap(v => v.id === video.id ? [] : v.track_ids));
  let filtered = [], frame = 0, sort = "";
  const query = el("input", { type: "search", placeholder: "搜索歌曲、歌手、专辑", "aria-label": "搜索待绑定歌曲" });
  const sortSelect = pickerSortSelect(value => { sort = value; filter(); });
  sort = sortSelect.value;
  const count = el("span", { class: "muted" });
  const list = el("div", { class: "picker-list", tabindex: -1 });
  const bindTrack = track => {
    const old = videos.find(v => v.track_ids.includes(track.id));
    const bind = async () => { await call(api.bindMv, [track.id, video.id]); closeModal(); toast(`已为「${track.title}」绑定 MV`); await mediaView.refresh(); };
    if (old && old.id !== video.id) confirmDialog("替换 MV 绑定", `「${track.title}」已绑定「${old.title}」，替换为「${video.title}」？`, bind, "替换绑定"); else bind();
  };
  const renderRows = () => {
    const focused = captureListFocus(list);
    const scroll = list.scrollTop, start = Math.max(0, Math.floor(scroll / PICKER_ROW_HEIGHT) - 4),
      end = Math.min(filtered.length, start + Math.ceil(list.clientHeight / PICKER_ROW_HEIGHT) + 10);
    const spacer = n => el("div", { "aria-hidden": true, style: `height:${n * PICKER_ROW_HEIGHT}px` });
    list.replaceChildren(
      ...(start ? [spacer(start)] : []),
      ...filtered.slice(start, end).map((t, i) => el("button", { class: "picker-row", dataset: { id: t.id, index: start + i }, onclick: () => bindTrack(t) },
        coverArt(t, failedCovers),
        el("span", { class: "picker-name" }, el("span", { class: "picker-title", title: t.title }, t.title), el("span", { class: "picker-artist" }, t.artist || "未知歌手")),
        el("span", { class: "picker-album muted", title: t.album }, t.album || "未知专辑"),
        bound.has(t.id) ? el("span", { class: "badge" }, "已绑 MV") : null,
        el("span", { class: "picker-duration muted" }, fmtTime(t.duration_ms)))),
      ...(end < filtered.length ? [spacer(filtered.length - end)] : []),
    );
    list.scrollTop = scroll;
    if (!filtered.length) list.replaceChildren(el("p", { class: "lyrics-empty" }, "没有匹配歌曲，请先导入音乐。"));
    restoreListFocus(list, focused);
  };
  const filter = () => {
    filtered = sortTracks(store.tracks.filter(t => matches(t, query.value)), sort, { stats: store.stats });
    list.scrollTop = 0;
    renderRows();
    count.textContent = `${filtered.length} 首可绑定`;
  };
  bindListSearch(query, filter);
  list.addEventListener("scroll", () => {
    if (!frame) frame = requestAnimationFrame(() => { frame = 0; if (list.isConnected) renderRows(); });
  }, { passive: true });
  openModal(`为「${video.title}」绑定歌曲`, el("div", { class: "track-picker" }, query,
    el("div", { class: "picker-toolbar" }, count, sortSelect), list));
  filter();
  requestAnimationFrame(renderRows);
}

export async function chooseMv(track) {
  if (!track) return;
  videos = await call(api.getVideos);
  const current = videos.find(v => v.track_ids.includes(track.id));
  const body = el("div", {}, el("p", { class: "muted" }, current ? `当前绑定：${current.title}${current.available ? "" : "（文件失效）"}` : "这首歌曲还未绑定 MV"));
  if (current) body.append(el("div", { class: "modal-actions" },
    el("button", { class: "btn primary", disabled: !current.available, onclick: () => { setVideoQueue(videos); return playVideo(current.path, current.title, track.id, {syncFromAudio:true}); } }, "切换到 MV"),
    el("button", { class: "btn", onclick: async () => { await call(api.bindMv, [track.id, null]); closeModal(); toast("已解除 MV 绑定"); } }, "解除绑定")));
  const query = el("input", { type: "search", placeholder: "搜索视频索引", "aria-label": "搜索已扫描 MV" });
  const choices = el("div", { class: "playlist-picker" });
  const paint = () => { choices.replaceChildren(...videos.filter(v => v.title.toLocaleLowerCase().includes(query.value.toLocaleLowerCase())).map(v => {
    const thumb = el("span", { class: "mv-option-thumb", "aria-hidden": true }, icon("clapperboard"));
    if (v.available) api.videoThumbnail(v.path).then(cover => {
      if (cover && thumb.isConnected) thumb.replaceChildren(el("img", { src: convertFileSrc(cover), alt: "" }));
    }).catch(() => {});
    return el("button", { class: "btn", disabled: !v.available, onclick: async () => {
      const bind = async () => { await call(api.bindMv, [track.id, v.id]); closeModal(); toast(`已绑定「${v.title}」`); };
      if (current && current.id !== v.id) confirmDialog("替换 MV 绑定", `将「${current.title}」替换为「${v.title}」？`, bind, "替换绑定"); else await bind();
    } }, thumb, el("span", { class: "playlist-item-name" }, v.title),
      current?.id === v.id ? el("span", { class: "badge" }, "当前绑定") : null,
      v.available ? null : el("span", { class: "badge" }, "文件失效"));
  })); };
  bindListSearch(query, paint); paint(); body.append(query, choices);
  if (!videos.length) body.append(el("p", { class: "muted small" }, "请先进入左侧「MV」手动扫描视频文件夹。"));
  openModal(`MV · ${track.title}`, body);
}

let coverObserver, coverBusy = 0;
const coverJobs = [], coverCache = new Map();
function videoCover(video) {
  const node = el("button", { class: "mv-card-icon mv-card-cover", disabled: !video.available, "aria-label": `播放 ${video.title}`, onclick: () => playVideo(video.path, video.title, video.track_ids[0]) }, icon("clapperboard"), icon("play", "mv-play"));
  if (!video.available) return node;
  coverObserver ||= new IntersectionObserver(entries => { for (const entry of entries) if (entry.isIntersecting) { coverObserver.unobserve(entry.target); coverJobs.push(entry.target); drainCovers(); } });
  node.videoEntry = video; coverObserver.observe(node); return node;
}
async function drainCovers() {
  while (coverBusy < 3 && coverJobs.length) {
    const node = coverJobs.shift(); if (!node.isConnected) continue;
    const video = node.videoEntry, key = `${video.path}:${video.modified_ms}`; coverBusy++;
    (async () => {
      try {
        let cover = coverCache.get(key) || await api.videoThumbnail(video.path);
        // MKV 等格式系统缩略图与 WebView 首帧都拿不到；绑定歌曲封面作为兜底，
        // 与「最近播放」页保持一致，避免卡片只剩一块暗底。
        if (!cover) {
          const bound = (video.track_ids || []).map(id => store.trackMap?.get(id)).find(track => track?.cover_path);
          if (bound) cover = bound.cover_path;
        }
        if (!node.isConnected) return;
        if (cover) { coverCache.set(key, cover); node.replaceChildren(el("img", { src: convertFileSrc(cover), alt: `${video.title} 视频封面` }), icon("play", "mv-play")); }
        else {
          const path = await api.prepareVideo(video.path); if (!node.isConnected) return;
          const preview = el("video", { preload: "metadata", src: convertFileSrc(path), "aria-hidden": true }); preview.muted = true;
          preview.addEventListener("loadedmetadata", () => { if (Number.isFinite(preview.duration)) preview.currentTime = Math.min(1, preview.duration / 10); }, { once: true });
          node.replaceChildren(preview, icon("play", "mv-play"));
        }
      } catch { /* The indexed path and binding remain usable even without a thumbnail. */ }
      finally { coverBusy--; drainCovers(); }
    })();
  }
}
