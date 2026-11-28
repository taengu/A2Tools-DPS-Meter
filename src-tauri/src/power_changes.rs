//! Your combat power's changes, with what changed with them: for finding how
//! the game works combat power out (it isn't in its data: the server sends
//! the number, `56 36`). Each change keeps the combat power and gear score
//! before and after, and the stats the records changed in the moment before
//! it (`WINDOW_MS`: a soulbind, an enhance or a piece put on comes as one
//! stat record in the same millisecond as its combat power).
//!
//! Shared without who it was (`power_report`): class and level only.

/// One change of your combat power.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerChange {
    /// Unix seconds.
    pub at: i64,
    /// English (`JobClass` as `{:?}`).
    pub class: Option<String>,
    pub level: Option<u32>,
    /// Before, after.
    pub cp: (i64, i64),
    pub gs: (Option<i32>, Option<i32>),
    /// `EStat` id, the value before (None when not read yet), after.
    pub stats: Vec<(u16, Option<i32>, i32)>,
}

/// A change's stats are the ones changed this long before its combat power.
pub const WINDOW_MS: i64 = 300;
/// After a character is first seen, combat power builds up as the game
/// loads the character (90,039, 96,147, 111,741 within 310 ms on
/// 2026-11-28): not kept. A piece put on came 1.25 s after a login.
const SETTLE_MS: i64 = 1_000;
/// A change with no stat this large or larger isn't kept (a skill line's
/// is 100 to 200).
pub const MAX_BARE_CHANGE: i64 = 1_000;
/// At most this many wait to be shared.
const CAP: usize = 500;

#[derive(Debug, Default)]
pub struct PowerLog {
    who: Option<String>,
    first_ms: i64,
    last_ms: i64,
    gs: Option<i32>,
    changes: Vec<PowerChange>,
}

impl PowerLog {
    /// A combat power read for `who` at `now_ms`: when a change of it is to
    /// be kept, where its stats start and the gear score before it.
    pub fn reading(&mut self, who: &str, now_ms: i64) -> Option<(i64, Option<i32>)> {
        if self.who.as_deref() != Some(who) {
            *self = PowerLog { who: Some(who.to_string()), first_ms: now_ms, last_ms: now_ms, gs: None, changes: std::mem::take(&mut self.changes) };
            return None;
        }
        let from = (now_ms - WINDOW_MS).max(self.last_ms + 1);
        self.last_ms = now_ms;
        (now_ms - self.first_ms >= SETTLE_MS).then_some((from, self.gs))
    }

    /// The gear score after the reading.
    pub fn set_gear_score(&mut self, gs: Option<i32>) {
        self.gs = gs;
    }

    pub fn push(&mut self, change: PowerChange) {
        if self.changes.len() >= CAP {
            self.changes.remove(0);
        }
        self.changes.push(change);
    }

    /// How many wait, and the oldest's time (unix s).
    pub fn waiting(&self) -> Option<(usize, i64)> {
        self.changes.first().map(|c| (self.changes.len(), c.at))
    }

    pub fn take(&mut self) -> Vec<PowerChange> {
        std::mem::take(&mut self.changes)
    }

    /// Changes a report didn't send, back in front of the newer ones.
    pub fn put_back(&mut self, mut older: Vec<PowerChange>) {
        older.append(&mut self.changes);
        let over = older.len().saturating_sub(CAP);
        older.drain(..over);
        self.changes = older;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_while_the_character_loads_are_not_kept() {
        let mut log = PowerLog::default();
        assert_eq!(log.reading("Naicha", 1_000), None);
        assert_eq!(log.reading("Naicha", 1_310), None);
        log.set_gear_score(Some(1693));
        assert_eq!(log.reading("Naicha", 20_000), Some((20_000 - WINDOW_MS, Some(1693))));
        // The second step of one change (a line off, a skill on) starts after the first.
        assert_eq!(log.reading("Naicha", 20_050), Some((20_001, Some(1693))));
        assert_eq!(log.reading("Other", 30_000), None, "another character settles anew");
    }

    #[test]
    fn changes_put_back_stay_in_order_and_capped() {
        let change = |at| PowerChange { at, class: None, level: None, cp: (1, 2), gs: (None, None), stats: vec![] };
        let mut log = PowerLog::default();
        log.push(change(1));
        log.push(change(2));
        let sent = log.take();
        log.push(change(3));
        log.put_back(sent);
        assert_eq!(log.take().iter().map(|c| c.at).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(log.waiting(), None);
    }
}
