// One plugin's frame and the calls it may make: shared by a plugin's own
// window (pluginHost.js) and the plugin dock (pluginDock.js). The plugin runs
// in a sandboxed frame with an origin of its own and no access to the page or
// the meter; it asks for things by message, and this passes on only what the
// plugin's manifest permits.
//
// window.createPluginFrame({ id, stage, docked, compact, toast, onFit }) returns
//   { deliver(event, data), receive(payload), start(), setCompact(on), destroy() }
// `docked`: the page is the dock's, so every call names its plugin (the meter
// accepts that only for a plugin docked there). `receive` takes a
// "plugin-event" payload meant for this plugin. `start` resolves to the
// plugin's hello once the frame is in.
(() => {
  const { invoke, convertFileSrc } = window.__TAURI__.core;

  let previewDialog = null;

  window.createPluginFrame = ({ id, stage, docked = false, compact: folded = false, toast = () => {}, onFit = () => {} }) => {
    let frame = null;
    let manifest = null;
    let previewSession = null;
    let cancelPreviewPrompt = null;
    let ready = false;
    // Never ready: most likely a script error at start (see pluginWidget.js).
    setTimeout(() => {
      if (!ready) call("plugin_log", { message: "its page has not called a2.ready() 15 s after opening (a script error at start?)" }).catch(() => {});
    }, 15000);
    let compact = !!folded;
    const queue = [];
    // The dock names the plugin each call is for; a plugin's own window is
    // its plugin's.
    const call = (name, args = {}) => invoke(name, docked ? { ...args, plugin: id } : args);

    const defaultPreviewWords = { title: "Widget preview", message: "Preview {name} for up to 5 seconds?",
      cancel: "Cancel", approve: "Preview widget" };
    let previewWords = defaultPreviewWords;
    const loadPreviewWords = async (language) => {
      try {
        const response = await fetch("/i18n/ui/" + encodeURIComponent(language) + ".json");
        previewWords = (await response.json()).widgetPreview || defaultPreviewWords;
      } catch {
        previewWords = defaultPreviewWords;
      }
    };

    const confirmPreview = (name) => {
      if (previewDialog) return Promise.resolve(false);
      // The host confirms which widget the plugin asked to show.
      if (!navigator.userActivation?.isActive || !document.hasFocus() || document.activeElement !== frame) {
        throw new Error("request a widget preview from a user action");
      }
      const dialog = document.createElement("dialog");
      const words = previewWords;
      dialog.className = "widgetPreviewDialog";
      const text = document.createElement("p");
      text.textContent = (manifest.name || id) + ": " + words.message.replace("{name}", () => name);
      dialog.setAttribute("aria-label", words.title);
      const cancel = document.createElement("button");
      cancel.textContent = words.cancel;
      cancel.autofocus = true;
      const approve = document.createElement("button");
      approve.textContent = words.approve;
      dialog.append(text, cancel, approve);
      document.body.appendChild(dialog);
      previewDialog = dialog;
      return new Promise((resolve) => {
        const finish = (approved) => {
          clearTimeout(timeout);
          cancelPreviewPrompt = null;
          previewDialog = null;
          dialog.remove();
          resolve(approved);
        };
        const timeout = setTimeout(() => finish(false), 5000);
        cancelPreviewPrompt = () => finish(false);
        dialog.addEventListener("cancel", (event) => {
          event.preventDefault();
          finish(false);
        });
        cancel.addEventListener("click", () => finish(false));
        approve.addEventListener("click", (event) => {
          if (event.isTrusted && document.hasFocus()) finish(true);
        });
        dialog.showModal();
      });
    };

    const allowed = (permission) => !!manifest?.permissions?.includes(permission);
    const send = (msg) => frame?.contentWindow?.postMessage({ a2: 1, ...msg }, "*");

    // Decoded events are numbered for the meter's run. The page remembers the
    // last one it handed the plugin, so a window opened again (or reloaded)
    // gets each event once: the ones it missed while closed, none twice.
    const CURSOR_KEY = `a2plugin.cursor.${id}`;
    let run = null;
    let delivered = 0;
    const saveCursor = () => {
      try { localStorage.setItem(CURSOR_KEY, JSON.stringify({ run, seq: delivered })); } catch {}
    };
    // Once for a batch of events (they come in one go): a write per event
    // was hundreds a second in a busy fight.
    let cursorDue = false;
    const saveCursorSoon = () => {
      if (cursorDue) return;
      cursorDue = true;
      queueMicrotask(() => {
        cursorDue = false;
        saveCursor();
      });
    };

    // The meter puts the character on a numbered event only when it changed
    // since that plugin's last (meter 2.1.26 on; it carried the whole bag on
    // every event before): the last one stands for the events after. Without
    // "events:inventory" the plugin gets it without the items.
    let lastCharacter = null;
    // The character's items go only to plugins allowed them.
    const ownCharacter = (c) => {
      if (!c || typeof c !== "object" || allowed("events:inventory") || !("inventory" in c)) return c;
      const { inventory, ...rest } = c;
      return rest;
    };
    const deliver = (event, data, extra = {}) => {
      if (event.startsWith("decoded:") && !allowed(`decoder:${event.slice(8)}`)) return;
      if (event === "character" && !allowed("events:character")) return;
      if (event === "character") data = lastCharacter = ownCharacter(data);
      if ((event === "bossMap" || event === "bossLive" || event === "abyss") && !allowed("feed:boss-timers")) return;
      if (event === "deathRecap" && !allowed("events:death-recap")) return;
      if (event === "lootRoll" && !allowed("events:loot-rolls")) return;
      if (event === "loot" && !allowed("events:loot")) return;
      if (event === "blackMarket" && !allowed("events:black-market")) return;
      if (event === "kda" && !allowed("events:kda")) return;
      if (event === "target" && !allowed("events:target")) return;
      if (event === "encounterBoss" && !allowed("events:encounter-boss")) return;
      if (event === "stats" && !allowed("events:stats")) return;
      if (event === "party" && !allowed("events:party")) return;
      if (event === "ready" && !allowed("events:ready")) return;
      if (event === "partyRequests" && !allowed("events:party-requests")) return;
      if (event === "hotkey" && !allowed("hotkeys")) return;
      const msg = { event, data, ...extra };
      if (ready) send(msg);
      else queue.push(msg);
    };
    // A numbered event from the meter: skipped if already handed over.
    const deliverLogged = (e) => {
      if (typeof e?.seq !== "number" || e.seq <= delivered) return;
      delivered = e.seq;
      if (e.character !== undefined) lastCharacter = ownCharacter(e.character ?? null);
      // `sent`: a development meter's send time (plugins::flush), for a
      // plugin's latency probe; release meters have none.
      deliver(e.event, e.data, e.sent != null
        ? { character: lastCharacter, at: e.at ?? null, sent: e.sent }
        : { character: lastCharacter, at: e.at ?? null });
      if (ready) saveCursorSoon();
    };
    // Events that arrive before the page knows the run and the manifest.
    let early = [];
    let earlyBoss;
    let bossRevision = -1;
    const deliverBoss = (sample) => {
      if (!allowed("events:encounter-boss") || !Number.isSafeInteger(sample?.revision) || sample.revision <= bossRevision) return;
      bossRevision = sample.revision;
      deliver("encounterBoss", sample.data);
    };

    const calls = {
      ready: () => {
        // Ready again: the plugin's page started over (reloaded), and lost
        // what it was told at start. Told again, as now: without it Ping
        // took the game for closed and kept its widget hidden.
        if (ready) {
          bossRevision = -1;
          call("plugin_hello").then((hello) => {
            for (const [event, data] of startState(hello)) send({ event, data });
            deliverBoss(hello.encounterBoss);
          }).catch(() => {});
          return true;
        }
        ready = true;
        for (const m of queue.splice(0)) send(m);
        saveCursor();
        return true;
      },
      "storage.get": ([key]) => call("plugin_storage_get", { key: String(key) }),
      // The field boss timers players' meters share, for one server.
      bossTimers: ([server]) => {
        if (!allowed("feed:boss-timers")) throw new Error('the plugin lacks the "feed:boss-timers" permission');
        return call("plugin_boss_timers", { server: Number(server) });
      },
      // Each character's kept sheet with its character code (meter 2.1.7).
      characterSheets: () => {
        if (!allowed("events:stats")) throw new Error('the plugin lacks the "events:stats" permission');
        return call("plugin_character_sheets", {});
      },
      // A server's Abyss siege: the artifacts' holders and the Dimensional
      // Cores (meter 2.0.72).
      abyssSiege: ([server]) => {
        if (!allowed("feed:boss-timers")) throw new Error('the plugin lacks the "feed:boss-timers" permission');
        return call("plugin_abyss_siege", { server: Number(server) });
      },
      // Follow some of a server's field bosses: each change comes at once as a
      // "bossLive" event (meter 2.0.68). An empty list stops following.
      "bossTimers.follow": ([server, bosses]) => {
        if (!allowed("feed:boss-timers")) throw new Error('the plugin lacks the "feed:boss-timers" permission');
        return call("plugin_boss_follow", { server: Number(server), bosses: (Array.isArray(bosses) ? bosses : []).map(String) });
      },
      // The game's frame rate (meter 2.0.78): "fps" events while asked.
      "fps.watch": ([on]) => {
        if (!allowed("fps")) throw new Error('the plugin lacks the "fps" permission');
        return call("plugin_fps_watch", { on: !!on });
      },
      // Run the meter as administrator, for the frame rate: the meter asks.
      "fps.admin": () => {
        if (!allowed("fps")) throw new Error('the plugin lacks the "fps" permission');
        return call("plugin_fps_admin");
      },
      "storage.set": ([key, value]) => call("plugin_storage_set", { key: String(key), value: String(value) }),
      // A line in the meter's debug log (meter 2.1.18): cut and rate-limited
      // by the meter (plugins::plugin_log).
      log: ([message]) => call("plugin_log", { message: String(message).slice(0, 1000) }),
      // The page answering the meter's clock, for its watchdog (2.1.20).
      alive: () => call("plugin_alive", {}),
      "window.show": () => {
        if (!allowed("window")) throw new Error('the plugin lacks the "window" permission');
        return call("plugin_window", { visible: true });
      },
      // Fit the window to a height of content (an alert, say), its title bar
      // hidden meanwhile; or put its size and title bar back (no height). In
      // the dock, its tab opens instead (plugins::plugin_window_fit).
      "window.fit": ([height]) => {
        if (!allowed("window")) throw new Error('the plugin lacks the "window" permission');
        const h = Number(height);
        const fitted = Number.isFinite(h) && h > 0;
        onFit(fitted);
        return call("plugin_window_fit", { height: fitted ? h : null });
      },
      // A screenshot of part of the plugin's page (permission "screenshot"):
      // its rect, from the frame's corner, measured here from the window's.
      screenshot: ([r]) => {
        if (!allowed("screenshot")) throw new Error('the plugin lacks the "screenshot" permission');
        const f = frame?.getBoundingClientRect();
        if (!f) throw new Error("no frame");
        const x = Math.max(0, Number(r?.x) || 0), y = Math.max(0, Number(r?.y) || 0);
        const width = Math.min(Number(r?.width) || f.width, f.width - x), height = Math.min(Number(r?.height) || f.height, f.height - y);
        return call("plugin_screenshot", { x: f.left + x, y: f.top + y, width, height, scale: window.devicePixelRatio || 1 });
      },
      "window.hide": () => {
        if (!allowed("window")) throw new Error('the plugin lacks the "window" permission');
        return call("plugin_window", { visible: false });
      },
      // Small windows of the plugin's own, which the player can move and lock
      // (plugin widgets, #77; permission "widgets").
      "widgets.open": ([name, size]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        const args = { name: String(name), width: Number(size?.width) || 64, height: Number(size?.height) || 64 };
        if (typeof size?.displayName === "string") args.displayName = size.displayName;
        return call("plugin_widget_open", args);
      },
      "widgets.setDisplayName": ([name, displayName]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        if (typeof displayName !== "string") throw new Error("displayName must be a string");
        return call("plugin_widget_set_display_name", { name: String(name), displayName });
      },
      "widgets.preview": async ([name, data]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        if (typeof name !== "string" || !/^[a-z0-9-]{1,32}$/.test(name)) throw new Error("invalid widget name");
        if (!previewSession) return { status: "unavailable" };
        const source = frame;
        if (!await confirmPreview(name) || frame !== source) return { status: "cancelled" };
        return call("plugin_widget_preview", { name, data: data ?? null, session: previewSession });
      },
      "widgets.close": ([name]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_widget_close", { name: String(name) });
      },
      "widgets.forget": ([name]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_widget_forget", { name: String(name) });
      },
      "widgets.send": ([name, data]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_widget_send", { name: String(name), data: data ?? null });
      },
      "widgets.lock": ([locked]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_widgets_lock", { locked: !!locked });
      },
      "widgets.locked": () => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_widgets_locked");
      },
      "widgets.where": ([name]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_widget_where", { name: String(name) });
      },
      "widgets.screen": () => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_game_screen");
      },
      "widgets.place": ([name, at]) => {
        if (!allowed("widgets")) throw new Error('the plugin lacks the "widgets" permission');
        return call("plugin_widget_place", { name: String(name), x: Math.round(Number(at?.x)), y: Math.round(Number(at?.y)) });
      },
      notify: ([text]) => {
        if (!allowed("notify")) throw new Error('the plugin lacks the "notify" permission');
        toast(String(text));
        return true;
      },
      // The system's file picker for one file the player chooses
      // (a2.pickFile): the frame's own file input opens nothing here.
      pickFile: ([options]) => call("plugin_pick_file", { accept: String(options?.accept ?? "") }),
      // A link clicked in the plugin's page (the SDK passes on https ones): its
      // frame may not open windows, so the browser opens it. Only plain https
      // addresses, and one a second, so a plugin can't open a stream of tabs.
      openUrl: ([raw]) => {
        const url = new URL(String(raw));
        if (url.protocol !== "https:" || url.username || url.password || url.href.length > 2048) {
          throw new Error("only https links open");
        }
        const now = Date.now();
        if (now - lastLinkAt < 1000) throw new Error("one link a second");
        lastLinkAt = now;
        return invoke("open_url", { url: url.href });
      },
    };
    let lastLinkAt = 0;

    // Only this plugin's frame speaks for it: the source is checked against
    // its frame's window, whatever the message says.
    const onMessage = async (event) => {
      if (!frame || event.source !== frame.contentWindow) return;
      const msg = event.data;
      if (!msg || msg.a2 !== 1 || !msg.id || typeof msg.call !== "string") return;
      const fn = calls[msg.call];
      try {
        if (!fn) throw new Error(`unknown call ${msg.call}`);
        send({ id: msg.id, result: await fn(Array.isArray(msg.args) ? msg.args : []) });
      } catch (e) {
        send({ id: msg.id, error: String(e?.message || e) });
      }
    };
    window.addEventListener("message", onMessage);

    // The game menu last told: sent to every plugin window at once, each
    // window hears it as often as there are windows, so a repeat is dropped.
    let gameMenu;
    // A "plugin-event" for this plugin (the page has checked it is).
    const receive = (payload) => {
      if (typeof payload?.event !== "string") return;
      if (payload.event === "encounterBoss") {
        if (manifest) deliverBoss(payload.data);
        else if (payload.data?.revision > (earlyBoss?.revision ?? -1)) earlyBoss = payload.data;
        return;
      }
      if (payload.event === "gameMenu") {
        const open = typeof payload.data?.open === "boolean" ? payload.data.open : null;
        if (open === gameMenu) return;
        gameMenu = open;
      }
      // Sent to this plugin's widgets, not to its window.
      if (payload.event === "widget" || payload.event === "locked") return;
      if (["widget-message", "widget-moved", "widget-preview-ended"].includes(payload.event) && !allowed("widgets")) return;
      if (payload.event === "language" && previewSession != null) void loadPreviewWords(payload.data);
      if (typeof payload.seq !== "number") deliver(payload.event, payload.data);
      else if (early) early.push(payload);
      else deliverLogged(payload);
    };

    // What a plugin is told as it starts, from its hello: [event, data] each.
    const startState = (hello) => {
      const out = [["language", hello.language || "en"], ["theme", hello.theme], ["compact", compact]];
      if (hello.character && allowed("events:character")) {
        lastCharacter = ownCharacter(hello.character);
        out.push(["character", lastCharacter]);
      }
      if (typeof hello.game === "boolean") out.push(["game", { running: hello.game }]);
      // A game menu open, null while not known (meter 2.1.12 on).
      if ("gameMenu" in hello) {
        gameMenu = typeof hello.gameMenu === "boolean" ? hello.gameMenu : null;
        out.push(["gameMenu", { open: gameMenu }]);
      }
      // Your HP (meter 2.1.13 on), null until the meter has read it.
      if ("hp" in hello && allowed("events:character")) out.push(["hp", hello.hp && typeof hello.hp === "object" ? hello.hp : { hp: null, max: null }]);
      if (Array.isArray(hello.party) && allowed("events:party")) out.push(["party", hello.party]);
      if (Array.isArray(hello.partyRequests) && allowed("events:party-requests")) out.push(["partyRequests", hello.partyRequests]);
      // Your party's Ready marks (meter 2.1.23 on), null outside a party.
      if ("ready" in hello && allowed("events:ready")) out.push(["ready", hello.ready && typeof hello.ready === "object" ? hello.ready : null]);
      // Its window (or dock tab) shown or hidden (meter 2.0.77 on).
      if (typeof hello.visible === "boolean") out.push(["visible", hello.visible]);
      // The ping to the game server (meter 2.0.73 on); null until it is known.
      // The Supply Requests boards, once the game has sent them (meter 2.0.99 on).
      if (hello.supplyBoards) out.push(["supplyBoards", hello.supplyBoards]);
      // The character's server's opponents, from a2tools.app (meter 2.0.99 on).
      if (hello.pairings) out.push(["pairings", hello.pairings]);
      // The Abyss pairing, once the game has said it (meter 2.0.99 on).
      if (hello.abyssPairing) out.push(["abyssPairing", hello.abyssPairing]);
      // The layout being edited as it starts (meter 2.1.0 on).
      if (hello.layout) out.push(["layout", { editing: true }]);
      // Server minus local clock, for a2.now() (meter 2.1.4 on).
      if (hello.clock) out.push(["clock", hello.clock]);
      // Its jitter too (meter 2.0.99 on).
      if ("ping" in hello) out.push(["ping", { ms: typeof hello.ping === "number" ? hello.ping : null, jitter: typeof hello.jitter === "number" ? hello.jitter : null }]);
      return out;
    };

    const start = () =>
      // Fresh: the meter closes widgets an earlier run of the plugin left.
      call("plugin_hello", { fresh: true }).then(async (hello) => {
        manifest = hello.manifest;
        previewSession = hello.previewSession;
        if (previewSession != null) await loadPreviewWords(hello.language || "en");
        for (const [event, data] of startState(hello)) deliver(event, data);
        const snapshot = hello.encounterBoss;
        deliverBoss(earlyBoss?.revision > (snapshot?.revision ?? -1) ? earlyBoss : snapshot);
        earlyBoss = undefined;
        run = hello.run;
        try {
          const cursor = JSON.parse(localStorage.getItem(CURSOR_KEY) || "null");
          if (cursor?.run === run) delivered = Number(cursor.seq) || 0;
        } catch {}
        const logged = [...(hello.replay || []), ...early].sort((a, b) => a.seq - b.seq);
        early = null;
        for (const e of logged) deliverLogged(e);
        frame = document.createElement("iframe");
        frame.setAttribute("sandbox", "allow-scripts");
        frame.setAttribute("referrerpolicy", "no-referrer");
        // The scheme's base (http://a2plugin.localhost/ on Windows), then a plain
        // path: convertFileSrc would encode its "/", and the page's relative
        // links (style.css, plugin.js) would then resolve outside its folder.
        const base = convertFileSrc("", "a2plugin").replace(/\/*$/, "/");
        frame.src = `${base}${encodeURIComponent(id)}/index.html`;
        stage.appendChild(frame);
        return hello;
      });

    return {
      deliver,
      receive,
      start,
      // The fold button ("compact"), which the plugin hears and handles itself.
      setCompact(on) {
        compact = !!on;
        deliver("compact", compact);
      },
      destroy() {
        window.removeEventListener("message", onMessage);
        cancelPreviewPrompt?.();
        frame?.remove();
        frame = null;
      },
    };
  };
})();
