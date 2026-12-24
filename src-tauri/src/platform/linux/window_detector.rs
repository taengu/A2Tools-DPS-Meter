//! Finding the game under Proton. Its window cannot be relied on (Wayland does
//! not let one application list another's windows), so look for the process.

use std::path::Path;

fn game_running() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else { return false };
    entries.flatten().any(|entry| {
        let pid_dir = entry.path();
        let is_pid = pid_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
        is_pid && is_game(&pid_dir)
    })
}

fn is_game(pid_dir: &Path) -> bool {
    let comm = std::fs::read_to_string(pid_dir.join("comm")).unwrap_or_default();
    let cmdline = std::fs::read(pid_dir.join("cmdline")).unwrap_or_default();
    crate::platform::procfs::is_aion2_process(&comm, &cmdline)
}

/// "AION2" while the game runs. There is no window title to read the character
/// name from, so the meter learns it from the game's own self record instead.
pub fn find_aion2_window_title() -> Option<String> {
    game_running().then(|| "AION2".to_string())
}

pub fn find_aion2_window() -> bool {
    game_running()
}

/// Whether the game is open, for the meter's own "hide / close while AION2
/// is closed": the game window check is already by process here.
pub fn game_running_for_meter_visibility() -> Option<bool> {
    Some(find_aion2_window())
}

/// The game's screen: not known here (no window to ask on Wayland); callers
/// fall back to the meter's.
pub fn game_screen() -> Option<(i32, i32, u32, u32)> {
    None
}

/// Whether the game is showing its mouse cursor (a menu open: see
/// `game_menus`). Under Proton the game is an X window on XWayland (or X11),
/// and Wine hides the cursor by giving it an empty image, so: the pointer is
/// over the game's window, and the X cursor (XFixes) has a visible pixel.
/// Over any other window (the meter's own above all) it is not the game's
/// cursor, so `Some(false)`. `None` without an X display to ask (a native
/// Wayland game: `PROTON_ENABLE_WAYLAND`, or no XWayland).
pub fn cursor_shown() -> Option<bool> {
    super::game_cursor::shown()
}

/// Whether an Alt key is held, as the X server sees the keyboard: with the
/// game (an X window) focused it does, so holding Alt for a free cursor
/// isn't taken for a menu. `None` without an X display.
pub fn alt_held() -> Option<bool> {
    super::game_cursor::alt_held()
}

/// Whether the cursor sits at the centre of the window in front: not read
/// on Linux yet, so a drag in a menu still reads as the menu closing there.
pub fn cursor_at_front_centre() -> Option<bool> {
    None
}

/// Whether `alt_held` can see Alt while the game is in front: the X server
/// tells every client, whatever its rights, so yes once it can be read at all.
pub fn alt_readable() -> Option<bool> {
    alt_held().map(|_| true)
}

/// Which window has focus, as KWin reports it, or on other X11 desktops the
/// X server (`_NET_ACTIVE_WINDOW`; see `focus`). On other Wayland desktops it
/// is not knowable, so the game is reported as focused: auto-hide then never
/// hides the meter, rather than always.
pub fn is_aion2_foreground() -> bool {
    super::focus::game_or_meter_active().unwrap_or(true)
}

/// Start learning which window is active, where the desktop can say (KDE).
/// `on_change` runs each time the game or the meter gains or loses the
/// front.
/// Be told when a screenshot tool (Spectacle) is in front, or no longer:
/// the meter's windows let clicks through meanwhile (KDE).
pub fn watch_screenshot_tool(on_change: impl Fn(bool) + Send + Sync + 'static) {
    super::focus::watch_screenshot_tool(on_change);
}

pub fn watch_focus(on_change: impl Fn() + Send + Sync + 'static) -> Result<(), String> {
    super::focus::watch(on_change)
}

/// Processes that mention "aion" in their name or first argument, for the log
/// when the game is not recognised.
pub fn describe_candidates() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let pid_dir = entry.path();
        let comm = std::fs::read_to_string(pid_dir.join("comm")).unwrap_or_default();
        let cmdline = std::fs::read(pid_dir.join("cmdline")).unwrap_or_default();
        let argv0 = String::from_utf8_lossy(cmdline.split(|&b| b == 0).next().unwrap_or(&[])).to_string();
        if comm.to_lowercase().contains("aion") || argv0.to_lowercase().contains("aion") {
            out.push(format!("comm={:?} argv0={argv0:?}", comm.trim()));
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}
