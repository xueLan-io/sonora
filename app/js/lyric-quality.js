// Ratings are local estimates, never service reputation or user review scores.
export const LYRIC_PROVIDERS = [
  { name: "LRCLIB", enabled: true, detail: "开放歌词源 · 同步/纯文本" },
  { name: "网易云歌词", enabled: true, detail: "同步歌词 · 部分版本含翻译/逐字" },
  { name: "QQ 音乐", enabled: true, detail: "同步歌词 · 部分含翻译 · 腾讯系动漫/影视 OST 覆盖好" },
  { name: "酷狗歌词", enabled: true, detail: "同步歌词 · 覆盖小众中文曲目" },
];
const normalize = text => (text || "").normalize("NFKC").toLowerCase().replace(/[\p{P}\p{S}\s]/gu, "");
function similarity(a, b) {
  a = normalize(a); b = normalize(b);
  if (!a || !b) return 0;
  if (a === b) return 1;
  const chars = s => Array.from(s), left = chars(a), right = chars(b);
  const rows = Array.from({ length: right.length + 1 }, (_, i) => i);
  for (let i = 1; i <= left.length; i++) {
    let diagonal = rows[0]; rows[0] = i;
    for (let j = 1; j <= right.length; j++) {
      const old = rows[j];
      rows[j] = Math.min(rows[j] + 1, rows[j - 1] + 1, diagonal + (left[i - 1] === right[j - 1] ? 0 : 1));
      diagonal = old;
    }
  }
  return 1 - rows[right.length] / Math.max(left.length, right.length);
}
export function candidateRating(track, candidate) {
  const parts = [[similarity(track.title, candidate.title), 60]];
  if (track.artist?.trim()) parts.push([similarity(track.artist, candidate.artist), 25]);
  if (track.duration_ms > 0 && candidate.duration_ms > 0) {
    const delta = Math.abs(track.duration_ms - candidate.duration_ms);
    parts.push([delta <= 2000 ? 1 : delta <= 5000 ? .8 : delta <= 15000 ? .4 : 0, 15]);
  }
  const score = Math.round(100 * parts.reduce((sum, [v, w]) => sum + v * w, 0) / parts.reduce((sum, [, w]) => sum + w, 0));
  return { score, stars: Math.max(1, Math.round(score / 20)), reason: "歌名、歌手、已知时长的匹配程度（本机估算）" };
}
export function qualityRating(lyric) {
  const rows = lyric?.lines?.filter(line => line.text?.trim()) || [];
  if (!rows.length) return { stars: 0, detail: "无可用歌词" };
  if (!lyric.is_synced) return { stars: 2, detail: "纯文本 · 无同步时间点" };
  const timed = rows.some(row => row.time_ms > 0);
  if (!timed) return { stars: 2, detail: "时间点不足 · 仅行显示" };
  const hasWords = lyric.word_lines?.some(row => row.words?.length &&
    row.words.every(word => word.duration_ms > 0) &&
    rows.some(line => line.time_ms === row.time_ms && line.text === row.words.map(word => word.text).join("")));
  const translated = lyric.translations?.some(line => line.text?.trim());
  return { stars: hasWords || translated ? 5 : 4,
    detail: `${hasWords ? "原生逐字" : "行级同步"}${translated ? " · 含翻译" : " · 无翻译"} · 仅按数据完整度估算` };
}
export const starText = stars => "★".repeat(stars) + "☆".repeat(5 - stars);
