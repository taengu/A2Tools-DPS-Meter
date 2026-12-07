//! The character's items: the bag and the personal warehouse, for plugins
//! (the Roster's stored Odyle energy, entry tickets and when they expire).
//! Read 2026-11-29 against the warehouse window: 173 Odyle Energy, 166 Small
//! Odyle Energy, 7 without an end date, 34 Unknown Fissure tickets.
//!
//! ```text
//! 11 56 10 02 <n varint> (<entry>)*                      the whole list, at login
//!   entry: <instance u32> 00 <slot u16> 00 <item id u32> <count u64> <place u8>
//!          <u32> 00 [<expires u64 ms>] ...
//! 1B 56 <n u8> (<change u8> <u8> <entry>)*               items that changed (loot.rs)
//! ```
//!
//! Place `01` is the bag, `0F` the personal warehouse (both sent at each
//! login, so the warehouse is known without opening it). An item that ends
//! carries its end time a byte after the `u32` (the 16 December 2026 of the
//! game's table for Odyle Energy 503700031); one that doesn't has none.
//! Gear entries are longer (their stats) and vary, so stacks are found by
//! their heads, as `loot` finds them: a nine-digit item id with a non-zero
//! instance (its top byte 0) eight bytes before it, the bytes either side of
//! the slot 0, and a count. Moving items between the bag and the warehouse
//! sends the stack each side ends with (one used up as `02`, count 0), so
//! keeping each stack by its instance follows them: a replay of the
//! 2026-11-29 capture from its last login ended on the window's counts.

use std::collections::BTreeMap;

/// One stack of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stack {
    pub instance: u32,
    pub item: u32,
    pub count: u64,
    /// `01` the bag, `0F` the personal warehouse, `02` the Server Storage
    /// (shared by the server's characters); others as the game sends.
    pub place: u8,
    /// When it disappears (unix ms), for an item that ends.
    pub expires: Option<i64>,
}

pub const BAG: u8 = 0x01;
pub const WAREHOUSE: u8 = 0x0F;
/// The Server Storage: the same stacks at each of the server's characters'
/// logins (#209: 69 stacks, as its window counted them, for two characters).
pub const SERVER_STORAGE: u8 = 0x02;

fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn read_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn body<'a>(packet: &'a [u8], op: [u8; 2]) -> Option<&'a [u8]> {
    let len = super::stream_processor::read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    (packet.get(at..at + 2)? == op).then(|| &packet[at + 2..])
}

/// A stack whose item id is at `at`, or None when the bytes around it are
/// not a stack's. `removed` allows the count 0 of a stack used up.
fn stack_at(b: &[u8], at: usize, removed: bool) -> Option<Stack> {
    let item = read_u32(b, at)?;
    if !(100_000_000..1_000_000_000).contains(&item) || at < 8 {
        return None;
    }
    let instance = read_u32(b, at - 8)?;
    if instance == 0 || b[at - 5] != 0 || b[at - 4] != 0 || b[at - 1] != 0 {
        return None;
    }
    let count = read_u64(b, at + 4)?;
    let count_ok = if removed { count == 0 } else { (1..1 << 40).contains(&count) };
    if !count_ok {
        return None;
    }
    let place = *b.get(at + 12)?;
    // The end time a few bytes on: the first value that is a time in these
    // years (nothing else there comes near).
    let expires = (at + 13..at + 25).find_map(|p| {
        let v = read_u64(b, p)? as i64;
        (1_750_000_000_000..1_900_000_000_000).contains(&v).then_some(v)
    });
    Some(Stack { instance, item, count, place, expires })
}

/// The whole list of a `11 56`: each stack in the bag, the warehouse and the
/// Server Storage, by instance. None when it isn't one.
pub fn list(packet: &[u8]) -> Option<BTreeMap<u32, Stack>> {
    let b = body(packet, [0x11, 0x56])?;
    if b.len() < 8 {
        return None;
    }
    let mut out = BTreeMap::new();
    let mut at = 8;
    while at + 13 <= b.len() {
        match stack_at(b, at, false) {
            Some(s) if [BAG, WAREHOUSE, SERVER_STORAGE].contains(&s.place) => {
                out.insert(s.instance, s);
                at += 12;
            }
            _ => at += 1,
        }
    }
    Some(out)
}

