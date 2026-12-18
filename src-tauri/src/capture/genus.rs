//! Genus (the game's creature boards, `ECreatureType`): `00 90`, the whole
//! of it at login and on each map load (with the skill packets) and each
//! time the player opens the Genus window; the meter keeps the last one per
//! character (`character_sheets`).
//!
//! Read 2026-11-27 against the window (Cogni Insight Lv. 7, 3350 XP, six
//! lines): after `<len varint> 00 90`,
//!
//! - `u32` (the pet out), then `<n varint>` pets × (`u32` id, `u32` id,
//!   `u32` level): kept as `pets` (both ids the pet's, 1001 Black Dragon:
//!   181 pets in a 2026-12-17 capture); `<n varint>` × (`u32` id, `u32`
//!   value): not known yet, skipped;
//! - `<n u8>` × (`u8` genus, `u32` total) and a `u8`: kept as `totals`;
//! - `<n u8>` insights: `u8` genus twice, `u32` level, `u64` experience,
//!   `<n u8>` presets, each `u8` id, `<n u8>` lines, each line `u8` slot,
//!   `u8` grade (`ECreatureOptionGrade`, 0 an empty slot), `u16` stat
//!   (`EStat`, as the stat records), `i64` value, then two flags: locked,
//!   and one always set so far;
//! - `u8`: the preset in use.
//!
//! The flags are packed: a byte goes into the stream where the first flag
//! of eight is written, and the next seven take its other bits, lowest
//! first. A line has two, so one byte comes every fourth line, wherever it
//! falls (EB AB AA … in the sample; EB = locked, open, open, locked).

use crate::capture::stream_processor::read_varint;

const OPCODE: [u8; 2] = [0x00, 0x90];

/// Genus names by id (`ECreatureType`; the game's MAINTARGET_CREATURETYPE
/// strings in English).
pub const NAMES: [(u8, &str); 5] = [(2, "Cogni"), (3, "Fera"), (4, "Natura"), (5, "Varian"), (6, "Special")];

pub fn name(genus: u8) -> Option<&'static str> {
    NAMES.iter().find(|(id, _)| *id == genus).map(|(_, n)| *n)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Genus {
    /// The preset in use (1-3).
    pub preset: u8,
    pub insights: Vec<Insight>,
    /// Per genus, a total the game keeps (unnamed yet), for deriving later.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub totals: Vec<(u8, u32)>,
    /// Every pet the character has, `(pet id, level)` (Shugo's Ledger's ids):
    /// the build code's `p`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pets: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Insight {
    pub genus: u8,
    pub level: u32,
    pub exp: u64,
    pub presets: Vec<Preset>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub id: u8,
    /// The slots the preset has (unlocked by level), lines or not.
    pub slots: u8,
    /// The analysed lines; empty slots are left out.
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    pub slot: u8,
    pub grade: u8,
    pub stat: u16,
    pub value: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

impl Genus {
    /// The insights' lines in the preset in use.
    pub fn active_lines(&self, insight: &Insight) -> Vec<Line> {
        insight.presets.iter().find(|p| p.id == self.preset).map(|p| p.lines.clone()).unwrap_or_default()
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    flags: u8,
    used: u8,
}

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let bytes = self.data.get(self.at..self.at + N)?.try_into().ok()?;
        self.at += N;
        Some(bytes)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|[b]| b)
    }
    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
    fn varint(&mut self) -> Option<usize> {
        let v = read_varint(self.data, self.at);
        let len = usize::try_from(v.length).ok().filter(|&n| n > 0)?;
        self.at += len;
        usize::try_from(v.value).ok()
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        (self.at + n <= self.data.len()).then(|| self.at += n)
    }
    fn flag(&mut self) -> Option<bool> {
        if self.used == 0 || self.used == 8 {
            self.flags = self.u8()?;
            self.used = 0;
        }
        let bit = self.flags >> self.used & 1 == 1;
        self.used += 1;
        Some(bit)
    }
}

pub fn parse(packet: &[u8]) -> Option<Genus> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != OPCODE {
        return None;
    }
    let mut r = Reader { data: packet, at: at + 2, flags: 0, used: 0 };
    r.u32()?;
    let n = r.varint()?;
    if n > 10_000 {
        return None;
    }
    let pets = (0..n)
        .map(|_| {
            r.u32()?;
            Some((r.u32()?, r.u32()?))
        })
        .collect::<Option<Vec<_>>>()?;
    let n = r.varint()?;
    r.skip(n.checked_mul(8)?)?;
    let totals = (0..r.u8()?).map(|_| Some((r.u8()?, r.u32()?))).collect::<Option<Vec<_>>>()?;
    r.u8()?;
    let count = r.u8()?;
    if !(1..=8).contains(&count) {
        return None;
    }
    let mut insights = Vec::new();
    for _ in 0..count {
        let genus = r.u8()?;
        if r.u8()? != genus || !(1..=8).contains(&genus) {
            return None;
        }
        let (level, exp) = (r.u32()?, r.u64()?);
        let mut presets = Vec::new();
        for _ in 0..r.u8()? {
            let id = r.u8()?;
            let slots = r.u8()?;
            let mut lines = Vec::new();
            for _ in 0..slots {
                let (slot, grade, stat) = (r.u8()?, r.u8()?, r.u16()?);
                let value = r.u64()? as i64;
                let locked = r.flag()?;
                r.flag()?;
                if grade > 0 && stat > 0 {
                    lines.push(Line { slot, grade, stat, value, locked });
                }
            }
            presets.push(Preset { id, slots, lines });
        }
        insights.push(Insight { genus, level, exp, presets });
    }
    let preset = r.u8()?;
    (r.at == packet.len()).then_some(Genus { preset, insights, totals, pets })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &[u8] = include_bytes!("genus_sample.bin");

    #[test]
    fn the_genus_window_is_read_as_the_game_shows_it() {
        let g = parse(SAMPLE).expect("the sample parses to its end");
        assert_eq!(g.preset, 1);
        assert_eq!(g.insights.iter().map(|i| (i.genus, i.level)).collect::<Vec<_>>(), [(2, 7), (3, 7), (4, 6), (5, 5), (6, 1)]);
        let cogni = &g.insights[0];
        assert_eq!((name(cogni.genus), cogni.exp), (Some("Cogni"), 3350));
        // The window: PvE Attack 12 and 10, Cogni Block 12, HP 27, Boss
        // Attack 9, Back Attack Critical Hit 20; the gold locks on the
        // first, fourth and fifth.
        let lines: Vec<_> = g.active_lines(cogni).iter().map(|l| (l.slot, l.grade, l.stat, l.value, l.locked)).collect();
        assert_eq!(
            lines,
            [(0, 3, 56, 12, true), (1, 1, 400, 12, false), (2, 2, 193, 27, false), (3, 3, 56, 10, true), (4, 3, 50, 9, true), (5, 3, 100, 20, false)]
        );
        assert_eq!(cogni.presets.iter().map(|p| (p.id, p.slots)).collect::<Vec<_>>(), [(1, 7), (2, 7), (3, 7)]);
        assert_eq!(g.insights[1].presets[0].lines.len(), 6);
        assert_eq!(g.totals.len(), 6);
    }

    #[test]
    fn other_frames_and_cut_ones_are_not_read() {
        let mut other = SAMPLE.to_vec();
        other[3] = 0x91;
        assert_eq!(parse(&other), None);
        assert_eq!(parse(&SAMPLE[..SAMPLE.len() - 40]), None);
    }
}
