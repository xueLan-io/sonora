// 新手引导：欢迎幻灯片弹窗。首次启动自动弹出（Settings.onboarding_done），
// 可在 设置 → 格式与帮助 重新查看；跳过与完成都会标记完成。
import { el } from "./ui.js";
import { icon } from "./icons.js";
import { arrive, motionAllowed } from "./motion.js";
import { updateSettings } from "./settings-state.js";
import { store } from "./store.js";

const SLIDES = [
  {
    icon: "sparkles", title: "欢迎使用声屿",
    body: "一款绿色便携的本地音乐播放器：不联网也能完整使用，把「导入 — 整理 — 听歌」做成一条顺滑的流水线。",
    points: [["library", "本地曲库：所有数据都保存在本地"], ["file-key", "KGG 加密歌曲导入时自动解密"], ["audio-lines", "无损播放 · 逐字歌词 · 全屏听歌页"]],
  },
  {
    icon: "folder-plus", title: "导入与整理",
    body: "右上角「导入音乐」把一切收进来：",
    points: [["folder-plus", "添加文件或整个文件夹"], ["check-check", "标签补全 · 同曲按音质自动合并"], ["folder-search", "文件失效自动检测与一键修复"]],
  },
  {
    icon: "disc-3", title: "听歌页",
    body: "播放时点左下角封面进入全屏听歌页：",
    points: [["captions", "逐字歌词与翻译，点击歌词定位"], ["palette", "七种背景模式与自定义图片"], ["sliders-horizontal", "循环 · 变速 · 睡眠定时 · AB 循环"], ["mouse-pointer-2", "桌面歌词（穿透下工具条仍可点）"]],
  },
  {
    icon: "list-music", title: "歌单与整理",
    body: "左侧可以新建普通歌单，或按规则自动更新的智能歌单：",
    points: [["heart", "收藏与 0–5 评分，列表里右键直达"], ["list-checks", "右键菜单批量管理队列与歌单"], ["clapperboard", "MV 绑定与视频播放"]],
  },
  {
    icon: "puzzle", title: "插件与设置",
    body: "在线歌词、封面与歌手信息由扩展插件提供，在 设置 → 插件管理 里开关与导入：",
    points: [["settings", "外观 · 播放 · 歌词全面可调"], ["keyboard", "托盘行为与全局快捷键"], ["circle-help", "本引导可在 设置 → 格式与帮助 重新查看"]],
  },
];

export function startOnboarding() {
  if (document.querySelector("#onboarding-mask")) return;
  let index = 0;
  const slide = el("div", { class: "onboarding-slide" });
  const dots = el("div", { class: "onboarding-dots", "aria-label": "引导进度" });
  const prev = el("button", { class: "btn", type: "button" }, "上一步");
  const next = el("button", { class: "btn primary", type: "button" }, "下一步");
  const skip = el("button", { class: "icon-btn onboarding-skip", type: "button", "aria-label": "跳过引导", title: "跳过引导" }, icon("x"));
  const card = el("section", { class: "onboarding-card glass" }, skip, slide,
    el("footer", { class: "onboarding-footer" }, prev, dots, next));
  const mask = el("div", { id: "onboarding-mask", role: "dialog", "aria-modal": "true", "aria-label": "声屿新手引导" }, card);
  document.body.append(mask);

  const paint = () => {
    const s = SLIDES[index];
    slide.replaceChildren(
      el("div", { class: "onboarding-glyph", "aria-hidden": "true" }, icon(s.icon)),
      el("h2", {}, s.title),
      el("p", { class: "onboarding-body" }, s.body),
      el("ul", { class: "onboarding-points" }, ...s.points.map(([glyph, text]) =>
        el("li", {}, el("span", { class: "onboarding-point-icon", "aria-hidden": "true" }, icon(glyph)), el("span", {}, text)))));
    dots.replaceChildren(...SLIDES.map((_, i) => el("button", {
      class: "onboarding-dot", type: "button", "aria-label": `第 ${i + 1} 页，共 ${SLIDES.length} 页`,
      onclick: () => { index = i; paint(); },
    })));
    [...dots.children].forEach((dot, i) => dot.setAttribute("aria-current", String(i === index)));
    prev.disabled = index === 0;
    next.textContent = index === SLIDES.length - 1 ? "开始使用" : "下一步";
    if (motionAllowed()) arrive(slide, { duration: 220, dy: 10 });
    next.focus({ preventScroll: true });
  };
  const go = delta => {
    const target = index + delta;
    if (target < 0 || target >= SLIDES.length) return;
    index = target; paint();
  };
  const finish = () => {
    const remove = () => { document.removeEventListener("keydown", onKey, true); mask.remove(); };
    if (motionAllowed()) {
      mask.style.pointerEvents = "none";
      mask.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 160, easing: "ease-in", fill: "forwards" })
        .finished.then(remove, remove);
    } else remove();
    // 跳过与完成都标记完成，避免下次启动再弹
    if (!store.settings.onboarding_done) updateSettings({ onboarding_done: true }).catch(() => {});
  };
  const onKey = event => {
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); finish(); }
    else if (event.key === "ArrowRight") { event.preventDefault(); go(1); }
    else if (event.key === "ArrowLeft") { event.preventDefault(); go(-1); }
  };
  skip.onclick = () => finish();
  prev.onclick = () => go(-1);
  next.onclick = () => (index === SLIDES.length - 1 ? finish() : go(1));
  document.addEventListener("keydown", onKey, true);
  mask.addEventListener("click", event => { if (event.target === mask) finish(); });
  paint();
}
