//! Stream overlay: the meter's rows served over the local network, for OBS
//! running on another PC (a two-PC streaming setup cannot capture the meter's
//! window, which lives on the game PC).
//!
//! Off unless turned on in Settings. While on, a small HTTP server listens on
//! every interface at the chosen port and serves a self-contained page plus a
//! Server-Sent Events feed of what the meter shows. Every request must carry
//! the random key from the settings; "New key" replaces it and cuts off every
//! link handed out before. Read-only: there is no route that changes anything,
//! and nothing but what the meter's on-screen pieces show is served.
//!
//! Besides the meter (`page.html`, drawn with the meter's own stylesheet and
//! following how the meter window looks), each other piece the meter puts
//! over the game has a URL of its own: the flight power pin, the damage
//! numbers and plugin widgets, each its own page with `shim.js` standing in
//! for the app's IPC (`bus`). One more URL shows them all where they sit on
//! the game's screen (`layout.html`). A plugin's main window has none: it is
//! the plugin itself, running, and a second copy would run it twice.
//!
//! Binding to all interfaces makes Windows Defender Firewall ask the first
//! time. The meter does not add a rule itself; the Settings text says to
//! allow it on private networks.

pub mod bus;
pub mod details;
pub mod discovery;
pub mod server;
pub mod snapshot;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;
use tauri::Manager as _;

use crate::app::AppState;
use crate::config::settings::Settings;

pub use server::{Hooks, PageLabels, Piece, RunningServer};

pub const ENABLED_KEY: &str = "dpsMeter.streamOverlay";
pub const PORT_KEY: &str = "dpsMeter.streamOverlayPort";
pub const TOKEN_KEY: &str = "dpsMeter.streamOverlayKey";
pub const DEFAULT_PORT: u16 = 18731;
/// Hide the meter window on this PC while the companion app (iPhone, iPad)
/// shows it: the game's screen stays clear.
pub const HIDE_FOR_APP_KEY: &str = "dpsMeter.streamOverlayHideForApp";

/// Whether the meter window should be out of the way now: the feed is on,
/// the player asked for it, and a companion app is reading the feed.
pub fn hides_meter_for_app(settings: &Settings) -> bool {
    enabled(settings) && settings.get(HIDE_FOR_APP_KEY).as_deref() == Some("true") && server::app_watchers() > 0
}

/// Languages the meter ships UI text for; anything else falls back to English.
const LANGUAGES: [&str; 11] = ["de", "en", "es", "fr", "ja", "ko", "pt", "ru", "tr", "zh-Hans", "zh-Hant"];

/// What Settings shows.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub enabled: bool,
    pub running: bool,
    /// The port asked for (or listening on, when running).
    pub port: u16,
    /// One Browser Source URL per LAN address of this PC.
    pub urls: Vec<String>,
    /// Why it is not running although enabled, e.g. the port is taken.
    pub error: Option<String>,
    /// Every Browser Source there is now, on the first address.
    pub sources: Vec<Source>,
    /// How many companion apps are reading the feed now.
    pub apps_connected: usize,
}

/// One Browser Source: the meter, the whole layout, or one other piece.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// `meter`, `layout`, `fpPin`, `damageNumbers` or `widget`.
    pub kind: String,
    /// A widget's plugin and name ("" for the others).
    pub name: String,
    pub url: String,
}

struct Running {
    server: RunningServer,
    requested_port: u16,
}

/// Owns the server and starts or stops it to match the settings.
pub struct Manager {
    bind_ip: IpAddr,
    running: Mutex<Option<Running>>,
    error: Mutex<Option<String>>,
    /// How the meter window looks, as it last said (`stream_overlay_look`).
    look: Mutex<snapshot::MeterLook>,
    /// The feed announced on the network for the companion app.
    announcer: Mutex<Option<discovery::Announcer>>,
}

impl Default for Manager {
    fn default() -> Self {
        Self::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }
}

impl Manager {
    /// `bind_ip` is every interface in the app; tests use loopback.
    pub fn new(bind_ip: IpAddr) -> Self {
        Self {
            bind_ip,
            running: Mutex::new(None),
            error: Mutex::new(None),
            look: Mutex::new(Default::default()),
            announcer: Mutex::new(None),
        }
    }

