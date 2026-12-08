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
//!
//! Beside it, "By CP": the same DPS against players of like combat power
//! (the site's "For your CP"), from a second set of files, `ranks-v2.json`,
//! `ranks-v2-kr.json`, `ranks-v2-tw.json`, fetched and kept as the first.
//! Each class's pool there is a trend, the DPS expected at a combat power,
//! and the pool of how far above or under it everyone's logs were:
//!
//! ```text
//! { "v": 2, "built_ms", "points": 100, "min_ranked": 5, "scale": 1000, "reach": 1.25,
//!   "pools": { "<mob code>:<dungeon id>": { "<job id>":
//!       { "t": [[cp, dps], ...: CP ascending, DPS not falling],
//!         "r": a pool as v1's, of round((ln dps - ln expected) * scale) } } } }
//! ```
//!
//! A player's place is that same distance for their DPS and CP, ranked in
//! "r" as a v1 pool ranks a DPS (`CpRanks::parse_for`). Both are worked out
//! and saved; the meter's menu picks which one shows.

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

/// The two sets of pools: against everyone (v1) and by combat power (v2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Overall,
    ByCp,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Overall, Kind::ByCp];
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
    fn file(self, kind: Kind) -> &'static str {
        match (kind, self) {
            (Kind::Overall, Region::Global) => "ranks-v1.json",
            (Kind::Overall, Region::Korea) => "ranks-v1-kr.json",
            (Kind::Overall, Region::Taiwan) => "ranks-v1-tw.json",
            (Kind::ByCp, Region::Global) => "ranks-v2.json",
            (Kind::ByCp, Region::Korea) => "ranks-v2-kr.json",
            (Kind::ByCp, Region::Taiwan) => "ranks-v2-tw.json",
        }
    }

    /// Its copy's ETag, beside it.
    #[cfg(feature = "online")]
    fn etag_file(self, kind: Kind) -> &'static str {
        match (kind, self) {
            (Kind::Overall, Region::Global) => "ranks-v1.etag",
            (Kind::Overall, Region::Korea) => "ranks-v1-kr.etag",
            (Kind::Overall, Region::Taiwan) => "ranks-v1-tw.etag",
            (Kind::ByCp, Region::Global) => "ranks-v2.etag",
            (Kind::ByCp, Region::Korea) => "ranks-v2-kr.etag",
            (Kind::ByCp, Region::Taiwan) => "ranks-v2-tw.etag",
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
    /// By CP only: the DPS players of this CP reach on this boss with this
    /// class (`CpRanks::figures`), for the tooltip. Kept from the fight's
    /// end with the parse; none in a fight saved before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fig: Option<Figures>,
}

/// Players' best DPS at a combat power, as the site gives them (its log
/// viewer reads the same `fig` from `parses.json`): `typ` the middle of
/// the pool, `p75` and `p90` its top quarter and tenth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Figures {
    pub cp: i64,
    pub typ: i64,
    pub p75: i64,
    pub p90: i64,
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
        Some(Parse { pct, n: pool.len(), built_ms: self.built_ms, fig: None })
    }
}

/// One class's pool by combat power on one boss: its trend as (ln CP,
/// ln DPS) points, CP ascending, and the pool of distances from it.
#[derive(Debug, Clone, PartialEq)]
pub struct CpPool {
    trend: Vec<(f64, f64)>,
    entry: Pool,
}

/// The by-CP pools as published (v2).
#[derive(Debug, Clone, Default)]
pub struct CpRanks {
    pub built_ms: i64,
    points: u32,
    min_ranked: u32,
    /// The distances' unit: thousandths of a natural log.
    scale: f64,
    /// How far past the trend's first and last CP it is read, as a factor
    /// of CP; beyond, the trend's value there.
    reach: f64,
    pools: HashMap<(i32, i32), HashMap<i32, CpPool>>,
}

/// A trend's points as logs, or none when they aren't what the file
/// promises (positive, CP rising, DPS not falling): its class left out then.
fn trend(v: &serde_json::Value) -> Option<Vec<(f64, f64)>> {
    let mut out = Vec::new();
    for p in v.as_array()? {
        let p = p.as_array()?;
        let (cp, dps) = (p.first()?.as_f64()?, p.get(1)?.as_f64()?);
        if !(cp > 0.0 && dps > 0.0 && cp.is_finite() && dps.is_finite()) {
            return None;
        }
        out.push((cp.ln(), dps.ln()));
    }
    let ordered = out.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1);
    (!out.is_empty() && ordered).then_some(out)
}

