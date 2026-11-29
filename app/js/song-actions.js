import { api, call } from "./api.js";
import { store } from "./store.js";
import { el, openModal, toast, fmtTime, fmtSize } from "./ui.js";
import { openRelocation } from "./relocation.js";
import { openClipEditor } from "./clip-editor.js";

export function compactSongMenu(items) {
  const common = [], destructive = [];
  const groups = [
    { label: "歌曲资料", match: /标签|封面|评分|歌曲详情/, children: [] },
    { label: "歌词", match: /歌词/, children: [] },
    { label: "文件与位置", match: /路径|所在目录|定位文件/, children: [] },
    { label: "更多工具", match: /MV|片段|诊断|频谱|假无损|上移|下移/, children: [] },
  ];
  for (const item of items) {
    if (item === "-") continue;
    if (item.danger) { destructive.push(item); continue; }
    // pin：高频动作保持顶层直达——听歌中随手评分不该埋进“歌曲资料”子菜单。
    if (item.pin) { common.push(item); continue; }
    const group = groups.find(group => group.match.test(item.label));
    if (group) group.children.push(item); else common.push(item);
  }
  return [...common, "-", ...groups.filter(group => group.children.length), ...(destructive.length ? ["-", ...destructive] : [])];
}

/** 评分弹窗：0–5 分（0 为清除）。写回 store.stats；onDone 供列表刷新。 */
export function openRatingDialog(track, onDone) {
  if (!track) return;
  openModal("歌曲评分", el("div", { class: "rating-picker" },
    ...[0, 1, 2, 3, 4, 5].map(r => el("button", { class: "btn", onclick: async () => {
      const stats = await call(api.setRating, [track.id, r]);
      store.stats.set(track.id, stats);
      closeModal();
      onDone?.();
    } }, r ? `${r} / 5` : "清除评分"))));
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
