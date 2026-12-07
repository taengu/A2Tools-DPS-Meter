import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

// meter.js's parse helpers (PARSE_TIERS .. parseView), alone.
const source = readFileSync(new URL("../public/src/js/meter.js", import.meta.url), "utf8");
const from = source.indexOf("const PARSE_TIERS");
const to = source.indexOf("// A row's texture offset");
assert.ok(from >= 0 && to > from);
const context = vm.createContext({ window: {} });
vm.runInContext(`${source.slice(from, to)}\nthis.parseView = parseView;`, context);
const { parseView } = context;

test("a parse takes its tier's colour, as the site's log pages give it", () => {
  const colour = (pct) => parseView({ pct, n: 500 }).color;
  assert.equal(colour(100), "#e5cc80");
  assert.equal(colour(99), "#e36baa");
  assert.equal(colour(95), "#ff8000");
  assert.equal(colour(98), "#ff8000");
  assert.equal(colour(75), "#c070f5");
  assert.equal(colour(94), "#c070f5");
  assert.equal(colour(50), "#4a94ff");
  assert.equal(colour(25), "#1eff00");
  assert.equal(colour(24), "#9097a5");
  assert.equal(colour(0), "#9097a5");
  assert.equal(parseView({ pct: 87, n: 500 }).text, "87");
});

test("not ranked is a dash; a small pool dims the number and says so", () => {
  const none = parseView({ pct: null, n: 400 });
  assert.equal(none.text, "–");
  assert.equal(none.color, "#3a4060");
  assert.match(none.title, /Not ranked/);
  assert.equal(parseView(null).text, "–");
  const few = parseView({ pct: 60, n: 12 });
  assert.equal(few.few, true);
  assert.match(few.title, /Few logs yet \(12\)/);
  assert.equal(parseView({ pct: 60, n: 30 }).few, false);
});
