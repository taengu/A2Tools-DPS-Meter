# Plugins: design

Status: 2026-10-12. Built: developer mode, the plugin window and SDK, decoders, the signed catalog and install/update/remove in Settings, the plugins repo with CI. Not yet: the a2tools.app Plugins section.

## Widget captions in Edit Layout

Plugins with the `widgets` permission can provide a plain-text display name.
Edit Layout shows `PluginName · Display Name` and falls back to `PluginName · widgetId`.
Display names are trimmed, kept on one line, and limited to 80 Unicode characters.

```js
await a2.widgets.open("bar-2", { width: 180, height: 90, displayName: "Raid buffs" });

// Feature-detect live renames when supporting older meter versions.
if (typeof a2.widgets.setDisplayName === "function") {
  await a2.widgets.setDisplayName("bar-2", "Party buffs");
  await a2.widgets.setDisplayName("bar-2", ""); // Restore the widget ID caption.
}
```

The display name is saved for this plugin and widget ID. Opening the widget
without `displayName` preserves it, and `forget(id)` removes it. The live setter
also works for a closed widget and preserves its position, size, and lock state.

## Why

Players want features next to the damage meter: world boss timers, pet soul tracking, other timers. Built into the meter, each one widens what the core has to maintain and review, and the core's job is the damage meter. Plugins let those features exist, from us or from other developers, while the core stays the same size.

One player already had an AI add boss timers to a copy of the meter "in one shot". The demand is real and so is the ease; a documented plugin API turns those private forks into reviewed plugins everyone can use.

## Goals

- Plugins add features without growing the core: the core gains a plugin host, a small API and a Plugins tab, nothing per plugin.
- Only reviewed plugins install from the app, and the app itself enforces that (signatures), not just the menu.
- A plugin can only do what its manifest declares, and the user sees that in plain words before installing.
- Plugins see only the player's own character. Never other players' names or identities.
- Easy to find, read and submit: one public repo, and a Plugins section on a2tools.app.

## Non-goals (for now)

- Native code plugins. A plugin never runs code inside the meter's process, which on Linux holds the packet-capture permission and on Windows may run as administrator.
- Raw packets. Plugins get named numeric fields the meter extracts for them, never packet bytes.
- Network access from plugins.
- Data about other players.

## Overview

```
A2Tools-Plugins repo (GitHub)          a2tools.app/plugins          Meter: Settings → Plugins
  plugins/pet-souls/...   ──merge──▶   catalog built from     ◀──   Browse / Install / Update
  plugins/boss-timers/...   CI signs   plugins/index.json            verifies signature,
                            + publishes  (on the CDN)                 runs plugin in a sandbox
```

## What a plugin is

A folder, shipped as a zip:

```
pet-souls/
  manifest.json      id, name, version, apiVersion, permissions, decoders, ui
  index.html         the plugin's page
  plugin.js          its code
  style.css
  data/pets.json     its own data (pet list, souls per level)
  README.md          shown on the website
  screenshots/
```

`manifest.json`:

```json
{
  "id": "pet-souls",
  "name": "Pet Soul Tracker",
  "version": "1.0.0",
  "apiVersion": 1,
  "author": "…",
  "description": "Souls still needed to raise each pet to level 3.",
  "permissions": ["storage", "notify", "events:character", "decoder:pet-soul-acquired"],
  "decoders": [ … see below … ],
  "ui": { "panel": { "width": 320, "height": 420 } }
}
```

## Runtime: the sandbox

Each plugin runs in a sandboxed iframe inside a host window the meter owns (one small window per plugin panel, like Details):

- The iframe has `sandbox="allow-scripts"` and no `allow-same-origin`: an opaque origin, no access to the host page or its storage. (On Windows the frame does get Tauri's globals; see below for why that gives it nothing.)
- Its files are served by the meter from a `plugin://<id>/` scheme with their own Content-Security-Policy: `default-src 'none'; script-src plugin:; style-src plugin: 'unsafe-inline'; img-src plugin: data:; connect-src 'none'`. No network, no remote scripts.
- It talks to the meter only by `postMessage` to the host page, which checks every request against the manifest's permissions before passing anything to the backend.
- The host window's label is added to the Tauri capabilities so the host can call the backend; the iframe itself never can.

**Tested (2026-10-30, audit H2).** A dev-mode probe plugin tried every way into the app's IPC from its frame. It ran hidden in the dock, as plugins do, and made each call with an allowed command (`plugin_storage_set`) that would have left a file in its data folder:

| | Windows (WebView2 156, meter 2.0.87-dev) | Linux (WebKitGTK, KDE Wayland, meter 2.0.83) |
|---|---|---|
| Tauri's globals in the frame | `__TAURI__`, `__TAURI_INTERNALS__`, `ipc`, `chrome.webview` all there: wry injects its scripts into subframes | none; only WebKit's own `webkit.messageHandlers` |
| `invoke()` through them | never answered (4 s), and no file was written: the backend never got the call | — |
| a message posted straight to the IPC (`chrome.webview` / `webkit.messageHandlers.ipc`) | no effect | no effect (it lacks the invoke key) |
| `fetch` to the IPC's URL | refused (the plugin's CSP) | refused |
| the parent page (`parent.document`, `top.__TAURI__`) | blocked: origin `null` | blocked: sandboxed, no `allow-same-origin` |

