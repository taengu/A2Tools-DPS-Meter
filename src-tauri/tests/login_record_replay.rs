//! Replays a capture through the parser and checks that each login's record
//! named your character (`local_dbid`, which decides which drops are yours):
//! the game moved it four times by the end of December 2026, silently
//! emptying Shugo's Ledger's drops each time. Skips unless a capture is given:
//!
//! ```text
//! A2_LOGIN_CAPTURE=<packets_*.txt> [A2_LOGIN_SINCE=2026-12-30T18:00] \
//!     [A2_LOGIN_EXPECT=0518000000039895] cargo test --test login_record_replay -- --nocapture
//! ```
//!
//! Every login start from A2_LOGIN_SINCE on (compared with the capture's
//! timestamps as text) must be followed by a login record before the next
//! one; A2_LOGIN_EXPECT, when given, is the id (hex) the last must name.

use std::collections::HashMap;
use std::sync::Arc;

use a2tools_dps_meter_lib::capture::packet_accumulator::PacketAccumulator;
use a2tools_dps_meter_lib::capture::stream_processor::StreamProcessor;
use a2tools_dps_meter_lib::combat::data_storage::DataStorage;
use a2tools_dps_meter_lib::i18n::lookup::{NpcLookup, SkillLookup};

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect()
}

#[test]
fn every_login_names_your_character() {
    let Ok(path) = std::env::var("A2_LOGIN_CAPTURE") else {
        eprintln!("A2_LOGIN_CAPTURE not set: skipped");
        return;
    };
    let since = std::env::var("A2_LOGIN_SINCE").unwrap_or_default();
    let expect = std::env::var("A2_LOGIN_EXPECT")
        .ok()
        .map(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).expect("A2_LOGIN_EXPECT in hex"));

    let storage = Arc::new(DataStorage::new());
    let mut processor = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
    let text = std::fs::read_to_string(&path).expect("capture readable");
    let mut streams: HashMap<String, PacketAccumulator> = HashMap::new();
    // Each login start from `since` on: its timestamp and whether a login
    // record was read before the next start.
    let mut logins: Vec<(String, bool)> = Vec::new();
    let (mut records, mut pending) = storage.login_progress();

    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, '|');
        let (Some(ts), Some(key), Some(hex)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Some(bytes) = decode_hex(hex) else { continue };
        let acc = streams.entry(key.to_string()).or_insert_with(PacketAccumulator::new);
        acc.append(&bytes);
        let consumed = processor.consume_stream(acc.snapshot());
        if consumed > 0 {
            acc.discard_bytes(consumed);
        }
        let (now_records, now_pending) = storage.login_progress();
        if now_pending && !pending && ts >= since.as_str() {
            logins.push((ts.to_string(), false));
        }
        if now_records > records {
            if let Some(last) = logins.last_mut() {
                last.1 = true;
            }
        }
        (records, pending) = (now_records, now_pending);
    }

    for (ts, read) in &logins {
        eprintln!("login at {ts}: {}", if *read { "login record read" } else { "no login record" });
    }
    assert!(!logins.is_empty(), "no login start from {since:?} on");
    for (ts, read) in &logins {
        assert!(read, "the login at {ts} named no character");
    }
    if let Some(want) = expect {
        assert_eq!(storage.local_dbid(), Some(want), "the last login's id");
    }
}