    /// The meter window's look, kept for the overlay page.
    pub fn set_look(&self, look: snapshot::MeterLook) {
        *self.look.lock() = look.sanitized();
    }

    pub fn look(&self) -> snapshot::MeterLook {
        self.look.lock().clone()
    }

    /// Start, stop, restart or re-key the server so it matches `settings`.
    pub fn sync(&self, settings: &Settings, hooks: impl FnOnce() -> Hooks) -> Status {
        let enabled = enabled(settings);
        let port = port(settings);
        let mut running = self.running.lock();
        if !enabled {
            if let Some(r) = running.take() {
                r.server.stop();
                tracing::info!("Stream overlay stopped");
            }
            *self.error.lock() = None;
        } else {
            let key = ensure_token(settings);
            match running.as_ref() {
                Some(r) if r.requested_port == port => r.server.set_key(key),
                _ => {
                    if let Some(r) = running.take() {
                        r.server.stop();
                    }
                    let addr = SocketAddr::new(self.bind_ip, port);
                    match RunningServer::start(addr, key, hooks()) {
                        Ok(server) => {
                            tracing::info!("Stream overlay listening on {}", server.local_addr());
                            *running = Some(Running { server, requested_port: port });
                            *self.error.lock() = None;
                        }
                        Err(e) => {
                            tracing::warn!("Stream overlay could not listen on {addr}: {e}");
                            *self.error.lock() = Some(describe_bind_error(&e, port));
                        }
                    }
                }
            }
        }
        let listening = running.as_ref().map(|r| r.server.local_addr().port());
        drop(running);
        self.announce(listening, settings);
        self.status(settings)
    }

    /// Announce the feed for the companion app while it runs, on its port and
    /// key; withdraw it otherwise. Only when serving the network (tests bind
    /// loopback and announce nothing).
    fn announce(&self, listening: Option<u16>, settings: &Settings) {
        let mut announcer = self.announcer.lock();
        let key = settings.get(TOKEN_KEY).unwrap_or_default();
        match listening {
            Some(port) if !self.bind_ip.is_loopback() && !key.is_empty() => {
                let ips = lan_ipv4s();
                if !announcer.as_ref().is_some_and(|a| a.matches(port, &key, &ips)) {
                    // The old one goes first, so the two never answer at once.
                    *announcer = None;
                    *announcer = discovery::Announcer::start(port, &key, &ips);
                }
            }
            _ => *announcer = None,
        }
    }

    /// The companion app's pairing code, a QR code (SVG) of its pairing link,
    /// while the feed runs: built only when Settings asks for it ("Show
    /// pairing code"), as it holds the key.
    pub fn pair_code(&self, settings: &Settings) -> Option<String> {
        let port = self.running.lock().as_ref().map(|r| r.server.local_addr().port())?;
        let token = settings.get(TOKEN_KEY).filter(|t| !t.is_empty())?;
        let ips = lan_ipv4s();
        if !enabled(settings) || ips.is_empty() {
            return None;
        }
        discovery::qr_svg(&discovery::pair_url(&ips, port, &token))
    }

    pub fn status(&self, settings: &Settings) -> Status {
        let enabled = enabled(settings);
        let running = self.running.lock();
        let port = running.as_ref().map(|r| r.server.local_addr().port()).unwrap_or_else(|| port(settings));
        let token = settings.get(TOKEN_KEY).unwrap_or_default();
        let ips = if enabled && !token.is_empty() { lan_ipv4s() } else { Vec::new() };
        let urls = ips.iter().map(|ip| overlay_url(*ip, port, &token)).collect();
        Status {
            enabled,
            running: running.is_some(),
            port,
            urls,
            error: if enabled { self.error.lock().clone() } else { None },
            sources: Vec::new(),
            apps_connected: if running.is_some() { server::app_watchers() } else { 0 },
        }
    }

    /// Announce again if the PC's local network addresses changed (a new
    /// address from the router, another Wi-Fi): the announcement is limited
    /// to them, and finding the meter again after a change is its purpose.
    /// Cheap when nothing changed (`lan_ipv4s` only asks the routing table).
    pub fn reannounce(&self, settings: &Settings) {
        let listening = self.local_addr().map(|a| a.port());
        self.announce(listening, settings);
    }

    /// The address the server is listening on, if it is.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.running.lock().as_ref().map(|r| r.server.local_addr())
    }
}

