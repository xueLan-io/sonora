// Presentation only: keep the source text and its shared word timing intact.
const graphemes = typeof Intl.Segmenter === "function"
  ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;
const units = text => [...text].reduce((sum, c) => sum + (/[^\x00-\xff]/u.test(c) ? 1 : .5), 0);

export function letterPhrases(text, words = []) {
  const chars = graphemes ? [...graphemes.segment(text)].map(s => s.segment) : Array.from(text);
  const length = units(text);
  if (length < 8) return [text];
  let offset = 0;
  const boundaries = new Set(words.slice(0, -1).map(word => offset += word.text.length));
  const pauses = new Set();
  offset = 0;
  words.slice(0, -1).forEach((word, i) => {
    offset += word.text.length;
    if (words[i + 1].time_ms - word.time_ms - word.duration_ms >= 180) pauses.add(offset);
  });
  let weight = 0, cursor = 0, best = null;
  for (let i = 0; i < chars.length - 1; i++) {
    weight += units(chars[i]);
    cursor += chars[i].length;
    if (words.length && !boundaries.has(cursor)) continue;
    const fraction = weight / length;
    if (fraction < .22 || fraction > .72) continue;
    const punctuation = /[，、。！？；：,!?:;—]/u.test(chars[i]);
    const space = /\s/u.test(chars[i]);
    // Short sentences stay centered unless they contain a clear phrase break.
    const pause = pauses.has(cursor);
    if (length <= 14 && !punctuation && !pause && !(space && length >= 10)) continue;
    // Keep Latin words, combining characters and opening punctuation together.
    if (/[\p{Script=Latin}\d]/u.test(chars[i]) && /[\p{Script=Latin}\d]/u.test(chars[i + 1])) continue;
    if (/[（(「『“‘]/u.test(chars[i]) || /^[，、。！？；：,.!?;:）)」』”’]/u.test(chars[i + 1])) continue;
    const score = Math.abs(fraction - .46) - (pause ? .4 : punctuation ? .3 : space ? .2 : 0);
    if (!best || score < best.score) best = { index: i + 1, score };
  }
  return best ? [chars.slice(0, best.index).join(""), chars.slice(best.index).join("")] : [text];
}

export function letterDensity(text, translation = "") {
  const length = units(text) + units(translation) * .32;
  return length > 110 ? "long" : length > 48 ? "compact" : "normal";
}

export function letterClarity(word, time) {
  const span = Math.max(120, Math.min(300, word.duration_ms * .65));
  const value = Math.max(0, Math.min(1, (time - word.time_ms + 35) / span));
  return value * value * (3 - 2 * value);
}

// Future characters exist as a soft ink trail; clarity still follows the shared clock.
export function letterPreview(word, time) {
  return Math.max(0, Math.min(1, (time - word.time_ms + 420) / 420));
}

// Recede throughout the line, using media time so pause and seek cannot drift.
export function letterDepth(from, to, time) {
  const span = Math.max(1, Math.min(12000, to - from));
  const progress = Math.max(0, Math.min(1, (time - from) / span));
  const fadeSpan = Math.min(420, span * .08);
  const fade = Math.max(0, Math.min(1, (time - from - span + fadeSpan) / fadeSpan));
  return { scale: 1.035 - .135 * progress,
    opacity: (1 - .16 * progress) * (1 - fade * fade * (3 - 2 * fade)) };
}
