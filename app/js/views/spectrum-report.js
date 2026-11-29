// 假无损检测报告：展示抽样平均频谱、高频截止与判定说明。
import { api, call } from "../api.js";
import { el, openModal } from "../ui.js";
import { toolSection } from "../tool-ui.js";

const VERDICTS = {
  lossless_plausible: { cls: "ok", hint: "高频延伸到奈奎斯特附近" },
  suspicious_lossy: { cls: "danger", hint: "高频提前截止且落差陡峭" },
  inconclusive: { cls: "warn", hint: "证据不足以确认" },
  lossy_source: { cls: "muted", hint: "不适用假无损判定" },
};

const khz = (hz) => `${(hz / 1000).toFixed(1)} kHz`;
const percent = (value) => `${Math.round(value * 100)}%`;
const metric = (label, value) =>
  el("div", { class: "diagnostic-metric" }, el("small", { class: "muted" }, label), el("strong", {}, value));

function render(report) {
  const meta = VERDICTS[report.verdict] ?? VERDICTS.inconclusive;
  const bars = el(
    "div",
    { class: "spectrum-bars", role: "img", "aria-label": "抽样窗口的平均频谱分布" },
    ...report.bands.map((band) => {
      const height = Math.max(2, Math.min(100, ((band.level_db + 80) / 80) * 100));
      return el("span", {
        class: "spectrum-bar",
        style: `height:${height.toFixed(1)}%`,
        title: `${Math.round(band.center_hz)} Hz：${band.level_db.toFixed(1)} dB`,
      });
    }),
  );
  const summary = el(
    "div",
    { class: `verdict-badge ${meta.cls}` },
    el("strong", {}, report.verdict_text),
    el("span", {}, report.summary),
  );
  return el(
    "div",
    { class: "lossless-report" },
    summary,
    el(
      "div",
      { class: "tool-form-grid" },
      metric("有效高频截止", report.effective_cutoff_hz > 0 ? khz(report.effective_cutoff_hz) : "未检测到"),
      metric("截止 / 奈奎斯特", `${percent(report.cutoff_ratio)}（${khz(report.nyquist_hz)}）`),
      metric("截止后落差", `${report.wall_drop_db.toFixed(1)} dB`),
      metric("置信度", `${percent(report.confidence)} · ${meta.hint}`),
      metric("抽样窗口", `${report.windows} 段 · ${(report.analyzed_ms / 1000).toFixed(1)} 秒`),
      metric("源格式", `${report.container || "未知"} · ${report.nominal_sample_rate} Hz · ${report.channels} 声道`),
    ),
    toolSection(
      "频谱分布（1/6 倍频程）",
      bars,
      el(
        "p",
        { class: "muted small" },
        "参考电平取 1–4 kHz 中位能量（0 dB）；柱高按 -80…0 dB 映射。柱越靠右代表越高频。",
      ),
    ),
    toolSection(
      "判定说明",
      el(
        "p",
        { class: "muted small" },
        `${report.decoder === "ffmpeg" ? "随包 FFmpeg" : "内置解码器"}解码 · 分析 ${report.frames_analyzed} 帧平均功率谱。`,
      ),
      ...report.notes.map((note) => el("p", { class: "muted small" }, note)),
    ),
  );
}

export async function openLosslessCheck(track) {
  const body = el(
    "div",
    { class: "lossless-report" },
    el("p", { class: "muted small" }, "正在通过 FFmpeg 抽样解码并分析高频截止，请稍候…"),
  );
  openModal(`频谱 / 假无损检测 · ${track.title}`, body);
  try {
    const report = await call(api.analyzeAudioLossless, [track.id]);
    body.replaceChildren(render(report));
  } catch (error) {
    body.replaceChildren(
      el("p", { class: "muted small" }, `分析失败：${error?.message ?? error}`),
    );
  }
}
