//! Native dialogs through GTK, the toolkit Tauri itself runs on here.
//!
//! GTK may only be touched from the thread running its main loop, and callers
//! ask from worker threads, so each dialog is handed to that loop and the
//! caller waits for the answer.

use gtk::prelude::*;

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
    on_gtk_thread(move || {
        let dialog = gtk::MessageDialog::new(None::<&gtk::Window>, gtk::DialogFlags::MODAL, kind, buttons, "");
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
        // The overlay stays on top; the question must not open behind it.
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

/// Windows uses the app to give its boxes an owner; nothing to keep here.
pub fn set_app(_app: &tauri::AppHandle) {}
