// 版本更新页：升级后弹一次。
// 文案与截图集中在 release-notes.js，这里只负责排版与交互：
// 左边四个方向（可点，也可自动轮播），右边对应的实机截图；底部可展开完整清单。
import { $, el } from "./ui.js";
import { icon } from "./icons.js";
import { motionAllowed } from "./motion.js";
import { updateSettings } from "./settings-state.js";
import { store } from "./store.js";
import { RELEASE, TOTAL_CHANGES, VERSION } from "./release-notes.js";

const reduced = () => !motionAllowed();
const CYCLE_MS = 6500;

/** 版本是否变化：首次安装（没有记录）不弹，只有从旧版本升上来才弹。 */
export function shouldShowWhatsNew() {
  const seen = store.settings?.last_seen_version;
  return typeof seen === "string" && seen.trim() !== "" && seen !== VERSION;
}

export function markVersionSeen() {
  if (store.settings?.last_seen_version !== VERSION) {
    updateSettings({ last_seen_version: VERSION }).catch(() => {});
  }
}

/** 新安装时静默记录版本，不打扰用户。 */
export function seedVersionIfMissing() {
  const seen = store.settings?.last_seen_version;
  if (seen === undefined || seen === null || seen === "") {
    updateSettings({ last_seen_version: VERSION }).catch(() => {});
  }
}

export function startWhatsNew() {
  if (document.querySelector("#whats-new-mask")) return;
  let index = 0;
  let timer = null;
  let disposed = false;
  let showAll = false;

  // 先预载四张截图，切换时不闪白。
  for (const screen of Object.values(RELEASE.screens)) {
    const preload = new Image();
    preload.src = screen.image;
  }

  const mask = el("div", {
    id: "whats-new-mask",
    class: "whats-new-mask",
    role: "dialog",
    "aria-modal": "true",
    "aria-label": "版本更新",
    tabindex: "-1",
  });

  const shot = el("img", { class: "wn-shot", alt: "" });
  const shotTitle = el("b", { class: "wn-shot-title" });
  const shotText = el("span", { class: "wn-shot-text" });
  const frame = el("div", { class: "wn-frame" }, shot);
  const figure = el("figure", { class: "wn-stage" }, frame,
    el("figcaption", { class: "wn-caption" }, shotTitle, shotText));

  const themes = el("ol", { class: "wn-themes" },
    ...RELEASE.themes.map((theme, i) => el("li", {},
      el("button", {
        type: "button",
        class: "wn-theme",
        "aria-pressed": "false",
        onclick: () => { index = i; render(); stopCycle(); },
      },
      el("span", { class: "wn-theme-head" },
        el("span", { class: "wn-theme-no" }, theme.no),
        el("span", { class: "wn-theme-name" }, theme.name),
        el("span", { class: "wn-theme-desc" }, theme.desc)),
      el("span", { class: "wn-theme-points" },
        ...theme.points.map(point => el("span", { class: "wn-theme-point" }, point)))))));

  const head = el("header", { class: "wn-head" },
    el("div", { class: "wn-vers" },
      el("span", { class: "wn-vcurrent" }, RELEASE.version),
      el("span", { class: "wn-varrow", "aria-hidden": "true" }, "←"),
      el("span", { class: "wn-vprev" }, RELEASE.previous),
      el("span", { class: "wn-vcount" }, `共 ${TOTAL_CHANGES} 项变化`)),
    el("h1", {}, "这次更新了什么"),
    el("p", { class: "wn-lead" }, RELEASE.lead));

  const body = el("div", { class: "wn-body" }, themes, figure);

  const group = (title, items) => el("section", { class: "wn-group" },
    el("h3", {}, el("span", {}, title), el("em", {}, String(items.length))),
    el("ul", { class: "wn-all-list" }, ...items.map(text => el("li", {}, text))));
  const all = el("div", { class: "wn-all", hidden: true },
    group("新增", RELEASE.all.added),
    group("改进", RELEASE.all.changed),
    group("修复", RELEASE.all.fixed));

  const more = el("button", { class: "wn-more", type: "button" }, `查看全部 ${TOTAL_CHANGES} 项`);
  const close = el("button", { class: "btn primary wn-close", type: "button" }, "开始使用");
  const skip = el("button", { class: "icon-btn wn-skip", type: "button", "aria-label": "关闭", title: "关闭" }, icon("x"));
  const shell = el("div", { class: "wn-shell" },
    head, body, all,
    el("footer", { class: "wn-foot" }, more, close));
  mask.append(shell, skip);
  document.body.append(mask);
  document.documentElement.classList.add("whats-new-active");

  const themeButtons = () => [...themes.querySelectorAll(".wn-theme")];

  const paintShot = () => {
    const theme = RELEASE.themes[index];
    const screen = RELEASE.screens[theme.screen];
    shot.classList.remove("is-ready");
    // 截图外层用同图模糊铺底：图完整可见，又不会在两侧留死黑。
    frame.style.setProperty("--wn-blur", `url("${screen.image}")`);
    const swap = () => {
      shotTitle.textContent = screen.title;
      shotText.textContent = screen.text;
      shot.classList.add("is-ready");
    };
    const next = new Image();
    next.onload = swap;
    next.onerror = swap;
    next.src = screen.image;
    shot.src = screen.image;
    if (next.complete) swap();
  };

  const render = () => {
    themeButtons().forEach((button, i) => {
      button.setAttribute("aria-pressed", String(i === index));
      button.closest("li").classList.toggle("active", i === index);
    });
    paintShot();
  };

  const stopCycle = () => {
    if (timer) clearInterval(timer);
    timer = null;
  };
  const startCycle = () => {
    stopCycle();
    if (reduced() || showAll) return;
    timer = setInterval(() => { index = (index + 1) % RELEASE.themes.length; render(); }, CYCLE_MS);
  };

  const toggleAll = (open) => {
    showAll = open;
    all.hidden = !open;
    body.hidden = open;
    more.textContent = open ? "只看重点" : `查看全部 ${TOTAL_CHANGES} 项`;
    if (open) stopCycle(); else startCycle();
  };

  const finish = () => {
    if (disposed) return;
    disposed = true;
    stopCycle();
    mask.remove();
    document.documentElement.classList.remove("whats-new-active");
    document.removeEventListener("keydown", onKey, true);
    markVersionSeen();
  };
  const onKey = event => {
    if (event.key === "Escape") { event.preventDefault(); finish(); }
    else if (!showAll && (event.key === "ArrowRight" || event.key === "ArrowLeft")) {
      event.preventDefault();
      index = (index + (event.key === "ArrowRight" ? 1 : -1) + RELEASE.themes.length) % RELEASE.themes.length;
      render();
      stopCycle();
    }
  };

  more.onclick = () => toggleAll(!showAll);
  close.onclick = finish;
  skip.onclick = finish;
  mask.addEventListener("click", event => { if (event.target === mask) finish(); });
  shell.addEventListener("pointerenter", stopCycle);
  shell.addEventListener("pointerleave", startCycle);
  document.addEventListener("keydown", onKey, true);

  render();
  startCycle();
  mask.focus({ preventScroll: true });
}
