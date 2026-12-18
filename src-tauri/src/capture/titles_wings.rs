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

use super::stream_processor::read_varint;

/// One of the records above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    /// Every title you have, and the ones worn `(category, title)`.
    Titles { owned: Vec<i32>, worn: Vec<(u8, i32)> },
    TitleGained(i32),
    /// Every wing you have, `(wing, enchant level)`.
    Wings(Vec<(i32, u8)>),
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
