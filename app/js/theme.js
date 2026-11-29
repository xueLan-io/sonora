import { convertFileSrc } from "./api.js";
import { store } from "./store.js";
import { coverTones, scenePalette } from "./color.js";
const cache = new Map();
let current = null,
  version = 0;
function writePalette() {
  const root = document.querySelector("#np-full");
  const p = scenePalette(current, document.documentElement.dataset.theme);
  for (const [key, value] of Object.entries({
    bg: p.bg,
    "bg-elevated": p.surface,
    "bg-hover": p.hover,
    "bg-active": p.hover,
    text: p.text,
    "text-secondary": p.secondary,
    "text-muted": p.secondary,
    control: p.control,
    primary: p.primary,
    "on-primary": p.onPrimary,
    "on-control": p.onControl,
    "cover-glow": p.glow,
    "scene-base": p.bg,
    "scene-soft": p.soft,
    "scene-accent": p.accent,
    "scene-lyric": p.lyric,
    "scene-record": p.record,
  }))
    root.style.setProperty(`--${key}`, value);
  root.dataset.coverColor = current ? "extracted" : "neutral";
  document.dispatchEvent(new CustomEvent("scene-palette-changed"));
}
async function extract(src) {
  let bitmap, objectUrl;
  try {
    const response = await fetch(src);
    if (!response.ok) return null;
    const blob = await response.blob();
    try {
      bitmap = await createImageBitmap(blob);
    } catch {
      objectUrl = URL.createObjectURL(blob);
      bitmap = new Image();
      bitmap.src = objectUrl;
      await bitmap.decode();
    }
    const canvas = document.createElement("canvas");
    canvas.width = 48;
    canvas.height = 48;
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) return null;
    ctx.drawImage(bitmap, 0, 0, 48, 48);
    return coverTones(ctx.getImageData(0, 0, 48, 48).data);
  } catch {
    return null;
  } finally {
    bitmap?.close?.();
    if (objectUrl) URL.revokeObjectURL(objectUrl);
  }
}
export const dynamicTheme = {
  init() {
    document.addEventListener("theme-changed", writePalette);
    writePalette();
  },
  reapply() {
    writePalette();
  },
  async update(track) {
    const request = ++version,
      path = track?.cover_path;
    const root = document.querySelector("#np-full");
    if (!path) {
      current = null;
      root.style.setProperty("--cover-image", "none");
      root.querySelectorAll(".scene-photo").forEach(node => node.classList.remove("is-current"));
      writePalette();
      return;
    }
    const rgb = cache.has(path)
      ? cache.get(path)
      : await extract(convertFileSrc(path));
    cache.set(path, rgb);
    if (cache.size > 64) cache.delete(cache.keys().next().value);
    if (request !== version || store.player?.track?.cover_path !== path) return;
    current = rgb;
    const image = rgb ? `url(${JSON.stringify(convertFileSrc(path))})` : "none";
    root.style.setProperty("--cover-image", image);
    const photos = [...root.querySelectorAll(".scene-photo")];
    const next = photos.find(node => !node.classList.contains("is-current")) || photos[0];
    if (next) next.style.backgroundImage = image;
    photos.forEach(node => node.classList.toggle("is-current", node === next));
    writePalette();
  },
};
