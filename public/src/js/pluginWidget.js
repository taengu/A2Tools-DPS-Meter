// A plugin widget's host page (src-tauri/src/plugins/widgets.rs): the
// plugin's widget.html in a sandboxed frame, as in pluginHost.js. A widget can
// ask to be dragged and post a message to its plugin; it hears what its
// plugin sends it ("widget"), whether its plugin's widgets are locked
// ("locked"), and the meter's language.
(() => {
  const { invoke, convertFileSrc } = window.__TAURI__.core;
  const id = window.__A2_PLUGIN_ID__;
  const name = window.__A2_WIDGET__;
  const preview = window.__A2_WIDGET_PREVIEW__ === true;
  let frame = null;
  let ready = false;
  let lastSeq = 0;
  // A page that never says it's ready threw at start, most likely (Boss
  // Telegraph 0.2.3, 2026-12-09); WebKit tells the page's own error handler
  // only "Script error." for it, so this says so in the debug log too.
  setTimeout(() => {
    if (!ready) invoke("plugin_log", { message: `widget ${name}: its page has not called a2.ready() 15 s after opening (a script error at start?)` }).catch(() => {});
  }, 15000);
  const queue = [];
  const send = (msg) => frame?.contentWindow?.postMessage({ a2: 1, ...msg }, "*");
  const deliver = (event, data) => {
    const msg = { event, data };
    if (ready) send(msg);
    else queue.push(msg);
  };

  const rectOf = (r) => ({ x: Number(r?.x), y: Number(r?.y), width: Number(r?.width), height: Number(r?.height) });

  const calls = {
    ready: () => {
      ready = true;
      for (const m of queue.splice(0)) send(m);
      return true;
    },
    "widget.drag": () => invoke("plugin_widget_drag"),
    // The frame fills the window, so its CSS px are the window's.
    "widget.area": ([r]) => invoke("plugin_widget_area", {
      rects: [rectOf(r)],
      scale: window.devicePixelRatio || 1,
    }),
    // Several parts: the gaps between them let clicks through too.
    "widget.areas": ([rs]) => invoke("plugin_widget_area", {
      rects: (Array.isArray(rs) ? rs : []).slice(0, 64).map(rectOf),
      scale: window.devicePixelRatio || 1,
    }),
    "widget.post": ([data]) => invoke("plugin_widget_post", { data: data ?? null }),
    // A line in the meter's debug log (2.1.20 on; its page's errors too).
    log: ([message]) => invoke("plugin_log", { message: String(message).slice(0, 1000) }),
  };

  window.addEventListener("message", async (event) => {
    if (!frame || event.source !== frame.contentWindow) return;
    const msg = event.data;
    if (!msg || msg.a2 !== 1 || !msg.id || typeof msg.call !== "string") return;
    const fn = calls[msg.call];
    try {
      if (preview && msg.call !== "ready") throw new Error("widget preview is read-only");
      if (!fn) throw new Error(`unknown call ${msg.call}`);
      send({ id: msg.id, result: await fn(Array.isArray(msg.args) ? msg.args : []) });
    } catch (e) {
      send({ id: msg.id, error: String(e?.message || e) });
    }
  });

  // The game menu last delivered (`undefined` before the first).
  let gameMenu;
  // Only events sent to this window: a plain `listen` hears every window's.
  const current = window.__TAURI__.webviewWindow.getCurrentWebviewWindow();
  const listening = current.listen("plugin-event", (event) => {
    const payload = event.payload || {};
    if (preview || payload.plugin !== id || typeof payload.event !== "string") return;
    // The plugin's messages are numbered: one already heard from hello
    // (below) isn't delivered twice, nor an older one after it.
    if (payload.event === "widget" && typeof payload.seq === "number") {
      if (payload.seq <= lastSeq) return;
      lastSeq = payload.seq;
    }
    // A game menu: a repeat (each of the plugin's widgets is sent it) dropped.
    if (payload.event === "gameMenu") {
      const open = typeof payload.data?.open === "boolean" ? payload.data.open : null;
      if (open !== gameMenu) {
        gameMenu = open;
        deliver("gameMenu", { open });
      }
      return;
    }
    if (payload.event === "widget" || payload.event === "locked" || payload.event === "language" || payload.event === "clock") {
      deliver(payload.event, payload.data);
    }
    if (payload.event === "widget-caption") {
      setCaption(payload.data?.displayName, payload.data?.revision);
    }
    // The outline's lock mark follows the lock, however it changed.
    if (payload.event === "locked" && typeof showLocked === "function") showLocked(!!payload.data);
    // The layout being edited (layout.rs): outlined, and its widget told.
    if (payload.event === "layout") {
      setLayout(!!payload.data?.editing);
      deliver("layout", payload.data);
    }
  });

  // An outline and the widget's name while the layout is edited, over the
  // widget, so even an empty or see-through one can be found and dragged.
  const layoutFrame = document.createElement("div");
  layoutFrame.className = "layoutFrame";
  const layoutName = document.createElement("span");
  layoutFrame.appendChild(layoutName);
  // A press drags once the pointer moves, so a double-click gets through:
  // it locks or unlocks this plugin's widgets (layout_toggle_widget_lock).
  let framePress = null;
  layoutFrame.addEventListener("mousedown", (event) => {
    if (event.button === 0) framePress = { x: event.screenX, y: event.screenY };
  });
  layoutFrame.addEventListener("mousemove", (event) => {
    if (!framePress || !(event.buttons & 1)) return;
    if (Math.abs(event.screenX - framePress.x) + Math.abs(event.screenY - framePress.y) >= 4) {
      framePress = null;
      invoke("plugin_widget_drag").catch(() => {});
    }
  });
  layoutFrame.addEventListener("mouseup", () => { framePress = null; });
  layoutFrame.addEventListener("dblclick", () => {
    invoke("layout_toggle_widget_lock").then((on) => showLocked(!!on)).catch(() => {});
  });
  let pluginName = id;
  let displayName = "";
  let captionRevision = -1;
  let locked = false;
  function renderCaption() {
    const title = `${pluginName} · ${displayName || name}`;
    layoutName.textContent = locked ? `🔒 ${title}` : title;
    layoutFrame.title = title;
  }
  function setCaption(value, revision) {
    if (!Number.isSafeInteger(revision) || revision <= captionRevision) return;
    captionRevision = revision;
    displayName = typeof value === "string" ? value : "";
    renderCaption();
  }
  function showLocked(on) {
    locked = on;
    renderCaption();
  }
  document.body.appendChild(layoutFrame);
  function setLayout(on) {
    document.body.classList.toggle("layoutEditing", on);
  }

  listening.catch(() => {}).then(() => invoke("plugin_widget_hello")).then((hello) => {
    document.title = name;
    pluginName = hello.pluginName || id;
    setCaption(hello.displayName, hello.captionRevision);
    showLocked(!!hello.locked);
    setLayout(!!hello.layout);
    deliver("language", hello.language || "en");
    deliver("locked", !!hello.locked);
    if (hello.layout) deliver("layout", { editing: true });
    if (hello.clock) deliver("clock", hello.clock);
    if ("gameMenu" in hello) {
      gameMenu = typeof hello.gameMenu === "boolean" ? hello.gameMenu : null;
      deliver("gameMenu", { open: gameMenu });
    }
    // What the plugin sent before this page was listening (it sends straight
    // after opening the widget), unless a newer one came since.
    const last = hello.last;
    if (preview) {
      deliver("widget-preview-start", { at: hello.previewStartedAt });
      deliver("widget", hello.data);
    } else if (typeof last?.seq === "number" && last.seq > lastSeq) {
      lastSeq = last.seq;
      deliver("widget", last.data);
    }
    frame = document.createElement("iframe");
    frame.setAttribute("sandbox", "allow-scripts");
    // Copying text on a click (Event Timers' double right-click on an icon);
    // the browser allows it only during one, so no widget fills it unasked.
    frame.setAttribute("allow", "clipboard-write");
    frame.setAttribute("referrerpolicy", "no-referrer");
    frame.setAttribute("allowtransparency", "true");
    const base = convertFileSrc("", "a2plugin").replace(/\/*$/, "/");
    frame.src = `${base}${encodeURIComponent(id)}/widget.html?name=${encodeURIComponent(name)}${preview ? "&preview=1" : ""}`;
    document.body.appendChild(frame);
  }).catch(() => {});
})();
