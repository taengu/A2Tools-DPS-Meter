//! Synthetic crowd load: does the meter's tick slow down, and the parser with
//! it, as an open-world session (world bosses, Abyss) collects targets?
//!
//! Builds the storage up in stages: each stage adds targets (players and
//! mobs), each hit by a crowd of players using several skills, the way hours
//! in the Abyss do without a zone change to clear them. After each stage it
//! times the full combat snapshot, one `get_dps` tick with fresh damage, and
//! how many hits a second ("the parser") get stored while another thread runs
//! the meter's tick loop, against the same with no tick running.
//!
//! A diagnostic: it prints and asserts nothing. Ignored; run with
//! `cargo test --release --test dps_load_synthetic -- --ignored --nocapture`.
//! A2_LOAD_MODES: target modes (default bossTargets,allTargets).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use a2tools_dps_meter_lib::combat::data_storage::DataStorage;
use a2tools_dps_meter_lib::combat::dps_calculator::DpsCalculator;
use a2tools_dps_meter_lib::combat::ping_tracker::PingTracker;
use a2tools_dps_meter_lib::entity::damage_packet::ParsedDamagePacket;
use a2tools_dps_meter_lib::i18n::lookup::{NpcLookup, SkillLookup};

const LOCAL: i32 = 4242;
const BASE_MS: i64 = 1_797_000_000_000;

fn hit(actor: i32, target: i32, at: i64, skill: i32, damage: i32) -> ParsedDamagePacket {
    let mut p = ParsedDamagePacket::new();
    p.set_actor_id(actor);
    p.set_target_id(target);
    p.set_skill_code(skill);
    p.set_damage(damage);
    p.set_timestamp(at);
    p
}

/// A player's skill: classes 11-18, ten skills each.
fn skill_of(actor: i32, n: i32) -> i32 {
    (11 + actor % 8) * 1_000_000 + 10_000 + (n % 10) * 10_000
}

struct Session {
    storage: Arc<DataStorage>,
    next_target: i32,
    clock: i64,
}

impl Session {
    fn new() -> Self {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(LOCAL as i64));
        storage.append_nickname(LOCAL, "Me");
        Self { storage, next_target: 20_000, clock: BASE_MS }
    }

    /// `targets` more targets, each hit by `crowd` players (you among them),
    /// `hits` hits each.
    fn add(&mut self, targets: i32, crowd: i32, hits: i32) {
        for _ in 0..targets {
            let target = self.next_target;
            self.next_target += 1;
            for a in 0..crowd {
                let actor = if a == 0 { LOCAL } else { 1_000 + (target * 7 + a * 13) % 9_000 };
                if a > 0 {
                    self.storage.append_nickname(actor, &format!("P{actor}"));
                }
                for h in 0..hits {
                    self.clock += 3;
                    self.storage.append_damage(hit(actor, target, self.clock, skill_of(actor, h), 1_000 + h));
                }
            }
        }
    }

    fn calc(&self, mode: &str) -> DpsCalculator {
        let mut c = DpsCalculator::new(self.storage.clone(), Arc::new(SkillLookup::new()),
            Arc::new(NpcLookup::new()), Arc::new(PingTracker::new()));
        c.set_target_selection_mode(mode);
        c
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Hits a second stored for `secs`, with the tick loop running beside it
/// (every `tick_ms`) or not, and the tick times seen.
fn parser_rate(s: &mut Session, mode: &str, with_ticks: bool, tick_ms: u64, secs: f64) -> (f64, f64, Vec<f64>) {
    let stop = Arc::new(AtomicBool::new(false));
    let ticks = Arc::new(Mutex::new(Vec::new()));
    let calc = Arc::new(Mutex::new(s.calc(mode)));
    let ticker = with_ticks.then(|| {
        let (stop, ticks, calc) = (stop.clone(), ticks.clone(), calc.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let t = Instant::now();
                let _ = calc.lock().unwrap().get_dps();
                let took = t.elapsed();
                ticks.lock().unwrap().push(ms(took));
                std::thread::sleep(Duration::from_millis(tick_ms).saturating_sub(took));
            }
        })
    });
    let worst = AtomicU64::new(0);
    let started = Instant::now();
    let mut n = 0u64;
    let target = s.next_target - 1;
    while started.elapsed().as_secs_f64() < secs {
        let actor = 1_000 + (n as i32 * 31) % 9_000;
        s.clock += 1;
        let t = Instant::now();
        s.storage.append_damage(hit(actor, target - (n as i32 % 50), s.clock, skill_of(actor, n as i32), 1_234));
        worst.fetch_max(t.elapsed().as_micros() as u64, Ordering::Relaxed);
        n += 1;
    }
    let rate = n as f64 / started.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    if let Some(t) = ticker {
        t.join().unwrap();
    }
    let ticks = ticks.lock().unwrap().clone();
    (rate, worst.load(Ordering::Relaxed) as f64 / 1000.0, ticks)
}

