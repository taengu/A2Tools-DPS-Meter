import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const core = readFileSync(new URL("../public/src/js/core.js", import.meta.url), "utf8");
const bridge = readFileSync(new URL("../public/src/js/tauriBridge.js", import.meta.url), "utf8");
const i18n = readFileSync(new URL("../public/src/js/i18n.js", import.meta.url), "utf8");
const settle = () => new Promise((resolve) => setImmediate(resolve));

function element(tag = "div") {
  const classes = new Set();
  const handlers = new Map();
  const properties = new Map();
  const attributes = new Map();
  const node = {
    tagName: tag.toUpperCase(), children: [], dataset: {}, textContent: "", value: "",
    style: {
      setProperty: (key, value) => properties.set(key, String(value)),
      getPropertyValue: (key) => properties.get(key) || "",
      removeProperty: (key) => properties.delete(key),
    },
    classList: {
      add: (...names) => names.forEach((name) => classes.add(name)),
      remove: (...names) => names.forEach((name) => classes.delete(name)),
      contains: (name) => classes.has(name),
      toggle: (name, on = !classes.has(name)) => { on ? classes.add(name) : classes.delete(name); return on; },
    },
    setAttribute: (key, value) => attributes.set(key, String(value)),
    getAttribute: (key) => attributes.get(key) ?? null,
    removeAttribute: (key) => attributes.delete(key),
    getBoundingClientRect: () => ({ left: 0, top: 0, right: 400, bottom: 300, width: 400, height: 300 }),
    appendChild(child) { this.children.push(child); return child; },
    addEventListener(name, handler) {
      const listeners = handlers.get(name) || [];
      listeners.push(handler);
      handlers.set(name, listeners);
    },
    emit(name) {
      const event = { type: name, target: node, stopPropagation() {}, preventDefault() {} };
      if (name === "click") node.onclick?.(event);
      handlers.get(name)?.forEach((handler) => handler(event));
    },
    contains: (child) => child === node || node.children.includes(child),
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; },
    querySelectorAll(selector) {
      return this.children.filter((child) => selector === 'input[type="range"]'
        ? child.tagName === "INPUT" && child.type === "range"
        : child.classList.contains(selector.slice(1)));
    },
    handlers,
  };
  Object.defineProperties(node, {
    className: { get: () => [...classes].join(" "), set: (value) => { classes.clear(); String(value).split(/\s+/).filter(Boolean).forEach((name) => classes.add(name)); } },
    innerHTML: { get: () => "", set: () => { node.children = []; } },
  });
  return node;
}

