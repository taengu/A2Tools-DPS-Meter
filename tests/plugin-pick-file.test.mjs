import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

// a2.pickFile (meter 2.1.33): a plugin frame's own <input type="file"> opened
// nothing in the meter on Windows, so the meter asks with the system's file
// picker and hands the plugin the file's bytes.
const script = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const frameScript = script("../public/src/js/pluginFrame.js");
const sdkScript = script("../src-tauri/src/plugins/a2.js");

async function plugin(answers) {
  const asked = [];
  let receiveInHost;
  let receiveInPlugin;
  const host = {
    __TAURI__: { core: {
      convertFileSrc: () => "a2plugin://localhost/",
      invoke: async (name, args) => {
        if (name === "plugin_hello") return { manifest: { permissions: [] } };
        asked.push([name, args]);
        if (name === "plugin_pick_file") {
          const answer = answers.shift();
          if (answer instanceof Error) throw answer;
          return answer;
        }
        return null;
      },
    } },
    addEventListener: (_, receive) => { receiveInHost = receive; },
    postMessage: (data) => receiveInHost({ source: page, data }),
  };
  const page = {
    parent: host,
    addEventListener: (type, receive) => { if (type === "message") receiveInPlugin = receive; },
    postMessage: (data) => receiveInPlugin({ source: host, data }),
  };
  vm.runInNewContext(frameScript, {
    window: host,
    document: { createElement: () => ({ setAttribute() {}, contentWindow: page }) },
    localStorage: { getItem: () => null },
    setTimeout() {},
  });
  const frame = host.createPluginFrame({ id: "test", stage: { appendChild() {} } });
  await frame.start();
  vm.runInNewContext(sdkScript, {
    window: page, URLSearchParams, location: { search: "" }, atob,
    document: { head: { prepend() {} }, createElement: () => ({}), addEventListener() {} },
  });
  await page.a2.ready();
  return { a2: page.a2, asked };
}

test("a2.pickFile hands the plugin the chosen file's bytes, null when cancelled", async () => {
  const { a2, asked } = await plugin([
    { name: "Drop Alert.mp3", size: 6, data: "Zm9vYmFy" },
    null,
    { name: "album.flac", size: 9_000_000, tooBig: true },
  ]);
  const file = await a2.pickFile({ accept: "audio" });
  assert.equal(file.name, "Drop Alert.mp3");
  assert.equal(file.size, 6);
  assert.deepEqual([...file.bytes], [...Buffer.from("foobar")]);
  assert.equal(await a2.pickFile({ accept: "audio" }), null);
  const big = await a2.pickFile({ accept: "audio" });
  assert.equal(big.tooBig, true);
  assert.equal(big.bytes, undefined);
  assert.deepEqual(asked.map(([name, args]) => [name, args.accept]), [
    ["plugin_pick_file", "audio"], ["plugin_pick_file", "audio"], ["plugin_pick_file", "audio"],
  ]);
});

test("the meter's refusal (a dialog already open) reaches the plugin as an error", async () => {
  const { a2 } = await plugin([new Error("a file dialog is already open")]);
  await assert.rejects(a2.pickFile({ accept: "audio" }), /already open/);
});