fn cp_pool(v: &serde_json::Value) -> Option<CpPool> {
    Some(CpPool { trend: trend(v.get("t")?)?, entry: pool(v.get("r")?)? })
}

impl CpRanks {
    pub fn parse(json: &[u8]) -> Option<CpRanks> {
        let v: serde_json::Value = serde_json::from_slice(json).ok()?;
        if v.get("v")?.as_u64()? != 2 {
            return None;
        }
        let mut pools = HashMap::new();
        for (key, classes) in v.get("pools")?.as_object()? {
            let Some((mob, dungeon)) = key.split_once(':') else { continue };
            let (Ok(mob), Ok(dungeon)) = (mob.parse::<i32>(), dungeon.parse::<i32>()) else { continue };
            let Some(classes) = classes.as_object() else { continue };
            let by_job: HashMap<i32, CpPool> = classes
                .iter()
                .filter_map(|(job, p)| Some((job.parse::<i32>().ok()?, cp_pool(p)?)))
                .collect();
            if !by_job.is_empty() {
                pools.insert((mob, dungeon), by_job);
            }
        }
        let number = |k: &str| v.get(k).and_then(serde_json::Value::as_f64).filter(|x| x.is_finite());
        Some(CpRanks {
            built_ms: v.get("built_ms").and_then(serde_json::Value::as_i64).unwrap_or(0),
            points: v.get("points").and_then(serde_json::Value::as_u64).map(|p| p as u32).filter(|&p| p > 0).unwrap_or(100),
            min_ranked: v.get("min_ranked").and_then(serde_json::Value::as_u64).map(|m| m as u32).unwrap_or(5),
            scale: number("scale").filter(|&s| s > 0.0).unwrap_or(1000.0),
            // Left out: the site's 1.25.
            reach: number("reach").filter(|&r| r >= 1.0).unwrap_or(1.25),
            pools,
        })
    }

    pub fn pool(&self, mob_code: i32, dungeon_id: i32, job_id: i32) -> Option<&CpPool> {
        self.pools.get(&(mob_code, dungeon_id))?.get(&job_id)
    }

    /// How far `dps` is above (or under) the DPS the trend expects at `cp`,
    /// in the file's unit: `round((ln dps - y) * scale)`, rounded as the v1
    /// percentile rounds (Python's `round`, halves to even), the site's code
    /// being Python. The trend is read in logs: linear between the two
    /// points around ln CP, past its ends along its first or last segment,
    /// but no further than `reach` beyond its first and last CP; one point
    /// is the same DPS at every CP.
    pub fn residual(&self, pool: &CpPool, cp: f64, dps: f64) -> Option<i64> {
        if !(dps > 0.0 && dps.is_finite()) {
            return None;
        }
        Some(round_py((dps.ln() - self.expected_ln(pool, cp)?) * self.scale))
    }

    /// The trend's ln DPS at `cp`, as `residual` reads it.
    fn expected_ln(&self, pool: &CpPool, cp: f64) -> Option<f64> {
        if !(cp > 0.0 && cp.is_finite()) {
            return None;
        }
        let t = &pool.trend;
        let (first, last) = (*t.first()?, *t.last()?);
        let x = cp.ln().clamp(first.0 - self.reach.ln(), last.0 + self.reach.ln());
        let y = if t.len() == 1 {
            first.1
        } else {
            // The segment around x; the first or last outside the points.
            let i = t.partition_point(|p| p.0 <= x).clamp(1, t.len() - 1) - 1;
            let (a, b) = (t[i], t[i + 1]);
            a.1 + (x - a.0) * (b.1 - a.1) / (b.0 - a.0)
        };
        Some(y)
    }

