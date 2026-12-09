import { reconcileRows } from "../virtual-rows.js";
// Shared virtual song rows for independent collections and rankings.
import { api, call, coverSrc, bindCoverFallback, fadeInCover } from "../api.js";
import { artistCreditNodes } from "../artist-credits.js";
import { icon } from "../icons.js";
import { qualityBadge } from "../quality-badge.js";
import { el, fmtTime, showContextMenu, flashOnArrive } from "../ui.js";
import { store } from "../store.js";
import { playFrom, toggleFavorite } from "./library-browser.js";
import { playlistSubmenu } from "./playlists.js";
import { fileActions, compactSongMenu, openRatingDialog } from "../song-actions.js";
import { queueActions } from "../queue-actions.js";
import { captureListFocus, restoreListFocus, scrollAnchor, anchorScroll } from "../list-state.js";

// countsMap 可为 Map，或 { map, format }（排行页用它切换播放次数 / 播放总时长）。
export function songList(tracks, { counts = null, label = "歌曲" } = {}) {
  const countMap = counts instanceof Map ? counts : counts?.map || null;
  const countFormat = counts?.format || ((n) => `${n} 次`);
  const wrap = el("div", { class: "shared-song-list", role: "list", "aria-label": label, tabindex: 0 });
  const rowHeight = 64;
  const failedCovers = new Set();
  const rowArt = t => {
    if (!t.cover_path || failedCovers.has(t.cover_path)) return null;
    // 行已由窗口限制在 30 行内，eager 才是对的：lazy 会在拖动后让整屏新行"齐刷刷"晚一拍。
    const img = el("img", { src: coverSrc(t.cover_path, 96), alt: "", loading: "eager", decoding: "async" });
    fadeInCover(img);
    bindCoverFallback(img, t.cover_path, () => failedCovers.add(t.cover_path));
    return img;
  };
  const cache = new Map();
  const render = (preserve = false) => {
    if (!preserve) cache.clear();
    const first = Math.max(0, Math.floor(wrap.scrollTop / rowHeight) - 5);
    const end = Math.min(tracks.length, first + Math.ceil(wrap.clientHeight / rowHeight) + 14);
    const focused = captureListFocus(wrap);
    const rows = [];
    if (first) rows.push(el("div", { style: `height:${first * rowHeight}px`, "aria-hidden": true }));
    for (let i = first; i < end; i++) {
      if (cache.has(i)) { rows.push(cache.get(i)); continue; }
      const t = tracks[i], favorite = !!store.stats.get(t.id)?.favorite;
      const active = store.player?.track?.id === t.id;
      const menu = e => { const r = e.currentTarget.getBoundingClientRect(); showContextMenu(e.clientX || r.left, e.clientY || r.bottom, compactSongMenu([
        { label: "播放", disabled: !t.supported, action: () => playFrom(tracks, i) },
        ...queueActions([t.id]),
        playlistSubmenu([t.id]),
        { label: store.stats.get(t.id)?.favorite ? "取消收藏" : "收藏", action: () => toggleFavorite(t.id) },
        { label: "评分…", action: () => openRatingDialog(t) },
        "-", ...fileActions(t),
      ])); };
      rows.push(el("div", { class: `shared-song-row ${active ? "playing" : ""}`, dataset: { id: t.id, index: i }, role: "listitem", tabindex: 0,
        ondblclick: e => { if (!e.target.closest("button")) playFrom(tracks, i); },
        onkeydown: e => { if (e.target === e.currentTarget && e.key === "Enter") playFrom(tracks, i); },
        oncontextmenu: e => { e.preventDefault(); menu(e); } },
        el("button", { class: "icon-btn shared-index", dataset: { focus: "play" }, disabled: !t.supported, "aria-label": `${active && store.player?.playing ? "暂停" : "播放"} ${t.title}`, onclick: () => active ? call(api.toggle) : playFrom(tracks, i) }, active ? icon(store.player?.playing ? "pause" : "play") : String(i + 1).padStart(2, "0")),
        el("span", { class: "track-art" }, el("span", { class: "cover-fallback" }, icon("disc-3")), rowArt(t)),
        el("div", { class: "shared-song-name" }, el("span", { class: "song-title", title: t.title }, qualityBadge(t, 20), t.title), el("div", { class: "song-artist", title: t.artist }, ...artistCreditNodes(t.artist || "未知歌手", { className: "entity-link", extra: { focus: "artist" } }))),
        el("button", { class: "shared-song-album entity-link", dataset: { album: t.album, albumArtist: t.album_artist, focus: "album" }, title: t.album }, t.album || "未知专辑"),
        countMap ? el("span", { class: "ranking-count" }, countFormat(countMap.get(t.id) || 0, t)) : null,
        el("span", { class: "muted small" }, fmtTime(t.duration_ms)),
        el("button", { class: `icon-btn favorite-btn ${favorite ? "is-favorite" : ""}`, dataset: { focus: "favorite" }, "aria-label": `${favorite ? "取消收藏" : "收藏"} ${t.title}`, "aria-pressed": favorite, onclick: e => toggleFavorite(t.id, e.currentTarget) }, icon("heart")),
        el("button", { class: "icon-btn", dataset: { focus: "more" }, "aria-label": `${t.title} 的更多操作`, onclick: menu }, icon("more-horizontal"))));
    }
    if (end < tracks.length) rows.push(el("div", { style: `height:${(tracks.length - end) * rowHeight}px`, "aria-hidden": true }));
    rows.forEach(row => { if (row.dataset.id) cache.set(Number(row.dataset.index), row); });
    for (const index of cache.keys()) if (index < first || index >= end) cache.delete(index);
    reconcileRows(wrap, rows);
    restoreListFocus(wrap, focused);
  };
  let frame = 0;
  wrap.addEventListener("scroll", () => { if (!frame) frame = requestAnimationFrame(() => { frame = 0; render(true); }); }, { passive: true });
  const observer = new ResizeObserver(() => { if (wrap.isConnected) render(); }); observer.observe(wrap);
  const onState = () => { if (wrap.isConnected) render(); else cleanup(); };
  const cleanup = () => { observer.disconnect(); document.removeEventListener("player-track-changed", onState); document.removeEventListener("favorite-changed", onState); cancelAnimationFrame(frame); };
  document.addEventListener("player-track-changed", onState); document.addEventListener("favorite-changed", onState);
  wrap.dispose = cleanup;
  // 定位到当前歌曲：滚动到目标行并闪一下，找不到时由调用方给出说明。
  wrap.locate = (id) => {
    const index = tracks.findIndex(t => t.id === id);
    if (index < 0) return false;
    wrap.scrollTop = Math.max(0, index * rowHeight - wrap.clientHeight / 2 + rowHeight / 2);
    render(true);
    flashOnArrive(wrap, `.shared-song-row[data-id="${CSS.escape(id)}"]`);
    return true;
  };
  wrap.snapshot = () => ({ anchor: scrollAnchor(tracks.map(t => t.id), wrap.scrollTop, rowHeight), focus: captureListFocus(wrap) });
  wrap.restore = state => {
    wrap.scrollTop = anchorScroll(tracks.map(t => t.id), state?.anchor, rowHeight);
    render();
    restoreListFocus(wrap, state?.focus);
  };
  requestAnimationFrame(() => render());
  return wrap;
}
