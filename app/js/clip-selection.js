export const clamp = (value, min, max) => Math.max(min, Math.min(max, value));
export function parseClipTime(text) {
  const parts = String(text).trim().split(":");
  if (parts.length > 3 || !parts.every((part, i) => (i === parts.length - 1 ? /^\d+(?:\.\d{1,3})?$/ : /^\d+$/).test(part))) return null;
  if (parts.length > 1 && Number(parts.at(-1)) >= 60) return null;
  if (parts.length === 3 && Number(parts[1]) >= 60) return null;
  const ms = Math.round(parts.reduce((seconds, part) => seconds * 60 + Number(part), 0) * 1000);
  return Number.isSafeInteger(ms) ? ms : null;
}
export function formatClipTime(ms, precision = 3) {
  const units = 10 ** precision, ticks = Math.max(0, Math.round(ms / 1000 * units));
  const seconds = Math.floor(ticks / units), minutes = Math.floor(seconds / 60);
  const prefix = minutes >= 60 ? `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, "0")}` : String(minutes).padStart(2, "0");
  return `${prefix}:${String(seconds % 60).padStart(2, "0")}${precision ? `.${String(ticks % units).padStart(precision, "0")}` : ""}`;
}
export function clipRange(a, b, duration) {
  const start = clamp(Math.round(Math.min(a, b)), 0, Math.max(0, duration - 1));
  return { a: start, b: clamp(Math.round(Math.max(a, b)), start + 1, duration) };
}
export function moveClipRange(range, delta, duration) {
  const shift = clamp(Math.round(delta), -range.a, duration - range.b);
  return { a: range.a + shift, b: range.b + shift };
}
export function clipView(from, to, duration) {
  const span = clamp(to - from, Math.min(1000, duration), duration);
  const start = clamp(from, 0, duration - span);
  return { from: start, to: start + span };
}
export function waveformPeaks(wave, from, to, width) {
  const result = new Float32Array(Math.max(0, Math.floor(width)));
  const perMs = wave.sample_rate / (1000 * wave.frames_per_peak);
  for (let x = 0; x < result.length; x++) {
    const a = Math.max(0, Math.floor((from + (to - from) * x / width) * perMs));
    const b = Math.min(wave.peaks.length, Math.max(a + 1, Math.ceil((from + (to - from) * (x + 1) / width) * perMs)));
    for (let i = a; i < b; i++) result[x] = Math.max(result[x], wave.peaks[i]);
  }
  return result;
}
