import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../public/src/js/i18n.js", import.meta.url), "utf8");

// A game-data update put in place (game_data.rs serves its files at the same
// paths, then sends "game-data-updated"): the page reads its dictionaries
// again, in the language shown, and tells its listeners.
test("a game-data update reloads the names in the language shown", async () => {
  const served = {
    "/i18n/ui/de.json": { target: { all: "Alle" } },
    "/i18n/skills/de.json": { 10000: "Grundangriff" },
    "/i18n/npcs/de.json": { 2000002: { name: "Alter Boss", isBoss: true } },
    "/i18n/dungeons/de.json": {},
    "/i18n/abnormals/de.json": { 100: "Betäubung" },
  };
  const requests = [];
  const fetch = async (url) => {
    const path = new URL(url).pathname;
    requests.push(path);
    const body = served[path];
    if (!body) return { ok: false, status: 404 };
    const bytes = new TextEncoder().encode(JSON.stringify(body));
    return { ok: true, arrayBuffer: async () => bytes.buffer };
  };
  const handlers = {};
  const window = {
    __TAURI__: { event: { listen: (name, handler) => { handlers[name] = handler; return Promise.resolve(() => {}); } } },
  };
  const document = {
    baseURI: "http://localhost/",
    documentElement: { setAttribute() {} },
    querySelectorAll: () => [],
  };
  class MissingResource {
    open() {}
    send() { this.onerror(); }
  }
  vm.runInNewContext(source, { window, document, fetch, URL, TextDecoder, Uint8Array, XMLHttpRequest: MissingResource });
  assert.equal(typeof handlers["game-data-updated"], "function", "listens for updates");

  await window.i18n.setLanguage("de", { persist: false });
  assert.equal(window.i18n.getNpcName(2000002), "Alter Boss");
  assert.equal((await window.i18n.loadAbnormalNames()).names[100], "Betäubung");
  let changes = 0;
  window.i18n.onChange(() => { changes += 1; });

  served["/i18n/skills/de.json"] = { 10000: "Grundangriff", 10001: "Neue Fertigkeit" };
  served["/i18n/npcs/de.json"] = { 2000002: { name: "Neuer Boss", isBoss: true } };
  served["/i18n/abnormals/de.json"] = { 100: "Neue Betäubung" };
  requests.length = 0;
  await window.i18n.reloadGameData();
  assert.equal(window.i18n.getLanguage(), "de");
  assert.equal(window.i18n.getSkillName(10001), "Neue Fertigkeit");
  assert.equal(window.i18n.getNpcName(2000002), "Neuer Boss");
  assert.equal(changes, 1, "listeners redraw once");
  assert.ok(requests.includes("/i18n/npcs/de.json"));
  assert.equal((await window.i18n.loadAbnormalNames()).names[100], "Neue Betäubung", "buff names read again on next use");

  // The event does the same.
  served["/i18n/npcs/de.json"] = { 2000002: { name: "Dritter Boss", isBoss: true } };
  handlers["game-data-updated"]({ payload: 2026121501 });
  await new Promise((resolve) => setTimeout(resolve, 20));
  assert.equal(window.i18n.getNpcName(2000002), "Dritter Boss");
});
