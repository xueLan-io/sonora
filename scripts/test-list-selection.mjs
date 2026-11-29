import { test } from "node:test";
import assert from "node:assert/strict";
import { createSelection } from "../app/js/list-selection.js";

const rows = ids => ids.map(id => ({ id }));
const sorted = selection => selection.ids().sort();

test("勾选跟随唯一 ID：列表重排与重绘不掉选", () => {
  const selection = createSelection();
  selection.bind(rows(["a", "b", "c", "d", "e"]));
  selection.toggle("a");
  selection.toggle("c");
  assert.deepEqual(sorted(selection), ["a", "c"]);
  // 播放切歌 / 扫描完成触发的重绘：列表重排后先前的勾选必须保留
  selection.bind(rows(["c", "a", "e", "d", "b"]));
  assert.deepEqual(sorted(selection), ["a", "c"]);
  // 同一列表反复 bind（滚动窗口重绘）也不丢
  selection.bind(rows(["c", "a", "e", "d", "b"]));
  assert.deepEqual(sorted(selection), ["a", "c"]);
});

test("只清理已从音乐库消失的 ID，离开当前视图的勾选保留", () => {
  const selection = createSelection();
  selection.bind(rows(["a", "b", "c"]));
  selection.toggle("a");
  selection.toggle("b");
  // 异步重绘后当前视图变化（新导入 / 视图切换过滤），但曲目仍在音乐库
  selection.bind(rows(["x", "y"]), ["a", "b", "c", "x", "y"]);
  assert.deepEqual(sorted(selection), ["a", "b"]);
  // 曲目真正从音乐库移除后，勾选随之清理
  selection.bind(rows(["x", "y"]), ["x", "y"]);
  assert.deepEqual(selection.ids(), []);
  // 未提供 known 时以当前列表为准（兼容旧调用）：不在列表中的勾选被清理
  selection.bind(rows(["x", "y"]));
  selection.toggle("x");
  selection.bind(rows(["y"]));
  assert.deepEqual(selection.ids(), []);
});

test("shift 范围锚点跟随曲目 ID 而不是数组下标", () => {
  const selection = createSelection();
  selection.bind(rows(["a", "b", "c", "d", "e"]));
  selection.toggle("b"); // 锚点 = b
  // 重排后 b 在新位置 3：追加 shift 到 a 应展开 b..a。
  // 若锚点是旧下标 1，会错误展开 d..a（e,d,c,b,a 的位置 0..3 差一档）。
  selection.bind(rows(["e", "d", "c", "b", "a"]));
  selection.rangeTo("a", true);
  assert.deepEqual(sorted(selection), ["a", "b"]);
  assert.equal(selection.anchorId(), "a");
  // 替换语义：从新锚点 a 到 e 覆盖整个列表
  selection.rangeTo("e");
  assert.deepEqual(sorted(selection), ["a", "b", "c", "d", "e"]);
});

test("复选框 shift 点击追加范围，不清掉先前的勾选", () => {
  const selection = createSelection();
  selection.bind(rows(["a", "b", "c", "d", "e"]));
  selection.toggle("a");
  selection.toggle("b"); // 锚点 = b
  selection.rangeTo("d", true);
  assert.deepEqual(sorted(selection), ["a", "b", "c", "d"]);
});

test("锚点失效时 shift 退化为单选 toggle", () => {
  const selection = createSelection();
  selection.bind(rows(["a", "b", "c"]));
  selection.toggle("b");
  selection.bind(rows(["x", "y"]), ["a", "b", "c", "x", "y"]);
  selection.rangeTo("y");
  assert.deepEqual(selection.ids(), ["y"]);
  assert.equal(selection.anchorId(), "y");
});

test("普通单击替换为单选，clear 同时清掉锚点", () => {
  const selection = createSelection();
  selection.bind(rows(["a", "b", "c"]));
  selection.toggle("a");
  selection.solo("c");
  assert.deepEqual(selection.ids(), ["c"]);
  assert.equal(selection.anchorId(), "c");
  selection.clear();
  assert.equal(selection.size, 0);
  assert.equal(selection.anchorId(), null);
  // 清空后 shift 直接展开为单选
  selection.rangeTo("b");
  assert.deepEqual(selection.ids(), ["b"]);
});

test("replaceAll 与 add/delete 维持 Set 语义并跟踪锚点", () => {
  const selection = createSelection();
  selection.bind(rows(["a", "b", "c"]));
  selection.replaceAll(rows(["a", "c"]));
  assert.deepEqual(sorted(selection), ["a", "c"]);
  assert.equal(selection.has("b"), false);
  selection.add("b");
  assert.equal(selection.size, 3);
  selection.delete("a");
  assert.deepEqual(sorted(selection), ["b", "c"]);
  assert.equal(selection.anchorId(), null);
});
