import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const script = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const sdk = script("../src-tauri/src/plugins/a2.js");
const pluginFrame = script("../public/src/js/pluginFrame.js");
const pluginWidget = script("../public/src/js/pluginWidget.js");

function element() {
  return {
    children: [],
    appendChild(child) { this.children.push(child); },
    addEventListener() {},
    setAttribute() {},
    classList: { toggle() {} },
  };
}

async function bridge({ permissions = ["widgets"], docked = false } = {}) {
  const calls = [];
  const hostEvents = {};
  const pluginEvents = {};
  const stage = element();
  const hostWindow = {
    addEventListener(type, fn) { hostEvents[type] = fn; },
    __TAURI__: { core: {
      convertFileSrc: () => "a2plugin://localhost/",
      invoke: async (command, args) => {
        calls.push([command, structuredClone(args)]);
        if (command === "plugin_hello") return { manifest: { permissions } };
      },
    } },
  };
  const pluginWindow = {
    parent: hostWindow,
    addEventListener(type, fn) { pluginEvents[type] = fn; },
    postMessage(data) { pluginEvents.message({ source: hostWindow, data }); },
  };
  hostWindow.postMessage = (data) => hostEvents.message({ source: pluginWindow, data });
  vm.runInNewContext(pluginFrame, {
    window: hostWindow,
    document: { createElement: () => ({ ...element(), contentWindow: pluginWindow }) },
    localStorage: { getItem: () => null },
    setTimeout() {},
  });
  await hostWindow.createPluginFrame({ id: "cooldowns", stage, docked }).start();
  vm.runInNewContext(sdk, {
    window: pluginWindow,
    URLSearchParams,
    location: { search: "" },
    document: { head: { prepend() {} }, createElement: element, addEventListener() {} },
  });
  calls.length = 0;
  return { widgets: pluginWindow.a2.widgets, calls };
}

test("widget bridge keeps existing open defaults and forwards explicit captions", async () => {
  const { widgets, calls } = await bridge();
  await widgets.open("bar-2");
  await widgets.open("bar-2", { width: 180, height: 90, displayName: "Raid buffs" });
  await widgets.open("bar-2", { width: 180, height: 90, displayName: "" });
  await widgets.setDisplayName("bar-2", "");
  await widgets.forget("bar-2");
  assert.deepEqual(calls, [
    ["plugin_widget_open", { name: "bar-2", width: 64, height: 64 }],
    ["plugin_widget_open", { name: "bar-2", width: 180, height: 90, displayName: "Raid buffs" }],
    ["plugin_widget_open", { name: "bar-2", width: 180, height: 90, displayName: "" }],
    ["plugin_widget_set_display_name", { name: "bar-2", displayName: "" }],
    ["plugin_widget_forget", { name: "bar-2" }],
  ]);
});

test("widget caption writes keep the widget permission and dock owner", async () => {
  const denied = await bridge({ permissions: [], docked: true });
  await assert.rejects(denied.widgets.open("bar-2", { displayName: "Raid buffs" }), /"widgets" permission/);
  await assert.rejects(denied.widgets.setDisplayName("bar-2", "Raid buffs"), /"widgets" permission/);
  assert.deepEqual(denied.calls, []);

  const allowed = await bridge({ docked: true });
  await assert.rejects(allowed.widgets.setDisplayName("bar-2", {}), /must be a string/);
  await allowed.widgets.setDisplayName("bar-2", "Raid buffs");
  assert.deepEqual(allowed.calls, [
    ["plugin_widget_set_display_name", { name: "bar-2", displayName: "Raid buffs", plugin: "cooldowns" }],
  ]);
});

async function widgetHost(hello, duringHello = () => {}) {
  const body = element();
  const document = { body, createElement: element };
  const calls = [];
  let receive;
  const emit = (event, data, plugin = "cooldowns") => receive({ payload: { plugin, event, data } });
  vm.runInNewContext(pluginWidget, {
    document,
    setTimeout() {},
    window: {
      __A2_PLUGIN_ID__: "cooldowns",
      __A2_WIDGET__: "bar-2",
      addEventListener() {},
      __TAURI__: {
        core: {
          convertFileSrc: () => "a2plugin://localhost/",
          invoke: async (command) => {
            calls.push(command);
            duringHello(emit);
            return hello;
          },
        },
        webviewWindow: {
          getCurrentWebviewWindow: () => ({ listen: async (_, callback) => { receive = callback; } }),
        },
      },
    },
  });
  await new Promise(setImmediate);
  return { document, emit, calls, outline: body.children[0], frame: body.children[1] };
}

test("Edit Layout updates plain-text captions and tooltip in place without changing the lock or widget ID", async () => {
  const { document, emit, calls, outline, frame } = await widgetHost({
    pluginName: "Cooldowns", displayName: "Raid buffs", captionRevision: 1, layout: true, locked: true,
  });
  const caption = outline.children[0];
  assert.equal(caption.textContent, "🔒 Cooldowns · Raid buffs");
  assert.equal(outline.title, "Cooldowns · Raid buffs");

  emit("widget-caption", { displayName: "<b>Party buffs</b>", revision: 3 });
  emit("widget-caption", { displayName: "Stale rename", revision: 2 });
  emit("widget-caption", { displayName: "Another plugin", revision: 4 }, "another");
  assert.equal(caption.textContent, "🔒 Cooldowns · <b>Party buffs</b>");
  assert.equal(outline.title, "Cooldowns · <b>Party buffs</b>");

  emit("widget-caption", { displayName: "", revision: 5 });
  assert.equal(caption.textContent, "🔒 Cooldowns · bar-2");
  emit("locked", false);
  assert.equal(caption.textContent, "Cooldowns · bar-2");
  assert.equal(document.title, "bar-2");
  assert.equal(frame.src, "a2plugin://localhost/cooldowns/widget.html?name=bar-2");
  assert.deepEqual(document.body.children, [outline, frame]);
  assert.deepEqual(calls, ["plugin_widget_hello"]);
});

test("Edit Layout handles legacy hello and an early rename racing the initial caption", async () => {
  const legacy = await widgetHost({ pluginName: "Cooldowns", layout: true });
  assert.equal(legacy.outline.title, "Cooldowns · bar-2");
  const renamed = await widgetHost(
    { pluginName: "Cooldowns", displayName: "Stale", captionRevision: 1, layout: true, locked: true },
    (emit) => emit("widget-caption", { displayName: "Newest", revision: 2 }),
  );
  assert.equal(renamed.outline.children[0].textContent, "🔒 Cooldowns · Newest");
});
