//! Your skills: their levels (`00 51`) and the specialities chosen on each
//! (`00 39`), both sent whole at login and on each map load.
//!
//! Read 2026-11-27 against a Cleric's skill window:
//!
//! - `00 51`: `<n u8>` × (`u8` kind, `u32` skill, `u8` level, `u8` base
//!   level, `u8` bonus, `u8`, `u8` bonus, six zero bytes), a kind with bit
//!   `0x04` (05) followed by one more byte. The level is base + both bonuses
//!   (Condemnation 16 = 10 + 4 + 2). It lists every skill, the speciality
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

/// `00 51`, read to its end or not at all.
pub fn parse_levels(packet: &[u8]) -> Option<Vec<SkillLevel>> {
    let b = body(packet, [0x00, 0x51])?;
    let n = *b.first()?;
    let mut at = 1;
    let mut out = Vec::with_capacity(usize::from(n));
    for _ in 0..n {
        let rec = b.get(at..at + 16)?;
        let (kind, skill) = (rec[0], u32_at(rec, 1)?);
        let (level, base, bonus, extra) = (rec[5], rec[6], rec[7], rec[9]);
        if rec[10..].iter().any(|&x| x != 0) || u16::from(level) != u16::from(base) + u16::from(bonus) + u16::from(extra) {
            return None;
        }
        out.push(SkillLevel { skill, level, base_level: base });
        at += 16 + usize::from(kind & 0x04 != 0);
    }
    (at == b.len()).then_some(out)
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
