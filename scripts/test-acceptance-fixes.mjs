import { test } from "node:test";
import assert from "node:assert/strict";
import { opacityForStrength, strengthForOpacity } from "../app/js/appearance-math.js";
import { readFileSync } from "node:fs";

test("transparency starts gently, stays monotonic and restores stored settings", () => {
  assert.equal(opacityForStrength(0), 1);
  assert.equal(opacityForStrength(10), .995);
  assert.equal(opacityForStrength(100), .5);
  assert.equal(opacityForStrength(-5), 1);
  assert.equal(opacityForStrength(150), .5);
  let previous = 1;
  for (let strength = 0; strength <= 100; strength++) {
    const opacity = opacityForStrength(strength);
    assert(opacity <= previous);
    assert.equal(strengthForOpacity(opacity), strength);
    previous = opacity;
  }
  for (const stored of [.5, .6, .75, .8, .9, 1]) {
    assert(Math.abs(opacityForStrength(strengthForOpacity(stored)) - stored) < .01);
  }
});

test("every declarative toolbar icon is shipped in the offline sprite", () => {
  const html = readFileSync(new URL('../app/index.html', import.meta.url), 'utf8');
  const sprite = readFileSync(new URL('../app/icons/lucide.svg', import.meta.url), 'utf8');
  const shipped = new Set([...sprite.matchAll(/<symbol id="([^"]+)"/g)].map(match => match[1]));
  for (const [, name] of html.matchAll(/data-icon="([^"]+)"/g)) assert(shipped.has(name), `Missing offline icon: ${name}`);
});