fn enabled(settings: &Settings) -> bool {
    settings.get(ENABLED_KEY).as_deref() == Some("true")
}

fn port(settings: &Settings) -> u16 {
    settings.get(PORT_KEY).and_then(|p| p.trim().parse().ok()).unwrap_or(DEFAULT_PORT)
}

fn describe_bind_error(e: &std::io::Error, port: u16) -> String {
    match e.kind() {
        std::io::ErrorKind::AddrInUse => format!("port {port} is already in use"),
        std::io::ErrorKind::PermissionDenied => format!("not allowed to listen on port {port}"),
        _ => e.to_string(),
    }
}

pub fn overlay_url(ip: Ipv4Addr, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/overlay?key={token}")
}

/// A Browser Source URL under the overlay's (`layout`, `piece/fp-pin`).
pub fn source_url(ip: Ipv4Addr, port: u16, token: &str, path: &str) -> String {
    format!("http://{ip}:{port}/overlay/{path}?key={token}")
}

/// The overlay key, made on first use.
fn ensure_token(settings: &Settings) -> String {
    match settings.get(TOKEN_KEY).filter(|t| t.len() >= 16) {
        Some(token) => token,
        None => {
            let token = new_token();
            settings.set(TOKEN_KEY, &token);
            token
        }
    }
}

/// Replace the key, which cuts off every link handed out with the old one.
pub fn regenerate_token(settings: &Settings) {
    settings.set(TOKEN_KEY, &new_token());
}

/// 128 random bits as hex: URL-safe and easy to compare.
fn new_token() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // No OS randomness (should not happen on a desktop): still unguessable
        // enough across a LAN, from the clock and a per-process hash seed.
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        let a = h.finish();
        h.write_u64(a);
        bytes[..8].copy_from_slice(&a.to_le_bytes());
        bytes[8..].copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// This PC's private IPv4 addresses, the one with the default route first.
///
/// Found by asking the routing table which source address it would use for a
/// few destinations: "connecting" a UDP socket sends nothing, it only picks
/// the route. No OS-specific interface listing needed.
pub fn lan_ipv4s() -> Vec<Ipv4Addr> {
    const PROBES: [&str; 5] = ["8.8.8.8:53", "192.168.0.1:9", "192.168.1.1:9", "10.0.0.1:9", "172.16.0.1:9"];
    let mut found: Vec<Ipv4Addr> = Vec::new();
    for probe in PROBES {
        let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { continue };
        if socket.connect(probe).is_err() {
            continue;
        }
        if let Ok(SocketAddr::V4(local)) = socket.local_addr() {
            let ip = *local.ip();
            if is_lan(ip) && !found.contains(&ip) {
                found.push(ip);
            }
        }
    }
    found
}

/// Private ranges plus the shared CGNAT range (Tailscale and the like).
fn is_lan(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_private() || (a == 100 && (64..128).contains(&b))
}

// ── app glue ───────────────────────────────────────────────────────────────

/// Match the server to the settings; called at startup and on every change.
pub fn sync(app: &tauri::AppHandle) -> Status {
    listen_once(app);
    let state = app.state::<AppState>();
    state.stream_overlay.sync(&state.settings, || hooks(app.clone()));
    bus::set_active(state.stream_overlay.local_addr().is_some());
    status(app)
}

/// What Settings shows, with every Browser Source there is now.
pub fn status(app: &tauri::AppHandle) -> Status {
    let state = app.state::<AppState>();
    let mut status = state.stream_overlay.status(&state.settings);
    let token = state.settings.get(TOKEN_KEY).unwrap_or_default();
    if let (true, Some(ip)) = (status.running && !token.is_empty(), lan_ipv4s().first().copied()) {
        let url = |path: &str| source_url(ip, status.port, &token, path);
        let mut sources = vec![
            Source { kind: "meter".into(), name: String::new(), url: overlay_url(ip, status.port, &token) },
            Source { kind: "layout".into(), name: String::new(), url: url("layout") },
        ];
        for label in piece_labels(app) {
            let (kind, name) = match label.as_str() {
                crate::fp_pin::LABEL => ("fpPin", String::new()),
                DAMAGE_NUMBERS => ("damageNumbers", String::new()),
                _ => {
                    let Some(hello) = crate::plugins::widgets::stream_hello(app, &label) else { continue };
                    let plugin = hello["pluginName"].as_str().unwrap_or_default();
                    ("widget", format!("{plugin} · {}", hello["name"].as_str().unwrap_or_default()))
                }
            };
            sources.push(Source { kind: kind.into(), name, url: url(&format!("piece/{label}")) });
        }
        status.sources = sources;
    }
    status
}