On Windows the frame's messages reach `CoreWebView2Frame.WebMessageReceived`, which wry doesn't listen to, so they go nowhere. On Linux the frame lacks the per-run invoke key. Behind both, the backend lets plugin windows, the dock and widgets call only the commands their host pages use (`plugins::allowed_from`). Run again 2026-12-16 on Windows after the Tauri 2.13.1 / wry 0.58 upgrade (WebView2 159): the same results. Run the probe again on a WebView2, WebKitGTK, Tauri or wry upgrade; `tools/escape-probe` is that plugin (load its folder in developer mode; it writes `probe.json` to its plugin data).

## The plugin API (apiVersion 1)

A small `a2` object the plugin loads (`plugin://sdk/a2.js`), wrapping postMessage:

| Call | Permission | What it does |
|---|---|---|
| `a2.on("character", fn)` | `events:character` | Your character: class, level, server, combat power, gear score, Odyle energy and content counts (entries left of Nightmare, Shugo Festival, Invasion, Daily Dungeon, Ascension Trial; Daily Duty taken and done today), the shop's purchase limits and the crafts made (once the shop or crafting window has opened), Kinah gained today and the week's Abyss Points, the Abyss passages' usage time left (with when it was seen), and when any of it changes |
| `a2.on("stats", fn)` | `events:stats` | Your character's stats at login and on each change: `{ entity, stats: { [EStat id]: value }, cooldownReduction }` (percent); yours only |
| `a2.on("party", fn)` | `events:party` | Your party members whose HP the game sends: `[{ id, name, class }]`, the id as party HP records name it (meter 2.1.18). Names only to a reviewed plugin (from the signed catalog); one loaded from a folder gets ids and classes with every name null. Names also reach a plugin through `events:kda` (players you kill or help kill) and `events:target` (whom you select), for folder plugins too; each sits behind its own permission, which Settings names in plain words |
| `a2.on("ready", fn)` | `events:ready` | Your party's Ready marks, counts only (meter 2.1.23): `{ party, dungeon, leader, ready, others, othersReady }`, `others` the members besides you and the leader (who has no Ready of their own), `null` outside a party; at start and as it changes. No names or ids: a plugin can tell everyone is ready, not who (#221). Read from the roster's member flags and the game's Ready marks (`16 97` another member's, `15 97` yours) |
| `a2.on("target", fn)` | `events:target` | What you selected (meter 2.1.25 on): for a player, name, class, level, gear score, combat power, legion, server, Abyss rank and side; `entityId` null once it left the world. Clearing the target sends nothing |
| `a2.on("encounterBoss", fn)` | `events:encounter-boss` | The boss the meter is fighting, read only (meter 2.1.31 on, #233): `{ encounterId, entityId, npcCode, currentHp, maxHp, hpPercent, staggerPercent, staggerBroken, at }`, at start and on each change; `null` on a map load, a reset, its death or with no boss. `encounterId` is new for each boss spawn, a reused entity id included. HP and stagger are null until the game sends them (`maxHp` only from the spawn); only what the game shows, no predictions |
| `a2.on("kda", fn)` | `events:kda` | You killed a player (`kill`), helped kill one (`assist`: you hit them in the 15 s before) or a player killed you (`death`); the time and the kind only, no names |
| `a2.on("zone", fn)` | `events:zone` | Zone/dungeon entered (dungeon id, difficulty) |
| `a2.on("fight", fn)` | `events:fight` | Boss fight started/ended: boss code, duration, your damage |
| `a2.on("decoded:<name>", fn)` | `decoder:<name>` | Fields from one of the plugin's decoders (below) |
| `a2.storage.get/set(key, value)` | `storage` | The plugin's own JSON store, per character, 1 MB cap |
| `a2.notify(text, {sound})` | `notify` | A toast in the meter (and a sound if the user allows) |
| `a2.now()` | none | Server-aligned time, for timers |
| `a2.on("language", fn)` | none | The meter's language code, at start and whenever the user changes it |
| `a2.watchFps(on)`, `a2.on("fps", fn)` | `fps` | The game's frame rate about every second, `{ fps, state }` (meter 2.0.78; Windows, counted from DXGI's Present events while the meter runs as administrator) |
| `a2.fpsAdmin()` | `fps` | Ask the player to restart the meter as administrator (the meter's prompt, then Windows'); it stays so until turned off in Settings |

