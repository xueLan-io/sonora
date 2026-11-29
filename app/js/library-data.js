const collator = new Intl.Collator("zh-CN", { numeric: true, sensitivity: "base" });
export function matches(track, query) {
  const text = [track.title, track.artist, track.album, track.genre].join(" ").toLocaleLowerCase();
  return query.trim().toLocaleLowerCase().split(/\s+/).every((word) => text.includes(word));
}
export function sortTracks(tracks, key = "default", { stats = new Map(), filter = "all" } = {}) {
  const number = value => Number(value) || 0;
  const nameOrder = (a, b) => collator.compare(a.title || "", b.title || "") || collator.compare(a.id || "", b.id || "");
  return [...tracks].sort((a, b) => {
    if (key === "default") return (filter === "recent"
      ? number(stats.get(b.id)?.last_played) - number(stats.get(a.id)?.last_played)
      : number(b.date_added) - number(a.date_added)) || nameOrder(a, b);
    if (key === "duration_ms") return number(a.duration_ms) - number(b.duration_ms) || nameOrder(a, b);
    if (key === "play_count") return number(stats.get(b.id)?.play_count) - number(stats.get(a.id)?.play_count) || nameOrder(a, b);
    // 评分降序，同分按播放次数，再按歌名。
    if (key === "rating") return number(stats.get(b.id)?.rating) - number(stats.get(a.id)?.rating) || number(stats.get(b.id)?.play_count) - number(stats.get(a.id)?.play_count) || nameOrder(a, b);
    if (key === "album") return collator.compare(a.album || "", b.album || "") || (a.disc_no ?? 0) - (b.disc_no ?? 0) || (a.track_no ?? 0) - (b.track_no ?? 0) || nameOrder(a, b);
    return collator.compare(a[key] || "", b[key] || "") || nameOrder(a, b);
  });
}
export function visibleTracks(tracks, stats, filter, query, sort = "default") {
  const result = tracks.filter((t) => matches(t, query) && (filter === "favorites" ? stats.get(t.id)?.favorite : filter === "recent" ? stats.get(t.id)?.last_played > 0 : true));
  return sortTracks(result, sort, { stats, filter });
}