/// The damage numbers' window label (damage-numbers.html).
const DAMAGE_NUMBERS: &str = "damage-numbers";

/// Settings a piece's page may read (`get_settings` in `shim.js`) and hear
/// change: the damage numbers' options and the language.
const PIECE_SETTINGS: [&str; 2] = ["dpsMeter.damageNumbersOptions", "dpsMeter.language"];

/// The pieces besides the meter that have a page in OBS, open now: the
/// flight power pin, the damage numbers and every open plugin widget.
fn piece_labels(app: &tauri::AppHandle) -> Vec<String> {
    let mut labels: Vec<String> = app
        .webview_windows()
        .into_keys()
        .filter(|label| {
            label == crate::fp_pin::LABEL
                || label == DAMAGE_NUMBERS
                || (crate::plugins::widgets::parse_label(label).is_some() && !crate::plugins::widgets::is_closed(label))
        })
        .collect();
    labels.sort();
    labels
}

/// A piece's page, the events it hears and its start-up config.
fn piece(app: &tauri::AppHandle, label: &str) -> Option<Piece> {
    app.get_webview_window(label)?;
    let state = app.state::<AppState>();
    let settings: serde_json::Map<String, serde_json::Value> = PIECE_SETTINGS
        .iter()
        .filter_map(|k| Some((k.to_string(), state.settings.get(k)?.into())))
        .collect();
    let events = |list: &[&str]| list.iter().map(|e| e.to_string()).collect::<Vec<_>>();
    match label {
        crate::fp_pin::LABEL => Some(Piece {
            page: "fp-pin.html".into(),
            events: events(&["flight-power"]),
            config: serde_json::json!({ "settings": settings }),
        }),
        DAMAGE_NUMBERS => Some(Piece {
            page: "damage-numbers.html".into(),
            events: events(&["damage-hits", "setting-changed", "damage-numbers-preview"]),
            // Your class, for the preview's sample skills (the page asks for
            // it as damage_numbers_class, which the shim answers from here).
            config: serde_json::json!({
                "settings": settings,
                "class": state.data_storage.local_profile().class.map(|c| c.class_prefix()),
            }),
        }),
        _ => {
            let hello = crate::plugins::widgets::stream_hello(app, label)?;
            Some(Piece {
                page: "plugin-widget.html".into(),
                events: events(&["plugin-event"]),
                config: serde_json::json!({
                    "settings": settings,
                    "pluginId": hello["plugin"],
                    "widget": hello["name"],
                    "hello": hello,
                }),
            })
        }
    }
}

/// Pass the pieces' events on to the bus, once per run.
fn listen_once(app: &tauri::AppHandle) {
    use tauri::Listener as _;
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        // The announcement follows the PC's addresses (`reannounce`).
        let handle = app.clone();
        std::thread::Builder::new()
            .name("stream-overlay-announce".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(30));
                let state = handle.state::<AppState>();
                state.stream_overlay.reannounce(&state.settings);
            })
            .ok();
        app.listen_any("flight-power", |event| bus::publish(None, "flight-power", event.payload(), true));
        app.listen_any("damage-hits", |event| bus::publish(None, "damage-hits", event.payload(), false));
        // Settings' Preview, so the OBS copy plays its sample hits too.
        app.listen_any("damage-numbers-preview", |event| {
            bus::publish(None, "damage-numbers-preview", event.payload(), false)
        });
        app.listen_any("setting-changed", |event| {
            let key = serde_json::from_str::<serde_json::Value>(event.payload())
                .ok()
                .and_then(|v| v["key"].as_str().map(str::to_string));
            if key.is_some_and(|k| PIECE_SETTINGS.contains(&k.as_str())) {
                bus::publish(None, "setting-changed", event.payload(), false);
            }
        });
    });
}

