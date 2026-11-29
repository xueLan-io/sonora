import { test } from "node:test";
import assert from "node:assert/strict";
import { coverTones, scenePalette, contrast, hslToRgb, rgbToHsl } from "../app/js/color.js";
import { letterPhrases, letterClarity, letterPreview, letterDepth } from "../app/js/letter-layout.js";
import { riverSlot, riverStride, riverGroups, riverFit, riverGroupsWeighted, riverSegments, RIVER_X } from "../app/js/river-layout.js";

test("letter phrases preserve multilingual text, graphemes and native word boundaries", () => {
  for (const text of ["风从海的那边来", "你听，潮汐正经过长夜", "今日の歌だって変わってゆくなら", "Into the quiet, we find our way", "Words without punctuation still stay complete", "e\u0301 👩‍👩‍👧‍👦，让每一个字都有安放的位置".repeat(6)]) {
    const phrases = letterPhrases(text);
    assert.equal(phrases.join(""), text);
    assert(phrases.length <= 2 && phrases.every(p => p.length));
    assert(!phrases.some(p => /^\p{Mark}/u.test(p)));
  }
  assert.deepEqual(letterPhrases("风从海的那边来"), ["风从海的那边来"]);
  assert.deepEqual(letterPhrases("你听，潮汐正经过长夜"), ["你听，", "潮汐正经过长夜"]);
  assert.deepEqual(letterPhrases("你听，潮汐正经过长夜", [{ text: "你听，潮汐正经过长夜" }]), ["你听，潮汐正经过长夜"]);
});

test("letter writing reveals only reached words and resolves directly after a seek", () => {
  const word = { time_ms: 1000, duration_ms: 400 };
  assert.equal(letterClarity(word, 0), 0);
  assert.equal(letterClarity(word, 900), 0);
  assert(letterClarity(word, 1050) > 0 && letterClarity(word, 1050) < 1);
  assert.equal(letterClarity(word, 1500), 1);
  assert.equal(letterClarity(word, 500), 0);
});

test("native phrase pauses split the letter without altering word timings; preview stays bounded", () => {
  const words = [{ text: "聞き返せない", time_ms: 1000, duration_ms: 600 }, { text: "危ないから", time_ms: 1900, duration_ms: 700 }];
  const saved = structuredClone(words);
  assert.deepEqual(letterPhrases(words.map(w => w.text).join(""), words), ["聞き返せない", "危ないから"]);
  assert.deepEqual(words, saved);
  assert.equal(letterPreview(words[1], 1000), 0);
  assert(letterPreview(words[1], 1700) > 0 && letterPreview(words[1], 1700) < 1);
  assert.equal(letterPreview(words[1], 1900), 1);
  assert.equal(letterPreview(words[1], 9000), 1);
});

test("scene tones keep monochrome covers neutral and ignore a tiny colored logo", () => {
  const pixels = Array.from({ length: 96 }, () => [240, 240, 240, 255]).flat();
  pixels.push(...Array.from({ length: 4 }, () => [240, 20, 20, 255]).flat());
  const tones = coverTones(pixels);
  assert.deepEqual(tones.secondary, tones.primary);
  assert.equal(coverTones([20, 30, 40, 0]), null);
  const two = coverTones([...pixels, ...Array.from({ length: 50 }, () => [20, 120, 180, 255]).flat()]);
  assert(two.primary.r > 230);
  assert(two.secondary.b > two.secondary.r * 3);
});

test("scene gradient endpoints preserve readable primary and secondary text across hues", () => {
  for (const mode of ["dark", "light"]) for (let h = 0; h < 1; h += .025) {
    const palette = scenePalette({ primary: hslToRgb({ h, s: 1, l: .5 }), secondary: hslToRgb({ h: (h + .4) % 1, s: 1, l: .5 }) }, mode);
    for (const bg of [palette.bg, palette.soft]) {
      assert(contrast(palette.text, bg) >= 4.5);
      assert(contrast(palette.secondary, bg) >= 3);
    }
  }
});

