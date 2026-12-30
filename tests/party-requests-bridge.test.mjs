import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const script = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const frameScript = script("../public/src/js/pluginFrame.js");
const sdkScript = script("../src-tauri/src/plugins/a2.js");
const applicant = {
  postId: 42, characterId: "1311674501514855686", class: "sorcerer",
  level: 45, gearScore: 150000, name: "TestMage", serverId: 1313,
  combatPower: 271238, deadline: 1798569540000,
};

async function bridge(permissions) {
  let receiveInHost;
  let receiveInPlugin;
  // Supply the snapshot even to the denied host to exercise the bridge's
  // own permission check independently of the Meter's backend gate.
  const host = {
    __TAURI__: { core: {
      convertFileSrc: () => "a2plugin://localhost/",
      invoke: async () => ({ manifest: { permissions }, partyRequests: [applicant] }),
    } },
    addEventListener: (_, receive) => { receiveInHost = receive; },
    postMessage: (data) => receiveInHost({ source: plugin, data }),
  };
  const plugin = {
    parent: host,
    addEventListener: (type, receive) => { if (type === "message") receiveInPlugin = receive; },
    postMessage: (data) => receiveInPlugin({ source: host, data }),
  };
  vm.runInNewContext(frameScript, {
    window: host,
    document: { createElement: () => ({ setAttribute() {}, contentWindow: plugin }) },
    localStorage: { getItem: () => null },
    setTimeout() {},
  });
  const frame = host.createPluginFrame({ id: "test", stage: { appendChild() {} } });
  await frame.start();
  vm.runInNewContext(sdkScript, {
    window: plugin, URLSearchParams, location: { search: "" },
    document: { head: { prepend() {} }, createElement: () => ({}), addEventListener() {} },
  });
  const snapshots = [];
  plugin.a2.on("partyRequests", (rows) => snapshots.push(structuredClone(rows)));
  await plugin.a2.ready();
  return { frame, snapshots };
}

test("partyRequests permission delivers initial and live snapshots, including a clear", async () => {
  const { frame, snapshots } = await bridge(["events:party-requests"]);
  assert.deepEqual(snapshots, [[applicant]]);
  frame.receive({ event: "partyRequests", data: [{ ...applicant, name: null }] });
  frame.receive({ event: "partyRequests", data: [] });
  assert.deepEqual(snapshots, [[applicant], [{ ...applicant, name: null }], []]);
});

test("party roster permission alone cannot subscribe to partyRequests", async () => {
  const { frame, snapshots } = await bridge(["events:party"]);
  frame.receive({ event: "partyRequests", data: [applicant] });
  assert.deepEqual(snapshots, []);
});
