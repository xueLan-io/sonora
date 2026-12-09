import { motionAllowed, EASE_ENTER, DUR_MICRO } from "./motion.js";

const NS = "http://www.w3.org/2000/svg";
export function icon(name, className = "") {
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("class", `icon ${className}`.trim());
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "1.8");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  const use = document.createElementNS(NS, "use");
  use.setAttribute("href", `./icons/lucide.svg#${name}`);
  svg.append(use);
  return svg;
}
export function setIcon(node, name, { silent = false } = {}) {
  if (
    node.dataset.icon === name &&
    node.firstElementChild?.tagName.toLowerCase() === "svg"
  )
    return;
  node.replaceChildren(icon(name));
  node.dataset.icon = name;
  const glyph = node.firstElementChild;
  // 图标交叉淡入（播放/暂停、音量/静音、模式等）：140ms，只用 opacity + transform。
  if (!silent && glyph && motionAllowed())
    glyph.animate(
      [{ opacity: 0, transform: "scale(.9)" }, { opacity: 1, transform: "none" }],
      { duration: DUR_MICRO, easing: EASE_ENTER },
    );
}
export function initIcons(root = document) {
  root
    .querySelectorAll("[data-icon]")
    .forEach((node) => setIcon(node, node.dataset.icon, { silent: true }));
}
