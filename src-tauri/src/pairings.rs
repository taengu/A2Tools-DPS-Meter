//! Which servers fight which: each server's Abyss and Spacetime Rift
//! opponents, as NC announces them (Server Matchmaking notices, every two
//! weeks or so). The game names only the Abyss pairing on its connection
//! (`capture::matchup`, `0A 40`); the rift's is shown in the Season menu but
//! never sent where the meter can read it. So a2tools.app publishes the list
//! (`feeds/pairings.json` in this repo, uploaded by `feeds/upload.sh`) and the
//! meter reads it at start and every few hours: a new pairing reaches meters
//! without a release.
//!
//! Plugins get the current character's opponents as `pairings` (Event Timers:
//! the rift enemy's world bosses).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

use serde::Deserialize;

/// The list, from the CDN; then, if that cannot be read (Cloudflare can
/// challenge a network, and an app cannot pass a challenge: a player in Egypt
/// could not open it, 2026-11-15), the same file in this repo on GitHub.
#[cfg(feature = "online")]
const URLS: [&str; 2] = [
    "https://cdn.a2tools.app/feeds/pairings.json",
    "https://raw.githubusercontent.com/taengu/A2Tools-DPS-Meter/main/feeds/pairings.json",
];
/// How often the list is read again: a new one comes with a notice, so a
/// meter left running picks it up the same day.
#[cfg(feature = "online")]
const EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Opponents {
    pub abyss: Option<u16>,
    pub rift: Option<u16>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Feed {
    /// When this round of pairings began (the notice's date).
    #[serde(default)]
    pub from: String,
    pub servers: HashMap<String, Opponents>,
}

static FEED: RwLock<Option<Feed>> = RwLock::new(None);
static SEQ: AtomicU64 = AtomicU64::new(0);

pub fn parse(json: &str) -> Option<Feed> {
    serde_json::from_str::<Feed>(json).ok().filter(|f| !f.servers.is_empty())
}

#[cfg_attr(not(feature = "online"), allow(dead_code))]
fn set(feed: Feed) {
    tracing::info!("Server pairings: {} servers, from {}", feed.servers.len(), feed.from);
    *FEED.write().unwrap_or_else(|p| p.into_inner()) = Some(feed);
    SEQ.fetch_add(1, Ordering::Relaxed);
}

/// Bumped each time a list is read, so a change can be told.
pub fn seq() -> u64 {
    SEQ.load(Ordering::Relaxed)
}

/// `server`'s opponents, as plugins get them: `{ server, abyss, rift, from }`,
/// or None when the list is not read yet or does not have the server.
pub fn for_server(server: u16) -> Option<serde_json::Value> {
    let feed = FEED.read().unwrap_or_else(|p| p.into_inner());
    let feed = feed.as_ref()?;
    let o = feed.servers.get(&server.to_string())?;
    // The game's own word on the Abyss beats a list not updated yet.
    let abyss = crate::capture::matchup::latest()
        .and_then(|m| abyss_opponent(server, &m.servers))
        .or(o.abyss);
    Some(serde_json::json!({ "server": server, "abyss": abyss, "rift": o.rift, "from": feed.from }))
}

/// `server`'s Abyss opponent in a pairing the game sent (`0A 40`): the other
/// of exactly two servers, one of them `server`.
pub fn abyss_opponent(server: u16, servers: &[(u16, u8)]) -> Option<u16> {
    match servers {
        [(a, _), (b, _)] if *a == server && *b != server => Some(*b),
        [(a, _), (b, _)] if *b == server && *a != server => Some(*a),
        _ => None,
    }
}

/// The report a2tools.app's /api/pairings/report reads (format 1), when the
/// game names `server`'s Abyss opponent and the list says otherwise or
/// doesn't have it; None when they agree. The site publishes a new opponent
/// once two players' meters say the same (feeds/pairings.json on the CDN),
/// so every meter has it before anyone types up NC's notice.
pub fn report(server: u16, servers: &[(u16, u8)], observed_s: i64) -> Option<serde_json::Value> {
    let opponent = abyss_opponent(server, servers)?;
    let (listed, from) = {
        let feed = FEED.read().unwrap_or_else(|p| p.into_inner());
        let feed = feed.as_ref()?;
        (feed.servers.get(&server.to_string()).and_then(|o| o.abyss), feed.from.clone())
    };
    if listed == Some(opponent) {
        return None;
    }
    Some(serde_json::json!({
        "format": 1,
        "server": server,
        "abyss": opponent,
        "pairing": servers.iter().map(|&(s, side)| serde_json::json!({ "server": s, "side": side })).collect::<Vec<_>>(),
        "listed": { "abyss": listed, "from": from },
        "observedAt": observed_s,
    }))
}

/// Send `report` for the pairing the game names, with "Sync useful data to
/// A2Tools" on: checked every few seconds, each server and opponent sent at
/// most every `RESEND_SECS` (a relog sends the frame again).
#[cfg(feature = "online")]
pub fn spawn_reports(app: tauri::AppHandle) {
    use tauri::Manager;
    const RESEND_SECS: i64 = 6 * 3600;
    tauri::async_runtime::spawn(async move {
        let mut seq = 0u64;
        let mut sent: HashMap<(u16, u16), i64> = HashMap::new();
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let Some(state) = app.try_state::<crate::app::AppState>() else { continue };
            let Some((next, matchup)) = crate::capture::matchup::since(seq) else { continue };
            if !crate::boss_report::shares_data(|k| state.settings.get(k)) {
                seq = next;
                continue;
            }
            // Kept until the meter knows which server this is.
            let server = crate::boss_report::report_server(&state);
            if server == 0 {
                continue;
            }
            seq = next;
            let now_s = crate::clock::now_ms() / 1000;
            let Some(body) = report(server, &matchup.servers, now_s + crate::server_clock::offset_ms() / 1000) else { continue };
            let opponent = abyss_opponent(server, &matchup.servers).unwrap_or(0);
            if sent.get(&(server, opponent)).is_some_and(|&at| now_s - at < RESEND_SECS) {
                continue;
            }
            sent.insert((server, opponent), now_s);
            let url = format!("{}/api/pairings/report", crate::account::base_url());
            let request = state.http.post(&url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .timeout(std::time::Duration::from_secs(15));
            match request.send().await {
                Ok(res) => tracing::info!("Server pairings: Abyss {server} vs {opponent} sent ({})", res.status()),
                Err(e) => tracing::info!("Server pairings: could not send Abyss {server} vs {opponent}: {e}"),
            }
        }
    });
}

/// After a failed read, the next tries: soon at first (a connection that
/// fails once often works a moment later: a player in Egypt got a reset, then
/// the list), then hourly.
#[cfg(feature = "online")]
const RETRY_SECS: [u64; 5] = [15, 30, 60, 120, 300];

/// Read the list now, then every `EVERY`. A failed read keeps the last list
/// and tries again after `RETRY_SECS`, then hourly.
///
/// Each answer's `Date` also says how far this PC's clock is off
/// (`crate::server_clock`), as the boss feed's do: without it, a meter whose
/// plugins read no boss feed never knew, and sent boss reports and judged
/// party applications' deadlines by a clock that may be off.
#[cfg(feature = "online")]
pub fn spawn(app: tauri::AppHandle, client: reqwest::Client) {
    tauri::async_runtime::spawn(async move {
        let mut failures = 0usize;
        loop {
            let read = async {
                for url in URLS {
                    let text = async {
                        let (sent, started) = (crate::clock::now_ms(), std::time::Instant::now());
                        let res = client.get(url).timeout(std::time::Duration::from_secs(30)).send().await.ok()?;
                        let date = res.headers().get(reqwest::header::DATE).and_then(|d| d.to_str().ok());
                        crate::server_clock::note_answer(&app, date, sent, crate::clock::now_ms(), started.elapsed());
                        res.error_for_status().ok()?.text().await.ok()
                    };
                    // A challenge page is HTML, not the list: parse refuses it.
                    if let Some(feed) = text.await.as_deref().and_then(parse) {
                        return Some(feed);
                    }
                }
                None
            };
            let got = read.await;
            crate::cdn::note(got.is_some());
            let wait = match got {
                Some(feed) => {
                    failures = 0;
                    set(feed);
                    EVERY
                }
                None => {
                    let secs = RETRY_SECS.get(failures).copied().unwrap_or(3600);
                    failures += 1;
                    tracing::info!("Server pairings: not read, trying again in {secs} s");
                    std::time::Duration::from_secs(secs)
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_published_list_is_read() {
        let feed = parse(include_str!("../../feeds/pairings.json")).expect("feeds/pairings.json");
        // 30 December (Europe): Ariel has Tahavatha (both Elyos) in the Abyss
        // and Baba in the rift; Baba has Phernos in the Abyss.
        assert_eq!(feed.servers["1306"], Opponents { abyss: Some(1311), rift: Some(2318) });
        assert_eq!(feed.servers["2318"], Opponents { abyss: Some(1313), rift: Some(1306) });
        // Every pairing goes both ways.
        for (server, o) in &feed.servers {
            for (kind, other) in [("abyss", o.abyss), ("rift", o.rift)] {
                let Some(other) = other else { continue };
                let back = feed.servers[&other.to_string()];
                let back = if kind == "abyss" { back.abyss } else { back.rift };
                assert_eq!(back.map(|b| b.to_string()), Some(server.clone()), "{server} {kind}");
            }
        }
    }

    #[test]
    fn the_games_pairing_is_reported_only_where_the_list_differs() {
        set(parse(include_str!("../../feeds/pairings.json")).unwrap());
        // 30 December: Kaisinel (1304) against Lumiel (2304), as the game says.
        assert_eq!(report(1304, &[(1304, 1), (2304, 2)], 1), None);
        assert_eq!(report(2304, &[(1304, 1), (2304, 2)], 1), None, "from either side");
        // A new round: Kaisinel against Triniel (2303).
        let body = report(1304, &[(2303, 2), (1304, 1)], 1_800_000_000).unwrap();
        assert_eq!(body["server"], 1304);
        assert_eq!(body["abyss"], 2303);
        assert_eq!(body["listed"]["abyss"], 2304);
        assert_eq!(body["observedAt"], 1_800_000_000);
        // Not this server's pairing, or not a pair: nothing.
        assert_eq!(report(1305, &[(1304, 1), (2304, 2)], 1), None);
        assert_eq!(abyss_opponent(1304, &[(1304, 1)]), None);
        assert_eq!(abyss_opponent(1304, &[(1304, 1), (2303, 2), (2304, 2)]), None);
    }

    #[test]
    fn a_broken_or_empty_list_is_not_taken() {
        assert!(parse("{").is_none());
        assert!(parse(r#"{"servers": {}}"#).is_none());
    }
}