test("letter depth keeps moving during a line and resolves identically after backward seeks", () => {
  const frames = [1000, 2000, 4000, 6500].map(time => letterDepth(1000, 7000, time));
  frames.slice(1).forEach((frame, i) => {
    assert(frame.scale < frames[i].scale);
    assert(frame.opacity < frames[i].opacity);
  });
  assert.equal(letterDepth(1000, 7000, 7000).opacity, 0);
  assert.deepEqual(letterDepth(1000, 7000, 0), frames[0]);
  assert.equal(letterDepth(1000, 90000, 14000).opacity, 0);
  assert.deepEqual(letterDepth(1000, 7000, 2000), frames[1]);
});

test("river slots keep the anchor centered with one fading neighbor per side", () => {
  // 川字三列：主列居中，过去句在右（古法右起），未来句在左，其余留白。
  assert.equal(riverSlot(4, 4), "center");
  assert.equal(riverSlot(3, 4), "right");
  assert.equal(riverSlot(5, 4), "left");
  assert.equal(riverSlot(2, 4), "hidden");
  assert.equal(riverSlot(6, 4), "hidden");
  // 边界：首句无过去列，末句无未来列。
  assert.equal(riverSlot(0, 0), "center");
  assert.equal(riverSlot(1, 0), "left");
  assert.equal(riverSlot(1, 1), "center");
  assert.equal(riverSlot(0, 1), "right");
  assert.equal(riverSlot(2, 1), "left");
  // 任意行恰有一个槽位，主列唯一；首句无右槽、末句无左槽。
  for (let active = 0; active < 8; active++) {
    const slots = Array.from({ length: 8 }, (_, i) => riverSlot(i, active));
    assert.equal(slots.filter(s => s === "center").length, 1);
    assert.equal(slots.filter(s => s === "right").length, active > 0 ? 1 : 0);
    assert.equal(slots.filter(s => s === "left").length, active < 7 ? 1 : 0);
    assert.equal(slots.filter(s => s === "hidden").length, 8 - 1 - (active > 0 ? 1 : 0) - (active < 7 ? 1 : 0));
  }
});

