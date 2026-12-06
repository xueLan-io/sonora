import { api, convertFileSrc } from "./api.js";
import { $, el, fmtTime, fmtSize } from "./ui.js";
import { icon } from "./icons.js";
import { store } from "./store.js";
import { playVideo, setVideoQueue } from "./video-playback.js";

const PAGE_SIZE = 12;
const coverCache = new Map();
const coverQueue = [];
let coverBusy = 0, serial = 0, entries = [], page = 0;

const visible = () => store.activeView === "library" && store.libraryFilter === "recent" && store.libraryTab === "videos";

export function initVideoHistory() {
  document.addEventListener("view-changed", () => { if (visible()) renderRecentVideos(); });
  document.addEventListener("video-history-changed", () => { if (visible()) renderRecentVideos(); });
  // 手动换封面后清掉内存缓存，避免这里还显示旧封面而 MV 页显示新封面。
  document.addEventListener("video-cover-changed", () => { coverCache.clear(); if (visible()) renderRecentVideos(); });
}

const pad = value => String(value).padStart(2, "0");
function playedAt(seconds) {
  if (!seconds) return "时间未知";
  const date = new Date(seconds * 1000), now = new Date();
  const clock = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  if (date.toDateString() === now.toDateString()) return `今天 ${clock}`;
  const yesterday = new Date(now); yesterday.setDate(now.getDate() - 1);
  if (date.toDateString() === yesterday.toDateString()) return `昨天 ${clock}`;
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** 逐张取封面（系统缩略图 → 绑定歌曲封面 → 视频帧），最多 3 路并发。 */
function coverFor(video, bound, art) {
  const play = () => icon("play", "recent-mv-play");
  if (!video.available) return art;
  const key = `${video.path}:${video.modified_ms}`;
  coverQueue.push({ video, bound, art, key, play });
  // 卡片此时还没插进文档，等本轮渲染结束再开始取封面。
  queueMicrotask(drainCovers);
  return art;
}

async function drainCovers() {
  while (coverBusy < 3 && coverQueue.length) {
    const job = coverQueue.shift();
    coverBusy++;
    (async () => {
      try {
        let cover = coverCache.get(job.key);
        if (!cover) {
          try { cover = await api.videoThumbnail(job.video.path); } catch { /* 回退到下面的来源 */ }
          if (cover) coverCache.set(job.key, cover);
        }
        if (!job.art.isConnected) return;
        if (cover) job.art.replaceChildren(el("img", { src: convertFileSrc(cover), alt: "" }), job.play());
        else if (job.bound?.cover_path) job.art.replaceChildren(el("img", { src: convertFileSrc(job.bound.cover_path), alt: "" }), job.play());
        else {
          const path = await api.prepareVideo(job.video.path);
          if (!job.art.isConnected) return;
          const preview = el("video", { preload: "metadata", src: convertFileSrc(path), "aria-hidden": true });
          preview.muted = true;
          preview.addEventListener("loadedmetadata", () => {
            if (Number.isFinite(preview.duration)) preview.currentTime = Math.min(1, preview.duration / 10);
          }, { once: true });
          job.art.replaceChildren(preview, job.play());
        }
      } catch { /* 封面不可用时保留占位图标，播放入口仍然有效 */ }
      finally { coverBusy--; drainCovers(); }
    })();
  }
}

function cardOf({ row, video }) {
  const boundTracks = video.track_ids.map(id => store.trackMap.get(id)).filter(Boolean);
  const bound = boundTracks[0];
  const status = !video.available ? "文件失效" : row.completed ? "已播放完成" : "可续播";
  const meta = [
    el("span", {}, icon("clock"), fmtTime(row.duration_ms || 0)),
    el("span", {}, icon("history"), playedAt(row.last_played)),
  ];
  if (video.file_size) meta.push(el("span", {}, icon("film"), fmtSize(video.file_size)));
  const resume = !video.available || row.completed ? null : el("span", { class: "recent-mv-resume" },
    el("small", { class: "muted" }, `续播 ${fmtTime(row.position_ms)} / ${fmtTime(row.duration_ms)}`),
    el("progress", { max: Math.max(1, row.duration_ms), value: row.position_ms || 0, "aria-label": "播放进度" }));
  return el("button", {
    class: `recent-mv-card${video.available ? "" : " unavailable"}`,
    disabled: !video.available,
    title: `${video.title} · ${status}`,
    "aria-label": `${video.title}，${status}`,
    onclick: () => playVideo(video.path, video.title, video.track_ids[0]),
  },
    el("span", { class: "recent-mv-cover" }, coverFor(video, bound, el("span", { class: "recent-mv-art" }, icon("clapperboard"))), el("span", { class: "recent-mv-play" }, icon("play"))),
    el("span", { class: "recent-mv-body" },
      el("strong", { class: "recent-mv-title", title: video.title }, video.title),
      el("span", { class: "recent-mv-bound", title: boundTracks.map(t => t.title).join(" / ") },
        boundTracks.length ? `${bound.title}${bound.artist ? ` — ${bound.artist}` : ""}${boundTracks.length > 1 ? ` 等 ${boundTracks.length} 首` : ""}` : "未绑定歌曲"),
      el("span", { class: "recent-mv-meta" }, ...meta),
      el("span", { class: "recent-mv-status" },
        el("span", { class: `recent-mv-badge${row.completed ? " done" : ""}` }, status), resume)));
}

function paint() {
  const root = $("#recent-videos");
  if (!root) return;
  const pages = Math.max(1, Math.ceil(entries.length / PAGE_SIZE));
  page = Math.max(0, Math.min(page, pages - 1));
  $("#track-count").textContent = `${entries.length} 个 MV`;
  if (!entries.length) {
    root.classList.remove("has-entries");
    root.replaceChildren(el("div", { class: "empty-state show" }, icon("clapperboard"), el("p", {}, "还没有 MV 播放记录")));
    return;
  }
  const go = next => { page = Math.max(0, Math.min(next, pages - 1)); paint(); };
  // 只有一页时不显示分页器：单条记录下「第 1/1 页」是多余噪音。
  const pager = pages > 1 ? el("div", { class: "recent-mv-pager" },
    el("button", { class: "icon-btn", disabled: page === 0, title: "上一页", "aria-label": "上一页", onclick: () => go(page - 1) }, icon("arrow-left")),
    el("span", { class: "recent-mv-page" }, `第 ${page + 1} / ${pages} 页 · 共 ${entries.length} 个 MV`),
    el("button", { class: "icon-btn", disabled: page >= pages - 1, title: "下一页", "aria-label": "下一页", onclick: () => go(page + 1) }, icon("arrow-right"))) : null;
  root.classList.add("has-entries");
  root.replaceChildren(el("div", { class: "recent-mv-grid" },
    ...entries.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE).map(cardOf)), ...(pager ? [pager] : []));
}

export async function renderRecentVideos() {
  const request = ++serial, root = $("#recent-videos");
  if (!root) return;
  $("#track-count").textContent = "";
  root.replaceChildren(el("p", { class: "muted small", role: "status" }, "正在加载…"));
  try {
    const [history, videos] = await Promise.all([api.videoHistory(), api.getVideos()]);
    if (request !== serial || !visible()) return;
    const map = new Map(videos.map(video => [video.id, video]));
    setVideoQueue(videos);
    entries = history.map(row => ({ row, video: map.get(row.id) }))
      .filter(entry => entry.video).sort((a, b) => b.row.last_played - a.row.last_played);
    coverQueue.length = 0;
    paint();
  } catch {
    if (request !== serial || !visible()) return;
    root.replaceChildren(el("div", { class: "empty-state show", role: "status" }, el("p", {}, "MV 播放记录加载失败"),
      el("button", { class: "btn", onclick: renderRecentVideos }, "重试")));
  }
}
