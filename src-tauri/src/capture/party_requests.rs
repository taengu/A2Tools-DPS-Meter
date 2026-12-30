use std::collections::BTreeMap;

/// Compare absolute deadlines to server time live and capture time in replay.
pub(crate) fn now_ms() -> u64 {
    #[cfg(feature = "desktop")]
    let offset = crate::server_clock::offset_ms();
    #[cfg(not(feature = "desktop"))]
    let offset = 0;
    crate::clock::now_ms_with_offset(offset).max(0) as u64
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Application {
    pub post_id: u32,
    pub character_id: u64,
    pub class_code: u32,
    pub level: u32,
    pub gear_score: u32,
    pub name: String,
    pub server_id: u16,
    pub combat_power: u32,
    pub deadline: u64,
}

pub(crate) enum Update {
    Apply(Application),
    Withdraw(u64),
}

pub(crate) fn parse(payload: &[u8]) -> Option<Update> {
    match payload.get(..2)? {
        [0x07, 0x97] => {
            let name_end = 27 + usize::from(*payload.get(26)?);
            let tail = payload.get(name_end..)?;
            if tail.len() != 23 || tail[2..6] != [0; 4] || tail[10..14] != [0; 4] {
                return None;
            }
            let name = std::str::from_utf8(&payload[27..name_end]).ok()?;
            if name.trim().is_empty() || name.chars().any(char::is_control) {
                return None;
            }
            Some(Update::Apply(Application {
                post_id: u32::from_le_bytes(payload[2..6].try_into().ok()?),
                character_id: u64::from_le_bytes(payload[6..14].try_into().ok()?),
                class_code: u32::from_le_bytes(payload[14..18].try_into().ok()?),
                level: u32::from_le_bytes(payload[18..22].try_into().ok()?),
                gear_score: u32::from_le_bytes(payload[22..26].try_into().ok()?),
                name: name.to_owned(),
                server_id: u16::from_le_bytes(tail[..2].try_into().ok()?),
                combat_power: u32::from_le_bytes(tail[6..10].try_into().ok()?),
                deadline: u64::from_le_bytes(tail[15..23].try_into().ok()?),
            }))
        }
        [0x25, 0x97] => Some(Update::Withdraw(u64::from_le_bytes(payload[2..].try_into().ok()?))),
        _ => None,
    }
}

#[derive(Default)]
pub(crate) struct Pending {
    post_id: Option<u32>,
    applications: BTreeMap<u64, Application>,
}

impl Pending {
    pub fn apply(&mut self, update: Update, now: u64) {
        match update {
            Update::Apply(application) if application.deadline > now => {
                if self.post_id != Some(application.post_id) {
                    self.applications.clear();
                    self.post_id = Some(application.post_id);
                }
                self.expire(now);
                self.applications.insert(application.character_id, application);
            }
            Update::Withdraw(id) => self.remove(id),
            _ => {}
        }
    }

    pub fn remove(&mut self, character_id: u64) {
        self.applications.remove(&character_id);
    }

    fn expire(&mut self, now: u64) {
        self.applications.retain(|_, application| application.deadline > now);
    }

    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub fn snapshot(&self, now: u64) -> Vec<Application> {
        self.applications.values().filter(|request| request.deadline > now).cloned().collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const APPLICATION: &[u8] = &[
        0x07, 0x97, 0x44, 0x33, 0x22, 0x11, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x34, 0x12,
        0x1a, 0, 0, 0, 0x2d, 0, 0, 0, 0xf0, 0x49, 2, 0, 8,
        b'T', b'e', b's', b't', b'M', b'a', b'g', b'e',
        0x34, 0x12, 0, 0, 0, 0, 0x86, 0x23, 4, 0, 0, 0, 0, 0,
        1, 0xa0, 0x39, 0x19, 0xc3, 0xa2, 1, 0, 0,
    ];
    const WITHDRAWAL: &[u8] = &[0x25, 0x97, 6, 5, 4, 3, 2, 1, 0x34, 0x12];
    const ID: u64 = 0x1234010203040506;
    const DEADLINE: u64 = 1798569540000;

    #[test]
    fn parses_verified_fields_and_rejects_partial_frames() {
        let Some(Update::Apply(application)) = parse(APPLICATION) else { panic!("application missing") };
        assert_eq!(application, Application {
            post_id: 0x11223344,
            character_id: ID,
            class_code: 26,
            level: 45,
            gear_score: 150000,
            name: "TestMage".into(),
            server_id: 0x1234,
            combat_power: 271238,
            deadline: DEADLINE,
        });
        for length in 0..APPLICATION.len() {
            assert!(parse(&APPLICATION[..length]).is_none());
        }
        let mut malformed = APPLICATION.to_vec();
        malformed[27] = 0xff;
        assert!(parse(&malformed).is_none());
        assert!(parse(&WITHDRAWAL[..9]).is_none());
    }

    #[test]
    fn snapshot_filters_expired_applications_without_mutating_pending_state() {
        let mut pending = Pending::default();
        pending.apply(parse(APPLICATION).unwrap(), DEADLINE - 1);
        assert_eq!(pending.snapshot(DEADLINE - 1).len(), 1);
        assert!(pending.snapshot(DEADLINE).is_empty());
        assert_eq!(pending.applications.len(), 1);
    }

    #[test]
    fn tracks_concurrent_repeated_and_terminal_updates() {
        let mut pending = Pending::default();
        let now = DEADLINE - 24_320;
        pending.apply(parse(APPLICATION).unwrap(), now);
        let mut second = APPLICATION.to_vec();
        second[6] = 7;
        pending.apply(parse(&second).unwrap(), now);
        assert_eq!(pending.snapshot(now).len(), 2);
        assert!(parse(&[0x09, 0x97, 0, 0]).is_none());
        assert_eq!(pending.snapshot(now).len(), 2);
        pending.apply(parse(WITHDRAWAL).unwrap(), now);
        assert_eq!(pending.snapshot(now)[0].character_id, ID + 1);
        pending.apply(parse(APPLICATION).unwrap(), now);
        let mut repeat = APPLICATION.to_vec();
        let deadline_offset = repeat.len() - 8;
        repeat[deadline_offset..].copy_from_slice(&(DEADLINE + 1000).to_le_bytes());
        pending.apply(parse(&repeat).unwrap(), now + 1000);
        assert_eq!(pending.snapshot(now).len(), 2);
        assert_eq!(pending.snapshot(DEADLINE)[0].character_id, ID);
        pending.remove(ID);
        assert!(pending.snapshot(DEADLINE).is_empty());

        pending.apply(parse(APPLICATION).unwrap(), now);
        second[2] = 0x45;
        pending.apply(parse(&second).unwrap(), now);
        assert_eq!(pending.snapshot(now).len(), 1);
        assert_eq!(pending.snapshot(now)[0].character_id, ID + 1);
        assert!(pending.snapshot(DEADLINE).is_empty());

        pending.apply(parse(APPLICATION).unwrap(), DEADLINE);
        assert!(pending.snapshot(DEADLINE).is_empty());
    }
}
