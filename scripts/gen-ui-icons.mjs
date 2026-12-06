// Vendor a small, offline Lucide sprite instead of loading a web font or CDN.
import { readFileSync, writeFileSync, mkdirSync, copyFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { resolve, dirname } from "node:path";
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const names = [
  "house",
  "file-key", "image", "clapperboard", "tags", "scissors", "list-filter", "headphones", "file-text", "panels-top-left", "file-plus-2", "external-link", "copy", "link", "unlink", "radar", "folder-input", "scan-search", "columns-3", "image-plus", "monitor", "chart-no-axes-column-increasing", "list-video", "circle-check", "folder-open", "arrow-up-down", "timer", "chevrons-up-down", "wand-sparkles", "circle-help", "check-check",
  "rotate-cw", "picture-in-picture-2", "captions",
  "music",
  "film",
  "trophy",
  "square-pen",
  "user-round",
  "library",
  "heart",
  "star",
  "history",
  "plus",
  "settings",
  "sliders-horizontal",
  "cast",
  "list-music",
  "sparkles",
  "more-horizontal",
  "ellipsis-vertical",
  "refresh-cw",
  "play",
  "pause",
  "skip-back",
  "skip-forward",
  "volume-2",
  "volume-x",
  "shuffle",
  "repeat",
  "repeat-1",
  "arrow-right",
  "x",
  "chevron-down",
  "grip-vertical",
  "arrow-up",
  "arrow-down",
  "arrow-left",
  "trash-2",
  "folder-plus",
  "check",
  "search",
  "list-checks",
  "arrow-down-wide-narrow",
  "palette",
  "keyboard",
  "maximize",
  "disc-3",
  "audio-lines",
  "triangle-alert",
  "list-plus",
  "clock",
  "minus",
  "square",
  "download",
  "languages",
  "folder-search",
  "lock-open", "lock-keyhole", "mouse-pointer-2", "grip",
  "undo-2", "scan-line", "maximize-2", "minimize", "arrow-up-right", "file-audio",
  "locate-fixed", "crosshair", "puzzle",
];
const symbols = names.map((name) => {
  const svg = readFileSync(
    resolve(root, "node_modules/lucide-static/icons", `${name}.svg`),
    "utf8",
  );
  return `<symbol id="${name}" viewBox="0 0 24 24">${svg.replace(/^[\s\S]*?<svg[^>]*>/, "").replace(/<\/svg>[\s\S]*$/, "")}</symbol>`;
});
mkdirSync(resolve(root, "app/icons"), { recursive: true });
writeFileSync(
  resolve(root, "app/icons/lucide.svg"),
  `<svg xmlns="http://www.w3.org/2000/svg">${symbols.join("\n")}</svg>\n`,
);
copyFileSync(
  resolve(root, "node_modules/lucide-static/LICENSE"),
  resolve(root, "app/icons/LICENSE-Lucide.txt"),
);
console.log(`Vendored ${names.length} Lucide icons`);
