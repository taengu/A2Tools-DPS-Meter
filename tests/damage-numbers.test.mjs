import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

// damageNumbersOptions.js and damageNumbersCore.js, as the window loads them.
function load() {
  const context = vm.createContext({});
  for (const file of ["damageNumbersOptions.js", "damageNumbersCore.js"]) {
    vm.runInContext(readFileSync(new URL(`../public/src/js/${file}`, import.meta.url), "utf8"), context);
  }
  return { options: context.damageNumbersOptions, core: context.damageNumbersCore };
}

const hit = (over = {}) => ({ at: 0, skill: 12090243, damage: 1000, hits: 1, crit: false, back: false,
  perfect: false, double: false, dot: false, target: 9, ...over });

test("stored options are made safe: unknown keys gone, values in their range or choices", () => {
  const { options } = load();
  const o = options.normalize('{"style":"spiral","count":99,"size":"20","color":"red","merge":false,"bogus":1,"hidden":[12090000,"x",-1]}');
  assert.equal(o.style, "arc");
  assert.equal(o.count, 16);
  assert.equal(o.size, 20);
  assert.equal(o.color, "#ffffff");
  assert.equal(o.merge, false);
  assert.equal(o.bogus, undefined);
  assert.deepEqual([...o.hidden], [12090000]);
  assert.deepEqual(options.normalize("not json"), options.normalize({}));
});

test("sticky crit settings default, round-trip and constrain stored values", () => {
  const { options } = load();
  const defaults = options.normalize({ sticky: true });
  assert.equal(defaults.stickyDuration, "auto");
  assert.equal(defaults.stickySlots, 3);
  for (const stickyDuration of [0.5, 2.4, 5]) {
    const saved = options.normalize(JSON.stringify({ sticky: true, stickyDuration, stickySlots: 8 }));
    assert.equal(saved.stickyDuration, stickyDuration);
    assert.equal(saved.stickySlots, 8);
  }
  for (const stickyDuration of [null, "2", 0.4, 5.1]) {
    assert.equal(options.normalize({ stickyDuration }).stickyDuration, "auto");
  }
  assert.equal(options.normalize({ stickySlots: 99 }).stickySlots, 8);
  assert.equal(options.normalize({ stickySlots: 4.6 }).stickySlots, 5);
});

test("damage reads short as the game's own numbers do, or in full", () => {
  const { options } = load();
  assert.equal(options.formatDamage(6012, "short"), "6.0K");
  assert.equal(options.formatDamage(68_100, "short"), "68.1K");
  assert.equal(options.formatDamage(1_234_567, "short"), "1.23M");
  assert.equal(options.formatDamage(950, "short"), "950");
  assert.equal(options.formatDamage(68_100, "full"), (68100).toLocaleString());
});

test("one number per cast: a skill's hits in a batch add up, DoT ticks apart, hidden skills and DoTs left out", () => {
  const { options, core } = load();
  const o = options.normalize({});
  const batch = [
    hit({ damage: 1000, crit: true }),
    hit({ damage: 500, back: true, hits: 2 }),
    hit({ damage: 30, dot: true }),
    hit({ skill: 11010001, damage: 700 }),
  ];
  const merged = core.entriesOf(batch, o);
  assert.equal(merged.length, 2, "the DoT left out by default");
  assert.deepEqual([merged[0].damage, merged[0].hits, merged[0].crit, merged[0].back], [1500, 3, true, true]);
  const withDots = core.entriesOf(batch, { ...o, dot: true });
  assert.equal(withDots.length, 3);
  assert.equal(core.entriesOf(batch, { ...o, merge: false, dot: true }).length, 4);
  assert.equal(core.entriesOf(batch, { ...o, hidden: [12090000] }).length, 1);
});

test("a crit in the top tenth of your recent hits is a big crit; before twelve, twice the median", () => {
  const { options, core } = load();
  const o = options.normalize({});
  const tiers = new core.Tiers();
  for (const d of [1000, 1100, 900]) tiers.note({ damage: d });
  assert.equal(tiers.tierOf({ damage: 1500, crit: true }, o), "crit");
  assert.equal(tiers.tierOf({ damage: 2100, crit: true }, o), "big");
  assert.equal(tiers.tierOf({ damage: 5000, crit: false }, o), "normal", "never big without a crit");
  for (let i = 1; i <= 20; i++) tiers.note({ damage: i * 100 });
  // 23 hits: the top 10% is the top 3 (2000, 1900, 1800).
  assert.equal(tiers.tierOf({ damage: 1800, crit: true }, o), "big");
  assert.equal(tiers.tierOf({ damage: 1700, crit: true }, o), "crit");
  assert.equal(tiers.sizeOf({ damage: 1 }, "big", o), (o.size * o.bigCritSize) / 100);
});

