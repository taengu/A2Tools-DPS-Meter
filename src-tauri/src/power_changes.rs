//! What changes your combat power and gear score, and by how much: for
//! working out how the game counts them (not in its data: the server sends
//! the numbers, `56 36` and `1d 56`).
//!
//! Each change keeps the combat power and gear score before and after, the
//! stats the records changed in the moment before it (`WINDOW_MS`), and the
//! game's item packets around it (`ITEM_OPCODES`, `WINDOW_MS` before and
//! after), which say what was done: the item, its enhance level, its
//! soulbind lines (2026-11-28: an enhance, a binding rate upgrade, a reroll
//! and a piece put on each come as one stat record, the gear score and
//! combat power in the same millisecond, and the item's record 50 ms later).
//!
//! A gear score change and the combat power change in the same moment are
//! one change; a combat power change in two steps (a line off, a skill on,
//! 50 ms apart) is two. Shared without who it was (`power_report`).

use std::collections::VecDeque;

/// One change of your combat power or gear score.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerChange {
    /// Unix ms.
    pub at_ms: i64,
    /// English (`JobClass` as `{:?}`).
    pub class: Option<String>,
    pub level: Option<u32>,
    /// Before, after (the same when only the gear score changed).
    pub cp: (i64, i64),
    pub gs: (Option<i32>, Option<i32>),
    /// `EStat` id, the value before (None when not read yet), after.
    pub stats: Vec<(u16, Option<i32>, i32)>,
    /// Item packets around it: ms from `at_ms`, the framed packet.
    pub packets: Vec<(i64, Vec<u8>)>,
    /// Where its stats were read from.
    pub from_ms: i64,
}

/// The stats a change counts are the ones changed this long before it; the
/// item packets, this long before or after.
pub const WINDOW_MS: i64 = 300;
/// After a character is first seen, combat power builds up as the game
/// loads the character (90,039, 96,147, 111,741 within 310 ms on
/// 2026-11-28): not kept. A piece put on came 1.25 s after a login.
const SETTLE_MS: i64 = 1_000;
/// A combat power change with no stat this large or larger isn't kept (a
/// skill line's is 100 to 200; a relog's load-up, thousands).
pub const MAX_BARE_CHANGE: i64 = 1_000;
/// A gear score packet and the combat power's this close are one change.
const SAME_MOMENT_MS: i64 = 5;
/// At most this many wait to be shared, and packets kept for one.
const CAP: usize = 500;
const MAX_PACKETS: usize = 40;
const MAX_PACKET_LEN: usize = 2048;

/// The item packets kept with a change: an item's record (`1b 56`), its
/// slot (`1c 56`, `8d e2`), enhance (`84 56`, `23 56`, `26 56`), soulbind
/// skill lines (`13 38`, `0f 38`, `32 56`, `42 e3`). None names the player
/// (checked 2026-11-28).
pub const ITEM_OPCODES: [[u8; 2]; 10] = [
    [0x1B, 0x56], [0x1C, 0x56], [0x84, 0x56], [0x8D, 0xE2], [0x23, 0x56],
    [0x26, 0x56], [0x32, 0x56], [0x13, 0x38], [0x0F, 0x38], [0x42, 0xE3],
];

/// Whether a framed packet is one of `ITEM_OPCODES`.
pub fn is_item_packet(packet: &[u8]) -> bool {
    let len = crate::capture::stream_processor::read_varint(packet, 0);
    let Ok(at) = usize::try_from(len.length) else { return false };
    at > 0 && packet.len() <= MAX_PACKET_LEN && packet.get(at..at + 2).is_some_and(|op| ITEM_OPCODES.iter().any(|o| o == op))
}

/// Items' own ids (u64: a count in the low 32 bits, then 0, a byte from
/// 0x20 to 0x3f, two zeros; 2026-11-28: `8d 4d 06 00 00 2b 00 00` in the
/// item's record, its enhance and the equipment lists) stay with an item
/// for as long as it is owned, so they would tie one player's reports
/// together. Each is replaced by a pseudonym of the same shape (0x3f in its
/// sixth byte), from a key made at random each day that never leaves the
/// meter: the same item is the same within a day, and not after.
pub fn scrub_item_ids(packet: &[u8], key: &std::collections::hash_map::RandomState) -> Vec<u8> {
    use std::hash::BuildHasher;
    let mut out = packet.to_vec();
    let mut o = 0;
    while o + 8 <= out.len() {
        let w = &out[o..o + 8];
        let count = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        if count > 100_000 && w[4] == 0 && (0x20..=0x3f).contains(&w[5]) && w[6] == 0 && w[7] == 0 {
            let id = u64::from_le_bytes(w.try_into().unwrap());
            let fake = (key.hash_one(id) as u32 % 0xF000_0000).saturating_add(0x0100_0000);
            out[o..o + 4].copy_from_slice(&fake.to_le_bytes());
            out[o + 5] = 0x3f;
            o += 8;
        } else {
            o += 1;
        }
    }
    out
}

