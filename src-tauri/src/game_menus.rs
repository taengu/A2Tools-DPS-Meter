//! Whether a game menu is open: the inventory, the map, Esc, a dialog. The
//! game sends no packet for most of them (see the menu packets notes), but it
//! shows the mouse cursor while one is open and hides it while you play (the
//! mouse turns the camera). So, while AION2 is the front window, the cursor's
//! visibility (`window_detector::cursor_shown`: Windows, and Linux under X11/XWayland) is the
//! menu state. Holding Alt for a free cursor shows it too: while Alt is held
//! it isn't a menu, so the overlays stay up to be clicked (and a menu open
//! with Alt held shows them while it is). Typing in chat shows it as well.
//!
//! A thread looks every `POLL`; the state is trusted only once the game has
//! been in front for `SETTLE`, so switching to it doesn't flicker anything.
//! Each change is logged ("Game cursor: ..."), which is how this was checked
//! against the real game before overlays were hidden by it.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::Manager;

use crate::app::AppState;
use crate::platform::window_detector;

/// "true": every overlay (the layout editor's pieces) hides while a game
/// menu is open. Off unless turned on.
pub const ENABLED_KEY: &str = "dpsMeter.hideForGameMenus";

const POLL: Duration = Duration::from_millis(100);
const SETTLE: Duration = Duration::from_millis(300);

static MENU_OPEN: AtomicBool = AtomicBool::new(false);
/// What plugins were last told (the "gameMenu" event): 0 not known (the game
/// not in front, or Alt held), 1 no menu, 2 a menu open.
static FOR_PLUGINS: AtomicU8 = AtomicU8::new(0);
/// How long a menu state holds before plugins hear it: the cursor flickers
/// for a frame or two as the game changes screens.
const PLUGIN_DEBOUNCE: Duration = Duration::from_millis(250);

/// A game menu as plugins hear it ("gameMenu", meter 2.1.12 on): `Some(true)`
/// with one open (the game's cursor showing, the game in front: typing in
/// chat counts too), `Some(false)` without, `None` while not known (the game
/// not in front, or Alt held for a free cursor). Read-only, whatever the
/// "Hide overlays for game menus" setting.
pub fn for_plugins() -> Option<bool> {
    match FOR_PLUGINS.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}
/// Whether Alt can be read while the game is in front, as last looked at
/// (`window_detector::alt_readable`): 0 not known, 1 yes, 2 no.
static ALT_READABLE: AtomicU8 = AtomicU8::new(0);