Everything is asynchronous; nothing blocks the meter. A plugin that floods messages is rate-limited and then paused.

### Party applications (#241)

Subscribe with `a2.on("partyRequests", fn)` and declare `events:party-requests`.
The event supplies a full snapshot of applications observed by the Meter at startup
and whenever the pending state changes. An empty array clears the panel. Each row
has `postId`, `characterId` (a decimal string), `class` (the existing SDK class
key or null), `level`, `gearScore`, `name`, `serverId`, `combatPower`, and
`deadline` (Unix epoch milliseconds). Folder plugins receive null names. Names
are available only to permitted plugins from the reviewed signed catalog.
The Meter keeps pending requests in memory. A Meter started mid-listing may
only see subsequent applications.

Protocol offsets include the opcode and exclude the framing length. Integers
are little-endian.

- `07 97` carries a post ID (u32 at 2), applicant character ID (u64 at 6),
  class, level and gear score (u32 at 14, 18 and 22), and a byte-length-prefixed
  UTF-8 name starting at 26. The tail after the name has a server ID (u16 at 0),
  a reserved zero u32, Combat Power (u32 at 6), another reserved zero u32,
  a flag observed as 1, and the absolute deadline (u64 at 15).
- `25 97` withdraws the applicant identified by the u64 at offset 2.
  The existing `0B 97` party join parser identifies an accepted applicant by
  the same u64 at offset 4.
- `09 97` carries no applicant identity and occurs for both acceptance and
  rejection. A manually rejected request may stay visible until its deadline.
- A new post ID, confirmed party departure or session reset clears the queue.
  Regular roster updates preserve it. Immediate recruitment-close detection
  remains unverified.

## Decoders: game data without raw packets

A plugin that needs game data describes the packets and fields it wants. The meter runs the decoder; the plugin only ever receives the extracted numbers.

```json
"decoders": [{
  "name": "pet-soul-acquired",
  "opcode": "?? ??",
  "self": "player",
  "fields": [
    { "name": "player", "type": "varint" },
    { "name": "petId",  "type": "u32" },
    { "name": "count",  "type": "u16" }
  ]
}]
```

