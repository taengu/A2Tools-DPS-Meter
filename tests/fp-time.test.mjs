import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

// fpTime.js in a window of its own, with the clock at `now`.
function load(now = 100_000) {
  const window = {};
  const RealDate = Date;
  const FixedDate = class extends RealDate {
    static now() { return now; }
  };
  vm.runInNewContext(readFileSync(new URL("../public/src/js/fpTime.js", import.meta.url), "utf8"), {
    window,
    Date: FixedDate,
    Math,
    Number,
    String,
  });
  return window;
}

// Arrays from the vm context compared as plain ones.
const plain = (value) => JSON.parse(JSON.stringify(value));

// 3500 FP of 3500: a full gauge lasts 35 s flying forward.
const MAX = 350_000;
const flying = (current, drainPerS, atMs = 100_000) => ({ current, flying: true, drainPerS, ratePerS: 4000, atMs });

test("the way of flying from the drain, with a little leeway", () => {
  const w = load();
  assert.equal(w.fpModeOf(10_000)?.id, "forward");
  assert.equal(w.fpModeOf(7_500)?.id, "glide");
  assert.equal(w.fpModeOf(15_000)?.id, "sprint");
  assert.equal(w.fpModeOf(10_400)?.id, "forward", "within 6%");
  assert.equal(w.fpModeOf(6_000), null, "a cut glide is no known way");
  assert.equal(w.fpModeOf(0), null);
});

test("flying forward: time left, a full gauge's time, the other ways", () => {
  const w = load();
  // 1900 FP: 19 s forward, 26 s gliding (25.3, rounded up as the timer is), 13 s sprinting.
  const left = w.fpTime(flying(190_000, 10_000), MAX);
  const d = w.fpDetail(left, 4000);
  assert.equal(d.mode, "forward");
  assert.equal(Math.ceil(d.ms / 1000), 19);
  assert.equal(Math.round(d.fullMs / 1000), 35);
  assert.ok(Math.abs(d.ratio - 190 / 350) < 1e-9);
  assert.deepEqual(plain(d.others.map((o) => [o.mode, Math.ceil(o.ms / 1000)])), [["glide", 26], ["sprint", 13]]);
  assert.equal(w.fpSecondsText(d.ms), "19 s");
  assert.equal(w.fpSecondsText(d.fullMs, "{n}초"), "35초");
});

test("gliding and sprinting list the other two ways", () => {
  const w = load();
  const glide = w.fpDetail(w.fpTime(flying(150_000, 7_500), MAX), 4000);
  assert.equal(glide.mode, "glide");
  assert.equal(Math.round(glide.fullMs / 1000), 47);
  assert.deepEqual(plain(glide.others.map((o) => o.mode)), ["forward", "sprint"]);
  const sprint = w.fpDetail(w.fpTime(flying(150_000, 15_000), MAX), 4000);
  assert.equal(sprint.mode, "sprint");
  assert.equal(Math.ceil(sprint.ms / 1000), 10);
  assert.deepEqual(plain(sprint.others.map((o) => [o.mode, Math.ceil(o.ms / 1000)])), [["forward", 15], ["glide", 20]]);
});

test("a drain off every known rate is flying, with all three ways", () => {
  const w = load();
  const d = w.fpDetail(w.fpTime(flying(120_000, 6_000), MAX), 4000);
  assert.equal(d.mode, "flying");
  assert.equal(Math.round(d.fullMs / 1000), 58, "a full gauge at the drain seen");
  assert.deepEqual(plain(d.others.map((o) => o.mode)), ["forward", "glide", "sprint"]);
});

test("refilling: time to full, a whole refill's time, every way's time", () => {
  const w = load();
  // Landed, 1000 FP of 3500 at +40 a second.
  const left = w.fpTime({ current: 100_000, flying: false, drainPerS: 10_000, ratePerS: 4000, atMs: 100_000 }, MAX);
  const d = w.fpDetail(left, 4000);
  assert.equal(d.mode, "refilling");
  assert.equal(Math.round(d.ms / 1000), 63);
  assert.equal(Math.round(d.fullMs / 1000), 88);
  assert.deepEqual(plain(d.others.map((o) => [o.mode, Math.ceil(o.ms / 1000)])), [["forward", 10], ["glide", 14], ["sprint", 7]]);
  assert.equal(w.fpSecondsText(d.ms), "1:03", "a minute or more as minutes");
});

test("counted on from the reading: the time left falls with the clock", () => {
  // Read 1 s ago at 1900 FP flying forward: 1800 FP left now.
  const w = load(101_000);
  const left = w.fpTime(flying(190_000, 10_000, 100_000), MAX);
  const d = w.fpDetail(left, 4000);
  assert.equal(Math.round(d.ms / 1000), 18);
  assert.equal(Math.ceil(d.others[0].ms / 1000), 24);
});

test("nothing without a reading or a maximum", () => {
  const w = load();
  assert.equal(w.fpDetail(null, 4000), null);
  assert.equal(w.fpDetail({ draining: true, ms: 1000, now: 10, max: 0, drain: 10_000 }, 4000), null);
});
