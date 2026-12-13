//! Times the live meter's work on a real capture: the parser per 15 s of
//! capture, and each `get_dps` tick (every A2_TICK_MS of capture time, 200 by
//! default). A diagnostic for crowd lag (world bosses, Abyss): it prints and
//! asserts nothing, and skips unless A2_TICK_CAPTURE names a capture.
//! A2_TICK_MODES: `,`-separated target modes (default every mode).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use a2tools_dps_meter_lib::capture::packet_accumulator::PacketAccumulator;
use a2tools_dps_meter_lib::capture::stream_processor::StreamProcessor;
use a2tools_dps_meter_lib::combat::data_storage::DataStorage;
use a2tools_dps_meter_lib::combat::dps_calculator::DpsCalculator;
use a2tools_dps_meter_lib::combat::ping_tracker::PingTracker;
use a2tools_dps_meter_lib::i18n::lookup::{NpcLookup, SkillLookup};
use a2tools_dps_meter_lib::share::read_capture;

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/data")
}

fn pct(v: &mut Vec<f64>, p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p) as usize]
}

fn run(path: &Path, mode: &str, tick_ms: i64) {
    let packets = read_capture(path).expect("capture readable");
    let npc = Arc::new(NpcLookup::new());
    let sk = Arc::new(SkillLookup::new());
    a2tools_dps_meter_lib::i18n::lookup::load_language(&sk, &npc, &data_dir(), "en");
    let storage = Arc::new(DataStorage::new());
    let mut proc = StreamProcessor::new(storage.clone(), sk.clone(), npc.clone());
    if let Ok(text) = std::fs::read_to_string(data_dir().join("dot_skill_ids.json")) {
        if let Ok(ids) = serde_json::from_str::<Vec<i32>>(&text) {
            proc.set_dot_skill_ids(ids.into_iter().collect());
        }
    }
    let mut calc = DpsCalculator::new(storage.clone(), sk.clone(), npc.clone(), Arc::new(PingTracker::new()));
    calc.set_target_selection_mode(mode);

    let mut streams: HashMap<String, PacketAccumulator> = HashMap::new();
    let first = packets.first().map(|p| p.captured_at_ms).unwrap_or(0);
    let mut next_tick = first + tick_ms;
    let mut window_start = first;
    let (mut parse_ms, mut window_ticks, mut window_calc) = (0f64, Vec::new(), 0f64);
    let mut all_ticks = Vec::new();
    let mut packets_in_window = 0usize;
    println!("== mode {mode}, tick {tick_ms} ms, {} packets", packets.len());
    println!("  window(s)  packets  parse_ms  calc_ms(sum) tick_p50 tick_max  targets actors");
    for p in &packets {
        proc.set_override_timestamp(Some(p.captured_at_ms));
        let t = Instant::now();
        let acc = streams.entry(p.stream.clone()).or_insert_with(PacketAccumulator::new);
        acc.append(&p.bytes);
        let used = proc.consume_stream(acc.snapshot());
        if used > 0 {
            acc.discard_bytes(used);
        }
        parse_ms += t.elapsed().as_secs_f64() * 1000.0;
        packets_in_window += 1;
        if p.captured_at_ms >= next_tick {
            next_tick = p.captured_at_ms + tick_ms;
            let t = Instant::now();
            let _dps = calc.get_dps();
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            window_calc += ms;
            window_ticks.push(ms);
            all_ticks.push(ms);
        }
        if p.captured_at_ms - window_start >= 15_000 {
            let snap = storage.get_combat_snapshot_light();
            let actors: usize = snap.values().map(|t| t.actors.len()).sum();
            let mut w = window_ticks.clone();
            println!("  {:>9} {:>8} {:>9.0} {:>12.0} {:>8.1} {:>8.1} {:>8} {:>6}",
                (window_start - first) / 1000, packets_in_window, parse_ms, window_calc,
                pct(&mut w, 0.5), pct(&mut w, 1.0), snap.len(), actors);
            window_start = p.captured_at_ms;
            parse_ms = 0.0;
            window_calc = 0.0;
            window_ticks.clear();
            packets_in_window = 0;
        }
    }
    let n = all_ticks.len();
    println!("  ticks {n}: p50 {:.1} ms, p90 {:.1} ms, max {:.1} ms",
        pct(&mut all_ticks, 0.5), pct(&mut all_ticks, 0.9), pct(&mut all_ticks, 1.0));
}

#[test]
fn dps_tick_timing() {
    let Ok(path) = std::env::var("A2_TICK_CAPTURE") else { return };
    let tick_ms = std::env::var("A2_TICK_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    let modes = std::env::var("A2_TICK_MODES")
        .unwrap_or_else(|_| "bossTargets,mostDamage,mostRecent,lastHitByMe,allTargets,trainTargets".into());
    for mode in modes.split(',') {
        run(Path::new(&path), mode, tick_ms);
    }
}
