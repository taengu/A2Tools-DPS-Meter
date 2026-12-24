//! The stream overlay's HTTP server: a few GET routes, behind a key.
//!
//! Hand-rolled on tokio rather than a web framework: it answers a few fixed
//! paths with GET only, never reads a request body, and closes every
//! connection after its one response. That is a page of code; a framework
//! would be most of a megabyte of dependencies for it.
//!
//! Every request has to carry the key, compared in constant time, or it gets
//! a 403 — before the path is even looked at, so a stranger on the network
//! cannot learn which paths exist. The key comes as `key=<token>` in the
//! query, or as a path prefix, `/overlay/k/<token>/…`: the pages set that as
//! their base, so the stylesheet's fonts and a piece's scripts, which name
//! their files by relative URLs, carry the key too.
//!
//! Routes, after the key:
//! - `/overlay`: the meter (`page.html`); `/overlay/events`, its rows (SSE);
//!   `/overlay/snapshot`, the same once; `/overlay/class/<class>.png`.
//! - `/overlay/meter.css`, `fonts/…`, `assets/…`, `vendor/fonts/…`,
//!   `src/js/….js`: the meter's own stylesheet, fonts and page scripts.
//! - `/overlay/piece/<label>`: another on-screen piece's own page (the
//!   flight power pin, the damage numbers, a plugin widget) with `shim.js`
//!   in place of the app's IPC, fed by `/overlay/bus?piece=<label>` (SSE).
//! - `/overlay/plugin/<id>/…`: a widget's plugin files.
//! - `/overlay/layout`: every piece where it sits on the game's screen, from
//!   `/overlay/layout.json`.
//! - `/overlay/details?name=<shown name>` (or `?you=1`): a shown player's
//!   skill breakdown (JSON), for the companion app's Details.
//! - `/overlay/labels`: the page's words as JSON (class and metric names), for
//!   the companion app; `/overlay/events?client=app` is the app's feed, which
//!   counts it as connected (`app_watchers`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{watch, Semaphore};

use super::snapshot::class_icon;