async function pair({ holdLanguage = null, features = null, actions = {} } = {}) {
  const values = new Map(Object.entries({
    "dpsMeter.betaUi": "true", "dpsMeter.slimMode": "false", "dpsMeter.theme": "aion2",
    "dpsMeter.playerLimit": "6", "dpsMeter.meterFillOpacity": "80", "dpsMeter.windowOpacity": "40",
    "dpsMeter.language": "en", "dpsMeter.migration.opacityReset1": "done",
    "dpsMeter.mainPlayerNamesBold": "true", "dpsMeter.mainPlayerDpsBold": "true",
    "dpsMeter.defaultMeterMode": "bossTargets", "dpsMeter.trainSelectionMode": "all",
    "dpsMeter.allTargetsWindowMs": "120000", "dpsMeter.targetSelectionWindowMs": "5000",
  }));
  const windows = [];
  const calls = [];
  const broadcasts = [];
  const heldLanguages = [];
  const broadcast = (key, value) => {
    broadcasts.push({ key, value });
    queueMicrotask(() => windows.forEach((surface) => surface.listeners.get("setting-changed")?.({ payload: { key, value } })));
  };
  async function makeWindow(view) {
    const nodes = new Map();
    const listeners = new Map();
    const observers = new Map();
    const frames = [];
    const events = new Map();
    const timers = new Map();
    const domHandlers = new Map();
    const storage = new Map(values);
    let timerId = 0;
    let app;
    let rendered = 0;
    let bossMeasures = 0;
    const body = element();
    const root = element();
    const meter = element();
    const header = element();
    const settingsPanel = element();
    const dropdowns = new Map();
    nodes.set(".meter", meter);
    nodes.set(".settingsPanel", settingsPanel);
    nodes.set(".container", element());
    for (const name of ["meterLayout", "meterAnchor", "theme", "language", "defaultMeterMode", "trainSelectionMode", "allTargetsWindow", "targetWindow", "playerLimit"]) {
      const button = element("button");
      const text = element("span");
      text.className = "settingsDropdownText";
      button.appendChild(text);
      const menu = element();
      const wrapper = element();
      button.className = `${name}DropdownBtn`;
      menu.className = `${name}DropdownMenu`;
      wrapper.appendChild(button);
      wrapper.appendChild(menu);
      nodes.set(`.${name}DropdownBtn`, button);
      nodes.set(`.${name}DropdownMenu`, menu);
      nodes.set(`.${name}DropdownWrapper`, wrapper);
      const row = element();
      row.appendChild(wrapper);
      button.closest = (selector) => selector === ".settingsRow" ? row : null;
      dropdowns.set(name, { button, text, menu, row });
    }
    for (const [name, min, max] of [["meterOpacity", 10, 100], ["windowOpacity", 0, 100]]) {
      const input = element("input");
      Object.assign(input, { type: "range", min: String(min), max: String(max) });
      nodes.set(`.${name}Input`, input);
      nodes.set(`.${name}Value`, element("span"));
      settingsPanel.appendChild(input);
    }
    const character = element("input");
    nodes.set(".characterNameInput", character);
    for (const selector of [".showRefreshPluginsBtnCheckbox", ".showEditLayoutBtnCheckbox"]) {
      nodes.set(selector, element("input"));
    }
    for (const selector of [".refreshPluginsShortcut", ".editLayoutShortcut", ".editLayoutBtn"]) {
      nodes.set(selector, element("button"));
    }
    const translated = element("span");
    translated.dataset.i18n = "remote.label";
    const document = {
      readyState: "loading", activeElement: null, body, documentElement: root,
      baseURI: "http://localhost/", head: { appendChild() {} },
      addEventListener: (name, callback) => {
        const callbacks = domHandlers.get(name) || [];
        callbacks.push(callback);
        domHandlers.set(name, callbacks);
      },
      createElement: element,
      querySelector: (selector) => nodes.get(selector) || null,
      querySelectorAll: (selector) => selector === "[data-i18n]" ? [translated]
        : selector === ".meter .headerBtns, .meter .footerBtns, .meter .footer" ? [header]
        : selector === ".settingsDropdownMenu.isOpen"
          ? [...dropdowns.values()].map((dropdown) => dropdown.menu).filter((menu) => menu.classList.contains("isOpen")) : [],
    };
    character.blur = () => { document.activeElement = null; };
    for (const name of ["meterOpacity", "windowOpacity"]) nodes.get(`.${name}Input`).blur = () => { document.activeElement = null; };
    const boss = element("span");
    boss.parentElement = { clientWidth: 270 };
    Object.defineProperty(boss, "scrollWidth", { get: () => parseFloat(boss.style.fontSize || (meter.classList.contains("slim") ? "12" : "15")) * 20 });
    Object.defineProperties(meter, {
      offsetWidth: { get: () => body.classList.contains("legacyUi") ? 420 : 380 },
      offsetHeight: { get: () => (meter.classList.contains("slim") ? 22 : 31) * (app?.playerLimit || 6) + 50 },
      scrollHeight: { get: () => meter.offsetHeight },
    });
    const window = {
      __A2_VIEW__: view, location: { search: "", href: "http://localhost/" },
      __A2_WINDOW_STARTUP__: { loadsHidden: view === "settings", reusesSettings: view === "settings" },
      devicePixelRatio: 1, screen: { availWidth: 1920, availHeight: 1080 },
      addEventListener(name, callback) {
        const callbacks = events.get(name) || [];
        callbacks.push(callback);
        events.set(name, callbacks);
      },
      dispatchEvent: (event) => events.get(event.type)?.forEach((callback) => callback(event)),
      __TAURI__: {
        event: { listen: (name, callback) => { listeners.set(name, callback); return Promise.resolve(() => {}); } },
        opener: { open() {} },
        window: { getCurrentWindow: () => ({ label: view, show() {}, setFocus() {} }) },
        core: { invoke: (command, args) => {
          calls.push({ view, command, args });
          if (actions[command]) return actions[command]();
          if (command === "update_settings") {
            if (values.get(args.key) !== args.value) { values.set(args.key, args.value); broadcast(args.key, args.value); }
          }
          if (["reset_dps", "restart_target_selection"].includes(command)) assert.fail(`combat reset by ${view}`);
          if (command === "get_settings") return Promise.resolve(Object.fromEntries(values));
          if (command === "build_features") return Promise.resolve(features);
          if (command === "tool_window_ready") return Promise.resolve(true);
          if (command === "get_available_devices" || command === "list_monitors") return Promise.resolve([]);
          return Promise.resolve(null);
        } },
      },
    };
    const context = vm.createContext({
      window, document, Event, URL, URLSearchParams, TextDecoder, navigator: { userAgent: "" },
      localStorage: {
        getItem: (key) => storage.get(key) ?? null,
        setItem: (key, value) => storage.set(key, String(value)),
        removeItem: (key) => storage.delete(key), clear: () => storage.clear(),
      },
      console: { log() {}, error() {}, warn() {} },
      setTimeout: () => ++timerId, clearTimeout() {}, requestAnimationFrame: (fn) => frames.push(fn),
      setInterval: (callback, ms) => { timers.set(++timerId, { callback, ms }); return timerId; },
      clearInterval: (id) => timers.delete(id), MutationObserver: class {
        constructor(callback) { this.callback = callback; }
        observe(node, options) { observers.set(node, { options, notify: this.callback }); }
      },
      getComputedStyle: (node) => {
        if (node === boss) { bossMeasures++; return { fontSize: boss.style.fontSize || (meter.classList.contains("slim") ? "12px" : "15px") }; }
        return { getPropertyValue: (key) => root.style.getPropertyValue(key) || ({
          "--meter-fill-opacity": "0.8", "--text-color": "#ffffff", "--player-name-shadow": "none",
          "--row-fill": root.dataset.theme === "frost" ? "#d8ecff" : "#303040",
        }[key] || "") };
      },
      fetch: async (url) => {
        const language = String(url).match(/\/([^/]+)\.json$/)?.[1] || "en";
        const response = { ok: true, arrayBuffer: async () => new TextEncoder().encode(JSON.stringify({ remote: { label: `translated-${language}` } })).buffer };
        if (language === holdLanguage) return new Promise((resolve) => heldLanguages.push(() => resolve(response)));
        return response;
      },
    });
    const surface = { view, window, document, nodes, dropdowns, listeners, timers, body, meter, root, boss, translated, domHandlers, header, observers, frames, get rendered() { return rendered; }, get bossMeasures() { return bossMeasures; } };
    windows.push(surface);
    vm.runInContext(bridge, context);
    await window.a2SettingsReady;
    vm.runInContext(i18n, context);
    await window.i18n.init();
    vm.runInContext(core, context);
    app = window.dpsApp;
    surface.app = app;
    window._dpsApp = app;
    app.playerLimit = 6;
    app.targetModeBtn = element("button");
    app.meterUI = { updateFromRows: () => rendered++, onResetMeterUi: () => assert.fail("meter reset") };
    if (view === "main") {
      // This fixture owns the form and meter state; combat polling starts in
      // the full main startup, which these setting events must not invoke.
      app.fetchDps = () => {};
      app.elBossName = boss;
      app.setupSettingsPanel();
      app.fetchDps = () => assert.fail("remote frontend fetched combat");
    } else {
      app.start();
      await window.javaBridge.notifyUiReady();
    }
    await settle();
    const snapshot = [{ id: 7, name: "Player", totalDamage: 100, dps: 10 }];
    app.lastSnapshot = snapshot;
    app.lastJson = "combat snapshot";
    app.lastTargetId = 13;
    app.refreshDamageData = app.reinitTargetSelection = () => assert.fail("combat reset");
    app.setupSettingsPanel = () => assert.fail("form rewired");
    surface.assertCombatIntact = () => {
      assert.equal(app.lastSnapshot, snapshot);
      assert.equal(app.lastJson, "combat snapshot");
      assert.equal(app.lastTargetId, 13);
    };
    surface.pick = (name, value) => {
      const item = dropdowns.get(name).menu.children.find((entry) => entry.dataset.value === String(value));
      assert.ok(item, `missing ${name} choice ${value}`);
      item.emit("click");
    };
    surface.edit = (name, value) => { const input = nodes.get(`.${name}Input`); input.value = String(value); input.emit("input"); };
    return surface;
  }
  const main = await makeWindow("main");
  const settings = await makeWindow("settings");
  calls.length = 0;
  broadcasts.length = 0;
  return { main, settings, makeWindow, values, calls, broadcasts, heldLanguages, writes: () => calls.filter((call) => call.command === "update_settings") };
}

