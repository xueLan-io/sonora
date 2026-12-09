// 批 8 的壁纸导入逻辑：黑名单过滤、按 folder + modified 去重、预览缓存 key。
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  blocklistOf,
  importCandidates,
  previewCacheKey,
} from "../app/js/wallpaper-candidates.js";

const candidate = (overrides = {}) => ({
  id: "431960-folder",
  title: "示例壁纸",
  kind: "picture",
  folder: "D:\\Wallpaper\\431960-folder",
  preview: "D:\\Wallpaper\\431960-folder\\p.png",
  supported: true,
  reason: "",
  modified: 100,
  previewModified: 100,
  ...overrides,
});

test("a blocked wallpaper disappears from the import list and comes back after unblocking", () => {
  const list = [candidate(), candidate({ id: "other-folder", folder: "D:\\Wallpaper\\other-folder", title: "另一张" })];
  assert.equal(importCandidates(list, []).length, 2);
  const blocked = importCandidates(list, ["431960-folder"]);
  assert.deepEqual(blocked.map(item => item.id), ["other-folder"]);
  // 解除只是把名字从黑名单里拿掉，候选本身没被改动
  assert.equal(importCandidates(list, []).length, 2);
  assert.equal(list.length, 2);
});

test("the same source folder edited in place stays one candidate keyed by folder and modified", () => {
  const list = [
    candidate({ modified: 100 }),
    candidate({ modified: 200, title: "改过标题的同一张" }),
  ];
  const result = importCandidates(list, []);
  assert.equal(result.length, 2, "folder + modified 不同视为两次扫描结果");
  assert.equal(importCandidates([candidate({ modified: 100 }), candidate({ modified: 100 })], []).length, 1);
});

test("preview cache keys change when the preview file changes, so the old image is not reused", () => {
  const before = previewCacheKey({ preview_path: "D:\\w\\p.png", preview_modified: 100 });
  const after = previewCacheKey({ preview_path: "D:\\w\\p.png", preview_modified: 200 });
  assert.notEqual(before, after);
  assert.equal(previewCacheKey({ preview_path: "D:\\w\\p.png", preview_modified: 100 }), before);
  // 老版本设置里没有 preview_modified，回调成 0 仍然稳定
  assert.equal(previewCacheKey({ preview_path: "D:\\w\\p.png" }), "D:\\w\\p.png#0");
});

test("only string blocklist entries survive, and candidates are ordered by title", () => {
  assert.deepEqual(blocklistOf(["a", "", null, 3, "b"]), ["a", "b"]);
  assert.deepEqual(blocklistOf(null), []);
  const list = [
    candidate({ id: "b", folder: "D:\\b", title: "B 壁纸" }),
    candidate({ id: "a", folder: "D:\\a", title: "A 壁纸" }),
  ];
  assert.deepEqual(importCandidates(list, []).map(item => item.title), ["A 壁纸", "B 壁纸"]);
});