/// One of the meter's own files: its stylesheet (the bundle built from
/// `src/styles.css`, its fonts named relative to it), a font, a page or a
/// page's script, from the files built into the app. A development run has
/// none built in, and reads them from the source tree instead.
fn meter_asset(app: &tauri::AppHandle, path: &str) -> Option<Vec<u8>> {
    let resolver = app.asset_resolver();
    let source = |rel: &str| -> Option<Vec<u8>> {
        if !cfg!(debug_assertions) {
            return None;
        }
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(rel)).ok()
    };
    if path == "meter.css" {
        let built = resolver
            .iter()
            .map(|(p, _)| p.to_string())
            .find(|p| p.trim_start_matches('/').starts_with("assets/index-") && p.ends_with(".css"))
            .and_then(|p| resolver.get(p))
            .map(|css| {
                String::from_utf8_lossy(css.bytes())
                    .replace("url(/assets/", "url(assets/")
                    .replace("url(\"/assets/", "url(\"assets/")
                    .into_bytes()
            });
        return built.or_else(|| source("src/styles.css"));
    }
    if let Some(font) = path.strip_prefix("fonts/") {
        return source(&format!("src/fonts/{font}"));
    }
    resolver.get(path.to_string()).map(|a| a.bytes().to_vec()).or_else(|| source(&format!("public/{path}")))
}

/// Where every piece is on the game's screen, for `layout.html`: the screen
/// and each piece (physical px) with its page.
fn layout_json(app: &tauri::AppHandle) -> String {
    let (screen, pieces) = crate::layout::on_screen(app);
    let pieces: Vec<serde_json::Value> = pieces
        .into_iter()
        .filter_map(|(label, (x, y, w, h), scale)| {
            let src = if label == "main" {
                "./?embed=1".to_string()
            } else if piece(app, &label).is_some() {
                format!("piece/{label}")
            } else {
                return None;
            };
            Some(serde_json::json!({ "label": label, "src": src, "x": x, "y": y, "w": w, "h": h, "scale": scale }))
        })
        .collect();
    let screen = screen.map(|(x, y, w, h)| serde_json::json!({ "x": x, "y": y, "w": w, "h": h }));
    serde_json::json!({ "screen": screen, "pieces": pieces }).to_string()
}

/// A widget's plugin file, while that plugin has a widget open.
fn plugin_file(app: &tauri::AppHandle, path: &str) -> Option<(Vec<u8>, String)> {
    if path != "_sdk/a2.js" {
        let (id, _) = path.split_once('/')?;
        let open = piece_labels(app)
            .iter()
            .any(|l| crate::plugins::widgets::parse_label(l).is_some_and(|(owner, _)| owner == id));
        if !open {
            return None;
        }
    }
    let response = crate::plugins::serve(app, path);
    if response.status() != 200 {
        return None;
    }
    let kind = response.headers().get("Content-Type")?.to_str().ok()?.to_string();
    Some((response.into_body(), kind))
}

fn hooks(app: tauri::AppHandle) -> Hooks {
    let for_snapshot = app.clone();
    let (for_asset, for_piece, for_layout, for_plugin) = (app.clone(), app.clone(), app.clone(), app.clone());
    let for_details = app.clone();
    Hooks {
        snapshot: Arc::new(move || {
            let Some(state) = for_snapshot.try_state::<AppState>() else { return String::new() };
            // The meter window's own path (`get_dps_snapshot`): cached until
            // new damage arrives, so a watcher costs a clone most ticks.
            let dps = state.dps_calculator.lock().get_dps();
            let look = state.stream_overlay.look();
            let opts = snapshot::ViewOptions::from_settings(|k| state.settings.get(k)).with_look(&look);
            serde_json::to_string(&snapshot::build(&dps, opts, &look)).unwrap_or_default()
        }),
        asset: Arc::new(move |path| meter_asset(&for_asset, path)),
        piece: Arc::new(move |label| piece(&for_piece, label)),
        layout: Arc::new(move || layout_json(&for_layout)),
        plugin_file: Arc::new(move |path| plugin_file(&for_plugin, path)),
        details: Arc::new(move |name, you| details_json(&for_details, name, you)),
        labels: Arc::new(move |requested| {
            let state = app.try_state::<AppState>();
            let meter_lang = state.as_ref().and_then(|s| s.settings.get("dpsMeter.language"));
            let lang = requested
                .or(meter_lang.as_deref())
                .and_then(|l| LANGUAGES.iter().find(|known| known.eq_ignore_ascii_case(l)))
                .copied()
                .unwrap_or("en");
            let data_dir = state.as_ref().and_then(|s| s.i18n_data_dir.clone());
            page_labels(data_dir.as_deref(), lang)
        }),
    }
}

