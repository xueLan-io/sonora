import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");

test("loudness commands are registered in Rust and exposed through api.js", () => {
  const lib = read("../src-tauri/src/lib.rs");
  const api = read("../app/js/api.js");
  for (const [fn, command] of [["scanLoudness", "scan_loudness"], ["getLoudnessStatus", "get_loudness_status"]]) {
    assert.match(api, new RegExp(`${fn}: \\(\\) => invoke\\("${command}"\\)`));
    assert.match(lib, new RegExp(`commands::loudness::${command}`));
  }
});

test("playback settings renders the loudness scan entry and the shared progress overlay labels it", () => {
  const layout = read("../app/js/settings-layout.js");
  const main = read("../app/js/main.js");
  assert.match(layout, /id: "scan-loudness"/);
  assert.match(layout, /id: "loudness-status"/);
  assert.match(layout, /api\.scanLoudness\(\)/);
  assert.match(layout, /api\.getLoudnessStatus\(\)/);
  assert.match(layout, /library-refreshed/);
  assert.match(main, /p\.kind === "loudness" \? "正在分析响度"/);
  // 进度浮层取消走既有 cancel_scan 通道，不新增取消命令
  assert.match(layout, /cancelled/);
});

test("loudness sidecar table is persisted, snapshotted and cleaned with tracks", () => {
  const db = read("../src-tauri/src/db/mod.rs");
  assert.match(db, /TableDefinition::new\("loudness"\)/);
  assert.match(db, /for definition in \[TRACKS, PLAYLISTS, STATS, SETTINGS, ARTIST_META\]/);
  assert.match(db, /read\.open_table\(LOUDNESS\)/);
  assert.match(db, /pub fn loudness_measurement\(&self, track_id: &str\)/);
  assert.match(db, /pub fn all_loudness\(&self\)/);
  assert.match(db, /pub fn set_loudness_measurements\(/);
  assert.equal((db.match(/tx\.open_table\(LOUDNESS\)/g) || []).length >= 4, true, "建表/合并/移除/写入都应触达 loudness 表");
});

test("engine falls back to measured loudness only when tag gain or peak is missing", () => {
  const playlist = read("../src-tauri/src/audio/engine/playlist.rs");
  assert.match(playlist, /if gain_db\.is_none\(\) \|\| peak\.is_none\(\)/);
  assert.match(playlist, /self\.db\.loudness_measurement\(&track\.id\)/);
  assert.match(playlist, /gain_db = Some\(measured\.replay_gain_db\(\)\)/);
  assert.match(playlist, /peak = Some\(measured\.true_peak\)/);
});
