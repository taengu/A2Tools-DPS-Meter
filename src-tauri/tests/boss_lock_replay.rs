//! Two bosses fought at once, the party split between them: Boss mode must
//! stay on the boss you are fighting, not go to the other whenever a party
//! member's hit on it lands last.
//!
//! `packets_20270101_192638.txt` (A2_BOSS_LOCK_CAPTURE, the owner's own
//! capture of 2027-01-01, UTC+8): two Fire Temple (Normal, Conquest) runs.
//! In each, Red Spark Ignus and Silver Blade Rotan stand close together and
//! were fought at once: in the first (19:52:32) the party fought both for
//! 8 s until Ignus fell, in the second (20:00:09) the player fought Ignus
//! while a Sorcerer took Rotan alone for 39 s. Asked for 10 times a second,
//! as the meter window does, Boss mode showed Rotan each time the Sorcerer's
//! hit came last: 48 changes in those 39 s, 7 in the first run's 8. Then
//! Black Smoke Murute and Kromede's Desire, one at a time, must still show
//! as each is fought. Skips when the variable is unset.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use a2tools_dps_meter_lib::capture::evidence_slice::CapturedPacket;
use a2tools_dps_meter_lib::capture::packet_accumulator::PacketAccumulator;
use a2tools_dps_meter_lib::capture::stream_processor::StreamProcessor;
use a2tools_dps_meter_lib::combat::data_storage::DataStorage;
use a2tools_dps_meter_lib::combat::dps_calculator::DpsCalculator;
use a2tools_dps_meter_lib::combat::ping_tracker::PingTracker;
use a2tools_dps_meter_lib::i18n::lookup::{NpcLookup, SkillLookup};
use a2tools_dps_meter_lib::share::read_capture;

/// The two overlaps, capture ms: (from, to, Ignus, Rotan).
const OVERLAPS: [(i64, i64, i32, i32); 2] = [
    (1_798_804_352_510, 1_798_804_361_500, 114_182, 126_431),
    (1_798_804_809_790, 1_798_804_848_600, 38_369, 114_483),
];

/// Boss mode's target at each tick, 10 a second in the overlaps and one a
/// second elsewhere: [(capture ms, target)].
fn replay(packets: &[CapturedPacket]) -> (Vec<(i64, i32)>, Arc<DataStorage>) {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data");
    let npc = Arc::new(NpcLookup::new());
    npc.load_from_json(&std::fs::read_to_string(data.join("i18n/npcs/en.json")).unwrap());
    let sk = Arc::new(SkillLookup::new());
    sk.load_from_json(&std::fs::read_to_string(data.join("i18n/skills/en.json")).unwrap());
    let dots: Vec<i32> =
        serde_json::from_str(&std::fs::read_to_string(data.join("dot_skill_ids.json")).unwrap()).unwrap();

    let storage = Arc::new(DataStorage::new());
    let mut proc = StreamProcessor::new(storage.clone(), sk.clone(), npc.clone());
    proc.set_dot_skill_ids(dots.into_iter().collect());
    let mut meter = DpsCalculator::new(storage.clone(), sk.clone(), npc.clone(), Arc::new(PingTracker::new()));
    meter.set_target_selection_mode("bossTargets");
    let mut streams: HashMap<String, PacketAccumulator> = HashMap::new();
    let mut shown = Vec::new();
    let mut next_tick = 0;
    for p in packets {
        proc.set_override_timestamp(Some(p.captured_at_ms));
        let acc = streams.entry(p.stream.clone()).or_insert_with(PacketAccumulator::new);
        acc.append(&p.bytes);
        let used = proc.consume_stream(acc.snapshot());
        if used > 0 {
            acc.discard_bytes(used);
        }
        if p.captured_at_ms < next_tick {
            continue;
        }
        let during = OVERLAPS.iter().any(|&(from, to, _, _)| (from..=to).contains(&p.captured_at_ms));
        next_tick = p.captured_at_ms + if during { 100 } else { 1000 };
        if storage.take_combat_reset_requested() {
            meter.restart_target_selection(false);
        }
        shown.push((p.captured_at_ms, meter.get_dps().target_id));
    }
    proc.set_override_timestamp(None);
    (shown, storage)
}

#[test]
fn two_bosses_at_once_the_meter_stays_on_yours() {
    let Ok(path) = std::env::var("A2_BOSS_LOCK_CAPTURE") else {
        eprintln!("A2_BOSS_LOCK_CAPTURE unset; skipping");
        return;
    };
    let packets = read_capture(Path::new(&path)).expect("capture readable");
    let (shown, storage) = replay(&packets);
    let mut overlaps = Vec::new();
    for &(from, to, ignus, rotan) in &OVERLAPS {
        let ticks: Vec<i32> = shown.iter().filter(|&&(at, _)| (from..=to).contains(&at)).map(|&(_, t)| t).collect();
        let changes = ticks.windows(2).filter(|w| w[0] != w[1]).count();
        let line: String = ticks.iter().map(|&t| if t == ignus { 'I' } else if t == rotan { 'R' } else { '.' }).collect();
        eprintln!("{} ticks, {changes} changes: {line}", ticks.len());
        overlaps.push((ticks, changes, ignus));
    }
    // The second run: Ignus throughout, the Sorcerer's Rotan never shown.
    let (ticks, changes, ignus) = &overlaps[1];
    assert_eq!(*changes, 0);
    assert!(ticks.iter().all(|t| t == ignus));
    // The first: the party on both, the player on Ignus until it fell
    // (19:52:40.5), then Rotan: one change.
    let (ticks, changes, ignus) = &overlaps[0];
    assert!(*changes <= 1, "{changes} changes");
    assert_eq!(ticks.first(), Some(ignus));

    // Each boss after, as it is fought (capture ms, mob code).
    let code_at = |at: i64| {
        let &(_, t) = shown.iter().find(|&&(ms, _)| ms >= at).expect("a tick after");
        storage.mob_code(t).unwrap_or(0)
    };
    assert_eq!(code_at(1_798_804_390_000), 2_300_312, "19:53:10, Black Smoke Murute");
    assert_eq!(code_at(1_798_804_520_000), 2_300_371, "19:55:20, Kromede's Desire");
    assert_eq!(code_at(1_798_804_920_000), 2_300_312, "20:02:00, Black Smoke Murute");
    assert_eq!(code_at(1_798_805_040_000), 2_300_371, "20:04:00, Kromede's Desire");
}
