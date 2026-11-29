// 落川"川"三列布局的纯函数：槽位分配、列距与槽位坐标。
// 主列恒居中（遥看瀑布挂前川），过去句在右（古法右起，时间向左流），
// 未来句在左，其余留白。player.js 的 syncRiverLayout 消费这些纯函数。

/** 行序 i 在当前主列 active 下的槽位。 */
export function riverSlot(i, active) {
  if (i === active) return "center";
  if (i === active - 1) return "right";
  if (i === active + 1) return "left";
  return "hidden";
}

/** 列距：主列半径 + 视觉隙 + 邻列半径（列宽随字号与双语自适应）。 */
export function riverStride(centerWidth, sideWidth, gap = 24) {
  return centerWidth / 2 + gap + sideWidth / 2;
}

/** 均衡断列：把 wordCount 个字按列容量 capacity 均分成若干列（各列字数差
 *  ≤1），替代"装满即折"的天然换列——后者会在最左端留下孤字列。 */
export function riverGroups(wordCount, capacity) {
  if (wordCount <= 0) return [];
  if (wordCount <= capacity) return [wordCount];
  const groups = Math.ceil(wordCount / capacity),
    base = Math.floor(wordCount / groups),
    extra = wordCount % groups;
  return Array.from({ length: groups }, (_, i) => base + (i < extra ? 1 : 0));
}

/** 反解字号：主列恒 ≤4 列、侧列恒 ≤3 列（川字构图不随句长崩塌），字号
 *  随句字数自适应——短句大字、长句中字、下限保可读。返回字号与实际列数。 */
export function riverFit(charCount, slot, availH, vw) {
  const maxCols = slot === "center" ? 4 : 3;
  const max = slot === "center" ? Math.min(58, vw * .029) : Math.min(38, vw * .019);
  const min = 24;
  let fontSize = Math.max(min, Math.round(max));
  let groups = 1;
  for (let guard = 0; guard < 14; guard++) {
    const capacity = Math.max(3, Math.floor((availH * .92) / (fontSize * 1.12)));
    groups = Math.max(1, Math.ceil(charCount / capacity));
    if (groups <= maxCols || fontSize <= min) break;
    fontSize = Math.max(min, Math.floor(fontSize * .88));
  }
  return { fontSize, groups };
}

/** 按字符权重均衡分组：weights 为各单元（逐字 span / 感知词段）的字数，
 *  容量按字计。以累计字数等分边界切组，各列字数差 ≤ 最大单元字数；单元
 *  本身超容量时逐单元成列（不可拆的填充 span 优先保完整，宁可溢出不折断）。 */
export function riverGroupsWeighted(weights, capacity) {
  if (!weights.length) return [];
  const total = weights.reduce((a, b) => a + b, 0);
  if (total <= capacity) return [weights.length];
  const groups = Math.max(2, Math.ceil(total / capacity));
  const counts = Array.from({ length: groups }, () => 0);
  let acc = 0,
    index = 0;
  for (let g = 0; g < groups && index < weights.length; g++) {
    const boundary = (total * (g + 1)) / groups;
    do {
      acc += weights[index];
      counts[g]++;
      index++;
    } while (index < weights.length && acc + weights[index] / 2 <= boundary);
  }
  if (index < weights.length) counts[groups - 1] += weights.length - index; // 舍入零头并入末列
  return counts.filter(count => count > 0);
}

/** 感知词段切分：拉丁词不拆、CJK 按词/字，段落拼接恒等于原文。 */
let segmenter = null;
try {
  segmenter = typeof Intl !== "undefined" && Intl.Segmenter
    ? new Intl.Segmenter(undefined, { granularity: "word" }) : null;
} catch { /* 极老内核无 Segmenter，回退逐字 */ }
export function riverSegments(text) {
  if (!text) return [];
  if (segmenter) return [...segmenter.segment(text)].map(item => item.segment);
  return Array.from(text);
}

/** 槽位的水平偏移（引用 --river-stride 变量，随量测自动跟随）。 */
export const RIVER_X = {
  center: "0px",
  right: "var(--river-stride, 130px)",
  left: "calc(-1 * var(--river-stride, 130px))",
};
