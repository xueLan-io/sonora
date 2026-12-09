// 专辑封面聚焦查看器：点击封面居中放大，左右按钮 / 方向键 / 触摸滑动切换。
// 与 modal 分开：这是一层只读的沉浸式查看，不抢表单焦点、不触发 isDirty 拦截。
import { el } from "./ui.js";
import { icon } from "./icons.js";
import { convertFileSrc } from "./api.js";

let layer = null, covers = [], index = 0, startX = null, closeTimer = null;

function paint() {
  if (!layer) return;
  const image = layer.querySelector(".cover-gallery-image");
  const src = convertFileSrc(covers[index]);
  if (image.getAttribute("src") !== src) image.src = src;
  layer.querySelector(".cover-gallery-count").textContent = `${index + 1} / ${covers.length}`;
  layer.querySelector(".cover-gallery-prev").disabled = covers.length < 2;
  layer.querySelector(".cover-gallery-next").disabled = covers.length < 2;
  layer.querySelector(".cover-gallery-dots").replaceChildren(...covers.map((_, i) =>
    el("button", {
      class: `cover-gallery-dot${i === index ? " active" : ""}`,
      type: "button", "aria-label": `第 ${i + 1} 张`, "aria-current": String(i === index),
      onclick: () => { index = i; paint(); },
    })));
}

function step(delta) {
  if (covers.length < 2) return;
  index = (index + delta + covers.length) % covers.length;
  paint();
}

function close() {
  if (!layer) return;
  const node = layer;
  layer = null; covers = []; startX = null;
  document.removeEventListener("keydown", onKey);
  clearTimeout(closeTimer);
  node.querySelector(".cover-gallery-image").src = "";
  node.remove();
  document.body.classList.remove("cover-gallery-open");
  document.querySelector(".cover-gallery-trigger")?.focus();
}

function onKey(event) {
  if (!layer) return;
  if (event.key === "Escape") { event.preventDefault(); close(); }
  else if (event.key === "ArrowRight") { event.preventDefault(); step(1); }
  else if (event.key === "ArrowLeft") { event.preventDefault(); step(-1); }
}

/** 打开封面查看器。covers 为封面路径数组（调用方已去重），start 为起始下标。 */
export function openCoverGallery(list, start = 0) {
  if (!list?.length) return;
  close();
  covers = list;
  index = Math.max(0, Math.min(start, covers.length - 1));
  document.body.classList.add("cover-gallery-open");

  const image = el("img", { class: "cover-gallery-image", alt: "专辑封面" });
  const layerNode = el("div", {
    class: "cover-gallery", role: "dialog", "aria-modal": "true", "aria-label": "专辑封面",
    onclick: event => { if (event.target === layerNode) close(); },
    onpointerdown: event => { if (event.target === image) startX = event.clientX; },
    onpointerup: event => {
      if (startX === null) return;
      const dx = event.clientX - startX; startX = null;
      if (Math.abs(dx) > 40) step(dx < 0 ? 1 : -1);
    },
    onpointercancel: () => { startX = null; },
  },
    el("button", { class: "cover-gallery-close", type: "button", "aria-label": "关闭", onclick: close }, icon("x")),
    el("button", { class: "cover-gallery-nav cover-gallery-prev", type: "button", "aria-label": "上一张", onclick: () => step(-1) }, icon("arrow-left")),
    image,
    el("button", { class: "cover-gallery-nav cover-gallery-next", type: "button", "aria-label": "下一张", onclick: () => step(1) }, icon("arrow-right")),
    el("div", { class: "cover-gallery-bar" },
      el("span", { class: "cover-gallery-count" }),
      el("div", { class: "cover-gallery-dots" }),
      el("span", { class: "cover-gallery-hint muted small" }, "← → 切换 · Esc 关闭")),
  );
  document.body.append(layerNode);
  layer = layerNode;
  document.addEventListener("keydown", onKey);
  paint();
  layerNode.querySelector(".cover-gallery-close").focus();
}
