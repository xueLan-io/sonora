import { api, call } from "../api.js";
import { $, el } from "../ui.js";
import { store } from "../store.js";
import { songList } from "./song-list.js";
import { playFrom } from "./library-browser.js";
import { icon } from "../icons.js";
import { arrive } from "../motion.js";
import { openRankingExport } from "../playlist-export.js";

let version = 0, rankedTracks = [], rankedRows = [], periodLabel = "累计";
export const rankingView = {
  init() {
    $("#ranking-period").onchange = () => rankingView.refresh(); $("#ranking-refresh").onclick = () => rankingView.refresh();
    $("#ranking-refresh").before(
      el("button", { id: "ranking-play-all", class: "btn primary", disabled: true, onclick: () => playFrom(rankedTracks, rankedTracks.findIndex(track => track.supported)) }, icon("play"), "全部播放"),
      el("button", { id: "ranking-share", class: "btn", disabled: true, title: "把收听排行导出为分享图片", onclick: () => openRankingExport(rankedRows, periodLabel) }, icon("image"), "分享排行"));
  },
  async refresh() {
    const request = ++version; const period = $("#ranking-period").value;
    periodLabel = $("#ranking-period").selectedOptions[0]?.textContent || (period === "week" ? "本周榜" : "累计榜");
    $("#ranking-play-all").disabled = true; $("#ranking-share").disabled = true;
    const result = await call(api.getRanking, [period]); if (request !== version) return;
    const rows = result.rows.filter(row => store.trackMap.has(row.id));
    rankedTracks = rows.map(row => store.trackMap.get(row.id));
    rankedRows = rankedTracks.map((track, i) => ({ track, count: rows[i].play_count }));
    $("#ranking-play-all").disabled = !rankedTracks.some(track => track.supported);
    $("#ranking-share").disabled = !rankedRows.length;
    const root = $("#ranking-list"); root.querySelector(".shared-song-list")?.dispose?.();
    root.replaceChildren(rows.length ? songList(rows.map(row => store.trackMap.get(row.id)), { counts: new Map(rows.map(r => [r.id, r.play_count])), label: "收听排行榜" })
      : el("div", { class: "empty-state show" }, el("p", {}, "还没有上榜歌曲"), el("p", { class: "muted" }, period === "week" ? "本周成功播放歌曲后，会在这里记录。" : "播放歌曲后即可查看。")));
    // 容器级入场（虚拟行 reconcile 不碰行节点）
    arrive(root.firstElementChild, { duration: 260, dy: 8 });
  },
};
