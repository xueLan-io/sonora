import { test } from "node:test";
import assert from "node:assert/strict";
import { parsePlaybackTime } from "../app/js/playback-time.js";
test("jump time preserves milliseconds and rejects ambiguous or overflowing input", () => {
  assert.equal(parsePlaybackTime("83.125"),83125);
  assert.equal(parsePlaybackTime("1:23.5"),83500);
  assert.equal(parsePlaybackTime("1:02:03.001"),3723001);
  assert.equal(parsePlaybackTime("0"),0);
  for (const text of ["", " ", "-2", "1:60", "1:2", "1:99:01", "abc", "1.2345", "Infinity", "9007199254740991"]) assert.equal(parsePlaybackTime(text),null,text);
});