- The meter hooks every decoded game frame at the single point all frames already pass through (`StreamProcessor::parse_perfect_packet`), compares the opcode, and reads the fields in order (`u8`, `u16`, `u32`, `u64`, `i32`, `varint`, `skip:N`).
- Numbers only. No string fields exist, so no names can ever be extracted.
- `self` is required: it names the entity field, and the meter drops the event unless that entity is the local player (`DataStorage::local_player_id`). This is what enforces "your own character only".
- `npc` and `party` (meter 2.1.25) name an entity field the same way: the event goes on only when that entity is a monster, a boss or an add (`DataStorage::is_monster`), or you or a party member (`is_party_or_self`); with both, either will do. A decoder that reads everyone's casts or buffs to find a boss's should set them: in an Abyss crowd Boss Telegraph was sent about 6,000 events a second, ~90% of them other players' and summons', and the meter went past 4.9 GB (2026-12-14). Meters before 2.1.25 ignore both keys and send everything.
- Events reach a plugin as they are read, with `at` (unix ms) in their meta. A plugin with `events:character` gets them half a second later instead, stamped with the character: at login the game sends some data (the pet list) just before the record saying who is playing. A decoder with `"immediate": true` skips that wait, for records that never come at login (a soul picked up); it still never overtakes an earlier event of its plugin that is waiting. Meters before this ignore the key.
- At most 16 fields; events per second capped.
- v1 covers whole frames only. Records embedded mid-frame (the meter's own `scan_records`) are a later extension if a plugin needs them.

Reviewers see in the manifest exactly which packet and fields a plugin reads, and the website shows it in plain words.

For pet souls, the opcode and field layout still have to be found in a capture (open question 3).

## Storage

`app_data/plugins/<id>/` holds the installed bundle and `data/<character-key>.json`. Uninstall offers to keep or delete the data. Plugins never see each other's data.

## Distribution and review

**The plugins repo (`taengu/A2Tools-Plugins`, private for now, public later):** one folder per plugin under `plugins/`, plus `CONTRIBUTING.md` (how to build and submit) and the author docs.

**Submitting:** a pull request adding or updating a plugin folder. CI checks it automatically:
- manifest schema valid, `apiVersion` supported, version bumped on update;
- permissions and decoders well formed; no strings in decoders; `self` present;
- bundle size limit; no remote URLs in code; no minified or obfuscated code (reviewability);
- a README and at least one screenshot.

**Approval:** your review and merge. A review checklist lives in the repo (permissions match the purpose, decoders read only what they say, no attempts to escape the sandbox, data stays local).

**Publishing (built):** on merge, `publish.yml` runs `tools/build_catalog.py`, which checks every plugin and writes `index.json` (format 1: id, name, version, apiVersion, description, author, permissions, source, and each file's SHA-256). It signs the index with the Ed25519 key in the `PLUGIN_SIGNING_KEY` secret (`index.json.sig`, hex) and uploads `plugins/<id>/<version>/<file>`, then the signature and index, to `cdn.a2tools.app/plugins/`. A published version is immutable: the workflow fails if a file changed under an existing version.

**The meter's check (built, `src-tauri/src/plugins/catalog.rs`):** it embeds the public key, verifies `index.json`'s signature, and installs a plugin only if every file's SHA-256 matches the signed index, staging the files and swapping the folder in only when all of them match. A plugin from anywhere else will not install. (Today's app updater checks a hash from the manifest but has no signature; the same key could later sign `latest-v2.json` too.)

**Authors without GitHub:** not supported at first; they can send files for you to add if it comes up.

## In the meter: Settings → Plugins

- **Browse**: the catalog from the signed index, with name, description, author, and an install button.
- **Install**: a dialog listing what the plugin can do, in plain words ("Read your pet soul pickups", "Show notifications", "Save its own data"), then Install / Cancel.
- **Installed**: enable/disable, open its panel, update when a newer approved version exists (shown with any new permissions, which need agreeing to again), remove.
- **Developer mode** (Advanced): "Load plugin folder…" runs a local, unsigned plugin for authors to build and test, always with an "Unreviewed plugin" banner. Off by default.

## Website: a2tools.app/plugins

Built from the same signed `index.json`, so the site and the app never disagree:

- a list with search and categories (Timers, Tracking, Tools);
- a page per plugin: screenshots, description, author, version and changelog, "What it can access" in plain words, "View source on GitHub", and "Install: Settings → Plugins in the meter" (optionally an `a2tools://plugins/<id>` link that opens the meter on it);
- "Make a plugin": the author docs and how to submit.

No uploads or review UI on the site: GitHub does that part.

## The private offline build

Recommendation: no plugin host at all in the offline build (it is behind the `online` feature), keeping that build's promise simple. Open question 2.

## Example plugins

**World boss timers.** Needs only `a2.now()`, `notify`, `storage` (which bosses to watch) and `events:character` (server region). The schedules ship in the plugin's own data, so no decoder at all, unless boss spawns can be read from game packets, which would be a later version with a decoder.

**Pet soul tracker.** `decoder:pet-soul-acquired` for pickups, `storage` for counts per character, its own `data/pets.json` for souls per level, and a one-time "enter what you already have" screen unless a login packet lists current souls (open question 3).

## Phases

1. **Host and API, locally.** Sandbox host window, `a2` SDK, core events, storage, notify, decoders, developer mode. Prove it with the boss timer and pet soul plugins loaded from folders.
2. **Distribution.** The plugins repo with CI checks, signing and publishing; the Plugins tab with browse, install, update and remove.
3. **Website.** The a2tools.app Plugins section from `index.json`.

## Open questions

1. Confirm the sandbox holds on WebView2 and WebKitGTK: no IPC from a sandboxed child frame.
2. Offline build: no plugins (recommended), or locally installed signed plugins?
3. Pet souls: which packets carry soul drops, pickups and current counts? Needs a capture made while picking up souls and while logging in.
4. Plugin panels: their own small windows (like Details), or docked into the main meter window? Windows are simpler and isolate better.
5. Who else can approve: just you, or named reviewers with merge rights on the plugins repo?

## Temporary widget previews

With the existing `widgets` permission, a plugin page can call `a2.widgets.preview(name, { data })` from a player-initiated button click. The host asks for confirmation. On Windows it can show a click-through, non-activating preview at the widget's saved position and size for up to five seconds, even with AION2 closed. A preview changes neither the live widget nor its saved geometry. Starting another preview replaces the first.

The result has a `status` of `started`, `cancelled`, `unavailable`, or `already-visible`. A started result includes `id` and `expiresAt` (epoch milliseconds). Listen for `widget-preview-ended` with that ID to stop any associated audio. The event can arrive before the result. The preview widget receives `widget-preview-start` with `{ at }` (epoch milliseconds), followed by the optional sample through its `widget` event. While a confirmation is open, another plugin in the same dock receives `cancelled` for a concurrent preview request.

Linux returns `unavailable` without prompting or opening a preview. Older Meter builds may lack the method entirely. Feature-detect it and keep the sample in the plugin page when a native preview is unavailable.

Windows native QA covered floating and docked settings, saved geometry, click-through and focus, confirmation cancellation, replacement and expiry, cleanup on hide, disable and reload, and preservation of the regular widget and saved settings. Linux native preview is unsupported.
