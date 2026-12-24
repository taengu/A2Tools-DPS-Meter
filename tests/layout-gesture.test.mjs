import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../public/src/js/layoutGesture.js", import.meta.url), "utf8");

function setup() {
  const events = new Map();
  const calls = [];
  const listen = (type, handler) => events.set(type, handler);
  const window = {
    addEventListener: listen,
    __TAURI__: { core: { invoke: async (command) => calls.push(command) } },
  };
  const layout = { editing: true };
  const document = {
    addEventListener: listen,
    body: { classList: { contains: () => layout.editing } },
  };
  vm.runInNewContext(source, { window, document });
  window.bindLayoutGesture((event) => event.target !== "resize", () => calls.push("drag"));
  const send = (type, detail, extra) => {
    events.get(type)({ button: 0, buttons: 1, detail, screenX: 10, screenY: 10, ...extra });
  };
  const click = (detail, extra) => {
    send("mousedown", detail, extra);
    send("mouseup", detail, extra);
  };
  return { calls, click, send, layout };
}

test("the second stationary click opens Settings only while editing", () => {
  const { calls, click, layout } = setup();
  click(1);
  assert.deepEqual(calls, []);
  click(2);
  assert.deepEqual(calls, ["layout_open_piece_settings"]);
  layout.editing = false;
  click(1);
  click(2);
  assert.deepEqual(calls, ["layout_open_piece_settings"]);
});

test("dragging or pressing a resize handle breaks the double-click sequence", () => {
  const { calls, click, send } = setup();
  send("mousedown", 1);
  send("mousemove", 0, { screenX: 17 });
  send("mouseup", 1);
  click(2);
  click(1, { target: "resize" });
  click(2);
  assert.deepEqual(calls, ["drag"]);
});
