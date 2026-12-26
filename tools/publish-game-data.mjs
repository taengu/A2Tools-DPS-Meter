// Build and sign a game-data set for meters to download between releases
// (src-tauri/src/game_data.rs, meter 2.1.25 on).
//
//   node tools/publish-game-data.mjs [--serial N] [--min-meter 2.1.25]
//        [--key <file>] [--out <dir>] [--bump-repo]
//
// Takes every updatable file of src/data as it is now (the game's tables and
// their names, never the UI text) and writes, under <out> (default
// release-data-<serial>/), what goes on the CDN as is:
//
//   data/files/<sha256>.gz          each file gzipped, named by its text's hash
//   data/<serial>/index.json(.sig)  the set's index, signed
//   data/index.json(.sig)           the same, as the newest set
//   latest-v2.json(.sig)            the repository's manifest with
//                                   "dataSerial": <serial>, signed
//
// The index and the manifest are signed with the update key (default
// ~/.a2tools-update-key, as tools/sign-manifest.mjs): meters check both
// against the key they carry. A key whose public half is not the meters'
// still signs (a throwaway key for a local test, with A2_GAME_DATA_KEY), with
// a warning.
//
// --bump-repo also writes the serial into src/data/data_version.json and
// "dataSerial" into the repository's latest-v2.json, to commit with the data:
// the next release then has this data built in, and a meter takes a
// download only when its serial is higher than its own.
//
// The serial is YYYYMMDDNN: today's, or one more than the last (the built-in
// data's, or the manifest's dataSerial), whichever is higher.
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import zlib from "node:zlib";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DATA = path.join(ROOT, "src", "data");

// As game_data.rs's UPDATABLE_FILES and UPDATABLE_DIRS (a test there checks
// that the two lists agree).
export const UPDATABLE_FILES = [
  "abnormals.json",
  "boss_skills.json",
  "dot_skill_ids.json",
  "dungeon_bosses.json",
  "open_world_maps.json",
  "player_summon_npcs.json",
  "resource_restore_skills.json",
  "servers.json",
  "skill_icons.json",
  "stat_names.json",
];
export const UPDATABLE_DIRS = ["i18n/abnormals/", "i18n/dungeons/", "i18n/npcs/", "i18n/skills/", "i18n/specialities/"];
// The first meter that takes a file added after 2.1.25. A meter refuses a
// whole set that names a file it may not replace, so a set for older meters
// (its --min-meter) leaves the file out: sets 2026122600 and 2026122601
// named boss_skills.json, and meters 2.1.25 to 2.1.30 took neither.
export const FILE_SINCE = { "boss_skills.json": "2.1.31" };

const args = process.argv.slice(2);
const flag = (name) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
};
const usage = () => {
  console.error("usage: node tools/publish-game-data.mjs [--serial N] [--min-meter X] [--key <file>] [--out <dir>] [--bump-repo]");
  process.exit(2);
};
if (args.includes("--help")) usage();

const readJson = (file) => JSON.parse(fs.readFileSync(file, "utf8"));
const sha256 = (bytes) => crypto.createHash("sha256").update(bytes).digest("hex");

// The oldest meter the set is for (game data came with 2.1.25).
const minMeter = flag("--min-meter") || "2.1.25";
if (!/^\d+\.\d+\.\d+$/.test(minMeter)) {
  console.error(`--min-meter ${minMeter}: not a version like 2.1.25`);
  process.exit(1);
}
const atLeast = (version, min) => {
  const [a, b] = [version, min].map((v) => v.split(".").map(Number));
  const i = a.findIndex((n, k) => n !== b[k]);
  return i < 0 || a[i] > b[i];
};

// The files of the set, as game_data.rs takes them: each a meter from
// minMeter on may replace.
const files = [];
for (const rel of UPDATABLE_FILES) {
  if (FILE_SINCE[rel] && !atLeast(minMeter, FILE_SINCE[rel])) {
    console.warn(`${rel} left out: meters before ${FILE_SINCE[rel]} refuse a set naming it (--min-meter ${minMeter})`);
    continue;
  }
  if (fs.existsSync(path.join(DATA, rel))) files.push(rel);
}
for (const dir of UPDATABLE_DIRS) {
  const folder = path.join(DATA, dir);
  if (!fs.existsSync(folder)) continue;
  for (const name of fs.readdirSync(folder).sort()) {
    if (/^[A-Za-z0-9][A-Za-z0-9._-]*\.json$/.test(name) && name.length <= 64) files.push(dir + name);
  }
}

