import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import zlib from "node:zlib";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

// tools/publish-game-data.mjs with a throwaway key, never the update key:
// what it writes is what game_data.rs reads.
test("a game-data publish is signed, complete and leaves the repository alone", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "a2-publish-data-"));
  try {
    const seed = crypto.randomBytes(32);
    fs.writeFileSync(path.join(dir, "key"), seed.toString("hex"));
    const before = fs.readFileSync(path.join(ROOT, "latest-v2.json"));
    const versionBefore = fs.readFileSync(path.join(ROOT, "src/data/data_version.json"));
    const out = path.join(dir, "out");
    const printed = execFileSync(process.execPath, [
      path.join(ROOT, "tools/publish-game-data.mjs"), "--key", path.join(dir, "key"), "--out", out, "--min-meter", "2.1.25",
    ], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
    const serial = Number(printed.match(/SERIAL=(\d+)/)[1]);
    assert.ok(serial > JSON.parse(versionBefore).serial, "above the built-in data");
    assert.deepEqual(fs.readFileSync(path.join(ROOT, "latest-v2.json")), before, "no --bump-repo: the manifest untouched");
    assert.deepEqual(fs.readFileSync(path.join(ROOT, "src/data/data_version.json")), versionBefore);

    const key = crypto.createPrivateKey({
      key: Buffer.concat([Buffer.from("302e020100300506032b657004220420", "hex"), seed]), format: "der", type: "pkcs8",
    });
    const pub = crypto.createPublicKey(key);
    const verify = (file) => crypto.verify(null, fs.readFileSync(file), pub,
      Buffer.from(fs.readFileSync(`${file}.sig`, "utf8").trim(), "hex"));

    const indexFile = path.join(out, "data", String(serial), "index.json");
    assert.ok(verify(indexFile), "the set's index is signed");
    assert.deepEqual(fs.readFileSync(path.join(out, "data/index.json")), fs.readFileSync(indexFile), "the newest is the same");
    const index = JSON.parse(fs.readFileSync(indexFile, "utf8"));
    assert.equal(index.format, 1);
    assert.equal(index.serial, serial);
    assert.equal(index.minMeter, "2.1.25");
    assert.ok(index.files["i18n/npcs/en.json"] && index.files["dot_skill_ids.json"] && index.files["dungeon_bosses.json"]);
    assert.ok(!Object.keys(index.files).some((rel) => rel.startsWith("i18n/ui/")), "no UI text");
    assert.ok(!index.files["data_version.json"]);
    for (const [rel, { sha256, size }] of Object.entries(index.files)) {
      const raw = zlib.gunzipSync(fs.readFileSync(path.join(out, "data/files", `${sha256}.gz`)));
      assert.equal(raw.length, size, rel);
      assert.equal(crypto.createHash("sha256").update(raw).digest("hex"), sha256, rel);
      assert.deepEqual(raw, fs.readFileSync(path.join(ROOT, "src/data", rel)), rel);
    }

    const manifest = path.join(out, "latest-v2.json");
    assert.ok(verify(manifest), "the manifest is signed");
    const published = JSON.parse(fs.readFileSync(manifest, "utf8"));
    const repo = JSON.parse(before);
    assert.equal(published.dataSerial, serial);
    delete published.dataSerial;
    delete repo.dataSerial;
    assert.deepEqual(published, repo, "only dataSerial differs from the repository's manifest");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
