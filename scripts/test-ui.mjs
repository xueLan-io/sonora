import { test } from "node:test";
import assert from "node:assert/strict";
import {
  contrast,
  representativeColor,
  listeningPalette,
  hslToRgb,
} from "../app/js/color.js";
import { LyricFollow } from "../app/js/lyric-follow.js";
import { readFileSync } from "node:fs";
import { lyricDisplay, translationFor } from "../app/js/lyric-data.js";

test("bilingual display keeps original primary and translation optional without changing timings", () => {
  const lyric={is_synced:true,lines:[{time_ms:1000,text:"Original"}],translations:[{time_ms:1200,text:"译文"}]};
  const line=lyric.lines[0];
  assert.equal(lyricDisplay(lyric,line,0,"original").primary,"Original");
  assert.deepEqual(lyricDisplay(lyric,line,0,"bilingual"),{primary:"Original",secondary:"译文",translated:false});
  assert.equal(lyricDisplay(lyric,line,0,"original").secondary, "");
  assert.equal(lyricDisplay(lyric,line,0,"translation").secondary,"");
  assert.equal(translationFor(lyric,{time_ms:4000,text:"Other"},1),"");
  assert.equal(line.text,"Original");assert.equal(lyric.translations[0].time_ms,1200);
  assert.equal(lyricDisplay({...lyric,translations:[]},line,0,"translation").primary,"Original");
  assert.equal(translationFor({...lyric,is_synced:false},line,0),"译文");
});

test("cover gradients are clustered into one family rather than isolated histogram buckets",()=> {
  const pixels=[];
  for(let i=0;i<200;i++) pixels.push(20+i%12,90+i%70,150+i%70,255);
  for(let i=0;i<45;i++) pixels.push(180,65,45,255);
  const color=representativeColor(pixels);
  assert(color.b>color.r*3 && color.g>color.r*2);
});
test("application theme tokens meet text contrast at every surface level", () => {
  const css = readFileSync(
    new URL("../app/styles.css", import.meta.url),
    "utf8",
  );
  for (const [mode, pattern] of [
    ["dark", /:root\s*\{([^}]+)\}/],
    ["light", /html\[data-theme\s*=\s*["']?light["']?\]\s*\{([^}]+)\}/],
  ]) {
    const declarations = css.match(pattern)?.[1];
    assert(declarations);
    const vars = Object.fromEntries(
      [...declarations.matchAll(/--([\w-]+)\s*:\s*(#[\da-f]{6})/gi)].map(
        (m) => [m[1], m[2]],
      ),
    );
    for (const key of ["bg", "bg-elevated", "bg-hover", "bg-active"]) {
      assert(contrast(vars.text, vars[key]) >= (mode === "dark" ? 5 : 4.5));
      assert(contrast(vars["text-secondary"], vars[key]) >= 3);
      assert(contrast(vars["text-muted"], vars[key]) >= 3);
      if (mode === "dark") assert(contrast(vars.text, vars[key]) <= 17.6);
    }
  }
  assert(contrast("#555555", "#1e1e1e") >= 2.2);
  assert(contrast("#e0e0e0", "#5b5b5b") >= 5);
  assert(contrast("#b0b0b0", "#555555") >= 3);
});
test("sRGB contrast matches WCAG reference values", () => {
  assert.equal(contrast("#000000", "#ffffff"), 21);
  assert(Math.abs(contrast("#777777", "#ffffff") - 4.478) < 0.001);
});
test("both listening palettes maintain text and filled-control contrast across all cover hues", () => {
  for (const mode of ["light", "dark"])
    for (let hue = 0; hue < 360; hue += 5)
      for (const lightness of [0, 0.1, 0.5, 0.9, 1]) {
        const p = listeningPalette(
          hslToRgb({ h: hue / 360, s: 1, l: lightness }),
          mode,
        );
        for (const bg of [p.bg, p.surface, p.hover]) {
          assert(
            contrast(p.text, bg) >= (mode === "dark" ? 5 : 4.5),
            `${mode} primary ${hue}`,
          );
          assert(contrast(p.text, bg) <= 17.6);
          assert(contrast(p.secondary, bg) >= 3, `${mode} secondary ${hue}`);
          assert(contrast(p.control, bg) >= 2.2, `${mode} control ${hue}`);
        }
        assert(contrast(p.primary, p.onPrimary) >= 4.5);
        assert(contrast(p.control, p.onControl) >= 4.5);
      }
});
test("representative color respects cover pixels, ignores transparency, and preserves monochrome", () => {
  assert.equal(
    representativeColor(new Uint8ClampedArray([255, 0, 0, 0])),
    null,
  );
  assert.deepEqual(representativeColor([128, 128, 128, 255]), {
    r: 128,
    g: 128,
    b: 128,
  });
  assert.deepEqual(
    representativeColor([
      255, 255, 255, 255, 10, 90, 180, 255, 10, 90, 180, 255,
    ]),
    { r: 10, g: 90, b: 180 },
  );
  for (const mode of ["dark", "light"]) {
    const p = listeningPalette(null, mode);
    for (const key of ["bg", "surface", "hover", "control"])
      assert(/^#(..)\1\1$/.test(p[key]));
  }
});
test("paused lyrics never auto-follow; playing resumes only after browsing idle", () => {
  const f = new LyricFollow();
  assert.equal(f.shouldFollow(false, 0, 0), false);
  assert.equal(f.shouldFollow(true, 0, 0), true);
  f.browse(1000);
  assert.equal(f.shouldFollow(true, 1, 3500), false);
  assert.equal(f.shouldFollow(true, 1, 4000), true);
  f.browse(6000);
  assert.equal(f.shouldFollow(false, 2, 20000), false);
  assert.equal(f.shouldFollow(true, 2, 21000), false);
  assert.equal(f.shouldFollow(true, 3, 23999), false);
  assert.equal(f.shouldFollow(true, 3, 24000), true);
  assert.equal(f.shouldFollow(true, 3, 26000), false);
  f.browse(27000);
  f.follow();
  assert.equal(f.shouldFollow(true, 3, 27000), true);
});
