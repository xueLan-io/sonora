import { test } from "node:test";
import assert from "node:assert/strict";
import { createPlayerSync } from "../app/js/player-sync.js";
import { shortcutFromEvent } from "../app/js/shortcut-capture.js";

const state = id => ({ track: { id }, position_ms: 0 });
test("a stuck statistics request cannot stop natural track and progress updates", async () => {
  let next = state("first"); const rendered = [], stats = [];
  const sync = createPlayerSync({ read: async () => next, render: s => rendered.push(s.track.id), onTrack: id => { stats.push(id); return new Promise(() => {}); } });
  await sync.poll(); next = state("second"); await sync.poll(); sync.push(state("third")); await Promise.resolve();
  assert.deepEqual(rendered, ["first", "second", "third"]);
  assert.deepEqual(stats, ["first", "second", "third"]);
});
test("an older IPC snapshot cannot overwrite a newer native track event", async () => {
  let resolveRead; const rendered = [];
  const sync = createPlayerSync({ read: () => new Promise(resolve => { resolveRead = resolve; }), render: s => rendered.push(s.track.id) });
  const polling = sync.poll(); await Promise.resolve(); sync.push(state("next")); resolveRead(state("old")); await polling;
  assert.deepEqual(rendered,["next"]);
});
test("polling recovers from read failure and keeps requests bounded", async () => {
  let calls = 0; const rendered = [];
  const sync = createPlayerSync({ read: async () => { if (++calls === 1) throw Error("transient"); return state("recovered"); }, render: s => rendered.push(s.track.id) });
  await assert.rejects(sync.poll()); await Promise.all([sync.poll(),sync.poll()]);
  assert.equal(calls,2); assert.deepEqual(rendered,["recovered"]);
});
test("a lost IPC reply times out, allows recovery, and cannot replay its stale track", async () => {
  let resolveLost, calls = 0;
  const rendered = [];
  const sync = createPlayerSync({ timeoutMs: 20, read: () => ++calls === 1
    ? new Promise(resolve => { resolveLost = resolve; }) : Promise.resolve(state("next")),
    render: s => rendered.push(s.track.id) });
  await assert.rejects(Promise.race([sync.poll(), new Promise((_, reject) => setTimeout(() => reject(Error("poll never recovered")), 150))]), /播放状态读取超时/);
  await sync.poll();
  resolveLost(state("old")); await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(rendered, ["next"]);
});
test("native revisions reject delayed events and keep a newer snapshot despite an older event", async () => {
  let resolveRead; const rendered = [];
  const snapshot = (id, revision) => ({ ...state(id), revision });
  const sync = createPlayerSync({ read: () => new Promise(resolve => { resolveRead = resolve; }), render: s => rendered.push(s.track.id) });
  sync.push(snapshot("first", 1));
  const polling = sync.poll();
  await Promise.resolve();
  sync.push(snapshot("second", 2));
  resolveRead(snapshot("third", 3)); await polling;
  sync.push(snapshot("old", 2));
  assert.deepEqual(rendered, ["first", "second", "third"]);
});
test("repeated lost replies keep native requests bounded and events can still render", async () => {
  let calls = 0; const rendered = [];
  const sync = createPlayerSync({ timeoutMs: 10, read: () => { calls++; return new Promise(() => {}); }, render: s => rendered.push(s.track.id) });
  for (let i = 0; i < 5; i++) await assert.rejects(Promise.race([sync.poll(), new Promise((_, reject) => setTimeout(() => reject(Error("poll never recovered")), 80))]));
  assert.equal(calls, 2);
  sync.push(state("still-playing"));
  assert.deepEqual(rendered, ["still-playing"]);
});
test("replies lost beyond the abandon deadline are dropped and the watchdog recovers", async () => {
  let calls = 0; const rendered = [];
  const sync = createPlayerSync({ timeoutMs: 10, abandonMs: 60, read: () => { calls++; return calls <= 2 ? new Promise(() => {}) : Promise.resolve(state("recovered")); }, render: s => rendered.push(s.track.id) });
  await assert.rejects(Promise.race([sync.poll(), new Promise((_, reject) => setTimeout(() => reject(Error("poll never recovered")), 80))]), /播放状态读取超时/);
  await assert.rejects(Promise.race([sync.poll(), new Promise((_, reject) => setTimeout(() => reject(Error("poll never recovered")), 80))]), /播放状态读取超时/);
  await assert.rejects(sync.poll(), /播放状态请求未返回/);
  await new Promise(resolve => setTimeout(resolve, 70));
  await sync.poll();
  assert.deepEqual(rendered, ["recovered"]);
  assert.equal(sync.diagnostics().outstanding, 0);
  assert.ok(sync.diagnostics().abandoned >= 2);
});
test("a transient renderer failure retries the same publication without losing track work", async () => {
  let attempts = 0; const tracks = [];
  const sync = createPlayerSync({ read: async () => ({ ...state("next"), revision: 5 }), render: () => { if (++attempts === 1) throw Error("render failure"); }, onTrack: id => tracks.push(id) });
  await assert.rejects(sync.poll(), /render failure/);
  await sync.poll(); await Promise.resolve();
  assert.equal(attempts, 2); assert.deepEqual(tracks, ["next"]);
  assert.equal(sync.diagnostics().revision, 5);
  assert.match(sync.diagnostics().failures[0].message, /render failure/);
});
test("shortcut capture uses physical keys and handles modifiers, IME, cancel and invalid input", () => {
  const event = { code: "KeyQ", key: "手", ctrlKey: true, altKey: true };
  assert.equal(shortcutFromEvent(event).value,"Ctrl+Alt+Q");
  assert.equal(shortcutFromEvent({...event,code:"ArrowRight"}).value,"Ctrl+Alt+Right");
  assert.equal(shortcutFromEvent({...event,code:"F24",shiftKey:true}).value,"Ctrl+Alt+Shift+F24");
  assert.deepEqual(shortcutFromEvent({code:"Escape"}),{cancel:true});
  assert.equal(shortcutFromEvent({...event,isComposing:true}),null);
  assert.equal(shortcutFromEvent({...event,repeat:true}),null);
  assert.equal(shortcutFromEvent({...event,code:"ControlLeft"}),null);
  assert.ok(shortcutFromEvent({code:"Space"}).error);
  assert.ok(shortcutFromEvent({...event,code:"Enter"}).error);
});