/// How often the feed asks the meter for a fresh snapshot while anyone watches.
const FEED_INTERVAL: Duration = Duration::from_millis(333);
/// SSE comment sent this often so OBS and any proxy keep the stream open.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(15);
/// A client has this long to send its request line and headers.
const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HEAD: usize = 8 * 1024;
/// Open connections at once. A scene or two in OBS uses one or two.
const MAX_CONNECTIONS: usize = 32;
/// A watcher that takes nothing for this long is dropped: one that stopped
/// reading would otherwise hold its connection forever (#131).
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Companion apps reading the feed now (`/overlay/events?client=app`): the
/// meter can hide its own window while one is (Settings → Streaming).
static APP_WATCHERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many companion apps are reading the feed.
pub fn app_watchers() -> usize {
    APP_WATCHERS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Counts an app's feed for as long as it is open.
struct AppWatcher;

impl AppWatcher {
    fn new() -> Self {
        APP_WATCHERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self
    }
}

impl Drop for AppWatcher {
    fn drop(&mut self) {
        APP_WATCHERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// TCP keepalive on an app's feed. A phone that sleeps or leaves the Wi-Fi
/// sends no FIN, and the ": ping" writes only fail once the send buffer fills,
/// which could take minutes, while "hide the meter while the app is
/// connected" kept the meter hidden; with keepalive the OS ends the
/// connection about a minute after the phone stops answering.
fn keep_alive(stream: &TcpStream) {
    let ka = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(15))
        .with_interval(Duration::from_secs(5));
    if let Err(e) = socket2::SockRef::from(stream).set_tcp_keepalive(&ka) {
        tracing::debug!("Companion app: no TCP keepalive on its feed: {e}");
    }
}

const PAGE: &str = include_str!("page.html");
const LAYOUT_PAGE: &str = include_str!("layout.html");
const SHIM: &str = include_str!("shim.js");

/// The meter page's and the layout page's policy: their own files, and the
/// game's own icon CDN (skillIcons.js: Damage Numbers' skill icons, fetched
/// and shown as blob: images), which OBS refused, so no icon showed.
const PAGE_CSP: &str = "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; \
                        img-src 'self' data: blob: https://a2tools.app https://assets.playnccdn.com; font-src 'self' data:; \
                        connect-src 'self' https://a2tools.app https://assets.playnccdn.com; frame-src 'self'; \
                        base-uri 'self'; form-action 'none'";
/// A plugin's files: its own scripts, no network, no frames (as in the app).
const PLUGIN_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
                          img-src 'self' data:; font-src 'self' data:; connect-src 'none'; frame-src 'none'; \
                          base-uri 'none'; form-action 'none'";

/// The meter's current view as JSON (`snapshot::build`, serialised).
pub type SnapshotFn = Arc<dyn Fn() -> String + Send + Sync>;
/// The page's labels for a requested language (`None` = the meter's own).
pub type LabelsFn = Arc<dyn Fn(Option<&str>) -> PageLabels + Send + Sync>;

/// A file of the meter's own by path (one `asset_allowed` passed, or a
/// piece's page).
pub type AssetFn = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;
/// An on-screen piece by window label, if it can be shown.
pub type PieceFn = Arc<dyn Fn(&str) -> Option<Piece> + Send + Sync>;
/// One player's skill breakdown for the companion app, as JSON, by the name
/// the overlay shows (or yourself, `true`); `None`: no such row shown.
pub type DetailsFn = Arc<dyn Fn(&str, bool) -> Option<String> + Send + Sync>;
/// Where every piece is on the game's screen, as JSON.
pub type LayoutFn = Arc<dyn Fn() -> String + Send + Sync>;
/// A plugin widget's file (`<id>/<path>` or `_sdk/a2.js`): body and type.
pub type PluginFileFn = Arc<dyn Fn(&str) -> Option<(Vec<u8>, String)> + Send + Sync>;

/// What the server needs from the app.
#[derive(Clone)]
pub struct Hooks {
    pub snapshot: SnapshotFn,
    pub labels: LabelsFn,
    pub asset: AssetFn,
    pub piece: PieceFn,
    pub layout: LayoutFn,
    pub plugin_file: PluginFileFn,
    pub details: DetailsFn,
}

/// A piece's page and what it may hear.
#[derive(Debug, Clone)]
pub struct Piece {
    /// Its page among the meter's files (`fp-pin.html`).
    pub page: String,
    /// The events it listens for, passed on from the bus.
    pub events: Vec<String>,
    /// Handed to the page as `window.__A2_STREAM__` (`shim.js` reads it).
    pub config: serde_json::Value,
}

/// The paths of the meter's own files a page may load: its stylesheet, the
/// fonts that names, the bundled webfonts and the pages' scripts. Plain file
/// names only, nothing that climbs out of a folder.
pub fn asset_allowed(path: &str) -> bool {
    let name_ok = |n: &str| {
        !n.is_empty() && !n.starts_with('.') && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["meter.css"] => true,
        ["fonts", f] | ["assets", f] => name_ok(f) && f.ends_with(".woff2"),
        ["vendor", "fonts", dir, "index.css"] => name_ok(dir),
        ["vendor", "fonts", dir, "files", f] => name_ok(dir) && name_ok(f) && f.ends_with(".woff2"),
        ["src", "js", f] => name_ok(f) && f.ends_with(".js"),
        // Damage Numbers' skill icons and names, and the pages' words.
        ["data", "skill_icons.json"] => true,
        ["i18n", kind, f] => name_ok(kind) && name_ok(f) && f.ends_with(".json"),
        _ => false,
    }
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "woff2" => "font/woff2",
        "png" => "image/png",
        "html" => "text/html; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// A page with its base set to the key's path (so every relative URL in it
/// carries the key), more for its head, and root-relative URLs made relative.
fn with_base(html: &str, key: &str, head: &str) -> String {
    let html = html.replace("src=\"/", "src=\"").replace("href=\"/", "href=\"");
    let inject = format!("<base href=\"/overlay/k/{key}/\">{head}");
    match html.find("<head>") {
        Some(at) => format!("{}{inject}{}", &html[..at + 6], &html[at + 6..]),
        None => format!("{inject}{html}"),
    }
}

/// JSON for an inline script: nothing in it can close the element.
fn script_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".into()).replace('<', "\\u003c")
}

#[derive(Debug, Clone, Serialize)]
pub struct PageLabels {
    pub lang: String,
    pub waiting: String,
    pub reconnecting: String,
    /// After a DPS figure, as the meter window shows it ("/s").
    #[serde(rename = "dpsSuffix")]
    pub dps_suffix: String,
    /// Class key to class name, for a row that has no name.
    pub classes: std::collections::BTreeMap<String, String>,
    /// For another player whose class is not known yet.
    pub player: String,
    /// Everyone outside your party, as one row.
    pub others: String,
    /// A row not named yet: `#{id}`.
    pub identifying: String,
    /// The metrics' short names (the meter's metric button).
    pub metrics: std::collections::BTreeMap<String, String>,
}

/// Constant-time comparison of a presented key with the real one. Length is
/// not secret (every key is the same length); the contents are.
pub fn key_matches(given: &str, expected: &str) -> bool {
    let (a, b) = (given.as_bytes(), expected.as_bytes());
    if expected.is_empty() || a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

struct Shared {
    key: RwLock<String>,
    hooks: Hooks,
    feed: watch::Sender<Arc<str>>,
    slots: Semaphore,
}

/// A running server. Dropping it shuts it down; `stop` also waits until the
/// port is free again, so the same port can be bound straight after.
pub struct RunningServer {
    addr: SocketAddr,
    shared: Arc<Shared>,
    shutdown: watch::Sender<bool>,
    closed: Option<std::sync::mpsc::Receiver<()>>,
}

impl RunningServer {
    /// Bind `addr` and serve. Binding happens here, synchronously, so a port
    /// that is taken is reported to the caller rather than lost in a task.
    pub fn start(addr: SocketAddr, key: String, hooks: Hooks) -> std::io::Result<Self> {
        let listener = std::net::TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;

        let (feed, _) = watch::channel::<Arc<str>>(Arc::from(""));
        let shared = Arc::new(Shared {
            key: RwLock::new(key),
            hooks,
            feed,
            slots: Semaphore::new(MAX_CONNECTIONS),
        });
        let (shutdown, _) = watch::channel(false);
        let (closed_tx, closed_rx) = std::sync::mpsc::channel::<()>();

        let accept_shared = shared.clone();
        let mut accept_stop = shutdown.subscribe();
        let conn_stop = shutdown.subscribe();
        tauri::async_runtime::spawn(async move {
            let listener = match tokio::net::TcpListener::from_std(listener) {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!("Stream overlay: listener failed: {e}");
                    let _ = closed_tx.send(());
                    return;
                }
            };
            loop {
                tokio::select! {
                    _ = accept_stop.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else { continue };
                        let shared = accept_shared.clone();
                        let stop = conn_stop.clone();
                        tauri::async_runtime::spawn(async move {
                            let Ok(_slot) = shared.slots.try_acquire() else {
                                let mut stream = stream;
                                let _ = respond(&mut stream, 503, "text/plain; charset=utf-8", &[], b"busy").await;
                                return;
                            };
                            handle(stream, &shared, stop).await;
                        });
                    }
                }
            }
            drop(listener);
            let _ = closed_tx.send(());
        });

        let feed_shared = shared.clone();
        let mut feed_stop = shutdown.subscribe();
        tauri::async_runtime::spawn(async move {
            let mut tick = tokio::time::interval(FEED_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = feed_stop.changed() => break,
                    _ = tick.tick() => {}
                }
                // Nobody watching: do not touch the meter at all.
                if feed_shared.feed.receiver_count() == 0 {
                    continue;
                }
                let make = feed_shared.hooks.snapshot.clone();
                let Ok(json) = tokio::task::spawn_blocking(move || make()).await else { continue };
                if &**feed_shared.feed.borrow() != json.as_str() {
                    feed_shared.feed.send_replace(Arc::from(json));
                }
            }
        });

        Ok(Self { addr, shared, shutdown, closed: Some(closed_rx) })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Swap the key. Pages still open with the old one are cut off within a
    /// second, and cannot reconnect.
    pub fn set_key(&self, key: String) {
        *self.shared.key.write() = key;
    }

    /// Shut down and wait (briefly) for the port to be released.
    pub fn stop(mut self) {
        let _ = self.shutdown.send(true);
        if let Some(closed) = self.closed.take() {
            let _ = closed.recv_timeout(Duration::from_secs(2));
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
}

impl Request {
    fn param(&self, name: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

async fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            buf.truncate(end);
            return String::from_utf8(buf).ok();
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
    }
}

fn parse_request(head: &str) -> Option<Request> {
    let line = head.lines().next()?;
    let mut parts = line.split(' ');
    let method = parts.next()?.to_string();
    let target = parts.next()?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let decode = |s: &str| {
                urlencoding::decode(&s.replace('+', " ")).map(|c| c.into_owned()).unwrap_or_default()
            };
            (decode(k), decode(v))
        })
        .collect();
    Some(Request { method, path: path.to_string(), query })
}

async fn handle(mut stream: TcpStream, shared: &Shared, stop: watch::Receiver<bool>) {
    let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut stream)).await {
        Ok(Some(head)) => head,
        _ => return,
    };
    let Some(req) = parse_request(&head) else {
        let _ = respond(&mut stream, 400, "text/plain; charset=utf-8", &[], b"bad request").await;
        return;
    };
    if req.method != "GET" {
        let _ = respond(&mut stream, 405, "text/plain; charset=utf-8", &[("Allow", "GET")], b"GET only").await;
        return;
    }
    // The key from the path (`/overlay/k/<key>/…`), else from the query.
    let (given, path) = match req.path.strip_prefix("/overlay/k/") {
        Some(rest) => {
            let (key, rest) = rest.split_once('/').unwrap_or((rest, ""));
            (key.to_string(), format!("/overlay/{rest}"))
        }
        None => (req.param("key").unwrap_or("").to_string(), req.path.clone()),
    };
    if !key_matches(&given, &shared.key.read()) {
        let _ = respond(&mut stream, 403, "text/plain; charset=utf-8", &[], b"forbidden").await;
        return;
    }
    let page_csp = [("Content-Security-Policy", PAGE_CSP)];

    match path.as_str() {
        "/overlay" | "/overlay/" => {
            let labels = (shared.hooks.labels)(req.param("lang"));
            // The key went through `key_matches`, so it is the real one: hex.
            let body = with_base(PAGE, &given, "").replace("__OVERLAY_CONFIG__", &script_json(&labels));
            let _ = respond(&mut stream, 200, "text/html; charset=utf-8", &page_csp, body.as_bytes()).await;
        }
        "/overlay/layout" => {
            let body = with_base(LAYOUT_PAGE, &given, "");
            let _ = respond(&mut stream, 200, "text/html; charset=utf-8", &page_csp, body.as_bytes()).await;
        }
        "/overlay/layout.json" => {
            let make = shared.hooks.layout.clone();
            let json = tokio::task::spawn_blocking(move || make()).await.unwrap_or_default();
            let _ = respond(&mut stream, 200, "application/json", &[], json.as_bytes()).await;
        }
        "/overlay/shim.js" => {
            let _ = respond(&mut stream, 200, content_type("x.js"), &[], SHIM.as_bytes()).await;
        }
        "/overlay/bus" => {
            let piece = req.param("piece").and_then(|label| (shared.hooks.piece)(label).map(|p| (label.to_string(), p)));
            match piece {
                Some((label, piece)) => bus(stream, shared, given, label, piece.events, stop).await,
                None => {
                    let _ = respond(&mut stream, 404, "text/plain; charset=utf-8", &[], b"not found").await;
                }
            }
        }
        "/overlay/snapshot" => {
            let make = shared.hooks.snapshot.clone();
            let json = tokio::task::spawn_blocking(move || make()).await.unwrap_or_default();
            let _ = respond(&mut stream, 200, "application/json", &[], json.as_bytes()).await;
        }
        "/overlay/details" => {
            let you = req.param("you") == Some("1");
            let name = req.param("name").unwrap_or("").to_string();
            let make = shared.hooks.details.clone();
            let json = if you || !name.is_empty() {
                tokio::task::spawn_blocking(move || make(&name, you)).await.ok().flatten()
            } else {
                None
            };
            match json {
                Some(json) => {
                    let _ = respond(&mut stream, 200, "application/json", &[], json.as_bytes()).await;
                }
                None => {
                    let _ = respond(&mut stream, 404, "text/plain; charset=utf-8", &[], b"not found").await;
                }
            }
        }
        "/overlay/labels" => {
            let labels = (shared.hooks.labels)(req.param("lang"));
            let json = serde_json::to_string(&labels).unwrap_or_else(|_| "{}".into());
            let _ = respond(&mut stream, 200, "application/json", &[], json.as_bytes()).await;
        }
        "/overlay/events" => {
            let app = req.param("client") == Some("app");
            if app {
                keep_alive(&stream);
            }
            let _watcher = app.then(AppWatcher::new);
            events(stream, shared, given, stop).await
        }
        path => match file(shared, path, &given).await {
            Some((kind, csp, body)) => {
                let with_csp;
                let extra: &[(&str, &str)] = match csp {
                    Some(csp) => {
                        with_csp = [("Content-Security-Policy", csp)];
                        &with_csp
                    }
                    None => &[],
                };
                let _ = respond(&mut stream, 200, &kind, extra, &body).await;
            }
            None => {
                let _ = respond(&mut stream, 404, "text/plain; charset=utf-8", &[], b"not found").await;
            }
        },
    }
}