#[derive(Debug, Default)]
pub struct PowerLog {
    /// The day `key` is for (unix days) and the key.
    key: Option<(i64, std::collections::hash_map::RandomState)>,
    who: Option<String>,
    first_ms: i64,
    last_ms: i64,
    cp: Option<i64>,
    gs: Option<i32>,
    recent: VecDeque<(i64, Vec<u8>)>,
    changes: Vec<PowerChange>,
}

/// What a change needs from outside the log: the stats changed since a time,
/// and the class and level.
pub struct Context<'a> {
    pub stats_since: &'a dyn Fn(i64) -> Vec<(u16, Option<i32>, i32)>,
    pub class: Option<String>,
    pub level: Option<u32>,
}

impl PowerLog {
    /// Whether `who`'s numbers have settled after they were first seen; a
    /// new character starts anew.
    fn settled(&mut self, who: &str, now_ms: i64) -> bool {
        if self.who.as_deref() != Some(who) {
            let changes = std::mem::take(&mut self.changes);
            let key = self.key.take();
            *self = PowerLog { key, who: Some(who.to_string()), first_ms: now_ms, last_ms: now_ms, changes, ..Default::default() };
            return false;
        }
        now_ms - self.first_ms >= SETTLE_MS
    }

    fn window_from(&self, now_ms: i64) -> i64 {
        (now_ms - WINDOW_MS).max(self.last_ms + 1)
    }

    fn recent_packets(&self, at_ms: i64) -> Vec<(i64, Vec<u8>)> {
        self.recent.iter().filter(|(ms, _)| *ms >= at_ms - WINDOW_MS).map(|(ms, p)| (ms - at_ms, p.clone())).collect()
    }

    fn push(&mut self, change: PowerChange) {
        if self.changes.len() >= CAP {
            self.changes.remove(0);
        }
        self.changes.push(change);
    }

    /// An item packet: kept for the changes around it.
    pub fn packet(&mut self, now_ms: i64, packet: &[u8]) {
        let day = now_ms.div_euclid(86_400_000);
        if self.key.as_ref().is_none_or(|(d, _)| *d != day) {
            self.key = Some((day, Default::default()));
        }
        let packet = &scrub_item_ids(packet, &self.key.as_ref().unwrap().1)[..];
        while self.recent.front().is_some_and(|(ms, _)| *ms < now_ms - WINDOW_MS) {
            self.recent.pop_front();
        }
        self.recent.push_back((now_ms, packet.to_vec()));
        for c in self.changes.iter_mut().rev().take_while(|c| c.at_ms >= now_ms - WINDOW_MS) {
            if c.packets.len() < MAX_PACKETS {
                c.packets.push((now_ms - c.at_ms, packet.to_vec()));
            }
        }
    }

    /// Your gear score read (`1d 56`) for `who`.
    pub fn gear_score(&mut self, who: &str, now_ms: i64, gs: i32, ctx: Context) {
        let before = self.gs.replace(gs);
        if !self.settled(who, now_ms) {
            self.gs = Some(gs);
            return;
        }
        let (Some(before), Some(cp)) = (before, self.cp) else { return };
        if before == gs {
            return;
        }
        let from = self.window_from(now_ms);
        self.last_ms = now_ms;
        let change = PowerChange {
            at_ms: now_ms, class: ctx.class, level: ctx.level, cp: (cp, cp), gs: (Some(before), Some(gs)),
            stats: (ctx.stats_since)(from), packets: self.recent_packets(now_ms), from_ms: from,
        };
        self.push(change);
    }

    /// Your combat power read (`56 36`) for `who`.
    pub fn combat_power(&mut self, who: &str, now_ms: i64, cp: i64, ctx: Context) {
        let before = self.cp.replace(cp);
        if !self.settled(who, now_ms) {
            self.cp = Some(cp);
            return;
        }
        let Some(before) = before.filter(|&b| b != cp) else { return };
        // The gear score's change of this same moment: the same change.
        if let Some(last) = self.changes.last_mut().filter(|c| c.cp.0 == c.cp.1 && now_ms - c.at_ms <= SAME_MOMENT_MS) {
            last.cp = (before, cp);
            last.stats = (ctx.stats_since)(last.from_ms);
            return;
        }
        let from = self.window_from(now_ms);
        let stats = (ctx.stats_since)(from);
        // A large change no stat came with is the game loading the character
        // again (a relog: 112,425 to 90,460), not a change.
        if stats.is_empty() && (cp - before).abs() >= MAX_BARE_CHANGE {
            return;
        }
        self.last_ms = now_ms;
        let change = PowerChange {
            at_ms: now_ms, class: ctx.class, level: ctx.level, cp: (before, cp), gs: (self.gs, self.gs), stats,
            packets: self.recent_packets(now_ms), from_ms: from,
        };
        self.push(change);
    }

