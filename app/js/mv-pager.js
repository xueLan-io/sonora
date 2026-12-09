// MV 页与「最近播放」共用的分页组件：同一套页码文案、按钮和间距。
// 两处只传当前页/总页数/回调，不再各写一份分页 CSS。
import { el } from "./ui.js";
import { icon } from "./icons.js";

export const MV_PAGE_SIZE = 12;

/** pages <= 1 时返回 null：单页不该出现「第 1/1 页」这种噪音。 */
export function mvPager({ page, pages, total, noun = "个 MV", onPage }) {
  if (pages <= 1) return null;
  const go = next => onPage(Math.max(0, Math.min(next, pages - 1)));
  return el("nav", { class: "mv-pager", role: "navigation", "aria-label": "MV 分页" },
    el("button", { class: "icon-btn", type: "button", disabled: page === 0,
      title: "上一页", "aria-label": "上一页", onclick: () => go(page - 1) }, icon("arrow-left")),
    el("span", { class: "mv-pager-label" }, `第 ${page + 1} / ${pages} 页 · 共 ${total} ${noun}`),
    el("button", { class: "icon-btn", type: "button", disabled: page >= pages - 1,
      title: "下一页", "aria-label": "下一页", onclick: () => go(page + 1) }, icon("arrow-right")));
}
