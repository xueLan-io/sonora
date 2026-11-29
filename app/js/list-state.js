// Identity survives reordering; the old position is only a fallback after removal.
export function scrollAnchor(ids, scrollTop, rowHeight) {
  const index = Math.min(Math.max(0, ids.length - 1), Math.floor(scrollTop / rowHeight));
  return { id: ids[index], index, offset: scrollTop - index * rowHeight };
}

export function anchorScroll(ids, anchor, rowHeight) {
  if (!anchor || !ids.length) return 0;
  const found = ids.indexOf(anchor.id);
  const index = found >= 0 ? found : Math.min(anchor.index, ids.length - 1);
  return Math.max(0, index * rowHeight + anchor.offset);
}

// 拖动排序时靠近滚动容器边缘的自动滚动步长：越靠边越快，离开边缘为 0。
// 返回值为 scrollTop 增量：顶部边缘为负（向上滚），底部边缘为正（向下滚）。
export function edgeScrollStep(y, top, bottom, edge = 44, max = 24) {
  if (y < top + edge) return -Math.min(max, Math.ceil((top + edge - y) / 4));
  if (y > bottom - edge) return Math.min(max, Math.ceil((y - bottom + edge) / 4));
  return 0;
}

export function captureListFocus(root) {
  const active = document.activeElement;
  const row = active?.closest?.('[data-id][data-index]');
  if (!row || !root.contains(row)) return null;
  return { id: row.dataset.id, index: Number(row.dataset.index),
    control: active.dataset.focus || null, element: active };
}

export function restoreListFocus(root, focus) {
  if (!focus) return;
  // Async refreshes must not steal focus after the user moves to another control.
  if (document.activeElement !== document.body && document.activeElement !== focus.element
      && document.activeElement.getClientRects().length) return;
  const rows = [...root.querySelectorAll('[data-id][data-index]')];
  const row = rows.find(r => r.dataset.id === focus.id)
    || rows.find(r => Number(r.dataset.index) >= focus.index) || rows.at(-1);
  const control = focus.control && row?.querySelector(`[data-focus="${CSS.escape(focus.control)}"]`);
  const target = control || row || root;
  if (target === root && !root.hasAttribute("tabindex")) root.tabIndex = -1;
  target.focus({ preventScroll: true });
}
