//! Character keys for uploads: a2tools.app ranks each character's best on a
//! boss, as Warcraft Logs does, so it needs to tell one character from
//! another, and the record it builds from a fight names party members only
//! masked (Na***a).
//!
//! Each player's key is `sha256("a2tools-char|" + name, trimmed and
//! lower-cased + "|" + server id)`, its first 32 hex characters: the same
//! shape as party presence's hash, under its own prefix so the two can't be
//! linked. It is worked out here, from the full name before the record masks
//! it, and goes with the upload beside the recording (`charKeys`), never in
//! it. The site never stores it: it keeps only a keyed hash of it with a
//! secret of its own, different for every boss, instance, class and balance
//! period, so a stored one can't be turned back into a name or followed from
//! one boss or period to the next.
//!
//! Kept in memory only, for the last fights saved, until they are uploaded:
//! never on disk. A fight uploaded after the meter restarted goes without
//! them, and the site copes.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use sha2::{Digest, Sha256};

/// Fights whose keys are kept, newest last.
const KEPT: usize = 64;

static KEYS: Mutex<VecDeque<(String, HashMap<i32, String>)>> = Mutex::new(VecDeque::new());

/// A character's key, or none when the name or the server isn't known: no
/// key from a placeholder (the actor's id, a masked or a tutorial name).
pub fn key(name: &str, server_id: u16) -> Option<String> {
    let name = name.trim();
    if server_id == 0
        || name.is_empty()
        || name.chars().all(|c| c.is_ascii_digit())
        || name.contains('*')
        || name.starts_with('$')
        || name.starts_with('#')
    {
        return None;
    }
    let mut h = Sha256::new();
    h.update(format!("a2tools-char|{}|{server_id}", name.to_lowercase()).as_bytes());
    Some(h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect())
}

/// Keep a fight's keys (actor id -> key), replacing any kept for it before.
pub fn remember(fight_id: &str, keys: HashMap<i32, String>) {
    let Ok(mut kept) = KEYS.lock() else { return };
    kept.retain(|(id, _)| id != fight_id);
    if keys.is_empty() {
        return;
    }
    kept.push_back((fight_id.to_string(), keys));
    while kept.len() > KEPT {
        kept.pop_front();
    }
}

/// A fight's keys, if still kept.
pub fn for_fight(fight_id: &str) -> Option<HashMap<i32, String>> {
    KEYS.lock().ok()?.iter().find(|(id, _)| id == fight_id).map(|(_, k)| k.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_the_sites_hash_and_placeholders_get_none() {
        // sha256("a2tools-char|naicha|1304"), its first 32 hex characters.
        let want: String = {
            let mut h = Sha256::new();
            h.update(b"a2tools-char|naicha|1304");
            h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()[..32].to_string()
        };
        assert_eq!(key("  Naicha ", 1304).as_deref(), Some(want.as_str()));
        assert_eq!(key("NAICHA", 1304), key("naicha", 1304), "case doesn't matter");
        assert_ne!(key("Naicha", 1304), key("Naicha", 1104), "the server does");
        assert_eq!(key("Naicha", 1304).unwrap().len(), 32);
        for placeholder in ["", "12345", "Na***a", "$Tutorial", "#7034"] {
            assert_eq!(key(placeholder, 1304), None, "{placeholder:?}");
        }
        assert_eq!(key("Naicha", 0), None, "no server, no key");
        #[cfg(feature = "online")]
        assert_ne!(key("Naicha", 1304), Some(crate::party_presence::hash("Naicha", 1304)[..32].to_string()));
    }

    #[test]
    fn the_last_fights_keys_are_kept_in_memory() {
        remember("t-a", HashMap::from([(1, "k1".to_string())]));
        remember("t-a", HashMap::from([(2, "k2".to_string())]));
        assert_eq!(for_fight("t-a"), Some(HashMap::from([(2, "k2".to_string())])), "replaced");
        for i in 0..KEPT {
            remember(&format!("t-fill-{i}"), HashMap::from([(1, "k".to_string())]));
        }
        assert_eq!(for_fight("t-a"), None, "the oldest go");
    }
}
