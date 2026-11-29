/** 批量勾选状态：全部以唯一 ID（曲目 id / 文件绝对路径）表达，不使用数组下标。
 *  列表重排或异步重绘（播放切歌、扫描完成、收藏变化）时，锚点与已勾选项跟随
 *  ID 而不是位置，重绘不掉选；只有真正从数据源消失的 ID 才会被清理。 */
export function createSelection() {
  let ids = new Set();
  let listedIds = [];
  let positions = new Map();
  let anchor = null;
  const bind = (listed, known = null) => {
    listedIds = listed.map(item => item.id ?? item);
    positions = new Map(listedIds.map((id, index) => [id, index]));
    // `known` 是数据源当前仍然存在的全部 ID；仅离开可见窗口/排序的勾选会保留。
    const pool = known ? new Set(known) : positions;
    for (const id of [...ids]) if (!pool.has(id)) ids.delete(id);
    if (anchor !== null && !pool.has(anchor)) anchor = null;
  };
  return {
    get size() { return ids.size; },
    has: id => ids.has(id),
    ids: () => [...ids],
    anchorId: () => anchor,
    bind,
    /** Ctrl/复选框单击：按 ID 翻转，锚点移到该曲目。 */
    toggle(id) {
      ids.has(id) ? ids.delete(id) : ids.add(id);
      anchor = id;
      return ids.has(id);
    },
    /** 普通单击：替换为单选。 */
    solo(id) {
      ids = new Set([id]);
      anchor = id;
    },
    add(id) { ids.add(id); },
    delete(id) { ids.delete(id); },
    replaceAll(list) {
      ids = new Set(list.map(item => item.id ?? item));
    },
    /** Shift 范围：从锚点 ID 到目标 ID 按当前列表顺序勾选。`keep` 为 true 时
     *  追加而非清空（复选框 shift 点击的语义）。锚点不在当前列表时按修饰键
     *  退化：keep 用 toggle，否则 solo（替换语义），绝不引用过期的位置。 */
    rangeTo(id, keep = false) {
      const target = positions.get(id);
      const from = anchor === null ? undefined : positions.get(anchor);
      if (target === undefined || from === undefined) {
        return keep ? this.toggle(id) : this.solo(id);
      }
      if (!keep) ids = new Set();
      for (let n = Math.min(from, target); n <= Math.max(from, target); n++)
        ids.add(listedIds[n]);
      anchor = id;
    },
    clear() {
      ids = new Set();
      anchor = null;
    },
  };
}
