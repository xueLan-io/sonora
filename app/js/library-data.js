const collator = new Intl.Collator("zh-CN", { numeric: true, sensitivity: "base" });
export function matches(track, query) {
  const text = [track.title, track.artist, track.album, track.genre].join(" ").toLocaleLowerCase();
  return query.trim().toLocaleLowerCase().split(/\s+/).every((word) => text.includes(word));
}
export function sortTracks(tracks, key = "default", { stats = new Map(), filter = "all" } = {}) {
  const number = value => Number(value) || 0;
  const nameOrder = (a, b) => collator.compare(a.title || "", b.title || "") || collator.compare(a.id || "", b.id || "");
  // 音质优先：与后端 quality_key 一致，无损优先，再比采样率、位深、码率、文件体积。
  const LOSSLESS = ["flac", "wav", "aiff", "ape", "dsd", "wavpack", "true audio", "tak", "alac", "mqa"];
  const qualityOrder = t => {
    const f = String(t.format || "").toLowerCase();
    const lossless = LOSSLESS.some(m => f.includes(m));
    const sr = number(t.sample_rate), bd = number(t.bit_depth);
    let tier = 1;
    if (["mqa", "dsd", "dsf", "dff"].some(m => f.includes(m)) || sr >= 192000 || bd >= 32) tier = 6;
    else if (sr > 48000 || bd > 16) tier = 5;
    else if (lossless) tier = 4;
    else if (number(t.bitrate_kbps) >= 256) tier = 2;
    return [tier, lossless ? 1 : 0, sr, bd, number(t.bitrate_kbps), number(t.file_size)];
  };
  return [...tracks].sort((a, b) => {
    if (key === "default") return (filter === "recent"
      ? number(stats.get(b.id)?.last_played) - number(stats.get(a.id)?.last_played)
      : number(b.date_added) - number(a.date_added)) || nameOrder(a, b);
    if (key === "duration_ms") return number(a.duration_ms) - number(b.duration_ms) || nameOrder(a, b);
    if (key === "play_count") return number(stats.get(b.id)?.play_count) - number(stats.get(a.id)?.play_count) || nameOrder(a, b);
    // 评分降序，同分按播放次数，再按歌名。
    if (key === "rating") return number(stats.get(b.id)?.rating) - number(stats.get(a.id)?.rating) || number(stats.get(b.id)?.play_count) - number(stats.get(a.id)?.play_count) || nameOrder(a, b);
    if (key === "album") return collator.compare(a.album || "", b.album || "") || (a.disc_no ?? 0) - (b.disc_no ?? 0) || (a.track_no ?? 0) - (b.track_no ?? 0) || nameOrder(a, b);
    if (key === "quality") {
      const qa = qualityOrder(a), qb = qualityOrder(b);
      for (let i = 0; i < qa.length; i++) if (qb[i] !== qa[i]) return qb[i] - qa[i];
      return nameOrder(a, b);
    }
    return collator.compare(a[key] || "", b[key] || "") || nameOrder(a, b);
  });
}
export function visibleTracks(tracks, stats, filter, query, sort = "default") {
  const result = tracks.filter((t) => matches(t, query) && (filter === "favorites" ? stats.get(t.id)?.favorite : filter === "recent" ? stats.get(t.id)?.last_played > 0 : true));
  return sortTracks(result, sort, { stats, filter });
}
