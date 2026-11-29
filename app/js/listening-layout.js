import { $ } from "./ui.js";
import { store } from "./store.js";
import { animateMotion, EASE_OUT } from "./motion.js";

let manualCompact = false;
const animations = new Set();
export const motionAllowed = () => !store.settings?.reduce_motion && !matchMedia("(prefers-reduced-motion: reduce)").matches;

export function syncListeningLayout() {
  const root = $("#np-full"), cover = $(".listening-cover");
  const compact = manualCompact || document.body.classList.contains("queue-open");
  root.classList.toggle("listening-compact", compact);
  const label = compact ? "展开封面" : "收起封面，展开歌词";
  cover.setAttribute("aria-expanded", String(!compact));
  cover.setAttribute("aria-label", label); cover.title = label;
}

// Measure the real compositions before and after reflow, so modes and window sizes
// share one transition without hard-coded motion paths or scaling the song text.
export function animateListeningLayout(change) {
  const enabled = !$("#np-full").hidden && motionAllowed();
  const nodes = enabled ? [$(".listening-cover"), $(".listening-song"), $("#lyric-drum")] : [];
  const before = nodes.map(node => node.getBoundingClientRect());
  for (const animation of animations) animation.cancel();
  animations.clear();
  change();
  nodes.forEach((node, i) => {
    const from = before[i], to = node.getBoundingClientRect();
    if (!from.width || !to.width || !from.height || !to.height) return;
    const base = getComputedStyle(node).transform;
    const transform = base === "none" ? "" : base;
    const cover = node.classList.contains("listening-cover"), lyrics = node.id === "lyric-drum";
    const dx = lyrics ? 0 : from.left - to.left, dy = lyrics ? 16 : from.top - to.top;
    const scale = cover ? `scale(${from.width / to.width}, ${from.height / to.height})` : "";
    const animation = animateMotion(node, [
      { transform: `translate(${dx}px,${dy}px) ${transform} ${scale}`, transformOrigin: "0 0", opacity: lyrics ? .35 : 1 },
      { transform: base, transformOrigin: "0 0", opacity: 1 },
    ], { duration: cover ? 420 : 340, easing: EASE_OUT });
    animations.add(animation);
    animation.finished.then(() => animations.delete(animation), () => animations.delete(animation));
  });
}

export function initListeningLayout(closeQueue) {
  const toggle = () => {
    if (document.body.classList.contains("queue-open")) {
      manualCompact = false; closeQueue();
    } else {
      animateListeningLayout(() => { manualCompact = !manualCompact; syncListeningLayout(); });
      document.dispatchEvent(new CustomEvent("queue-layout-changed"));
    }
  };
  const cover = $(".listening-cover");
  cover.addEventListener("click", toggle);
  cover.addEventListener("keydown", event => {
    if (event.key === "Enter" || event.key === " ") { event.preventDefault(); event.stopPropagation(); toggle(); }
  });
  syncListeningLayout();
}
