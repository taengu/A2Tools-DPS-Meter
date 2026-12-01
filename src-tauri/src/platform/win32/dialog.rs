//! Native message boxes, for the moments the webview is not the right place
//! (the update prompt runs before and around a restart).

use std::sync::OnceLock;

use tauri::Manager;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// The app whose windows own the message boxes (set once at startup).
pub fn set_app(app: &tauri::AppHandle) {
    let _ = APP.set(app.clone());
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The window a box belongs to: Settings while it is on screen, else the
/// meter, else none. Settings and the meter are topmost, and a box of no
/// window, topmost too, could open behind them (the 2.1.8 update prompt
/// behind Settings, Hirai): Windows keeps an owned window above its owner.
fn owner() -> Option<HWND> {
    let app = APP.get()?;
    ["settings", "main"].iter().find_map(|label| {
        let window = app.get_webview_window(label)?;
        let hwnd = HWND(window.hwnd().ok()?.0);
        let on_screen = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
        on_screen.then_some(hwnd)
    })
}

/// A Yes/No question. Blocking; true for Yes.
pub fn ask_yes_no(title: &str, message: &str) -> bool {
    let (title, message) = (wide(title), wide(message));
    let result = unsafe {
        MessageBoxW(
            owner(),
            PCWSTR(message.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    result == IDYES
}

/// An error the player has to acknowledge. Blocking.
pub fn show_error(title: &str, message: &str) {
    let (title, message) = (wide(title), wide(message));
    unsafe {
        MessageBoxW(owner(), PCWSTR(message.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND);
    }
}
