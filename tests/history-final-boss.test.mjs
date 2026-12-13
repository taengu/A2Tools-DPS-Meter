import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../public/src/js/history.js", import.meta.url), "utf8");
const table = JSON.parse(readFileSync(new URL("../src/data/dungeon_bosses.json", import.meta.url)));
const context = vm.createContext({
  document: { querySelector: () => ({ querySelector: () => null, querySelectorAll: () => [] }) },
  window: {},
});
const marker = "  const SHOWN_ROWS = 5;";
assert.ok(source.includes(marker));
vm.runInContext(source.replace(marker, `  return groupSummary;\n${marker}`), context);
const summarize = vm.runInContext("createHistoryUI()", context);

test("raid Best prefers a completed final encounter to a faster earlier fight", () => {
  const fight = (mobCode, durationMs, extra = {}) => ({
    durationMs, startTimeMs: Date.now(), raid: table.raids.includes(620021),
    finalBoss: table.finalBosses.includes(mobCode), outcome: "kill", ...extra,
  });
  const iscariel = fight(2301059, 12_000);
  const kaldrix = fight(2301060, 45_000);
  const wipe = fight(2301061, 4_000, { outcome: "wipe" });
  const live = fight(2301061, 8_000, { isLive: true });
  assert.equal(iscariel.finalBoss, false);
  assert.equal(kaldrix.finalBoss && kaldrix.raid, true);
  assert.match(summarize([iscariel, kaldrix, wipe, live]), /Best 00:45/);
  assert.match(summarize([iscariel, wipe, live]), /Best 00:12/);
  assert.doesNotMatch(summarize([wipe, live]), /Best/);
});
