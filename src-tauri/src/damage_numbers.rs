//! Damage Numbers: your hits (and your summons') as numbers that pop up and
//! drift over the game, with the skill's icon and its hit labels (Crit, Back,
//! Perfect, Double hit, ×N). A window of its own (`damage-numbers.html`),
//! placed where the player drags it, like the flight power pin: it never
//! takes focus, keeps where it was left, lets every click through to the
//! game and is moved only in the layout editor. Settings → Damage Numbers turns it on
//! (`ENABLED_KEY`) and sets it up (the setting
//! `dpsMeter.damageNumbersOptions`, JSON read by its page: damageNumbersOptions.js).
//!
//! While it is open, `DataStorage` keeps your hits (`want_own_hits`) and a
//! thread hands them to its page every `SEND_EVERY` as one `damage-hits`
//! batch; closed, nothing is kept.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{Emitter, Manager};

use crate::app::AppState;

pub const LABEL: &str = "damage-numbers";
/// "true" turns it on.
pub const ENABLED_KEY: &str = "dpsMeter.damageNumbers";
const PLACE_KEY: &str = "dpsMeter.damageNumbersPlace";
const WIDTH: f64 = 360.0;
const HEIGHT: f64 = 400.0;
/// How often its page gets the hits since the last batch: about two frames
/// at 60 fps, so a number shows within ~33 ms of its hit.
const SEND_EVERY: Duration = Duration::from_millis(33);

fn setting(app: &tauri::AppHandle, key: &str) -> Option<String> {
    app.try_state::<AppState>()?.settings.get(key)
}

/// Click-through, always, but while the layout is edited: numbers over the
/// game must never catch a click meant for it, locked meter or not. Placed
/// with the layout editor (Settings' Place on screen).
fn locked(_app: &tauri::AppHandle) -> bool {
    !crate::layout::editing()
}

fn saved_place(app: &tauri::AppHandle) -> Option<(i32, i32)> {
    let value = setting(app, PLACE_KEY)?;
    let (x, y) = value.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// Clicks go through to the game, except while the layout is edited. On
/// Linux by the meter's input region, set again after each show: tao's own
/// call is made once, and on KDE a window shown again after a game menu is a
/// new surface, which it could miss, so the whole window took the mouse,
/// with tao's resize cursor at its edges in the middle of the screen, until
/// the layout was edited (Catson, 2026-12-06).
pub fn apply_lock(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window(LABEL) {
        let locked = locked(app);
        if !crate::platform::window::click_through_except(&window, locked, None) && !cfg!(target_os = "linux") {
            let _ = window.set_ignore_cursor_events(locked);
        }
    }
}

/// Where it was left, kept as it moves.
pub fn note_moved(app: &tauri::AppHandle, at: tauri::PhysicalPosition<i32>) {
    if let Some(state) = app.try_state::<AppState>() {
        tracing::debug!("Floating Numbers: moved to {},{}", at.x, at.y);
        state.settings.set(PLACE_KEY, &format!("{},{}", at.x, at.y));
    }
}

/// Open or close it as the setting says: at start and on each change of it.
pub fn sync(app: &tauri::AppHandle) {
    let on = setting(app, ENABLED_KEY).as_deref() == Some("true");
    if let Some(state) = app.try_state::<AppState>() {
        state.data_storage.want_own_hits(on);
    }
    if !on {
        if let Some(window) = app.get_webview_window(LABEL) {
            let _ = window.close();
        }
        return;
    }
    if app.get_webview_window(LABEL).is_some() {
        apply_lock(app);
        return;
    }
    // Built off the caller's thread: turned on from Settings this runs in
    // update_settings, a synchronous command on the main thread, and a
    // webview built there waits on that same thread, which hung Settings
    // and every call after it (2026-12-03, Preview turning it on).
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if app.get_webview_window(LABEL).is_some() {
            return;
        }
        if let Err(e) = open(&app) {
            tracing::warn!("Floating Numbers: could not open its window: {e}");
        }
        start_sender(&app);
    });
}

fn open(app: &tauri::AppHandle) -> Result<(), String> {
    let front = crate::platform::window::front_window();
    let window = crate::platform::window::share_process(
        tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("damage-numbers.html".into())),
        crate::platform::ProcessGroup::Meter,
    )
    .title(crate::platform::kwin_rules::FLOATING_NUMBERS_TITLE)
    .inner_size(crate::ui_scale::css(WIDTH), crate::ui_scale::css(HEIGHT))
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .skip_taskbar(true)
    // As the plugin widgets: resizable only where GTK would otherwise size
    // it to the page (see plugins::widgets).
    .resizable(cfg!(target_os = "linux"))
    .focused(false)
    .focusable(false)
    .build()
    .map_err(|e| e.to_string())?;
    crate::platform::window::joined(&window, crate::platform::ProcessGroup::Meter);
    // Never in front of the game.
    crate::platform::window::never_activate(&window, front);
    crate::platform::window::set_size(&window, tauri::LogicalSize::new(crate::ui_scale::css(WIDTH), crate::ui_scale::css(HEIGHT)).into());
    if let Some((x, y)) = saved_place(app) {
        tracing::debug!("Floating Numbers: placed at {x},{y}");
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
    apply_lock(app);
    crate::platform::window::settle_click_through(&window);
    Ok(())
}