/// A file under `/overlay/`: a class icon, one of the meter's own files, a
/// piece's page, or a widget's plugin file. Type, policy (for pages), body.
async fn file(shared: &Shared, path: &str, key: &str) -> Option<(String, Option<&'static str>, Vec<u8>)> {
    let rest = path.strip_prefix("/overlay/")?;
    if let Some(png) = rest.strip_prefix("class/").and_then(|p| p.strip_suffix(".png")).and_then(class_icon) {
        return Some(("image/png".into(), None, png.to_vec()));
    }
    if let Some(label) = rest.strip_prefix("piece/") {
        let piece = (shared.hooks.piece)(label)?;
        let asset = shared.hooks.asset.clone();
        let page_path = piece.page.clone();
        let page = tokio::task::spawn_blocking(move || asset(&page_path)).await.ok()??;
        let page = String::from_utf8(page).ok()?;
        let mut config = piece.config;
        if let Some(obj) = config.as_object_mut() {
            obj.insert("piece".into(), label.into());
            obj.insert("events".into(), piece.events.into());
        }
        // OBS draws only the piece: no editing outline, no pointer.
        let head = format!(
            "<style>html,body{{background:transparent!important;cursor:default!important}}\
             body.layoutEditing{{border:0!important;background:transparent!important}}</style>\
             <script>window.__A2_STREAM__={};</script><script src=\"shim.js\"></script>",
            script_json(&config)
        );
        return Some((content_type("x.html").into(), Some(PAGE_CSP), with_base(&page, key, &head).into_bytes()));
    }
    if let Some(plugin_path) = rest.strip_prefix("plugin/") {
        let get = shared.hooks.plugin_file.clone();
        let wanted = plugin_path.to_string();
        let (body, kind) = tokio::task::spawn_blocking(move || get(&wanted)).await.ok()??;
        // The SDK by a path under this one, so it carries the key.
        let body = if kind.starts_with("text/html") {
            String::from_utf8_lossy(&body)
                .replace("\"/_sdk/a2.js\"", "\"../_sdk/a2.js\"")
                .replace("'/_sdk/a2.js'", "'../_sdk/a2.js'")
                .into_bytes()
        } else {
            body
        };
        return Some((kind, Some(PLUGIN_CSP), body));
    }
    if asset_allowed(rest) {
        let asset = shared.hooks.asset.clone();
        let wanted = rest.to_string();
        let body = tokio::task::spawn_blocking(move || asset(&wanted)).await.ok()??;
        return Some((content_type(rest).into(), None, body));
    }
    None
}

