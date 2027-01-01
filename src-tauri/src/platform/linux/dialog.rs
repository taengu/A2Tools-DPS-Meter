//! Native dialogs through GTK, the toolkit Tauri itself runs on here.
//!
//! GTK may only be touched from the thread running its main loop, and callers
//! ask from worker threads, so each dialog is handed to that loop and the
//! caller waits for the answer.

use std::sync::OnceLock;

use gtk::prelude::*;
use tauri::Manager;

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// The app whose windows the dialogs belong to (set once at startup).
pub fn set_app(app: &tauri::AppHandle) {
    let _ = APP.set(app.clone());
}

/// The window a dialog belongs to: whichever of Settings and the meter the
/// player is in, else the meter, else Settings, else none (at start, before
/// either is up). A dialog of no window opened behind a fullscreen game on
/// KDE: the game stayed in front, GTK's keep-above does nothing on Wayland
/// and none of the meter's KWin rules names the dialog, so the plugin update
/// prompt waited unseen behind it, and, being modal, left every window of
/// the meter's dead to clicks until it was found in the taskbar (Catson,
/// Bazzite, 2027-01-01). KWin keeps a modal dialog right above the window it
/// belongs to, whatever their layers (`Workspace::constrainedStackingOrder`),
/// so above the meter, which its rule puts on the overlay layer, it is above
/// the game too.
fn owner() -> Option<tauri::WebviewWindow> {
    let app = APP.get()?;
    let on_screen: Vec<_> = ["settings", "main"]
        .iter()
        .filter_map(|label| app.get_webview_window(label))
        .filter(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false))
        .collect();
    on_screen
        .iter()
        .find(|w| w.is_focused().unwrap_or(false))
        .or_else(|| on_screen.iter().find(|w| w.label() == "main"))
        .or(on_screen.first())
        .cloned()
}

pub(super) fn on_gtk_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    // Runs at once when called from the GTK thread itself, so no deadlock.
    gtk::glib::MainContext::default().invoke(move || {
        let _ = tx.send(f());
    });
    rx.recv().ok()
}

fn run(title: &str, message: &str, kind: gtk::MessageType, buttons: gtk::ButtonsType) -> gtk::ResponseType {
    let (title, message) = (title.to_string(), message.to_string());
    let owner = owner();
    on_gtk_thread(move || {
        let parent = owner.and_then(|window| window.gtk_window().ok());
        let dialog = gtk::MessageDialog::new(parent.as_ref(), gtk::DialogFlags::MODAL, kind, buttons, "");
        dialog.set_title(&title);
        // The text goes in a scrolled area of capped height: a long message
        // (the plugin-update list) otherwise makes the dialog taller than the
        // screen and pushes its buttons off it.
        let label = gtk::Label::new(Some(&message));
        label.set_line_wrap(true);
        // Wrapped inside a scrolled area, a label asks only for its narrowest
        // width, a word a line: these keep it a readable column.
        label.set_width_chars(40);
        label.set_max_width_chars(70);
        label.set_xalign(0.0);
        label.set_yalign(0.0);
        let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_propagate_natural_width(true);
        scroll.set_propagate_natural_height(true);
        scroll.set_max_content_height(max_text_height());
        scroll.add(&label);
        if let Ok(area) = dialog.message_area().downcast::<gtk::Box>() {
            // The empty primary label the dialog made itself.
            for child in area.children() {
                child.hide();
            }
            area.pack_start(&scroll, true, true, 0);
        }
        scroll.show_all();
        // The overlay stays on top; the question must not open behind it
        // (an X11 window manager's keep-above; on Wayland, `owner`).
        dialog.set_keep_above(true);
        let response = dialog.run();
        dialog.close();
        response
    })
    .unwrap_or(gtk::ResponseType::None)
}

/// Half the primary monitor's height (at least 200 px), 400 px if unknown.
fn max_text_height() -> i32 {
    gtk::gdk::Display::default()
        .and_then(|d| d.primary_monitor().or_else(|| d.monitor(0)))
        .map(|m| (m.workarea().height() / 2).max(200))
        .unwrap_or(400)
}

pub fn ask_yes_no(title: &str, message: &str) -> bool {
    run(title, message, gtk::MessageType::Question, gtk::ButtonsType::YesNo) == gtk::ResponseType::Yes
}

pub fn show_error(title: &str, message: &str) {
    tracing::error!("{title}: {message}");
    run(title, message, gtk::MessageType::Error, gtk::ButtonsType::Ok);
}
