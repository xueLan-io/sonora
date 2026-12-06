// ✨ 歌单 / 收听分享：文本清单 + 分享图片。
// 分享图只呈现内容区域（封面、名称、歌曲信息），不拍进操作按钮与提示词；
// 画布尺寸按内容动态计算，封面按原始比例完整展示，不裁切也不拉伸。
import { api, call } from "./api.js";
import { $, el, toast, openModal, closeModal, fmtTime } from "./ui.js";
import { icon } from "./icons.js";
import { store } from "./store.js";

const safeName = value => (value || "歌单").replace(/[\\/:*?"<>|]/gu, "_").slice(0, 80);
const MAX_SHARE_ROWS = 80;   // 歌单分享图最多完整展示的歌曲数
const MAX_RANKING_ROWS = 24; // 排行榜分享图带封面的行数
const WIDTH = 1080;
const PAD = 40;

function textOf(playlist, tracks) {
  return [
    `歌单：${playlist.name}`,
    `歌曲：${tracks.length} 首 · ${fmtTime(tracks.reduce((sum, t) => sum + (t.duration_ms || 0), 0))}`,
    "",
    ...tracks.map((t, i) => `${String(i + 1).padStart(2, "0")}. ${t.title || "未知歌曲"} — ${t.artist || "未知歌手"}${t.album ? ` · ${t.album}` : ""}`),
    "",
    "由 SONORA 声屿 生成",
  ].join("\n");
}

const clip = (ctx, text, max) => {
  if (ctx.measureText(text).width <= max) return text;
  let value = text;
  while (value.length > 1 && ctx.measureText(`${value}…`).width > max) value = value.slice(0, -1);
  return `${value}…`;
};

const roundRect = (ctx, x, y, width, height, radius) => {
  ctx.beginPath();
  if (ctx.roundRect) ctx.roundRect(x, y, width, height, radius);
  else {
    ctx.moveTo(x + radius, y);
    ctx.arcTo(x + width, y, x + width, y + height, radius);
    ctx.arcTo(x + width, y + height, x, y + height, radius);
    ctx.arcTo(x, y + height, x, y, radius);
    ctx.arcTo(x, y, x + width, y, radius);
    ctx.closePath();
  }
};

const wrapText = (ctx, text, maxWidth, maxLines) => {
  const lines = [];
  let line = "";
  for (const char of text) {
    if (ctx.measureText(line + char).width > maxWidth && line) {
      lines.push(line);
      line = char;
      if (lines.length === maxLines) return lines;
    } else line += char;
  }
  if (line) lines.push(line);
  return lines.slice(0, maxLines);
};

/** 宿主把封面读成 data URL，避免 asset:// 图片污染画布。 */
async function loadCover(coverPath) {
  let image = null, accent = [120, 190, 220];
  if (coverPath) {
    try {
      const img = new Image();
      img.src = await call(api.coverDataUrl, [coverPath]);
      await img.decode();
      image = img;
      const sample = document.createElement("canvas");
      sample.width = sample.height = 1;
      const sampleCtx = sample.getContext("2d");
      sampleCtx.drawImage(image, 0, 0, 1, 1);
      const [r, g, b] = sampleCtx.getImageData(0, 0, 1, 1).data;
      if (r + g + b > 24) accent = [r, g, b];
    } catch { /* 封面不可读时保持默认主色 */ }
  }
  return { image, accent };
}

function backdrop(ctx, width, height, [ar, ag, ab]) {
  const bg = ctx.createLinearGradient(0, 0, width, height);
  bg.addColorStop(0, `rgb(${Math.round(ar * .26 + 8)},${Math.round(ag * .26 + 10)},${Math.round(ab * .26 + 14)})`);
  bg.addColorStop(1, "#0f1117");
  ctx.fillStyle = bg;
  ctx.fillRect(0, 0, width, height);
  const cx = width - 200, cy = Math.min(110, height * .2), radius = Math.max(width, height) * .55;
  const glow = ctx.createRadialGradient(cx, cy, 10, cx, cy, radius);
  glow.addColorStop(0, `rgba(${ar},${ag},${ab},.16)`);
  glow.addColorStop(1, "rgba(0,0,0,0)");
  ctx.fillStyle = glow;
  ctx.fillRect(0, 0, width, height);
}

function contentCard(ctx, width, height) {
  roundRect(ctx, PAD, PAD, width - PAD * 2, height - PAD * 2, 22);
  ctx.fillStyle = "rgba(255,255,255,.045)";
  ctx.fill();
  ctx.strokeStyle = "rgba(255,255,255,.10)";
  ctx.lineWidth = 1;
  ctx.stroke();
}

/** 封面等比缩放后居中放入方框；窄图留黑边也不裁掉画面。 */
function drawCover(ctx, image, x, y, size, radius = 16) {
  ctx.save();
  roundRect(ctx, x, y, size, size, radius);
  ctx.clip();
  ctx.fillStyle = "rgba(255,255,255,.10)";
  ctx.fillRect(x, y, size, size);
  if (image) {
    const ratio = Math.min(size / image.naturalWidth, size / image.naturalHeight);
    const w = image.naturalWidth * ratio, h = image.naturalHeight * ratio;
    ctx.drawImage(image, x + (size - w) / 2, y + (size - h) / 2, w, h);
  }
  ctx.restore();
}

function brand(ctx, x, y, accent) {
  ctx.textAlign = "right";
  ctx.fillStyle = `rgba(${accent.join(",")},.85)`;
  ctx.font = "600 13px system-ui, sans-serif";
  ctx.fillText("SONORA", x, y);
  ctx.textAlign = "left";
}

function watermark(ctx, x, y, show) {
  if (!show) return;
  ctx.save();
  ctx.textAlign = "right";
  ctx.globalAlpha = .35;
  ctx.fillStyle = "#ffffff";
  ctx.font = "12px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText("SONORA 声屿", x, y);
  ctx.restore();
}

function finish(canvas) {
  try {
    return canvas.toDataURL("image/png").split(",")[1] || "";
  } catch {
    throw new Error("分享图生成失败：画布被外部资源污染，请换一张封面重试");
  }
}

function makeCanvas(height) {
  const canvas = document.createElement("canvas");
  canvas.width = WIDTH;
  canvas.height = Math.max(1, Math.ceil(height));
  return canvas;
}

/** 歌单分享图：高度随歌曲数增长，尽量完整展示，封面等比呈现。 */
async function playlistImageOf(playlist, tracks, coverPath, withWatermark) {
  const { image: cover, accent } = await loadCover(coverPath);
  const measure = makeCanvas(1).getContext("2d");
  measure.font = "16px 'Microsoft YaHei', system-ui, sans-serif";
  const description = (playlist.description || "").trim();
  const descLines = description ? wrapText(measure, description, 660, 3) : [];

  const coverSize = 280;
  const coverX = PAD + 32, coverY = PAD + 32;
  const textX = coverX + coverSize + 36;
  const rightX = WIDTH - PAD - 32;
  const textMax = rightX - textX;
  const titleY = coverY + 52, metaY = titleY + 42, descY = metaY + 34;
  const dividerY = Math.max(coverY + coverSize + 28, descY + (descLines.length ? descLines.length * 26 - 10 : 0) + 22);
  const rowTop = dividerY + 30, rowH = 46;
  const shown = tracks.slice(0, MAX_SHARE_ROWS);
  const tail = tracks.length > shown.length ? 36 : 0;
  const height = rowTop + shown.length * rowH + tail + 84;
  const canvas = makeCanvas(height);
  const ctx = canvas.getContext("2d");
  const [ar, ag, ab] = accent;

  backdrop(ctx, WIDTH, height, accent);
  contentCard(ctx, WIDTH, height);
  drawCover(ctx, cover, coverX, coverY, coverSize);
  brand(ctx, rightX, PAD + 42, accent);

  ctx.fillStyle = "#ffffff";
  ctx.font = "600 38px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText(clip(ctx, playlist.name || "我的歌单", textMax), textX, titleY);
  ctx.fillStyle = "rgba(255,255,255,.62)";
  ctx.font = "18px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText(`${tracks.length} 首歌曲 · ${fmtTime(tracks.reduce((sum, t) => sum + (t.duration_ms || 0), 0))}`, textX, metaY);
  if (descLines.length) {
    ctx.font = "16px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillStyle = "rgba(255,255,255,.45)";
    descLines.forEach((line, i) => ctx.fillText(line, textX, descY + i * 26));
  }
  ctx.fillStyle = "rgba(255,255,255,.12)";
  ctx.fillRect(coverX, dividerY, rightX - coverX, 1);

  const rankX = PAD + 40, titleX = rankX + 48, artistX = 560;
  for (let i = 0; i < shown.length; i++) {
    const t = shown[i], y = rowTop + i * rowH + 30;
    if (i % 2 === 0) {
      roundRect(ctx, PAD + 24, y - 27, WIDTH - (PAD + 24) * 2, 42, 10);
      ctx.fillStyle = "rgba(255,255,255,.035)";
      ctx.fill();
    }
    ctx.fillStyle = `rgba(${ar},${ag},${ab},.85)`;
    ctx.font = "600 14px system-ui, sans-serif";
    ctx.fillText(String(i + 1).padStart(2, "0"), rankX, y);
    ctx.fillStyle = "#ffffff";
    ctx.font = "18px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillText(clip(ctx, t.title || "未知歌曲", artistX - titleX - 24), titleX, y);
    ctx.fillStyle = "rgba(255,255,255,.55)";
    ctx.font = "15px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillText(clip(ctx, `${t.artist || "未知歌手"}${t.album ? ` · ${t.album}` : ""}`, rightX - artistX - 24), artistX, y);
    ctx.fillStyle = "rgba(255,255,255,.65)";
    ctx.font = "14px system-ui, sans-serif";
    ctx.textAlign = "right";
    ctx.fillText(fmtTime(t.duration_ms || 0), rightX, y);
    ctx.textAlign = "left";
  }
  if (tail) {
    ctx.fillStyle = "rgba(255,255,255,.42)";
    ctx.font = "14px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillText(`还有 ${tracks.length - shown.length} 首，完整清单可导出文本`, rankX, rowTop + shown.length * rowH + 18);
  }
  watermark(ctx, rightX, height - PAD - 28, withWatermark);
  return finish(canvas);
}

/** 单曲收听分享：大封面 + 「我听了这首歌 N 次」。 */
export async function playCountImageOf(track, count, withWatermark, meta = "") {
  const height = 980;
  const { image: cover, accent } = await loadCover(track?.cover_path);
  const canvas = makeCanvas(height);
  const ctx = canvas.getContext("2d");
  const [ar, ag, ab] = accent;
  backdrop(ctx, WIDTH, height, accent);
  contentCard(ctx, WIDTH, height);
  brand(ctx, WIDTH - PAD - 32, PAD + 42, accent);

  ctx.textAlign = "center";
  ctx.fillStyle = "rgba(255,255,255,.55)";
  ctx.font = "18px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText("我的收听记录", WIDTH / 2, PAD + 64);
  ctx.textAlign = "left";
  drawCover(ctx, cover, (WIDTH - 420) / 2, 150, 420, 26);

  ctx.textAlign = "center";
  ctx.fillStyle = "#ffffff";
  ctx.font = "600 44px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText(clip(ctx, track?.title || "未知歌曲", WIDTH - 180), WIDTH / 2, 668);
  ctx.fillStyle = "rgba(255,255,255,.62)";
  ctx.font = "24px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText(clip(ctx, track?.artist || "未知歌手", WIDTH - 180), WIDTH / 2, 716);
  ctx.fillStyle = `rgba(${ar},${ag},${ab},.95)`;
  ctx.font = "700 56px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText(`我听了这首歌 ${Math.max(0, Number(count) || 0)} 次`, WIDTH / 2, 826);
  if (meta) {
    ctx.fillStyle = "rgba(255,255,255,.45)";
    ctx.font = "18px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillText(meta, WIDTH / 2, 872);
  }
  ctx.textAlign = "left";
  watermark(ctx, WIDTH - PAD - 32, height - PAD - 28, withWatermark);
  return finish(canvas);
}

/** 收听排行分享：名次 + 封面 + 歌名/歌手 + 播放次数，高度随榜长增长。 */
export async function rankingImageOf(rows, periodLabel, withWatermark) {
  const shown = rows.slice(0, MAX_RANKING_ROWS);
  const coverCache = new Map();
  await Promise.all([...new Set(shown.map(row => row.track?.cover_path).filter(Boolean))].map(async path => {
    try { coverCache.set(path, (await loadCover(path)).image); } catch { /* 单张失败用色块占位 */ }
  }));
  const firstAccent = rows.find(row => row.track?.cover_path);
  const { accent } = firstAccent ? await loadCover(firstAccent.track.cover_path) : { accent: [120, 190, 220] };
  const rowH = 74, thumb = 52;
  const headerH = 244;
  const height = headerH + shown.length * rowH + 84;
  const canvas = makeCanvas(height);
  const ctx = canvas.getContext("2d");
  const [ar, ag, ab] = accent;
  const rightX = WIDTH - PAD - 32;

  backdrop(ctx, WIDTH, height, accent);
  contentCard(ctx, WIDTH, height);
  brand(ctx, rightX, PAD + 42, accent);
  ctx.fillStyle = "#ffffff";
  ctx.font = "600 46px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText("收听排行榜", PAD + 40, 150);
  ctx.fillStyle = `rgba(${ar},${ag},${ab},.9)`;
  ctx.font = "20px 'Microsoft YaHei', system-ui, sans-serif";
  ctx.fillText(`${periodLabel || "累计"} · ${rows.length} 首上榜歌曲`, PAD + 40, 190);
  ctx.fillStyle = "rgba(255,255,255,.12)";
  ctx.fillRect(PAD + 40, 218, rightX - PAD - 40, 1);

  shown.forEach((row, i) => {
    const y = headerH + i * rowH;
    const track = row.track || {};
    if (i % 2 === 0) {
      roundRect(ctx, PAD + 24, y, WIDTH - (PAD + 24) * 2, rowH - 6, 10);
      ctx.fillStyle = "rgba(255,255,255,.035)";
      ctx.fill();
    }
    ctx.fillStyle = i < 3 ? `rgba(${ar},${ag},${ab},.95)` : "rgba(255,255,255,.45)";
    ctx.font = `600 ${i < 3 ? 22 : 18}px system-ui, sans-serif`;
    ctx.fillText(String(i + 1).padStart(2, "0"), PAD + 40, y + 34);
    drawCover(ctx, coverCache.get(track.cover_path) || null, PAD + 96, y + 7, thumb, 10);
    ctx.fillStyle = "#ffffff";
    ctx.font = "19px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillText(clip(ctx, track.title || "未知歌曲", 420), PAD + 164, y + 27);
    ctx.fillStyle = "rgba(255,255,255,.55)";
    ctx.font = "15px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillText(clip(ctx, track.artist || "未知歌手", 420), PAD + 164, y + 53);
    ctx.fillStyle = `rgba(${ar},${ag},${ab},.95)`;
    ctx.font = "600 20px system-ui, sans-serif";
    ctx.textAlign = "right";
    ctx.fillText(`${Math.max(0, Number(row.count) || 0)} 次`, rightX, y + 40);
    ctx.textAlign = "left";
  });
  if (rows.length > shown.length) {
    ctx.fillStyle = "rgba(255,255,255,.42)";
    ctx.font = "14px 'Microsoft YaHei', system-ui, sans-serif";
    ctx.fillText(`仅展示前 ${shown.length} 名`, PAD + 40, headerH + shown.length * rowH + 22);
  }
  watermark(ctx, rightX, height - PAD - 28, withWatermark);
  return finish(canvas);
}

/** 通用分享弹窗：统一预览、水印开关与导出动作。 */
function openShareExport({ title, filename, image, text, primary = "导出图片" }) {
  const watermark = el("input", { type: "checkbox", "aria-label": "分享图片带应用水印" });
  watermark.checked = true;
  const preview = el("img", { class: "export-preview", alt: "分享图预览" });
  const body = el("div", { class: "export-share" },
    el("div", { class: "export-preview-wrap" }, preview, el("span", { class: "muted small" }, "分享图预览 · 仅内容区域")),
    el("label", { class: "setting-row" }, el("span", {}, "分享图片带水印"), watermark),
    el("div", { class: "export-share-actions" },
      ...(text ? [el("button", { class: "btn", onclick: () => run("text") }, icon("file-text"), "导出文本")] : []),
      el("button", { class: "btn primary", onclick: () => run("image") }, icon("image"), primary)));
  const run = async kind => {
    try {
      const data = kind === "text" ? text() : await image(watermark.checked);
      const saved = await call(api.saveExportFile, [`${safeName(filename)}.${kind === "text" ? "txt" : "png"}`, data, kind === "image"]);
      closeModal();
      if (saved) toast(`已导出到 ${saved}`, "info", 6000);
    } catch (error) {
      if (!error.reported) toast(String(error), "error");
    }
  };
  openModal(title, body);
  const refreshPreview = async () => {
    try {
      const data = await image(watermark.checked);
      preview.src = `data:image/png;base64,${data}`;
    } catch { preview.removeAttribute("src"); }
  };
  watermark.onchange = refreshPreview;
  refreshPreview();
  requestAnimationFrame(() => $("input", body)?.focus());
}

export function openPlaylistExport(playlist, tracks, coverPath = "") {
  if (!tracks.length) { toast("歌单还没有歌曲", "error"); return; }
  openShareExport({
    title: "导出歌单",
    filename: playlist.name,
    text: () => textOf(playlist, tracks),
    image: show => playlistImageOf(playlist, tracks, coverPath, show),
  });
}

export function openRankingExport(rows, periodLabel = "累计") {
  if (!rows.length) { toast("排行榜还没有歌曲", "error"); return; }
  openShareExport({
    title: "分享收听排行",
    filename: `收听排行-${periodLabel}`,
    image: show => rankingImageOf(rows, periodLabel, show),
  });
}

export function openPlayCountExport(track, meta = "") {
  if (!track) return;
  const count = Number(store.stats.get(track.id)?.play_count) || 0;
  openShareExport({
    title: "分享收听次数",
    filename: `${track.title || "歌曲"}-收听次数`,
    image: show => playCountImageOf(track, count, show, meta),
  });
}
