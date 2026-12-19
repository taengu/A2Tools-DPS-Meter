//! Your skills: their levels (`00 51`) and the specialities chosen on each
//! (`00 39`), both sent whole at login and on each map load; `00 51` again
//! on each skill preset switch, and `0f 38` / `10 38` for one skill learnt,
//! levelled or unlearnt between them.
//!
//! Read 2026-11-27 against a Cleric's skill window:
//!
//! - `00 51`: `<n u8>` × (`u8` kind, `u32` skill, `u8` level, `u8` base
//!   level, `u8` bonus, `u8`, `u8` bonus, `u8` bonus, five zero bytes), a
//!   kind with bit `0x04` (05) followed by one more byte. The level is the
//!   base and the bonuses (Condemnation 16 = 10 + 4 + 2; 17 = 10 + 4 + 2 +
//!   1 with the third, 2026-12-19). It lists every skill learnt, the speciality
//!   forms too (17120120 is Radiant Recovery with its 1st and 2nd).
//! - `00 39`: `<n u8>` × (`u32` skill, `<n u8>` × (`u8` slot, `u32`
//!   speciality)), a speciality 0 an open slot. A speciality id is the skill's
//!   plus ten times its number (17010030: Earth's Retribution's 3rd).

use crate::capture::stream_processor::read_varint;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillLevel {
    pub skill: u32,
    /// As the skill window shows it: the base and both bonuses.
    pub level: u8,
    pub base_level: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Specialities {
    pub skill: u32,
    /// (slot from 1, speciality id), open slots left out.
    pub chosen: Vec<(u8, u32)>,
    /// The slots the skill has.
    pub slots: u8,
}

fn body(packet: &[u8], opcode: [u8; 2]) -> Option<&[u8]> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    (packet.get(at..at + 2)? == opcode).then(|| &packet[at + 2..])
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The level bonuses after the base level: bytes 7, 9 and 10 of an entry
/// (byte 8 is not one). Byte 10 came in December: a +1 on seven of a
/// Cleric's skills (Condemnation 17 = 10 + 4 + 2 + 1, 2026-12-19); not
/// counting it failed the whole list, and with it the skill-bar filter.
fn bonuses(b: &[u8]) -> u16 {
    u16::from(b[0]) + u16::from(b[2]) + u16::from(b[3])
}

/// `00 51`, read to its end or not at all.
pub fn parse_levels(packet: &[u8]) -> Option<Vec<SkillLevel>> {
    let b = body(packet, [0x00, 0x51])?;
    let n = *b.first()?;
    let mut at = 1;
    let mut out = Vec::with_capacity(usize::from(n));
    for _ in 0..n {
        let rec = b.get(at..at + 16)?;
        let (kind, skill) = (rec[0], u32_at(rec, 1)?);
        let (level, base) = (rec[5], rec[6]);
        if rec[11..].iter().any(|&x| x != 0) || u16::from(level) != u16::from(base) + bonuses(&rec[7..11]) {
            return None;
        }
        out.push(SkillLevel { skill, level, base_level: base });
        at += 16 + usize::from(kind & 0x04 != 0);
    }
    (at == b.len()).then_some(out)
}

/// One skill learnt, levelled or unlearnt since the whole list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillChange {
    /// `0f 38`: one entry laid out as in `00 51`, then `00 00 <u8>`: a
    /// Stigma learnt or levelled (Assault Mark 17700000 at 1, 17700010 at
    /// 5, 17700020 at 10), a bonus level from gear.
    Set(SkillLevel),
    /// `10 38`: `u32` skill gone (Noble Aura's 17440020 unlearnt; a lower
    /// form as a higher one comes).
    Removed(u32),
}

/// `0f 38` or `10 38`, read whole (2026-12-19, a Cleric's Stigmas: each
/// unlearn and learn came at once, the whole list `00 51` only later).
pub fn parse_change(packet: &[u8]) -> Option<SkillChange> {
    if let Some(b) = body(packet, [0x10, 0x38]) {
        return (b.len() == 4).then(|| u32_at(b, 0)).flatten().map(SkillChange::Removed);
    }
    let b = body(packet, [0x0F, 0x38])?;
    if b.len() != 13 || b[11] != 0 {
        return None;
    }
    let (skill, level, base) = (u32_at(b, 1)?, b[5], b[6]);
    (u16::from(level) == u16::from(base) + bonuses(&b[7..11]))
        .then_some(SkillChange::Set(SkillLevel { skill, level, base_level: base }))
}

