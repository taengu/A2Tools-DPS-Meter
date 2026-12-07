//! Parse percentiles, as Warcraft Logs shows them: where a player's DPS on a
//! boss falls among everyone's logged on that boss with that class, 0 to 100.
//!
//! The pools come from a2tools.app as a file per region, each with its own
//! balance (Korea and Taiwan patch apart from Global): `ranks-v1.json`
//! (Global), `ranks-v1-kr.json`, `ranks-v1-tw.json` on the CDN, each fetched
//! whole at start and every 6 hours and kept on disk (same names, in the
//! app's folder) so the meter works from the last copy offline. All three
//! are fetched, and each whole, so the server never learns which region or
//! boss you play, as with the patrons file. They hold no personal data. A
//! fight is ranked against its server's region's (`Region::of_server`).
//!
//! ```text
//! { "v": 1, "built_ms": <when the pools were built>, "points": 100, "min_ranked": 5,
//!   "pools": { "<mob code>:<dungeon id>": { "<job id 11..19>":
//!       [ascending DPS: every value]  |  {"n": <count>, "q": [points + 1 ascending DPS]} } } }
//! ```
//!
//! The percentile is the site's (A2-Tools `src/logs_store.py`: `percentile`,
//! `_percentile_of_points`, `min_share`) to the letter, Python's rounding
//! half to even included, so the meter and the site's log pages always agree;
//! the site's own cases are this module's tests (`tests/data`).
//!
//! A fight's parse is the one at its end against the pools then (Warcraft
//! Logs' "historical" parse), saved with the fight and never worked out
//! again; history shows today's beside it.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

/// The regions with pools of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Global,
    Korea,
    Taiwan,
}

impl Region {
    const ALL: [Region; 3] = [Region::Global, Region::Korea, Region::Taiwan];

    /// A server's region: Korea's and Taiwan's ids are 10xx/20xx (their
    /// second digit 0), shared between the two, so the PC's time zone tells
    /// (UTC+9 Korea), as character codes do; any other, or none known (0),
    /// Global.
    pub fn of_server(server_id: u16) -> Region {
        if server_id == 0 || server_id / 100 % 10 != 0 {
            return Region::Global;
        }
        if chrono::Local::now().offset().local_minus_utc() == 9 * 3600 {
            Region::Korea
        } else {
            Region::Taiwan
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    /// The file's name, on the CDN and on disk.
    fn file(self) -> &'static str {
        match self {
            Region::Global => "ranks-v1.json",
            Region::Korea => "ranks-v1-kr.json",
            Region::Taiwan => "ranks-v1-tw.json",
        }
    }

    /// Its copy's ETag, beside it.
    #[cfg(feature = "online")]
    fn etag_file(self) -> &'static str {
        match self {
            Region::Global => "ranks-v1.etag",
            Region::Korea => "ranks-v1-kr.etag",
            Region::Taiwan => "ranks-v1-tw.etag",
        }
    }
}

/// Where the files are on the CDN.
#[cfg(feature = "online")]
const CDN: &str = "https://cdn.a2tools.app/";
/// Fetched again this often; after a failure, sooner.
#[cfg(feature = "online")]
const EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 3600);
#[cfg(feature = "online")]
const RETRY: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// Larger than any real file by far: past it, not ours.
#[cfg(feature = "online")]
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// The site's: a player under this share of the boss's damage isn't ranked
/// (a tank, someone who joined late); past a full party of 10 it shrinks.
const MIN_SHARE: f64 = 0.05;
const FULL_PARTY: usize = 10;

/// One class's pool on one boss.
#[derive(Debug, Clone, PartialEq)]
pub enum Pool {
    /// Every value, ascending.
    List(Vec<f64>),
    /// `points + 1` values, ascending: the pool's 0th to 100th percentiles.
    Compact { n: u32, q: Vec<f64> },
}

