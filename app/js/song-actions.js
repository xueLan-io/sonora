import { api, call } from "./api.js";
import { store } from "./store.js";
import { el, openModal, closeModal, toast, fmtTime, fmtSize } from "./ui.js";
import { openRelocation } from "./relocation.js";
import { openClipEditor } from "./clip-editor.js";
import { openPlayCountExport } from "./playlist-export.js";
import { icon } from "./icons.js";

// 顶部横排图标（Win11 风格）：只放 4 个真正高频的，保持窄——图标条越宽，菜单越像工具条。
// 加入队列 / 添加到歌单下移到竖排首行；其余按主题收进 2 个子菜单，
// 整条菜单稳定在「图标条 + 5 行」，约 260px。
const TILES = [
  { match: /^播放/, icon: "play", short: "播放" },
  { match: /^下一首播放$/, icon: "skip-forward", short: "下一首" },
  { match: /^(取消)?收藏$/, icon: "heart", short: "收藏" },
  { match: /^评分/, icon: "star", short: "评分" },
];
const GROUPS = [
  { label: "歌曲信息", icon: "file-text", match: /标签|封面|详情|分享|评分/ },
  { label: "文件与歌词", icon: "folder-open", match: /路径|目录|定位|MV|片段|诊断|频谱|歌词/ },
];
// 竖排里少数几个动作也给图标：和子菜单行对齐，扫一眼就知道是什么。
const rowIcon = label => (/^加入队列末尾$/.test(label) ? "list-music" : /歌单/.test(label) ? "list-plus" : "");

export function compactSongMenu(items) {
  const picked = [], common = [], destructive = [];
  const groups = GROUPS.map(group => ({ ...group, children: [] }));
  for (const item of items) {
    if (!item || item === "-") continue;
    if (item.danger) { destructive.push(item); continue; }
    const index = TILES.findIndex(tile => tile.match.test(item.label));
    if (index >= 0) { picked.push({ index, item }); continue; }
    const group = groups.find(group => group.match.test(item.label));
    if (group) group.children.push(item); else common.push(item);
  }
  const tiles = picked
    .sort((a, b) => a.index - b.index)
    .map(({ index, item }) => ({ ...item, tile: true, icon: item.icon || TILES[index].icon, shortLabel: TILES[index].short }));
  const rows = [...common, ...groups.filter(group => group.children.length).map(group => ({
    label: group.label,
    icon: group.icon,
    children: group.children,
  })), ...destructive].map(row => (row.icon || row.danger ? row : { ...row, icon: rowIcon(row.label) }));
  // 分段用留白，不画横线：只有第一行不加，避免和图标条下的那条线叠在一起。
  const menu = [...tiles];
  rows.forEach((row, index) => menu.push(index ? { ...row, section: true } : row));
  return menu;
}

/** 评分弹窗：0–5 分（0 为清除）。写回 store.stats；onDone 供列表刷新。 */
export function openRatingDialog(track, onDone) {
  if (!track) return;
  const current = store.stats.get(track.id)?.rating || 0;
  const caption = el("span", { class: "rating-caption muted small" }, current ? `当前 ${current} / 5` : "还没有评分");
  const set = async (r) => {
    try {
      const stats = await call(api.setRating, [track.id, r]);
      store.stats.set(track.id, stats);
      closeModal();
      onDone?.();
    } catch (error) {
      toast(error?.message || String(error), "error");
    }
  };
  const stars = el("div", { class: "rating-stars", role: "group", "aria-label": "评分（点击星星）" },
    ...[1, 2, 3, 4, 5].map(r => el("button", {
      class: `rating-star${r <= current ? " filled" : ""}`,
      type: "button",
      "aria-label": `给 ${r} 星`,
      "aria-pressed": String(r === current),
      onclick: () => set(r),
      onmouseenter: () => {
        caption.textContent = `${r} / 5`;
        [...stars.children].forEach((s, i) => s.classList.toggle("preview", i < r));
      },
    }, icon("star"))));
  stars.addEventListener("mouseleave", () => {
    caption.textContent = current ? `当前 ${current} / 5` : "还没有评分";
    [...stars.children].forEach(s => s.classList.remove("preview"));
  });
  openModal("歌曲评分", el("div", { class: "rating-dialog" },
    el("p", { class: "muted small" }, track.title || "这首歌曲"),
    stars,
    el("div", { class: "rating-dialog-foot" }, caption,
      el("button", { class: "btn", disabled: !current, onclick: () => set(0) }, "清除评分"))));
}

export function fileActions(track) {
  return [
    { label: "歌曲详情与文件路径", icon: "file-audio", action: () => openTrackDetails(track) },
    { label: "复制完整路径", icon: "copy", action: async () => { await call(api.copyPath, [track.path]); toast("已复制完整路径"); } },
    { label: "打开所在目录", icon: "folder-open", action: () => call(api.reveal, [track.path]) },
    { label: "重新定位文件…", icon: "folder-search", action: () => openRelocation(track) },
    { label: "绑定 / 播放 MV…", icon: "clapperboard", action: async () => { const { chooseMv } = await import("./views/media.js"); await chooseMv(track); } },
    { label: "导入歌词（QRC / TTML / YRC / LRC）…", icon: "captions", action: () => importTrackLyrics(track) },
    { label: "剪取片段…", icon: "scissors", action: () => openClip(track) },
    { label: "分享收听次数…", icon: "download", action: () => openPlayCountExport(track) },
  ];
}

export async function importTrackLyrics(track) {
  if (!track) return;
  const result = await call(api.importLyrics, [track.id]);
  if (result) { document.dispatchEvent(new CustomEvent("lyrics-changed", { detail: track.id })); toast("歌词已导入并保存"); }
}

export async function openTrackDetails(track) {
  const status = await call(api.pathStatus, [track.path]);
  const path = el("textarea", { class: "full-path", readonly: true, rows: 3, "aria-label": "歌曲完整路径" }, track.path);
  const field = (label, value) => el("div", { class: "detail-field" }, el("span", { class: "muted" }, label), el("span", {}, value || "—"));
  openModal("歌曲详情", el("div", { class: "track-details" },
    field("歌名", track.title), field("歌手", track.artist), field("专辑", track.album),
    field("音频", `${track.format} · ${track.sample_rate} Hz · ${track.channels} 声道${track.bit_depth ? ` · ${track.bit_depth} bit` : ""}`),
    field("时长与大小", `${fmtTime(track.duration_ms)} · ${fmtSize(track.file_size)}`),
    el("label", {}, "完整路径"), path,
    el("p", { class: status.exists ? "muted small" : "path-error", role: "status" }, status.exists ? "文件可用" : "文件已失效或磁盘不可访问；收藏和歌单关联保留。"),
    el("div", { class: "modal-actions" },
      el("button", { class: "btn", onclick: async () => { await call(api.copyPath, [track.path]); toast("已复制路径"); } }, "复制路径"),
      el("button", { class: "btn", disabled: !status.exists, onclick: () => call(api.reveal, [track.path]) }, "打开所在目录"),
      el("button", { class: "btn", onclick: () => openRelocation(track) }, "重新定位"))));
}

export function openClip(track) {
  openClipEditor(track);
}
