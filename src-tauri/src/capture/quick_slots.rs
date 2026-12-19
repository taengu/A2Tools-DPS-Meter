//! Your quick-slot bar (`00 56`): the skills and items on it, as the game
//! sends it on entering the world (login and map load).
//!
//! After `<len varint> 00 56`: `<n varint>` slots, each
//!
//! ```text
//! u8 flags (bit 0: a stack follows)  u8 slot  u8 kind (0 skill, 1 item, ...)
//! i64 item instance  i32 item id  i32 skill id
//! [flags & 1: <n varint> × i32 skill id]   the skills stacked on the slot, its own first
//! u8 macro  i32 social action  u8 toggle
//! ```
//!
//! read to its last byte (a 2026-12-18 Global login: 19 slots, eight skills
//! with their stacks, eight items; `quick_slots_sample.bin`). The layout as
//! another Global tool reads it (QuickSlotList_NT). Cooldowns hides a skill
//! in another loadout by it (`DataStorage::own_skill_bar`).
//!
//! `05 56` is the same list holding only the slots just changed: a skill
//! dragged to another place (the two slots it left and joined), or a preset
//! switch (the slots that differ: slot 22 going Noble Aura, empty, Noble
//! Aura, Assault Mark through presets 1-4, 2026-12-19, with the skill list
//! `00 51` sent again, `capture::skills`).
//!
//! `93 e2` is a preset's skill slots, `<preset u8> <n u8>` × (`u8` 3, `u8`
//! preset, `u8` slot, `i32` skill, `<m u8>` × `i32` stack), an empty slot
//! tagged 2 without the skill (`loadout_sample.bin`). It comes on editing a
//! preset, with the edit (`08 56`, not read), the preset in use or not, and
//! for the one in use no `05 56` comes: it is the bar then (Noble Aura taken
//! off preset 1's bar in use, 2026-12-19), not otherwise (Catson's preset 1,
//! 2026-12-18). `90 e2` says the preset switched to; see
//! `DataStorage::note_quick_slots` for before any switch.

use super::stream_processor::read_varint;

/// One slot of the bar.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Slot {
    pub slot: u8,
    pub kind: u8,
    pub item: i32,
    pub skill: i32,
    /// The skills stacked on it, its own first; 0 for an empty place.
    pub stack: Vec<i32>,
}

/// A record of the bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// The whole bar (`00 56`).
    Whole(Vec<Slot>),
    /// The slots that changed (`05 56`).
    Changed(Vec<Slot>),
    /// A preset's skill slots (`93 e2`), with its number, sent on editing
    /// it: the bar when it is the preset in use.
    Loadout(u8, Vec<Slot>),
    /// The skill preset switched to (`90 e2`: `00 00 02 <preset> 00 00`;
    /// 2, 3, 4, 3, 2, 1 as the window's toast said, 2026-12-19). Not sent at
    /// login.
    Switched(u8),
}

/// The record in a frame, if it is one of these.
pub fn parse_record(packet: &[u8]) -> Option<Record> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    let body = packet.get(at + 2..)?;
    match packet.get(at..at + 2)? {
        [0x00, 0x56] => slots(body).map(Record::Whole),
        [0x05, 0x56] => slots(body).map(Record::Changed),
        [0x93, 0xE2] => loadout(body).map(|slots| Record::Loadout(body[0], slots)),
        [0x90, 0xE2] => (body.len() == 6 && body[2] == 2 && (1..=8).contains(&body[3])).then_some(Record::Switched(body[3])),
        _ => None,
    }
}

/// The bar in a `00 56` frame, if it is one.
pub fn parse(packet: &[u8]) -> Option<Vec<Slot>> {
    match parse_record(packet)? {
        Record::Whole(s) => Some(s),
        _ => None,
    }
}

/// A loadout's skill slots, read to the record's last byte: each entry
/// checked (its loadout the record's, at most four stacked). An empty slot
/// is tagged 2 and has no skill field (`u8 2, u8 loadout, u8 slot, <m u8>
/// × i32`); it can sit between skills (Catson's loadout 1 with slot 2
/// empty, 2026-12-18). Reading stopped at the first one: every skill after
/// it fell off the bar and hid with "Only skills on your skill bar". A
/// record not read to its end is none, so the bar kept stays.
fn loadout(body: &[u8]) -> Option<Vec<Slot>> {
    let mut r = Reader { data: body, at: 0 };
    let (number, n) = (r.u8()?, r.u8()?);
    if n == 0 || n > 32 {
        return None;
    }
    let mut slots = Vec::with_capacity(usize::from(n));
    for _ in 0..n {
        let tag = r.u8()?;
        if !matches!(tag, 2 | 3) || r.u8()? != number {
            return None;
        }
        let slot = r.u8()?;
        let skill = if tag == 3 { r.i32()? } else { 0 };
        let m = r.u8()?;
        if m > 4 {
            return None;
        }
        let stack = (0..m).map(|_| r.i32()).collect::<Option<Vec<_>>>()?;
        if tag == 3 {
            slots.push(Slot { slot, kind: 0, item: 0, skill, stack });
        }
    }
    (r.at == body.len()).then_some(slots)
}

/// A list of slots (`00 56`, `05 56`), read to its last byte.
fn slots(body: &[u8]) -> Option<Vec<Slot>> {
    let mut r = Reader { data: body, at: 0 };
    let n = r.count()?;
    let mut slots = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        let flags = r.u8()?;
        if flags > 1 {
            return None;
        }
        let (slot, kind) = (r.u8()?, r.u8()?);
        r.skip(8)?;
        let (item, skill) = (r.i32()?, r.i32()?);
        let stack = if flags & 1 != 0 {
            let m = r.count()?;
            (0..m).map(|_| r.i32()).collect::<Option<Vec<_>>>()?
        } else {
            Vec::new()
        };
        r.skip(1 + 4 + 1)?;
        slots.push(Slot { slot, kind, item, skill, stack });
    }
    (r.at == body.len()).then_some(slots)
}