/// `00 39`, read to its end or not at all.
pub fn parse_specialities(packet: &[u8]) -> Option<Vec<Specialities>> {
    let b = body(packet, [0x00, 0x39])?;
    let n = *b.first()?;
    let mut at = 1;
    let mut out = Vec::with_capacity(usize::from(n));
    for _ in 0..n {
        let skill = u32_at(b, at)?;
        let slots = *b.get(at + 4)?;
        at += 5;
        let mut chosen = Vec::new();
        for _ in 0..slots {
            let (slot, id) = (*b.get(at)?, u32_at(b, at + 1)?);
            if id != 0 {
                // A speciality of another skill means this isn't the record.
                if id / 10_000 != skill / 10_000 {
                    return None;
                }
                chosen.push((slot, id));
            }
            at += 5;
        }
        out.push(Specialities { skill, chosen, slots });
    }
    (at == b.len() && !out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(hex: &str) -> Vec<u8> {
        (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
    }

    /// The third bonus (byte 10): Condemnation 17 = 10 + 4 + 2 + 1. Without
    /// it the whole list was refused (2026-12-19).
    #[test]
    fn a_third_level_bonus() {
        let levels = parse_levels(&frame("130051010170bd0801110a040002010000000000")).expect("read");
        assert_eq!(levels, vec![SkillLevel { skill: 17_350_000, level: 17, base_level: 10 }]);
        assert_eq!(parse_levels(&frame("130051010170bd0801120a040002010000000000")), None, "a level not adding up");
    }

    /// Assault Mark learnt to 10, Noble Aura's form unlearnt (2026-12-19).
    #[test]
    fn a_skill_learnt_or_unlearnt() {
        assert_eq!(parse_change(&frame("130f3801b4140e010a0a0000000000000006")), None, "a byte more");
        assert_eq!(
            parse_change(&frame("130f3801b4140e010a0a000000000006")),
            Some(SkillChange::Set(SkillLevel { skill: 17_700_020, level: 10, base_level: 10 }))
        );
        // A gear bonus: 14 = 10 + 3 + 1.
        assert_eq!(
            parse_change(&frame("130f3801f80204010e0a030001000006")),
            Some(SkillChange::Set(SkillLevel { skill: 17_040_120, level: 14, base_level: 10 }))
        );
        assert_eq!(parse_change(&frame("0a1038140a01")), None, "not a skill's length");
        assert_eq!(parse_change(&frame("0a1038141d0a01")), Some(SkillChange::Removed(17_440_020)));
    }

    #[test]
    fn the_skill_levels_read_as_the_skill_window_shows_them() {
        let levels = parse_levels(include_bytes!("skill_levels_sample.bin")).expect("parses to its end");
        assert_eq!(levels.len(), 73);
        let of = |id| levels.iter().find(|l| l.skill == id).map(|l| (l.level, l.base_level));
        assert_eq!(of(17_010_000), Some((13, 10)), "Earth's Retribution");
        assert_eq!(of(17_350_000), Some((16, 10)), "Condemnation, both bonuses");
        assert_eq!(of(17_430_000), Some((20, 20)), "Prayer of Amplification");
        assert_eq!(of(17_120_120), Some((13, 10)), "a speciality form, after a kind 05 record");
        assert_eq!(levels.last().map(|l| l.skill), Some(17_440_020));
    }

    #[test]
    fn the_chosen_specialities_read_with_their_slots() {
        let s = parse_specialities(include_bytes!("skill_specialities_sample.bin")).expect("parses to its end");
        assert_eq!(s.len(), 17);
        assert_eq!(s[1], Specialities { skill: 17_010_000, chosen: vec![(1, 17_010_030), (2, 17_010_040)], slots: 3 });
        let stigma = s.iter().find(|x| x.skill == 17_400_000).unwrap();
        assert_eq!((stigma.slots, stigma.chosen.len()), (5, 4));
    }

    #[test]
    fn other_packets_are_not_taken_for_them() {
        assert_eq!(parse_levels(include_bytes!("skill_specialities_sample.bin")), None);
        assert_eq!(parse_specialities(include_bytes!("skill_levels_sample.bin")), None);
        let mut cut = include_bytes!("skill_levels_sample.bin").to_vec();
        cut.pop();
        assert_eq!(parse_levels(&cut), None);
    }
}
