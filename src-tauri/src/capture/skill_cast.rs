//! A skill going off (`02 38`), every field of it.
//!
//! The meter needs only the caster and the skill (`stream_processor::
//! skill_use`, for a caster's class; Cooldowns reads the same two through its
//! plugin decoder). The rest is decoded and kept (`DataStorage::recent_casts`)
//! in case a use turns up. The layout, after the frame's length and opcode:
//!
//! ```text
//! caster   varint     the entity casting
//! extras   u8         bit 4: `charge_level` follows, bit 8: `charge_ms`
//! skill    u32 LE     with its specialisations (last digit 0 for a use)
//! seq      u8         the caster's cast counter, +1 a cast, wraps at 256
//! flags    u8         bit 2: `position` follows
//! target   varint     the entity aimed at (the caster's own id for 41%)
//! angle    f32 LE     the caster's facing, degrees
//! position 3 x f32 LE where a ground-aimed skill lands (x, y, z)
//! speed    varint     10000 = 100%: the caster's speed for this skill
//!                     (one player's ran 15920, 18920, and 10000 for skills
//!                     no speed changes)
//! kind     u8         1, or 2 for a few skills (17150000, 17410000,
//!                     18190000...): not known yet
//! duration varint     0 for most skills; ms for some (600, 2600, 3550,
//!                     20000): a cast or hold time, by the look of it
//! charge_level u8     with `extras` bit 4: the charges left after this
//!                     use, of a skill with charges (Skill AutoLoadType
//!                     Time); bit 8 without bit 4: none left
//! charge_ms varint    with `extras` bit 8: ms until its next charge is back
//! ```
//!
//! The two charge fields come only on skills with charges (every one of
//! 42,720 casts after the 2026-12-16 patch, the count never above the
//! skill's AutoLoadCount): Judgment's five went 4/6500, 3/5900, 2/5350,
//! 1/4750, then none/4150. Once read as a charged skill's level and a hold
//! time. Your own are sent to plugins (`DataStorage::own_charges_since`).
//!
//! Every `02 38` in seven Global captures after the 2026-12-16 patch (46,511
//! casts: two players' dev logs and the developer's own) reads to its last
//! byte this way. The names after `target` are guesses from what the values
//! do; the layout is not. Read on 2026-12-18; the patch removed `01 38`, the
//! skill-used record, so this is the one record of a skill going off.

/// One `02 38`.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillCast {
    pub caster: i32,
    /// The byte after the caster: which optional fields come at the end.
    pub extras: u8,
    pub skill: i32,
    pub seq: u8,
    /// The byte after `seq`: bit 2, a ground position comes.
    pub flags: u8,
    pub target: i32,
    pub angle: f32,
    pub position: Option<[f32; 3]>,
    pub speed: u32,
    pub kind: u8,
    pub duration: u32,
    pub charge_level: Option<u8>,
    pub charge_ms: Option<u32>,
}

/// The caster and skill of a `02 38` frame (`<length varint> 02 38 ...`),
/// and the position after the skill id. `None` for another opcode.
pub(crate) fn head(packet: &[u8]) -> Option<(i32, i32, usize)> {
    let (_, at) = varint(packet, 0)?;
    if packet.get(at..at + 2)? != [0x02, 0x38] {
        return None;
    }
    let (caster, len) = varint(packet, at + 2)?;
    if caster == 0 {
        return None;
    }
    let skill_at = at + 2 + len + 1;
    let skill = i32::from_le_bytes(packet.get(skill_at..skill_at + 4)?.try_into().ok()?);
    Some((i32::try_from(caster).ok()?, skill, skill_at + 4))
}