/// The skills on a bar: every skill slot's skill and its stack, once each.
pub fn skills(slots: &[Slot]) -> Vec<i32> {
    let mut out: Vec<i32> = Vec::new();
    for s in slots {
        for id in std::iter::once(s.skill).chain(s.stack.iter().copied()) {
            if id > 0 && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn count(&mut self) -> Option<usize> {
        let v = read_varint(self.data, self.at);
        let len = usize::try_from(v.length).ok().filter(|&n| n > 0)?;
        self.at += len;
        let n = usize::try_from(v.value).ok()?;
        (n <= self.data.len().saturating_sub(self.at)).then_some(n)
    }
    fn u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.at)?;
        self.at += 1;
        Some(b)
    }
    fn i32(&mut self) -> Option<i32> {
        let v = i32::from_le_bytes(self.data.get(self.at..self.at + 4)?.try_into().ok()?);
        self.at += 4;
        Some(v)
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        (self.at + n <= self.data.len()).then(|| self.at += n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_s_bar() {
        let slots = parse(include_bytes!("quick_slots_sample.bin")).unwrap();
        assert_eq!(slots.len(), 19);
        assert_eq!(slots[1].skill, 17_350_000);
        assert_eq!(slots[1].stack, vec![17_350_000, 17_080_000, 17_070_000, 17_040_000]);
        assert_eq!(slots.iter().filter(|s| s.kind == 1).count(), 8);
        let skills = skills(&slots);
        assert!(skills.contains(&17_080_000) && skills.contains(&17_440_000));
        assert!(!skills.contains(&0));
        assert_eq!(skills.len(), skills.iter().collect::<std::collections::HashSet<_>>().len());
    }

    /// Preset 3's record: its twelve skill slots (0-7, 20-23), the same
    /// skills as the login's bar.
    #[test]
    fn a_preset_s_record() {
        let Some(Record::Loadout(_, slots)) = parse_record(include_bytes!("loadout_sample.bin")) else { panic!("loadout") };
        assert_eq!(slots.len(), 11, "slots 0-7 and 20-22; slot 23's entry is no skill's");
        assert_eq!(slots[1].stack, vec![17_350_000, 17_080_000, 17_070_000, 17_040_000]);
        let login = skills(&parse(include_bytes!("quick_slots_sample.bin")).unwrap());
        let mut a = skills(&slots);
        let mut b = login;
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
    }

    /// Loadout 1 after Assault Shock (18700000) moved from slot 1's stack to
    /// slot 3, with slot 2 empty (Catson, 2026-12-18): every slot after the
    /// empty one is read, the moved skill with them.
    #[test]
    fn a_loadout_with_an_empty_slot_between() {
        let hex = "a40293e2010c03010090cf12010490cf1201000000000000000000000000030101202f140104202f1401e09213010000
            0000c04413010201020400000000000000000000000000000000030103e0561d0104e0561d0100000000000000000000
            000003010420111901042011190100000000000000000000000003010510791601041079160100000000000000000000
            0000030106d0dc150104d0dc1501000000000000000010081401030107603c170104603c170170f2140100e113010000
            0000030114801915010480191501000000000000000000000000030115b08e150104b08e150100000000000000000000
            0000030116407d140104407d140100000000000000000000000003011750151701045015170100000000000000000000
            0000";
        let hex: String = hex.split_whitespace().collect();
        let frame: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let Some(Record::Loadout(_, slots)) = parse_record(&frame) else { panic!("loadout") };
        assert_eq!(slots.iter().map(|s| s.slot).collect::<Vec<_>>(), vec![0, 1, 3, 4, 5, 6, 7, 20, 21, 22, 23]);
        assert!(matches!(parse_record(&frame), Some(Record::Loadout(1, _))));
        assert_eq!(parse_record(&[0x09, 0x90, 0xE2, 0, 0, 2, 3, 0, 0]), Some(Record::Switched(3)));
        let skills = skills(&slots);
        assert!(skills.contains(&18_700_000) && skills.contains(&18_290_000));
        assert!(!skills.contains(&0));
        // Cut short, it is none: the bar kept stays.
        assert_eq!(parse_record(&frame[..frame.len() - 1]), None);
    }

    /// A skill moved between two slots (2026-12-18, Light of Regeneration
    /// 17090000 from slot 7's stack to slot 6's): the two slots as they are now.
    #[test]
    fn a_slot_changed() {
        let hex = "02010600000000000000000000000000c080090104c080090130b00501d0c5040100000000000000000000010700000000                   000000000000000000f0f5090104f0f50901000000000000000000000000000000000000";
        let hex: String = hex.split_whitespace().collect();
        let body: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        assert_eq!(body.len(), 85);
        let mut frame = vec![0u8, 0x05, 0x56];
        frame.extend(body);
        frame[0] = frame.len() as u8 + 3;
        let Some(Record::Changed(slots)) = parse_record(&frame) else { panic!("changed") };
        assert_eq!(slots.iter().map(|s| s.slot).collect::<Vec<_>>(), vec![6, 7]);
        assert_eq!(slots[0].stack, vec![17_400_000, 17_150_000, 17_090_000, 0]);
        assert_eq!(slots[1].skill, 17_430_000);
    }

    #[test]
    fn another_record_or_a_short_one_is_none() {
        let mut b = include_bytes!("quick_slots_sample.bin").to_vec();
        b.pop();
        assert_eq!(parse(&b), None);
        assert_eq!(parse(&[0x05, 0x01, 0x56, 0, 0]), None);
    }
}
