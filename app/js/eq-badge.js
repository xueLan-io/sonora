// 正在播放标志：跳动均衡器。播放中波动，暂停时冻结；
// 减少动态效果由 design-system.css 的全局降级规则兜底。
export function eqBadge({ playing = false } = {}) {
  const span = document.createElement("span");
  span.className = `eq-badge${playing ? "" : " paused"}`;
  span.setAttribute("aria-hidden", "true");
  for (let i = 0; i < 3; i++) span.append(document.createElement("i"));
  return span;
}

/** 播放/暂停切换不重建列表行：就地同步已渲染标志的冻结状态。 */
export function syncEqBadges(root, playing) {
  root?.querySelectorAll(".eq-badge").forEach((badge) =>
    badge.classList.toggle("paused", !playing),
  );
}
