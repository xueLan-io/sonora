import { api } from "./api.js";
import { $, el, fmtTime, fmtSize } from "./ui.js";
import { icon } from "./icons.js";
import { store } from "./store.js";
import { playVideo, setVideoQueue } from "./video-playback.js";
import { mvCard, clearMvCoverCache } from "./views/mv-card.js";
import { MV_PAGE_SIZE, mvPager } from "./mv-pager.js";

const PAGE_SIZE = MV_PAGE_SIZE;
let serial = 0, entries = [], page = 0;

const visible = () => store.activeView === "library" && store.libraryFilter === "recent" && store.libraryTab === "videos";

export function initVideoHistory() {
  document.addEventListener("view-changed", () => { if (visible()) renderRecentVideos(); });
  document.addEventListener("video-history-changed", () => { if (visible()) renderRecentVideos(); });
  // 手动换封面后清掉内存缓存，避免这里还显示旧封面而 MV 页显示新封面。
  document.addEventListener("video-cover-changed", () => { clearMvCoverCache(); if (visible()) renderRecentVideos(); });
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

function cardOf({ row, video }) {
  const status = !video.available ? "文件失效" : row.completed ? "已播放完成" : "可续播";
  const extraMeta = [
    el("span", {}, icon("history"), playedAt(row.last_played)),
  ];
  if (video.file_size) extraMeta.push(el("span", {}, icon("film"), fmtSize(video.file_size)));
  const footer = !video.available || row.completed ? null : el("span", { class: "mv-card-progress" },
    el("progress", { max: Math.max(1, row.duration_ms), value: row.position_ms || 0, "aria-label": "播放进度" }),
    el("span", {}, `续播 ${fmtTime(row.position_ms)} / ${fmtTime(row.duration_ms)}`));
  return mvCard(video, {
    progress: row,
    status,
    extraMeta,
    footer,
    title: `${video.title} · ${status}`,
    onclick: () => playVideo(video.path, video.title, video.track_ids[0]),
    class: "recent-mv-card-shared",
  });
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
  const pager = mvPager({ page, pages, total: entries.length,
    onPage: next => { page = next; paint(); } });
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
    paint();
  } catch {
    if (request !== serial || !visible()) return;
    root.replaceChildren(el("div", { class: "empty-state show", role: "status" }, el("p", {}, "MV 播放记录加载失败"),
      el("button", { class: "btn", onclick: renderRecentVideos }, "重试")));
  }
}
