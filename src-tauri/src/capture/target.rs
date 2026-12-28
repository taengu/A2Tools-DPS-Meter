//! Your target: `35 38`, sent as you select something and again whenever
//! what you selected changes whom it targets (the game's target of target).
//!
//! ```text
//! 0A 35 38 | 97 16 | 00 | 00
//!  len op   target       its target (varint, 0 none)
//! ```
//!
//! Read 2026-12-16 from the player's own demo: Astarte (2839) selected, then
//! Neakris (4308), the target cleared, Astarte and Neakris again; each pick
//! came as one of these, and clearing it sent nothing. In the Watcher Kaira
//! fight 26 of 29 named Kaira, the second id following whom she attacked; a
//! monster attacking you comes with your own id. Plugins get it as `target`.
//!
//! Clearing it is your client's doing: the server answers nothing, but the
//! client says so, in an encrypted frame read by its size alone, as the ping
//! request is (`combat::ping_tracker`). Recorded 2026-12-21 between the game
//! and its local relay: each Esc sent a 5-byte frame and nothing came back;
//! each pick a 6-byte one, answered by a `35 38` about 0.25 s later. In ten
//! minutes of play every one of the 27 five-byte frames was the target's: a
//! clear on its own, or right before a pick (clicking a target sends a clear
//! and then the pick, the same target coming back), or with a 6-byte frame in
//! the same millisecond as a monster died. So a clear is only one when no pick
//! follows it (`combat::data_storage`).

use crate::capture::stream_processor::read_varint;

const OPCODE: [u8; 2] = [0x35, 0x38];
/// An entity gone from your view: `47 36 <entity varint> ..`. Tropica, the
/// player's target, walked out of range at 03:01:33 on 2026-12-16 with this
/// as the last record naming them; nothing comes when a target is cleared.
const LEFT_VIEW: [u8; 2] = [0x47, 0x36];

/// The target and its own target (0 when it has none), if `packet` is a
/// `35 38` frame that makes sense.
pub fn parse(packet: &[u8]) -> Option<(i32, i32)> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != OPCODE {
        return None;
    }
    let target = read_varint(packet, at + 2);
    if target.length <= 0 || target.value <= 0 {
        return None;
    }
    let zero = at + 2 + target.length as usize;
    if *packet.get(zero)? != 0 {
        return None;
    }
    let of = read_varint(packet, zero + 1);
    if of.length <= 0 || of.value < 0 {
        return None;
    }
    Some((target.value, of.value))
}

/// What your client said about its target, in a segment it sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientTargeting {
    /// A 6-byte frame: a target picked (the server answers with `35 38`).
    Pick,
    /// A 5-byte frame: the target cleared, or about to be picked again.
    Clear,
}

const PICK_FRAME_BYTES: usize = 6;
const CLEAR_FRAME_BYTES: usize = 5;
/// The same frames as a relay tunnel wraps them: `05 23 <size>` then the
/// frame, whose length field is its size plus 3 (as the ping request's).
const RELAYED_PICK: [u8; 4] = [0x05, 0x23, 0x06, 0x09];
const RELAYED_CLEAR: [u8; 4] = [0x05, 0x23, 0x05, 0x08];

/// The picks and clears in `data`, a segment your client sent, in order.
/// Its frames are walked by their length fields (size plus 3); a segment
/// that doesn't walk is looked through for the relayed forms instead.
pub fn client_targeting(data: &[u8]) -> Vec<ClientTargeting> {
    let mut found = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        let len = read_varint(data, offset);
        let size = len.value as i64 - 3;
        if len.length <= 0 || size <= 0 || offset + size as usize > data.len() {
            found.clear();
            break;
        }
        match size as usize {
            PICK_FRAME_BYTES => found.push(ClientTargeting::Pick),
            CLEAR_FRAME_BYTES => found.push(ClientTargeting::Clear),
            _ => {}
        }
        offset += size as usize;
    }
    if found.is_empty() {
        for w in data.windows(4) {
            if w == RELAYED_PICK {
                found.push(ClientTargeting::Pick);
            } else if w == RELAYED_CLEAR {
                found.push(ClientTargeting::Clear);
            }
        }
    }
    found
}

