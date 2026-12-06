import { test } from "node:test";
import assert from "node:assert/strict";
import {
  CUSTOM_ID, NAME_LIMIT, allProfiles, byName, findProfile, isDeviceProfile, keywordHit, matchDeviceProfile,
  mergeProfiles, newProfile, normalizeGains, parseKeywords, profileKind, sameGains, sameProfile,
  selectionState, uniqueName, userProfileId, userProfiles,
} from "../app/js/eq-profiles.js";

const gains = (v) => Array(10).fill(v);
const catalog = {
  universal: [{ id: "builtin:u:flat", name: "平直", scope: "universal", source: "builtin", gains: gains(0) }],
  device: [{ id: "builtin:d:0", name: "内置耳机", scope: "device", source: "builtin", gains: gains(1), match_names: ["pro", "耳机"] }],
};
const device = (id, name, keywords, extra = {}) => ({
  id, name, scope: "device", source: "user", gains: gains(2), device_kind: "headphones", match_names: keywords, note: "", ...extra,
});

test("gains are normalised to ten finite bands and compared with tolerance", () => {
  assert.deepEqual(normalizeGains([99, -99, "3.5", null, undefined]), [12, -12, 3.5, 0, 0, 0, 0, 0, 0, 0]);
  assert.deepEqual(normalizeGains(undefined), gains(0));
  assert.ok(sameGains(gains(0), [0, 0.001, -0.001, 0, 0, 0, 0, 0, 0, 0]));
  assert.ok(!sameGains(gains(0), gains(0).slice(0, 9)));
  assert.ok(!sameGains(gains(0), undefined));
});

test("profiles resolve by id with builtins ahead of user curves", () => {
  const settings = { eq_profiles: [{ id: "user:u:1", name: "我的", scope: "universal", source: "user", gains: gains(3) }] };
  assert.equal(userProfiles(settings).length, 1);
  assert.deepEqual(userProfiles({}), []);
  assert.deepEqual(userProfiles({ eq_profiles: "bad" }), []);
  assert.equal(allProfiles(settings, catalog).length, 3);
  assert.equal(findProfile("builtin:d:0", settings, catalog).name, "内置耳机");
  assert.equal(findProfile("user:u:1", settings, catalog).name, "我的");
  assert.equal(findProfile("missing", settings, catalog), null);
  assert.equal(findProfile("", settings, catalog), null);
  // 玩家曲线占用内置 id 时不会被它遮住内置曲线。
  const impostor = { eq_profiles: [{ id: "builtin:u:flat", name: "冒名", scope: "universal", source: "user", gains: gains(9) }] };
  assert.equal(findProfile("builtin:u:flat", impostor, catalog).name, "平直");
  assert.ok(isDeviceProfile(catalog.device[0]) && !isDeviceProfile(catalog.universal[0]));
});

test("profile art prefers the explicit kind and falls back to the name", () => {
  assert.equal(profileKind({ device_kind: "speaker", name: "随便" }), "speaker");
  assert.equal(profileKind({ device_kind: "unknown", name: "AirPods Pro" }), "earbuds");
  assert.equal(profileKind({ name: "客厅 DAC" }), "dac");
});

test("device matching ranks user over builtin then the longest keyword", () => {
  const profiles = [
    device("user:d:1", "耳机", ["耳机"]),
    device("user:d:2", "索尼耳机", ["SONY", "耳机"]),
    { id: "user:u:3", name: "通用", scope: "universal", source: "user", gains: gains(2), match_names: ["speaker"] },
    catalog.device[0],
  ];
  // 输入顺序不影响：玩家先于内置，同级取最长关键词，比较不分大小写。
  assert.equal(matchDeviceProfile(profiles, "WH-1000XM5 Sony Headphones 耳机").id, "user:d:2");
  assert.equal(matchDeviceProfile(profiles, "蓝牙耳机").id, "user:d:1");
  // 只有内置命中时才轮到内置（这里不能带“耳机”，否则会同时命中玩家曲线）。
  assert.equal(matchDeviceProfile(profiles, "某款 Pro").id, "builtin:d:0");
  // 玩家与内置都命中时玩家优先，哪怕内置的关键词更长。
  assert.equal(matchDeviceProfile(profiles, "Pro 耳机").id, "user:d:1");
  // 通用曲线不参与；空设备名不匹配。
  assert.equal(matchDeviceProfile(profiles, "Bluetooth Speaker"), null);
  assert.equal(matchDeviceProfile(profiles, "  "), null);
  assert.equal(matchDeviceProfile([], "AirPods"), null);
  assert.equal(keywordHit(device("user:d:1", "耳机", ["  ", "airpods"]), "AirPods Pro"), "airpods");
});

test("keyword text is split on mixed separators and de-duplicated", () => {
  assert.deepEqual(parseKeywords("AirPods, sony、WH-1000；耳机\nsony , "), ["AirPods", "sony", "WH-1000", "耳机"]);
  assert.deepEqual(parseKeywords(undefined), []);
});

