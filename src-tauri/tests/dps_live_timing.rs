//! The live meter's two busiest threads on a real capture, as they run in the
//! app: the parser replays the capture in real time while another thread
//! runs the meter's update every 200 ms, with A2_BURN busy threads standing
//! in for a game that keeps every core busy. Prints each 15 s's update times
//! and how far the parser fell behind the capture. A diagnostic for crowd
//! lag (2026-12-29: in an Abyss boss fight the parser fell up to 9 s behind
//! and each update took 200-500 ms, for work that takes milliseconds); it
//! asserts nothing, and skips unless A2_TICK_CAPTURE names a capture.
//!
//! - A2_LIVE_FROM: where the real-time part starts, local HH:MM:SS (the part
//!   before it is parsed at full speed), with A2_UTC_OFFSET_MIN the offset
//!   of that local time; A2_LIVE_SECS how long it runs (180).
//! - A2_LIVE_RAISE=1: both threads above normal, as in the app
//!   (`platform::priority`); A2_BURN: the busy threads (0).
//! - A2_TICK_MODES: the target mode (lastHitByMe).
//!
//! Run in release, at idle priority so the busy threads take only idle time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use a2tools_dps_meter_lib::capture::evidence_slice::CapturedPacket;
use a2tools_dps_meter_lib::capture::packet_accumulator::PacketAccumulator;
use a2tools_dps_meter_lib::capture::stream_processor::StreamProcessor;
use a2tools_dps_meter_lib::combat::data_storage::DataStorage;
use a2tools_dps_meter_lib::combat::dps_calculator::DpsCalculator;
use a2tools_dps_meter_lib::combat::ping_tracker::PingTracker;
use a2tools_dps_meter_lib::i18n::lookup::{NpcLookup, SkillLookup};
use a2tools_dps_meter_lib::platform::priority;
use a2tools_dps_meter_lib::share::read_capture;

fn env<T: std::str::FromStr>(key: &str, default: T) -> T {
    std::env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn pct(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * p) as usize]
}

struct Feed {
    proc: StreamProcessor,
    streams: HashMap<String, PacketAccumulator>,
}

impl Feed {
    fn take(&mut self, p: &CapturedPacket) {
        self.proc.set_override_timestamp(Some(p.captured_at_ms));
        let acc = self.streams.entry(p.stream.clone()).or_insert_with(PacketAccumulator::new);
        acc.append(&p.bytes);
        let used = self.proc.consume_stream(acc.snapshot());
        if used > 0 {
            acc.discard_bytes(used);
        }
    }
}

