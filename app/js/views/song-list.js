import { reconcileRows } from "../virtual-rows.js";
// Shared virtual song rows for independent collections and rankings.
import { api, call, convertFileSrc } from "../api.js";
import { artistCreditNodes } from "../artist-credits.js";
import { icon } from "../icons.js";
import { qualityBadge } from "../quality-badge.js";
import { el, fmtTime, showContextMenu } from "../ui.js";
import { store } from "../store.js";
import { playFrom, toggleFavorite } from "./library-browser.js";
import { playlistSubmenu } from "./playlists.js";
import { fileActions, compactSongMenu, openRatingDialog } from "../song-actions.js";
import { queueActions } from "../queue-actions.js";
import { captureListFocus, restoreListFocus, scrollAnchor, anchorScroll } from "../list-state.js";

export function songList(tracks, { counts = null, label = "歌曲" } = {}) {
  const wrap = el("div", { class: "shared-song-list", role: "list", "aria-label": label, tabindex: 0 });
  const rowHeight = 64;
  const failedCovers = new Set();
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
        el("span", { class: "track-art" }, el("span", { class: "cover-fallback" }, icon("disc-3")), t.cover_path && !failedCovers.has(t.cover_path) ? el("img", { src: convertFileSrc(t.cover_path), alt: "", loading: "lazy", onerror: e => { failedCovers.add(t.cover_path); e.currentTarget.remove(); } }) : null),
        el("div", { class: "shared-song-name" }, el("span", { class: "song-title", title: t.title }, qualityBadge(t, 20), t.title), el("div", { class: "song-artist", title: t.artist }, ...artistCreditNodes(t.artist || "未知歌手", { className: "entity-link", extra: { focus: "artist" } }))),
        el("button", { class: "shared-song-album entity-link", dataset: { album: t.album, albumArtist: t.album_artist, focus: "album" }, title: t.album }, t.album || "未知专辑"),
        counts ? el("span", { class: "ranking-count" }, `${counts.get(t.id) || 0} 次`) : null,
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
  wrap.snapshot = () => ({ anchor: scrollAnchor(tracks.map(t => t.id), wrap.scrollTop, rowHeight), focus: captureListFocus(wrap) });
  wrap.restore = state => {
    wrap.scrollTop = anchorScroll(tracks.map(t => t.id), state?.anchor, rowHeight);
    render();
    restoreListFocus(wrap, state?.focus);
  };
  requestAnimationFrame(() => render());
  return wrap;
}
