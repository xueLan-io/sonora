// 歌词滚动定位：自己驱动滑动，并按实际位置校验落点。
//
// 不用 scrollTo({ behavior: "smooth" })。原生平滑滚动在窗口被遮挡、挂后台时不出帧
// 就不推进，而调用方在发起那一刻就认为“已到位”，之后没有任何机制纠正——回到前台
// 只看到迟到的位移动画，或者要等下一句才被拉回去。这里逐帧写 scrollTop：帧一停就
// 直接落位，定时器到点兜底；落点按布局位置（offsetTop 链）量测，入场动画的位移
// transform 不会让目标跟着漂。

const clamp = (value, low, high) => Math.min(high, Math.max(low, value));

/** 行中心对齐到容器 ratio 高度处；首尾钳制在可滚动范围内。 */
export function anchorTarget(rowTop, rowHeight, clientHeight, ratio, maxScroll) {
  return clamp(rowTop - (clientHeight * ratio - rowHeight / 2), 0, Math.max(0, maxScroll));
}

/** 行相对滚动容器内容原点的布局位置（沿 offsetParent 链累加到容器为止）。 */
export function layoutTop(wrap, row) {
  let top = 0;
  for (let node = row; node && node !== wrap; node = node.offsetParent) top += node.offsetTop;
  return top;
}

const easeOut = (progress) => 1 - Math.pow(1 - progress, 3);
/** 滑动时长随距离增长，设上下限：短距离不拖沓，长距离不眩晕。 */
export const glideSpan = (distance) => Math.min(420, 140 + Math.abs(distance) * .22);

// 两次滑动帧之间超过这个间隔，就认定页面已经不出帧（被遮挡 / 挂后台）。
const STALLED_FRAME_MS = 90;
// 落位后的复核：等行高亮、封面飞入这些过渡走完再看一眼，偏了就摆正。
const SETTLE_MS = 420;

export function createLyricScroller({
  wrap,
  ratio = .5,
  rowAt,
  instant = () => false,
  now = () => performance.now(),
  raf = (callback) => requestAnimationFrame(callback),
  cancelRaf = (id) => cancelAnimationFrame(id),
  setTimer = (callback, ms) => setTimeout(callback, ms),
  clearTimer = (id) => clearTimeout(id),
}) {
  let glide = null, frame = 0, deadline = 0, settle = 0;
  const stop = () => {
    cancelRaf(frame);
    clearTimer(deadline);
    clearTimer(settle);
    frame = deadline = settle = 0;
    glide = null;
  };
  const target = (index) => {
    const row = rowAt(index);
    // 容器没有真实高度（全屏层收起、窗口最小化）时量不出落点，交给下一次校验。
    if (!row || !wrap.clientHeight) return null;
    return anchorTarget(layoutTop(wrap, row), row.offsetHeight, wrap.clientHeight, ratio, wrap.scrollHeight - wrap.clientHeight);
  };
  /** 落位后的复核：仍在跟随且位置偏了就摆正。 */
  const recheck = (index, ms) => {
    clearTimer(settle);
    settle = setTimer(() => {
      settle = 0;
      if (glide) return;
      settleAt(index);
    }, ms);
  };
  const settleAt = (index) => {
    const to = target(index);
    if (to !== null && Math.abs(wrap.scrollTop - to) > 1) wrap.scrollTop = to;
  };
  const moveTo = (index, { instant: immediately = false } = {}) => {
    const to = target(index);
    if (to === null) return false;
    stop();
    const from = wrap.scrollTop;
    if (immediately || instant() || Math.abs(to - from) < 3) {
      wrap.scrollTop = to;
      recheck(index, SETTLE_MS);
      return true;
    }
    const token = glide = {};
    const span = glideSpan(to - from);
    let start = null, last = null;
    const finish = () => {
      if (glide !== token) return;
      stop();
      settleAt(index);
      recheck(index, SETTLE_MS);
    };
    const tick = (time) => {
      if (glide !== token) return;
      // 第一帧才起表：发起滑动时主线程可能正忙。之后的帧一旦断档就不等了。
      if (start === null) start = last = time;
      if (time - last > STALLED_FRAME_MS) return finish();
      last = time;
      const progress = Math.min(1, (time - start) / span);
      wrap.scrollTop = from + (to - from) * easeOut(progress);
      if (progress < 1) frame = raf(tick);
      else finish();
    };
    // 兜底：动画再怎么被挂起，到点一定落位。
    deadline = setTimer(finish, span + 120);
    frame = raf(tick);
    return true;
  };
  return {
    moveTo,
    cancel: stop,
    get gliding() { return glide !== null; },
    /** 没在滑动时发现位置不对（后台期间动画被挂起、布局变了、错过的事件）：直接落位。 */
    reconcile(index) {
      if (glide) return;
      settleAt(index);
    },
  };
}