test("numbers start at most every duration/count, the waiting few merged or the weakest giving way", () => {
  const { options, core } = load();
  const o = { ...options.normalize({}), duration: 1, count: 5 }; // one every 200 ms
  const release = new core.Release(2);
  const item = (family, damage, tier = "normal") => ({ entry: { family, damage, hits: 1, dot: false }, tier });
  assert.ok(release.offer(item(1, 100), 0, o), "the first starts at once");
  assert.equal(release.offer(item(2, 200), 50, o), null);
  assert.equal(release.offer(item(3, 300), 60, o), null);
  assert.equal(release.offer(item(2, 50), 70, o), null, "the same skill joins the waiting one");
  assert.equal(release.queue[0].entry.damage, 250);
  release.offer(item(4, 10), 80, o);
  assert.deepEqual(Array.from(release.queue, (q) => q.entry.family), [2, 3], "a weaker one does not push in");
  release.offer(item(5, 999, "big"), 90, o);
  assert.deepEqual(Array.from(release.queue, (q) => q.entry.family), [5, 3], "a big crit takes the weakest's place");
  assert.equal(release.next(150, o), null, "not yet");
  assert.equal(release.next(200, o).entry.family, 5);
  assert.equal(release.next(399, o), null);
  assert.equal(release.next(400, o).entry.family, 3);
});

test("an arc bulges out to its side and comes back; a column falls straight", () => {
  const { options, core } = load();
  const o = options.normalize({ curve: 50, distance: 280 });
  assert.deepEqual({ ...core.pathAt(0, o) }, { x: 0, y: 0 });
  assert.equal(Math.round(core.pathAt(0.5, o).x), 50);
  assert.ok(Math.abs(core.pathAt(1, o).x) < 1e-6 && core.pathAt(1, o).y === 280);
  assert.equal(Math.round(core.pathAt(0.5, { ...o, side: "left" }).x), -50);
  assert.equal(core.pathAt(0.5, { ...o, style: "column" }).x, 0);
});

test("the ease is CSS's cubic-bezier, and animations are stepped to the frame rate", () => {
  const { core } = load();
  const ease = core.cubicBezier(0.3, 0.55, 0.4, 1);
  assert.equal(ease(0), 0);
  assert.equal(ease(1), 1);
  assert.ok(ease(0.5) > 0.5 && ease(0.5) < 1, "eases out: ahead of time by half way");
  const linear = core.cubicBezier(0, 0, 1, 1);
  assert.ok(Math.abs(linear(0.3) - 0.3) < 1e-3);
  assert.equal(core.stepsFor(1600, 30), 48);
  assert.equal(core.stepsFor(1600, 15), 24);
  assert.equal(core.stepsFor(20, 15), 2, "never fewer than two");
});

test("heals show only when asked for, apart from damage, never as crits", () => {
  const { options, core } = load();
  const o = options.normalize({});
  assert.equal(o.heals, false, "off by default");
  const batch = [hit({ skill: 17090000, damage: 800, heal: true, dot: true }), hit({ skill: 17090000, damage: 200, heal: true }),
    hit({ skill: 17010000, damage: 500 })];
  assert.equal(core.entriesOf(batch, o).length, 1, "heals left out");
  const shown = core.entriesOf(batch, { ...o, heals: true });
  assert.equal(shown.length, 3, "a heal over time apart from a direct heal, both apart from damage");
  const tiers = new core.Tiers();
  assert.equal(tiers.tierOf({ ...shown[0], crit: true }, o), "heal");
  tiers.note(shown[0]);
  assert.equal(tiers.median(), 0, "heals do not count towards damage sizes");
  assert.ok(options.HEAL_FAMILIES.has(17090000) && !options.HEAL_FAMILIES.has(17010000));
});

