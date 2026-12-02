// A piece's page in OBS (stream_overlay/server.rs, /overlay/piece/<label>):
// the few parts of the app's `window.__TAURI__` the meter's piece pages use,
// read-only. `listen` hears the piece's events from the stream server
// (/overlay/bus, Server-Sent Events); `invoke` answers what a page asks at
// start-up from the config the server put in the page, and does nothing for
// the rest (dragging, click-through, posting back): OBS only shows.
(() => {
  "use strict";
  const config = window.__A2_STREAM__ || {};
  const settings = config.settings || {};
  const listeners = new Map();
  let nextId = 1;

  // What the app's windows get before their scripts run.
  if (config.pluginId) window.__A2_PLUGIN_ID__ = config.pluginId;
  if (config.widget) window.__A2_WIDGET__ = config.widget;
  // Pages that read a setting from storage find the meter's value.
  try {
    for (const [key, value] of Object.entries(settings)) localStorage.setItem(key, String(value));
  } catch {}

  const dispatch = (name, payload) => {
    for (const fn of listeners.get(name) || []) {
      try { fn({ event: name, payload, id: 0 }); } catch (e) { console.error(e); }
    }
  };

  // The piece's events. EventSource retries by itself, but gives up on an
  // error response (the meter restarting): then it is replaced after a pause.
  let source = null;
  const connect = () => {
    if (source) source.close();
    source = new EventSource(`bus?piece=${encodeURIComponent(config.piece || "")}`);
    source.onmessage = (event) => {
      let msg;
      try { msg = JSON.parse(event.data); } catch { return; }
      if (msg && typeof msg.e === "string") {
        if (msg.e === "setting-changed" && msg.p && typeof msg.p.key === "string") {
          settings[msg.p.key] = msg.p.value;
          try { localStorage.setItem(msg.p.key, String(msg.p.value)); } catch {}
        }
        dispatch(msg.e, msg.p);
      }
    };
    source.onerror = () => {
      if (source.readyState === EventSource.CLOSED) setTimeout(connect, 3000);
    };
  };

  const listen = (name, fn) => {
    if (!listeners.has(name)) listeners.set(name, new Set());
    listeners.get(name).add(fn);
    if (!source) connect();
    return Promise.resolve(() => listeners.get(name)?.delete(fn));
  };

  const answers = {
    get_settings: () => ({ ...settings }),
    get_setting: (args) => settings[args?.key] ?? null,
    plugin_widget_hello: () => config.hello || {},
    get_app_version: () => "",
    damage_numbers_class: () => config.class ?? null,
  };
  const invoke = (cmd, args) => {
    const answer = answers[cmd];
    return Promise.resolve(answer ? answer(args) : null);
  };

  const current = {
    label: config.piece || "",
    listen,
    once: listen,
    emit: () => Promise.resolve(),
  };

  window.__TAURI__ = {
    core: {
      invoke,
      // Plugin files come from the stream server, under the page's base.
      convertFileSrc: (path, protocol) => (protocol === "a2plugin" ? `plugin/${path || ""}` : String(path || "")),
      transformCallback: () => nextId++,
    },
    event: { listen, once: listen, emit: () => Promise.resolve(), emitTo: () => Promise.resolve() },
    webviewWindow: { getCurrentWebviewWindow: () => current },
    window: { getCurrentWindow: () => current },
  };
})();