/// The thread that hands the page its hits: one for the meter's life,
/// started with the first window, idle while there is none.
fn start_sender(app: &tauri::AppHandle) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    let _ = std::thread::Builder::new().name("damage-numbers".into()).spawn(move || {
        // Above normal, as the parser (platform::priority): a wait for a
        // core here is a number late on screen.
        crate::platform::priority::raise_current_thread();
        loop {
            std::thread::sleep(SEND_EVERY);
            let Some(state) = app.try_state::<AppState>() else { continue };
            let Some(window) = app.get_webview_window(LABEL) else {
                // Closed (its setting off, or the meter quitting): nothing is kept.
                state.data_storage.take_own_hits();
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let hits = state.data_storage.take_own_hits();
            if !hits.is_empty() {
                let _ = window.emit_to(LABEL, "damage-hits", hits);
            }
        }
    });
}

/// The page asks to be dragged (unless the meter is locked).
#[tauri::command]
pub fn damage_numbers_drag(app: tauri::AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == LABEL && !locked(&app) {
        crate::platform::window::start_drag(&window);
    }
    Ok(())
}

/// The page asks for the size its options need (logical px), and how far
/// (`shift_x`, `shift_y`, CSS px) to move the window so the numbers start
/// where they did: resized by its top left corner alone, the arcs moved with
/// every option that widened it, skill names or icons on or off.
///
/// The click-through is set again after it: a resize left the whole window
/// taking the mouse, on KDE Wayland, until the layout was edited (xanthic,
/// B5RQ24: each change in Settings → Floating Numbers).
#[tauri::command]
pub fn damage_numbers_fit(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    width: f64,
    height: f64,
    shift_x: Option<f64>,
    shift_y: Option<f64>,
) -> Result<(), String> {
    if window.label() != LABEL {
        return Ok(());
    }
    // The page's CSS px, at the interface size.
    let width = crate::ui_scale::css(width.clamp(160.0, 1600.0));
    let height = crate::ui_scale::css(height.clamp(120.0, 1400.0));
    crate::platform::window::set_size(&window, tauri::LogicalSize::new(width, height).into());
    let (dx, dy) = (shift_x.unwrap_or(0.0), shift_y.unwrap_or(0.0));
    if (dx != 0.0 || dy != 0.0) && dx.abs() < 2000.0 && dy.abs() < 2000.0 {
        shift_by(&app, &window, dx, dy);
    }
    apply_lock(&app);
    crate::platform::window::settle_click_through(&window);
    Ok(())
}

/// Move the window by `dx, dy` CSS px: where the window manager keeps it
/// (KDE Wayland, through KWin) or by itself elsewhere. Kept as its place.
/// Where `shift_by` last moved it, and when: a slider dragged in Settings
/// fits it many times a second, before KWin has said where the last move
/// put it, and each move from the stale place would add up.
static LAST_SHIFT: std::sync::Mutex<Option<(i32, i32, std::time::Instant)>> = std::sync::Mutex::new(None);

fn shift_by(app: &tauri::AppHandle, window: &tauri::WebviewWindow, dx: f64, dy: f64) {
    let recent = LAST_SHIFT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .filter(|(_, _, when)| when.elapsed() < Duration::from_secs(2))
        .map(|(x, y, _)| tauri::PhysicalPosition::new(x, y));
    let at = match recent.or_else(|| crate::platform::window::known_position(window).map(|(x, y)| tauri::PhysicalPosition::new(x, y))) {
        Some(at) => at,
        None => match window.outer_position() {
            Ok(at) => at,
            Err(_) => return,
        },
    };
    let scale = window.scale_factor().ok().filter(|s| *s > 0.0).unwrap_or(1.0) * crate::ui_scale::zoom();
    let (x, y) = (at.x + (dx * scale).round() as i32, at.y + (dy * scale).round() as i32);
    tracing::debug!("Floating Numbers: moved by {dx:.0},{dy:.0} to keep the numbers' start, to {x},{y}");
    *LAST_SHIFT.lock().unwrap_or_else(|p| p.into_inner()) = Some((x, y, std::time::Instant::now()));
    if let Some(state) = app.try_state::<AppState>() {
        state.settings.set(PLACE_KEY, &format!("{x},{y}"));
        if crate::platform::window::window_manager_places_windows() {
            let (kx, ky) = crate::platform::window::window_manager_place(window, x, y);
            state.settings.set(&format!("window.{LABEL}.placed"), &format!("{kx},{ky},0,0"));
        }
    }
    if !crate::platform::window::move_through_window_manager(window, x, y) {
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// The class you are playing, as its skills' prefix (11 Gladiator … 19
/// Fighter), for Settings' list of skills to hide; None while unknown.
#[tauri::command]
pub fn damage_numbers_class(state: tauri::State<'_, AppState>) -> Option<i32> {
    state.data_storage.local_profile().class.map(|c| c.class_prefix())
}

/// How long Settings' Preview plays sample hits.
const PREVIEW_MS: u64 = 10_000;

/// Settings' Preview: every Damage Numbers page plays sample hits for
/// `PREVIEW_MS`, its window and its copies in OBS (the stream overlay passes
/// the event on). A length, not an end time: an OBS on another PC keeps its
/// own clock.
#[tauri::command]
pub fn damage_numbers_preview(app: tauri::AppHandle) {
    let _ = app.emit("damage-numbers-preview", serde_json::json!({ "ms": PREVIEW_MS }));
}
