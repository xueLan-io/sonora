// Generate Sonora's original quality badge icons — two separate families:
//   audio/ 音质：金色封顶，逐级衰减到灰（VIP → Hi-Res → ... → Normal）
//   video/ 画质：蓝色系，越高越亮（HD → FHD → 2K → 4K → 8K）
//
// Style reference (conventions only, no artwork copied): Tabler Icons (MIT).
// All artwork is original and released under MIT: app/icons/quality/LICENSE.txt
//
// Output:
//   app/icons/quality/audio/*.svg
//   app/icons/quality/video/*.svg
//   app/icons/quality/quality.svg  (sprite with all symbols)

import { mkdirSync, writeFileSync, readdirSync, unlinkSync } from "node:fs";
import { dirname, resolve, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const outDir = resolve(root, "app/icons/quality");
const audioDir = join(outDir, "audio");
const videoDir = join(outDir, "video");
mkdirSync(audioDir, { recursive: true });
mkdirSync(videoDir, { recursive: true });

// Remove legacy flat files from the previous single-family layout.
for (const f of readdirSync(outDir)) {
  if (/^quality-[\w-]+\.svg$/.test(f) || f === "quality.svg") {
    unlinkSync(join(outDir, f));
  }
}

const FRAME =
  "M5 5.5H19A2.5 2.5 0 0 1 21.5 8V16A2.5 2.5 0 0 1 19 18.5H5A2.5 2.5 0 0 1 2.5 16V8A2.5 2.5 0 0 1 5 5.5Z";

// 音质配色参考真实软件，而非臆造的"衰减色阶"：
//   Music Assistant : 浅绿=高品质有损, 绿=无损, 青=Hi-Res, 橙=低质
//   TIDAL           : 灰=Low, 青=HiFi, 橙=MAX/MQA, 金/青=高解析
//   Apple Music     : 银灰 #8E8E93=Lossless, 金 #D4A857=Dolby Atmos
//   QQ 音乐         : HiRes "小金标"
// 因此：灰=标准, 绿系=无损, 青=超品质, 橙=特殊高解析格式, 金=Hi-Res/顶级。
const AUDIO = [
  { id: "quality-vip",        label: "VIP / 臻品", mark: "VIP", color: "#FFB300" },
  { id: "quality-hires-gold", label: "Hi-Res Gold", mark: "HR", color: "#FFD166", resolution: true, star: true },
  { id: "quality-hires",      label: "Hi-Res",     mark: "HR",  color: "#D4A857", resolution: true },
  { id: "quality-mqa",        label: "MQA",        mark: "MQA", color: "#FF8C42" },
  { id: "quality-dsd",        label: "DSD",        mark: "DSD", color: "#F5A524" },
  { id: "quality-sq",         label: "SQ",         mark: "SQ",  color: "#00C2D1" },
  { id: "quality-lossless",   label: "Lossless",   mark: "L",   color: "#2DBE72", wave: true },
  { id: "quality-flac",       label: "FLAC",       mark: "FL",  color: "#34C759" },
  { id: "quality-hq",         label: "HQ",         mark: "HQ",  color: "#A8D93C" },
  { id: "quality-normal",     label: "Normal",     mark: "STD", color: "#8E8E93" },
];

// 画质：蓝色系，档位越高越亮，与音质金色系完全分开。
const VIDEO = [
  { id: "video-hd",  label: "HD",  mark: "HD",  color: "#8BA3BE" },
  { id: "video-fhd", label: "FHD", mark: "FHD", color: "#5B8FD6" },
  { id: "video-2k",  label: "2K",  mark: "2K",  color: "#3D8BFF" },
  { id: "video-4k",  label: "4K",  mark: "4K",  color: "#22B8E6" },
  { id: "video-8k",  label: "8K",  mark: "8K",  color: "#7DD3FC" },
];

function text(mark, color, { length = 12, size = 10, x = 12, y = 12.4 } = {}) {
  return (
    `<text x="${x}" y="${y}" text-anchor="middle" dominant-baseline="central" ` +
    `font-family="Arial,Helvetica,sans-serif" font-size="${size}" font-weight="700" ` +
    `textLength="${length}" lengthAdjust="spacingAndGlyphs" fill="${color}">${mark}</text>`
  );
}

function body(icon) {
  const c = icon.color;
  const parts = [`<path stroke="${c}" d="${FRAME}"/>`];

  if (icon.mark.length === 3) {
    parts.push(text(icon.mark, c, { length: 14, size: 8 }));
  } else if (icon.mark.length === 1) {
    parts.push(text(icon.mark, c, { length: 5, size: 11, x: 8.4 }));
  } else if (icon.resolution) {
    parts.push(text(icon.mark, c, { length: 11, size: 10, x: 11.2 }));
  } else {
    parts.push(text(icon.mark, c, { length: 12, size: 10 }));
  }

  if (icon.wave) {
    parts.push(`<path stroke="${c}" d="M11.4 12.2H12.2L13 10.2L14 14.6L15 11.6L16 12.2H17.8"/>`);
  }
  if (icon.resolution) {
    parts.push(`<path stroke="${c}" d="M8.6 6.8H11.2M12.8 6.8H15.4"/>`);
  }
  if (icon.star) {
    parts.push(
      `<path fill="${c}" stroke="none" d="M19.4 6.1L20 7.3L21.2 7.9L20 8.5L19.4 9.7L18.8 8.5L17.6 7.9L18.8 7.3Z"/>`,
    );
  }
  return parts.join("\n  ");
}

const ATTRS =
  'xmlns="http://www.w3.org/2000/svg" width="1em" height="1em" viewBox="0 0 24 24" ' +
  'fill="none" stroke-linecap="round" stroke-linejoin="round"';

const symbols = [];
function emit(list, dir, family) {
  for (const icon of list) {
    const inner = body(icon);
    writeFileSync(join(dir, `${icon.id}.svg`), `<svg ${ATTRS}>\n  ${inner}\n</svg>\n`, "utf8");
    symbols.push(`<symbol id="${icon.id}" viewBox="0 0 24 24">\n  ${inner}\n</symbol>`);
    console.log(`${family.padEnd(6)} ${icon.id.padEnd(22)} ${icon.color}  ${icon.label}`);
  }
}

emit(AUDIO, audioDir, "音质");
emit(VIDEO, videoDir, "画质");

writeFileSync(
  join(outDir, "quality.svg"),
  `<svg xmlns="http://www.w3.org/2000/svg">\n${symbols.join("\n")}\n</svg>\n`,
  "utf8",
);

const LICENSE = `MIT License

Copyright (c) 2026 雪岚 / xueLan-io (Sonora 声屿)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
`;
writeFileSync(join(outDir, "LICENSE.txt"), LICENSE, "utf8");

console.log(`\nGenerated ${AUDIO.length} audio + ${VIDEO.length} video icons + sprite`);