/// A player's Details for the companion app: only one the overlay shows now
/// (so nothing more reaches the network than the overlay already shows), on
/// the targets the meter's Details would read.
fn details_json(app: &tauri::AppHandle, name: &str, you: bool) -> Option<String> {
    let state = app.try_state::<AppState>()?;
    let dps = state.dps_calculator.lock().get_dps();
    let look = state.stream_overlay.look();
    let opts = snapshot::ViewOptions::from_settings(|k| state.settings.get(k)).with_look(&look);
    let shown = snapshot::build(&dps, opts, &look);
    let actor = shown
        .rows
        .iter()
        .find(|r| !r.others && if you { r.you } else { r.name == name })
        .map(|r| r.aid)
        .filter(|&id| id > 0)?;
    let mut targets = dps.detail_target_ids.clone();
    if targets.is_empty() && dps.target_id > 0 {
        targets.push(dps.target_id);
    }
    // Each target once, in order (dedup() only drops neighbouring repeats,
    // and a repeat would add its skills twice).
    let mut seen = std::collections::HashSet::new();
    targets.retain(|&t| t > 0 && seen.insert(t));
    let reader = crate::app::details_reader(&state);
    let per_target: Vec<_> = targets.iter().map(|&t| reader.get_target_details(t, Some(&[actor]))).collect();
    serde_json::to_string(&details::merge(actor, dps.battle_time, &per_target)).ok()
}

/// Overlay class key, its `classes.*` key in the UI text, and English.
const CLASS_LABELS: [(&str, &str, &str); 9] = [
    ("gladiator", "GLADIATOR", "Gladiator"),
    ("templar", "TEMPLAR", "Templar"),
    ("ranger", "RANGER", "Ranger"),
    ("assassin", "ASSASSIN", "Assassin"),
    ("sorcerer", "SORCERER", "Sorcerer"),
    ("cleric", "CLERIC", "Cleric"),
    ("spiritmaster", "ELEMENTALIST", "Spiritmaster"),
    ("chanter", "CHANTER", "Chanter"),
    ("brawler", "FIGHTER", "Brawler"),
];