    /// How many wait, and the oldest's time (unix s).
    pub fn waiting(&self) -> Option<(usize, i64)> {
        self.changes.first().map(|c| (self.changes.len(), c.at_ms / 1000))
    }

    /// The changes whose item packets are all in (`WINDOW_MS` after them).
    pub fn take(&mut self, now_ms: i64) -> Vec<PowerChange> {
        let done = self.changes.iter().take_while(|c| c.at_ms + WINDOW_MS < now_ms).count();
        self.changes.drain(..done).collect()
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

    fn ctx<'a>(stats: &'a dyn Fn(i64) -> Vec<(u16, Option<i32>, i32)>) -> Context<'a> {
        Context { stats_since: stats, class: Some("Cleric".into()), level: Some(45) }
    }

    const ITEM: &str = "0b1b56000000000000000000";

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn an_enhance_is_one_change_with_its_item_packets() {
        let none = |_| vec![];
        let hp = |_| vec![(193, Some(15_558), 15_574)];
        let mut log = PowerLog::default();
        // Login: the numbers load, not kept.
        log.gear_score("Naicha", 1_000, 1693, ctx(&none));
        log.combat_power("Naicha", 1_000, 90_039, ctx(&none));
        log.combat_power("Naicha", 1_300, 112_329, ctx(&none));
        assert_eq!(log.waiting(), None);
        // 12:17:02.228: gear score and combat power together, the item 49 ms later.
        log.gear_score("Naicha", 60_000, 1694, ctx(&hp));
        log.combat_power("Naicha", 60_000, 112_341, ctx(&hp));
        log.packet(60_049, &hex(ITEM));
        log.packet(70_000, &hex(ITEM));
        let got = log.take(70_000);
        assert_eq!(got.len(), 1);
        let c = &got[0];
        assert_eq!((c.cp, c.gs, c.stats.clone()), ((112_329, 112_341), (Some(1693), Some(1694)), vec![(193, Some(15_558), 15_574)]));
        assert_eq!(c.packets, [(49, hex(ITEM))]);
    }

    #[test]
    fn a_two_step_change_is_two_and_a_relog_none() {
        let none = |_| vec![];
        let mut log = PowerLog::default();
        log.combat_power("Naicha", 0, 112_425, ctx(&none));
        log.gear_score("Naicha", 0, 1702, ctx(&none));
        // A line off, a skill on, 68 ms apart.
        log.combat_power("Naicha", 20_000, 112_414, ctx(&|_| vec![(200, Some(23), 0)]));
        log.combat_power("Naicha", 20_068, 112_514, ctx(&none));
        // A relog: the load-up again.
        log.combat_power("Naicha", 90_000, 90_460, ctx(&none));
        let cps: Vec<_> = log.take(100_000).iter().map(|c| c.cp).collect();
        assert_eq!(cps, [(112_425, 112_414), (112_414, 112_514)]);
    }

    #[test]
    fn a_change_is_taken_once_its_packets_are_in() {
        let none = |_| vec![];
        let mut log = PowerLog::default();
        log.combat_power("Naicha", 0, 100, ctx(&none));
        log.combat_power("Naicha", 5_000, 200, ctx(&none));
        assert!(log.take(5_100).is_empty());
        let sent = log.take(5_400);
        assert_eq!(sent.len(), 1);
        log.put_back(sent);
        assert_eq!(log.waiting(), Some((1, 5)));
    }

    #[test]
    fn item_ids_are_replaced_the_same_within_a_key() {
        // 12:17:02's enhance record of the item 0x2b_0006_4d8d, twice, and a number of another shape.
        let packet = hex("0b2356998d4d0600002b0000a0860100000000ff");
        let key = Default::default();
        let (a, b) = (scrub_item_ids(&packet, &key), scrub_item_ids(&packet, &key));
        assert_eq!(a, b);
        assert_ne!(a[4..12], packet[4..12]);
        assert_eq!((a[8], a[9], a[10], a[11]), (0, 0x3f, 0, 0));
        assert_eq!(a[..4], packet[..4]);
        assert_eq!(a[12..], packet[12..], "100,000 with zeros after: not an item's id");
        assert_ne!(scrub_item_ids(&packet, &Default::default()), a, "another day, another name");
    }

    #[test]
    fn only_item_packets_are_kept() {
        assert!(is_item_packet(&hex(ITEM)));
        assert!(!is_item_packet(&hex("0b4a36000000000000000000")));
    }
}
