import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = readFileSync(new URL("../public/src/js/skillIcons.js", import.meta.url), "utf8");
const iconMap = readFileSync(new URL("../src/data/skill_icons.json", import.meta.url), "utf8");
const skill = { code: "18770000", job: "Chanter" };
const tick = () => new Promise((resolve) => setImmediate(resolve));

function setup(fetch) {
  const logs = [];
  const window = { javaBridge: { readResource: () => iconMap, logToDebug: (message) => logs.push(message) } };
  vm.runInNewContext(source, { window, fetch, console: { debug() {} }, Blob, Uint8Array, atob, btoa, URL: { createObjectURL: () => "blob:icon" } });
  return { icons: window.skillIcons, logs };
}

function image() {
  return { dataset: {}, style: {}, classList: { remove() {} }, getAttribute(name) { return this[name]; } };
}

test("Chanter 1877 uses the game-data passive icon rather than guessing 077", () => {
  const { icons } = setup();
  // Our own copy first (a2tools.app), the game's CDN after it.
  const [own, game] = icons.getIconCandidates(skill);
  assert.equal(own, "https://a2tools.app/icons/game/ICON_CH_SKILL_Passive_007.png");
  assert.equal(game, "https://assets.playnccdn.com/static-aion2-gamedata/resources/ICON_CH_SKILL_Passive_007.png");
});

for (const status of [404, 410]) {
  test(`${status} skips direct retries across concurrent images and redraws`, async () => {
    let requests = 0;
    const { icons, logs } = setup(async () => { requests += 1; return { ok: false, status }; });
    const images = Array.from({ length: 4 }, image);
    images.forEach((img) => icons.applyIconToImage(img, skill));
    await tick();
    assert.equal(requests, 1);
    // Our copy (a2tools.app) is gone: the game's CDN copy instead.
    images.forEach((img) => assert.match(img.src, /^https:\/\/assets\.playnccdn\.com\//));
    const redrawn = image();
    icons.applyIconToImage(redrawn, skill);
    await tick();
    // Asked once, gone too: the wand, and neither host asked again.
    assert.match(redrawn.src, /^data:image\/svg/);
    assert.equal(requests, 2);
    const again = image();
    icons.applyIconToImage(again, skill);
    await tick();
    assert.match(again.src, /^data:image\/svg/);
    assert.equal(requests, 2);
  });
}

test("CORS failure still tries a direct image, but repeated image errors are cached", async () => {
  let requests = 0;
  const { icons, logs } = setup(async () => { requests += 1; throw new TypeError("Failed to fetch"); });
  const images = Array.from({ length: 4 }, image);
  images.forEach((img) => icons.applyIconToImage(img, skill));
  await tick();
  images.forEach((img) => assert.match(img.src, /^https:/));
  assert.equal(logs.length, 0);
  images.forEach((img) => icons.handleImgError(img));
  assert.equal(logs.length, 1);
  assert.match(logs[0], /could not load/);
  // Our copy failed as an image: the game's CDN copy next, tried the same way.
  const redrawn = image();
  icons.applyIconToImage(redrawn, skill);
  await tick();
  assert.match(redrawn.src, /^https:\/\/assets\.playnccdn\.com\//);
  assert.equal(requests, 2);
});

test("successful downloads are shared and an old response cannot replace a new skill", async () => {
  let complete;
  let requests = 0;
  const { icons } = setup(() => { requests += 1; return new Promise((resolve) => { complete = resolve; }); });
  const first = image();
  const second = image();
  icons.applyIconToImage(first, skill);
  icons.applyIconToImage(second, skill);
  await tick();
  icons.applyIconToImage(first, { code: "" });
  const replacement = first.src;
  complete({ ok: true, blob: async () => new Blob(["png"]) });
  await tick();
  assert.equal(first.src, replacement);
  assert.equal(second.src, "blob:icon");
  assert.equal(requests, 1);
  const third = image();
  icons.applyIconToImage(third, skill);
  assert.equal(third.src, "blob:icon");
});
