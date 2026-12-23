import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const read = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
const bridge = read("../public/src/js/pluginFrame.js");
const sdk = read("../src-tauri/src/plugins/a2.js");
const plain = (value) => JSON.parse(JSON.stringify(value));

function element() {
  return {
    children: [],
    events: {},
    attributes: {},
    append(...children) { this.children.push(...children); },
    appendChild(child) { this.append(child); },
    prepend(child) { this.children.unshift(child); },
    addEventListener(event, handler) { this.events[event] = handler; },
    setAttribute(name, value) { this.attributes[name] = value; },
    showModal() { this.open = true; },
    remove() { this.open = false; },
  };
}

async function harness({ permissions = ["widgets"], docked = false, session = 42 } = {}) {
  const calls = [];
  const messages = [];
  const stage = element();
  const listeners = {};
  const timers = new Map();
  const document = {
    body: element(), activeElement: null, hasFocus: () => true,
    createElement(tag) {
      const node = element();
      if (tag === "iframe") node.contentWindow = { postMessage: (data) => messages.push(plain(data)) };
      return node;
    },
  };
  const userActivation = { isActive: false };
  const window = {
    __TAURI__: { core: {
      invoke: async (command, args) => {
        calls.push({ command, args: plain(args) });
        return command === "plugin_hello" ? {
          manifest: { name: "Preview fixture", permissions }, previewSession: session,
        } : { status: "started" };
      },
      convertFileSrc: () => "http://a2plugin.localhost/",
    } },
    addEventListener: (event, handler) => { listeners[event] = handler; },
    removeEventListener: (event) => { delete listeners[event]; },
  };
  let timer = 0;
  vm.runInNewContext(bridge, {
    window, document, navigator: { userActivation },
    setTimeout: (run, delay) => { timers.set(++timer, { run, delay }); return timer; },
    clearTimeout: (id) => timers.delete(id),
  });
  const plugin = window.createPluginFrame({ id: "example", stage, docked });
  await plugin.start();
  const [frame] = stage.children;
  const gesture = () => {
    userActivation.isActive = true;
    document.activeElement = frame;
  };
  const request = (source = frame.contentWindow, args = ["pin", { opacity: 0.4 }]) => listeners.message({
    source, data: { a2: 1, id: 1, call: "widgets.preview", args },
  });
  return { calls, messages, document, gesture, request, plugin, timers };
}

test("SDK posts the name and optional data only, and leaves open independent", async () => {
  const posted = [];
  const root = element();
  root.dataset = {};
  const parent = { postMessage: (message) => posted.push(plain(message)) };
  const window = { parent, location: { search: "" }, addEventListener() {} };
  vm.runInNewContext(sdk, {
    window, location: window.location, document: { documentElement: root, createElement: element, addEventListener() {} }, URLSearchParams,
  });
  window.a2.widgets.preview("pin", { data: { opacity: 0.5 }, duration: 10000, owner: "other" });
  window.a2.widgets.preview("pin");
  window.a2.widgets.open("pin", { width: 110, height: 40 });
  assert.deepEqual(posted.map(({ call, args }) => [call, args]), [
    ["widgets.preview", ["pin", { opacity: 0.5 }]],
    ["widgets.preview", ["pin", null]],
    ["widgets.open", ["pin", { width: 110, height: 40 }]],
  ]);
});

test("preview requires widgets permission, the owning frame, and foreground activation", async () => {
  const denied = await harness({ permissions: [] });
  denied.gesture();
  await denied.request();
  assert.match(denied.messages.at(-1).error, /widgets.*permission/);
  assert.equal(denied.document.body.children.length, 0);

  const h = await harness();
  await h.request({});
  assert.equal(h.messages.length, 0);
  await h.request();
  assert.match(h.messages.at(-1).error, /user action/);
  h.gesture();
  await h.request(undefined, ["another/plugin", null]);
  assert.match(h.messages.at(-1).error, /widget name/);
  assert.deepEqual(h.calls.map(({ command }) => command), ["plugin_hello"]);
});

test("only trusted host confirmation invokes the native command for the docked owner", async () => {
  const h = await harness({ docked: true });
  h.gesture();
  const request = h.request();
  const [dialog] = h.document.body.children;
  const [label, , approve] = dialog.children;
  assert.match(label.textContent, /Preview fixture.*pin/);
  approve.events.click({ isTrusted: false });
  assert.equal(dialog.open, true);
  assert.equal(h.calls.length, 1);
  approve.events.click({ isTrusted: true });
  await request;
  assert.deepEqual(h.calls.at(-1), {
    command: "plugin_widget_preview",
    args: { name: "pin", data: { opacity: 0.4 }, session: 42, plugin: "example" },
  });
  assert.deepEqual(h.messages.at(-1).result, { status: "started" });
});

test("unsupported previews, expiry of confirmation, and frame teardown send no native request", async () => {
  const unavailable = await harness({ session: null });
  await unavailable.request();
  assert.deepEqual(unavailable.messages.at(-1).result, { status: "unavailable" });
  for (const end of ["timeout", "destroy"]) {
    const h = await harness();
    h.gesture();
    const request = h.request();
    if (end === "timeout") {
      [...h.timers.values()].find(({ delay }) => delay === 5000).run();
    } else {
      h.plugin.destroy();
    }
    await request;
    assert.equal(h.document.body.children[0].open, false);
    assert.equal(h.calls.length, 1);
  }
});
