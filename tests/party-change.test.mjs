import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../public/src/js/core.js", import.meta.url), "utf8");
const battleTimerSource = readFileSync(new URL("../public/src/js/battleTime.js", import.meta.url), "utf8");

// The meter between fights: it keeps the last fight's rows, but a party
// change (partyGeneration) replaces them.
function meter({ useBattleTimer = false, settings = {} } = {}) {
  const shown = [];
  let resets = 0;
  const context = vm.createContext({
    console: { log() {} },
    window: { addEventListener() {}, javaBridge: { updateOverlaySize() {}, getSetting: (key) => settings[key] ?? null } },
    document: {
      readyState: "loading", addEventListener() {},
      documentElement: { classList: { toggle() {} } }, body: { classList: { toggle() {} } },
    },
    requestAnimationFrame: () => 1, cancelAnimationFrame() {},
    cachedDpsJson: null,
  });
  vm.runInContext(source, context);
  vm.runInContext("window.dpsData = { getDpsData: () => cachedDpsJson };", context);
  const app = vm.runInContext("new DpsApp()", context);
  app.elList = { querySelector: () => ({}) };
  app.detailsUI = { close() {}, isOpen: () => false };
  app.meterUI = {
    updateFromRows(rows) { shown.push(Array.from(rows, (r) => r.name).sort()); },
    onResetMeterUi() { resets++; shown.push([]); },
  };
  app.battleTime = { setVisible() {}, update() {} };
  for (const method of ["applyLocalPlayerIdUpdate", "updateLocalPlayerIdentity", "updateConnectionStatusUi", "updateBossHpBar", "updateMeterTotalBar", "logDebug"]) app[method] = () => {};
  let now = 1000;
  app.nowMs = () => now;
  if (useBattleTimer) {
    vm.runInContext(battleTimerSource, context);
    app.battleTime = vm.runInContext(`createBattleTimeUI({
      rootEl: { querySelector: () => null, classList: { add() {}, remove() {}, toggle() {} } },
      graceArmMs: 1000,
      graceMs: 2000,
    })`, context);
  } else {
    app.isOutOfCombatState = () => true;
  }
  app.getTargetLabel = () => "";
  app.getRowsSummary = () => ({ listSignature: "" });
  const send = (names, partyGeneration, snapshot = {}) => {
    const map = Object.fromEntries(names.map((name, i) => [90000001 + i, { nickname: name, job: "Chanter", dps: 0, amount: 0 }]));
    context.cachedDpsJson = JSON.stringify({ targetMode: "bossTargets", targetId: 0, battleTime: 0, map, partyGeneration, ...snapshot });
    app.fetchDps();
    return shown.at(-1);
  };
  return { send, resets: () => resets, advance: (ms) => { now += ms; } };
}

test("someone joining between fights shows, and the same party resent changes nothing", () => {
  const m = meter();
  assert.deepEqual(m.send(["Nullception", "Real"], 1), ["Nullception", "Real"]);
  // Kept rows win while the party is the same.
  assert.deepEqual(m.send(["Nullception"], 1), ["Nullception", "Real"]);
  assert.deepEqual(m.send(["Boushii", "Nullception", "Real"], 2), ["Boushii", "Nullception", "Real"]);
});

test("the party ending clears the meter instead of keeping the old party", () => {
  const m = meter();
  m.send(["Nullception", "Real", "Boushii"], 1);
  assert.deepEqual(m.send([], 2), []);
  assert.equal(m.resets(), 1);
  // Kept that way while nothing new comes.
  m.send([], 2);
  assert.deepEqual(m.send(["Nullception"], 2), ["Nullception"]);
});

test("with Clear the meter on Never, leaving the dungeon's party keeps the last fight", () => {
  const m = meter({ settings: { "dpsMeter.clearOnZone": "never" } });
  const party = ["Boushii", "Nullception", "Real"];
  m.send(party, 1, { instanceGeneration: 1 });
  // Leave Dungeon: out of the party and the dungeon at once, the fights flushed.
  assert.deepEqual(m.send([], 2, { instanceGeneration: 2 }), party);
  assert.equal(m.resets(), 0);
  assert.deepEqual(m.send([], 2, { instanceGeneration: 2 }), party);
  // A new party's rows still take its place.
  assert.deepEqual(m.send(["Nullception"], 3, { instanceGeneration: 2 }), ["Nullception"]);
  assert.equal(m.resets(), 0);
});

test("by default, leaving the dungeon's party still clears the meter", () => {
  const m = meter();
  m.send(["Boushii", "Nullception", "Real"], 1, { instanceGeneration: 1 });
  assert.deepEqual(m.send([], 2, { instanceGeneration: 2 }), []);
  assert.equal(m.resets(), 1);
});

test("the first updated dungeon snapshot after combat resumes restores the party", () => {
  const m = meter({ useBattleTimer: true });
  const solo = ["Nullception"];
  const party = ["Nullception", "Real"];
  const map = { 7983: { nickname: "Nullception", job: "Chanter", dps: 100, amount: 100 } };
  const fight = { targetId: 42, dungeonId: 600011, localPlayerId: 7983, battleTime: 1000, map };

  assert.deepEqual(m.send(solo, 1, fight), solo);
  m.advance(3000);
  assert.deepEqual(m.send(solo, 1, fight), solo);

  const resumedFight = { ...fight, battleTime: 1600, map: { ...map, 90000002: { nickname: "Real", job: "Unknown", dps: 0, amount: 0 } } };
  assert.deepEqual(meter({ useBattleTimer: true }).send(party, 1, resumedFight), party);
  assert.deepEqual(m.send(party, 1, resumedFight), party);
  assert.deepEqual(m.send(party, 1, resumedFight), party);
});