/// The page's labels, from the UI text for `lang` (one of `LANGUAGES`).
fn page_labels(data_dir: Option<&std::path::Path>, lang: &str) -> PageLabels {
    let load = |lang: &str| -> Option<serde_json::Value> {
        serde_json::from_str(&crate::data_files::read(data_dir, &format!("i18n/ui/{lang}.json"))?).ok()
    };
    let ui = load(lang);
    let en = load("en");
    let text_at = |group: &[&str], key: &str, fallback: &str| -> String {
        [ui.as_ref(), en.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|v| group.iter().fold(v, |v, g| &v[*g])[key].as_str().map(str::to_string))
            .unwrap_or_else(|| fallback.to_string())
    };
    let text = |key: &str, fallback: &str| text_at(&["settings", "streamOverlay"], key, fallback);
    PageLabels {
        lang: lang.to_string(),
        waiting: text("waiting", "Waiting for combat…"),
        reconnecting: text("reconnecting", "Reconnecting to the meter…"),
        dps_suffix: text_at(&["meter"], "dpsSuffix", "/s"),
        classes: CLASS_LABELS
            .iter()
            .map(|(key, ui_key, en)| (key.to_string(), text_at(&["classes"], ui_key, en)))
            .collect(),
        player: text("player", "Player"),
        others: text_at(&["meter"], "others", "Others"),
        identifying: text_at(&["meter"], "identifyingPlayer", "#{id}"),
        metrics: [
            ("dps", "dps", "DPS"),
            ("totalDamage", "total", "DMG"),
            ("damageReceived", "damageReceived", "TAKEN"),
            ("hps", "hps", "HPS"),
            ("totalHeal", "totalHeal", "HEAL"),
            ("stagger", "stagger", "STAG"),
        ]
        .iter()
        .map(|(metric, key, en)| (metric.to_string(), text_at(&["header", "display"], key, en)))
        .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::server::tests::{get, test_hooks};
    use super::*;

    fn settings() -> (Settings, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "a2t-stream-overlay-{}-{}",
            std::process::id(),
            new_token()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        (Settings::new(dir.clone()), dir)
    }

    #[test]
    fn the_server_follows_the_toggle() {
        let (settings, dir) = settings();
        let manager = Manager::new(IpAddr::V4(Ipv4Addr::LOCALHOST));
        settings.set(PORT_KEY, "0");

        let status = manager.sync(&settings, || test_hooks("{}"));
        assert!(!status.enabled && !status.running);
        assert!(manager.local_addr().is_none(), "off by default");

        settings.set(ENABLED_KEY, "true");
        let status = manager.sync(&settings, || test_hooks("{}"));
        assert!(status.running, "{status:?}");
        assert_eq!(status.error, None);
        let addr = manager.local_addr().unwrap();
        let token = settings.get(TOKEN_KEY).unwrap();
        assert_eq!(token.len(), 32);
        assert_eq!(get(addr, &format!("/overlay/snapshot?key={token}")).0, 200);

        // A new key: same server, old links refused.
        regenerate_token(&settings);
        manager.sync(&settings, || panic!("re-keying must not restart the server"));
        let new_token = settings.get(TOKEN_KEY).unwrap();
        assert_ne!(token, new_token);
        assert_eq!(get(addr, &format!("/overlay/snapshot?key={token}")).0, 403);
        assert_eq!(get(addr, &format!("/overlay/snapshot?key={new_token}")).0, 200);

        settings.set(ENABLED_KEY, "false");
        let status = manager.sync(&settings, || test_hooks("{}"));
        assert!(!status.running && status.urls.is_empty());
        assert!(manager.local_addr().is_none());
        assert!(std::net::TcpStream::connect(addr).is_err(), "the port is closed when off");

        settings.flush().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_taken_port_is_reported_not_fatal() {
        let (settings, dir) = settings();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let manager = Manager::new(IpAddr::V4(Ipv4Addr::LOCALHOST));
        settings.set(ENABLED_KEY, "true");
        settings.set(PORT_KEY, &port.to_string());
        let status = manager.sync(&settings, || test_hooks("{}"));
        assert!(status.enabled && !status.running);
        assert!(status.error.is_some());

        // Moving to a free port recovers.
        settings.set(PORT_KEY, "0");
        let status = manager.sync(&settings, || test_hooks("{}"));
        assert!(status.running && status.error.is_none());
        settings.set(ENABLED_KEY, "false");
        manager.sync(&settings, || test_hooks("{}"));
        settings.flush().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn urls_and_addresses() {
        assert_eq!(
            overlay_url(Ipv4Addr::new(192, 168, 1, 20), 18731, "abc"),
            "http://192.168.1.20:18731/overlay?key=abc"
        );
        assert!(is_lan(Ipv4Addr::new(10, 1, 2, 3)));
        assert!(is_lan(Ipv4Addr::new(100, 100, 1, 1)));
        assert!(!is_lan(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_lan(Ipv4Addr::new(8, 8, 8, 8)));
        for ip in lan_ipv4s() {
            assert!(is_lan(ip));
        }
    }

    #[test]
    fn page_labels_come_from_the_ui_text() {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data");
        let de = page_labels(Some(&data), "de");
        let en = page_labels(Some(&data), "en");
        let tr = page_labels(Some(&data), "tr");
        assert_eq!(de.lang, "de");
        assert!(!de.waiting.is_empty() && !en.waiting.is_empty());
        assert_ne!(de.waiting, en.waiting);
        assert_eq!(en.dps_suffix, "/s", "after DPS, as the meter window shows it");
        assert_eq!(en.classes["spiritmaster"], "Spiritmaster");
        assert_eq!(en.classes.len(), 9);
        assert_eq!(en.others, "Others");
        assert_eq!(en.metrics["totalDamage"], "DMG");
        assert_eq!(en.metrics.len(), 6);
        assert_ne!(de.classes["gladiator"], "", "class names in the page's language");
        assert!(LANGUAGES.contains(&"tr"));
        assert_eq!(tr.lang, "tr");
        assert_eq!(tr.waiting, "Savaş bekleniyor…");
        assert_eq!(tr.metrics["totalHeal"], "İYİL.");
        assert_eq!(tr.classes, en.classes);
        let none = page_labels(None, "en");
        assert_eq!(none.waiting, "Waiting for combat…");
    }
}
