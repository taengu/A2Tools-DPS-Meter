//! Replays a capture and prints your party's Ready marks (`events:ready`,
//! #221) each time they change, to check them against what the player saw.
//!
//! A2_READY_CAPTURE: a `packets_*.txt` that runs through a party formed for a
//! dungeon. The one of 2026-12-12 (00:50 to 01:09, +08:00): the player, not
//! leading, joined a party with three members already Ready, marked Ready and
//! undid it a few times, while others joined, marked Ready and left.
//! Skips when the variable is unset.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use a2tools_dps_meter_lib::capture::packet_accumulator::PacketAccumulator;
use a2tools_dps_meter_lib::capture::stream_processor::StreamProcessor;
use a2tools_dps_meter_lib::combat::data_storage::DataStorage;
use a2tools_dps_meter_lib::i18n::lookup::{NpcLookup, SkillLookup};
use a2tools_dps_meter_lib::share::read_capture;

#[test]
fn ready_marks_follow_the_capture() {
    let Ok(path) = std::env::var("A2_READY_CAPTURE") else { return };
    let packets = read_capture(Path::new(&path)).expect("a capture");
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data");
    let npc = Arc::new(NpcLookup::new());
    npc.load_from_json(&std::fs::read_to_string(data.join("i18n/npcs/en.json")).unwrap());
    let sk = Arc::new(SkillLookup::new());
    sk.load_from_json(&std::fs::read_to_string(data.join("i18n/skills/en.json")).unwrap());
    let storage = Arc::new(DataStorage::new());
    let mut proc = StreamProcessor::new(storage.clone(), sk, npc);
    let mut streams: HashMap<String, PacketAccumulator> = HashMap::new();
    let mut last = None;
    for p in &packets {
        proc.set_override_timestamp(Some(p.captured_at_ms));
        let acc = streams.entry(p.stream.clone()).or_insert_with(PacketAccumulator::new);
        acc.append(&p.bytes);
        let used = proc.consume_stream(acc.snapshot());
        if used > 0 {
            acc.discard_bytes(used);
        }
        let now = storage.party_ready();
        if now != last {
            let at = chrono::DateTime::from_timestamp_millis(p.captured_at_ms + 8 * 3_600_000).unwrap().format("%H:%M:%S%.3f");
            match &now {
                Some(r) => println!(
                    "{at} party {:?} dungeon {} leader {} ready {} others {} ready {}",
                    r.party, r.dungeon, r.leader, r.ready, r.others, r.others_ready
                ),
                None => println!("{at} no party"),
            }
            last = now;
        }
    }
}
