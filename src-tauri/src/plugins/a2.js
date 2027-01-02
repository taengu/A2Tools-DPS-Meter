// The plugin API (apiVersion 1), loaded by a plugin's page from /_sdk/a2.js.
// A plugin runs in a sandboxed frame: everything goes to the host page as a
// message, and the host passes on only what the manifest's permissions allow.
//
//   a2.on("decoded:pet-list", (data, { character }) => ...)
//                                              one of the plugin's decoders. Each event arrives once,
//                                              in order, even those from while the window was closed
//                                              (since the meter started); `character` is who was
//                                              playing (with events:character), else null; `at` is
//                                              when the meter read it (unix ms), or null on meters
//                                              that don't say
//   a2.on("character", (c) => ...)             your character (name, serverId, class, level), at start and
//                                              whenever it changes (meter 2.0.65 on); meter 2.0.78 on
//                                              also combatPower, gearScore, odyleEnergy ({ basic,
//                                              charged }) and contentCounts ({ "<entry id>": [first,
//                                              second] }: 1 Shugo keys, 4 Nightmare, 8 Invasion,
//                                              101 Daily Dungeon, 60000001 Odyle energy (as in
//                                              odyleEnergy), 80000001 Ascension Trial; 0 Daily Duty
//                                              today [completed, taken]; other ids may change meaning
//                                              or go: don't rely on them), each null until the game has
//                                              said. A meter started mid-session has only the counts
//                                              that changed since, until the next login or server
//                                              transfer. Also shopLimits ({ "<item id>": [bought, next
//                                              reset ms] }: 100134 Buy Odyle Energy, 100135 Buy Rift
//                                              Stones; [0, null] once its reset has passed, until the
//                                              shop opens again) once the shop has opened, crafts ({
//                                              "<recipe id>": made }: 32070001 Odyle Energy
//                                              server-wide, 32070002 per character) once the crafting
//                                              window has opened, kinahToday (Kinah gained today) and
//                                              abyssPoints ([this week, the week's limit]) from login,
//                                              0 once the daily reset (07:00 UTC) or the weekly
//                                              (Wednesday) has passed, and contentTimes ({ "<entry
//                                              id>": [time, seen at ms] }: 10000001-10000003 the Abyss
//                                              passages' usage time left (ms), gone once used; the time
//                                              as the game last sent it). Meter 2.0.96 on also
//                                              cooldownReduction: the stat page's cooldown reduction in
//                                              percent (4.3 for -4.3%), null until the game sent your stats
//                                              Meter 2.1.7 on: contentAdded ({ "<entry id>": ms }: the
//                                              time items such as a Rift Stone added to a time entry,
//                                              apart from its basic time; 3, 9, 13 the Lower, Middle and
//                                              Outer Abyss), and with the "events:inventory" permission
//                                              inventory: the bag's and personal warehouse's stacks,
//                                              [{ item, count, place: "bag" | "warehouse", expires }]
//                                              (meter 2.1.12 on, also the Server Storage's: place
//                                              "server", shared by the server's characters, so the same
//                                              stacks come with each of them)
//                                              (expires unix ms, or null for an item that doesn't end),
//                                              from each login and each change since; null until a login
//                                              Meter 2.1.9 on: membershipEnds, when the account's
//                                              membership ends (unix ms; 0 none; null until a login):
//                                              before it the caps are 840 Odyle energy and 21 Shugo keys,
//                                              after it 560 and 12
//   a2.on("bossMap", ({ map, bosses }) => ...) a map the player just opened, its field bosses as
//                                              a2.bossTimers gives them (permission
//                                              "feed:boss-timers", meter 2.0.65 on)
//   a2.on("deathRecap", (r) => ...)            a player killed you (permission "events:death-recap", meter
//                                              2.0.81 on): r = { at, killer: { name, serverId, legion,
//                                              class ("gladiator", ...), level, gearScore, combatPower,
//                                              abyssGrade (meter 2.1.0 on: the Abyss rank, 1 Supreme
//                                              Commander, 2 Commander, 3 Marshal, 4 General, 5-9 5-Star to
//                                              1-Star Officer, 10-18 First- to Ninth-Class Soldier, 19 Trainee) },
//                                              damage, hits, durationMs, dps, skills: [{ id, name, damage,
//                                              hits }], assists: [{ name, legion, serverId, class, level, gearScore,
//                                              combatPower, abyssGrade, damage, hits }] (the others who damaged you
//                                              in the fight, your party never) }, null where the game
//                                              did not say. Once each, kept like a decoder's events
//   a2.on("lootRoll", (e) => ...)              Dice Roll loot (permission "events:loot-rolls", meter
//                                              2.0.88 on), each as the game says it, with `at` (unix ms):
//                                              { type: "open", rollId, itemId, count, endsAt } an item is
//                                              up for a roll until endsAt (unix ms); { type: "mine", rollId,
//                                              roll } your roll (no item: match by rollId); { type: "roll",
//                                              itemId, player: { name, serverId }, roll } another's roll
//                                              (no rollId: match by itemId); { type: "pass", rollId, itemId,
//                                              player } a player passed; { type: "won", rollId, itemId,
//                                              player } who won it. The highest roll wins. A roll can
//                                              come before its "open" or without one. Once each, kept
//                                              like a decoder's events
//   a2.on("loot", (e) => ...)                 your loot (permission "events:loot", meter 2.0.98 on), once
//                                              each, kept like a decoder's events. e = { kind: "items", at,
//                                              items: [{ item (Item id), total (the stack after), change
//                                              ("new" | "changed" | "removed"), gained (how many, when
//                                              known, else null) }], atPlace } for items you pick up, are
//                                              given or use up; or { kind: "gather", at, gather, atPlace },
//                                              gather = { type: "started", node, n } | { type: "refused",
//                                              node } | { type: "done", node, status (0 base quality, 1
//                                              upgraded: a Fresh item or Mela x3, 2 failed; meter 2.1.0,
//                                              older meters send base results only), item, count, bonus
//                                              (extra copies), extraItem, extraCount (the random add-on, 0
//                                              when none) }; or { kind: "drops", at, drops: [{ source (the entity
//                                              it fell from), mob (its NPC code, when known), item, count,
//                                              owner ("you" | "party" | "other": in a party each member gets
//                                              drops of their own) }], atPlace }; or { kind: "kill", at,
//                                              entity, mob, byYou, byParty, atPlace } for a monster that
//                                              died in sight. atPlace = { map, dungeon, content, contentState }:
//                                              the map, the dungeon (0: none) and the timed content the
//                                              game last stated (00 61: 1 entered, 2 running, 3 cleared)
//   a2.on("blackMarket", (m) => ...)           the Black Cloud Merchants' stock, each time a tab of the
//                                              shop is opened (permission "events:black-market", meter
//                                              2.0.93 on): m = { at, kind, refreshAt (unix ms, when the
//                                              stock changes next), goods: [{ goodsId (RandomShopGoods id),
//                                              itemId, count, tier (discount: 0 10%, 1 20%, 2 30%, 3 50%),
//                                              currency, originalPrice, price, soldOut (meter 2.0.95 on: this character bought it
//                                              from this stock) }] }. Kept like a decoder's
//                                              events
//   a2.on("kda", ({ kind }) => ...)           you killed a player ("kill"), helped kill one ("assist") or
//                                              a player killed you ("death"), once each, kept like a
//                                              decoder's events; the event's `at` (unix ms) says when
//                                              and `seq` (from 1) numbers it, two in the same ms differ by it
//                                              (permission "events:kda", meter 2.0.94 on). A kill or assist
//                                              has `victim`: { name, serverId, class, level, legion, abyssGrade
//                                              (2.1.0 on, as deathRecap's) }, null where not known. Also
//                                              "points" with `amount`: Abyss Points just gained, and
//                                              "zone" with `abyss` true/false: the Abyss entered or
//                                              left (the first map load of a meter started there too).
//                                              Meter 2.1.32 on: `map`, the Abyss map entered (20 Lower,
//                                              22 Middle, 23 Outer Reshanta: usage time tickets 3, 9
//                                              and 13 of contentTimes), told again on moving between
//                                              them; Outer Reshanta counts as the Abyss from 2.1.32.
//   a2.on("combatEvent", ({ kind }) => ...)   a hit on you that you blocked ("block", a shield block
//                                              or perfect block) or that missed you ("evade"), as it
//                                              comes (permission "events:character", meter 2.1.27 on):
//                                              the game shortens some skills' cooldowns on these
//   a2.on("skillCharges", (c) => ...)        one of your skills with charges used, as the game counts
//                                              them (permission "events:character", meter 2.1.30 on):
//                                              c = { skill, charges (left after this use), nextMs (until
//                                              the next is back), at }
//   a2.on("encounterBoss", (boss) => ...)      the boss the meter is fighting, read only (permission
//                                              "events:encounter-boss", meter 2.1.31 on): the latest on start,
//                                              then each change. null on a map load, a reset, once it dies, or
//                                              when the meter is on no boss. boss = { encounterId, entityId,
//                                              npcCode, currentHp, maxHp, hpPercent, staggerPercent,
//                                              staggerBroken, staggerLocked, at }. encounterId is new for each boss spawn (a
//                                              boss at a reused entityId too); HP fields are null until the game
//                                              sends them, maxHp from the boss's spawn only, hpPercent null
//                                              unless both are known; staggerPercent how far the gauge is worn
//                                              down (0 to 100), staggerBroken whether it is broken and
//                                              staggerLocked whether it is locked (the boss can't be staggered
//                                              for now: the gauge takes nothing; meter 2.1.33 on, undefined
//                                              before), null with no gauge reading since the last reset; at the
//                                              time of the change (Unix ms)
//   a2.on("target", (t) => ...)               what you selected, as you select it (permission "events:target",
//                                              meter 2.1.25 on): t = { entityId, player, name, class, level,
//                                              gearScore, combatPower, legion, serverId, abyssGrade, side
//                                              ("ally" / "enemy", null unknown) }, the player fields null for
//                                              a monster; entityId null when it left the world or you cleared
//                                              your target (meter 2.1.31 on; before, it stood until the next).
//   a2.on("stats", (s) => ...)                 your character's stats, at login and each time one changes
//                                              (permission "events:stats", meter 2.0.96 on): s = { entity,
//                                              stats: { [EStat id]: value }, cooldownReduction (percent: 4.3
//                                              for a sheet showing -4.3%) }. Percent stats are in hundredths
//                                              (CoolTimeDecrease 215, CoolTimeIncrease 385 negative when it
//                                              shortens cooldowns). The latest is kept for a window opened later
//   a2.on("game", ({ running }) => ...)        whether AION2 is open, at start and on change
//                                              (meter 2.0.65 on)
//   a2.on("gameMenu", ({ open }) => ...)       a game menu open (true) or not (false), null while not
//                                              known (the game not in front, or Alt held for a free
//                                              cursor); at start and on change, after 250 ms steady
//                                              (meter 2.1.12 on). Read from the game's mouse cursor, so
//                                              typing in chat counts as a menu too. No permission; heard
//                                              whatever the meter's "Hide overlays for game menus" says
//   a2.on("hp", ({ hp, max }) => ...)         your HP and its maximum, at start and as they change
//   a2.on("party", (members) => ...)          (permission "events:party", meter 2.1.18 on) your party:
//                                              [{ id, name, class }], id as the "1b 92" HP packet's
//                                              member, class "cleric"/"elementalist"/…, null where not
//                                              known yet; at start and as it changes
//   a2.on("partyRequests", (rows) => ...)    (permission "events:party-requests", meter 2.1.33 on):
//                                              pending applications at start and as they change, each
//                                              { postId, characterId, class, level, gearScore, name,
//                                                serverId, combatPower, deadline }. characterId is a
//                                              decimal string, class may be null, and names are null
//                                              for folder plugins. deadline is server time in Unix
//                                              milliseconds: compare it with a2.now().
//   a2.on("ready", (r) => ...)                (permission "events:ready", meter 2.1.23 on) your party's
//                                              Ready marks, counts only: { party, dungeon, leader, ready,
//                                              others, othersReady }. party: the roster's key (one party);
//                                              dungeon: what it is formed for, or null; leader: you lead
//                                              it; ready: you are marked Ready; others: the members
//                                              besides you and the leader (who has no Ready of their
//                                              own), othersReady how many of them are. null outside a
//                                              party. At start and as it changes: everyone else is
//                                              ready when others > 0 && othersReady === others
//                                              (permission "events:character", meter 2.1.13 on); each
//                                              null until the game has sent it (the maximum comes at
//                                              login and when it changes)
//   a2.on("second", (ms) => ...)               about every second, the meter's time in ms (meter 2.1.13 on).
//                                              A page's own timers can stop while the web engine thinks it
//                                              hidden (a docked plugin on Linux): a clock driven by this
//                                              keeps going. No permission
//   a2.on("ping",({ ms, jitter }) => ...)     the ping to the game server in ms (null while not known),
//                                              at start and at each reading, about every 10 s (meter 2.0.73 on);
//                                              jitter: the mean change between recent readings in ms, to 0.1
//                                              (null until three readings; meter 2.0.99 on)
//   a2.on("supplyBoards", ({ boards }) => ...)  the Supply Requests boards as the game sends them at
//                                              login (meter 2.0.99 on): [{ tab (1 Emergency, 2 Weekly,
//                                              3 Craft, 4 Boss), start, end (ms), requests: [SupplyRequest ids] }];
//                                              the server's boards, not your progress on them
//   a2.on("pairings", ({ server, abyss, rift, from }) => ...)  your character's server's opponents in
//                                              the Abyss and the Spacetime Rift (server ids), from the list
//                                              a2tools.app keeps of NC's Server Matchmaking notices; at start once
//                                              known and when the list or your server changes (meter 2.0.99 on)
//   a2.on("abyssPairing", ({ kind, servers }) => ...)  the servers sharing your Abyss, at start once
//                                              known and on change (meter 2.0.99 on): servers [{ server, side }],
//                                              yours among them on side 1 or 2 (the same faction can be on both);
//                                              not the Spacetime Rift's opponent. kind: two bytes not yet understood
//   a2.on("language", (code) => ...)           the meter's language ("en", "ko", "zh-Hans", ...), at start and on change
//   a2.on("theme", ({ bg, panel, accent }) => ...)  the Settings colours (#rrggbb each), at start and on change
//                                              (meter 2.0.76 on). The page has them as CSS too: var(--a2-accent),
//                                              var(--a2-bg), var(--a2-panel); and selects, checkboxes, radios,
//                                              sliders and scrollbars are styled to match unless the plugin styles them itself
//   a2.on("compact", (on) => ...)              the window's fold button: show only the essentials
//   a2.on("visible", (shown) => ...)          whether the plugin's page is on view, at start and on change
//                                              (meter 2.0.77 on): its window shown, or in the dock, the dock shown,
//                                              its tab the open one (or stacked) and the dock not folded (2.1.0 on).
//                                              The page keeps running either way; widgets stay up
//   a2.on("clock", ({ offset, known }) => ...)  how far the PC's clock is from real time (meter 2.1.4
//                                              on): offset = real minus local in ms, from the CDN's clock
//                                              as the meter reads the boss timer feed (a2.bossTimers), and
//                                              following the PC's clock when it changes; told at start and
//                                              when it moves more than 250 ms. known: false until the
//                                              feed has been read (offset 0 then). No permission.
//   a2.clockOffset()                           that offset now (0 until known, and on older meters)
//   a2.now()                                   Date.now() corrected to real time: use it for anything
//                                              compared with the game server's times (a boss's next
//                                              spawn, a schedule); keep Date.now() for elapsed time.
//                                              Older meters: (a2.now?.() ?? Date.now())
//   a2.on("layout", ({ editing }) => ...)      the player arranging the meter and every widget at once
//                                              (Settings, Edit layout; meter 2.1.0 on), at start while on and
//                                              on change. Every widget is unlocked and outlined meanwhile; a
//                                              widget that shows only on an alert can open a stand-in to place
//   a2.on("hotkey", ({ id }) => ...)           one of the plugin's global hotkeys was pressed, anywhere,
//                                              even with the game in front (permission "hotkeys", meter
//                                              2.1.10 on). Whether or not the page is on view; not kept for
//                                              a window opened later. The plugin declares them in its
//                                              manifest, so Settings → Keybinds lists them (Plugins) while
//                                              its page is closed:
//                                                "hotkeys": [{ "id": "next-preset", "label": "Next preset",
//                                                              "default": "" }]
//                                              id: lowercase letters, digits and '-', at most 8 hotkeys;
//                                              label: text, or by language as changes.json notes are
//                                              ({ "en": "Next preset", "ko": "..." }, en required), up to 60
//                                              characters; default: a key as Settings writes it
//                                              ("Ctrl+Alt+N", "F9"; 1 to 3 keys) or "" for none (best: let
//                                              the player pick). The player sets or clears each; the meter's
//                                              own keybinds win a key both use, then the plugin first by id,
//                                              and the other shows as taken. Keybinds turned off in Settings
//                                              turn these off too. Older meters ignore "hotkeys", so a
//                                              plugin works without them there. On Linux the desktop's
//                                              shortcuts portal registers them as the meter's own (KDE and
//                                              GNOME may ask to approve, Hyprland binds them for the
//                                              session), filed as "plugin.<plugin id>.<hotkey id>"
////
// Keep the page's background transparent: the window paints the panel at the
// opacity the user picks.
//   await a2.storage.get("state")              the plugin's own saved data
//   await a2.storage.set("state", value)
//   a2.log("what happened")                    a line in the meter's debug log, which the player's
//                                              log reports send (meter 2.1.18 on; no permission):
//                                              one line, at most 300 characters, 30 a minute
//                                              (older meters lack it: call a2.log?.(...))
//   a2.notify("Text")                          a short message in the plugin's window
//   await a2.pickFile({ accept: "audio" })     the system's file picker, above the plugin's window, for
//                                              one sound file the player chooses (meter 2.1.33 on; no
//                                              permission; only while the window is on screen, one
//                                              dialog at a time): null when cancelled, else { name, size,
//                                              bytes } (a Uint8Array), or { name, size, tooBig: true }
//                                              past 4 MB. A frame's own <input type="file"> opens nothing
//                                              in the meter on Windows: older meters lack this, so check
//                                              for a2.pickFile first.
//   await a2.characterSheets()                 each character the meter has seen: [{ key, name, serverId,
//                                              class, level, combatPower, gearScore, stats (by EStat id),
//                                              statsAt, genus, genusAt, seenAt, code }], kept across
//                                              restarts; code is the character code ("A2TOOLS_CHAR_V1:...")
//                                              sites such as aion2lab.dev read. Genus comes when the
//                                              player opens the game's Genus window (permission
//                                              "events:stats", meter 2.1.7 on). The "characterSheets"
//                                              event brings the same list each time one changes.
//   await a2.bossTimers(serverId)              a server's field boss timers, as players' meters
//                                              share them through a2tools.app (permission
//                                              "feed:boss-timers", meter 2.0.65 on): { bosses: { <id>:
//                                              { state, upSince, nextSpawn, reportedAt, confirmed } } }
//                                              or null
//   await a2.followBosses(serverId, ["101006", ...])  follow these field bosses live (permission
//                                              "feed:boss-timers", meter 2.0.68 on): each change comes at
//                                              once as a2.on("bossLive", (m) => ...), m being
//                                              { type: "state", server, bosses } on following,
//                                              { type: "boss", server, boss, entry } on each change (an
//                                              entry as a2.bossTimers gives it), or
//                                              { type: "status", server, connected }; [] stops
//   await a2.watchFps(true)                    the game's frame rate (permission "fps", meter 2.0.78 on):
//                                              comes about every second as a2.on("fps", (f) => ...), f
//                                              being { fps, state }: state "ok" (fps a number), "noGame",
//                                              "needsAdmin" (Windows: the meter must run as administrator)
//                                              or "unsupported"; resolves to the reading now; false stops
//   await a2.fpsAdmin()                        ask the player to run the meter as administrator for the
//                                              frame rate (permission "fps"): the meter's prompt, then
//                                              Windows'; yes restarts the meter elevated (and it stays so)
//   await a2.screenshot({ x, y, width, height })  part of its page (CSS px; none: all of it) to the
//                                              clipboard and a PNG in the meter's screenshot folder
//                                              (permission "screenshot", meter 2.0.81 on): { clipboard,
//                                              file } (file null if not saved)
//   a2.window.show() / a2.window.hide()        its own window, shown on top without taking focus
//   a2.window.fit(height) / a2.window.fit()    the window fitted to that much content (an alert),
//                                              its title bar hidden; then back to its size and
//                                              title bar (meter 2.0.65 on)
//                                              (permission "window", plugin API 2)
//   Widgets (permission "widgets", meter 2.0.68 on): small windows of the plugin's own, each
//   showing its widget.html (?name=<name>), which the player can drag anywhere and lock in place.
//   From the plugin's page:
//   await a2.widgets.open("name", { width, height, displayName: "My widget" })
//     Open or show a widget (at most 16). Omit displayName to keep the stored caption.
//   await a2.widgets.setDisplayName("name", "New caption")  change its Edit Layout caption
//     without touching the window. Pass "" to use the widget ID again.
//   await a2.widgets.preview("name", { data })  ask the player to preview at the saved place for up
//                                              to 5 seconds, including while AION2 is closed. Call
//                                              from the plugin page's Preview button and feature-test
//                                              on older meters. Returns { status: "started" |
//                                              "cancelled" | "unavailable" | "already-visible" }.
//                                              The optional data is sent to this preview as "widget".
//                                              On start, id and expiresAt (epoch ms) identify the lease.
//                                             "widget-preview-ended" ({ id }) can arrive before the result.
//                                             Windows only. The player must have placed the widget.
//   await a2.widgets.close("name")
//   await a2.widgets.forget("name")            closed for good: its place and size go, and the layout
//                                              editor stops showing it (a bar removed; meter 2.1.27 on)
//   await a2.widgets.send("name", data)        the widget hears it: a2.on("widget", (data) => ...)
//   await a2.widgets.lock(true / false)        locked, clicks go through them and they stay put
//   await a2.widgets.locked()                  whether they are locked
//   await a2.widgets.screen()                  the screen the game is on: { x, y, width, height } (physical
//                                              px), scale, from ("game", "meter" or "primary"); meter 2.1.25 on
//   a2.on("widget-message", ({ name, data }) => ...)  what a widget posted
//   From a widget's page (widget.html):
//   a2.widget.name                             its name
//   a2.widget.drag()                           call on mousedown: the widget follows the pointer
//                                              (not while locked)
//   a2.widget.area({ x, y, width, height })    the part of the page that takes the mouse (CSS px);
//                                              elsewhere clicks go through to what is under the
//                                              window, so widgets set close together don't catch
//                                              each other's drags (Linux, meter 2.0.70 on; Windows 2.0.77)
//   a2.widget.areas([{ x, y, width, height }, ...])  the same as several parts (up to 64), so the
//                                              gaps between them let clicks through too (meter 2.0.77 on)
//   a2.widget.post(data)                       to the plugin's page ("widget-message")
//   a2.on("widget", (data) => ...)             what the plugin sent it
//   a2.on("locked", (locked) => ...)           whether the widgets are locked, at start and on change
//   a2.on("layout", ({ editing }) => ...)      the layout being edited (meter 2.1.0 on): the widget can
//                                              be dragged whatever the lock, and is outlined with its name
//   a2.on("gameMenu", ({ open }) => ...)       a game menu open, as the plugin's page hears it (meter 2.1.12 on)
//
//   a2.ready()                                 call once the handlers are set
//
// A link (<a href="https://...">) clicked in the page opens in the browser
// (meter 2.0.65 on; before, the click did nothing).
(() => {
  // The Settings colours as CSS variables, and the page's form controls
  // styled with them: a select was the webview's own grey box. All in
  // :where(), so any rule of the plugin's own wins.
  const root = document.documentElement;
  const base = document.createElement("style");
  base.textContent = `
    /* Dark controls only: on the whole page it painted the frame opaque,
       and the window's opacity slider did nothing. */
    :where(select, input, textarea, progress) { color-scheme: dark; }
    :where(input[type="checkbox"], input[type="radio"], input[type="range"], progress) {
      accent-color: var(--a2-accent, #8fc2ff);
    }
    :where(select) {
      appearance: none;
      -webkit-appearance: none;
      box-sizing: border-box;
      min-height: 26px;
      padding: 3px 26px 3px 8px;
      border: 1px solid rgba(255, 255, 255, 0.16);
      border-radius: 6px;
      background: rgba(255, 255, 255, 0.06) url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='10' height='6' viewBox='0 0 10 6'%3E%3Cpath d='M1 1l4 4 4-4' fill='none' stroke='white' stroke-opacity='.7' stroke-width='1.5' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E") no-repeat right 9px center / 10px 6px;
      color: inherit;
      font: inherit;
      cursor: pointer;
      transition: border-color 120ms ease, background-color 120ms ease;
    }
    :where(select):hover { border-color: rgba(255, 255, 255, 0.3); background-color: rgba(255, 255, 255, 0.09); }
    :where(select):focus-visible { outline: 2px solid var(--a2-accent, #8fc2ff); outline-offset: 1px; }
    :where(select):disabled { opacity: 0.5; cursor: default; }
    :where(select option, select optgroup) { background: var(--a2-panel, #0e1420); color: #fff; }
    /* A quiet scrollbar: thin, no track, brighter only while in use. Before
       the plugin's own styles, so a scrollbar it styles itself wins. */
    ::-webkit-scrollbar { width: 8px; height: 8px; }
    ::-webkit-scrollbar-track, ::-webkit-scrollbar-corner { background: transparent; }
    ::-webkit-scrollbar-thumb {
      min-height: 28px;
      border: 2px solid transparent;
      border-radius: 999px;
      background-color: rgba(255, 255, 255, 0.22);
      background-clip: padding-box;
    }
    ::-webkit-scrollbar-thumb:hover, ::-webkit-scrollbar-thumb:active { background-color: rgba(255, 255, 255, 0.35); }
  `;
  (document.head || root).prepend(base);
  const setTheme = (t) => {
    if (!t) return;
    for (const key of ["bg", "panel", "accent"]) {
      if (/^#[0-9a-f]{6}$/i.test(t[key] || "")) root.style.setProperty(`--a2-${key}`, t[key]);
    }
  };

  const handlers = {};
  // Server minus local clock in ms, from the "clock" event (meter 2.1.4 on).
  let clockOffset = 0;
  const pending = new Map();
  let seq = 0;
  let seconds = 0;
  const call = (name, args) =>
    new Promise((resolve, reject) => {
      const id = ++seq;
      pending.set(id, { resolve, reject });
      window.parent.postMessage({ a2: 1, id, call: name, args }, "*");
    });
  window.addEventListener("message", (event) => {
    if (event.source !== window.parent) return;
    const msg = event.data;
    if (!msg || msg.a2 !== 1) return;
    if (msg.id && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(new Error(msg.error));
      else resolve(msg.result);
      return;
    }
    if (msg.event) {
      if (msg.event === "theme") setTheme(msg.data);
      if (msg.event === "clock") clockOffset = Number(msg.data?.offset) || 0;
      // The page still runs: told to the meter's watchdog every 5th
      // "second" (meter 2.1.20 on; older meters refuse it, unheard).
      if (msg.event === "second" && ++seconds % 5 === 0) call("alive", []).catch(() => {});
      for (const fn of handlers[msg.event] || []) {
        try {
          fn(msg.data, msg.sent != null
            ? { character: msg.character ?? null, at: msg.at ?? null, sent: msg.sent }
            : { character: msg.character ?? null, at: msg.at ?? null });
        } catch (e) {
          console.error(e);
          reportError(`in its a2.on("${msg.event}") handler: ${e?.message || e}`);
        }
      }
    }
  });
  // Errors on the page into the meter's debug log (meter 2.1.20 on; a2.log's
  // limit applies), so a plugin broken on one player's PC shows in their log
  // report: a widget script that threw at start stayed silent (Boss
  // Telegraph 0.2.3's box stuck on its sample, 2026-12-09).
  const reportError = (what) => {
    call("log", [`page error: ${what}`.slice(0, 1000)]).catch(() => {});
  };
  window.addEventListener("error", (e) => {
    const file = e.filename ? String(e.filename).split(/[/?#]/).filter(Boolean).pop() : "";
    const where = file ? ` (${file}:${e.lineno}:${e.colno})` : "";
    reportError(`${e.message || e.error || "error"}${where}`);
  });
  window.addEventListener("unhandledrejection", (e) => {
    const r = e.reason;
    reportError(`unhandled rejection: ${(r && (r.message || r)) || "?"}`);
  });
  window.a2 = Object.freeze({
    on(event, fn) {
      (handlers[event] ||= []).push(fn);
    },
    storage: Object.freeze({
      get: (key) => call("storage.get", [key]).then((v) => (v == null ? null : JSON.parse(v))),
      set: (key, value) => call("storage.set", [key, JSON.stringify(value)]),
    }),
    clockOffset: () => clockOffset,
    now: () => Date.now() + clockOffset,
    notify: (text) => call("notify", [String(text)]),
    // Meter 2.1.33 on: a file the player chooses in the system's picker.
    pickFile: (options) => call("pickFile", [{ accept: String(options?.accept ?? "") }]).then((file) => {
      if (!file || typeof file.data !== "string") return file ?? null;
      const raw = atob(file.data);
      const bytes = new Uint8Array(raw.length);
      for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
      return { name: String(file.name), size: bytes.length, bytes };
    }),
    // Meter 2.1.18 on: a line in the meter's debug log (what a report sends).
    log: (message) => call("log", [String(message)]),
    bossTimers: (server) => call("bossTimers", [Number(server)]),
    // Meter 2.1.7 on: each character's kept sheet, with its character code.
    characterSheets: () => call("characterSheets", []),
    // Meter 2.0.72 on: the server's Abyss siege (artifact holders, cores).
    abyssSiege: (server) => call("abyssSiege", [Number(server)]),
    followBosses: (server, bosses) => call("bossTimers.follow", [Number(server), (bosses || []).map(String)]),
    // Meter 2.0.78 on: the game's frame rate.
    watchFps: (on) => call("fps.watch", [on !== false]),
    screenshot: (rect) => call("screenshot", [rect || {}]),
    fpsAdmin: () => call("fps.admin", []),
    window: Object.freeze({
      show: () => call("window.show", []),
      hide: () => call("window.hide", []),
      fit: (height) => call("window.fit", [height ?? null]),
    }),
    widgets: Object.freeze({
      open: (name, size) => call("widgets.open", [String(name), size || {}]),
      setDisplayName: (name, displayName) => call("widgets.setDisplayName", [String(name), displayName]),
      preview: (name, options) => call("widgets.preview", [String(name), options?.data ?? null]),
      close: (name) => call("widgets.close", [String(name)]),
      forget: (name) => call("widgets.forget", [String(name)]),
      send: (name, data) => call("widgets.send", [String(name), data]),
      lock: (locked) => call("widgets.lock", [!!locked]),
      locked: () => call("widgets.locked", []),
      // Meter 2.0.72 on: where a widget is, and moving it (physical screen
      // pixels), for a plugin that lays its widgets out itself. On KDE
      // Wayland, where is right from meter 2.0.96 (before, its x and y were not).
      where: (name) => call("widgets.where", [String(name)]),
      place: (name, at) => call("widgets.place", [String(name), { x: Number(at?.x), y: Number(at?.y) }]),
      // Meter 2.1.25 on: the screen the game is on ({ x, y, width, height } in
      // physical pixels, scale, and from: "game", "meter" or "primary"), to
      // place a widget over the game.
      screen: () => call("widgets.screen", []),
    }),
    widget: Object.freeze({
      name: new URLSearchParams(location.search).get("name") || "",
      drag: () => call("widget.drag", []),
      area: (r) => call("widget.area", [r || {}]),
      areas: (rs) => call("widget.areas", [Array.isArray(rs) ? rs : []]),
      post: (data) => call("widget.post", [data]),
    }),
    ready: () => call("ready", []),
  });
  // The frame may not open windows or leave its page: links go to the browser.
  document.addEventListener("click", (event) => {
    const link = event.target instanceof Element ? event.target.closest("a[href]") : null;
    if (!link || !/^https:\/\//i.test(link.href)) return;
    event.preventDefault();
    call("openUrl", [link.href]).catch((e) => console.warn(e));
  });
})();
