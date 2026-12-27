// 聆听健康计时内核：连续聆听、休息/稍后提醒、高音量保护与音量上限同步。
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  ListeningHealthClock, healthSettings, DEFAULT_HEALTH,
  TICK_MS, PAUSE_RESET_MS, BREAK_REST_MS, SNOOZE_MS, HIGH_VOLUME_MS,
} from "../app/js/listening-health-clock.js";

function makeClock(config = {}) {
  let nowMs = 1_000_000;
  const events = [];
  const limits = [];
  const clock = new ListeningHealthClock({
    now: () => nowMs,
    notify: (kind, detail) => events.push({ kind, detail }),
    onVolumeLimit: limit => limits.push(limit),
  });
  clock.configure({ listening_health: config });
  return {
    clock, events, limits,
    advance(ms) {
      const steps = Math.floor(ms / TICK_MS);
      for (let i = 0; i < steps; i++) {
        nowMs += TICK_MS;
        clock.tick();
      }
    },
    jump(ms) { nowMs += ms; },
  };
}

const playingState = (overrides = {}) => ({
  playing: true, track: { id: "t1" }, volume: 0.6, muted: false, ...overrides,
});

test("defaults are 60 minutes / high-volume alert on / volume cap off", () => {
  assert.deepEqual(healthSettings(null), DEFAULT_HEALTH);
  assert.equal(DEFAULT_HEALTH.break_minutes, 60);
  assert.equal(DEFAULT_HEALTH.high_volume_alert, true);
  assert.equal(DEFAULT_HEALTH.volume_cap_enabled, false);
  const env = makeClock();
  assert.equal(env.limits.at(-1), 1);
  env.clock.configure({ listening_health: { volume_cap_enabled: true, volume_cap: 0.85 } });
  assert.equal(env.limits.at(-1), 0.85);
});

test("break reminder waits for the current song to finish instead of interrupting", () => {
  const env = makeClock({ break_minutes: 30, high_volume_alert: false });
  env.clock.observe(playingState());
  env.advance(30 * 60 * 1000);
  assert.equal(env.events.length, 0, "到点不能中途掐歌");
  assert.equal(env.clock.pendingBreak, true);
  // 下一首开始：当前歌播完，此时才提醒
  env.clock.observe(playingState({ track: { id: "t2" } }));
  assert.equal(env.events.length, 1);
  assert.equal(env.events[0].kind, "break");
  assert.equal(env.events[0].detail.minutes, 30);
  assert.equal(env.clock.pendingBreak, false);
});

test("pausing also releases a pending break reminder", () => {
  const env = makeClock({ break_minutes: 30, high_volume_alert: false });
  env.clock.observe(playingState());
  env.advance(30 * 60 * 1000);
  env.clock.observe({ ...playingState(), playing: false });
  assert.equal(env.events.filter(e => e.kind === "break").length, 1);
});

test("pausing over two minutes resets the continuous listening counter", () => {
  const env = makeClock({ break_minutes: 60, high_volume_alert: false });
  env.clock.observe(playingState());
  env.advance(50 * 60 * 1000);
  env.clock.observe({ ...playingState(), playing: false });
  env.jump(PAUSE_RESET_MS + 1000);
  env.clock.tick();
  assert.equal(env.clock.listeningMs, 0);
  env.clock.observe(playingState());
  env.advance(30 * 60 * 1000);
  assert.equal(env.clock.pendingBreak, false);
});

test("rest 5 minutes pauses playback, recovers on time, and can be cancelled", () => {
  const env = makeClock({ break_minutes: 30, high_volume_alert: false });
  env.clock.observe(playingState());
  env.advance(30 * 60 * 1000);
  env.clock.observe({ ...playingState(), playing: false });
  env.clock.startRest();
  assert.equal(env.clock.restUntil !== null, true);
  env.jump(BREAK_REST_MS + 1000);
  env.clock.tick();
  assert.equal(env.events.at(-1).kind, "rest_end");
  assert.equal(env.clock.restUntil, null);

  // 休息中用户自己按播放：立即取消休息，不强制暂停
  env.clock.startRest();
  env.clock.observe(playingState());
  assert.equal(env.clock.restUntil, null);
  assert.equal(env.events.filter(e => e.kind === "rest_end").length, 1);
});

test("snooze defers the reminder by 15 minutes", () => {
  const env = makeClock({ break_minutes: 30, high_volume_alert: false });
  env.clock.observe(playingState());
  env.advance(30 * 60 * 1000);
  env.clock.observe({ ...playingState(), playing: false });
  env.clock.snooze();
  assert.equal(env.events.filter(e => e.kind === "break").length, 1);
  env.clock.observe(playingState());
  env.jump(SNOOZE_MS + 1000);
  env.clock.observe(playingState({ track: { id: "t2" } }));
  assert.equal(env.clock.pendingBreak, true);
  env.clock.observe({ ...playingState(), playing: false, track: { id: "t2" } });
  assert.equal(env.events.filter(e => e.kind === "break").length, 2);
});

test("high volume above 80% warns once per three-minute stretch", () => {
  const env = makeClock({ break_minutes: 0, high_volume_alert: true });
  env.clock.observe(playingState({ volume: 0.9 }));
  env.advance(HIGH_VOLUME_MS + 10 * 60 * 1000);
  assert.equal(env.events.filter(e => e.kind === "high_volume").length, 1);
  // 音量降下来后允许下一轮再提醒
  env.clock.observe(playingState({ volume: 0.5 }));
  env.clock.tick();
  assert.equal(env.clock.highVolumeAlerted, false);
  env.clock.observe(playingState({ volume: 0.9 }));
  env.advance(HIGH_VOLUME_MS);
  assert.equal(env.events.filter(e => e.kind === "high_volume").length, 2);
});

test("muted playback does not count as high volume", () => {
  const env = makeClock({ break_minutes: 0, high_volume_alert: true });
  env.clock.observe(playingState({ volume: 0.95, muted: true }));
  env.advance(HIGH_VOLUME_MS + 60000);
  assert.equal(env.events.filter(e => e.kind === "high_volume").length, 0);
});