    /// The DPS of the pool's 50th, 75th and 90th percentiles at `cp`: the
    /// trend's there, moved by those distances in "r" (its `p`th value of
    /// the list, or of the quantiles, `round(p * (len - 1) / 100)`), each
    /// `round(exp(y + r / scale))`, halves to even as the site's Python
    /// rounds. None for a pool under `min_ranked`.
    pub fn figures(&self, pool: &CpPool, cp: i64) -> Option<Figures> {
        let y = self.expected_ln(pool, cp as f64)?;
        let values = match &pool.entry {
            Pool::List(v) => v,
            Pool::Compact { q, .. } => q,
        };
        if pool.entry.len() < self.min_ranked || values.is_empty() {
            return None;
        }
        let at = |p: f64| {
            let r = values[(round_py(p * (values.len() - 1) as f64 / 100.0).max(0) as usize).min(values.len() - 1)];
            round_py((y + r / self.scale).exp())
        };
        Some(Figures { cp, typ: at(50.0), p75: at(75.0), p90: at(90.0) })
    }

    /// The parse by CP of `dps` by a `job_id` player of combat power `cp` on
    /// this boss: none when there is no pool for it or the CP isn't known
    /// (the meter shows the overall one then). Under the damage share, as
    /// `Ranks::parse_for`: a pool, nobody ranked.
    #[allow(clippy::too_many_arguments)]
    pub fn parse_for(&self, mob_code: i32, dungeon_id: i32, job_id: i32, cp: i64, dps: f64, damage: f64, total: f64, party_size: usize) -> Option<Parse> {
        if cp <= 0 {
            return None;
        }
        let pool = self.pool(mob_code, dungeon_id, job_id)?;
        let shared = total > 0.0 && damage / total >= min_share(party_size);
        let pct = if shared {
            self.residual(pool, cp as f64, dps).and_then(|r| percentile(&pool.entry, r as f64, self.min_ranked, self.points))
        } else {
            None
        };
        Some(Parse { pct, n: pool.entry.len(), built_ms: self.built_ms, fig: self.figures(pool, cp) })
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
/// the party everyone with damage in it; by CP, their combat power as the
/// record keeps it. `now`: into `parse_now` and `parse_cp_now` (history,
/// against today's pools) instead of `parse` and `parse_cp` (the fight's
/// end, saved). Pools not held: none from them.
pub fn stamp_record(record: &mut crate::entity::fight_record::FightRecord, ranks: Option<&Ranks>, cp_ranks: Option<&CpRanks>, now: bool) {
    // Only a kill is ranked: a wipe, or a fight still going, has none.
    if record.killed != Some(true) {
        for actor in &mut record.actors {
            if now {
                (actor.parse_now, actor.parse_cp_now) = (None, None);
            } else {
                (actor.parse, actor.parse_cp) = (None, None);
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
        let dealt = damage.get(&actor.actor_id).map(|&d| d as f64);
        let parse = dealt.zip(ranks).and_then(|(d, r)| r.parse_for(mob, dungeon, actor.job_id, d / seconds, d, total, party));
        let parse_cp = dealt
            .zip(cp_ranks)
            .and_then(|(d, r)| r.parse_for(mob, dungeon, actor.job_id, actor.combat_power, d / seconds, d, total, party));
        if now {
            (actor.parse_now, actor.parse_cp_now) = (parse, parse_cp);
        } else {
            (actor.parse, actor.parse_cp) = (parse, parse_cp);
        }
    }
}

/// Whether this build ranks at all: every build since 2.1.18, once
/// a2tools.app's pools were each character's best per region (as Warcraft
/// Logs ranks). Before, development builds only.
pub const fn enabled() -> bool {
    true
}

static RANKS: RwLock<[Option<Arc<Ranks>>; 3]> = RwLock::new([None, None, None]);
static CP_RANKS: RwLock<[Option<Arc<CpRanks>>; 3]> = RwLock::new([None, None, None]);

/// The pools held now for a fight on `server_id`'s region, if any (none in a
/// build that doesn't rank).
pub fn current(server_id: u16) -> Option<Arc<Ranks>> {
    held(Region::of_server(server_id))
}

/// The by-CP pools held now for a fight on `server_id`'s region, if any.
pub fn current_cp(server_id: u16) -> Option<Arc<CpRanks>> {
    if !enabled() {
        return None;
    }
    CP_RANKS.read().ok()?[Region::of_server(server_id).index()].clone()
}

fn held(region: Region) -> Option<Arc<Ranks>> {
    if !enabled() {
        return None;
    }
    RANKS.read().ok()?[region.index()].clone()
}

/// Whether a copy of this file is held.
#[cfg(feature = "online")]
fn is_held(region: Region, kind: Kind) -> bool {
    match kind {
        Kind::Overall => held(region).is_some(),
        Kind::ByCp => CP_RANKS.read().is_ok_and(|h| h[region.index()].is_some()),
    }
}

/// Reads one file and holds it: its count of bosses and when it was built,
/// or none when it isn't one of its kind (what is held then stays).
fn take(region: Region, kind: Kind, bytes: &[u8]) -> Option<(usize, i64)> {
    match kind {
        Kind::Overall => {
            let ranks = Ranks::parse(bytes)?;
            let seen = (ranks.pools.len(), ranks.built_ms);
            if let Ok(mut held) = RANKS.write() {
                held[region.index()] = Some(Arc::new(ranks));
            }
            Some(seen)
        }
        Kind::ByCp => {
            let ranks = CpRanks::parse(bytes)?;
            let seen = (ranks.pools.len(), ranks.built_ms);
            if let Ok(mut held) = CP_RANKS.write() {
                held[region.index()] = Some(Arc::new(ranks));
            }
            Some(seen)
        }
    }
}

/// The copies on disk, read once at start.
pub fn load_cached(app_data_dir: &std::path::Path) {
    if !enabled() {
        return;
    }
    for kind in Kind::ALL {
        for region in Region::ALL {
            let Ok(bytes) = std::fs::read(app_data_dir.join(region.file(kind))) else { continue };
            match take(region, kind, &bytes) {
                Some((bosses, _)) => tracing::info!("Parse pools ({region:?}, {kind:?}): {bosses} bosses from the copy on disk"),
                None => tracing::info!("Parse pools ({region:?}, {kind:?}): the copy on disk isn't readable"),
            }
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
    for kind in Kind::ALL {
        for region in Region::ALL {
            spawn_one(region, kind, client.clone(), app_data_dir.clone());
        }
    }
}

/// One region's file of one kind, as `spawn`.
#[cfg(feature = "online")]
fn spawn_one(region: Region, kind: Kind, client: reqwest::Client, app_data_dir: std::path::PathBuf) {
    tauri::async_runtime::spawn(async move {
        let url = format!("{CDN}{}", region.file(kind));
        let path = app_data_dir.join(region.file(kind));
        let etag_path = app_data_dir.join(region.etag_file(kind));
        loop {
            // Only with the file it names still there and read.
            let etag = std::fs::read_to_string(&etag_path)
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty() && path.exists() && is_held(region, kind));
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
                    tracing::debug!("Parse pools ({region:?}, {kind:?}): unchanged");
                    EVERY
                }
                // Held as soon as it is read; then kept on disk.
                Ok(Fetch::New(bytes, tag)) => match take(region, kind, &bytes) {
                    Some((bosses, built)) => {
                        tracing::info!("Parse pools ({region:?}, {kind:?}): {bosses} bosses, built {built}");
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
                            tracing::debug!("Parse pools ({region:?}, {kind:?}): not kept on disk");
                        }
                        EVERY
                    }
                    None => {
                        tracing::debug!("Parse pools ({region:?}, {kind:?}): the file isn't readable; the copy held stays");
                        RETRY
                    }
                },
                Err(_) => {
                    tracing::debug!("Parse pools ({region:?}, {kind:?}): not fetched; the copy held stays");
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
        assert_eq!(Region::Korea.file(Kind::Overall), "ranks-v1-kr.json");
        assert_eq!(Region::Taiwan.file(Kind::Overall), "ranks-v1-tw.json");
        assert_eq!(Region::Global.file(Kind::ByCp), "ranks-v2.json");
        assert_eq!(Region::Korea.file(Kind::ByCp), "ranks-v2-kr.json");
        assert_eq!(Region::Taiwan.file(Kind::ByCp), "ranks-v2-tw.json");
    }

    /// Hand-built by-CP pools (till the site's own cases come): class 11's
    /// trend doubles DPS per doubling of CP up to 200k CP, then rises as CP
    /// does; class 12's is one point.
    const BY_CP: &[u8] = br#"{"v":2,"built_ms":7,"points":100,"min_ranked":5,"scale":1000,"reach":1.25,"pools":{
        "1:2":{
            "11":{"t":[[100000,100000],[200000,400000],[400000,800000]],"r":[-300,-200,-100,0,100,200,300]},
            "12":{"t":[[150000,120000]],"r":[-100,-50,0,50,100]},
            "13":{"t":[[200000,100000],[100000,200000]],"r":[1,2,3,4,5]},
            "14":{"t":[[100000,100000],[200000,90000]],"r":[1,2,3,4,5]},
            "15":{"t":[],"r":[1,2,3,4,5]}},
        "3:4":{"11":{"t":[[100000,100000]],"r":[1,2,3]}}}}"#;

    fn by_cp() -> CpRanks {
        CpRanks::parse(BY_CP).expect("the by-CP pools")
    }

    #[test]
    fn the_trend_is_linear_in_logs_between_its_points() {
        let r = by_cp();
        let p = r.pool(1, 2, 11).unwrap();
        // On the points, and halfway (in logs) between the first two.
        assert_eq!(r.residual(p, 100_000.0, 100_000.0), Some(0));
        assert_eq!(r.residual(p, 200_000.0, 400_000.0), Some(0));
        assert_eq!(r.residual(p, 100_000.0 * 2f64.sqrt(), 200_000.0), Some(0));
        assert_eq!(r.residual(p, 300_000.0, 600_000.0), Some(0));
        // 0.1 above in logs: 100 thousandths; under it, negative.
        assert_eq!(r.residual(p, 100_000.0 * 2f64.sqrt(), 200_000.0 * 0.1f64.exp()), Some(100));
        assert_eq!(r.residual(p, 200_000.0, 400_000.0 * (-0.25f64).exp()), Some(-250));
        // No CP or no DPS: none.
        assert_eq!(r.residual(p, 0.0, 1.0), None);
        assert_eq!(r.residual(p, 1.0, 0.0), None);
    }

    #[test]
    fn the_trend_extends_past_its_ends_up_to_its_reach() {
        let r = by_cp();
        let p = r.pool(1, 2, 11).unwrap();
        // Below the first point along the first segment (DPS as CP squared),
        // above the last along the last (DPS as CP).
        assert_eq!(r.residual(p, 90_000.0, 81_000.0), Some(0));
        assert_eq!(r.residual(p, 480_000.0, 960_000.0), Some(0));
        // Past the reach (1.25: 80k to 500k CP), the trend's value there.
        assert_eq!(r.residual(p, 80_000.0, 64_000.0), Some(0));
        assert_eq!(r.residual(p, 50_000.0, 64_000.0), Some(0), "clamped to 80k");
        assert_eq!(r.residual(p, 1_000_000.0, 1_000_000.0), Some(0), "clamped to 500k");
        assert_eq!(r.residual(p, 2_000_000.0, 1_000_000.0), Some(0));
    }

    #[test]
    fn a_one_point_trend_expects_the_same_dps_at_any_cp() {
        let r = by_cp();
        let p = r.pool(1, 2, 12).unwrap();
        for cp in [1_000.0, 150_000.0, 9_000_000.0] {
            assert_eq!(r.residual(p, cp, 120_000.0), Some(0));
            assert_eq!(r.residual(p, cp, 120_000.0 * 0.05f64.exp()), Some(50));
        }
        assert_eq!(r.parse_for(1, 2, 12, 300_000, 120_000.0 * 0.05f64.exp(), 1.0, 1.0, 1).unwrap().pct, Some(75));
    }

    #[test]
    fn a_parse_by_cp_ranks_the_distance_in_its_pool() {
        let r = by_cp();
        assert_eq!(r.built_ms, 7);
        // On the trend: the pool's middle; 100 above: 4 of 6 beaten.
        let on = r.parse_for(1, 2, 11, 141_421, 200_000.0, 1.0, 1.0, 1).unwrap();
        assert_eq!((on.pct, on.n, on.built_ms), (Some(50), 7, 7));
        assert_eq!(r.parse_for(1, 2, 11, 141_421, 200_000.0 * 0.1f64.exp(), 1.0, 1.0, 1).unwrap().pct, Some(67));
        // Far under: 0; far over: 100.
        assert_eq!(r.parse_for(1, 2, 11, 200_000, 1_000.0, 1.0, 1.0, 1).unwrap().pct, Some(0));
        assert_eq!(r.parse_for(1, 2, 11, 200_000, 9e9, 1.0, 1.0, 1).unwrap().pct, Some(100));
        // Under the damage share, as overall: a pool, not ranked.
        let low = r.parse_for(1, 2, 11, 141_421, 200_000.0, 4.0, 100.0, 6).unwrap();
        assert_eq!((low.pct, low.n), (None, 7));
        // A pool under five: nobody ranked in it.
        assert_eq!(r.parse_for(3, 4, 11, 100_000, 100_000.0, 1.0, 1.0, 1).unwrap().pct, None);
    }

    #[test]
    fn without_a_cp_or_a_pool_there_is_no_parse_by_cp() {
        let r = by_cp();
        // CP unknown: none (the meter shows the overall one, marked).
        assert_eq!(r.parse_for(1, 2, 11, 0, 200_000.0, 1.0, 1.0, 1), None);
        assert_eq!(r.parse_for(1, 2, 11, -5, 200_000.0, 1.0, 1.0, 1), None);
        // No pool for the class, the boss or the instance.
        assert_eq!(r.parse_for(1, 2, 16, 141_421, 200_000.0, 1.0, 1.0, 1), None);
        assert_eq!(r.parse_for(9, 2, 11, 141_421, 200_000.0, 1.0, 1.0, 1), None);
        assert_eq!(r.parse_for(1, 9, 11, 141_421, 200_000.0, 1.0, 1.0, 1), None);
        // Trends not as promised (CP falling, DPS falling, no points): left out.
        assert!(r.pool(1, 2, 13).is_none());
        assert!(r.pool(1, 2, 14).is_none());
        assert!(r.pool(1, 2, 15).is_none());
    }

    #[test]
    fn each_kind_refuses_the_others_file() {
        assert!(CpRanks::parse(include_bytes!("../tests/data/ranks-v1.sample.json")).is_none());
        assert!(Ranks::parse(BY_CP).is_none());
        assert!(CpRanks::parse(b"<html>").is_none());
        // Scale and reach left out: the site's.
        let bare = CpRanks::parse(br#"{"v":2,"pools":{"1:2":{"11":{"t":[[100,100],[200,200]],"r":[1,2,3,4,5]}}}}"#).unwrap();
        assert_eq!((bare.scale, bare.reach, bare.points, bare.min_ranked), (1000.0, 1.25, 100, 5));
    }

    fn killed_record() -> serde_json::Value {
        let skill = |actor: i32, dmg: i32| {
            serde_json::json!({"actorId": actor, "code": 11010000, "name": "", "time": 1, "dmg": dmg, "multiHitCount": 0,
                "multiHitDamage": 0, "crit": 0, "parry": 0, "back": 0, "perfect": 0, "double": 0,
                "isDot": false, "regen": 0, "job": "", "hitTimestamps": [], "specs": []})
        };
        serde_json::json!({
            "id": "auto_1_2", "bossName": "B", "targetId": 9, "startTimeMs": 0, "durationMs": 1000,
            "totalDamage": 400_000, "jobs": [], "mobCode": 1, "dungeonId": 2, "killed": true,
            "details": {"targetId": 9, "maxHp": 0, "totalTargetDamage": 400_000, "battleTime": 1000,
                        "startTime": 0, "pingHistory": [], "healSkills": [], "skills": [skill(7, 200_000), skill(8, 200_000)]},
            "actors": [
                {"actorId": 7, "nickname": "A", "jobId": 11, "combatPower": 141_421},
                {"actorId": 8, "nickname": "B", "jobId": 11, "parse": {"pct": 40, "n": 10, "builtMs": 1}}
            ]
        })
    }

    #[test]
    fn a_saved_fight_keeps_both_parses() {
        let mut record: crate::entity::fight_record::FightRecord = serde_json::from_value(killed_record()).unwrap();
        let overall = Ranks::parse(br#"{"v":1,"built_ms":3,"pools":{"1:2":{"11":[100000,200000,300000,400000,500000]}}}"#).unwrap();
        let cp = by_cp();
        stamp_record(&mut record, Some(&overall), Some(&cp), false);
        let (a, b) = (&record.actors[0], &record.actors[1]);
        assert_eq!(a.parse.and_then(|p| p.pct), Some(25));
        assert_eq!(a.parse_cp.and_then(|p| p.pct), Some(50));
        assert_eq!(b.parse.and_then(|p| p.pct), Some(25));
        assert_eq!(b.parse_cp, None, "no CP: none by CP");
        // History: today's into the _now fields, the saved ones untouched.
        stamp_record(&mut record, Some(&overall), None, true);
        let a = &record.actors[0];
        assert_eq!((a.parse_now.and_then(|p| p.pct), a.parse_cp_now), (Some(25), None));
        assert_eq!(a.parse_cp.and_then(|p| p.pct), Some(50));
    }

    #[test]
    fn a_fight_saved_before_by_cp_loads() {
        let record: crate::entity::fight_record::FightRecord = serde_json::from_value(killed_record()).unwrap();
        let b = &record.actors[1];
        assert_eq!(b.parse, Some(Parse { pct: Some(40), n: 10, built_ms: 1, fig: None }));
        assert_eq!((b.parse_cp, b.parse_cp_now), (None, None));
        // Nor written back for it.
        let saved = serde_json::to_value(&record).unwrap();
        assert!(saved["actors"][1].get("parseCp").is_none() && saved["actors"][1].get("parseCpNow").is_none());
    }

    /// The site's vectors (computed by its own code against the live file of
    /// built_ms 1796766413232), against the fixture trimmed from that file
    /// to the one boss they use: percentiles by residual and `percentile`
    /// (no damage share), and the tooltip's figures.
    #[test]
    fn the_sites_by_cp_vectors_come_out_the_same() {
        let r = CpRanks::parse(include_bytes!("../tests/data/ranks-v2.sample.json")).expect("the v2 sample");
        assert_eq!((r.built_ms, r.reach, r.scale), (1_796_766_413_232, 1.25, 1000.0));
        let cases: serde_json::Value = serde_json::from_str(include_str!("../tests/data/ranks-v2.vectors.json")).unwrap();
        assert_eq!(cases["built_ms"].as_i64(), Some(r.built_ms));
        let (mut pcts, mut figs) = (0, 0);
        for v in cases["vectors"].as_array().unwrap() {
            let (mob, dungeon) = v["pool"].as_str().unwrap().split_once(':').unwrap();
            let job: i32 = v["job"].as_str().unwrap().parse().unwrap();
            let pool = r.pool(mob.parse().unwrap(), dungeon.parse().unwrap(), job).expect("the vector's pool");
            let cp = v["cp"].as_i64().unwrap();
            if let Some(want) = v.get("figures") {
                let got = r.figures(pool, cp).expect("figures");
                let want = Figures {
                    cp: want["cp"].as_i64().unwrap(),
                    typ: want["typ"].as_i64().unwrap(),
                    p75: want["p75"].as_i64().unwrap(),
                    p90: want["p90"].as_i64().unwrap(),
                };
                assert_eq!(got, want, "{v}");
                figs += 1;
            } else {
                let res = r.residual(pool, cp as f64, v["dps"].as_f64().unwrap()).unwrap();
                let got = percentile(&pool.entry, res as f64, r.min_ranked, r.points);
                assert_eq!(got, v["pct"].as_i64().map(|p| p as i32), "{v}");
                pcts += 1;
            }
        }
        assert!(pcts > 0 && figs > 0, "{pcts} percentiles, {figs} figures");
        // A parse by CP carries them; overall never.
        let p = r.parse_for(2300104, 600001, 18, 73798, 31130.0, 1.0, 1.0, 1).unwrap();
        assert_eq!(p.fig.map(|f| (f.typ, f.p75, f.p90)), Some((32046, 38520, 41395)));
    }

    #[test]
    fn figures_need_a_ranked_pool() {
        let r = by_cp();
        // Under five values: none; on the trend, the middle value is 0.
        assert_eq!(r.figures(r.pool(3, 4, 11).unwrap(), 100_000), None);
        let f = r.figures(r.pool(1, 2, 11).unwrap(), 200_000).unwrap();
        assert_eq!((f.cp, f.typ), (200_000, 400_000));
        // p75 of 7 values: index round(4.5) = 4 (halves to even), 100 above.
        assert_eq!(f.p75, (400_000f64 * 0.1f64.exp()).round_ties_even() as i64);
        assert_eq!(f.p90, (400_000f64 * 0.2f64.exp()).round_ties_even() as i64);
        // A fight saved before figures: none, nor written.
        let old: Parse = serde_json::from_str(r#"{"pct":5,"n":9,"builtMs":1}"#).unwrap();
        assert_eq!(old.fig, None);
        assert!(serde_json::to_value(old).unwrap().get("fig").is_none());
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
