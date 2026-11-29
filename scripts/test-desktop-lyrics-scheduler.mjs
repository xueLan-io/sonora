import { test } from "node:test";
import assert from "node:assert/strict";
import { nextWordBoundary } from "../app/js/lyric-timing.js";
import { createPlaybackClock } from "../app/js/playback-clock.js";

// 变化感知调度：静止期靠“下一个字/行边界”定点唤醒，活跃期走 rAF。
// 这里覆盖边界计算与呈现时钟换算两个纯函数。

const timing = words => ({ level: "native", words });

test("nextWordBoundary wakes at the current word's end while it is filling", () => {
  const t = timing([{ time_ms: 1000, duration_ms: 500 }, { time_ms: 1500, duration_ms: 500 }]);
  assert.equal(nextWordBoundary(t, 1200), 1500);
  assert.equal(nextWordBoundary(t, 1000), 1500, "progress 0 is still 'changing' territory");
  assert.equal(nextWordBoundary(t, 1499.9), 1500);
});

test("nextWordBoundary wakes at the next word start across gaps", () => {
  const t = timing([{ time_ms: 1000, duration_ms: 200 }, { time_ms: 2000, duration_ms: 500 }]);
  assert.equal(nextWordBoundary(t, 1500), 2000);
});

test("nextWordBoundary wakes at the first word start during a line lead-in", () => {
  const t = timing([{ time_ms: 1000, duration_ms: 400 }]);
  assert.equal(nextWordBoundary(t, 500), 1000);
});

test("nextWordBoundary returns Infinity once the line is fully sung or has no words", () => {
  const t = timing([{ time_ms: 1000, duration_ms: 500 }]);
  assert.equal(nextWordBoundary(t, 1500), Infinity);
  assert.equal(nextWordBoundary({ level: "line", words: [] }, 1200), Infinity);
  assert.equal(nextWordBoundary(null, 1200), Infinity);
});

test("msUntil extrapolates from the synced sample without the 600ms read cap", () => {
  let now = 0;
  const clock = createPlaybackClock(() => now);
  const state = { track: { id: "a" }, position_ms: 1000, duration_ms: 60000, playing: true, speed: 1 };
  clock.sync(state);
  assert.equal(clock.msUntil(2000), 1000);
  now = 200;
  assert.equal(clock.msUntil(2000), 800);
  now = 2000;
  assert.equal(clock.msUntil(2000), -1000, "targets already behind report negative");
});

test("msUntil honors playback speed and pauses", () => {
  let now = 0;
  const clock = createPlaybackClock(() => now);
  const state = { track: { id: "a" }, position_ms: 1000, duration_ms: 60000, playing: true, speed: 2 };
  clock.sync(state);
  now = 100;
  assert.equal(clock.msUntil(3000), 900, "(3000-1000-200)/2");
  clock.sync({ ...state, playing: false });
  assert.equal(clock.msUntil(3000), Infinity);
});

test("msUntil is Infinity before any sync and for non-finite targets", () => {
  const clock = createPlaybackClock(() => 0);
  assert.equal(clock.msUntil(1000), Infinity);
  let now = 0;
  const synced = createPlaybackClock(() => now);
  synced.sync({ track: { id: "a" }, position_ms: 0, playing: true, speed: 1 });
  assert.equal(synced.msUntil(Infinity), Infinity);
});
