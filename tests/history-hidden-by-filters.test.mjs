import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

// Battle History says how many saved fights its filters leave out, and its
// Clear filters shows them all again (@danielpho: a Templar's Ludra run and
// dummy fights read as never saved).
const source = readFileSync(new URL("../public/src/js/history.js", import.meta.url), "utf8");
const marker = "  const open = () => {";
assert.ok(source.includes(marker));

function load() {
  const el = () => ({ hidden: false, textContent: "", value: "", checked: false, style: {}, classList: { toggle() {}, add() {}, remove() {}, contains: () => false }, addEventListener() {}, querySelector: () => null, querySelectorAll: () => [] });
  const parts = { ".historyHidden": el(), ".historyHiddenText": el(), ".historyHiddenClear": el(), ".historyFilterCharacter": el(), ".historyKillsOnlyBox": el() };
  const panel = { ...el(), querySelector: (s) => parts[s] || null };
  const store = new Map();
  const context = vm.createContext({
    document: { querySelector: (s) => (s === ".historyPanel" ? panel : null), addEventListener() {} },
    window: {},
    localStorage: { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) },
  });
  vm.runInContext(source.replace(marker, `  return {
    applyFilters, syncHidden, clearFilters,
    pick: (key, train) => { character = key; showTraining = train; },
    state: () => ({ character, showTraining }),
  };\n${marker}`), context);
  return { ui: vm.runInContext("createHistoryUI()", context), parts, store };
}

const fight = (name, extra = {}) => ({ myName: name, myServer: 1001, myCertain: true, startTimeMs: Date.now(), ...extra });

test("fights the filters leave out are counted, and Clear filters shows them all", () => {
  const { ui, parts, store } = load();
  const fights = [fight("Main"), fight("Templar", { dungeonId: 600081 }), fight("Main", { isTrain: true })];
  ui.pick("Main|1001", false);
  const shown = ui.applyFilters(fights);
  assert.equal(shown.length, 1);
  ui.syncHidden(fights.length - shown.length);
  assert.equal(parts[".historyHidden"].hidden, false);
  assert.equal(parts[".historyHiddenText"].textContent, "2 fights hidden by filters");

  ui.syncHidden(1);
  assert.equal(parts[".historyHiddenText"].textContent, "1 fight hidden by filters");

  ui.clearFilters();
  assert.deepEqual({ ...ui.state() }, { character: "", showTraining: true });
  assert.equal(store.get("historyShowTraining"), "1");
  assert.equal(ui.applyFilters(fights).length, 3);
  ui.syncHidden(0);
  assert.equal(parts[".historyHidden"].hidden, true);
});
