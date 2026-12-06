// WebView2/Chromium 自带“中键自动滚动”，会在页面上叠一个滚动光标：
// 它激活期间左键第一次点击只用于退出该模式，表现为“定位当前歌曲第一次点没反应、
// 按钮还失焦”。这里接管中键：屏蔽浏览器默认自动滚动，改成拖拽平移最近的
// 可滚动容器，既保留中键滑动的习惯，又不会吞掉后续左键点击。
function scrollable(node) {
  for (let cur = node; cur && cur !== document.body && cur !== document.documentElement; cur = cur.parentElement) {
    const style = getComputedStyle(cur);
    const canY = /(auto|scroll)/.test(style.overflowY) && cur.scrollHeight > cur.clientHeight + 1;
    const canX = /(auto|scroll)/.test(style.overflowX) && cur.scrollWidth > cur.clientWidth + 1;
    if (canY || canX) return { node: cur, y: canY, x: canX };
  }
  return null;
}

export function initMiddleScroll() {
  let pan = null;
  document.addEventListener("mousedown", event => {
    if (event.button !== 1) return;
    // 先无条件阻止默认：Chromium 的自动滚动在 pointerdown 前就布好了光标。
    event.preventDefault();
    if (event.target.closest("input,textarea,select")) return;
    const target = scrollable(event.target);
    if (!target) return;
    pan = { ...target, x0: event.clientX, y0: event.clientY, left: target.node.scrollLeft, top: target.node.scrollTop };
    document.body.classList.add("middle-panning");
  }, { capture: true });
  document.addEventListener("pointermove", event => {
    if (!pan) return;
    if (pan.x) pan.node.scrollLeft = pan.left - (event.clientX - pan.x0);
    if (pan.y) pan.node.scrollTop = pan.top - (event.clientY - pan.y0);
    event.preventDefault();
  }, { capture: true });
  const stop = () => {
    if (!pan) return;
    pan = null;
    document.body.classList.remove("middle-panning");
  };
  document.addEventListener("pointerup", stop, { capture: true });
  document.addEventListener("pointercancel", stop, { capture: true });
  // 自动滚动/中键开新窗都在 auxclick 里，统一拦掉。
  document.addEventListener("auxclick", event => { if (event.button === 1) event.preventDefault(); }, { capture: true });
}