test("import merges by id: new ones are added, identical ones skipped, differing ones flagged", () => {
  const existing = [device("user:d:1", "AirPods", ["airpods"]), device("user:d:2", "音箱", ["speaker"])];
  const same = device("user:d:1", "AirPods", ["airpods"]);
  const tweaked = device("user:d:2", "音箱改名", ["speaker"]);
  const fresh = device("user:d:9", "新曲线", ["dac"]);
  const before = structuredClone(existing);

  const kept = mergeProfiles(existing, [same, tweaked, fresh]);
  assert.deepEqual(kept.added.map((p) => p.id), ["user:d:9"]);
  assert.deepEqual(kept.conflicts.map((p) => p.id), ["user:d:2"]);
  // 默认保留本机版本；原列表不被修改。
  assert.deepEqual(kept.merged.map((p) => [p.id, p.name]), [["user:d:1", "AirPods"], ["user:d:2", "音箱"], ["user:d:9", "新曲线"]]);
  assert.deepEqual(existing, before);

  const overwritten = mergeProfiles(existing, [tweaked], { overwrite: true });
  assert.equal(overwritten.merged[1].name, "音箱改名");
  assert.equal(overwritten.conflicts.length, 1);

  // 名称相同但 id 不同是两条曲线，不再互相覆盖。
  const renamed = mergeProfiles(existing, [device("user:d:7", "AirPods", ["airpods"])]);
  assert.equal(renamed.added.length, 1);
  assert.equal(renamed.conflicts.length, 0);
  assert.equal(renamed.merged.length, 3);
});

test("sameProfile ignores ordering noise but honours gains, kind and keywords", () => {
  const base = device("user:d:1", "AirPods", ["airpods", "pro"]);
  assert.ok(sameProfile(base, device("user:d:1", "AirPods", ["airpods", "pro"], { note: "备注不同不算" })));
  assert.ok(!sameProfile(base, device("user:d:1", "AirPods", ["airpods"])));
  assert.ok(!sameProfile(base, device("user:d:1", "AirPods", ["airpods", "pro"], { device_kind: "earbuds" })));
  assert.ok(!sameProfile(base, device("user:d:1", "AirPods", ["airpods", "pro"], { gains: gains(4) })));
  assert.ok(!sameProfile(base, device("user:d:2", "AirPods", ["airpods", "pro"])));
});

test("uniqueName appends a suffix and a counter only when the name is taken", () => {
  const taken = ["我的曲线", "我的曲线（导入）", "我的曲线（导入） 2"];
  assert.equal(uniqueName("新名字", taken), "新名字");
  assert.equal(uniqueName("我的曲线", taken), "我的曲线 2");
  // 后缀本身也被占用时继续追加序号。
  assert.equal(uniqueName("我的曲线", taken, "（导入）"), "我的曲线（导入） 3");
  assert.equal(uniqueName("我的曲线", ["我的曲线"], "（导入）"), "我的曲线（导入）");
  // 贴着上限的名字：截短后不与已占用的名字相同，也不超过 80 个字符；超长原名直接截到上限。
  const long = "曲".repeat(80);
  const shortened = uniqueName(long, [long, "曲".repeat(79), "曲".repeat(78)], "（自定义）");
  assert.notEqual(shortened, long);
  assert.ok([...shortened].length <= NAME_LIMIT);
  assert.ok(![long, "曲".repeat(79), "曲".repeat(78)].includes(shortened));
  assert.equal([...uniqueName("曲".repeat(95), [])].length, NAME_LIMIT);
  // 中文名按拼音排序（内置 nèi 在 平 píng 之前），而不是按码点。
  assert.deepEqual([catalog.universal[0], catalog.device[0]].sort(byName).map((p) => p.name), ["内置耳机", "平直"]);
});

test("newProfile builds a user curve with a stable id and no art on universal ones", () => {
  const deviceCurve = newProfile({ id: userProfileId("device", "abc"), name: " AirPods ", scope: "device", gains: [99, 0], matchNames: ["airpods"] });
  assert.deepEqual(deviceCurve, {
    id: "user:d:abc", name: "AirPods", scope: "device", source: "user",
    gains: [12, 0, 0, 0, 0, 0, 0, 0, 0, 0], device_kind: "earbuds", match_names: ["airpods"], note: "",
  });
  assert.equal(userProfileId("universal", "abc"), "user:u:abc");
  assert.ok(!("device_kind" in newProfile({ id: "user:u:1", name: "通用", scope: "universal", gains: gains(0) })));
});

test("selection is derived from active_eq and the gains instead of guessing by values", () => {
  const settings = { eq: gains(1), active_eq: "builtin:d:0", eq_profiles: [] };
  // 增益与曲线一致：选中该曲线自己的选项，“自定义”一项保持原样。
  assert.deepEqual(selectionState(settings, catalog), { kind: "profile", profile: catalog.device[0], customLabel: "自定义" });
  // 拖过滑杆：选中“自定义”，并写明是基于哪条曲线调整的。
  const tweaked = selectionState({ ...settings, eq: [1, 1, 1, 1, 1, 1, 1, 1, 1, 2] }, catalog);
  assert.equal(tweaked.kind, "modified");
  assert.equal(tweaked.customLabel, "自定义（基于 内置耳机）");
  // active_eq 解析不到或为空：纯自定义，哪怕数值恰好等于某条内置曲线。
  assert.deepEqual(selectionState({ eq: gains(0), active_eq: "user:u:gone" }, catalog), { kind: "custom", profile: null, customLabel: "自定义" });
  assert.equal(selectionState({ eq: gains(0), active_eq: null }, catalog).kind, "custom");
  assert.equal(selectionState(undefined, catalog).kind, "custom");
  assert.equal(CUSTOM_ID, "custom");
});
