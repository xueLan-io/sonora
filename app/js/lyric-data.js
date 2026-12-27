// Separate timelines remain separate in storage. Only the display aligns them.
export function translationFor(lyrics, line, index) {
  const translations = lyrics?.translations || [];
  if (!lyrics?.is_synced) return translations[index]?.text || "";
  let nearest = null, distance = 801;
  for (const translated of translations) {
    const delta = Math.abs(translated.time_ms - line.time_ms);
    if (delta < distance) { nearest = translated; distance = delta; }
  }
  return nearest?.text || "";
}

// S150：时间轴空行且到下句间隙 ≥5s 才记为间奏，短停顿留白、无时间轴不显示。
export function isInterlude(lyrics, index) {
  if (!lyrics?.is_synced) return false;
  const line = lyrics.lines?.[index];
  const next = lyrics.lines?.[index + 1];
  if (!line || !next || line.text) return false;
  return next.time_ms - line.time_ms >= 5000;
}

// 一行的副轨配对容差：不超过自身时长的一半（0.3–2s），与 Rust 内核同口径。
function pairTolerance(lines, index) {
  const start = lines[index].time_ms;
  const end = lines[index + 1]?.time_ms ?? start + 4000;
  return Math.min(2000, Math.max(300, Math.floor((end - start) / 2)));
}

// 原文行 → 罗马音行下标：按时间轴保序加权对齐，缺行留空，绝不按行号硬配。
export function romajiPairs(lyrics) {
  const lines = lyrics?.lines || [];
  const lane = lyrics?.romaji || [];
  const pairs = Array(lines.length).fill(null);
  if (!lines.length || !lane.length) return pairs;
  if (!lyrics.is_synced) {
    for (let i = 0; i < Math.min(lines.length, lane.length); i++) pairs[i] = i;
    return pairs;
  }
  const rows = lines.length, cols = lane.length, stride = cols + 1;
  const back = new Uint8Array((rows + 1) * stride);
  let prev = new Float64Array(stride), cur = new Float64Array(stride);
  for (let i = 1; i <= rows; i++) {
    cur.fill(0);
    const lineMs = lines[i - 1].time_ms;
    const tolerance = pairTolerance(lines, i - 1);
    for (let j = 1; j <= cols; j++) {
      let best = prev[j], step = 0;
      if (cur[j - 1] > best) { best = cur[j - 1]; step = 1; }
      const delta = Math.abs(lineMs - lane[j - 1].time_ms);
      if (delta <= tolerance) {
        const score = prev[j - 1] + (tolerance - delta) + 1;
        if (score > best) { best = score; step = 2; }
      }
      cur[j] = best;
      back[i * stride + j] = step;
    }
    [prev, cur] = [cur, prev];
  }
  let i = rows, j = cols;
  while (i > 0 && j > 0) {
    const step = back[i * stride + j];
    if (step === 2) { pairs[i - 1] = j - 1; i--; j--; }
    else if (step === 1) j--;
    else i--;
  }
  return pairs;
}

const romajiPairCache = new WeakMap();
function cachedRomajiPairs(lyrics) {
  let pairs = romajiPairCache.get(lyrics);
  if (!pairs) { pairs = romajiPairs(lyrics); romajiPairCache.set(lyrics, pairs); }
  return pairs;
}

export function romajiFor(lyrics, pairs, index) {
  const slot = pairs[index];
  if (slot == null) return "";
  const text = (lyrics.romaji[slot]?.text || "").trim();
  const original = (lyrics.lines[index]?.text || "").trim();
  return text && text !== original ? text : "";
}

export function lyricDisplay(lyrics, line, index, mode, secondary = "translation") {
  const useRomaji = mode === "bilingual" && secondary === "romaji";
  const translation = useRomaji
    ? romajiFor(lyrics, cachedRomajiPairs(lyrics), index)
    : translationFor(lyrics, line, index);
  return {
    primary: mode === "translation" && translation ? translation : (line.text || ""),
    secondary: mode === "bilingual" ? translation : "",
    translated: mode === "translation" && Boolean(translation),
  };
}
