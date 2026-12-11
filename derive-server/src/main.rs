//! The log service (`../log-service`) as a native server, for the machine the
//! logs' Postgres runs on: the same routes, keys and answers, the same parser
//! and tables, compiled for Linux instead of wasm32. Cloudflare reaches it
//! through the server's tunnel, behind an Access service token; it listens on
//! loopback only.
//!
//! Why: deriving is the CPU the site pays for on Workers, and a Worker's
//! 128 MB is what makes the log service refuse a large fight. Here it has the
//! server's cores and memory, and costs nothing per request.
//!
//!   LOG_SERVICE_KEY=... [LOG_SERVICE_KEY_PREVIOUS=...] \
//!   DERIVE_LISTEN=127.0.0.1:8787 DERIVE_THREADS=12 a2tools-derive-server
//!
//! `DERIVE_MAX_RECORD_MIB` raises the record limit from the log service's 36:
//! left unset, a slice is taken or refused exactly as the log service does.

use a2tools_dps_meter_lib::capture::evidence_slice;
use a2tools_dps_meter_lib::rederive::{
    derive_decoded_claiming, derive_hits_claiming, rules_revision, Claim, Decoded, DeriveError, Tables,
};
use flate2::read::GzDecoder;
use ruzstd::decoding::StreamingDecoder;
use std::io::Read;
use std::sync::{Arc, LazyLock};
use tiny_http::{Header, Method, Request, Response, Server};

const NPCS: &str = include_str!("../../src/data/i18n/npcs/en.json");
const SKILLS: &str = include_str!("../../src/data/i18n/skills/en.json");
const DOTS: &str = include_str!("../../src/data/dot_skill_ids.json");
static TABLES: LazyLock<Tables> = LazyLock::new(|| Tables::load(NPCS, SKILLS, DOTS));

/// As the log service: the slice as sent, and the fight's records.
const MAX_GZIPPED: usize = 16 * 1024 * 1024;
const DEFAULT_RECORD_MIB: usize = 36;
const SHORT_FIGHT: &str = "The boss was fought for less than 5 seconds, too short for a log.";

struct Config {
    keys: Vec<String>,
    max_record: usize,
}