/// Server-Sent Events for one piece's page: the bus events it listens for,
/// those sent to every page or to its own window. Ends like `events`.
async fn bus(
    mut stream: TcpStream,
    shared: &Shared,
    key: String,
    label: String,
    wanted: Vec<String>,
    mut stop: watch::Receiver<bool>,
) {
    if !send(&mut stream, SSE_HEAD.as_bytes()).await {
        return;
    }
    let (kept, mut rx) = super::bus::subscribe();
    let mine = |e: &super::bus::BusEvent| {
        wanted.iter().any(|w| *w == e.event) && e.target.as_deref().is_none_or(|t| t == label)
    };
    for e in kept.iter().filter(|e| mine(e)) {
        if !send(&mut stream, format!("data: {}\n\n", e.frame()).as_bytes()).await {
            return;
        }
    }
    let mut check = tokio::time::interval(Duration::from_secs(1));
    let mut since_beat = Duration::ZERO;
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            got = rx.recv() => match got {
                Ok(e) => {
                    if mine(&e) && !send(&mut stream, format!("data: {}\n\n", e.frame()).as_bytes()).await {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            },
            _ = check.tick() => {
                if !key_matches(&key, &shared.key.read()) {
                    return;
                }
                since_beat += Duration::from_secs(1);
                if since_beat >= HEARTBEAT_EVERY {
                    since_beat = Duration::ZERO;
                    if !send(&mut stream, b": ping\n\n").await {
                        return;
                    }
                }
            }
        }
    }
}

