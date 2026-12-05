//! Replays a real capture with Floating Numbers on and tallies what it would
//! be sent: your hits, and the hits and heals on you (its incoming side).
//! Skips unless A2_INCOMING_CAPTURE names a capture (`TIMESTAMP|STREAM|HEX`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use a2tools_dps_meter_lib::capture::packet_accumulator::PacketAccumulator;
use a2tools_dps_meter_lib::capture::stream_processor::StreamProcessor;
use a2tools_dps_meter_lib::combat::data_storage::{DataStorage, OwnHit};
use a2tools_dps_meter_lib::i18n::lookup::{NpcLookup, SkillLookup};

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect()
}

#[test]
fn incoming_hits_from_a_real_capture() {
    let Ok(path) = std::env::var("A2_INCOMING_CAPTURE") else {
        eprintln!("A2_INCOMING_CAPTURE unset - skipping");
        return;
    };
    let storage = Arc::new(DataStorage::new());
    storage.want_own_hits(true);
    let mut processor =
        StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
    let text = std::fs::read_to_string(&path).expect("capture readable");
    let mut streams: HashMap<String, PacketAccumulator> = HashMap::new();
    let mut all: Vec<OwnHit> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, '|');
        let (Some(_ts), Some(key), Some(hex)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Some(bytes) = decode_hex(hex) else { continue };
        let acc = streams.entry(key.to_string()).or_insert_with(PacketAccumulator::new);
        acc.append(&bytes);
        let consumed = processor.consume_stream(acc.snapshot());
        if consumed > 0 {
            acc.discard_bytes(consumed);
        }
        // Taken often, as the window does, so none is dropped for room.
        if n % 50 == 0 {
            all.extend(storage.take_own_hits());
        }
    }
    all.extend(storage.take_own_hits());

    let me = storage.local_player_id();
    let names = storage.get_nicknames();
    let mine = all.iter().filter(|h| !h.incoming && !h.heal).count();
    let my_heals = all.iter().filter(|h| !h.incoming && h.heal).count();
    let taken: Vec<&OwnHit> = all.iter().filter(|h| h.incoming && !h.heal).collect();
    let healed: Vec<&OwnHit> = all.iter().filter(|h| h.incoming && h.heal).collect();
    eprintln!("local player {me:?} ({:?})", me.and_then(|id| names.get(&(id as i32))));
    eprintln!("yours: {mine} hits, {my_heals} heals");
    eprintln!(
        "on you: {} hits ({} damage, {} crits, {} over time), {} heals ({} healed)",
        taken.len(),
        taken.iter().map(|h| h.damage).sum::<i64>(),
        taken.iter().filter(|h| h.crit).count(),
        taken.iter().filter(|h| h.dot).count(),
        healed.len(),
        healed.iter().map(|h| h.damage).sum::<i64>(),
    );
    // By skill band: monster skills (1-9M), player skills (11-19M), other.
    let mut bands: BTreeMap<&str, (usize, i64)> = BTreeMap::new();
    for h in &taken {
        let band = match h.skill {
            1_000_000..=9_999_999 => "monster skill",
            11_000_000..=19_999_999 => "player skill",
            _ => "other",
        };
        let e = bands.entry(band).or_default();
        e.0 += 1;
        e.1 += h.damage;
    }
    eprintln!("hits on you by source: {bands:?}");
    let mut by_skill: BTreeMap<i32, (usize, i64)> = BTreeMap::new();
    for h in &healed {
        let e = by_skill.entry(h.skill).or_default();
        e.0 += 1;
        e.1 += h.damage;
    }
    eprintln!("heals on you by skill: {by_skill:?}");
    let mut own_classes: BTreeMap<i32, usize> = BTreeMap::new();
    for h in all.iter().filter(|h| !h.incoming) {
        *own_classes.entry(h.skill / 1_000_000).or_default() += 1;
    }
    eprintln!("your hits and heals by skill class prefix: {own_classes:?}");
    let mut own_heals: BTreeMap<i32, (usize, i64, usize)> = BTreeMap::new();
    for h in all.iter().filter(|h| !h.incoming && h.heal) {
        let e = own_heals.entry(h.skill).or_default();
        e.0 += 1;
        e.1 += h.damage;
        if h.dot {
            e.2 += 1;
        }
    }
    eprintln!("your heals by skill (count, total, over time):");
    for (skill, (n, total, hot)) in &own_heals {
        eprintln!("  {skill}: {n} {total} {hot}");
    }
    let biggest = taken.iter().max_by_key(|h| h.damage);
    eprintln!("biggest hit on you: {biggest:?}");
    for h in taken.iter().filter(|h| h.dot) {
        eprintln!("  tick on you {} {} at {}", h.skill, h.damage, h.at);
    }
    eprintln!("your item heals: {}", all.iter().filter(|h| h.item).count());
    for h in taken.iter().take(5) {
        eprintln!("  e.g. {h:?}");
    }
    for h in healed.iter().take(3) {
        eprintln!("  e.g. heal {h:?}");
    }
}
