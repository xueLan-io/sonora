// 歌词滚动定位：自驱动滑动必须在帧被挂起时也落位（“回到当前句”可靠性回归）。
import test from "node:test";
import assert from "node:assert/strict";
import { anchorTarget, layoutTop, glideSpan, createLyricScroller } from "../app/js/lyric-scroll.js";

// 手动拨动的时钟、帧队列与定时器：可以精确模拟“后台不出帧”。
function harness({ top = 3000, client = 500, scroll = 12000, heights = 60, instant = () => false } = {}) {
  const time = { now: 0 };
  const frames = [], timers = [];
  let serial = 0;
  const wrap = { clientHeight: client, scrollHeight: scroll, offsetParent: null, writes: 0 };
  Object.defineProperty(wrap, "scrollTop", {
    get() { return this._top; },
    set(value) { this._top = value; this.writes++; },
  });
  wrap._top = 0;
  const layout = { top, heights };
  const inner = { offsetTop: 0, offsetParent: wrap };
  const rowAt = index => index < 0 || index >= 100 ? null : { offsetTop: layout.top + index * layout.heights, offsetHeight: layout.heights, offsetParent: inner };
  const scroller = createLyricScroller({
    wrap, ratio: .41, rowAt, instant, now: () => time.now,
    raf: callback => { frames.push(callback); return frames.length; },
    cancelRaf: id => { frames[id - 1] = null; },
    setTimer: (callback, ms) => { timers.push({ id: ++serial, callback, at: time.now + ms }); return serial; },
    clearTimer: id => { const timer = timers.find(timer => timer.id === id); if (timer) timer.at = Infinity; },
  });
  // 推进 ms 毫秒：frameEvery 为 null 表示这段时间完全不出帧。
  const advance = (ms, frameEvery = 16) => {
    for (let elapsed = 0, step = 0; elapsed < ms; elapsed += 16, step++) {
      time.now += 16;
      if (frameEvery !== null && step % Math.max(1, Math.round(frameEvery / 16)) === 0) {
        frames.splice(0).forEach(callback => callback?.(time.now));
      }
      timers.filter(timer => timer.at <= time.now).forEach(timer => { timer.at = Infinity; timer.callback(); });
    }
  };
  return { scroller, wrap, frames, timers, advance, time, layout };
}

test("落点把行中心对到容器比例处，并在首尾钳制", () => {
  // 行顶 3000、高 60：中心 3030；容器 500 高的 41% 是 205 → 3000 + 30 − 205 = 2825
  assert.equal(anchorTarget(3000, 60, 500, .41, 12000), 2825);
  // 开头：目标为负时钳到 0；结尾：不超过最大滚动距离
  assert.equal(anchorTarget(10, 60, 500, .41, 12000), 0);
  assert.equal(anchorTarget(12500, 60, 500, .41, 12000), 12000);
  assert.equal(anchorTarget(3000, 60, 500, .41, 0), 0);
});

test("布局位置沿 offsetParent 链累加到滚动容器为止", () => {
  const wrap = { offsetParent: null };
  const inner = { offsetTop: 40, offsetParent: wrap };
  const row = { offsetTop: 900, offsetParent: inner };
  assert.equal(layoutTop(wrap, row), 940);
  assert.equal(layoutTop(wrap, { offsetTop: 250, offsetParent: wrap }), 250);
});

test("滑动时长随距离增长且有上下限", () => {
  assert.equal(glideSpan(0), 140);
  assert.equal(glideSpan(-1000), 360);
  assert.equal(glideSpan(99999), 420);
});

test("正常出帧时逐帧滑到落点", () => {
  const { scroller, wrap, advance } = harness();
  assert.equal(scroller.moveTo(40), true);
  assert.equal(scroller.gliding, true);
  const before = wrap.scrollTop;
  advance(80);
  assert.ok(wrap.scrollTop > before && wrap.scrollTop < 5225, "应该在途中而不是瞬间到达");
  advance(1200);
  assert.equal(scroller.gliding, false);
  assert.equal(wrap.scrollTop, 5225); // 3000 + 40×60 + 30 − 205
});

test("帧断档（被遮挡 / 挂后台）时不等动画，立即落位", () => {
  const { scroller, wrap, advance } = harness();
  scroller.moveTo(40);
  advance(16);                                  // 第一帧：起表
  advance(400, null);                           // 之后完全不出帧，下一帧 400ms 后才来
  advance(16);
  assert.equal(scroller.gliding, false);
  assert.equal(wrap.scrollTop, 5225);
});

test("完全不出帧时由定时器兜底落位", () => {
  const { scroller, wrap, advance } = harness();
  scroller.moveTo(40);
  advance(3000, null);
  assert.equal(scroller.gliding, false);
  assert.equal(wrap.scrollTop, 5225);
});

test("新目标接管旧滑动，旧帧回调被忽略", () => {
  const { scroller, wrap, frames, advance } = harness();
  scroller.moveTo(40);
  const stale = frames[0];
  scroller.moveTo(10);
  advance(1200);
  assert.equal(wrap.scrollTop, 3425); // 3000 + 10×60 + 30 − 205
  stale(99999);
  assert.equal(wrap.scrollTop, 3425);
});

test("用户开始划动时取消滑动，迟到的帧不再移动", () => {
  const { scroller, wrap, frames, advance } = harness();
  scroller.moveTo(40);
  const stale = frames[0];
  scroller.cancel();
  assert.equal(scroller.gliding, false);
  stale(100);
  advance(2000, null);
  assert.equal(wrap.scrollTop, 0);
});

test("要求即时（隐藏、降低动效、歌曲开头）时直接落位", () => {
  const { scroller, wrap, frames } = harness({ instant: () => true });
  assert.equal(scroller.moveTo(40), true);
  assert.equal(scroller.gliding, false);
  assert.equal(wrap.scrollTop, 5225);
  assert.equal(frames.length, 0, "即时落位不排动画帧");
});

test("复核：没在滑动而位置偏了就摆正，正在滑动或已到位则不动", () => {
  const { scroller, wrap, advance } = harness();
  scroller.reconcile(40);
  assert.equal(wrap.scrollTop, 5225);
  const writes = wrap.writes;
  scroller.reconcile(40);
  assert.equal(wrap.writes, writes, "已到位不再写 scrollTop");
  wrap.scrollTop = 400;
  scroller.moveTo(40);
  const glidingWrites = wrap.writes;
  scroller.reconcile(60);
  assert.equal(wrap.writes, glidingWrites, "滑动进行中不复核");
  scroller.cancel();
  void advance;
});

test("行不存在或容器没有高度时不滚动", () => {
  const { scroller, wrap } = harness();
  assert.equal(scroller.moveTo(-1), false);
  assert.equal(scroller.moveTo(500), false);
  assert.equal(scroller.gliding, false);
  wrap.clientHeight = 0;
  assert.equal(scroller.moveTo(40), false);
});

test("落位后的复核会把过渡期间出现的偏移摆正", () => {
  const { scroller, wrap, layout, advance } = harness({ instant: () => true });
  scroller.moveTo(40);
  assert.equal(wrap.scrollTop, 5225);
  layout.top += 18;                             // 封面飞入 / 行高亮等过渡改变了布局
  advance(600, null);
  assert.equal(wrap.scrollTop, 5243);
});
