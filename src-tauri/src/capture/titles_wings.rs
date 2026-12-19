//! Your titles and wings, as the game lists them.
//!
//! After `<len varint>` and the opcode:
//!
//! - `79 56`, the titles you have: `<n varint>` × `i32` title id, then
//!   `<n varint>` × (`u8` category, `i32` title id), the titles worn (one per
//!   category). The record is read to its last byte.
//! - `7D 56`, a title gained: `i32` title id, nothing else.
//! - `72 56`, the wings you have: `<n varint>` × (`i32` wing id, `u8`
//!   enchant level), to its last byte.
//!
//! Both lists come as you enter the world from character select (a
//! 2026-12-18 Global capture: 238 titles, three worn, twelve wings, every
//! byte read; `titles_sample.bin`, `wings_sample.bin`), not when their
//! windows open. `73 56` (`i32` key, `i32` wing, `u8` level) is another
//! character's wing coming into view (30200400 with someone else's key), not
//! yours, so it is not read. The ids are the game's
//! (Title and Wing tables); the character sheet keeps them for Roster.
//!
//! The closet (appearances), as its Collection Effect window counts it:
//!
//! - `5B 8D`, as you enter the world: `<n varint>` × (`u32` skin, `u32`
//!   count) the skins you have (12-byte records in a newer layout: `i32`
//!   more), then `<n varint>` × (`u8` category, `i32` points), the
//!   Collection Effect points, then more not read (the skins worn). A
//!   2026-12-19 Global capture: 380 skins, then Helm 75, Pauldrons 67, Top
//!   66, Legs 61, Gloves 81, Shoes 74, Cloak 64, Mace 33, Earrings 30,
//!   Necklace 49, as the window showed. Opening the window sends nothing.
//! - `5D 8D`, the points alone (a skin gained, by its name; not seen yet).
//!
//! The categories are the game's (`CLOSET_CATEGORIES`); a map with one not
//! known, twice, or out of 0-500 points is not taken.
//!
//! The Pantheon's pieces (artworks, statues):
//!
//! - `AF 8A`, as you enter the world: `<n varint>` × (`u32` piece, `u8`
//!   display slot, 0 not displayed), every piece you have. A 2026-12-19
//!   Global login: 25 pieces, 15 displayed; Artwork: Urugugu 52 in slot 10.
//!   The ids by kind: artworks 1-205 (AgitDeco_Frame_052 is 52), statues
//!   from 1000 (Statue: Wraith Giselle, AgitDeco_Small_047, is 1046),
//!   large pieces from 5000.
//! - `B4 8A`, a piece put on display: `00 00`, `u32` piece, `u8` slot
//!   (Statue: Wraith Giselle into slot 16, then 1023 back into it).
//!   `B1 8A` says the same as a swap (`02`, `u32` old, `00`, `u32` new,
//!   `u8` slot). `96 E2` (`01 01 <n>` × (`u32` piece, `u8` slot), `00`)
//!   came alike before both, the statue in slot 16 each time, so it is not
//!   the display as it stands and is not read.

use super::stream_processor::read_varint;

/// One of the records above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// Every title you have, and the ones worn `(category, title)`.
    Titles { owned: Vec<i32>, worn: Vec<(u8, i32)> },
    TitleGained(i32),
    /// Every wing you have, `(wing, enchant level)`.
    Wings(Vec<(i32, u8)>),
    /// The closet's Collection Effect points, `(category, points)`.
    Closet(Vec<(u8, i32)>),
    /// Every Pantheon piece you have, `(piece, display slot or 0)`.
    Pantheon(Vec<(u32, u8)>),
    /// A Pantheon piece put on display, `(piece, slot)`.
    PantheonShown(u32, u8),
}

/// The closet's categories by number, as the Collection Effect counts them
/// (named as the build code aion2maps.com loads has them).
pub const CLOSET_CATEGORIES: [(u8, &str); 22] = [
    (1, "Helmet"), (2, "Shoulder"), (3, "Torso"), (4, "Pants"), (5, "Gloves"), (6, "Boots"), (7, "Cape"),
    (8, "Greatsword"), (9, "Sword"), (10, "Dagger"), (11, "Bow"), (12, "Magicbook"), (13, "Orb"), (14, "Mace"),
    (15, "Staff"), (16, "Earring"), (17, "Necklace"), (18, "EyeWear"), (19, "MouthWear"), (20, "ShoulderWear"),
    (21, "Gauntlet"), (22, "HeadWear"),
];