fn main() {
    let keys: Vec<String> = ["LOG_SERVICE_KEY", "LOG_SERVICE_KEY_PREVIOUS"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .filter(|key| !key.is_empty())
        .collect();
    if keys.is_empty() {
        eprintln!("LOG_SERVICE_KEY is not set: every request would be refused");
        std::process::exit(2);
    }
    let max_record = std::env::var("DERIVE_MAX_RECORD_MIB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_RECORD_MIB)
        * 1024
        * 1024;
    let listen = std::env::var("DERIVE_LISTEN").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let threads = std::env::var("DERIVE_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4));
    LazyLock::force(&TABLES);
    let server = Arc::new(Server::http(&listen).unwrap_or_else(|e| {
        eprintln!("cannot listen on {listen}: {e}");
        std::process::exit(2);
    }));
    let config = Arc::new(Config { keys, max_record });
    eprintln!("derive server on {listen}, {threads} threads, rules {}", rules_revision());
    let workers: Vec<_> = (0..threads)
        .map(|_| {
            let (server, config) = (server.clone(), config.clone());
            std::thread::spawn(move || {
                for request in server.incoming_requests() {
                    handle(request, &config);
                }
            })
        })
        .collect();
    for worker in workers {
        let _ = worker.join();
    }
}

fn handle(mut req: Request, config: &Config) {
    let path = req.url().split('?').next().unwrap_or("").to_string();
    let hits = match path.as_str() {
        "/derive" => Some(false),
        "/hits" => Some(true),
        "/revision" => None,
        "/health" if *req.method() == Method::Get => return reply(req, 200, &serde_json::json!({"ok": true})),
        _ => return reply(req, 404, &serde_json::json!({"error": "not found"})),
    };
    if *req.method() != Method::Post {
        return reply(req, 404, &serde_json::json!({"error": "not found"}));
    }
    let presented = header(&req, "x-a2-service-key").unwrap_or_default();
    if !config.keys.iter().any(|key| constant_time_eq(key.as_bytes(), presented.as_bytes())) {
        return reply(req, 403, &serde_json::json!({"error": "forbidden"}));
    }
    let Some(hits) = hits else {
        return reply(req, 200, &serde_json::json!({ "serviceRevision": rules_revision() }));
    };

    let mut body = Vec::new();
    let read = req.as_reader().take(MAX_GZIPPED as u64 + 1).read_to_end(&mut body);
    if read.is_err() {
        return reply(req, 400, &serde_json::json!({"error": "bad_body"}));
    }
    if body.len() > MAX_GZIPPED {
        return error(req, "too_large", "The slice is larger than any real fight.", 413);
    }
    let Some(decoded) = read_slice(&body, config.max_record) else {
        if looks_like_slice(&body, config.max_record) {
            return error(req, "too_large", "The fight's records are larger than this service reads.", 413);
        }
        return error(
            req,
            "not_a_slice",
            "Not a gzipped or zstd-compressed Evidence Slice this build reads, or larger than any real fight.",
            422,
        );
    };
    let names: Vec<String> = header(&req, "x-a2-names")
        .and_then(|h| base64_decode(&h))
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    let claim = header(&req, "x-a2-claim").and_then(|h| {
        let (mob, dungeon) = h.trim().split_once(':')?;
        Some(Claim { mob: mob.parse().ok()?, dungeon: dungeon.parse().ok()? })
    });

    if hits {
        return match derive_hits_claiming(&decoded, &TABLES, claim) {
            Ok((fight, hits)) => reply(req, 200, &serde_json::json!({
                "parserVersion": fight.parser_version,
                "targetId": fight.record.target_id,
                "hits": hits,
            })),
            Err(e) => refusal(req, e),
        };
    }
    match derive_decoded_claiming(&decoded, &TABLES, claim) {
        Ok(fight) => {
            let leaked = evidence_slice::leaked_names(&decoded.0, &names);
            let Ok(mut json) = serde_json::to_value(&fight) else {
                return reply(req, 500, &serde_json::json!({"error": "encode"}));
            };
            json["checks"]["leakedNames"] = serde_json::json!(leaked);
            json["serviceRevision"] = serde_json::json!(rules_revision());
            reply(req, 200, &json)
        }
        Err(e) => refusal(req, e),
    }
}

fn refusal(req: Request, e: DeriveError) {
    match e {
        DeriveError::NotASlice => error(req, "not_a_slice", "Not an Evidence Slice this build reads.", 422),
        DeriveError::NothingDerived => error(req, "no_fight", "The slice contains no boss fight.", 422),
        DeriveError::ShortFight => error(req, "short_fight", SHORT_FIGHT, 422),
    }
}

/// As the log service's `read_slice`, with the record limit configurable.
fn read_slice(body: &[u8], max_record: usize) -> Option<Decoded> {
    let open = || -> Option<Box<dyn std::io::Read + '_>> {
        if body.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
            Some(Box::new(StreamingDecoder::new_with_max_window_size(body, max_record as u64).ok()?))
        } else {
            Some(Box::new(GzDecoder::new(body)))
        }
    };
    evidence_slice::decode_trimmed(open, max_record)
}

fn looks_like_slice(body: &[u8], max_record: usize) -> bool {
    let mut magic = [0u8; 4];
    let read = if body.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        StreamingDecoder::new_with_max_window_size(body, max_record as u64)
            .ok()
            .is_some_and(|mut r| r.read_exact(&mut magic).is_ok())
    } else {
        GzDecoder::new(body).read_exact(&mut magic).is_ok()
    };
    read && &magic == evidence_slice::MAGIC
}

fn header(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn error(req: Request, code: &str, message: &str, status: u16) {
    reply(req, status, &serde_json::json!({"error": code, "message": message, "serviceRevision": rules_revision()}))
}

fn reply(req: Request, status: u16, body: &serde_json::Value) {
    let text = serde_json::to_vec(body).unwrap_or_default();
    let mut response = Response::from_data(text).with_status_code(status);
    if let Ok(h) = Header::from_bytes(&b"content-type"[..], &b"application/json"[..]) {
        response.add_header(h);
    }
    let _ = req.respond(response);
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Standard base64, padded or not, as the log service reads x-a2-names.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in text.trim().bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}
