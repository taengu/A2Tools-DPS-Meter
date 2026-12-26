import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../public/src/js/i18n.js", import.meta.url), "utf8");
const readDictionary = (kind, language) => JSON.parse(new TextDecoder("utf-8", { fatal: true })
  .decode(readFileSync(new URL(`../src/data/i18n/${kind}/${language}.json`, import.meta.url))));

test("the shortcut labels and tooltips are defined in all UI dictionaries", () => {
  for (const locale of ["de", "en", "es", "fr", "ja", "ko", "pt", "ru", "tr", "zh-Hans", "zh-Hant"]) {
    const { header, settings } = readDictionary("ui", locale);
    for (const value of [header.refreshPlugins, settings.editLayoutBtn, settings.showRefreshPluginsBtn, settings.showEditLayoutBtn]) {
      assert.ok(typeof value === "string" && value.trim(), locale);
    }
  }
});

test("Turkish UI text matches English keys, types and formatting tokens", () => {
  const en = readDictionary("ui", "en");
  const tr = readDictionary("ui", "tr");
  const tokens = (value) => (value.match(/\{\w+\}|https?:\/\/[\w./#?=&%-]+|<[^>]+>|%[sd]|\r|\n|\t/g) ?? []).sort();
  const check = (english, turkish, path) => {
    if (typeof english === "string") {
      assert.equal(typeof turkish, "string", path);
      assert.ok(turkish.trim(), path);
      assert.deepEqual(tokens(turkish), tokens(english), path);
      for (const key of english.match(/\b(?:Ctrl|Alt|Esc)\b/g) ?? []) {
        assert.ok(turkish.includes(key), path);
      }
      return;
    }
    assert.ok(turkish && typeof turkish === "object" && !Array.isArray(turkish), path);
    assert.deepEqual(Object.keys(turkish).sort(), Object.keys(english).sort(), path);
    for (const key of Object.keys(english)) check(english[key], turkish[key], `${path}.${key}`);
  };
  check(en, tr, "ui");
  assert.deepEqual(tr.classes, en.classes);
  assert.equal(tr.target.train, en.target.train);
});

test("built UI resources support language switching and English game-data fallback", async () => {
  const window = {};
  const attributes = {};
  const markup = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  const shortcuts = [...markup.matchAll(/<button class="headerBtn meterShortcutBtn [^>]+>/g)].map(([tag]) => {
    const attrs = new Map([...tag.matchAll(/([\w-]+)="([^"]*)"/g)].map(([, name, value]) => [name, value]));
    return {
      dataset: { i18nTitle: attrs.get("data-i18n-title"), i18nAriaLabel: attrs.get("data-i18n-aria-label") },
      getAttribute: (name) => attrs.get(name),
      setAttribute: (name, value) => attrs.set(name, value),
    };
  });
  assert.equal(shortcuts.length, 2);
  const document = {
    baseURI: "http://localhost/",
    documentElement: { setAttribute: (key, value) => { attributes[key] = value; } },
    querySelectorAll: (selector) => ["[data-i18n-title]", "[data-i18n-aria-label]"].includes(selector) ? shortcuts : [],
  };
  class MissingResource {
    open() {}
    send() { this.onerror(); }
  }
  const fetch = async (url) => {
    try {
      const file = readFileSync(new URL(`../dist${new URL(url).pathname}`, import.meta.url));
      return { ok: true, arrayBuffer: async () => Uint8Array.from(file).buffer };
    } catch {
      return { ok: false, status: 404 };
    }
  };
  vm.runInNewContext(source, { window, document, fetch, URL, TextDecoder, Uint8Array, XMLHttpRequest: MissingResource });
  const ru = JSON.parse(readFileSync(new URL("../src/data/i18n/ui/ru.json", import.meta.url)));
  const en = JSON.parse(readFileSync(new URL("../src/data/i18n/ui/en.json", import.meta.url)));
  await window.i18n.setLanguage("ru", { persist: false });
  assert.equal(window.i18n.t("target.all"), ru.target.all);
  assert.equal(shortcuts[0].getAttribute("title"), ru.header.refreshPlugins);
  assert.equal(shortcuts[1].getAttribute("aria-label"), ru.settings.editLayoutBtn);
  assert.match(window.i18n.getDungeonLabel(600001), /^Krao Cave/);
  const tr = readDictionary("ui", "tr");
  const builtTr = readFileSync(new URL("../dist/i18n/ui/tr.json", import.meta.url));
  assert.deepEqual(builtTr, readFileSync(new URL("../src/data/i18n/ui/tr.json", import.meta.url)));
  await window.i18n.setLanguage("tr", { persist: false });
  assert.equal(window.i18n.getLanguage(), "tr");
  assert.equal(attributes.lang, "tr");
  assert.equal(window.i18n.t("target.all"), tr.target.all);
  assert.equal(shortcuts[0].getAttribute("aria-label"), "Eklentileri yenile");
  assert.equal(shortcuts[1].getAttribute("title"), "Yerleşimi düzenle");
  assert.equal(window.i18n.t("header.display.totalHeal"), "İYİL.");
  assert.equal(window.i18n.t("settings.font.label"), "Yazı tipi");
  assert.equal(window.i18n.t("settings.appearance"), "Görünüm");
  assert.equal(window.i18n.getDungeonLabel(600002), "Krao Cave (Keşif)");
  assert.equal(window.i18n.getSkillName(10000), "Basic Attack");
  assert.equal(window.i18n.getNpcName(2000002), "Draconute Ranger");
  const abnormals = await window.i18n.loadAbnormalNames();
  assert.equal(abnormals.native, false);
  assert.equal(JSON.stringify(abnormals.names), JSON.stringify(readDictionary("abnormals", "en")));
  await window.i18n.setLanguage("en", { persist: false });
  assert.equal(window.i18n.t("target.all"), en.target.all);
  assert.match(window.i18n.getDungeonLabel(600001), /^Krao Cave/);
  // A Transcendence family of nine ids: the stage its bosses' table gives,
  // not the id's last digit (600063 showed "Level 3" for Stage 1).
  assert.equal(window.i18n.getDungeonLabel(600063), "Shattered Arkanis (Stage 1)");
  assert.equal(window.i18n.getDungeonLabel(600065), "Shattered Arkanis (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(600053), "Deus Research Base (Stage 1)");
  assert.equal(window.i18n.getDungeonLabel(600064), "Shattered Arkanis", "a stage the table doesn't know: the name alone");
  // Smaller Transcendence families too: their last digit read as
  // Exploration / Normal / Hard.
  assert.equal(window.i18n.getDungeonLabel(610011), "Submerged Life Temple (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(610052), "Deus Research Base (Stage 4)");
  // Deus and Arkanis: the game's Stages 1-4 (PartyDungeonLevel), whose names number 1, 3, 6, 9.
  assert.equal(window.i18n.getDungeonLabel(600068), "Shattered Arkanis (Stage 3)");
  assert.equal(window.i18n.getDungeonLabel(610062), "Shattered Arkanis (Stage 4)");
  assert.equal(window.i18n.getDungeonLabel(610012), "Submerged Life Temple (Stage 3)", "already 1-4: unchanged");
  // Noiran's Hidden Legacy: the game's Stages 1-3 are _G_01, _G_03 and _G_04
  // (PartyDungeonLevel); _G_02 (610031) was Stage 2 until 2026-11-11.
  assert.equal(window.i18n.getDungeonLabel(610031), "Noiran's Hidden Legacy (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(610032), "Noiran's Hidden Legacy (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(610033), "Noiran's Hidden Legacy (Stage 3)");
  // Korea's and Taiwan's second Submerged Life Temple (SunkenTemple_E_Group,
  // _G_05 to _G_08) has its own Stages 1-4.
  assert.equal(window.i18n.getDungeonLabel(610014), "Submerged Life Temple (Stage 1)");
  assert.equal(window.i18n.getDungeonLabel(610017), "Submerged Life Temple (Stage 4)");
  // Global's ten-stage Dying Dramata's Nest (DeadDramataNest_G_01-10): its
  // Stages 8-10 are 61004x, whose last digit read as Exploration/Normal/Hard.
  assert.equal(window.i18n.getDungeonLabel(600043), "Dying Dramata's Nest (Stage 1)");
  assert.equal(window.i18n.getDungeonLabel(600049), "Dying Dramata's Nest (Stage 7)");
  assert.equal(window.i18n.getDungeonLabel(610041), "Dying Dramata's Nest (Stage 8)");
  assert.equal(window.i18n.getDungeonLabel(610043), "Dying Dramata's Nest (Stage 10)");
  // Conquest dungeons keep their labels.
  assert.equal(window.i18n.getDungeonLabel(600072), "Vakron Sky Island (Normal)");
  assert.equal(window.i18n.getDungeonLabel(600004), "Krao Cave (Hard)");
  // Global's Season 2 patch (2026-12-16) renumbered Transcendence: a Global
  // fight from then reads the new stage, one before it (or from Korea and
  // Taiwan, or with no server) the stage it had.
  const after = { at: Date.UTC(2026, 11, 17, 12), server: 1304 };
  const before = { at: Date.UTC(2026, 11, 15, 12), server: 1304 };
  const krtw = { at: Date.UTC(2026, 11, 17, 12), server: 2004 };
  assert.equal(window.i18n.getDungeonLabel(610011, after), "Submerged Life Temple (Stage 1)");
  assert.equal(window.i18n.getDungeonLabel(610013, after), "Submerged Life Temple (Stage 3)");
  assert.equal(window.i18n.getDungeonLabel(610023, after), "Mirror of Scarlet Desire (Stage 3)");
  assert.equal(window.i18n.getDungeonLabel(600055, after), "Deus Research Base (Stage 1)");
  assert.equal(window.i18n.getDungeonLabel(610052, after), "Deus Research Base (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(600065, after), "Shattered Arkanis (Stage 1)");
  assert.equal(window.i18n.getDungeonLabel(610062, after), "Shattered Arkanis (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(610011, before), "Submerged Life Temple (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(610052, before), "Deus Research Base (Stage 4)");
  assert.equal(window.i18n.getDungeonLabel(610011, krtw), "Submerged Life Temple (Stage 2)");
  assert.equal(window.i18n.getDungeonLabel(610011, { at: after.at, server: 0 }), "Submerged Life Temple (Stage 2)");
  assert.equal(window.i18n.getDungeonDifficulty(610012, after).label, "Stage 2");
  // Live: now, on the server of the character playing.
  window.i18n.setCurrentServer(1304);
  assert.equal(window.i18n.getDungeonLabel(610011, { at: after.at }), "Submerged Life Temple (Stage 1)");
  window.i18n.setCurrentServer(0);
});

function settingsI18n({ ready, fetchJson, elements = [] } = {}) {
  const requests = [];
  const attributes = {};
  const storage = new Map();
  const window = { A2_VIEW: 'settings', a2SettingsReady: ready, javaBridge: { getSetting: () => 'ru' } };
  const document = { baseURI: 'http://localhost/', documentElement: { setAttribute: (key, value) => { attributes[key] = value; } }, querySelectorAll: selector => selector === '[data-i18n]' ? elements : [] };
  vm.runInNewContext(source, {
    window, document, URL, TextDecoder,
    localStorage: {
      getItem: key => storage.get(key) ?? null,
      setItem: (key, value) => storage.set(key, value),
      removeItem: key => storage.delete(key),
    },
    fetch: async (url) => {
      const path = new URL(url).pathname;
      requests.push(path);
      const data = fetchJson ? await fetchJson(path) : { settings: { title: path.includes('/ru.') ? 'Настройки' : 'Settings' } };
      return { ok: true, arrayBuffer: async () => new TextEncoder().encode(JSON.stringify(data)).buffer };
    },
  });
  return { window, requests, attributes };
}

test('settings waits for backend preferences and loads only its UI dictionary once', async () => {
  let finish;
  const ready = new Promise(resolve => { finish = resolve; });
  const { window, requests, attributes } = settingsI18n({ ready });
  const init = window.i18n.init();
  await Promise.resolve();
  assert.equal(requests.length, 0);
  finish();
  await init;
  assert.deepEqual(requests, ['/i18n/ui/ru.json']);
  assert.equal(attributes.lang, 'ru');
  assert.equal(window.i18n.t('settings.title'), 'Настройки');
  await window.i18n.setLanguage('ru', { persist: false });
  assert.equal(requests.length, 1, 'same-language setup must not fetch the dictionaries twice');
  await window.i18n.setLanguage('en', { persist: false });
  assert.deepEqual(requests, ['/i18n/ui/ru.json', '/i18n/ui/en.json']);
  assert.equal(window.i18n.t('settings.title'), 'Settings');
});

test('a slow old language response cannot overwrite a newer selection', async () => {
  let finishRussian;
  const { window, attributes } = settingsI18n({ fetchJson: path => path.includes('/ru.')
    ? new Promise(resolve => { finishRussian = resolve; }) : { settings: { title: 'Settings' } } });
  const old = window.i18n.setLanguage('ru', { persist: false });
  await window.i18n.setLanguage('en', { persist: false });
  finishRussian({ settings: { title: 'Настройки' } });
  await old;
  assert.equal(attributes.lang, 'en');
  assert.equal(window.i18n.getLanguage(), 'en');
  assert.equal(window.i18n.t('settings.title'), 'Settings');
});

test('getLanguage reports the requested language while its dictionary loads', async () => {
  let finishEnglish;
  const { window, attributes } = settingsI18n({ fetchJson: path => path.includes('/en.')
    ? new Promise(resolve => { finishEnglish = resolve; }) : { settings: { title: 'Настройки' } } });
  await window.i18n.setLanguage('ru', { persist: false });
  const changes = [];
  window.i18n.onChange(lang => changes.push(lang));
  const pending = window.i18n.setLanguage('en', { persist: false });
  assert.equal(window.i18n.getLanguage(), 'en');
  assert.equal(attributes.lang, 'ru');
  assert.deepEqual(changes, []);
  finishEnglish({ settings: { title: 'Settings' } });
  await pending;
  assert.equal(attributes.lang, 'en');
  assert.equal(window.i18n.t('settings.title'), 'Settings');
  assert.deepEqual(changes, ['en']);
});

test('the latest request wins when switching back before a load finishes', async () => {
  let finishEnglish;
  const { window, requests, attributes } = settingsI18n({ fetchJson: path => path.includes('/en.')
    ? new Promise(resolve => { finishEnglish = resolve; }) : { settings: { title: 'Настройки' } } });
  await window.i18n.setLanguage('ru', { persist: false });
  const changes = [];
  window.i18n.onChange(lang => changes.push(lang));
  const english = window.i18n.setLanguage('en', { persist: false });
  const englishAgain = window.i18n.setLanguage('en', { persist: false });
  assert.equal(requests.filter(path => path.includes('/en.')).length, 1, 'a repeated pending request must share the load');
  await window.i18n.setLanguage('ru', { persist: false });
  assert.equal(window.i18n.getLanguage(), 'ru');
  finishEnglish({ settings: { title: 'Settings' } });
  await Promise.all([english, englishAgain]);
  assert.equal(window.i18n.getLanguage(), 'ru');
  assert.equal(attributes.lang, 'ru');
  assert.equal(window.i18n.t('settings.title'), 'Настройки');
  assert.deepEqual(changes, ['ru']);
});

test('setting the current language again translates newly rendered elements without reloading', async () => {
  const elements = [];
  const { window, requests } = settingsI18n({ elements });
  await window.i18n.setLanguage('ru', { persist: false });
  const changes = [];
  window.i18n.onChange(lang => changes.push(lang));
  const added = { dataset: { i18n: 'settings.title' }, textContent: 'Settings' };
  elements.push(added);
  await window.i18n.setLanguage('ru', { persist: false });
  assert.equal(added.textContent, 'Настройки');
  assert.equal(requests.length, 1);
  assert.deepEqual(changes, ['ru'], 'listeners still hear a repeated call');
});
