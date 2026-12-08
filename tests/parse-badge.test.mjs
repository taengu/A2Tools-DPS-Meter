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
vm.runInContext(`${source.slice(from, to)}\nthis.parseView = parseView; this.parsePick = parsePick; this.parseModeSaved = parseModeSaved; this.parseModeAtStart = parseModeAtStart;`, context);
const { parseView, parsePick, parseModeSaved, parseModeAtStart } = context;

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

test("By CP shows the parse by combat power, else the overall one marked", () => {
  const overall = { pct: 40, n: 500, builtMs: 1 };
  const byCp = { pct: 80, n: 300, builtMs: 2 };
  // Overall (the default): the overall one, whatever there is by CP.
  assert.equal(parsePick(overall, byCp, "overall"), overall);
  assert.equal(parsePick(overall, null, undefined), overall);
  assert.equal(parsePick(null, byCp, "overall"), null);
  // By CP: its own; none by CP (no CP known, no pool), the overall one marked.
  assert.equal(parsePick(overall, byCp, "cp"), byCp);
  const marked = parsePick(overall, null, "cp");
  assert.equal(marked.pct, 40);
  assert.equal(marked.overall, true);
  assert.equal(overall.overall, undefined, "the row's own isn't changed");
  assert.equal(parsePick(null, undefined, "cp"), null);
  const view = parseView(marked);
  assert.equal(view.text, "40°");
  assert.equal(view.color, "#1eff00");
  assert.match(view.title, /CP unknown: compared with all players/);
  assert.equal(parseView(byCp).text, "80");
  // Not ranked stays a dash.
  assert.equal(parseView(parsePick({ pct: null, n: 3 }, null, "cp")).text, "–");
  // Nothing saved (or no storage): By CP.
  assert.equal(parseModeSaved(), "cp");
});

test("By CP's tooltip gives players' best DPS at that CP; the overall one none", () => {
  const fig = { cp: 73798, typ: 32046, p75: 38520, p90: 41395 };
  const byCp = { pct: 46, n: 900, builtMs: 1, fig };
  assert.match(parseView(byCp).title, /Players' best DPS at 73,798 CP: typical 32,046, top 25% 38,520, top 10% 41,395/);
  assert.equal(parseView(byCp).text, "46");
  // The "°" fallback (the overall one) and Overall show none.
  assert.doesNotMatch(parseView({ ...byCp, overall: true }).title, /best DPS/);
  assert.doesNotMatch(parseView(parsePick({ pct: 46, n: 900 }, null, "cp")).title, /best DPS/);
  assert.doesNotMatch(parseView({ pct: 46, n: 900 }).title, /best DPS/);
  // The log viewer's "fig" beside the parse: on the by-CP one only.
  const viewer = parsePick({ pct: 10, n: 900 }, { pct: 46, n: 900 }, "cp", fig);
  assert.match(parseView(viewer).title, /typical 32,046/);
  assert.doesNotMatch(parseView(parsePick({ pct: 10, n: 900 }, null, "cp", fig)).title, /best DPS/);
  assert.doesNotMatch(parseView(parsePick({ pct: 10, n: 900 }, { pct: 46, n: 900 }, "overall", fig)).title, /best DPS/);
  // Not whole or missing: left out.
  assert.doesNotMatch(parseView({ ...byCp, fig: { cp: 1, typ: null, p75: 2, p90: 3 } }).title, /best DPS/);
});

const store = (entries) => {
  const map = new Map(Object.entries(entries));
  return { map, get: (k) => (map.has(k) ? map.get(k) : null), set: (k, v) => map.set(k, v) };
};

test("By CP is the default: a fresh install starts on it", () => {
  const s = store({});
  assert.equal(parseModeAtStart(s.get, s.set), "cp");
  assert.equal(s.map.get("dpsMeter.parseMode"), "cp");
  assert.equal(s.map.get("dpsMeter.parseModeMigrated"), "1");
});

test("an install that had Overall is switched to By CP once", () => {
  const s = store({ "dpsMeter.parseMode": "overall" });
  assert.equal(parseModeAtStart(s.get, s.set), "cp");
  assert.equal(s.map.get("dpsMeter.parseMode"), "cp");
  assert.equal(s.map.get("dpsMeter.parseModeMigrated"), "1");
});

test("Overall picked after the switch stays", () => {
  const s = store({ "dpsMeter.parseMode": "overall", "dpsMeter.parseModeMigrated": "1" });
  assert.equal(parseModeAtStart(s.get, s.set), "overall");
  assert.equal(parseModeAtStart(s.get, s.set), "overall");
  assert.equal(s.map.get("dpsMeter.parseMode"), "overall");
  const cp = store({ "dpsMeter.parseMode": "cp", "dpsMeter.parseModeMigrated": "1" });
  assert.equal(parseModeAtStart(cp.get, cp.set), "cp");
});