test("meter shortcuts default to hidden and synchronize independently across windows and restarts", async () => {
  const { main, settings, makeWindow, values, writes } = await pair();
  const refresh = ".refreshPluginsShortcut";
  const layout = ".editLayoutShortcut";
  assert.equal(main.nodes.get(refresh).hidden, true);
  assert.equal(main.nodes.get(layout).hidden, true);
  for (const name of ["showRefreshPluginsBtn", "showEditLayoutBtn"]) {
    const box = settings.nodes.get(`.${name}Checkbox`);
    assert.equal(box.checked, false);
    box.checked = true;
    box.emit("change");
    await settle();
    assert.equal(values.get(`dpsMeter.${name}`), "true");
    assert.equal(main.nodes.get(refresh).hidden, false);
    assert.equal(main.nodes.get(layout).hidden, name === "showRefreshPluginsBtn");
  }
  const box = settings.nodes.get(".showRefreshPluginsBtnCheckbox");
  box.checked = false;
  box.emit("change");
  await settle();
  const shortcutWrites = () => writes().filter(({ args }) =>
    ["dpsMeter.showRefreshPluginsBtn", "dpsMeter.showEditLayoutBtn"].includes(args.key));
  assert.equal(shortcutWrites().length, 3);
  const restarted = await makeWindow("main");
  assert.equal(restarted.nodes.get(refresh).hidden, true);
  assert.equal(restarted.nodes.get(layout).hidden, false);
  assert.equal(settings.nodes.get(layout).hidden, true);
  assert.equal(shortcutWrites().length, 3);
});

