// Keep overlapping rows attached: WebView2 can defer painting external SVGs after remounts.
export function reconcileRows(parent, rows) {
  const wanted = new Set(rows);
  for (const child of Array.from(parent.children)) if (!wanted.has(child)) child.remove();
  let cursor = parent.firstChild;
  for (const row of rows) {
    if (row === cursor) cursor = cursor.nextSibling;
    else parent.insertBefore(row, cursor);
  }
}