#[test]
fn dps_live_timing() {
    let Ok(path) = std::env::var("A2_TICK_CAPTURE") else { return };
    let offset_ms: i64 = env("A2_UTC_OFFSET_MIN", 0i64) * 60_000;
    let from = std::env::var("A2_LIVE_FROM").unwrap_or_else(|_| "00:00:00".into());
    let secs: i64 = env("A2_LIVE_SECS", 180i64);
    let burn: usize = env("A2_BURN", 0usize);
    let raise = std::env::var("A2_LIVE_RAISE").is_ok_and(|v| v == "1");
    let mode = std::env::var("A2_TICK_MODES").unwrap_or_else(|_| "lastHitByMe".into());
    let hms: Vec<i64> = from.split(':').map(|p| p.parse().expect("A2_LIVE_FROM is HH:MM:SS")).collect();
    let from_local = (hms[0] * 3600 + hms[1] * 60 + hms[2]) * 1000;

    let data_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src/data");
    let packets = read_capture(Path::new(&path)).expect("capture readable");
    let npc = Arc::new(NpcLookup::new());
    let sk = Arc::new(SkillLookup::new());
    a2tools_dps_meter_lib::i18n::lookup::load_language(&sk, &npc, &data_dir, "en");
    let storage = Arc::new(DataStorage::new());
    let mut proc = StreamProcessor::new(storage.clone(), sk.clone(), npc.clone());
    if let Ok(text) = std::fs::read_to_string(data_dir.join("dot_skill_ids.json")) {
        if let Ok(ids) = serde_json::from_str::<Vec<i32>>(&text) {
            proc.set_dot_skill_ids(ids.into_iter().collect());
        }
    }
    let mut feed = Feed { proc, streams: HashMap::new() };
    let local = |ms: i64| (ms + offset_ms).rem_euclid(86_400_000);
    let start = packets.iter().position(|p| local(p.captured_at_ms) >= from_local).expect("A2_LIVE_FROM inside the capture");
    for p in &packets[..start] {
        feed.take(p);
    }
    println!("== mode {mode}, raised {raise}, {burn} busy threads, from {from} for {secs} s ({start} packets before it)");

    let stop = Arc::new(AtomicBool::new(false));
    let burners: Vec<_> = (0..burn)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x: u64 = 1;
                while !stop.load(Ordering::Relaxed) {
                    for _ in 0..10_000 {
                        x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    }
                    std::hint::black_box(x);
                }
            })
        })
        .collect();
    let ticks: Arc<Mutex<Vec<(f64, f64)>>> = Arc::default();
    let update = {
        let (storage, sk, npc, stop, ticks) = (storage.clone(), sk.clone(), npc.clone(), stop.clone(), ticks.clone());
        std::thread::spawn(move || {
            if raise {
                priority::raise_current_thread();
            }
            let mut calc = DpsCalculator::new(storage, sk, npc, Arc::new(PingTracker::new()));
            calc.set_target_selection_mode(&mode);
            let began = Instant::now();
            let mut next = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                next += Duration::from_millis(200);
                let t = Instant::now();
                std::hint::black_box(calc.get_dps());
                ticks.lock().unwrap().push((began.elapsed().as_secs_f64(), t.elapsed().as_secs_f64() * 1000.0));
                // As the app's interval: a missed update is skipped.
                let now = Instant::now();
                while next < now {
                    next += Duration::from_millis(200);
                }
                std::thread::sleep(next - now);
            }
        })
    };

    if raise {
        priority::raise_current_thread();
    }
    let wall = Instant::now();
    let first = packets[start].captured_at_ms;
    let mut lags: Vec<(f64, i64)> = Vec::new();
    for p in &packets[start..] {
        let due = p.captured_at_ms - first;
        if due > secs * 1000 {
            break;
        }
        let now = wall.elapsed().as_millis() as i64;
        if due > now {
            std::thread::sleep(Duration::from_millis((due - now) as u64));
        }
        lags.push((due as f64 / 1000.0, wall.elapsed().as_millis() as i64 - due));
        feed.take(p);
    }
    stop.store(true, Ordering::SeqCst);
    update.join().unwrap();
    for b in burners {
        b.join().unwrap();
    }

    let ticks = ticks.lock().unwrap().clone();
    println!("  window(s)  updates  p50_ms  p90_ms  max_ms  over_200  parser_behind_ms");
    let mut w = 0.0;
    while w < secs as f64 {
        let v: Vec<f64> = ticks.iter().filter(|(t, _)| *t >= w && *t < w + 15.0).map(|x| x.1).collect();
        let behind = lags.iter().filter(|(t, _)| *t >= w && *t < w + 15.0).map(|x| x.1).max().unwrap_or(0);
        println!("  {:>9} {:>8} {:>7.1} {:>7.1} {:>7.1} {:>9} {:>17}",
            w as i64, v.len(), pct(&v, 0.5), pct(&v, 0.9), pct(&v, 1.0), v.iter().filter(|x| **x > 200.0).count(), behind);
        w += 15.0;
    }
    let all: Vec<f64> = ticks.iter().map(|x| x.1).collect();
    println!("  all: {} updates, p50 {:.1} ms, p90 {:.1} ms, max {:.1} ms, {} over 200 ms; the parser at most {} ms behind",
        all.len(), pct(&all, 0.5), pct(&all, 0.9), pct(&all, 1.0), all.iter().filter(|x| **x > 200.0).count(),
        lags.iter().map(|x| x.1).max().unwrap_or(0));
}