// The serial: higher than the built-in data's and the last published.
const versionFile = path.join(DATA, "data_version.json");
const manifestFile = path.join(ROOT, "latest-v2.json");
const builtIn = readJson(versionFile).serial || 0;
const manifest = readJson(manifestFile);
const last = Math.max(builtIn, manifest.dataSerial || 0);
const now = new Date();
const today = Number(`${now.getFullYear()}${String(now.getMonth() + 1).padStart(2, "0")}${String(now.getDate()).padStart(2, "0")}00`);
const serial = flag("--serial") ? Number(flag("--serial")) : Math.max(today, last + 1);
if (!Number.isSafeInteger(serial) || serial <= last) {
  console.error(`serial ${flag("--serial")} is not above the last one (${last})`);
  process.exit(1);
}

// The key: the update key's 32-byte seed in hex.
const keyPath = flag("--key") ?? path.join(os.homedir(), ".a2tools-update-key");
const seed = Buffer.from(fs.readFileSync(keyPath, "utf8").trim(), "hex");
if (seed.length !== 32) {
  console.error(`${keyPath}: not a 32-byte Ed25519 seed in hex`);
  process.exit(1);
}
const key = crypto.createPrivateKey({
  key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]),
  format: "der",
  type: "pkcs8",
});
const publicHex = crypto.createPublicKey(key).export({ format: "der", type: "spki" }).subarray(-32).toString("hex");
const meterKey = fs.readFileSync(path.join(ROOT, "src-tauri", "src", "update_check.rs"), "utf8")
  .match(/UPDATE_PUBLIC_KEY_HEX: &str = "([0-9a-f]{64})"/)?.[1];
if (publicHex !== meterKey) {
  console.warn(`warning: key ${publicHex.slice(0, 16)}… is not the meters' update key: only a debug build with A2_GAME_DATA_KEY=${publicHex} reads this set`);
}
const sign = (bytes) => {
  const signature = crypto.sign(null, bytes, key);
  if (!crypto.verify(null, bytes, crypto.createPublicKey(key), signature)) throw new Error("signature did not verify");
  return signature.toString("hex") + "\n";
};

// Every file checked as the meter checks it before it is published.
const out = path.resolve(flag("--out") ?? path.join(ROOT, `release-data-${serial}`));
fs.rmSync(path.join(out, "data"), { recursive: true, force: true });
fs.mkdirSync(path.join(out, "data", "files"), { recursive: true });
fs.mkdirSync(path.join(out, "data", String(serial)), { recursive: true });
const entries = {};
let packed = 0;
for (const rel of files) {
  const bytes = fs.readFileSync(path.join(DATA, rel));
  const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  const value = JSON.parse(text);
  if (rel === "dot_skill_ids.json" && !(Array.isArray(value) && value.every(Number.isInteger))) throw new Error(`${rel}: not a list of ids`);
  if (/^i18n\/(skills|abnormals|specialities)\//.test(rel) && Object.values(value).some((v) => typeof v !== "string")) {
    throw new Error(`${rel}: not a table of names`);
  }
  if (typeof value !== "object" || value === null) throw new Error(`${rel}: not a table`);
  const hash = sha256(bytes);
  const gz = zlib.gzipSync(bytes, { level: 9 });
  if (sha256(zlib.gunzipSync(gz)) !== hash) throw new Error(`${rel}: gzip did not round-trip`);
  fs.writeFileSync(path.join(out, "data", "files", `${hash}.gz`), gz);
  entries[rel] = { sha256: hash, size: bytes.length };
  packed += gz.length;
}
const index = Buffer.from(JSON.stringify({ format: 1, serial, minMeter, files: entries }, null, 2) + "\n");
const indexSig = sign(index);
for (const at of [path.join(out, "data", String(serial)), path.join(out, "data")]) {
  fs.writeFileSync(path.join(at, "index.json"), index);
  fs.writeFileSync(path.join(at, "index.json.sig"), indexSig);
}

// The manifest, naming the set; only dataSerial differs from the repository's.
const published = { ...manifest, dataSerial: serial };
const manifestBytes = Buffer.from(JSON.stringify(published, null, 2) + "\n");
fs.writeFileSync(path.join(out, "latest-v2.json"), manifestBytes);
fs.writeFileSync(path.join(out, "latest-v2.json.sig"), sign(manifestBytes));

if (args.includes("--bump-repo")) {
  fs.writeFileSync(versionFile, JSON.stringify({ serial }, null, 2) + "\n");
  fs.writeFileSync(manifestFile, manifestBytes);
  console.log(`src/data/data_version.json and latest-v2.json now say ${serial}: commit them with the data`);
}
console.log(`game data ${serial} (meter ${minMeter || "any"} on): ${files.length} files, ${(packed / 1024 / 1024).toFixed(1)} MB packed, key ${publicHex.slice(0, 16)}…`);
console.log(`OUT=${out}`);
console.log(`SERIAL=${serial}`);