/// Server-Sent Events: the snapshot whenever it changes, a comment now and
/// then to keep the stream alive. Ends when the key changes, the server
/// stops, or the client goes away.
const SSE_HEAD: &str = "HTTP/1.1 200 OK\r\n\
                        Content-Type: text/event-stream; charset=utf-8\r\n\
                        Cache-Control: no-store\r\n\
                        X-Content-Type-Options: nosniff\r\n\
                        Referrer-Policy: no-referrer\r\n\
                        Connection: close\r\n\r\n\
                        retry: 2000\n\n";

async fn events(mut stream: TcpStream, shared: &Shared, key: String, mut stop: watch::Receiver<bool>) {
    if !send(&mut stream, SSE_HEAD.as_bytes()).await {
        return;
    }
    let mut feed = shared.feed.subscribe();
    let mut last_sent = String::new();
    let mut check = tokio::time::interval(Duration::from_secs(1));
    let mut since_beat = Duration::ZERO;
    loop {
        let current: Arc<str> = feed.borrow_and_update().clone();
        if !current.is_empty() && *current != *last_sent {
            let frame = format!("data: {current}\n\n");
            if !send(&mut stream, frame.as_bytes()).await {
                return;
            }
            last_sent = current.to_string();
        }
        tokio::select! {
            _ = stop.changed() => return,
            changed = feed.changed() => if changed.is_err() { return },
            _ = check.tick() => {
                if !key_matches(&key, &shared.key.read()) {
                    return;
                }
                since_beat += Duration::from_secs(1);
                if since_beat >= HEARTBEAT_EVERY {
                    since_beat = Duration::ZERO;
                    if !send(&mut stream, b": ping\n\n").await {
                        return;
                    }
                }
            }
        }
    }
}

