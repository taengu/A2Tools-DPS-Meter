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
