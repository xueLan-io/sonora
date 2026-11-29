import { test } from "node:test";
import assert from "node:assert/strict";
import { scrollAnchor, anchorScroll } from "../app/js/list-state.js";
import { bindSingleLineSubmit, formDirtyCheck } from "../app/js/ui.js";

test("detail return follows the same track and row offset after reorder", () => {
  const before = ["a", "b", "c", "d"], saved = scrollAnchor(before, 147, 64);
  assert.equal(anchorScroll(["d", "c", "a", "b"], saved, 64), 83);
  assert.equal(anchorScroll(before, saved, 64), 147);
});
test("detail return handles removed tracks, shrinking lists and empty collections", () => {
  const saved = scrollAnchor(["a", "b", "c", "d"], 205, 64);
  assert.equal(anchorScroll(["a", "b"], saved, 64), 77);
  assert.equal(anchorScroll([], saved, 64), 0);
  assert.equal(anchorScroll(["a"], null, 64), 0);
});
test("single-line Enter submits once while composing, held Enter and textarea do not submit", () => {
  const handlers = {}, body = { addEventListener: (name, fn) => { handlers[name] = fn; } };
  let clicks = 0, prevented = 0;
  const button = { disabled: false, click() { clicks++; this.disabled = true; } };
  bindSingleLineSubmit(body, button);
  const enter = overrides => handlers.keydown({ key: "Enter", target: { matches: () => true }, preventDefault: () => { prevented++; }, ...overrides });
  handlers.compositionstart(); enter(); handlers.compositionend();
  enter({ isComposing: true }); enter({ keyCode: 229 }); enter({ repeat: true });
  enter({ target: { matches: () => false } });
  assert.equal(clicks, 0);
  enter(); enter();
  assert.equal(clicks, 1);
  assert.equal(prevented, 2);
});
test("dirty detection recognizes restored drafts, checkbox edits and multiline text", () => {
  const text = { type: "text", value: "原名称" }, checkbox = { type: "checkbox", value: "on", checked: false },
    lyrics = { value: "第一句\n第二句" };
  const dirty = formDirtyCheck({ querySelectorAll: () => [text, checkbox, lyrics] });
  assert.equal(dirty(), false);
  text.value = "新名称"; assert.equal(dirty(), true);
  text.value = "原名称"; assert.equal(dirty(), false);
  checkbox.checked = true; assert.equal(dirty(), true);
  checkbox.checked = false; lyrics.value += "\n第三句"; assert.equal(dirty(), true);
});
