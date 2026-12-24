/// No way to find the game's window here, so it is never "running". A port
/// would look for the process instead (e.g. AION2.exe under Proton in /proc).
pub fn find_aion2_window_title() -> Option<String> {
    None
}

pub fn find_aion2_window() -> bool {
    false
}

/// Whether the game is open, for the meter's own "hide / close while AION2
/// is closed": its window, as far as this platform can tell.
pub fn game_running_for_meter_visibility() -> Option<bool> {
    Some(find_aion2_window())
}

/// The game's screen: not known here.
pub fn game_screen() -> Option<(i32, i32, u32, u32)> {
    None
}

/// Nothing to watch here.
/// KDE only (see the Linux version): nothing here draws under the meter.
pub fn watch_screenshot_tool(_on_change: impl Fn(bool) + Send + Sync + 'static) {}

pub fn watch_focus(_on_change: impl Fn() + Send + Sync + 'static) -> Result<(), String> {
    Ok(())
}

/// Whether an Alt key is held: not known here.
pub fn alt_held() -> Option<bool> {
    None
}

/// Whether the cursor sits at the centre of the window in front: not known
/// here.
pub fn cursor_at_front_centre() -> Option<bool> {
    None
}

/// Whether `alt_held` can see Alt while the game is in front: not known here.
pub fn alt_readable() -> Option<bool> {
    None
}

/// Whether the mouse cursor is showing: not known here.
pub fn cursor_shown() -> Option<bool> {
    None
}

pub fn is_aion2_foreground() -> bool {
    false
}

/// Nothing to list without a way to find the game.
pub fn describe_candidates() -> Vec<String> {
    Vec::new()
}
