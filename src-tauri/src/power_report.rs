//! Combat power and gear score changes, shared: each change with the stats
//! and the item packets that came with it (`power_changes`) go to
//! a2tools.app, to work out how the game counts them from many players'
//! soulbinds, enhances and gear.
//!
//! With Settings' "Sync useful data to A2Tools" (`boss_report::shares_data`)
//! and only while the Roster plugin is installed and on. What is sent: the
//! region, and per change its time, class, level, combat power and gear
//! score before and after, the stats changed (`EStat` id, before, after)
//! and the item packets (items' own ids replaced each day). Not the
//! character, nor the server.
//!
//! Not as they happen: in batches of `BATCH`, or once the oldest has waited
//! `MAX_WAIT_S`, and not while fighting.

use std::time::Duration;

use serde_json::json;
use tauri::Manager;

use crate::app::AppState;
use crate::power_changes::PowerChange;

const CHECK: Duration = Duration::from_secs(60);
const BATCH: usize = 50;
const MAX_WAIT_S: i64 = 60 * 60;
/// Not sent within this long of the last hit seen.
const AFTER_FIGHT_MS: i64 = 60_000;
const MAX_REPORT: usize = 200;
/// The plugin whose users share them.
const ROSTER: &str = "alt-roster";

/// The region a server id names (its second digit; `1304` is Europe's 3).
fn region(server: u16) -> u16 {
    server / 100 % 10
}

/// The report the site's /api/power/report reads (format 1).
pub fn report(region: u16, changes: &[PowerChange]) -> serde_json::Value {
    let changes: Vec<_> = changes
        .iter()
        .map(|c| {
            json!({
                "at": c.at_ms / 1000, "class": c.class, "level": c.level, "cp": [c.cp.0, c.cp.1], "gs": [c.gs.0, c.gs.1],
                "stats": c.stats.iter().map(|&(id, before, after)| json!([id, before, after])).collect::<Vec<_>>(),
                "packets": c.packets.iter().map(|(dt, p)| json!([dt, hex(p)])).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "format": 1, "region": region, "changes": changes })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn due(waiting: Option<(usize, i64)>, now_s: i64) -> bool {
    waiting.is_some_and(|(n, oldest)| n >= BATCH || now_s - oldest >= MAX_WAIT_S)
}

pub fn spawn(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(CHECK).await;
            let Some(state) = app.try_state::<AppState>() else { continue };
            if !crate::boss_report::shares_data(|k| state.settings.get(k)) || !crate::plugins::plugin_on(&app, ROSTER) {
                // Not shared: none are kept for later either.
                drop(state.data_storage.take_power_changes());
                continue;
            }
            let now = crate::clock::now_ms();
            let fighting = state.data_storage.last_damage_ms().is_some_and(|ms| now - ms < AFTER_FIGHT_MS);
            if fighting || !due(state.data_storage.power_changes_waiting(), now / 1000) {
                continue;
            }
            let server = crate::boss_report::report_server(&state);
            if server == 0 {
                continue;
            }
            let mut changes = state.data_storage.take_power_changes();
            let later = changes.split_off(changes.len().min(MAX_REPORT));
            let body = report(region(server), &changes);
            let url = format!("{}/api/power/report", crate::account::base_url());
            let request = state.http.post(&url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .timeout(Duration::from_secs(15));
            let sent = match request.send().await {
                Ok(res) if res.status().is_success() => {
                    tracing::info!("Combat power: {} changes sent", changes.len());
                    true
                }
                Ok(res) if res.status() == reqwest::StatusCode::BAD_REQUEST => {
                    tracing::info!("Combat power: {} changes refused ({})", changes.len(), res.status());
                    true
                }
                Ok(res) => {
                    tracing::info!("Combat power: not taken now ({})", res.status());
                    false
                }
                Err(e) => {
                    tracing::info!("Combat power: could not send: {e}");
                    false
                }
            };
            let mut back = if sent { Vec::new() } else { changes };
            back.extend(later);
            if !back.is_empty() {
                state.data_storage.put_back_power_changes(back);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_holds_the_change_but_not_who() {
        // 2026-11-28 12:23:10.374: a piece put back on.
        let c = PowerChange {
            at_ms: 1_795_839_790_374, class: Some("Cleric".into()), level: Some(45), cp: (111_890, 112_225),
            gs: (Some(1622), Some(1702)), stats: vec![(193, Some(15_145), 15_590), (100, None, 199)],
            packets: vec![(48, vec![0x0e, 0x1b, 0x56])], from_ms: 0,
        };
        let r = report(region(1304), &[c]);
        assert_eq!(r["region"], 3);
        assert_eq!(r["changes"][0], json!({ "at": 1_795_839_790, "class": "Cleric", "level": 45, "cp": [111_890, 112_225],
            "gs": [1622, 1702], "stats": [[193, 15_145, 15_590], [100, null, 199]], "packets": [[48, "0e1b56"]] }));
        assert!(r.get("server").is_none() && r["changes"][0].get("name").is_none());
    }

    #[test]
    fn a_batch_goes_when_full_or_old() {
        let now = 1_795_839_790;
        assert!(!due(None, now));
        assert!(!due(Some((20, now - 60)), now));
        assert!(due(Some((50, now - 60)), now));
        assert!(due(Some((1, now - 60 * 60)), now));
    }
}
