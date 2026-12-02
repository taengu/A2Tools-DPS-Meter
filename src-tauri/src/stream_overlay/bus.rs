//! The events the meter's other on-screen pieces live on (the flight power
//! pin's `flight-power`, the damage numbers' `damage-hits`, a plugin widget's
//! `plugin-event`), passed on to their copies in OBS.
//!
//! A piece's page in OBS cannot reach the app's IPC, so the stream server
//! serves it with a shim (`shim.js`) whose `listen` reads this bus over
//! Server-Sent Events (`/overlay/bus`). Nothing is kept or sent while the
//! stream overlay is off: `publish` returns at once.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use tokio::sync::broadcast;

/// One event for the pieces' pages.
#[derive(Debug)]
pub struct BusEvent {
    /// The window it was sent to (a widget's label), or `None` for every page.
    pub target: Option<String>,
    pub event: String,
    /// The event's payload, as JSON.
    pub payload: String,
}

impl BusEvent {
    /// The SSE `data:` line's JSON: `{"e": event, "p": payload}`.
    pub fn frame(&self) -> String {
        format!("{{\"e\":{},\"p\":{}}}", serde_json::to_string(&self.event).unwrap_or_default(), self.payload)
    }
}

/// Events kept for a page that connects later: the last of each kind per
/// target (where the flight power stands, what a widget shows).
const MAX_STICKY: usize = 256;
/// The largest payload passed on; bigger ones are dropped.
const MAX_PAYLOAD: usize = 64 * 1024;

struct Bus {
    active: AtomicBool,
    tx: broadcast::Sender<Arc<BusEvent>>,
    sticky: Mutex<HashMap<(Option<String>, String), Arc<BusEvent>>>,
}

static BUS: LazyLock<Bus> = LazyLock::new(|| Bus {
    active: AtomicBool::new(false),
    tx: broadcast::channel(256).0,
    sticky: Mutex::new(HashMap::new()),
});

/// On while the stream server runs; off forgets every kept event.
pub fn set_active(on: bool) {
    BUS.active.store(on, Ordering::Relaxed);
    if !on {
        BUS.sticky.lock().clear();
    }
}

/// Pass an event on to the pieces' pages. `sticky`: kept for pages that
/// connect later (a state, not a one-off like a hit).
pub fn publish(target: Option<&str>, event: &str, payload: &str, sticky: bool) {
    if !BUS.active.load(Ordering::Relaxed) || payload.len() > MAX_PAYLOAD {
        return;
    }
    let item = Arc::new(BusEvent {
        target: target.map(str::to_string),
        event: event.to_string(),
        payload: if payload.trim().is_empty() { "null".into() } else { payload.to_string() },
    });
    if sticky {
        let mut kept = BUS.sticky.lock();
        let key = (item.target.clone(), item.event.clone());
        if kept.len() < MAX_STICKY || kept.contains_key(&key) {
            kept.insert(key, item.clone());
        }
    }
    if BUS.tx.receiver_count() > 0 {
        let _ = BUS.tx.send(item);
    }
}

/// The kept events, then everything after.
pub fn subscribe() -> (Vec<Arc<BusEvent>>, broadcast::Receiver<Arc<BusEvent>>) {
    let rx = BUS.tx.subscribe();
    let kept = BUS.sticky.lock().values().cloned().collect();
    (kept, rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_are_kept_and_hits_passed_on() {
        // Other tests run the server, so the bus is never turned off here.
        set_active(true);
        let (_, mut rx) = subscribe();
        publish(Some("pw_a_b"), "test-on", r#"{"x":1}"#, true);
        publish(Some("pw_a_b"), "test-on", r#"{"x":2}"#, true);
        publish(None, "test-hit", "", false);
        let kept = subscribe().0;
        let mine: Vec<_> = kept.iter().filter(|e| e.event == "test-on").collect();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].payload, r#"{"x":2}"#);
        assert!(!kept.iter().any(|e| e.event == "test-hit"), "hits are not kept");
        let mut got = Vec::new();
        while let Ok(e) = rx.try_recv() {
            if e.event.starts_with("test-") {
                got.push(e);
            }
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].frame(), r#"{"e":"test-on","p":{"x":1}}"#);
        assert_eq!(got[2].payload, "null");
    }
}
