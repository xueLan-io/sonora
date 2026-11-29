import { test } from "node:test";
import assert from "node:assert/strict";
import { parseClipTime, formatClipTime, clipRange, moveClipRange, clipView, waveformPeaks } from "../app/js/clip-selection.js";

test("clip clock supports milliseconds and hours without accepting overflowing seconds or invalid drafts", () => {
  assert.equal(parseClipTime("00:42.125"), 42125);
  assert.equal(parseClipTime("1:02:03.456"), 3723456);
  assert.equal(parseClipTime("12.1"), 12100);
  for (const text of ["", "-1", "NaN", "00:99", "1:60:00", "1:0.0001", "1::2", "  "]) assert.equal(parseClipTime(text), null, text);
  for (const time of [0, 1, 999, 59999, 60000, 3599999, 3723456]) assert.equal(parseClipTime(formatClipTime(time)), time);
  assert.equal(formatClipTime(59999, 1), "01:00.0");
});
test("reversed drags, file edges and moving a selection preserve a valid nonempty range", () => {
  assert.deepEqual(clipRange(900, 100, 1000), { a: 100, b: 900 });
  assert.deepEqual(clipRange(-100, 2000, 1000), { a: 0, b: 1000 });
  assert.deepEqual(clipRange(1000, 1000, 1000), { a: 999, b: 1000 });
  for (const delta of [-10000, -1, 0, 1, 10000]) {
    const moved = moveClipRange({ a: 200, b: 700 }, delta, 1000);
    assert.equal(moved.b - moved.a, 500);
    assert(moved.a >= 0 && moved.b <= 1000);
  }
  assert.deepEqual(clipView(-2000, 3000, 10000), { from: 0, to: 5000 });
  assert.deepEqual(clipView(9800, 10500, 10000), { from: 9000, to: 10000 });
});
test("zoomed waveform reads the source time range and keeps narrow transients visible", () => {
  const wave = { sample_rate: 1000, frames_per_peak: 100, peaks: [0, .2, 1, .1, .6, 0, 0, 0, 0, .8] };
  assert.deepEqual(Array.from(waveformPeaks(wave, 0, 1000, 2)).map(x => +x.toFixed(2)), [1, .8]);
  assert.deepEqual(Array.from(waveformPeaks(wave, 400, 800, 2)).map(x => +x.toFixed(2)), [.6, 0]);
  assert.equal(waveformPeaks(wave, 0, 1000, 0).length, 0);
});