/// The entity a `47 36` frame says left your view.
pub fn left_view(packet: &[u8]) -> Option<i32> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != LEFT_VIEW {
        return None;
    }
    let entity = read_varint(packet, at + 2);
    (entity.length > 0 && entity.value > 0).then_some(entity.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn reads_the_demo() {
        // Astarte selected, nobody targeted by her.
        assert_eq!(parse(&hex("0A3538971600000B3438")), Some((2839, 0)));
        // Neakris.
        assert_eq!(parse(&hex("0A3538D42100001B1C37")), Some((4308, 0)));
        // A monster attacking you (2636).
        assert_eq!(parse(&hex("0C3538A9B90200CC140B21")), Some((40105, 2636)));
    }

    /// The player's demo (2026-12-16) replayed: Astarte and Neakris arrive as
    /// players with their combat power and gear score. Skips unless
    /// A2_TARGET_CAPTURE names the capture (packets_20261215_053251.txt, or
    /// a slice of it from 01:40 on).
    #[test]
    fn the_demo_targets_reach_plugins() {
        use std::collections::HashMap;
        use std::sync::Arc;

        use crate::capture::packet_accumulator::PacketAccumulator;
        use crate::capture::stream_processor::StreamProcessor;
        use crate::combat::data_storage::DataStorage;
        use crate::i18n::lookup::{NpcLookup, SkillLookup};

        let Ok(path) = std::env::var("A2_TARGET_CAPTURE") else {
            eprintln!("A2_TARGET_CAPTURE unset; skipping");
            return;
        };
        let storage = Arc::new(DataStorage::new());
        let mut streams: HashMap<String, (StreamProcessor, PacketAccumulator)> = HashMap::new();
        let mut seq = 0;
        let mut events = Vec::new();
        for cap in crate::share::read_capture(std::path::Path::new(&path)).expect("capture") {
            let (processor, acc) = streams.entry(cap.stream.clone()).or_insert_with(|| {
                let p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
                (p, PacketAccumulator::new())
            });
            acc.append(&cap.bytes);
            let consumed = processor.consume_stream(acc.snapshot());
            if consumed > 0 {
                acc.discard_bytes(consumed);
            }
            if let Some((next, event)) = storage.target_since(seq) {
                seq = next;
                events.push(event);
            }
        }
        for e in &events {
            eprintln!("{e}");
        }
        for name in ["Astarte", "Neakris"] {
            let seen: Vec<_> = events.iter().filter(|e| e["player"] == true && e["name"] == name).collect();
            assert!(!seen.is_empty(), "{name} was targeted");
            assert!(seen.iter().all(|e| e["combatPower"].as_u64().is_some_and(|cp| cp > 1000)), "{name}: {seen:?}");
            assert!(seen.iter().all(|e| e["gearScore"].as_u64().is_some_and(|gs| gs > 100)), "{name}: {seen:?}");
        }
    }

    #[test]
    fn reads_who_left_view() {
        // Tropica (14342) out of range.
        assert_eq!(left_view(&hex("0A473686700A46")), Some(14342));
        assert_eq!(left_view(&hex("0A4736A2370100")), Some(7074));
        assert_eq!(left_view(&hex("0A3538867000")), None);
    }

    #[test]
    fn reads_your_clients_picks_and_clears_by_size() {
        use ClientTargeting::{Clear, Pick};
        // The recording (2026-12-21): a pick at 23:51:19.679, Esc at 22.095.
        assert_eq!(client_targeting(&hex("092ABF3FE2D6")), vec![Pick]);
        assert_eq!(client_targeting(&hex("087AA366EB")), vec![Clear]);
        // The 11-byte frame it sends every 50 ms, and the 13-byte ping.
        assert_eq!(client_targeting(&hex("0EFC89506B8001633EC8C3")), vec![]);
        assert_eq!(client_targeting(&hex("101468C645A57A5CDEF6446117")), vec![]);
        // Several frames in one segment, in order.
        assert_eq!(client_targeting(&hex("092ABF3FE2D6087AA366EB0EFC89506B8001633EC8C3")), vec![Pick, Clear]);
        // Through a relay tunnel.
        assert_eq!(client_targeting(&hex("052305087AA366EB")), vec![Clear]);
        assert_eq!(client_targeting(&hex("052306092ABF3FE2D6")), vec![Pick]);
        // A segment that doesn't walk and has no relayed frame.
        assert_eq!(client_targeting(&hex("FF0102")), vec![]);
    }

    #[test]
    fn other_frames_are_not_targets() {
        assert_eq!(parse(&hex("0A3638971600000B3438")), None);
        // No zero byte after the target.
        assert_eq!(parse(&hex("0935383538011010")), None);
        assert_eq!(parse(&hex("0A35")), None);
    }
}
