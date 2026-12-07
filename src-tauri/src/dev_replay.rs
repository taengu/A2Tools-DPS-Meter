//! A development build's paced replay of a capture, in place of the game:
//! to watch the meter go through a recorded fight as it happened (a boss's
//! kill, its parses popping in). Release builds have none of it.
//!
//! `A2TOOLS_REPLAY=<packets_*.txt>[|<from, a capture time like 2026-12-06T02:58:00>][|<speed %, default 100>]`
//! (or the same in `dev-replay.txt` in the app's folder, read once)
//! at start: live capture isn't started; the capture's records before `from` are
//! fed at once (names, the party, spawns), and from `from`
//! on are fed at their own pace (times `speed`) through the meter's own
//! parser, reassembled per connection as live capture does, while the
//! meter's clock reads the capture's time (`clock::start_replay_clock`).
//! Nothing it shows is saved to history, sliced or uploaded.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::capture::packet_accumulator::PacketAccumulator;
use crate::capture::stream_processor::StreamProcessor;
use crate::combat::data_storage::DataStorage;
use crate::i18n::lookup::{NpcLookup, SkillLookup};

fn hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// A capture line's time (`2026-12-06T02:58:19.030+08:00`), epoch ms.
fn time_of(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s.trim()).ok().map(|t| t.timestamp_millis())
}

/// Start the replay `A2TOOLS_REPLAY` names, if any; whether one started.
pub fn start_from_env(
    data_storage: Arc<DataStorage>,
    skill_lookup: Arc<SkillLookup>,
    npc_lookup: Arc<NpcLookup>,
    dot_ids: HashSet<i32>,
) -> bool {
    // The variable, or (the meter relaunching itself as administrator
    // doesn't keep it) a one-time file, `dev-replay.txt` in the app's
    // folder, removed as it is read so the next start is the game again.
    let file = std::env::var_os("APPDATA").map(|d| std::path::PathBuf::from(d).join("com.a2tools.dps-meter").join("dev-replay.txt"));
    let spec = std::env::var("A2TOOLS_REPLAY").ok().or_else(|| {
        let path = file.as_ref()?;
        let spec = std::fs::read_to_string(path).ok()?;
        let _ = std::fs::remove_file(path);
        Some(spec.trim().to_string())
    });
    let Some(spec) = spec.filter(|s| !s.is_empty()) else { return false };
    let mut parts = spec.split('|');
    let path = parts.next().unwrap_or_default().trim().to_string();
    let from = parts.next().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let speed: i64 = parts.next().and_then(|s| s.trim().parse().ok()).unwrap_or(100);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!("Development replay: {path} not read ({e})");
            return false;
        }
    };
    tracing::info!("Development replay: {path} from {:?} at {speed}%", from.as_deref().unwrap_or("its start"));
    std::thread::Builder::new()
        .name("dev-replay".into())
        .spawn(move || {
            let mut processor = StreamProcessor::new(data_storage, skill_lookup, npc_lookup);
            processor.set_dot_skill_ids(dot_ids);
            let mut streams: HashMap<String, PacketAccumulator> = HashMap::new();
            // The start, as the capture's lines write their time.
            let from_ms = from.as_deref().and_then(|f| {
                let zone = text.lines().find(|l| l.starts_with('2')).and_then(|l| l.split('|').next()).map(|t| &t[23.min(t.len())..]).unwrap_or("");
                time_of(&format!("{f}.000{zone}")).or_else(|| time_of(f))
            });
            let mut started = false;
            let mut fed = 0usize;
            for line in text.lines() {
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut cols = line.splitn(3, '|');
                let (Some(time), Some(key), Some(data)) = (cols.next(), cols.next(), cols.next()) else { continue };
                let Some(at) = time_of(time) else { continue };
                // Before `from`: fed at once, the clock kept at each record's
                // time, so the names, the party and the boss's spawn sent
                // earlier are known when the paced part starts.
                let ahead = from_ms.is_some_and(|f| at < f);
                if ahead {
                    crate::clock::start_replay_clock(at, speed);
                } else if !started {
                    crate::clock::start_replay_clock(at, speed);
                    started = true;
                }
                // Its own time on the replay's clock.
                while let Some(now) = crate::clock::replay_now().filter(|_| !ahead) {
                    if now >= at {
                        break;
                    }
                    let wait = ((at - now) * 100 / speed.max(1)).clamp(1, 500);
                    std::thread::sleep(std::time::Duration::from_millis(wait as u64));
                }
                let Some(bytes) = hex(data) else { continue };
                let acc = streams.entry(key.to_string()).or_insert_with(PacketAccumulator::new);
                acc.append(&bytes);
                crate::clock::set_override(Some(at));
                processor.set_override_timestamp(Some(at));
                let consumed = processor.consume_stream(acc.snapshot());
                if consumed > 0 {
                    acc.discard_bytes(consumed);
                }
                fed += 1;
            }
            tracing::info!("Development replay: done, {fed} records");
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_line_is_read() {
        assert_eq!(hex("0A0b"), Some(vec![10, 11]));
        assert_eq!(time_of("2026-12-06T02:58:19.030+08:00"), Some(1_796_497_099_030));
    }
}
