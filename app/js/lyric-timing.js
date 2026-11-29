// One clock for native word timings, weighted LRC simulation, and line fallback.
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
const segmenter = typeof Intl.Segmenter === "function"
  ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;

export function lyricPosition(lyrics, positionMs) {
  return positionMs + (lyrics?.offset_ms || 0) - (lyrics?.user_delay_ms || 0);
}

export function lyricSeek(lyrics, timeMs, durationMs = Infinity) {
  return clamp(timeMs - (lyrics?.offset_ms || 0) + (lyrics?.user_delay_ms || 0), 0, durationMs);
}

export function characterWeight(text) {
  if (/^\s+$/u.test(text)) return 0.12;
  if (/^[\p{P}\p{S}]+$/u.test(text)) return 0.3;
  return /\p{Script=Han}/u.test(text) ? 1 : 0.65;
}

export function lineTiming(lyrics, index, durationMs, mode = "auto") {
  const line = lyrics?.lines?.[index];
  if (!line || !lyrics.is_synced || mode === "line" || !line.text.trim()) return { level: "line", words: [] };
  const native = lyrics.word_lines?.find(item => item.time_ms === line.time_ms);
  // A partial/malformed native row must never hide or alter the original text.
  if (native?.words?.length && native.words.map(w => w.text).join("") === line.text &&
      native.words.every((w, i, words) => typeof w.text === "string" &&
        Number.isFinite(w.time_ms) && w.time_ms >= line.time_ms &&
        Number.isFinite(w.duration_ms) && w.duration_ms > 0 &&
        (!i || w.time_ms >= words[i - 1].time_ms + words[i - 1].duration_ms))) {
    return { level: "native", words: native.words };
  }
  const next = lyrics.lines.slice(index + 1).find(item => item.time_ms > line.time_ms)?.time_ms;
  // Do not stretch a short sentence across a long instrumental tail.
  const end = Math.min(next ?? (Number.isFinite(durationMs) && durationMs > 0 ? durationMs : line.time_ms + 4000), line.time_ms + 12000);
  const span = end - line.time_ms;
  if (span <= 0 || !Number.isFinite(span)) return { level: "line", words: [] };
  const characters = segmenter ? [...segmenter.segment(line.text)].map(s => s.segment) : Array.from(line.text);
  const weights = characters.map(characterWeight), total = weights.reduce((a, b) => a + b, 0);
  let elapsed = 0;
  return { level: "simulated", words: characters.map((text, i) => {
    const time_ms = line.time_ms + elapsed * span / total;
    elapsed += weights[i];
    return { text, time_ms, duration_ms: line.time_ms + elapsed * span / total - time_ms };
  }) };
}

export function wordProgress(word, positionMs) {
  const progress = clamp((positionMs - word.time_ms) / Math.max(1, word.duration_ms), 0, 1);
  return progress * progress * (3 - 2 * progress);
}

// 当前行内下一个会让画面发生变化的歌词时间（字的开始/结束边界）；没有则 Infinity。
// 与渲染端的 findIndex(word => end > time) 同语义：i 是第一个尚未唱完的字。
export function nextWordBoundary(timing, positionMs) {
  const words = timing?.words;
  if (!words?.length) return Infinity;
  let i = 0;
  while (i < words.length && words[i].time_ms + words[i].duration_ms <= positionMs) i++;
  if (i >= words.length) return Infinity;
  const candidates = [words[i].time_ms + words[i].duration_ms];
  if (words[i].time_ms > positionMs) candidates.push(words[i].time_ms);
  if (words[i + 1]) candidates.push(words[i + 1].time_ms);
  const next = Math.min(...candidates);
  return next > positionMs ? next : Infinity;
}
