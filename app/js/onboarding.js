// 新手引导：一屏讲完，按钮是真的。
// 左边是「散落的封面收拢成一座岛」的意象（有真实封面就用，没有就用占位），
// 右边一句话 + 「选择音乐文件夹」直接走真实导入流程，导入完直接进曲库。
// 首次启动自动弹出；设置 → 格式与帮助 可重新查看。
import { el, toast } from "./ui.js";
import { navigate } from "./main.js";
import { icon } from "./icons.js";
import { motionAllowed } from "./motion.js";
import { updateSettings } from "./settings-state.js";
import { store } from "./store.js";
import { api, call, coverSrc, bindCoverFallback } from "./api.js";

const APP_ICON = "./icons/sonora-app.png";
const reduced = () => !motionAllowed();

const POINTS = [
  ["check-check", "合并重复与多版本", "同一首存了 FLAC 和 MP3，留最好的，也不丢别的"],
  ["captions", "逐字歌词与全屏听歌页", "跟到句，切后台回来也不跑偏"],
  ["sliders-horizontal", "均衡器与设备曲线", "换耳机自动套用对应曲线"],
];

// 9 张卡的散落起点：写死一组略有偏移的位置，收拢时才有方向感。
const SCATTER = [
  [-38, -26, -9], [4, -34, 5], [40, -18, 11],
  [-44, 8, -6], [0, 2, -3], [46, 12, 8],
  [-30, 38, 7], [8, 44, -10], [34, 34, 4],
];
const TONES = ["a", "b", "c", "b", "c", "a", "c", "a", "b"];

export function startOnboarding() {
  if (document.querySelector("#onboarding-mask")) return;
  let busy = false;
  let done = false;

  document.documentElement.classList.add("onboarding-active");

  const mask = el("div", {
    id: "onboarding-mask",
    class: "onboarding-screen",
    role: "dialog",
    "aria-modal": "true",
    "aria-label": "欢迎使用声屿",
    tabindex: "-1",
  });

  // ---- 左侧：封面收拢成岛 ----
  const covers = (store.tracks || []).filter(track => track.cover_path).slice(0, 9);
  const shelf = el("div", { class: "ob-shelf", "aria-hidden": "true" },
    ...Array.from({ length: 9 }, (_, i) => {
      const [x, y, r] = SCATTER[i];
      const cover = covers[i];
      const picture = cover
        ? el("img", { src: coverSrc(cover.cover_path, 320), alt: "", loading: "lazy", decoding: "async" })
        : null;
      if (picture) bindCoverFallback(picture, cover.cover_path);
      const card = el("div", {
        class: `ob-card tone-${TONES[i]}`,
        style: `--sx:${x}px;--sy:${y}px;--sr:${r}deg;--i:${i}`,
      },
        el("div", { class: "ob-card-inner" },
          picture || el("span", { class: "ob-card-glyph" }, icon("disc-3"))));
      return card;
    }));

  const visual = el("div", { class: "ob-visual" },
    el("div", { class: "ob-glow", "aria-hidden": "true" }),
    el("div", { class: "ob-shelf-wrap" }, shelf),
    el("p", { class: "ob-visual-caption" }, "把散落的歌，理成一座岛"));

  // ---- 右侧：一句话 + 真按钮 ----
  const primary = el("button", { class: "btn primary ob-primary", type: "button" },
    icon("folder-plus"), el("span", {}, "选择音乐文件夹"));
  const secondary = el("button", { class: "btn ob-secondary", type: "button" }, "先看看");
  const hint = el("p", { class: "ob-hint" }, "本地运行，不联网也能听。文件不会离开这台电脑。");

  const panel = el("div", { class: "ob-panel" },
    el("h1", { class: "ob-title" }, "欢迎来到声屿"),
    el("p", { class: "ob-lead" }, "选一个文件夹，剩下的交给它：补标签、找重复、把同一首的几个版本合成一条。"),
    el("div", { class: "ob-actions" }, primary, secondary),
    hint,
    el("ul", { class: "ob-points" },
      ...POINTS.map(([glyph, title, text]) => el("li", {},
        el("span", { class: "ob-point-icon", "aria-hidden": "true" }, icon(glyph)),
        el("span", { class: "ob-point-body" }, el("b", {}, title), el("span", {}, text))))));

  const brand = el("div", { class: "ob-brand" },
    el("img", { src: APP_ICON, alt: "" }),
    el("span", { class: "ob-brand-name" }, "声屿", el("small", {}, "SONORA")));

  const skip = el("button", {
    class: "icon-btn ob-skip", type: "button", "aria-label": "跳过引导", title: "跳过引导",
  }, icon("x"));

  const shell = el("div", { class: "ob-shell" }, visual, panel);
  mask.append(shell, brand, skip);
  document.body.append(mask);

  const setBusy = value => {
    busy = value;
    mask.classList.toggle("is-busy", value);
    primary.disabled = value;
    primary.replaceChildren(
      value ? el("span", { class: "ob-spinner", "aria-hidden": "true" }) : icon("folder-plus"),
      el("span", {}, value ? "正在整理…" : "选择音乐文件夹"));
    secondary.hidden = value;
    hint.textContent = value
      ? "正在扫描文件夹、补标签、合并重复。完成后自动进入曲库。"
      : "本地运行，不联网也能听。文件不会离开这台电脑。";
  };

  const flashRows = () => {
    if (reduced()) return;
    requestAnimationFrame(() => requestAnimationFrame(() => {
      document.querySelectorAll("#track-tbody tr[data-id]").forEach(row => {
        row.classList.remove("onboarding-song-flash");
        void row.offsetWidth;
        row.classList.add("onboarding-song-flash");
        row.addEventListener("animationend", () => row.classList.remove("onboarding-song-flash"), { once: true });
      });
    }));
  };

  const finish = () => {
    if (done) return;
    done = true;
    mask.remove();
    document.documentElement.classList.remove("onboarding-active");
    document.removeEventListener("keydown", onKey, true);
    if (!store.settings.onboarding_done) updateSettings({ onboarding_done: true }).catch(() => {});
    navigate("library");
    flashRows();
  };

  const chooseFolder = async () => {
    if (busy) return;
    const path = await call(api.pickFolder);
    if (!path) return;
    setBusy(true);
    try {
      // 走和「导入音乐」完全相同的流程：扫描、去重、写库、刷新列表都在那边。
      const { importPaths } = await import("./views/library.js");
      await importPaths([path]);
      finish();
    } catch (error) {
      toast(error?.message || String(error), "error");
      setBusy(false);
    }
  };

  const onKey = event => {
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); finish(); }
  };

  primary.onclick = chooseFolder;
  secondary.onclick = finish;
  skip.onclick = finish;
  document.addEventListener("keydown", onKey, true);

  mask.focus({ preventScroll: true });
  requestAnimationFrame(() => mask.classList.add("is-in"));
}