fn p(v: &[f64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut v = v.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f64 * q) as usize]
}

#[test]
#[ignore]
fn dps_load_synthetic() {
    let modes = std::env::var("A2_LOAD_MODES").unwrap_or_else(|_| "bossTargets,allTargets".into());
    for mode in modes.split(',') {
        println!("== mode {mode}");
        println!("  targets  hits_stored  snapshot_ms  tick_ms  | parser hits/s alone  with ticks  (worst append ms)  tick p50/max ms");
        let mut s = Session::new();
        // Stages: a world boss's worth of mobs and players at a time, 40 in
        // each crowd, 12 hits each.
        for _ in 0..8 {
            s.add(250, 40, 12);
            let targets = s.storage.get_combat_snapshot_light().len();
            let t = Instant::now();
            let _ = s.storage.get_combat_snapshot_light();
            let snap = ms(t.elapsed());
            let mut calc = s.calc(mode);
            let _ = calc.get_dps();
            s.clock += 1;
            s.storage.append_damage(hit(LOCAL, s.next_target - 1, s.clock, skill_of(LOCAL, 1), 999));
            let t = Instant::now();
            let _ = calc.get_dps();
            let tick = ms(t.elapsed());
            let (alone, _, _) = parser_rate(&mut s, mode, false, 200, 1.0);
            let (with, worst, ticks) = parser_rate(&mut s, mode, true, 200, 2.0);
            println!("  {:>7}  {:>11}  {:>11.1}  {:>7.1}  | {:>19.0}  {:>10.0}  {:>17.1}  {:>7.1}/{:.1}",
                targets, s.storage.damage_generation(), snap, tick, alone, with, worst, p(&ticks, 0.5), p(&ticks, 1.0));
        }
    }
}

/// Hits a second stored from named and from unnamed actors, on an empty
/// storage and on one holding 1,000 targets: which path is slow?
#[test]
#[ignore]
fn append_cost_by_actor() {
    fn rate(s: &mut Session, named: bool, fresh_actors: bool, secs: f64) -> f64 {
        let started = Instant::now();
        let mut n = 0i32;
        let target = s.next_target - 1;
        while started.elapsed().as_secs_f64() < secs {
            // Fresh actors: an id not seen before each time; else 200 in turn.
            let actor = if fresh_actors { 100_000 + n } else { 50_000 + n % 200 };
            if named && (fresh_actors || n < 200) {
                s.storage.append_nickname(actor, &format!("N{actor}"));
            }
            s.clock += 1;
            s.storage.append_damage(hit(actor, target, s.clock, skill_of(actor, n), 1_234));
            n += 1;
        }
        n as f64 / started.elapsed().as_secs_f64()
    }
    for (label, targets) in [("empty", 1), ("1,000 targets", 1_000)] {
        let mut s = Session::new();
        s.add(targets, if targets == 1 { 2 } else { 40 }, if targets == 1 { 1 } else { 12 });
        println!("== {label}");
        for (named, fresh) in [(true, false), (false, false), (true, true), (false, true)] {
            let r = rate(&mut s, named, fresh, 1.0);
            println!("  named {named:<5} new actor each hit {fresh:<5}: {r:>9.0} hits/s ({:.3} ms each)", 1000.0 / r);
        }
    }
}