/// The whole cast, or `None` when the frame isn't a `02 38` or doesn't read
/// to its last byte this way (a layout the game changed: the caster and
/// skill still come from `head`).
pub fn parse(packet: &[u8]) -> Option<SkillCast> {
    let (caster, skill, mut at) = head(packet)?;
    let (_, len_bytes) = varint(packet, 0)?;
    let caster_len = varint(packet, len_bytes + 2)?.1;
    let extras = *packet.get(len_bytes + 2 + caster_len)?;
    let seq = *packet.get(at)?;
    let flags = *packet.get(at + 1)?;
    at += 2;
    let (target, n) = varint(packet, at)?;
    at += n;
    let angle = f32_at(packet, at)?;
    at += 4;
    let position = if flags & 2 != 0 {
        let p = [f32_at(packet, at)?, f32_at(packet, at + 4)?, f32_at(packet, at + 8)?];
        at += 12;
        Some(p)
    } else {
        None
    };
    let (speed, n) = varint(packet, at)?;
    at += n;
    let kind = *packet.get(at)?;
    at += 1;
    let (duration, n) = varint(packet, at)?;
    at += n;
    let charge_level = if extras & 4 != 0 {
        let v = *packet.get(at)?;
        at += 1;
        Some(v)
    } else {
        None
    };
    let charge_ms = if extras & 8 != 0 {
        let (v, n) = varint(packet, at)?;
        at += n;
        Some(u32::try_from(v).ok()?)
    } else {
        None
    };
    if at != packet.len() {
        return None;
    }
    Some(SkillCast {
        caster,
        extras,
        skill,
        seq,
        flags,
        target: i32::try_from(target).ok()?,
        angle,
        position,
        speed: u32::try_from(speed).ok()?,
        kind,
        duration: u32::try_from(duration).ok()?,
        charge_level,
        charge_ms,
    })
}

/// A little-endian base-128 varint at `at`: its value and byte count.
fn varint(packet: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..10 {
        let b = *packet.get(at + i)?;
        value |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn f32_at(packet: &[u8], at: usize) -> Option<f32> {
    Some(f32::from_le_bytes(packet.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    /// A frame as the game sends it: length (counting 3 more), `02 38`, body.
    fn frame(body: &str) -> Vec<u8> {
        let body = hex(body);
        let mut f = vec![(body.len() + 3 + 3) as u8, 0x02, 0x38];
        f.extend(body);
        f
    }

    /// Casts from a Gladiator's 2026-12-17 capture (caster 9364, `94 49`).
    #[test]
    fn a_cast_on_a_target() {
        let c = parse(&frame("94 49 00 b8 3c 22 00 0b 00 94 49 e0 3e aa 43 90 4e 01 00")).unwrap();
        assert_eq!((c.caster, c.skill, c.seq, c.target), (9364, 2_243_768, 11, 9364));
        assert!((c.angle - 340.49).abs() < 0.01);
        assert_eq!((c.position, c.speed, c.kind, c.duration), (None, 10_000, 1, 0));
        assert_eq!((c.charge_level, c.charge_ms), (None, None));
    }

    #[test]
    fn a_ground_aimed_cast_carries_where_it_lands() {
        let c = parse(&frame(
            "94 49 00 aa c8 a7 00 84 02 94 49 95 b3 ae 42 d1 a0 ab 45 57 e6 ba 46 55 04 95 c5 c9 7d 01 00",
        ))
        .unwrap();
        assert_eq!((c.seq, c.flags, c.speed), (0x84, 2, 16_073));
        let [x, y, z] = c.position.unwrap();
        assert!((x - 5492.1).abs() < 0.1 && (y - 23923.2).abs() < 0.1 && (z + 4768.5).abs() < 0.1);
    }

    #[test]
    fn a_held_skill_carries_its_time_and_a_charged_one_its_level() {
        let held = parse(&frame("94 49 00 a8 f5 ae 00 02 00 94 49 04 b6 ba c0 e1 75 01 b8 8e 03")).unwrap();
        assert_eq!((held.speed, held.duration), (15_073, 51_000));
        let charged = parse(&frame("94 49 0c 5e 4e a9 00 e4 00 94 49 27 47 da 42 90 4e 01 00 01 e8 84 01")).unwrap();
        assert_eq!((charged.extras, charged.charge_level, charged.charge_ms), (12, Some(1), Some(17_000)));
        let timed = parse(&frame("94 49 08 5e 4e a9 00 e4 00 94 49 27 47 da 42 90 4e 01 00 d0 5a")).unwrap();
        assert_eq!((timed.charge_level, timed.charge_ms), (None, Some(11_600)));
    }

    #[test]
    fn another_layout_reads_nothing_but_keeps_the_caster_and_skill() {
        let short = frame("94 49 00 b8 3c 22 00 0b 00 94 49 e0 3e aa 43 90 4e 01");
        assert_eq!(parse(&short), None);
        assert_eq!(head(&short).map(|(c, s, _)| (c, s)), Some((9364, 2_243_768)));
        let longer = frame("94 49 00 b8 3c 22 00 0b 00 94 49 e0 3e aa 43 90 4e 01 00 ff");
        assert_eq!(parse(&longer), None);
        assert_eq!(parse(&[0x05, 0x01, 0x38, 0x9f, 0x1a]), None);
    }
}
