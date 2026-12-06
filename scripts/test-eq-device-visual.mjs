import { test } from "node:test";
import assert from "node:assert/strict";
import {
  clampGain, deviceKind, deviceArtHtml, DEVICE_LABELS, gainToY,
  curvePoints, curvePath, playConnectAnimation,
} from "../app/js/eq-device-visual.js";

test("device names map to a drawable kind", () => {
  assert.equal(deviceKind("AirPods Pro"), "earbuds");
  assert.equal(deviceKind("蓝牙耳机 TWS"), "earbuds");
  assert.equal(deviceKind("客厅音箱"), "speaker");
  assert.equal(deviceKind("Soundbar"), "speaker");
  assert.equal(deviceKind("桌面 DAC"), "dac");
  assert.equal(deviceKind("耳放"), "dac");
  assert.equal(deviceKind("随便起的名字"), "headphones");
  for (const kind of ["earbuds", "headphones", "speaker", "dac"]) {
    assert.ok(DEVICE_LABELS[kind]);
    const html = deviceArtHtml(kind);
    assert.ok(html.includes(`device-art-${kind}`));
    assert.ok(html.includes("<svg") && html.includes('viewBox="0 0 180 130"'));
  }
});

test("gain is clamped and mapped with +12 at the top", () => {
  assert.equal(clampGain(99), 12);
  assert.equal(clampGain(-99), -12);
  assert.equal(clampGain("bad"), 0);
  assert.equal(clampGain(3.7), 3.7);
  assert.equal(gainToY(12, 10, 100), 10);
  assert.equal(gainToY(-12, 10, 100), 110);
  assert.equal(gainToY(0, 10, 100), 60);
});

test("curve points span the full width and keep a valid path", () => {
  const gains = [-12, -6, 0, 6, 12, 6, 0, -6, -12, 0];
  const pts = curvePoints(gains, 100, 40, { left: 4, right: 4, top: 4, bottom: 4 });
  assert.equal(pts.length, 10);
  assert.equal(pts[0].x, 4);
  assert.equal(pts[9].x, 96);
  assert.equal(pts[0].y, 36);
  assert.equal(pts[4].y, 4);
  assert.ok(pts.every((p) => Number.isFinite(p.x) && Number.isFinite(p.y)));
  const path = curvePath(gains, 100, 40);
  assert.ok(path.startsWith("M"));
  assert.equal((path.match(/L/g) || []).length, 9);
  assert.ok(curvePoints([], 100, 40).length === 0);
});

test("connection animation respects reduced motion and can be cancelled", () => {
  const stage = { dataset: {} };
  const text = { textContent: "" };
  const originalMatchMedia = globalThis.matchMedia;
  const originalSetTimeout = globalThis.setTimeout;
  try {
    globalThis.matchMedia = () => ({ matches: true });
    playConnectAnimation(stage, text, "DAC");
    assert.equal(stage.dataset.state, "connected");
    assert.equal(text.textContent, "已连接「DAC」");

    const callbacks = [];
    globalThis.matchMedia = () => ({ matches: false });
    globalThis.setTimeout = (fn) => { callbacks.push(fn); return callbacks.length; };
    const cancel = playConnectAnimation(stage, text, "耳机");
    assert.equal(stage.dataset.state, "connecting");
    assert.equal(text.textContent, "正在搜索「耳机」…");
    assert.equal(callbacks.length, 3);
    callbacks[0]();
    assert.equal(text.textContent, "正在连接「耳机」…");
    callbacks[1]();
    assert.equal(text.textContent, "已连接「耳机」");
    callbacks[2]();
    assert.equal(stage.dataset.state, "connected");
    cancel();
  } finally {
    globalThis.matchMedia = originalMatchMedia;
    globalThis.setTimeout = originalSetTimeout;
  }
});