test("motion: down from the top as before, rising from the bottom, or out of the middle, damage down and heals up", () => {
  const { options, core } = load();
  const o = options.normalize({ distance: 280 });
  assert.equal(o.motion, "down", "down by default");
  assert.equal(options.normalize({ motion: "sideways" }).motion, "down");
  const y = (t, over, entry) => core.pathAt(t, { ...o, ...over }, entry).y;
  assert.deepEqual([y(0), y(1)], [0, 280]);
  assert.deepEqual([y(0, { motion: "rise" }), y(0.5, { motion: "rise" }), y(1, { motion: "rise" })], [280, 140, 0]);
  const middle = { motion: "middle" };
  assert.deepEqual([y(0, middle, {}), y(1, middle, {})], [140, 280], "damage from halfway down");
  assert.deepEqual([y(0, middle, { heal: true }), y(1, middle, { heal: true })], [140, 0], "heals from halfway up");
  assert.equal(Math.round(core.pathAt(0.5, { ...o, motion: "rise" }).x), 50, "an arc still bulges");
});

test("back and front attacks: badges by default, with the hit labels, or not at all", () => {
  const { options, core } = load();
  const o = options.normalize({});
  assert.deepEqual([o.position, o.backColor, o.frontColor], ["mark", "#ff4f9a", "#4fa8ff"]);
  assert.equal(options.normalize({ position: "x", backColor: "pink" }).backColor, "#ff4f9a");
  assert.equal(options.normalize({ position: "x" }).position, "mark");
  const merged = core.entriesOf([hit({ damage: 100, front: true }), hit({ damage: 100, back: true })], o);
  assert.deepEqual([merged.length, merged[0].back, merged[0].front], [1, true, true], "a cast's hits keep both");
  const apart = core.entriesOf([hit({ front: true }), hit({ skill: 11010001 })], o);
  assert.deepEqual([apart[0].front, apart[0].back, apart[1].front], [true, false, false]);
  const pos = (entry, over) => [...core.positionsOf(entry, { ...o, ...over })];
  assert.deepEqual(pos({ back: true }), ["back"]);
  assert.deepEqual(pos({ front: true }), ["front"]);
  assert.deepEqual(pos({}), []);
  assert.deepEqual(pos({ back: true }, { tags: false }), ["back"], "a badge shows without the hit labels");
  assert.deepEqual(pos({ back: true }, { position: "tag" }), ["back"]);
  assert.deepEqual(pos({ back: true }, { position: "tag", tags: false }), [], "labels go with the hit labels");
  assert.deepEqual(pos({ back: true, front: true }, { position: "off" }), []);
});

test("a merge window gathers a skill's hits until it ends; DoT ticks add up every few seconds", () => {
  const { options, core } = load();
  const o = options.normalize({ mergeWindow: "500", dot: true, dotEvery: "3" });
  const hold = new core.Hold();
  const [a] = core.entriesOf([hit({ damage: 1000, crit: true })], o);
  const [b] = core.entriesOf([hit({ damage: 600 })], o);
  const [tick] = core.entriesOf([hit({ damage: 30, dot: true })], o);
  assert.equal(hold.offer(a, 0, o), null, "held");
  assert.equal(hold.offer(b, 200, o), null, "added to the held one");
  assert.equal(hold.offer(tick, 250, o), null, "a tick held apart");
  assert.equal(hold.due(400).length, 0);
  const [merged] = hold.due(500);
  assert.deepEqual([merged.damage, merged.hits, merged.crits, merged.crit], [1600, 2, 1, true]);
  assert.equal(hold.nextAt(), 3250);
  assert.equal(hold.due(3250)[0].damage, 30);
  // "Together" (0) and no merging pass at once.
  const now = options.normalize({});
  assert.equal(hold.offer(a, 0, now), a);
});

test("hits and heals below the amounts to show are left out", () => {
  const { options, core } = load();
  const o = options.normalize({ minDamage: "5000", minHeal: "2000" });
  assert.equal(core.passes({ damage: 4999 }, o), false);
  assert.equal(core.passes({ damage: 5000 }, o), true);
  assert.equal(core.passes({ damage: 1500, heal: true }, o), false);
  assert.equal(core.passes({ damage: 1, heal: true }, options.normalize({})), true);
});

test("short numbers with fixed decimals", () => {
  const { options } = load();
  assert.equal(options.formatDamage(12_345, "short", "0"), "12K");
  assert.equal(options.formatDamage(12_345, "short", "2"), "12.35K");
  assert.equal(options.formatDamage(1_234_567, "short", "1"), "1.2M");
  assert.equal(options.formatDamage(950, "short", "2"), "950");
  assert.equal(options.formatDamage(12_345, "short", "auto"), "12.3K");
});