impl Pool {
    pub fn len(&self) -> u32 {
        match self {
            Pool::List(v) => v.len() as u32,
            Pool::Compact { n, .. } => *n,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The pools as published.
#[derive(Debug, Clone, Default)]
pub struct Ranks {
    pub built_ms: i64,
    points: u32,
    min_ranked: u32,
    pools: HashMap<(i32, i32), HashMap<i32, Pool>>,
}

/// A player's parse: `pct` 0 to 100, or none when not ranked (under the
/// damage share, or a pool too small); `n` the pool's size (under 30, the
/// page says few logs yet); `built_ms` the pools' age.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Parse {
    pub pct: Option<i32>,
    pub n: u32,
    pub built_ms: i64,
}

fn values(v: &serde_json::Value) -> Option<Vec<f64>> {
    let out: Vec<f64> = v.as_array()?.iter().filter_map(serde_json::Value::as_f64).collect();
    // Ascending, as the file promises; one that isn't is not used.
    out.windows(2).all(|w| w[0] <= w[1]).then_some(out)
}

fn pool(v: &serde_json::Value) -> Option<Pool> {
    if v.is_array() {
        return values(v).map(Pool::List);
    }
    let n = u32::try_from(v.get("n")?.as_u64()?).ok()?;
    Some(Pool::Compact { n, q: values(v.get("q")?)? })
}

impl Ranks {
    pub fn parse(json: &[u8]) -> Option<Ranks> {
        let v: serde_json::Value = serde_json::from_slice(json).ok()?;
        if v.get("v")?.as_u64()? != 1 {
            return None;
        }
        let mut pools = HashMap::new();
        for (key, classes) in v.get("pools")?.as_object()? {
            let Some((mob, dungeon)) = key.split_once(':') else { continue };
            let (Ok(mob), Ok(dungeon)) = (mob.parse::<i32>(), dungeon.parse::<i32>()) else { continue };
            let Some(classes) = classes.as_object() else { continue };
            let by_job: HashMap<i32, Pool> = classes
                .iter()
                .filter_map(|(job, p)| Some((job.parse::<i32>().ok()?, pool(p)?)))
                .collect();
            if !by_job.is_empty() {
                pools.insert((mob, dungeon), by_job);
            }
        }
        Some(Ranks {
            built_ms: v.get("built_ms").and_then(serde_json::Value::as_i64).unwrap_or(0),
            points: v.get("points").and_then(serde_json::Value::as_u64).map(|p| p as u32).filter(|&p| p > 0).unwrap_or(100),
            min_ranked: v.get("min_ranked").and_then(serde_json::Value::as_u64).map(|m| m as u32).unwrap_or(5),
            pools,
        })
    }

    pub fn pool(&self, mob_code: i32, dungeon_id: i32, job_id: i32) -> Option<&Pool> {
        self.pools.get(&(mob_code, dungeon_id))?.get(&job_id)
    }

    /// The parse of `dps` by a `job_id` player on this boss, or none when
    /// there is no pool for it. `damage` of the fight's `total`, among
    /// `party_size` players who did damage: under `min_share` not ranked.
    pub fn parse_for(&self, mob_code: i32, dungeon_id: i32, job_id: i32, dps: f64, damage: f64, total: f64, party_size: usize) -> Option<Parse> {
        let pool = self.pool(mob_code, dungeon_id, job_id)?;
        let shared = total > 0.0 && damage / total >= min_share(party_size);
        let pct = if shared { percentile(pool, dps, self.min_ranked, self.points) } else { None };
        Some(Parse { pct, n: pool.len(), built_ms: self.built_ms })
    }
}

/// The share of the boss's damage a player needs to be ranked.
pub fn min_share(party_size: usize) -> f64 {
    if party_size <= FULL_PARTY { MIN_SHARE } else { MIN_SHARE * FULL_PARTY as f64 / party_size as f64 }
}

/// Python's `round`: halves go to the even neighbour.
fn round_py(x: f64) -> i64 {
    x.round_ties_even() as i64
}

fn bisect(values: &[f64], x: f64) -> (usize, usize) {
    (values.partition_point(|&v| v < x), values.partition_point(|&v| v <= x))
}

/// 0 to 100 for `dps` in `pool`: the share of the others it beat, a tie in
/// the middle of its tied group; none for a pool under `min_ranked`.
pub fn percentile(pool: &Pool, dps: f64, min_ranked: u32, points: u32) -> Option<i32> {
    match pool {
        Pool::List(values) => {
            let n = values.len();
            if (n as u32) < min_ranked || n < 2 {
                return None;
            }
            let (below, right) = bisect(values, dps);
            let equal = right - below;
            let beaten = below as f64 + equal.saturating_sub(1) as f64 / 2.0;
            Some(round_py(100.0 * beaten / (n - 1) as f64).clamp(0, 100) as i32)
        }
        Pool::Compact { n, q } => {
            if *n < min_ranked || q.is_empty() {
                return None;
            }
            let (lo, hi) = bisect(q, dps);
            let pos = if hi > lo {
                (lo + hi - 1) as f64 / 2.0
            } else if lo == 0 {
                0.0
            } else if lo >= q.len() {
                points as f64
            } else {
                let (a, b) = (q[lo - 1], q[lo]);
                lo as f64 - 1.0 + if b > a { (dps - a) / (b - a) } else { 0.5 }
            };
            Some(round_py(pos * 100.0 / points as f64).clamp(0, 100) as i32)
        }
    }
}

/// Each player of a saved fight with their parse, worked out as the site
/// works out a log's (`logs_store.participants`): their damage the sum of
/// their skills' in the record, their DPS that over the fight's length (the
/// same for everyone, at least 1 s), their share of the record's total, and
/// the party everyone with damage in it. `now`: into `parse_now` (history,
/// against today's pools) instead of `parse` (the fight's end, saved).
pub fn stamp_record(record: &mut crate::entity::fight_record::FightRecord, ranks: &Ranks, now: bool) {
    // Only a kill is ranked: a wipe, or a fight still going, has none.
    if record.killed != Some(true) {
        for actor in &mut record.actors {
            if now {
                actor.parse_now = None;
            } else {
                actor.parse = None;
            }
        }
        return;
    }
    let mut damage: HashMap<i32, i64> = HashMap::new();
    for s in &record.details.skills {
        *damage.entry(s.actor_id).or_insert(0) += i64::from(s.dmg);
    }
    let party = damage.len();
    let seconds = (record.duration_ms as f64 / 1000.0).max(1.0);
    let total = record.total_damage as f64;
    let (mob, dungeon) = (record.mob_code, record.dungeon_id);
    for actor in &mut record.actors {
        let parse = damage.get(&actor.actor_id).and_then(|&d| {
            ranks.parse_for(mob, dungeon, actor.job_id, d as f64 / seconds, d as f64, total, party)
        });
        if now {
            actor.parse_now = parse;
        } else {
            actor.parse = parse;
        }
    }
}

/// Whether this build ranks at all. Off in releases until a2tools.app's pools
/// are each character's best (as Warcraft Logs ranks): a fight saved now
/// would keep a percentile from the every-pull pools for good. Development
/// builds have it, to work on it.
pub const fn enabled() -> bool {
    cfg!(debug_assertions)
}

static RANKS: RwLock<[Option<Arc<Ranks>>; 3]> = RwLock::new([None, None, None]);

/// The pools held now for a fight on `server_id`'s region, if any (none in a
/// build that doesn't rank).
pub fn current(server_id: u16) -> Option<Arc<Ranks>> {
    held(Region::of_server(server_id))
}

fn held(region: Region) -> Option<Arc<Ranks>> {
    if !enabled() {
        return None;
    }
    RANKS.read().ok()?[region.index()].clone()
}

fn set(region: Region, ranks: Ranks) {
    if let Ok(mut held) = RANKS.write() {
        held[region.index()] = Some(Arc::new(ranks));
    }
}

/// The copies on disk, read once at start.
pub fn load_cached(app_data_dir: &std::path::Path) {
    if !enabled() {
        return;
    }
    for region in Region::ALL {
        let Ok(bytes) = std::fs::read(app_data_dir.join(region.file())) else { continue };
        match Ranks::parse(&bytes) {
            Some(ranks) => {
                tracing::info!("Parse pools ({region:?}): {} bosses from the copy on disk", ranks.pools.len());
                set(region, ranks);
            }
            None => tracing::info!("Parse pools ({region:?}): the copy on disk isn't readable"),
        }
    }
}

/// What a fetch came back with.
#[cfg(feature = "online")]
enum Fetch {
    /// A new file, and its ETag.
    New(Vec<u8>, Option<String>),
    /// 304: the copy on disk is the current one.
    Unchanged,
}

/// Fetch the pools now and every 6 hours (30 minutes after a failure),
/// only when they changed: the ETag of the copy on disk goes as
/// If-None-Match, a 304 keeps it (the site leaves the file untouched while
/// its pools are the same), a new file replaces it and its ETag. Any error
/// keeps what is held.
#[cfg(feature = "online")]
pub fn spawn(client: reqwest::Client, app_data_dir: std::path::PathBuf) {
    if !enabled() {
        return;
    }
    for region in Region::ALL {
        spawn_one(region, client.clone(), app_data_dir.clone());
    }
}

/// One region's file, as `spawn`.
#[cfg(feature = "online")]
fn spawn_one(region: Region, client: reqwest::Client, app_data_dir: std::path::PathBuf) {
    tauri::async_runtime::spawn(async move {
        let url = format!("{CDN}{}", region.file());
        let path = app_data_dir.join(region.file());
        let etag_path = app_data_dir.join(region.etag_file());
        loop {
            // Only with the file it names still there and read.
            let etag = std::fs::read_to_string(&etag_path)
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty() && path.exists() && held(region).is_some());
            let fetched = crate::cdn::retry(|| async {
                let mut request = client.get(url.as_str()).timeout(std::time::Duration::from_secs(60));
                if let Some(tag) = &etag {
                    request = request.header(reqwest::header::IF_NONE_MATCH, tag.as_str());
                }
                let response = request.send().await.map_err(|e| e.to_string())?;
                if response.status() == reqwest::StatusCode::NOT_MODIFIED {
                    return Ok(Fetch::Unchanged);
                }
                if !response.status().is_success() {
                    return Err(format!("HTTP {}", response.status()));
                }
                let tag = response.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_string);
                Ok(Fetch::New(crate::update_check::read_capped(response, MAX_BYTES).await?, tag))
            })
            .await;
            let wait = match fetched {
                Ok(Fetch::Unchanged) => {
                    tracing::debug!("Parse pools ({region:?}): unchanged");
                    EVERY
                }
                Ok(Fetch::New(bytes, tag)) => match Ranks::parse(&bytes) {
                    Some(ranks) => {
                        tracing::info!("Parse pools ({region:?}): {} bosses, built {}", ranks.pools.len(), ranks.built_ms);
                        let tmp = path.with_extension("json.tmp");
                        let kept = std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &path)).is_ok();
                        // The ETag only with the file it names.
                        match tag.filter(|_| kept) {
                            Some(tag) => {
                                let _ = std::fs::write(&etag_path, tag);
                            }
                            None => {
                                let _ = std::fs::remove_file(&etag_path);
                            }
                        }
                        if !kept {
                            tracing::debug!("Parse pools ({region:?}): not kept on disk");
                        }
                        set(region, ranks);
                        EVERY
                    }
                    None => {
                        tracing::debug!("Parse pools ({region:?}): the file isn't readable; the copy held stays");
                        RETRY
                    }
                },
                Err(_) => {
                    tracing::debug!("Parse pools ({region:?}): not fetched; the copy held stays");
                    RETRY
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool_of(v: &serde_json::Value) -> Pool {
        pool(v).expect("a pool")
    }

    /// The site's own cases (A2-Tools `tools/edge/test_ranks.py --cases`,
    /// f0d0b08): each expected value is `logs_store.percentile`'s.
    #[test]
    fn the_sites_cases_come_out_the_same() {
        let cases: serde_json::Value = serde_json::from_str(include_str!("../tests/data/ranks_cases.json")).unwrap();
        let mut checked = 0;
        for c in cases["cases"].as_array().unwrap() {
            let got = percentile(&pool_of(&c["pool"]), c["dps"].as_f64().unwrap(), 5, 100);
            let want = c["pct"].as_i64().map(|p| p as i32);
            assert_eq!(got, want, "{}", c["label"]);
            checked += 1;
        }
        assert!(checked >= 17, "{checked} cases");
        for m in cases["min_share"].as_array().unwrap() {
            let size = m["party_size"].as_u64().unwrap() as usize;
            assert!((min_share(size) - m["bar"].as_f64().unwrap()).abs() < 1e-12, "party of {size}");
        }
    }

    #[test]
    fn the_sample_file_is_read() {
        let ranks = Ranks::parse(include_bytes!("../tests/data/ranks-v1.sample.json")).expect("the sample");
        assert_eq!(ranks.built_ms, 1_796_700_000_000);
        assert!(matches!(ranks.pool(2300371, 600022, 18), Some(Pool::Compact { n: 3000, q }) if q.len() == 101));
        assert!(matches!(ranks.pool(2300371, 600022, 17), Some(Pool::List(v)) if v.len() == 6));
        // Under five: a pool, but nobody ranked in it.
        let small = ranks.parse_for(2101600, 620011, 13, 95_000.0, 1.0, 4.0, 4).expect("a pool");
        assert_eq!((small.pct, small.n), (None, 4));
        // No pool for the class, the boss or the instance: none at all.
        assert_eq!(ranks.parse_for(2300371, 600022, 11, 1.0, 1.0, 1.0, 1), None);
        assert_eq!(ranks.parse_for(2300371, 0, 17, 1.0, 1.0, 1.0, 1), None);
    }

    #[test]
    fn under_the_damage_share_is_not_ranked() {
        let ranks = Ranks::parse(include_bytes!("../tests/data/ranks-v1.sample.json")).unwrap();
        // 4.9% of a party of 6's damage: under the 5% bar.
        let low = ranks.parse_for(2300371, 600022, 17, 125_000.0, 49.0, 1000.0, 6).unwrap();
        assert_eq!(low.pct, None);
        // The best of the pool with its share: 100.
        let best = ranks.parse_for(2300371, 600022, 17, 125_000.0, 200.0, 1000.0, 6).unwrap();
        assert_eq!(best.pct, Some(100));
        // In a group of 20 the bar is 2.5%: 3% counts.
        assert_eq!(ranks.parse_for(2300371, 600022, 17, 125_000.0, 30.0, 1000.0, 20).unwrap().pct, Some(100));
    }

    #[test]
    fn whole_number_values_are_read() {
        // The site writes DPS as whole numbers since 2026-12-08.
        let r = Ranks::parse(br#"{"v":1,"built_ms":1,"pools":{"1:2":{"11":[100,200,300,400,500],"12":{"n":900,"q":[1,2,3]}}}}"#).unwrap();
        assert_eq!(r.pool(1, 2, 11), Some(&Pool::List(vec![100.0, 200.0, 300.0, 400.0, 500.0])));
        assert!(matches!(r.pool(1, 2, 12), Some(Pool::Compact { n: 900, q }) if q == &vec![1.0, 2.0, 3.0]));
        assert_eq!(percentile(r.pool(1, 2, 11).unwrap(), 300.0, 5, 100), Some(50));
    }

    #[test]
    fn a_servers_region_picks_its_pools() {
        assert_eq!(Region::of_server(1304), Region::Global);
        assert_eq!(Region::of_server(2104), Region::Global);
        assert_eq!(Region::of_server(0), Region::Global, "none known");
        let east = if chrono::Local::now().offset().local_minus_utc() == 9 * 3600 { Region::Korea } else { Region::Taiwan };
        assert_eq!(Region::of_server(1001), east);
        assert_eq!(Region::of_server(2058), east);
        assert_eq!(Region::Korea.file(), "ranks-v1-kr.json");
        assert_eq!(Region::Taiwan.file(), "ranks-v1-tw.json");
    }

    #[test]
    fn a_file_that_isnt_ours_is_refused() {
        assert!(Ranks::parse(b"<html>").is_none());
        assert!(Ranks::parse(br#"{"v":2,"pools":{}}"#).is_none());
        // A class whose values aren't ascending is left out, the rest kept.
        let r = Ranks::parse(br#"{"v":1,"built_ms":1,"pools":{"1:2":{"11":[3,2,1],"12":[1,2,3,4,5]}}}"#).unwrap();
        assert!(r.pool(1, 2, 11).is_none());
        assert!(r.pool(1, 2, 12).is_some());
    }
}