/// Write it all within `WRITE_TIMEOUT`.
async fn send(stream: &mut TcpStream, bytes: &[u8]) -> bool {
    matches!(tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(bytes)).await, Ok(Ok(())))
}

async fn respond(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    extra: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Service Unavailable",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Connection: close\r\n",
        body.len()
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Read, Write};

    pub fn test_hooks(json: &'static str) -> Hooks {
        Hooks {
            snapshot: Arc::new(move || json.to_string()),
            labels: Arc::new(|lang| PageLabels {
                lang: lang.unwrap_or("en").to_string(),
                waiting: "Waiting <b>".into(),
                reconnecting: "Reconnecting".into(),
                dps_suffix: "/s".into(),
                classes: Default::default(),
                player: "Player".into(),
                others: "Others".into(),
                identifying: "#{id}".into(),
                metrics: Default::default(),
            }),
            asset: Arc::new(|path| match path {
                "meter.css" => Some(b".meter{}".to_vec()),
                "fp-pin.html" => Some(b"<html><head><script src=\"/src/js/fpPin.js\"></script></head></html>".to_vec()),
                _ => None,
            }),
            piece: Arc::new(|label| {
                (label == "fp-pin").then(|| Piece {
                    page: "fp-pin.html".into(),
                    events: vec!["flight-power".into()],
                    config: serde_json::json!({}),
                })
            }),
            layout: Arc::new(|| r#"{"pieces":[]}"#.to_string()),
            plugin_file: Arc::new(|path| {
                (path == "demo/widget.html")
                    .then(|| (b"<script src=\"/_sdk/a2.js\"></script>".to_vec(), "text/html; charset=utf-8".to_string()))
            }),
            details: Arc::new(|name, you| (you || name == "Alpha").then(|| r#"{"skills":[]}"#.to_string())),
        }
    }

    /// One plain blocking request; returns the status code and the body.
    pub fn get(addr: SocketAddr, target: &str) -> (u16, String) {
        request(addr, &format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n"))
    }

    fn request(addr: SocketAddr, raw: &str) -> (u16, String) {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        let text = String::from_utf8_lossy(&out).to_string();
        let status = text.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
        (status, body)
    }

    fn local() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    #[test]
    fn keys_compare_whole_and_exactly() {
        assert!(key_matches("abc123", "abc123"));
        assert!(!key_matches("abc124", "abc123"));
        assert!(!key_matches("abc12", "abc123"));
        assert!(!key_matches("abc1234", "abc123"));
        assert!(!key_matches("", ""), "an unset key opens nothing");
        assert!(!key_matches("ABC123", "abc123"));
    }

    #[test]
    fn every_route_wants_the_key_and_get() {
        let server = RunningServer::start(local(), "k3y".into(), test_hooks(r#"{"v":1}"#)).unwrap();
        let addr = server.local_addr();
        assert_eq!(get(addr, "/overlay").0, 403);
        assert_eq!(get(addr, "/overlay?key=nope").0, 403);
        assert_eq!(get(addr, "/overlay/snapshot?key=k3").0, 403);
        assert_eq!(get(addr, "/anything").0, 403, "unknown paths do not answer without the key");
        assert_eq!(get(addr, "/anything?key=k3y").0, 404);
        assert_eq!(request(addr, "POST /overlay?key=k3y HTTP/1.1\r\nContent-Length: 0\r\n\r\n").0, 405);

        let (status, body) = get(addr, "/overlay/snapshot?key=k3y");
        assert_eq!((status, body.as_str()), (200, r#"{"v":1}"#));

        let (status, page) = get(addr, "/overlay?key=k3y&lang=de");
        assert_eq!(status, 200);
        assert!(page.contains(r#""lang":"de""#));
        assert!(page.contains(r"Waiting \u003cb>"), "labels cannot break out of the script");
        assert!(!page.contains("Waiting <b>"));
        assert!(!page.contains("__OVERLAY_CONFIG__"));

        let (status, png) = get(addr, "/overlay/class/cleric.png?key=k3y");
        assert_eq!(status, 200);
        assert!(png.len() > 8);
        assert_eq!(get(addr, "/overlay/class/../x.png?key=k3y").0, 404);

        // The key as a path prefix, which the pages use as their base.
        assert_eq!(get(addr, "/overlay/k/k3y/meter.css").1, ".meter{}");
        assert_eq!(get(addr, "/overlay/k/nope/meter.css").0, 403);
        assert_eq!(get(addr, "/overlay/k/k3y/fonts/../secret.woff2").0, 404);
        let (status, page) = get(addr, "/overlay/k/k3y/");
        assert_eq!(status, 200);
        assert!(page.contains(r#"<base href="/overlay/k/k3y/">"#), "{page}");

        // A piece's own page, with the shim in place of the app.
        let (status, pin) = get(addr, "/overlay/piece/fp-pin?key=k3y");
        assert_eq!(status, 200);
        assert!(pin.contains(r#"src="shim.js""#) && pin.contains(r#"src="src/js/fpPin.js""#), "{pin}");
        assert!(pin.contains(r#""piece":"fp-pin""#) && pin.contains(r#""events":["flight-power"]"#), "{pin}");
        assert_eq!(get(addr, "/overlay/piece/main?key=k3y").0, 404);
        assert_eq!(get(addr, "/overlay/bus?key=k3y&piece=nope").0, 404);
        assert!(get(addr, "/overlay/k/k3y/shim.js").1.contains("__TAURI__"));
        assert_eq!(get(addr, "/overlay/k/k3y/layout.json").1, r#"{"pieces":[]}"#);
        assert!(get(addr, "/overlay/k/k3y/layout").1.contains("layout.json"));

        // A widget's plugin page loads the SDK under the key's path.
        let (status, widget) = get(addr, "/overlay/k/k3y/plugin/demo/widget.html");
        assert_eq!(status, 200);
        assert!(widget.contains(r#"src="../_sdk/a2.js""#), "{widget}");
        assert_eq!(get(addr, "/overlay/k/k3y/plugin/demo/other.html").0, 404);
        server.stop();
    }

    #[test]
    fn only_the_meters_own_files_are_served() {
        for ok in ["meter.css", "fonts/Saira.woff2", "assets/Inter-latin-Dx4kXJAl.woff2",
                   "vendor/fonts/pretendard/index.css", "vendor/fonts/pretendard/files/PretendardVariable.woff2",
                   "src/js/fpPin.js", "data/skill_icons.json", "i18n/ui/en.json", "i18n/skills/ko.json"] {
            assert!(asset_allowed(ok), "{ok}");
        }
        for bad in ["../meter.css", "fonts/../../x.woff2", "fonts/.woff2", "src/js/a/b.js", "src/js/x.html",
                    "settings.json", "vendor/fonts/../index.css", "assets/x.png", "",
                    "data/abnormals.json", "i18n/../settings.json", "i18n/ui/en.js"] {
            assert!(!asset_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn a_piece_hears_its_own_events_from_the_bus() {
        super::super::bus::set_active(true);
        let server = RunningServer::start(local(), "k".into(), test_hooks("{}")).unwrap();
        super::super::bus::publish(None, "flight-power", r#"{"fp":5}"#, true);
        let mut s = std::net::TcpStream::connect(server.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(b"GET /overlay/k/k/bus?piece=fp-pin HTTP/1.1\r\n\r\n").unwrap();
        let mut got = String::new();
        let mut buf = [0u8; 512];
        while !got.contains(r#""p":{"fp":5}"#) {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "stream closed early: {got}");
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(got.contains(r#"data: {"e":"flight-power","p":{"fp":5}}"#), "{got}");
        server.stop();
    }

    #[test]
    fn a_new_key_shuts_out_the_old_one() {
        let server = RunningServer::start(local(), "old".into(), test_hooks("{}")).unwrap();
        let addr = server.local_addr();
        assert_eq!(get(addr, "/overlay/snapshot?key=old").0, 200);
        server.set_key("new".into());
        assert_eq!(get(addr, "/overlay/snapshot?key=old").0, 403);
        assert_eq!(get(addr, "/overlay/snapshot?key=new").0, 200);
        server.stop();
    }

    #[test]
    fn the_event_stream_pushes_the_snapshot() {
        let server = RunningServer::start(local(), "k".into(), test_hooks(r#"{"rows":[]}"#)).unwrap();
        let mut s = std::net::TcpStream::connect(server.local_addr()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(b"GET /overlay/events?key=k HTTP/1.1\r\n\r\n").unwrap();
        let mut got = String::new();
        let mut buf = [0u8; 512];
        while !got.contains("data: ") || !got.ends_with("\n\n") {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "stream closed early: {got}");
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(got.starts_with("HTTP/1.1 200 OK"));
        assert!(got.contains("text/event-stream"));
        assert!(got.contains(r#"data: {"rows":[]}"#));
        server.stop();
        // The stream ends with the server.
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest);
    }
}