test("river stride halves both columns around the shared gap and coordinates mirror it", () => {
  assert.equal(riverStride(41, 41), 65);
  assert.equal(riverStride(90, 41), 89.5);
  // 双语邻列更宽时同样不相交：两列各占半径之和加隙。
  assert.equal(riverStride(41, 90), 89.5);
  assert.equal(riverStride(60, 60, 40), 100);
  assert.equal(RIVER_X.center, "0px");
  assert.match(RIVER_X.right, /var\(--river-stride/);
  assert.match(RIVER_X.left, /calc\(-1 \* var\(--river-stride/);
});

test("river groups balance long lines so no orphan column hangs at the far end", () => {
  // 40 字装 12 字/列：天然换列会得 [12,12,12,12,2] 的孤列，均衡后各列差 ≤1。
  assert.deepEqual(riverGroups(40, 12), [10, 10, 10, 10]);
  assert.deepEqual(riverGroups(41, 12), [11, 10, 10, 10]);
  // 单列装得下时不分组。
  assert.deepEqual(riverGroups(9, 12), [9]);
  assert.deepEqual(riverGroups(0, 12), []);
  // 极端：超过容量一倍也均衡。
  assert.deepEqual(riverGroups(5, 2), [2, 2, 1]);
  for (const [count, capacity] of [[37, 11], [64, 13], [5, 4]]) {
    const counts = riverGroups(count, capacity);
    assert.equal(counts.reduce((a, b) => a + b, 0), count);
    assert(counts.every(c => c <= capacity), "no column exceeds capacity");
    assert(counts[counts.length - 1] >= Math.floor(capacity / 2) || counts.length === 1, "no tiny orphan column");
  }
});

test("river fit keeps the anchor at four columns and the sides at three", () => {
  // 短句满字号；长句字号回落但列数不越界（川字构图不随句长崩塌）。
  const short = riverFit(8, "center", 576, 1920);
  assert.equal(short.groups, 1);
  assert(short.fontSize >= 50, "short line earns the large size");
  const mid = riverFit(24, "center", 800, 1920);
  assert(mid.groups <= 4, "center never exceeds four columns");
  const long = riverFit(60, "center", 800, 1920);
  assert(long.groups <= 4, "center never exceeds four columns");
  assert(long.fontSize < short.fontSize, "long line shrinks the type");
  const side = riverFit(40, "left", 800, 1920);
  assert(side.groups <= 3, "side never exceeds three columns");
  assert(side.fontSize <= 38, "side respects its ceiling");
  // 矮窗（drum≈288，用户常见窗口化高度）里长句仍保可读下限。
  const squat = riverFit(40, "center", 288, 1320);
  assert(squat.fontSize >= 24, "type floor keeps it readable");
  assert(squat.groups <= 5, "squat window relaxes columns before readability");
  assert(riverFit(0, "center", 576, 1920).groups >= 1);
});

test("light cover backgrounds retain hue and saturation while neutral covers stay neutral", () => {
  const unpack = hex => rgbToHsl({r:parseInt(hex.slice(1,3),16),g:parseInt(hex.slice(3,5),16),b:parseInt(hex.slice(5,7),16)});
  for (const h of [.04, .55, .83]) {
    const primary = hslToRgb({h,s:.8,l:.5});
    const p = scenePalette({primary,secondary:primary}, "light");
    const soft = unpack(p.soft);
    assert(soft.s > .45);
    assert(Math.abs(soft.h - h) < .02);
    assert(soft.l > .8);
  }
  const gray = scenePalette({primary:{r:100,g:100,b:100},secondary:{r:200,g:200,b:200}}, "light");
  assert.equal(unpack(gray.bg).s, 0);
  assert.equal(unpack(gray.soft).s, 0);
});

test("weighted river groups match the per-char balance and never orphan a unit", () => {
  // 逐字 span（权重全 1）与 riverGroups 完全同构：13 字 12 容量 → [7,6]。
  assert.deepEqual(riverGroupsWeighted(Array(13).fill(1), 12), riverGroups(13, 12));
  // 原生 KRC 词跨度 [権利を武器に][変][えて争うほど]：按字均衡成 [権利を武器に変][えて争うほど]，
  // 不再出现 [6][1][6] 的孤字中列。
  assert.deepEqual(riverGroupsWeighted([6, 1, 6], 12), [2, 1]);
  // 拉丁词权重不均也保整词，各列字数差 ≤ 最大单元。
  const counts = riverGroupsWeighted([7, 5, 5], 12);
  assert.equal(counts.reduce((a, b) => a + b), 3);
  // 单元超容量：逐单元成列，不产生空列。
  assert.deepEqual(riverGroupsWeighted([30], 12), [1]);
  assert.deepEqual(riverGroupsWeighted([], 12), []);
  for (const [weights, capacity] of [[Array(40).fill(1), 12], [[3, 3, 3, 3, 3], 7], [[5, 1, 1, 1, 1, 1, 1, 1], 6]]) {
    const groups = riverGroupsWeighted(weights, capacity);
    assert.equal(groups.reduce((a, b) => a + b), weights.length, "every unit is placed");
    assert(groups.every(c => c > 0), "no empty column");
    const sums = [];
    let cursor = 0;
    for (const count of groups) {
      sums.push(weights.slice(cursor, cursor + count).reduce((a, b) => a + b, 0));
      cursor += count;
    }
    assert(sums.every(s => s <= capacity || weights[sums.indexOf(s)] > capacity), "column chars stay within capacity unless a single unit overflows it");
    assert(Math.max(...sums) - Math.min(...sums) <= Math.max(...weights), "columns stay balanced within one unit");
  }
});

test("river segments keep latin words whole and round-trip multilingual text", () => {
  for (const text of ["把权力当作武器纷争不休", "終日飛溅的鮮血渗透四野", "Believe again 相信", " Heartbeat, を失うこと 受け入れる "]) {
    const segments = riverSegments(text);
    assert.equal(segments.join(""), text, "segments join back to the original text");
  }
  const latin = riverSegments("Believe again 争うほど");
  assert(latin.some(s => s === "Believe"), "latin words stay whole for vertical columns");
  assert(latin.length < [..."Believe again 争うほど"].length, "segmentation is coarser than raw graphemes");
});
