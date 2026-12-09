import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { divergingRamp, greenRamp, greyRamp, heatRamp, ordinalColor, ramp } from "../src/geo/features.ts";
import { setMapTone } from "../src/geo/tone.ts";

const css = readFileSync(new URL("../src/styles.css", import.meta.url), "utf8");

/** Custom properties declared in the first block that follows `selector`. */
function tokensAfter(selector, from = 0) {
  const start = css.indexOf(selector, from);
  assert.notEqual(start, -1, `styles.css has no block for ${selector}`);
  const open = css.indexOf("{", start + selector.length - 1);
  const close = css.indexOf("}", open);
  const tokens = {};
  for (const match of css.slice(open + 1, close).matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)) tokens[match[1]] = match[2].trim();
  return tokens;
}

const light = tokensAfter("\n:root {");
const darkSystem = tokensAfter(':root:not([data-theme="light"]) {');
const darkChosen = tokensAfter('\n:root[data-theme="dark"] {');

function rgb(hex) {
  assert.match(hex, /^#[0-9a-f]{6}$/i, `expected a six-digit hex colour, got ${hex}`);
  return [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
}

function luminance(hex) {
  const [r, g, b] = rgb(hex).map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

// Foreground, background, minimum ratio. 4.5 is WCAG AA for text; 3 is AA for
// the boundary of a control and for the focus ring.
const PAIRS = [
  ["--text", "--surface", 4.5],
  ["--text", "--bg", 4.5],
  ["--text", "--surface-3", 4.5],
  ["--text-2", "--surface", 4.5],
  ["--text-2", "--surface-2", 4.5],
  ["--text-2", "--surface-3", 4.5],
  ["--text-3", "--surface", 4.5],
  ["--text-3", "--surface-2", 4.5],
  ["--accent-text", "--surface", 4.5],
  ["--accent-text", "--surface-2", 4.5],
  ["--accent-text", "--accent-soft", 4.5],
  ["--text", "--accent-soft", 4.5],
  ["--on-accent", "--accent", 4.5],
  ["--on-accent", "--accent-hover", 4.5],
  ["--err", "--surface", 4.5],
  ["--err", "--err-soft", 4.5],
  ["--ok", "--surface", 4.5],
  ["--ok", "--ok-soft", 4.5],
  ["--warn", "--surface", 4.5],
  ["--warn", "--warn-soft", 4.5],
  ["--tooltip-text", "--tooltip-bg", 4.5],
  ["--tooltip-text-2", "--tooltip-bg", 4.5],
  ["--border-control", "--surface", 3],
  ["--border-control", "--surface-2", 3],
  ["--focus", "--surface", 3],
  ["--focus", "--bg", 3],
];

for (const [name, tokens] of [
  ["light", light],
  ["dark", { ...light, ...darkChosen }],
]) {
  test(`${name} theme colour pairs meet WCAG AA`, () => {
    for (const [fg, bg, min] of PAIRS) {
      const ratio = contrast(tokens[fg], tokens[bg]);
      assert.ok(ratio >= min, `${fg} on ${bg} is ${ratio.toFixed(2)}:1 in the ${name} theme; it needs ${min}:1`);
    }
  });
}

test("the dark theme has the same values for the system setting and the explicit choice", () => {
  assert.deepEqual(darkSystem, darkChosen);
});

test("every colour the dark theme sets is also set in the light theme", () => {
  for (const name of Object.keys(darkChosen)) assert.ok(name in light, `${name} has no light value`);
});

function okLightness(hex) {
  const [r, g, b] = rgb(hex).map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return 0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s;
}

function assertMonotonic(fn, direction, label) {
  let last = okLightness(fn(0));
  for (let i = 1; i <= 20; i += 1) {
    const next = okLightness(fn(i / 20));
    assert.ok(direction * (next - last) > 0, `${label} is not ordered by lightness at ${i / 20}`);
    last = next;
  }
}

test("sequential ramps are ordered by lightness on both basemap tones", () => {
  const ramps = { ramp, heatRamp, greenRamp, greyRamp };
  try {
    // On a light basemap a larger value is darker; on a dark basemap it is brighter.
    setMapTone("light");
    for (const [name, fn] of Object.entries(ramps)) assertMonotonic(fn, -1, `${name} (light)`);
    setMapTone("dark");
    for (const [name, fn] of Object.entries(ramps)) assertMonotonic(fn, 1, `${name} (dark)`);
  } finally {
    setMapTone("light");
  }
});

test("the diverging ramp has a neutral middle and two different ends", () => {
  try {
    for (const tone of ["light", "dark"]) {
      setMapTone(tone);
      const [r, g, b] = rgb(divergingRamp(0.5)).map((c) => c * 255);
      assert.ok(Math.max(r, g, b) - Math.min(r, g, b) < 24, `the middle of the diverging ramp is not neutral (${tone})`);
      assert.notEqual(divergingRamp(0), divergingRamp(1));
    }
  } finally {
    setMapTone("light");
  }
});

test("categorical colours differ between the tones and do not repeat within six", () => {
  try {
    setMapTone("light");
    const onLight = Array.from({ length: 6 }, (_, i) => ordinalColor(i));
    setMapTone("dark");
    const onDark = Array.from({ length: 6 }, (_, i) => ordinalColor(i));
    assert.equal(new Set(onLight).size, 6);
    assert.equal(new Set(onDark).size, 6);
    assert.notDeepEqual(onLight, onDark);
  } finally {
    setMapTone("light");
  }
});
