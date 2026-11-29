export function parsePlaybackTime(text) {
  if (!/^\d+(?::[0-5]\d){0,2}(?:\.\d{1,3})?$/.test(text.trim())) return null;
  const parts = text.trim().split(":").map(Number);
  const ms = Math.round(parts.reduce((total, part) => total * 60 + part, 0) * 1000);
  return Number.isSafeInteger(ms) ? ms : null;
}