/// Whether holding Alt can be told from a menu here: `Some(false)` on
/// Windows when the game runs as administrator and the meter doesn't, so
/// Settings says Run as administrator is needed for it. `None` until the
/// game has been in front once.
pub fn alt_readable() -> Option<bool> {
    match ALT_READABLE.load(Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// For Settings: `alt_readable`.
#[tauri::command]
pub fn game_menus_alt_readable() -> Option<bool> {
    alt_readable()
}

/// Whether a game menu is open now (the game in front, its cursor showing).
pub fn menu_open() -> bool {
    MENU_OPEN.load(Ordering::Relaxed)
}

/// Start watching, once. `on_change` hears each change of `menu_open`.
/// `on_plugins` hears `for_plugins` each time it changes.
pub fn start(on_change: impl Fn(bool) + Send + 'static, on_plugins: impl Fn(Option<bool>) + Send + 'static) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // Nothing to read on this OS: never a menu.
    if window_detector::cursor_shown().is_none() {
        tracing::info!("Game menus: the cursor cannot be read here; overlays are not hidden for menus");
        return;
    }
    let _ = std::thread::Builder::new().name("game-menus".into()).spawn(move || {
        let mut front_since: Option<Instant> = None;
        let mut logged: Option<(bool, bool, bool)> = None;
        // The plugins' state seen now, and since when.
        let mut seen: (Option<bool>, Instant) = (None, Instant::now());
        loop {
            std::thread::sleep(POLL);
            let front = window_detector::is_aion2_foreground();
            // Each time the game comes to the front (it may have been
            // started again, as administrator or not).
            if front && front_since.is_none() {
                let readable = window_detector::alt_readable();
                let code = match readable {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                if ALT_READABLE.swap(code, Ordering::Relaxed) != code && readable == Some(false) {
                    tracing::info!(
                        "Game menus: Alt can't be read while the game is in front (it runs as administrator,                          the meter doesn't), so holding Alt hides overlays like a menu; Run as administrator fixes it"
                    );
                }
            }
            front_since = if front { front_since.or(Some(Instant::now())) } else { None };
            let shown = window_detector::cursor_shown().unwrap_or(false);
            let alt = shown && window_detector::alt_held().unwrap_or(false);
            if logged != Some((front, shown, alt)) {
                logged = Some((front, shown, alt));
                tracing::info!(
                    "Game cursor: {}{} ({})",
                    if shown { "shown" } else { "hidden" },
                    if alt { ", Alt held" } else { "" },
                    if front { "the game in front" } else { "another window in front" }
                );
            }
            let settled = front_since.is_some_and(|t| t.elapsed() >= SETTLE);
            let open = settled && shown && !alt;
            if MENU_OPEN.swap(open, Ordering::Relaxed) != open {
                tracing::info!("Game menus: {}", if open { "open, overlays hide" } else { "closed" });
                on_change(open);
            }
            let state = (settled && !alt).then_some(shown);
            if state != seen.0 {
                seen = (state, Instant::now());
            }
            let code = match state {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            };
            if seen.1.elapsed() >= PLUGIN_DEBOUNCE && FOR_PLUGINS.swap(code, Ordering::Relaxed) != code {
                on_plugins(state);
            }
        }
    });
}

/// The windows hidden for a menu, to show again when it closes: only those,
/// so a window another rule hid meanwhile stays as that rule left it.
fn hidden() -> &'static Mutex<Vec<String>> {
    static HIDDEN: std::sync::OnceLock<Mutex<Vec<String>>> = std::sync::OnceLock::new();
    HIDDEN.get_or_init(Mutex::default)
}

fn enabled(app: &tauri::AppHandle) -> bool {
    app.try_state::<AppState>()
        .and_then(|s| s.settings.get(ENABLED_KEY))
        .as_deref()
        == Some("true")
}

/// Whether the overlays are hidden for a menu now. The meter's own rules that
/// bring it back (the game in front, auto-hide, AION2 open again) wait while
/// this is so: on KDE hiding the windows moves the focus, and the meter came
/// straight back 300 ms after each menu opened (CachyOS VM, 2026-12-03).
pub fn hiding(app: &tauri::AppHandle) -> bool {
    menu_open() && enabled(app) && !crate::layout::editing()
}

/// Hide the overlays for an open menu, or show again those it hid: on each
/// change of `menu_open`, and when the setting changes. Never while the
/// layout is being edited.
pub fn apply(app: &tauri::AppHandle) {
    let hide = hiding(app);
    let mut list = hidden().lock().unwrap_or_else(|p| p.into_inner());
    if hide {
        for window in crate::layout::pieces(app) {
            // A plugin set to stay up for menus (Settings → Plugins).
            if crate::plugins::shows_in_menus(app, window.label()) {
                continue;
            }
            crate::platform::window::hide_in_place(&window);
            list.push(window.label().to_string());
        }
        return;
    }
    if list.is_empty() {
        return;
    }
    for label in list.drain(..) {
        if let Some(window) = app.get_webview_window(&label) {
            if !crate::platform::window::reveal_in_place(&window) {
                crate::platform::window::show_on_top_without_focus(&window);
            }
        }
    }
    drop(list);
    // Click-through and the like, as each piece had them.
    crate::layout::apply_locks(app);
}