/// The stacks a `1B 56` changed: each with its count after the change (0
/// for one used up or moved away). None when it isn't one.
pub fn changes(packet: &[u8]) -> Option<Vec<Stack>> {
    let b = body(packet, [0x1B, 0x56])?;
    let mut out = Vec::new();
    let mut at = 11;
    while at + 13 <= b.len() {
        let change = b[at - 10];
        let found = match change {
            0 | 1 => stack_at(b, at, false),
            2 => stack_at(b, at, true),
            _ => None,
        };
        match found.filter(|_| b[at - 9] <= 1) {
            Some(s) => {
                out.push(s);
                at += 12;
            }
            None => at += 1,
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(op: [u8; 2], body: &[u8]) -> Vec<u8> {
        let mut p = vec![(body.len() + 3) as u8];
        p.extend_from_slice(&op);
        p.extend_from_slice(body);
        p
    }

    // Two stacks as the 2026-11-29 login sent them: Small Odyle Energy in the
    // bag and Odyle Energy in the warehouse, both ending 16 December.
    fn stack_bytes(instance: u32, slot: u16, item: u32, count: u64, place: u8, tail: &[u8]) -> Vec<u8> {
        let mut e = instance.to_le_bytes().to_vec();
        e.push(0);
        e.extend_from_slice(&slot.to_le_bytes());
        e.push(0);
        e.extend_from_slice(&item.to_le_bytes());
        e.extend_from_slice(&count.to_le_bytes());
        e.push(place);
        e.extend_from_slice(tail);
        e
    }

    const BAG_TAIL: [u8; 14] = [0x2d, 0, 0, 0, 0, 0x80, 0x99, 0xa6, 0x7d, 0xa2, 0x01, 0, 0, 0];
    const WAREHOUSE_TAIL: [u8; 15] = [0x1a, 0, 0, 0, 0, 0, 0x88, 0xdd, 0x7d, 0xa2, 0x01, 0, 0, 0, 0];

    #[test]
    fn a_login_list_gives_each_stack_its_place_and_end() {
        let mut body = vec![0x10, 0x02, 0x02, 0, 0, 0, 0, 0];
        body.extend(stack_bytes(0x000c_cf89, 0x021d, 503_700_032, 1, BAG, &BAG_TAIL));
        body.extend(stack_bytes(0x0007_0678, 0x0213, 503_700_031, 165, WAREHOUSE, &WAREHOUSE_TAIL));
        // A stack with no end time (Odyle Energy, Bound, 532000014).
        body.extend(stack_bytes(0x0010_72c7, 0x00bf, 532_000_014, 7, WAREHOUSE, &[0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        let got = list(&packet([0x11, 0x56], &body)).expect("a list");
        let stacks: Vec<_> = got.values().map(|s| (s.item, s.count, s.place, s.expires)).collect();
        assert_eq!(
            stacks,
            [
                (503_700_031, 165, WAREHOUSE, Some(1_797_408_000_000)),
                (503_700_032, 1, BAG, Some(1_797_404_400_000)),
                (532_000_014, 7, WAREHOUSE, None),
            ]
        );
    }

    #[test]
    fn a_change_moves_a_stack_and_empties_the_other() {
        // 09:07:33: six Odyle Energy into the warehouse (167 to 173), the
        // bag's stack used up.
        let mut body = vec![2];
        body.extend([1, 0]);
        body.extend(stack_bytes(1_023_544, 0x01a8, 503_700_031, 173, WAREHOUSE, &WAREHOUSE_TAIL));
        body.extend([2, 0]);
        body.extend(stack_bytes(183_868, 0x0113, 503_700_031, 0, BAG, &BAG_TAIL));
        let got = changes(&packet([0x1B, 0x56], &body)).expect("changes");
        assert_eq!(got.iter().map(|s| (s.instance, s.count, s.place)).collect::<Vec<_>>(), [(1_023_544, 173, WAREHOUSE), (183_868, 0, BAG)]);
    }

    /// The bag and warehouse followed through a real capture (skipped
    /// without one): `A2_INVENTORY_CAPTURE=<packets_20261129_140336.txt>
    /// cargo test --features desktop --lib inventory -- --nocapture`. That
    /// capture ends with the warehouse window's 173 Odyle Energy, 166 Small
    /// Odyle Energy and 7 without an end date, none in the bag.
    #[test]
    fn a_capture_ends_as_the_warehouse_window_showed() {
        use crate::capture::packet_accumulator::PacketAccumulator;
        use crate::capture::stream_processor::StreamProcessor;
        use crate::combat::data_storage::DataStorage;
        use crate::i18n::lookup::{NpcLookup, SkillLookup};
        use std::sync::Arc;
        let Ok(path) = std::env::var("A2_INVENTORY_CAPTURE") else {
            eprintln!("A2_INVENTORY_CAPTURE unset; skipping");
            return;
        };
        let storage = Arc::new(DataStorage::new());
        let mut processor = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        let mut acc = PacketAccumulator::new();
        let text = std::fs::read_to_string(path).expect("capture readable");
        let hex = |s: &str| -> Option<Vec<u8>> { (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect() };
        for line in text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let Some(bytes) = line.splitn(3, '|').nth(2).and_then(hex) else { continue };
            acc.append(&bytes);
            let consumed = processor.consume_stream(acc.snapshot());
            if consumed > 0 {
                acc.discard_bytes(consumed);
            }
        }
        let stacks = storage.entry_list().inventory.expect("a login's list came");
        eprintln!("{} stacks", stacks.len());
        let of = |item: u32, place: u8| stacks.iter().filter(|s| s.item == item && s.place == place).map(|s| s.count).sum::<u64>();
        assert_eq!(of(503_700_031, WAREHOUSE), 173, "Odyle Energy in the warehouse");
        assert_eq!(of(503_700_032, WAREHOUSE), 166, "Small Odyle Energy in the warehouse");
        assert_eq!(of(532_000_014, WAREHOUSE), 7, "Odyle Energy without an end date");
        assert_eq!(of(503_700_031, BAG) + of(503_700_032, BAG), 0, "none left in the bag");
        let ends = stacks.iter().find(|s| s.item == 503_700_031 && s.place == WAREHOUSE).and_then(|s| s.expires);
        assert_eq!(ends, Some(1_797_408_000_000), "ends 16 December 2026");
        assert_eq!(stacks.iter().find(|s| s.item == 532_000_014).and_then(|s| s.expires), None);
        assert_eq!(of(503_700_033, WAREHOUSE), 34, "Unknown Fissure tickets");
    }

    /// #209: the Server Storage (`02`) is kept beside the bag and the
    /// warehouse; places the meter doesn't know still are not.
    #[test]
    fn the_server_storage_is_kept() {
        use crate::combat::data_storage::DataStorage;
        let stack = |instance, place| Stack { instance, item: 630_610_002, count: 3, place, expires: None };
        let storage = DataStorage::new();
        storage.set_inventory([stack(1, BAG), stack(2, SERVER_STORAGE), stack(3, 0x07)], true);
        let mut kept: Vec<_> = storage.entry_list().inventory.expect("a login's list").iter().map(|s| (s.instance, s.place)).collect();
        kept.sort();
        assert_eq!(kept, [(1, BAG), (2, SERVER_STORAGE)]);
        // Taken out: a change with none left.
        storage.set_inventory([Stack { count: 0, ..stack(2, SERVER_STORAGE) }], false);
        assert_eq!(storage.entry_list().inventory.unwrap().len(), 1);
    }

    /// #214: a login's list brings the Server Storage's stacks too, not only
    /// the ones a `1B 56` changes later (2159 Refining Stones never showed).
    #[test]
    fn a_login_list_keeps_the_server_storage() {
        let mut body = vec![0x10, 0x02, 0x02, 0, 0, 0, 0, 0];
        body.extend(stack_bytes(0x000c_cf89, 0x021d, 503_700_032, 1, BAG, &BAG_TAIL));
        body.extend(stack_bytes(0x0011_0203, 0x0007, 630_610_002, 2159, SERVER_STORAGE, &[0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        body.extend(stack_bytes(0x0011_0204, 0x0008, 630_610_003, 4, 0x07, &[0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        let got = list(&packet([0x11, 0x56], &body)).expect("a list");
        let stacks: Vec<_> = got.values().map(|s| (s.item, s.count, s.place)).collect();
        assert_eq!(stacks, [(503_700_032, 1, BAG), (630_610_002, 2159, SERVER_STORAGE)]);
    }

    #[test]
    fn other_records_are_not_read() {
        assert_eq!(list(&packet([0x12, 0x56], &[0; 40])), None);
        assert_eq!(changes(&packet([0x1C, 0x56], &[0; 40])), None);
    }
}
