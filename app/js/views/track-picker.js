import { coverSrc, bindCoverFallback } from "../api.js";
import { el, openModal, closeModal, toast, bindListSearch, fmtTime } from "../ui.js";
import { icon } from "../icons.js";
import { store } from "../store.js";
import { qualityBadge } from "../quality-badge.js";
import { matches, sortTracks } from "../library-data.js";
import { captureListFocus, restoreListFocus } from "../list-state.js";
// Selection survives filtering and virtualization. Only visible rows are mounted.
// 虚拟滚动行高固定，必须与 styles.css 中 .picker-row 的 height 保持一致。
export const PICKER_ROW_HEIGHT = 64;
const SORTS = [["title", "歌名"], ["album", "专辑"], ["duration_ms", "时长"], ["quality", "音质"], ["rating", "评分"]];
const SORT_KEY = "sonora.pickerSort";
// localStorage 键改名 resonance.* → sonora.*：旧值一次性搬移，保留用户排序偏好。
if (localStorage.getItem(SORT_KEY) === null) {
  const legacy = localStorage.getItem("resonance.pickerSort");
  if (legacy !== null) localStorage.setItem(SORT_KEY, legacy);
}

// 选歌类弹窗共用同一套排序记忆（添加歌曲 / MV 绑定等）。
export function pickerSortSelect(onChange) {
  const stored = localStorage.getItem(SORT_KEY);
  const select = el(
    "select",
    { "aria-label": "排序方式" },
    ...SORTS.map(([key, name]) => el("option", { value: key }, name)),
  );
  select.value = SORTS.some(([key]) => key === stored) ? stored : "title";
  select.addEventListener("change", () => {
    localStorage.setItem(SORT_KEY, select.value);
    onChange?.(select.value);
  });
  return select;
}

export function coverArt(t, failedCovers) {
  const art = el(
    "span",
    { class: "track-art", "aria-hidden": true },
    el("span", { class: "cover-fallback" }, icon("disc-3")),
  );
  if (t.cover_path && !failedCovers.has(t.cover_path)) {
    const img = el("img", { src: coverSrc(t.cover_path, 96), alt: "", loading: "lazy", decoding: "async" });
    bindCoverFallback(img, t.cover_path, () => failedCovers.add(t.cover_path));
    art.append(img);
  }
  return art;
}

export function pickTracks(title, onAdd, excluded = []) {
  const excludedIds = new Set(excluded),
    selected = new Set(),
    failedCovers = new Set();
  let filtered = [],
    frame = 0,
    sort = "";
  const search = el("input", {
    type: "search",
    placeholder: "搜索歌曲、歌手、专辑",
    "aria-label": "搜索待添加歌曲",
  });
  const sortSelect = pickerSortSelect((value) => {
    sort = value;
    filter();
  });
  sort = sortSelect.value;
  const all = el("input", { type: "checkbox", "aria-label": "全选搜索结果" }),
    count = el("span", { class: "muted" });
  const list = el("div", { class: "picker-list", tabindex: -1 });
  const submit = el(
    "button",
    {
      class: "btn primary",
      disabled: true,
      onclick: async () => {
        submit.disabled = true;
        try {
          await onAdd([...selected]);
          if (submit.isConnected) closeModal();
        } catch (error) {
          if (!error.reported) toast(String(error), "error");
          submit.disabled = false;
        }
      },
    },
    "添加所选",
  );
  const update = () => {
    count.textContent = `已选 ${selected.size} 首 · 可添加 ${filtered.length} 首`;
    submit.disabled = !selected.size;
    const n = filtered.filter((t) => selected.has(t.id)).length;
    all.checked = filtered.length > 0 && n === filtered.length;
    all.indeterminate = n > 0 && n < filtered.length;
  };
  const renderRows = () => {
    const focused = captureListFocus(list);
    const scroll = list.scrollTop,
      start = Math.max(0, Math.floor(scroll / PICKER_ROW_HEIGHT) - 4),
      end = Math.min(
        filtered.length,
        start + Math.ceil(list.clientHeight / PICKER_ROW_HEIGHT) + 10,
      );
    const spacer = (n) =>
      el("div", { "aria-hidden": true, style: `height:${n * PICKER_ROW_HEIGHT}px` });
    list.replaceChildren(
      ...(start ? [spacer(start)] : []),
      ...filtered.slice(start, end).map((t, i) => {
        const input = el("input", {
          type: "checkbox",
          dataset: { focus: "select" },
          checked: selected.has(t.id),
          "aria-label": `添加 ${t.title}`,
        });
        input.addEventListener("change", () => {
          input.checked ? selected.add(t.id) : selected.delete(t.id);
          update();
        });
        return el(
          "label",
          { class: "picker-row", dataset: { id: t.id, index: start + i }, tabindex: -1 },
          input,
          coverArt(t, failedCovers),
          el(
            "span",
            { class: "picker-name" },
            el("span", { class: "picker-title", title: t.title }, qualityBadge(t, 16), t.title),
            el("span", { class: "picker-artist" }, t.artist || "未知歌手"),
          ),
          el("span", { class: "picker-album muted", title: t.album }, t.album || "未知专辑"),
          el("span", { class: "picker-duration muted" }, fmtTime(t.duration_ms)),
        );
      }),
      ...(end < filtered.length ? [spacer(filtered.length - end)] : []),
    );
    list.scrollTop = scroll;
    if (!filtered.length)
      list.replaceChildren(
        el("p", { class: "lyrics-empty" }, "没有可添加的歌曲"),
      );
    restoreListFocus(list, focused);
  };
  const filter = () => {
    filtered = sortTracks(
      store.tracks.filter((t) => !excludedIds.has(t.id) && matches(t, search.value)),
      sort,
      { stats: store.stats },
    );
    list.scrollTop = 0;
    renderRows();
    update();
  };
  bindListSearch(search, filter);
  all.addEventListener("change", () => {
    filtered.forEach((t) =>
      all.checked ? selected.add(t.id) : selected.delete(t.id),
    );
    renderRows();
    update();
  });
  list.addEventListener(
    "scroll",
    () => {
      if (!frame)
        frame = requestAnimationFrame(() => {
          frame = 0;
          if (list.isConnected) renderRows();
        });
    },
    { passive: true },
  );
  const body = el(
    "div",
    { class: "track-picker" },
    search,
    el(
      "div",
      { class: "picker-toolbar" },
      el("div", { class: "picker-toolbar-left" }, el("label", {}, all, "全选结果"), count),
      sortSelect,
    ),
    list,
    el(
      "div",
      { class: "modal-actions" },
      el("button", { class: "btn", onclick: closeModal }, "取消"),
      submit,
    ),
  );
  openModal(title, body);
  filter();
  requestAnimationFrame(renderRows);
}
