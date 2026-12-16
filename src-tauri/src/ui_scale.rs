//! Interface size (Settings → Meter): every window the meter makes drawn
//! larger or smaller, for a TV across the room or to tuck the meter away.
//!
//! Applied as each page's own zoom (`set_zoom`), so text and icons stay sharp.
//! A page's CSS pixel is then `zoom` times its size, so a window the meter
//! sizes from CSS pixels with the monitor's scale alone (a widget's size, an
//! alert's fit, the FP pin) multiplies by `zoom()` too. A size the page sends
//! with its own `devicePixelRatio` needs nothing: WebView2 counts the zoom in it.

use std::sync::atomic::{AtomicU32, Ordering};

use tauri::Manager;

/// The setting, in percent (60-150).
pub const KEY: &str = "dpsMeter.uiScale";
const MIN: u32 = 60;
const MAX: u32 = 150;

/// The zoom in percent, read at start and on each change.
static PERCENT: AtomicU32 = AtomicU32::new(100);

/// The interface size as a factor (1.0 = 100%).
pub fn zoom() -> f64 {
    f64::from(PERCENT.load(Ordering::Relaxed)) / 100.0
}

/// A size in CSS pixels as the logical pixels of its window.
pub fn css(size: f64) -> f64 {
    size * zoom()
}

fn parse(value: &str) -> u32 {
    value.trim().parse::<f64>().ok().map_or(100, |p| (p.round() as u32).clamp(MIN, MAX))
}

/// Read the setting (at start).
pub fn load(value: Option<String>) {
    PERCENT.store(value.as_deref().map_or(100, parse), Ordering::Relaxed);
}

/// A page finished loading: drawn at the interface size.
pub fn apply_to(webview: &tauri::Webview) {
    let z = zoom();
    if let Err(e) = webview.set_zoom(z) {
        tracing::debug!("Interface size: {} not zoomed: {e}", webview.label());
    }
}

/// The setting changed: every open window redrawn at the new size, and the
/// windows sized from it fitted again.
pub fn changed(app: &tauri::AppHandle, value: &str) {
    let percent = parse(value);
    if PERCENT.swap(percent, Ordering::Relaxed) == percent {
        return;
    }
    tracing::info!("Interface size: {percent}%");
    let z = zoom();
    for (label, window) in app.webview_windows() {
        if let Err(e) = window.set_zoom(z) {
            tracing::debug!("Interface size: {label} not zoomed: {e}");
        }
    }
    crate::fp_pin::apply_size(app);
    crate::layout::refit_bar(app);
    crate::plugins::widgets::refit_all(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_setting_within_bounds() {
        assert_eq!(parse("80"), 80);
        assert_eq!(parse("10"), MIN);
        assert_eq!(parse("400"), MAX);
        assert_eq!(parse("junk"), 100);
        assert_eq!(parse(" 125.0 "), 125);
    }
}
