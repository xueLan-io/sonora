import { api, call } from "../api.js";
import { $, el, fmtTime } from "../ui.js";
import { store } from "../store.js";
import { songList } from "./song-list.js";
import { playFrom } from "./library-browser.js";
import { icon } from "../icons.js";
import { contentEntrance } from "../motion.js";
import { openRankingExport } from "../playlist-export.js";

let version = 0, rankedTracks = [], rankedRows = [], periodLabel = "累计榜";
// 排行指标：count = 播放次数，time = 播放总时长（次数 × 单曲时长估算）。
const METRIC_KEY = "sonora.rankingMetric";
let metric = localStorage.getItem(METRIC_KEY) === "time" ? "time" : "count";
let period = "total";

// 右上角分段按钮组（累计/本周、次数/时长）：按钮态是唯一真源，切完即刷新/重绘。
const bindChips = (host, attr, get, onPick) => {
  const buttons = [...host.querySelectorAll(`.ranking-chip[data-${attr}]`)];
  const paint = () => buttons.forEach(button => button.setAttribute("aria-pressed", String(button.dataset[attr] === get())));
  buttons.forEach(button => button.addEventListener("click", () => {
    onPick(button.dataset[attr]);
    paint();
  }));
  paint();
};

export const rankingView = {
  init() {
    bindChips($("#ranking-period"), "period", () => period, (value) => {
      if (period === value) return;
      period = value;
      rankingView.refresh();
    });
    bindChips($("#ranking-metric"), "metric", () => metric, (value) => {
      if (metric === value) return;
      metric = value;
      localStorage.setItem(METRIC_KEY, metric);
      paintList();
    });
    $("#ranking-refresh").onclick = () => rankingView.refresh();
    // 右上角按钮只留图标，用 title 说明用途；分享统一用柱状图图标（与"排行"语义一致）。
    $("#ranking-refresh").replaceChildren(icon("refresh-cw"));
    $("#ranking-refresh").classList.add("icon-only");
    $("#ranking-refresh").title = "刷新榜单";
    $("#ranking-refresh").setAttribute("aria-label", "刷新榜单");
    const playAll = el("button", { id: "ranking-play-all", class: "btn primary icon-only", disabled: true, title: "全部播放", "aria-label": "全部播放", onclick: () => playFrom(rankedTracks, rankedTracks.findIndex(track => track.supported)) }, icon("play"));
    const share = el("button", { id: "ranking-share", class: "btn icon-only", disabled: true, title: "分享排行图片", "aria-label": "分享排行图片", onclick: () => openRankingExport(rankedRows.map(row => ({ ...row, metric })), periodLabel, metric) }, icon("chart-no-axes-column-increasing"));
    $("#ranking-refresh").before(playAll, share);
  },
  async refresh() {
    const request = ++version;
    periodLabel = period === "week" ? "本周榜" : "累计榜";
    $("#ranking-play-all").disabled = true; $("#ranking-share").disabled = true;
    const result = await call(api.getRanking, [period]); if (request !== version) return;
    const rows = result.rows.filter(row => store.trackMap.has(row.id));
    rankedTracks = rows.map(row => store.trackMap.get(row.id));
    rankedRows = rankedTracks.map((track, i) => ({ track, count: rows[i].play_count }));
    $("#ranking-play-all").disabled = !rankedTracks.some(track => track.supported);
    $("#ranking-share").disabled = !rankedRows.length;
    paintList();
  },
};

function paintList() {
  const root = $("#ranking-list"); root.querySelector(".shared-song-list")?.dispose?.();
  // 总时长是"次数 × 单曲时长"的估算值：统计库只记录次数，没有逐次收听时长。
  const format = (n, track) => metric === "time"
    ? `约 ${fmtTime(n * (track?.duration_ms || 0))}`
    : `${n} 次`;
  const counts = rankedRows.length
    ? { map: new Map(rankedRows.map(row => [row.track.id, row.count])), format }
    : null;
  root.replaceChildren(rankedRows.length ? songList(rankedTracks, { counts, label: "收听排行榜" })
    : el("div", { class: "empty-state show" }, el("p", {}, "还没有上榜歌曲"), el("p", { class: "muted" }, period === "week" ? "本周成功播放歌曲后，会在这里记录。" : "播放歌曲后即可查看。")));
  // 榜单刷新属于数据变化：只在激活编排窗口外淡入新列表，不重跑整屏 stagger。
  contentEntrance([root.firstElementChild], root);
}
