// Stored opacity remains compatible; the slider gives fine control near opaque.
export function opacityForStrength(strength) {
  return 1 - .5 * (Math.max(0, Math.min(100, Number(strength) || 0)) / 100) ** 2;
}
export function strengthForOpacity(opacity) {
  const value = Number.isFinite(Number(opacity)) ? Number(opacity) : 1;
  return Math.round(Math.sqrt(Math.max(0, Math.min(1, (1 - value) / .5))) * 100);
}
