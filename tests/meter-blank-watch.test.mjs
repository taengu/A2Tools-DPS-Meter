import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../public/src/js/core.js", import.meta.url), "utf8");

// A list with `shown` rows on screen out of `count`.
const list = (count, shown) => ({
  clientWidth: shown ? 300 : 0,
  clientHeight: shown ? 40 * shown : 0,
  scrollTop: 0,
  scrollHeight: 0,
  classList: { contains: () => true },
  querySelectorAll: () => Array.from({ length: count }, (_, i) => ({ style: {}, offsetHeight: i < shown ? 40 : 0 })),
});

function setup(meterList) {
  const logs = [];
  let now = 1_000_000;
  // Settings' bar preview: the first ".list" in the page, hidden while
  // Appearance is closed.
  const preview = list(5, 0);
  const document = { readyState: "loading", addEventListener() {}, querySelector: (sel) => (sel === ".list" ? preview : null) };
  const window = { addEventListener() {}, javaBridge: { logToDebug: (s) => logs.push(s) } };
  const context = vm.createContext({ window, console, document, getComputedStyle: () => ({ display: "grid", visibility: "visible" }),
    Date: { now: () => now } });
  vm.runInContext(source, context);
  const app = vm.runInContext("Object.create(DpsApp.prototype)", context);
  app.elList = meterList;
  let rebuilt = 0;
  app.meterUI = { onResetMeterUi: () => { rebuilt += 1; }, updateFromRows() {} };
  app.lastSnapshot = [{ id: 1 }];
  const watch = (sent) => {
    app.watchForBlank(sent);
    now += 1100;
  };
  return { watch, logs, rebuilt: () => rebuilt };
}

test("the meter's own rows on screen are not built again for the hidden bar preview", () => {
  const { watch, logs, rebuilt } = setup(list(3, 3));
  for (let i = 0; i < 6; i++) watch(3);
  assert.equal(rebuilt(), 0);
  assert.deepEqual(logs, []);
});

test("a meter with rows sent and none on screen is built again after 2 s", () => {
  const { watch, logs, rebuilt } = setup(list(3, 0));
  for (let i = 0; i < 4; i++) watch(3);
  assert.equal(rebuilt(), 1);
  assert.match(logs[0], /Meter blank with 3 rows sent: 3 row elements/);
});