test("hits on you show only with the incoming side on, kept apart from your own", () => {
  const { options, core } = load();
  const batch = [hit({ damage: 900, incoming: true }), hit({ damage: 400, incoming: true, heal: true }), hit({ damage: 700 })];
  assert.equal(core.entriesOf(batch, options.normalize({})).length, 1, "off: yours only");
  const on = core.entriesOf(batch, options.normalize({ incoming: true }));
  assert.equal(on.length, 3, "the same skill on you is not added to yours");
  assert.equal(core.entriesOf(batch, options.normalize({ incoming: true, incomingHeals: false })).length, 2);
  assert.equal(core.entriesOf(batch, options.normalize({ incoming: true, style: "single" })).length, 1, "single has one side");
});

test("each kind has its own switch: yours, on you, direct and over time, and potions", () => {
  const { options, core } = load();
  const o = (over) => options.normalize({ incoming: true, heals: true, dot: true, potions: true, ...over });
  const kinds = {
    hit: hit(),
    tick: hit({ dot: true }),
    heal: hit({ heal: true }),
    hot: hit({ heal: true, dot: true }),
    potion: hit({ skill: 2011102, heal: true, dot: true, item: true }),
    inHit: hit({ skill: 1604425, incoming: true }),
    inTick: hit({ skill: 1200016, incoming: true, dot: true }),
    inHeal: hit({ skill: 18120010, incoming: true, heal: true }),
    inHot: hit({ skill: 18730002, incoming: true, heal: true, dot: true }),
  };
  const showing = (opts) => Object.keys(kinds).filter((k) => core.shown(kinds[k], opts));
  assert.deepEqual(showing(o({})), Object.keys(kinds), "everything on");
  assert.deepEqual(showing(options.normalize({})), ["hit"], "defaults: your direct hits only");
  assert.ok(!showing(o({ hots: false })).includes("hot"));
  assert.ok(!showing(o({ incomingDots: false })).includes("inTick"));
  assert.ok(!showing(o({ incomingHits: false })).includes("inHit"));
  assert.ok(!showing(o({ incomingHots: false })).includes("inHot"));
  assert.ok(!showing(o({ potions: false })).includes("potion"));
  // A potion goes on the side for you when it shows, else on yours.
  assert.equal(core.entriesOf([kinds.potion], o({}))[0].incoming, true);
  assert.equal(core.entriesOf([kinds.potion], o({ incoming: false }))[0].incoming, false);
});

test("a miss shows with its own number, apart from hits, whatever the minimum damage; off hides it", () => {
  const { options, core } = load();
  const batch = [hit({ damage: 1000 }), hit({ damage: 0, miss: true }), hit({ damage: 0, miss: true })];
  const on = options.normalize({ minDamage: "500" });
  const entries = core.entriesOf(batch, on);
  assert.equal(entries.length, 2);
  const miss = entries.find((e) => e.miss);
  assert.equal(miss.hits, 2);
  assert.ok(core.passes(miss, on));
  const tiers = new core.Tiers();
  tiers.note(miss);
  assert.equal(tiers.median(), 0, "a miss does not count towards big crits");
  assert.equal(core.entriesOf(batch, options.normalize({ misses: false })).length, 1);
});

test("Auto sticky crits keep three spots with labels and fade the replaced crit", () => {
  const source = readFileSync(new URL("../public/src/js/damageNumbers.js", import.meta.url), "utf8");
  const start = source.slice(source.indexOf("  const startOnPath ="), source.indexOf("  const finish ="));
  const elements = [];
  const context = {
    o: { sticky: true, stickyDuration: "auto", stickySlots: 3, duration: 2, size: 20, critSize: 100 },
    origin: () => ({ x: 10, y: 10 }), laneOf: () => ({}), tiersFor: () => ({ sizeOf: () => 20 }),
    C: { pathAt: () => ({ x: 0, y: 0 }) },
    live: new Set(), body: { appendChild: (el) => elements.push(el) },
    build: () => ({ el: { style: {}, animations: [], animate(_, options) { this.animations.push(options); return {}; } } }),
    reduceMotion: () => false, timing: (duration) => ({ duration }), pop() {}, finish() {},
  };
  vm.runInNewContext(start + "for (let i = 0; i < 4; i++) startOnPath({ entry: { name: 'Skill' }, tier: 'crit' });", context);
  assert.deepEqual(elements.map(el => parseFloat(el.style.transform.split(", ")[1])), [10, 44, 78, 10]);
  assert.deepEqual(elements[0].animations.map(a => a.duration), [2000, 120]);
});
