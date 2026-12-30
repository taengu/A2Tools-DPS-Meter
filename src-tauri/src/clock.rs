//! Time for the parse path.
//!
//! Two callers need "now", and they disagree about what it means. Live capture
//! wants the wall clock. Replay — and, on the server, re-derivation of an
//! uploaded encounter — wants the timestamp the packet was *captured* at, or the
//! same bytes produce different numbers on every run.
//!
//! `StreamProcessor` already had `set_override_timestamp` for its own damage
//! records, but `DataStorage` reached for `SystemTime::now()` directly, so a
//! replay's idle-reset and zone-reset decisions were still made against the
//! replaying machine's clock. That is the bug this module closes.
//!
//! Two further reasons it is a module and not a function:
//!
//! - `SystemTime::now()` **panics** on `wasm32-unknown-unknown`, which is the
//!   target the parser is compiled to so the server can re-derive an encounter
//!   with the same code the client ran.
//! - The override is **thread-local**, not global. `replay_file` runs on a
//!   `spawn_blocking` thread while live capture may still be running on its own;
//!   a global would let a replay rewrite the clock out from under a live fight.

use std::cell::Cell;

#[derive(Clone, Copy)]
enum PinnedTime {
    Replay(i64),
    #[cfg(feature = "desktop")]
    Live(i64),
}

thread_local! {
    static PINNED_TIME: Cell<Option<PinnedTime>> = const { Cell::new(None) };
}

/// Pin this thread's clock to a capture timestamp, or `None` to read the wall
/// clock again. Set it per packet while replaying.
pub fn set_override(ms: Option<i64>) {
    PINNED_TIME.with(|c| c.set(ms.map(PinnedTime::Replay)));
}

/// Pin a live capture's PC timestamp for this thread while it parses a packet.
#[cfg(feature = "desktop")]
pub(crate) fn set_live_capture_time(ms: Option<i64>) {
    PINNED_TIME.with(|c| c.set(ms.map(PinnedTime::Live)));
}

/// Milliseconds since the Unix epoch — the capture timestamp while replaying,
/// otherwise the wall clock.
pub fn now_ms() -> i64 {
    now_ms_with_offset(0)
}

/// Apply the server offset to live wall or capture time, leaving replay intact.
pub(crate) fn now_ms_with_offset(offset: i64) -> i64 {
    if let Some(time) = PINNED_TIME.with(|c| c.get()) {
        return match time {
            PinnedTime::Replay(ms) => ms,
            #[cfg(feature = "desktop")]
            PinnedTime::Live(ms) => ms.saturating_add(offset),
        };
    }
    #[cfg(debug_assertions)]
    if let Some(ms) = replay_now() {
        return ms;
    }
    wall_clock_ms().saturating_add(offset)
}

/// A development build's paced replay (`crate::dev_replay`): every thread's
/// "now" is the capture's, running at the replay's speed from where it
/// started, so the meter's own tick (target choice, fight ends, deaths)
/// agrees with the packets fed in. 0: none.
#[cfg(debug_assertions)]
static REPLAY_FROM_CAPTURE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
#[cfg(debug_assertions)]
static REPLAY_FROM_WALL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
#[cfg(debug_assertions)]
static REPLAY_SPEED_PCT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(100);

/// Start the replay clock at `capture_ms`, now, running at `speed_pct`.
#[cfg(debug_assertions)]
pub fn start_replay_clock(capture_ms: i64, speed_pct: i64) {
    use std::sync::atomic::Ordering;
    REPLAY_SPEED_PCT.store(speed_pct.max(1), Ordering::Relaxed);
    REPLAY_FROM_WALL.store(wall_clock_ms(), Ordering::Relaxed);
    REPLAY_FROM_CAPTURE.store(capture_ms, Ordering::Relaxed);
}

#[cfg(debug_assertions)]
pub fn replay_now() -> Option<i64> {
    use std::sync::atomic::Ordering;
    let from = REPLAY_FROM_CAPTURE.load(Ordering::Relaxed);
    if from == 0 {
        return None;
    }
    let wall = wall_clock_ms() - REPLAY_FROM_WALL.load(Ordering::Relaxed);
    Some(from + wall * REPLAY_SPEED_PCT.load(Ordering::Relaxed) / 100)
}

#[cfg(not(target_arch = "wasm32"))]
fn wall_clock_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// On wasm32 there is no clock to read. Re-derivation always sets an override,
/// so reaching this means a caller ran outside a replay — return the epoch
/// rather than panicking, and let the missing override show up as absurd
/// timestamps instead of a crashed request.
#[cfg(target_arch = "wasm32")]
fn wall_clock_ms() -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_clock_offset_changes_live_time_only() {
        let live_before = now_ms();
        let adjusted = now_ms_with_offset(60_000);
        let live_after = now_ms();
        assert!((live_before + 60_000..=live_after + 60_000).contains(&adjusted));

        set_override(Some(1_700_000_000_000));
        let replay = now_ms_with_offset(60_000);
        set_override(None);
        assert_eq!(replay, 1_700_000_000_000);
    }

    #[test]
    fn override_pins_the_clock_and_clears() {
        set_override(Some(1_700_000_000_000));
        assert_eq!(now_ms(), 1_700_000_000_000);
        set_override(None);
        assert!(now_ms() > 1_600_000_000_000, "wall clock should resume");
    }

    #[test]
    fn override_does_not_leak_across_threads() {
        set_override(Some(42));
        let other = std::thread::spawn(|| now_ms()).join().unwrap();
        assert_ne!(other, 42, "override must be thread-local");
        set_override(None);
    }
}
