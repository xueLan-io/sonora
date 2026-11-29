import { test } from "node:test";
import assert from "node:assert/strict";
import { createPlaybackClock } from "../app/js/playback-clock.js";
test("duplicate snapshots do not flash lyrics back across a line boundary", () => {
  let now = 0;
  const clock = createPlaybackClock(() => now);
  const state = { track: { id: "a" }, position_ms: 950, duration_ms: 10000, playing: true, speed: 1 };
  clock.sync(state); now = 100;
  assert.equal(clock.read(), 1050);
  clock.sync({ ...state });
  assert.equal(clock.read(), 1050);
  clock.sync({ ...state, position_ms: 1000 });
  assert.equal(clock.read(), 1050);
});
test("seek, pause, speed and new songs resolve to the correct presentation time", () => {
  let now = 0;
  const clock = createPlaybackClock(() => now);
  const state = { track: { id: "a" }, position_ms: 9000, duration_ms: 10000, playing: true, speed: 1 };
  clock.sync(state); now = 400; assert.equal(clock.read(), 9400);
  clock.sync({ ...state, position_ms: 2000 }); assert.equal(clock.read(), 2000);
  clock.sync({ ...state, position_ms: 2000, playing: false }); now = 900; assert.equal(clock.read(), 2000);
  clock.sync({ ...state, track: { id: "b" }, position_ms: 0, speed: 2 }); now = 1000; assert.equal(clock.read(), 200);
});

test("late native refreshes never rewind an already painted word or line", () => {
  let now = 0;
  const clock = createPlaybackClock(() => now);
  const state = { track: { id: "a" }, position_ms: 1000, duration_ms: 10000, playing: true, speed: 1 };
  clock.sync(state); now = 600;
  const painted = clock.read();
  clock.sync({ ...state, position_ms: 1100 });
  assert(clock.read() >= painted);
  now = 900;
  const beforeRefresh = clock.read();
  clock.sync({ ...state, position_ms: 1400 });
  assert(clock.read() >= beforeRefresh);
  clock.sync({ ...state, position_ms: 1300 }, true);
  assert.equal(clock.read(), 1300, "explicit short backward seeks still apply immediately");
});

test("repeated identical refreshes do not start a second extrapolation window", () => {
  let now = 0;
  const clock = createPlaybackClock(() => now);
  const state = { track: { id: "a" }, position_ms: 1000, duration_ms: 10000, playing: true, speed: 1 };
  clock.sync(state);
  for (now = 100; now <= 2000; now += 100) {
    const painted = clock.read();
    clock.sync({ ...state });
    assert.equal(clock.read(), painted);
    assert(clock.read() <= 1600);
  }
});
