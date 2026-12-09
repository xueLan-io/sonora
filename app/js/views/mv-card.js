// MV 卡片共享组件：单独 MV 页与「最近播放」的 MV 分页使用同一套封面、
// 标题、画质徽标、绑定信息与进度结构，只在附加信息上有所区别。
import { api, convertFileSrc, coverSrc, bindCoverFallback } from "../api.js";
import { el, fmtTime } from "../ui.js";
import { icon } from "../icons.js";
import { store } from "../store.js";
import { videoQualityBadge } from "../quality-badge.js";

// 封面按路径+修改时间缓存，两处共用；切换视图不必重新取系统缩略图。
const coverCache = new Map();
const coverQueue = [];
let coverBusy = 0;

// 分辨率：成功一直缓存；失败只缓存 5 分钟，之后重新渲染时会再试一次。
// mv-refresh 会整体清掉（见 clearMvResolutionCache），不必等 TTL。
const RESOLUTION_TTL_MS = 5 * 60 * 1000;
const resolutionCache = new Map(); // key -> { value: [w,h]|null, at: number }
const resolutionPending = new Set();
const resolutionListeners = new Map(); // key -> Set<(res) => void>，一次性回调
let resolutionEpoch = 0;

const resolutionKey = video => `${video.path}:${video.modified_ms}`;
const resolutionUsable = entry =>
  Boolean(entry && (entry.value || Date.now() - entry.at < RESOLUTION_TTL_MS));

async function loadResolution(key, video) {
  const epoch = resolutionEpoch;
  let value = null;
  try { value = await api.videoResolution(video.path); } catch { /* 交给下面的兜底 */ }
  // Shell 属性读不到分辨率时（mkv/avi 常见），先 prepareVideo 再取一次。
  if (!value) {
    try { await api.prepareVideo(video.path); } catch { /* 仍尝试再读一次 */ }
    try { value = await api.videoResolution(video.path); } catch { /* 失败按 TTL 缓存 */ }
  }
  if (epoch !== resolutionEpoch) return; // refresh 已作废这次结果
  resolutionCache.set(key, { value, at: Date.now() });
  resolutionPending.delete(key);
  const listeners = resolutionListeners.get(key);
  resolutionListeners.delete(key);
  for (const fn of listeners || []) fn(value);
}

function bindQuality(slot, key, video) {
  const paint = res => {
    const badge = res && videoQualityBadge(res);
    if (badge) slot.replaceChildren(badge);
  };
  const entry = resolutionCache.get(key);
  if (resolutionUsable(entry)) { paint(entry.value); return; }
  let listeners = resolutionListeners.get(key);
  if (!listeners) { listeners = new Set(); resolutionListeners.set(key, listeners); }
  listeners.add(paint);
  if (resolutionPending.has(key)) return;
  resolutionPending.add(key);
  loadResolution(key, video);
}

/** 排队取封面（系统缩略图 → 绑定歌曲封面 → 视频帧），最多 3 路并发。 */
function coverFor(video, bound, art, playIconFactory) {
  if (!video.available) return { slot: null };
  const key = resolutionKey(video);
  // 播放图标必须是工厂：同一张图标节点不能同时挂到多张卡片上。
  const job = { video, bound, art, key, play: playIconFactory };
  const slot = el("span", { class: "mv-quality-slot" });
  bindQuality(slot, key, video);
  coverQueue.push(job);
  // 卡片通常在调用方 replaceChildren 之前构造，节点还没进文档；本轮渲染结束后再取。
  queueMicrotask(drainCovers);
  return { slot };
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
        if (cover) {
          const img = el("img", { src: coverSrc(cover, 320), alt: "", decoding: "async" });
          bindCoverFallback(img, cover);
          job.art.replaceChildren(img, job.play());
        } else if (job.bound?.cover_path) {
          const img = el("img", { src: coverSrc(job.bound.cover_path, 320), alt: "", decoding: "async" });
          bindCoverFallback(img, job.bound.cover_path);
          job.art.replaceChildren(img, job.play());
        } else {
          const path = await api.prepareVideo(job.video.path);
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

/** 换封面后由调用方清空缓存。 */
export function clearMvCoverCache() { coverCache.clear(); }

/** 手动刷新 MV 列表时清掉分辨率失败缓存，让之前拿不到尺寸的视频重新尝试。 */
export function clearMvResolutionCache() {
  resolutionEpoch++;
  resolutionCache.clear();
  resolutionPending.clear();
  resolutionListeners.clear();
}

/**
 * 渲染一张 MV 卡片。
 * @param {object} video getVideos 返回的视频
 * @param {object} opts { progress, status, extraMeta, footer, onclick, onMenu, class }
 */
export function mvCard(video, opts = {}) {
  const boundTracks = (video.track_ids || []).map(id => store.trackMap?.get(id)).filter(Boolean);
  const bound = boundTracks[0];
  const available = video.available !== false;
  const art = el("span", { class: "mv-card-art" }, icon("clapperboard"));
  const { slot } = coverFor(video, bound, art, () => icon("play", "mv-play"));

  const meta = [];
  if (opts.progress?.duration_ms) meta.push(el("span", {}, icon("clock"), fmtTime(opts.progress.duration_ms)));
  if (opts.extraMeta) meta.push(...opts.extraMeta);
  if (opts.status) meta.push(el("span", { class: "mv-card-status" }, opts.status));
  const boundText = boundTracks.length
    ? `${bound.title}${bound.artist ? ` — ${bound.artist}` : ""}${boundTracks.length > 1 ? ` 等 ${boundTracks.length} 首` : ""}`
    : "未绑定歌曲";

  const body = el("span", { class: "mv-card-body" },
    el("span", { class: "mv-card-title-row" },
      el("strong", { class: "mv-card-title", title: video.title }, video.title),
      available ? slot : null,
      opts.onMenu ? el("button", {
        class: "icon-btn mv-card-menu", type: "button", "aria-label": `${video.title} 的更多操作`,
        title: "绑定、文件详情与移除",
        onclick: event => { event.stopPropagation(); opts.onMenu(event); },
      }, icon("more-horizontal")) : null),
    el("span", { class: "mv-card-bound", title: boundTracks.map(t => t.title).join(" / ") }, boundText),
    meta.length ? el("span", { class: "mv-card-meta" }, ...meta) : null,
    opts.footer || null);

  // 卡片根不用 <button>：内部还有菜单按钮，且失效视频仍需能打开详情/移除索引。
  // 把事件传给调用方：MV 卡片 → 视频页的封面飞行需要点击瞬间量源矩形。
  const activate = (event) => { if (available) opts.onclick?.(event); };
  const card = el("div", {
    class: `mv-card${available ? "" : " unavailable"}${opts.class ? ` ${opts.class}` : ""}`,
    role: "button",
    tabindex: available ? "0" : "-1",
    "aria-disabled": available ? null : "true",
    title: opts.title || video.title,
    "aria-label": opts.ariaLabel || `${video.title}${opts.status ? `，${opts.status}` : ""}`,
    onclick: event => { if (!event.target.closest(".mv-card-menu")) activate(event); },
    onkeydown: event => {
      if (event.target !== card || (event.key !== "Enter" && event.key !== " ")) return;
      event.preventDefault();
      activate();
    },
  }, el("span", { class: "mv-card-cover" }, art), body);
  return card;
}
