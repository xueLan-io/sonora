import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

function setup(patchSettings) {
  const store = { settings: { wasapi_exclusive: false, output_device: null, theme: "dark" } };
  const document = new EventTarget();
  class CustomEvent extends Event { constructor(type, init) { super(type); this.detail = init?.detail; } }
  const api = { patchSettings, getSettings: async () => ({ wasapi_exclusive: false, output_device: null, theme: "light" }) };
  const source = readFileSync(new URL("../app/js/settings-state.js", import.meta.url), "utf8")
    .replace(/^import .*;\r?\n/gm, "").replaceAll("export ", "");
  const { updateSettings } = new Function("api", "store", "toast", "document", "CustomEvent", `${source}\nreturn { updateSettings };`)(api, store, () => {}, document, CustomEvent);
  return { store, updateSettings };
}

test("exclusive preference becomes saved only after the engine acknowledges output", async () => {
  let acknowledge;
  const { store, updateSettings } = setup(() => new Promise(resolve => { acknowledge = resolve; }));
  const pending = updateSettings({ wasapi_exclusive: true });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(store.settings.wasapi_exclusive, false);
  acknowledge({ wasapi_exclusive: true }); await pending;
  assert.equal(store.settings.wasapi_exclusive, true);
});

test("failed output change restores its fields and preserves another pending setting", async () => {
  const { store, updateSettings } = setup(async patch => {
    if ("wasapi_exclusive" in patch) throw Error("device in use; original output restored");
    return { theme: patch.theme };
  });
  const rejected = updateSettings({ wasapi_exclusive: true });
  const next = updateSettings({ theme: "light" });
  await assert.rejects(rejected, /device in use/); await next;
  assert.equal(store.settings.wasapi_exclusive, false);
  assert.equal(store.settings.theme, "light");
});

test("rapid output changes remain serial and an old acknowledgement cannot replace the newer choice", async () => {
  const pending = [];
  const { store, updateSettings } = setup(patch => new Promise(resolve => pending.push({ patch, resolve })));
  const first = updateSettings({ wasapi_exclusive: true });
  const second = updateSettings({ wasapi_exclusive: false });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pending.length, 1);
  pending[0].resolve({ wasapi_exclusive: true }); await first;
  assert.equal(store.settings.wasapi_exclusive, false);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pending.length, 2);
  pending[1].resolve({ wasapi_exclusive: false }); await second;
  assert.equal(store.settings.wasapi_exclusive, false);
});