/// A closet category's name.
pub fn closet_category(id: u8) -> Option<&'static str> {
    CLOSET_CATEGORIES.iter().find(|(n, _)| *n == id).map(|(_, name)| *name)
}

/// A Collection Effect points map at `r`: each category known, once, 0-500.
fn closet_points(r: &mut Reader) -> Option<Vec<(u8, i32)>> {
    let n = r.count()?;
    if n == 0 || n > CLOSET_CATEGORIES.len() {
        return None;
    }
    let mut points: Vec<(u8, i32)> = Vec::with_capacity(n);
    for _ in 0..n {
        let (category, value) = (r.u8()?, r.i32()?);
        if closet_category(category).is_none() || !(0..=500).contains(&value) || points.iter().any(|(c, _)| *c == category) {
            return None;
        }
        points.push((category, value));
    }
    Some(points)
}

/// The record in a frame (`<len varint> <opcode> <body>`), if it is one.
pub fn parse(packet: &[u8]) -> Option<Record> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    let body = packet.get(at + 2..)?;
    match packet.get(at..at + 2)? {
        [0x79, 0x56] => {
            let mut r = Reader { data: body, at: 0 };
            let n = r.count()?;
            let owned = (0..n).map(|_| r.i32()).collect::<Option<Vec<_>>>()?;
            let n = r.count()?;
            let worn = (0..n).map(|_| Some((r.u8()?, r.i32()?))).collect::<Option<Vec<_>>>()?;
            (r.at == body.len()).then_some(Record::Titles { owned, worn })
        }
        [0x7D, 0x56] if body.len() == 4 => Some(Record::TitleGained(i32::from_le_bytes(body.try_into().ok()?))),
        [0x72, 0x56] => {
            let mut r = Reader { data: body, at: 0 };
            let n = r.count()?;
            let wings = (0..n).map(|_| Some((r.i32()?, r.u8()?))).collect::<Option<Vec<_>>>()?;
            (r.at == body.len()).then_some(Record::Wings(wings))
        }
        // The skins (8 bytes each, or 12 in the newer layout), then the points.
        [0x5B, 0x8D] => [8, 12].into_iter().find_map(|size| {
            let mut r = Reader { data: body, at: 0 };
            let n = r.count()?;
            r.at = r.at.checked_add(n.checked_mul(size)?).filter(|&at| at <= body.len())?;
            closet_points(&mut r)
        }).map(Record::Closet),
        [0xAF, 0x8A] => {
            let mut r = Reader { data: body, at: 0 };
            let n = r.count()?;
            let pieces = (0..n).map(|_| Some((r.i32()? as u32, r.u8()?))).collect::<Option<Vec<_>>>()?;
            (r.at == body.len()).then_some(Record::Pantheon(pieces))
        }
        [0xB4, 0x8A] if body.len() == 7 && body[..2] == [0, 0] => {
            Some(Record::PantheonShown(u32::from_le_bytes(body[2..6].try_into().ok()?), body[6]))
        }
        [0x5D, 0x8D] => {
            let mut r = Reader { data: body, at: 0 };
            closet_points(&mut r).filter(|_| r.at == body.len()).map(Record::Closet)
        }
        _ => None,
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    /// A list's length: a varint, and no more items than bytes left.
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(opcode: [u8; 2], body: &[u8]) -> Vec<u8> {
        let mut f = vec![0u8, opcode[0], opcode[1]];
        f.extend(body);
        f[0] = f.len() as u8 + 3;
        f
    }

    /// The closet as it came (2026-12-19): two skins here for the 380, then
    /// the points the Collection Effect window showed, then the rest.
    #[test]
    fn the_closet_points() {
        let mut body = vec![2];
        for (skin, count) in [(10_001_101u32, 1u32), (80_056_101, 1)] {
            body.extend(skin.to_le_bytes());
            body.extend(count.to_le_bytes());
        }
        let points = [(1u8, 75i32), (2, 67), (3, 66), (4, 61), (5, 81), (6, 74), (7, 64), (14, 33), (16, 30), (17, 49)];
        body.push(points.len() as u8);
        for (c, p) in points {
            body.push(c);
            body.extend(p.to_le_bytes());
        }
        body.extend([0, 1, 1, 0]);
        assert_eq!(parse(&frame([0x5B, 0x8D], &body)), Some(Record::Closet(points.to_vec())));
        assert_eq!(closet_category(14), Some("Mace"));
        // A category not known: not taken.
        let mut bad = body.clone();
        bad[2 * 8 + 2] = 99;
        assert_eq!(parse(&frame([0x5B, 0x8D], &bad)), None);
    }

    /// The Pantheon at a 2026-12-19 login (three of the 25 here), then
    /// Statue: Wraith Giselle put into slot 16.
    #[test]
    fn the_pantheon_pieces_and_display() {
        let mut body = vec![3];
        for (piece, slot) in [(52u32, 10u8), (1046, 0), (5015, 17)] {
            body.extend(piece.to_le_bytes());
            body.push(slot);
        }
        assert_eq!(parse(&frame([0xAF, 0x8A], &body)), Some(Record::Pantheon(vec![(52, 10), (1046, 0), (5015, 17)])));
        assert_eq!(parse(&frame([0xB4, 0x8A], &[0, 0, 0x16, 0x04, 0, 0, 0x10])), Some(Record::PantheonShown(1046, 16)));
    }

    #[test]
    fn the_titles_you_have_and_wear() {
        let mut body = vec![2];
        body.extend(1001i32.to_le_bytes());
        body.extend(1002i32.to_le_bytes());
        body.push(1);
        body.push(3);
        body.extend(1002i32.to_le_bytes());
        assert_eq!(
            parse(&frame([0x79, 0x56], &body)),
            Some(Record::Titles { owned: vec![1001, 1002], worn: vec![(3, 1002)] })
        );
        body.push(0);
        assert_eq!(parse(&frame([0x79, 0x56], &body)), None, "read to its last byte");
    }

    #[test]
    fn a_title_gained() {
        assert_eq!(parse(&frame([0x7D, 0x56], &1003i32.to_le_bytes())), Some(Record::TitleGained(1003)));
        assert_eq!(parse(&frame([0x7D, 0x56], &[1, 2, 3])), None);
    }

    #[test]
    fn the_wings_you_have() {
        let mut body = vec![2];
        body.extend(30001i32.to_le_bytes());
        body.push(3);
        body.extend(30002i32.to_le_bytes());
        body.push(0);
        assert_eq!(parse(&frame([0x72, 0x56], &body)), Some(Record::Wings(vec![(30001, 3), (30002, 0)])));
        assert_eq!(parse(&frame([0x72, 0x56], &[5, 1, 2])), None, "more wings than bytes");
    }

    /// The lists at a Global login (2026-12-18, entering the world from
    /// character select): 238 titles with three worn, twelve wings.
    #[test]
    fn a_login_s_lists() {
        let Some(Record::Titles { owned, worn }) = parse(include_bytes!("titles_sample.bin")) else { panic!("titles") };
        assert_eq!(owned.len(), 238);
        assert_eq!(owned[0], 11_010_001);
        assert_eq!(worn, vec![(1, 11_020_034), (2, 12_030_003), (3, 13_010_010)]);
        let Some(Record::Wings(wings)) = parse(include_bytes!("wings_sample.bin")) else { panic!("wings") };
        assert_eq!(wings.len(), 12);
        assert_eq!(wings[0], (30_101_000, 0));
        assert!(wings.contains(&(30_200_400, 0)));
    }

    #[test]
    fn other_records_are_not_these() {
        assert_eq!(parse(&frame([0x73, 0x56], &[0x1a, 0x2b, 0, 0, 0x50, 0xd2, 0xcc, 1, 0])), None);
    }
}
