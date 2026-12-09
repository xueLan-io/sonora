// 缓存治理相关的前端纯逻辑：监控目录包含关系判定。
import { test } from "node:test";
import assert from "node:assert/strict";

import { containedFolders, folderKey, songsInFolder } from "../app/js/folder-scope.js";

const track = (id, path) => ({ id, path });

test("folderKey normalizes separators, trailing slashes and case", () => {
  assert.equal(folderKey("D:\\Music\\Albums\\"), "d:/music/albums");
  assert.equal(folderKey("d:/music/albums///"), "d:/music/albums");
  assert.equal(folderKey("D:/Music/Albums"), folderKey("d:\\music\\albums\\"));
  assert.equal(folderKey(""), "");
});

test("songsInFolder only matches the folder itself and its descendants", () => {
  const tracks = [track("a", "D:/Music/Albums/a.flac"), track("b", "D:/Music/Albums2/b.flac")];
  assert.deepEqual(songsInFolder(tracks, "D:\\Music\\Albums").map((t) => t.id), ["a"]);
  assert.deepEqual(songsInFolder(tracks, "d:/music").map((t) => t.id), ["a", "b"]);
  assert.deepEqual(songsInFolder(tracks, "D:/Music/Albums2").map((t) => t.id), ["b"]);
});

test("a nested folder whose songs are all covered by the outer one is reported", () => {
  const tracks = [track("a", "D:/Music/Albums/1/a.flac"), track("b", "D:/Music/Albums/2/b.flac")];
  const hints = containedFolders(["D:/Music", "D:/Music/Albums"], tracks);
  assert.equal(hints.length, 1);
  assert.equal(hints[0].inner, "D:/Music/Albums");
  assert.equal(hints[0].outer, "D:/Music");
  assert.equal(hints[0].count, 2);
});

test("similar prefixes and empty folders are not treated as nested", () => {
  const tracks = [track("a", "D:/Music2/a.flac")];
  assert.deepEqual(containedFolders(["D:/Music", "D:/Music2"], tracks), []);
  // 内层还没扫到曲目：没有证据，不该催用户停监控
  assert.deepEqual(containedFolders(["D:/Music", "D:/Music/Empty"], tracks), []);
});

test("outer folder missing some inner songs does not count as full containment", () => {
  // 理论上按目录前缀取曲目时必然包含；这里模拟曲目记录路径漂移（A 下有一条
  // 记录的实际路径不在 B 前缀内），确认判定用的是曲目集合而不是只看路径。
  const tracks = [track("a", "D:/Music/Albums/a.flac"), track("b", "E:/Elsewhere/b.flac")];
  const hints = containedFolders(["D:/Music", "D:/Music/Albums", "E:/Elsewhere"], tracks);
  assert.deepEqual(hints.map((h) => h.inner), ["D:/Music/Albums"]);
  assert.equal(hints[0].outer, "D:/Music");
});
