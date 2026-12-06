// Audio quality tier detection + badge rendering.
// Badges are Sonora's original SVGs under ./icons/quality/audio/.
// Detection mirrors the Rust quality rules (lossless first, then sample rate /
// bit depth) and the common HQ / SQ / Hi-Res conventions.

import { el } from "./ui.js";

const LOSSLESS = [
  "flac", "wav", "aiff", "ape", "dsd",
  "wavpack", "true audio", "tak", "alac",
];
const HIGH_BITRATE = ["ogg", "opus", "aac", "m4a", "mp3"];

export const AUDIO_TIERS = {
  "hires-gold": { file: "quality-hires-gold.svg", label: "Hi-Res Gold" },
  "hires": { file: "quality-hires.svg", label: "Hi-Res" },
  "mqa": { file: "quality-mqa.svg", label: "MQA" },
  "dsd": { file: "quality-dsd.svg", label: "DSD" },
  "sq": { file: "quality-sq.svg", label: "SQ" },
  "lossless": { file: "quality-lossless.svg", label: "Lossless" },
  "flac": { file: "quality-flac.svg", label: "FLAC" },
  "hq": { file: "quality-hq.svg", label: "HQ" },
  "normal": { file: "quality-normal.svg", label: "Standard" },
};

/** @returns {string|null} tier id */
export function audioQualityTier(t) {
  if (!t) return null;
  const f = String(t.format || "").toLowerCase();
  const sr = Number(t.sample_rate) || 0;
  const bd = Number(t.bit_depth) || 0;
  const br = Number(t.bitrate_kbps) || 0;

  if (f.includes("mqa")) return "mqa";
  if (["dsd", "dsf", "dff"].some((m) => f.includes(m))) return "dsd";

  const lossless = LOSSLESS.some((m) => f.includes(m));
  if (lossless && (sr >= 192000 || bd >= 32)) return "hires-gold";
  if (lossless && (sr > 48000 || bd > 16)) return "hires";
  if (f.includes("ape")) return "sq";
  if (f.includes("flac")) return "flac";
  if (lossless) return "lossless";
  if (br >= 320 || (br >= 256 && HIGH_BITRATE.some((m) => f.includes(m)))) return "hq";
  return "normal";
}

/** @returns {HTMLImageElement|null} */
export function qualityBadge(t, size = 18) {
  if (!t || String(t.id || "").startsWith("video:")) return null;
  const tier = audioQualityTier(t);
  if (!tier) return null;
  const meta = AUDIO_TIERS[tier];
  return el("img", {
    src: `./icons/quality/audio/${meta.file}`,
    class: "quality-badge",
    alt: meta.label,
    title: meta.label,
    width: size,
    height: size,
  });
}