test("meter actions use their existing bridges and become available after rejected IPC", async () => {
  let rejectRefresh;
  let refreshCount = 0;
  let editCount = 0;
  const { main, settings, calls } = await pair({ actions: {
    plugin_refresh: () => ++refreshCount === 1
      ? new Promise((_resolve, reject) => { rejectRefresh = reject; }) : Promise.resolve(),
    layout_edit_start: () => {
      if (++editCount === 1) return Promise.reject("this desktop places the meter's windows itself");
      if (editCount === 2) return Promise.reject("window unavailable");
      return Promise.resolve();
    },
  } });
  const refresh = main.nodes.get(".refreshPluginsShortcut");
  refresh.emit("click");
  refresh.emit("click");
  assert.equal(refreshCount, 1);
  assert.equal(refresh.getAttribute("aria-disabled"), "true");
  rejectRefresh("reload failed");
  await settle();
  assert.equal(refresh.getAttribute("aria-disabled"), null);
  assert.equal(refresh.title, "reload failed");
  refresh.emit("click");
  assert.equal(refreshCount, 2);
  assert.ok(!calls.some(({ command }) => ["plugin_catalog", "plugin_check_updates"].includes(command)));
  const edit = main.nodes.get(".editLayoutShortcut");
  edit.emit("click");
  await settle();
  assert.match(edit.title, /layout can't be edited/);
  assert.equal(edit.getAttribute("aria-disabled"), null);
  edit.emit("click");
  await settle();
  assert.equal(edit.title, "window unavailable");
  assert.equal(edit.getAttribute("aria-disabled"), null);
  edit.emit("click");
  settings.nodes.get(".editLayoutBtn").emit("click");
  assert.deepEqual(calls.filter(({ command }) => command === "layout_edit_start").map(({ view }) => view), ["main", "main", "main", "settings"]);
  assert.ok(!calls.some(({ command }) => command === "set_overlay_locked"));
});

test("shortcut visibility mutations update the lock hit regions in both locked modes", async () => {
  const { main } = await pair({ actions: { overlay_lock_supported: () => Promise.resolve(true) } });
  const lock = element("button");
  const refresh = main.nodes.get(".refreshPluginsShortcut");
  const layout = main.nodes.get(".editLayoutShortcut");
  lock.getBoundingClientRect = () => ({ left: refresh.hidden ? 15 : 0, top: 0, width: 15, height: 15 });
  refresh.getBoundingClientRect = () => ({ left: 15, top: 0, width: 15, height: 15, right: 30, bottom: 15 });
  const { options, notify } = main.observers.get(main.header);
  assert.ok(options.subtree && options.attributes && options.attributeFilter.includes("hidden"));
  let hidden = refresh.hidden;
  Object.defineProperty(refresh, "hidden", {
    get: () => hidden,
    set: (value) => {
      if (value === hidden) return;
      hidden = value;
      notify();
    },
  });
  main.app.lockBtn = lock;
  main.document.querySelectorAll = () => [lock, refresh, layout];
  main.app._overlayLocked = true;
  const rects = [];
  main.window.javaBridge.setLockButtonRect = (...args) => rects.push(args);
  main.window.javaBridge.setLockButtonRects = (parts) => rects.push(Array.from(parts, (part) => Array.from(part)));
  main.frames.length = 0;
  const toggle = (value) => {
    main.app.applyRemoteSettingChange("dpsMeter.showRefreshPluginsBtn", value);
    assert.equal(main.frames.length, 1);
    main.frames.shift()();
    return rects.pop();
  };
  main.app._lockKeepButtons = false;
  assert.deepEqual(toggle("true"), [0, 0, 15, 15, 1]);
  assert.deepEqual(toggle("false"), [15, 0, 15, 15, 1]);
  main.app._lockKeepButtons = true;
  assert.deepEqual(toggle("true"), [[0, 0, 15, 15], [15, 0, 15, 15]]);
  assert.deepEqual(toggle("false"), [[15, 0, 15, 15]]);
});

test("local refresh updates the installed list and cached catalog rows without a catalog call", async () => {
  const script = readFileSync(new URL("../public/src/js/pluginSettings.js", import.meta.url), "utf8");
  const nodes = new Map();
  const listeners = new Map();
  const calls = [];
  const makeNode = (tag) => {
    const node = element(tag);
    node.append = (...children) => node.children.push(...children);
    node.replaceChildren = () => { node.children.length = 0; };
    Object.defineProperty(node, "childElementCount", { get: () => node.children.length });
    return node;
  };
  const select = (selector) => {
    if (!nodes.has(selector)) nodes.set(selector, makeNode("div"));
    return nodes.get(selector);
  };
  let plugins = [];
  let online = true;
  let delayCatalog = false;
  let finishCatalog;
  const view = () => ({ plugins, online });
  const window = {
    __A2_VIEW__: "settings",
    A2_PLUGIN_ICON: () => ({ hue: 0, letter: "P" }),
    __TAURI__: {
      window: { getCurrentWindow: () => ({ listen: (name, listener) => listeners.set(name, listener) }) },
      core: { invoke: async (command) => {
        calls.push(command);
        if (command === "plugin_list") return view();
        if (command === "plugin_catalog") {
          const catalog = [
            { id: "ping", name: "Ping", version: "3.0.0", installed: plugins[0]?.version ?? null },
            { id: "timer", name: "Timer", version: "1.0.0", installed: null },
          ];
          return delayCatalog ? new Promise((resolve) => { finishCatalog = () => resolve(catalog); }) : catalog;
        }
        if (command === "plugin_check_updates") return {
          view: view(), updated: [], available: [{ id: "ping", from: plugins[0].version, to: "3.0.0" }],
        };
        assert.fail(`Unexpected command ${command}`);
      } },
    },
  };
  const start = () => vm.runInNewContext(script, {
    window,
    document: { readyState: "complete", createElement: makeNode, querySelector: select, querySelectorAll: () => [] },
  });
  delayCatalog = true;
  start();
  await settle();
  assert.deepEqual(calls.splice(0), ["plugin_list", "plugin_catalog"]);

  const localRefresh = async (next) => {
    plugins = next;
    listeners.get("plugins-refreshed-locally")();
    await settle();
    assert.deepEqual(calls.splice(0), ["plugin_list"]);
  };
  const ping = { id: "ping", name: "Ping", version: "1.0.0", reviewed: true };
  const catalogIds = () => select(".pluginCatalog").children.map((row) => row.dataset.id);
  const hasText = (text, node = select(".pluginList")) =>
    node.textContent === text || node.children.some((child) => hasText(text, child));
  await localRefresh([ping]);
  assert.equal(select(".pluginList").children[0].dataset.id, "ping");
  assert.match(select(".pluginCatalogStatus").textContent, /Loading/);
  delayCatalog = false;
  finishCatalog();
  await settle();
  assert.deepEqual(catalogIds(), ["timer"]);

  const checkUpdates = async () => {
    select(".pluginUpdateBtn").emit("click");
    await settle();
    assert.deepEqual(calls.splice(0), ["plugin_check_updates", "plugin_catalog"]);
    assert.ok(hasText("Update to 3.0.0"));
  };
  await checkUpdates();
  const newerPing = { ...ping, version: "2.0.0" };
  await localRefresh([newerPing]);
  assert.ok(!hasText("Update to 3.0.0"));
  assert.deepEqual(catalogIds(), ["timer"]);
  await checkUpdates();
  await localRefresh([{ ...newerPing, error: "Verification failed" }]);
  assert.ok(!hasText("Update to 3.0.0"));
  assert.ok(hasText("Verification failed"));
  assert.deepEqual(catalogIds(), ["ping", "timer"]);
  await localRefresh([ping]);
  assert.deepEqual(catalogIds(), ["timer"]);
  await localRefresh([]);
  assert.equal(select(".pluginList").childElementCount, 0);
  assert.deepEqual(catalogIds(), ["ping", "timer"]);

  listeners.get("plugins-changed")();
  await settle();
  assert.deepEqual(calls.splice(0), ["plugin_list", "plugin_catalog"]);
  online = false;
  nodes.clear();
  start();
  await settle();
  assert.deepEqual(calls.splice(0), ["plugin_list"]);
  await localRefresh([ping]);
  assert.equal(select(".pluginList").childElementCount, 1);
  assert.match(select(".pluginCatalogStatus").textContent, /offline/);
});

function assertSelected(surface, name, value) {
  const dropdown = surface.dropdowns.get(name);
  const selected = dropdown.menu.children.filter((item) => item.classList.contains("isActive"));
  assert.equal(selected.length, 1);
  assert.equal(selected[0].dataset.value, String(value));
  assert.equal(dropdown.text.textContent, selected[0].textContent);
}

test("both layout dropdown choices (Standard, Slim) round-trip to main classes and geometry without echoes or resets", async () => {
  const fixture = await pair();
  // The Classic skins are retired: Standard ("beta") and Slim ("betaSlim") are all there is.
  assert.deepEqual(fixture.settings.dropdowns.get("meterLayout").menu.children.map((item) => item.dataset.value), ["beta", "betaSlim"]);
  const sequence = ["betaSlim", "beta", "betaSlim", "betaSlim", "beta", "beta", "betaSlim", "beta"];
  for (const value of sequence) {
    fixture.settings.pick("meterLayout", value);
    await settle();
    const beta = value.startsWith("beta");
    const slim = value.endsWith("Slim");
    for (const surface of [fixture.main, fixture.settings]) {
      assert.equal(surface.app.getMeterLayout(), value);
      assert.equal(surface.body.classList.contains("legacyUi"), !beta);
      assert.equal(surface.meter.classList.contains("slim"), slim);
      assertSelected(surface, "meterLayout", value);
      surface.assertCombatIntact();
    }
    const size = fixture.calls.filter((call) => call.command === "resize_window").at(-1);
    assert.equal(size.view, "main");
    assert.equal(size.args.width, beta ? 396 : 436);
    assert.equal(size.args.height, (slim ? 22 : 31) * 6 + 60);
  }
  assert.equal(fixture.writes().length, sequence.length * 2, "only the two originating settings writes per choice");
  assert.ok(fixture.writes().every((call) => call.view === "settings"));
  assert.equal(fixture.settings.bossMeasures, 0, "Settings never measures removed combat markup");
});

test("meter anchor dropdown syncs across windows and persists only once", async () => {
  const fixture = await pair();
  fixture.settings.pick("meterAnchor", "bottom");
  await settle();
  for (const surface of [fixture.main, fixture.settings]) {
    assert.equal(surface.app.settingsSelections.meterAnchor, "bottom");
    assertSelected(surface, "meterAnchor", "bottom");
    surface.assertCombatIntact();
  }
  const writes = fixture.writes().filter((call) => call.args.key === "dpsMeter.meterAnchor");
  assert.equal(writes.length, 1);
  assert.equal(writes[0].view, "settings");
  assert.equal(fixture.values.get("dpsMeter.meterAnchor"), "bottom");
});

test("an unset meter anchor shows the edge the platform kept before, and saves nothing", async () => {
  // Top where the meter places its own windows, Centre on KDE Wayland.
  for (const edge of ["top", "middle"]) {
    const fixture = await pair({ features: { online: true, meterAnchor: true, meterAnchorDefault: edge } });
    for (const surface of [fixture.main, fixture.settings]) {
      assert.equal(surface.app.settingsSelections.meterAnchor, edge);
      assertSelected(surface, "meterAnchor", edge);
    }
    assert.equal(fixture.settings.dropdowns.get("meterAnchor").row.hidden, false);
    assert.equal(fixture.values.has("dpsMeter.meterAnchor"), false, "the default is not written");
  }
});

test("the meter anchor is not offered where it would do nothing", async () => {
  const fixture = await pair({ features: { online: true, meterAnchor: false, meterAnchorDefault: "middle" } });
  assert.equal(fixture.settings.dropdowns.get("meterAnchor").row.hidden, true);
});

test("a slim layout refits a long boss name after applying the new density", async () => {
  const { main, settings } = await pair();
  main.app.fitBossName();
  assert.equal(main.boss.style.fontSize, "13.5px");
  settings.pick("meterLayout", "betaSlim");
  await settle();
  assert.equal(main.boss.style.fontSize, "", "the old fitted size cannot override the smaller slim CSS size");
  settings.pick("meterLayout", "beta");
  await settle();
  assert.equal(main.boss.style.fontSize, "13.5px");
});

test("theme and player limit clicks update the other window's existing controls and redraw the meter", async () => {
  const fixture = await pair();
  const themeItems = [...fixture.main.dropdowns.get("theme").menu.children];
  const renders = fixture.main.rendered;
  fixture.settings.pick("theme", "frost");
  fixture.settings.pick("playerLimit", "10");
  await settle();
  assert.equal(fixture.main.root.dataset.theme, "frost");
  assert.equal(fixture.main.app.playerLimit, 10);
  assert.ok(fixture.main.rendered > renders);
  assertSelected(fixture.main, "theme", "frost");
  assertSelected(fixture.main, "playerLimit", "10");
  assert.deepEqual(fixture.main.dropdowns.get("theme").menu.children, themeItems, "remote changes do not rebuild menus");
  assert.equal(fixture.main.dropdowns.get("theme").button.style.background, "#d8ecff");
  assert.equal(fixture.writes().length, 2);
  assert.ok(fixture.writes().every((call) => call.view === "settings"));
  fixture.main.assertCombatIntact();
});

test("actual opacity input handlers apply remote CSS, labels and range fill without persisting echoes", async () => {
  const fixture = await pair();
  fixture.settings.edit("meterOpacity", 55);
  fixture.settings.edit("windowOpacity", 20);
  await settle();
  assert.equal(fixture.main.root.style.getPropertyValue("--meter-fill-opacity"), "0.55");
  assert.equal(fixture.main.root.style.getPropertyValue("--window-opacity"), "0.2");
  assert.equal(fixture.main.nodes.get(".meterOpacityInput").value, "55");
  assert.equal(fixture.main.nodes.get(".meterOpacityValue").textContent, "55%");
  assert.equal(fixture.main.nodes.get(".meterOpacityInput").style.getPropertyValue("--range-pct"), "50%");
  assert.equal(fixture.main.nodes.get(".windowOpacityInput").value, "20");
  assert.equal(fixture.main.nodes.get(".windowOpacityValue").textContent, "20%");
  assert.equal(fixture.writes().length, 2);
  fixture.settings.edit("meterOpacity", 55);
  await settle();
  assert.equal(fixture.writes().length, 3);
  assert.equal(fixture.broadcasts.length, 2, "the mock Rust broadcast emits only changed values");
  assert.ok(fixture.writes().every((call) => call.view === "settings"));
  fixture.main.assertCombatIntact();
});

test("remote appearance updates and form refill preserve a focused slider or character draft", async () => {
  const { main, settings, writes } = await pair();
  const input = settings.nodes.get(".meterOpacityInput");
  const label = settings.nodes.get(".meterOpacityValue");
  input.value = "91";
  label.textContent = "91%";
  input.style.setProperty("--range-pct", "90%");
  settings.document.activeElement = input;
  main.window.javaBridge.setSetting("dpsMeter.meterFillOpacity", "55");
  await settle();
  await settings.app.syncSettingsForm();
  assert.equal(input.value, "91");
  assert.equal(label.textContent, "91%");
  assert.equal(input.style.getPropertyValue("--range-pct"), "90%");
  assert.equal(main.root.style.getPropertyValue("--meter-fill-opacity"), "0.55");
  assert.equal(writes().length, 1);
  const character = settings.nodes.get(".characterNameInput");
  character.value = "Typing a name";
  settings.document.activeElement = character;
  main.window.javaBridge.setSetting("dpsMeter.userName", "Saved name");
  await settle();
  await settings.app.syncSettingsForm();
  assert.equal(character.value, "Typing a name");
  assert.equal(settings.app.USER_NAME, "Saved name");
  assert.equal(writes().length, 2);
  main.assertCombatIntact();
});

test("mode and time-window dropdowns synchronize frontend selection without replaying backend commands", async () => {
  const fixture = await pair();
  fixture.settings.pick("defaultMeterMode", "trainTargets");
  fixture.settings.pick("trainSelectionMode", "highestDamage");
  fixture.settings.pick("allTargetsWindow", "60000");
  await settle();
  assert.equal(fixture.main.app.targetSelection, "trainTargets");
  assert.equal(fixture.main.app.targetModeBtn.textContent, "TRAIN");
  assert.equal(fixture.main.app.targetModeBtn.classList.contains("isTrainTargets"), true);
  assert.equal(fixture.main.app.trainSelectionMode, "highestDamage");
  fixture.main.app.lastTargetMode = "trainTargets";
  const options = fixture.main.app.getDefaultDetailsOpenOptions();
  assert.equal(options.defaultTargetAll, false);
  assert.equal(options.defaultTargetId, 13);
  assert.equal(fixture.main.app.settingsSelections.allTargetsWindowMs, "60000");
  for (const [name, value] of [["defaultMeterMode", "trainTargets"], ["trainSelectionMode", "highestDamage"], ["allTargetsWindow", "60000"]]) assertSelected(fixture.main, name, value);
  assert.equal(fixture.writes().length, 3);
  assert.deepEqual(fixture.calls.filter((call) => call.command === "set_target_mode").map((call) => call.view), ["settings"]);
  fixture.main.assertCombatIntact();
});

test("a language click updates the other window's actual i18n without a second settings write", async () => {
  const fixture = await pair();
  fixture.settings.pick("language", "ru");
  await settle();
  for (const surface of [fixture.main, fixture.settings]) {
    assert.equal(surface.app.i18n.getLanguage(), "ru");
    assert.equal(surface.root.getAttribute("lang"), "ru");
    assert.equal(surface.translated.textContent, "translated-ru");
    assertSelected(surface, "language", "ru");
    surface.assertCombatIntact();
  }
  assert.equal(fixture.writes().length, 1);
  assert.equal(fixture.writes()[0].view, "settings");
  assert.deepEqual(fixture.calls.filter((call) => call.command === "set_language").map((call) => call.view), ["settings"]);
});

test("a late dictionary response cannot restore an older remotely selected language", async () => {
  const fixture = await pair({ holdLanguage: "ru" });
  fixture.settings.pick("language", "ru");
  await settle();
  fixture.settings.pick("language", "de");
  await settle();
  fixture.heldLanguages.forEach((release) => release());
  await settle();
  for (const surface of [fixture.main, fixture.settings]) {
    assert.equal(surface.app.i18n.getLanguage(), "de");
    assert.equal(surface.root.getAttribute("lang"), "de");
    assert.equal(surface.translated.textContent, "translated-de");
    assertSelected(surface, "language", "de");
  }
  assert.equal(fixture.writes().length, 2);
});

// Skipped while Turkish is held back from the language picker (core.js
// languageOptions): put back with it.
test.skip("Türkçe persists, synchronizes across windows and survives a late dictionary response", async () => {
  const fixture = await pair({ holdLanguage: "de" });
  const choice = fixture.settings.dropdowns.get("language").menu.children.find((item) => item.dataset.value === "tr");
  assert.equal(choice?.textContent, "Türkçe");
  fixture.settings.pick("language", "de");
  await settle();
  assert.ok(fixture.heldLanguages.length > 0, "the previous selection is still loading");
  fixture.settings.pick("language", "tr");
  await settle();
  fixture.heldLanguages.forEach((release) => release());
  await settle();

  assert.equal(fixture.values.get("dpsMeter.language"), "tr");
  const reopened = await fixture.makeWindow("settings");
  for (const surface of [fixture.main, fixture.settings, reopened]) {
    assert.equal(surface.app.i18n.getLanguage(), "tr");
    assert.equal(surface.root.getAttribute("lang"), "tr");
    assert.equal(surface.translated.textContent, "translated-tr");
    assertSelected(surface, "language", "tr");
    surface.assertCombatIntact();
  }
  assert.equal(fixture.writes().length, 2);
  assert.ok(fixture.writes().every((call) => call.view === "settings"));
  assert.deepEqual(fixture.calls.filter((call) => call.command === "set_language").map((call) => call.args.language), ["de", "tr"]);
});

test("hidden settings stays paused and reopen refills newer values without writes or duplicate handlers", async () => {
  const fixture = await pair();
  const input = fixture.settings.nodes.get(".windowOpacityInput");
  const handlers = [...input.handlers.entries()].map(([name, list]) => [name, list.length]);
  const outsideHandlers = fixture.settings.domHandlers.get("click").length;
  fixture.settings.listeners.get("settings-hidden")();
  assert.equal(fixture.settings.timers.size, 0);
  fixture.main.window.javaBridge.setSetting("dpsMeter.theme", "frost");
  fixture.main.window.javaBridge.setSetting("dpsMeter.playerLimit", "12");
  await settle();
  assert.equal(fixture.settings.timers.size, 0);
  fixture.values.set("dpsMeter.windowOpacity", "33");
  fixture.settings.listeners.get("settings-shown")();
  fixture.settings.listeners.get("settings-shown")();
  await settle();
  assert.equal(fixture.settings.timers.size, 1);
  assert.equal(input.value, "33");
  assert.equal(fixture.settings.nodes.get(".windowOpacityValue").textContent, "33%");
  assert.equal(fixture.settings.app.playerLimit, 12);
  assertSelected(fixture.settings, "theme", "frost");
  assertSelected(fixture.settings, "playerLimit", "12");
  assert.equal(fixture.writes().length, 2, "only the two edits while hidden, no refill persistence");
  assert.ok(fixture.writes().every((call) => call.view === "main"));
  assert.deepEqual([...input.handlers.entries()].map(([name, list]) => [name, list.length]), handlers);
  assert.equal(fixture.settings.domHandlers.get("click").length, outsideHandlers);
  fixture.main.assertCombatIntact();
});
