//! The flight power pin: the footer's FP timer as a small always-on-top pin
//! the player drags anywhere over the game, as an Event Timers icon (the
//! footer menu's "Flight power as a pin"). Its page (`fp-pin.html`) reads the
//! same `flight-power` updates the footer does. It never takes focus, keeps
//! where it was left, and lets clicks through while the meter is locked.

use tauri::Manager;

use crate::app::AppState;

pub const LABEL: &str = "fp-pin";
const PLACE_KEY: &str = "dpsMeter.fpPinPlace";
/// The meter's own lock (its header's padlock): the pin follows it.
pub const LOCKED_KEY: &str = "dpsMeter.overlayLocked";
const WIDTH: f64 = 100.0;
const HEIGHT: f64 = 34.0;
/// The footer menu's "Detailed flight timer": the way of flying and the
/// other ways' times too, in a larger pin.
pub const DETAILED_KEY: &str = "dpsMeter.fpDetailed";
const DETAILED_WIDTH: f64 = 224.0;
const DETAILED_HEIGHT: f64 = 76.0;

fn setting(app: &tauri::AppHandle, key: &str) -> Option<String> {
    app.try_state::<AppState>()?.settings.get(key)
}

/// The pin's size: larger with the detailed timer on.
fn size(app: &tauri::AppHandle) -> tauri::LogicalSize<f64> {
    if setting(app, DETAILED_KEY).as_deref() == Some("true") {
        tauri::LogicalSize::new(crate::ui_scale::css(DETAILED_WIDTH), crate::ui_scale::css(DETAILED_HEIGHT))
    } else {
        tauri::LogicalSize::new(crate::ui_scale::css(WIDTH), crate::ui_scale::css(HEIGHT))
    }
}

/// The detailed timer turned on or off, or the interface size changed: the
/// open pin takes its size.
pub fn apply_size(app: &tauri::AppHandle) {
    if let Some(pin) = app.get_webview_window(LABEL) {
        crate::platform::window::set_size(&pin, size(app).into());
    }
}

/// The meter's lock, lifted while the layout is edited.
fn locked(app: &tauri::AppHandle) -> bool {
    setting(app, LOCKED_KEY).as_deref() == Some("true") && !crate::layout::editing()
}

fn saved_place(app: &tauri::AppHandle) -> Option<(i32, i32)> {
    let value = setting(app, PLACE_KEY)?;
    let (x, y) = value.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

/// Whether the pin's page shows anything (`fp_pin_shown`). With no flight
/// power to show it is an empty, invisible window, which took clicks and
/// drags meant for the windows under it while the meter was unlocked (#204).
static SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Clicks through to the game while the meter is locked, or while the pin
/// shows nothing.
pub fn apply_lock(app: &tauri::AppHandle) {
    if let Some(pin) = app.get_webview_window(LABEL) {
        let empty = !SHOWN.load(std::sync::atomic::Ordering::Relaxed);
        let ignore = locked(app) || empty;
        // On Linux by the meter's input region, set again after each show
        // (see damage_numbers::apply_lock).
        if !crate::platform::window::click_through_except(&pin, ignore, None) && !cfg!(target_os = "linux") {
            let _ = pin.set_ignore_cursor_events(ignore);
        }
    }
}

/// The pin's page says whether it shows anything (its time, or the stand-in
/// while the layout is edited).
#[tauri::command]
pub fn fp_pin_shown(app: tauri::AppHandle, window: tauri::WebviewWindow, shown: bool) {
    if window.label() == LABEL {
        SHOWN.store(shown, std::sync::atomic::Ordering::Relaxed);
        apply_lock(&app);
    }
}

/// Where it was left, kept as it moves.
pub fn note_moved(app: &tauri::AppHandle, at: tauri::PhysicalPosition<i32>) {
    if let Some(state) = app.try_state::<AppState>() {
        state.settings.set(PLACE_KEY, &format!("{},{}", at.x, at.y));
    }
}

/// Open the pin, or close it.
#[tauri::command]
pub async fn fp_pin_show(app: tauri::AppHandle, on: bool) -> Result<(), String> {
    if !on {
        if let Some(pin) = app.get_webview_window(LABEL) {
            let _ = pin.close();
        }
        return Ok(());
    }
    if app.get_webview_window(LABEL).is_some() {
        apply_lock(&app);
        return Ok(());
    }
    let front = crate::platform::window::front_window();
    let pin = crate::platform::window::share_process(
        tauri::WebviewWindowBuilder::new(&app, LABEL, tauri::WebviewUrl::App("fp-pin.html".into())),
        crate::platform::ProcessGroup::Meter,
    )
    .title(crate::platform::kwin_rules::FP_PIN_TITLE)
    .inner_size(size(&app).width, size(&app).height)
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
    crate::platform::window::joined(&pin, crate::platform::ProcessGroup::Meter);
    // Never in front of the game.
    crate::platform::window::never_activate(&pin, front);
    crate::platform::window::set_size(&pin, size(&app).into());
    if let Some((x, y)) = saved_place(&app) {
        let _ = pin.set_position(tauri::PhysicalPosition::new(x, y));
    }
    apply_lock(&app);
    Ok(())
}

/// The pin's page asks to be dragged (unless the meter is locked).
#[tauri::command]
pub fn fp_pin_drag(app: tauri::AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == LABEL && !locked(&app) {
        crate::platform::window::start_drag(&window);
    }
    Ok(())
}
