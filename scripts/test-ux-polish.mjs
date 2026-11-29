import { test } from "node:test";
import assert from "node:assert/strict";
import { bindListSearch } from "../app/js/ui.js";
import { edgeScrollStep } from "../app/js/list-state.js";

test("list search defers filtering while composing and applies once after commit", () => {
  const handlers = {};
  const input = { value: "", composing: false, addEventListener: (name, fn) => { handlers[name] = fn; } };
  const seen = [];
  bindListSearch(input, (value) => seen.push(value));
  handlers.input({});
  assert.deepEqual(seen, [""]);
  input.value = "六月";
  handlers.compositionstart();
  handlers.input({}); // 组字阶段的候选输入不重建结果
  assert.deepEqual(seen, [""]);
  input.value = "六月的清晨";
  handlers.compositionend();
  assert.deepEqual(seen, ["", "六月的清晨"]);
  handlers.input({}); // 组字结束后随行的最终 input 再应用一次，结果一致
  assert.deepEqual(seen, ["", "六月的清晨", "六月的清晨"]);
});

test("list search still applies while an input event carries isComposing via the element flag", () => {
  const handlers = {};
  const input = { value: "晴天", addEventListener: (name, fn) => { handlers[name] = fn; } };
  const seen = [];
  bindListSearch(input, (value) => seen.push(value));
  input.composing = true;
  handlers.input({});
  assert.deepEqual(seen, []);
  input.composing = false;
  handlers.input({});
  assert.deepEqual(seen, ["晴天"]);
});

test("drag edge scrolling accelerates near edges and stays still in the middle", () => {
  assert.equal(edgeScrollStep(200, 100, 500), 0);
  assert.equal(edgeScrollStep(143, 100, 500), -1);
  assert.equal(edgeScrollStep(90, 100, 500), -14);
  assert.ok(Math.abs(edgeScrollStep(90, 100, 500)) > Math.abs(edgeScrollStep(130, 100, 500)));
  assert.equal(edgeScrollStep(0, 100, 500), -24); // 越界钳制到最大步长
  assert.equal(edgeScrollStep(480, 100, 500), 6);
  assert.equal(edgeScrollStep(600, 100, 500), 24);
});
