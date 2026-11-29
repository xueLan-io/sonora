import { api } from "./api.js";
import { $, el, fmtTime } from "./ui.js";
import { icon } from "./icons.js";
import { store } from "./store.js";
import { playVideo,setVideoQueue } from "./video-playback.js";

let serial = 0;
const visible = () => store.activeView === "library" && store.libraryFilter === "recent" && store.libraryTab === "videos";

export function initVideoHistory() {
  document.addEventListener("view-changed", () => { if (visible()) renderRecentVideos(); });
  document.addEventListener("video-history-changed", () => { if (visible()) renderRecentVideos(); });
}

export async function renderRecentVideos() {
  const request = ++serial, root = $("#recent-videos");
  $("#track-count").textContent = "";
  root.replaceChildren(el("p", { class: "muted small", role: "status" }, "正在加载…"));
  try {
    const [history, videos] = await Promise.all([api.videoHistory(), api.getVideos()]);
    if (request !== serial || !visible()) return;
    const map = new Map(videos.map(video => [video.id, video]));
    setVideoQueue(videos);
    const entries = history.map(row => ({ row, video: map.get(row.id) }))
      .filter(entry => entry.video).sort((a, b) => b.row.last_played - a.row.last_played);
    $("#track-count").textContent = `${entries.length} 个 MV`;
    root.replaceChildren(...entries.map(({ row, video }) => {
      const progress = !video.available ? "文件失效" : row.completed ? "已播放完成" : `续播 ${fmtTime(row.position_ms)} / ${fmtTime(row.duration_ms)}`;
      return el("button", { class: "recent-video-entry", disabled: !video.available, onclick: () => playVideo(video.path, video.title, video.track_ids[0]), title: video.title, "aria-label": `${video.title}，${progress}` },
        el("span", { class: "recent-video-art" }, icon("clapperboard")),
        el("span", { class: "recent-video-text" }, el("strong", {}, video.title),
          el("small", { class: "muted" }, video.track_ids.map(id => store.trackMap.get(id)?.title).filter(Boolean).join(" / ") || "MV")),
        el("span", { class: "recent-video-resume" }, el("small", { class: "recent-video-progress muted" }, progress),
          el("progress", { max: Math.max(1, row.duration_ms), value: row.completed ? row.duration_ms : row.position_ms, "aria-label": "播放进度" })), icon("play"));
    }));
    if (!entries.length) root.append(el("div", { class: "empty-state show" }, icon("clapperboard"), el("p", {}, "还没有 MV 播放记录")));
  } catch {
    if (request !== serial || !visible()) return;
    root.replaceChildren(el("div", { class: "empty-state show", role: "status" }, el("p", {}, "MV 播放记录加载失败"),
      el("button", { class: "btn", onclick: renderRecentVideos }, "重试")));
  }
}
