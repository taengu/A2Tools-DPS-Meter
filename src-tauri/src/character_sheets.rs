//! Each character's sheet as the meter last saw it: who they are, their stat
//! sheet and their Genus, kept in `character_sheets.json` so it is there
//! after a restart or on another character's login, with or without a
//! plugin. The game sends Genus only when its window opens, so this is
//! where a fight (and a plugin) gets it from the login on.
//!
//! Plugins with `events:stats` read them (`a2.characterSheets()`, the
//! `characterSheets` event), each with its character code: the sheet as
//! gzipped JSON in base64url after `A2TOOLS_CHAR_V1:`, for sites that
//! build on a character (aion2lab.dev), in the layout such sites already
//! read.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::capture::genus::{self, Genus};
use crate::combat::data_storage::DataStorage;

const FILE: &str = "character_sheets.json";
pub const CODE_PREFIX: &str = "A2TOOLS_CHAR_V1:";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sheet {
    pub name: String,
    pub server_id: u16,
    #[serde(default)]
    pub class: Option<String>,
    #[serde(default)]
    pub level: Option<u32>,
    #[serde(default)]
    pub combat_power: Option<i64>,
    #[serde(default)]
    pub gear_score: Option<i32>,
    /// By `EStat` id, as the stat records send them (percent stats in
    /// hundredths).
    #[serde(default)]
    pub stats: BTreeMap<u16, i32>,
    #[serde(default)]
    pub stats_at: Option<i64>,
    #[serde(default)]
    pub genus: Option<Genus>,
    #[serde(default)]
    pub genus_at: Option<i64>,
    /// When the character was last played (unix ms).
    pub seen_at: i64,
    /// The game's id for the character (the login record's), when read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character_id: Option<u64>,
    /// The whole sheet as the game last sent it (at login or a character
    /// switch), before the changes after it; `stats` has those too.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub base_stats: BTreeMap<u16, i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_stats_at: Option<i64>,
    /// The timed abnormals on the character when `stats` were last read:
    /// the stat records include what temporary buffs add while they last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buffs_at_stats: Vec<u32>,
}

#[derive(Default)]
struct Store {
    sheets: BTreeMap<String, Sheet>,
    seq: u64,
    dirty: bool,
    genus_seq: u64,
    stats_seq: u64,
    /// The character `seen_at` was last set for this run.
    seen: Option<String>,
}

static STORE: Mutex<Store> = Mutex::new(Store {
    sheets: BTreeMap::new(),
    seq: 0,
    dirty: false,
    genus_seq: 0,
    stats_seq: 0,
    seen: None,
});

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn path_in(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(FILE)
}

fn key(server_id: u16, name: &str) -> String {
    format!("{server_id}:{}", name.trim())
}

/// Read back what an earlier run kept.
pub fn load(path: &Path) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    match serde_json::from_str::<BTreeMap<String, Sheet>>(&text) {
        Ok(sheets) => {
            tracing::info!("character sheets: {} read back", sheets.len());
            let mut s = store();
            s.sheets = sheets;
            s.seq += 1;
        }
        Err(e) => tracing::warn!("character sheets: {path:?} unreadable: {e}"),
    }
}

/// Write them out when they changed (through a temporary file, so a crash
/// mid-write leaves the old file).
pub fn save(path: &Path) {
    let text = {
        let mut s = store();
        if !s.dirty {
            return;
        }
        s.dirty = false;
        match serde_json::to_string(&s.sheets) {
            Ok(t) => t,
            Err(_) => return,
        }
    };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path)).is_err() {
        tracing::warn!("character sheets: could not write {path:?}");
        store().dirty = true;
    }
}

/// Bring the playing character's sheet up to date from what the game sent,
/// and hand a kept Genus to `storage` when none was read this run.
pub fn refresh(storage: &DataStorage, now_ms: i64) {
    let profile = storage.local_profile();
    let Some(name) = profile.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { return };
    if profile.server_id == 0 {
        return;
    }
    let k = key(profile.server_id, name);
    let mut guard = store();
    let s = &mut *guard;
    let first_seen = s.seen.as_deref() != Some(&k);
    let sheet = s.sheets.entry(k.clone()).or_insert_with(|| Sheet {
        name: name.to_string(),
        server_id: profile.server_id,
        class: None,
        level: None,
        combat_power: None,
        gear_score: None,
        stats: BTreeMap::new(),
        stats_at: None,
        genus: None,
        genus_at: None,
        seen_at: now_ms,
        character_id: None,
        base_stats: BTreeMap::new(),
        base_stats_at: None,
        buffs_at_stats: Vec::new(),
    });
    let before = sheet.clone();
    if let Some(c) = profile.class {
        sheet.class = Some(format!("{c:?}"));
    }
    sheet.level = profile.level.or(sheet.level);
    sheet.combat_power = profile.combat_power.or(sheet.combat_power);
    sheet.gear_score = profile.gear_score.or(sheet.gear_score);
    if let Some(id) = storage.local_dbid() {
        sheet.character_id = Some(id);
    }
    if first_seen {
        sheet.seen_at = now_ms;
        s.seen = Some(k);
        if storage.own_genus().is_none()
            && let Some(g) = sheet.genus.clone()
        {
            storage.seed_genus(name, g);
        }
    }
    if let Some((seq, who, g)) = storage.genus_since(s.genus_seq) {
        s.genus_seq = seq;
        if who.trim() == name && sheet.genus.as_ref() != Some(&g) {
            sheet.genus = Some(g);
            sheet.genus_at = Some(now_ms);
        }
    }
    if let Some((seq, stats)) = storage.own_stats_since(s.stats_seq) {
        s.stats_seq = seq;
        let mine = stats.entity.map(i64::from).is_some() && stats.entity.map(i64::from) == storage.local_player_id();
        // A login sheet replaces the kept one; without it (the meter started
        // after login) the changes read update the kept sheet, whose other
        // stats stay as last seen.
        if mine && stats.whole && !stats.values.is_empty() {
            sheet.base_stats = stats.values.clone();
            sheet.base_stats_at = Some(now_ms);
        }
        let next = if stats.whole {
            stats.values
        } else {
            let mut kept = sheet.stats.clone();
            kept.extend(stats.values);
            kept
        };
        if mine && !next.is_empty() && sheet.stats != next {
            sheet.stats = next;
            sheet.stats_at = Some(now_ms);
            sheet.buffs_at_stats = storage.own_timed_abnormals();
        }
    }
    if *sheet != before {
        s.dirty = true;
        s.seq += 1;
    }
}

/// The sheets, when they changed since `seq`: the next `seq` with them.
pub fn since(seq: u64) -> Option<(u64, Vec<Sheet>)> {
    let s = store();
    (s.seq != seq).then(|| (s.seq, s.sheets.values().cloned().collect()))
}

pub fn all() -> Vec<Sheet> {
    store().sheets.values().cloned().collect()
}

// ---- the character code -------------------------------------------------

#[derive(Deserialize)]
struct StatName {
    key: String,
    name: String,
    percent: bool,
    divide: u32,
}

/// The game's stat names in English by `EStat` id
/// (`tools/game-data/stat_names.py`).
static STAT_NAMES: std::sync::LazyLock<BTreeMap<u16, StatName>> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../src/data/stat_names.json")).unwrap_or_default()
});

#[derive(Deserialize, Default)]
struct ServerTable {
    servers: BTreeMap<String, BTreeMap<String, String>>,
}

static SERVERS: std::sync::LazyLock<ServerTable> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../src/data/servers.json")).unwrap_or_default()
});

const GRADES: [&str; 7] = ["None", "Common", "Rare", "Legend", "Unique", "Epic", "Mythic"];

/// Abnormal (buff) names in English by id.
static ABNORMAL_NAMES: std::sync::LazyLock<BTreeMap<String, String>> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../src/data/i18n/abnormals/en.json")).unwrap_or_default()
});

/// A stat as the stat page shows it: its name, its value with its
/// decimals, and whether it is a percentage. Unknown ids keep the id.
///
/// `raw` is the integer the game sent, untouched; `value` = raw / 10^divide
/// (the game's own FullDivideNumber), with no other rounding.
fn stat(id: u16, value: i64) -> (String, serde_json::Value) {
    match STAT_NAMES.get(&id) {
        Some(s) => {
            let shown = value as f64 / 10f64.powi(s.divide as i32);
            (s.name.clone(), serde_json::json!({
                "value": shown, "percent": s.percent, "id": id, "key": s.key, "raw": value, "divide": s.divide,
            }))
        }
        None => (format!("Stat {id}"), serde_json::json!({ "value": value, "percent": false, "id": id, "raw": value, "divide": 0 })),
    }
}

/// A stat sheet by name (`stat`): stats the game doesn't name are left out.
fn stat_map(stats: &BTreeMap<u16, i32>) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    for (&id, &value) in stats {
        // Stats with no name in the game's text (BattleMoveSpeed 206,
        // CombatFlySpeed 551) are not on its stat page: left out, as other
        // meters' codes do.
        if !STAT_NAMES.contains_key(&id) {
            continue;
        }
        let (name, v) = stat(id, i64::from(value));
        // Two stats the game names alike keep their key apart.
        let name = if out.contains_key(&name) { format!("{name} ({})", STAT_NAMES.get(&id).map_or("", |s| s.key.as_str())) } else { name };
        out.insert(name, v);
    }
    out
}

/// One Genus line in full: its slot (0-based, as the game numbers them),
/// the stat by id, key and name, its raw value, grade by id and name, lock.
fn genus_line(l: &genus::Line) -> serde_json::Value {
    let (name, v) = stat(l.stat, l.value);
    serde_json::json!({
        "slot": l.slot,
        "empty": false,
        "stat": name,
        "statId": l.stat,
        "statKey": v.get("key").cloned().unwrap_or(serde_json::Value::Null),
        "raw": l.value,
        "value": v["value"],
        "percent": v["percent"],
        "divide": v["divide"],
        "grade": GRADES.get(usize::from(l.grade)).copied().unwrap_or("None"),
        "gradeId": l.grade,
        "locked": l.locked,
    })
}

/// Every Genus type the game has (`genus::NAMES`), read or not: its level,
/// experience and each preset's slots, every slot listed and an empty one
/// marked so (`empty: true`). A type the packet didn't carry has
/// `present: false` and nothing else.
fn genus_types(g: &Genus) -> Vec<serde_json::Value> {
    genus::NAMES
        .iter()
        .map(|&(id, name)| match g.insights.iter().find(|i| i.genus == id) {
            None => serde_json::json!({ "genusId": id, "genus": name, "present": false }),
            Some(i) => {
                let presets: Vec<_> = i
                    .presets
                    .iter()
                    .map(|p| {
                        let slots: Vec<_> = (0..p.slots)
                            .map(|slot| match p.lines.iter().find(|l| l.slot == slot) {
                                Some(l) => genus_line(l),
                                None => serde_json::json!({ "slot": slot, "empty": true }),
                            })
                            .collect();
                        serde_json::json!({ "id": p.id, "active": p.id == g.preset, "slotCount": p.slots, "slots": slots })
                    })
                    .collect();
                serde_json::json!({
                    "genusId": id, "genus": name, "present": true, "level": i.level, "exp": i.exp, "presets": presets,
                })
            }
        })
        .collect()
}

/// The server's region, as uploaded logs name it: Global's from the id's
/// second digit; Korea and Taiwan share theirs (10xx/20xx), so the time
/// zone tells.
fn region(server_id: u16) -> &'static str {
    match server_id / 100 % 10 {
        0 if chrono::Local::now().offset().local_minus_utc() == 9 * 3600 => "kr",
        0 => "tw",
        1 => "nae",
        2 => "naw",
        3 => "eu",
        4 => "sa",
        5 => "asia",
        _ => "",
    }
}

/// The sheet as JSON, in the layout sites reading character codes know.
pub fn code_json(sheet: &Sheet, now_ms: i64) -> serde_json::Value {
    let region = region(sheet.server_id);
    let server = SERVERS.servers.get(&sheet.server_id.to_string()).and_then(|n| n.get("en")).cloned();
    let stats = stat_map(&sheet.stats);
    let genus = sheet.genus.as_ref().map(|g| {
        let insights: Vec<_> = g
            .insights
            .iter()
            .map(|i| {
                let lines: Vec<_> = g
                    .active_lines(i)
                    .iter()
                    .map(genus_line)
                    .collect();
                serde_json::json!({
                    "genus": genus::name(i.genus).unwrap_or("?"),
                    "genusId": i.genus,
                    "level": i.level,
                    "exp": i.exp,
                    "lines": lines,
                })
            })
            .collect();
        serde_json::json!({ "preset": g.preset, "insights": insights, "types": genus_types(g) })
    });
    let buffs: Vec<_> = sheet
        .buffs_at_stats
        .iter()
        .map(|&id| serde_json::json!({ "id": id, "name": ABNORMAL_NAMES.get(&id.to_string()) }))
        .collect();
    let copied = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms).map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    serde_json::json!({
        "format": "a2tools-character",
        // 2 adds ids, raw values, every Genus type and slot, the login sheet
        // and the buffs in the stats; every field of 1 is kept as it was.
        "version": 2,
        "meter": env!("CARGO_PKG_VERSION"),
        "build": if matches!(region, "kr" | "tw") { region } else { "global" },
        "copiedAt": copied,
        "character": {
            "name": sheet.name,
            "class": sheet.class,
            "level": sheet.level,
            "gearScore": sheet.gear_score,
            "combatPower": sheet.combat_power,
            "server": server,
            "serverId": sheet.server_id,
            "region": region,
            // The game's own id for the character (u64, as a string), when read.
            "characterId": sheet.character_id.map(|id| id.to_string()),
        },
        // The stats as the game last sent them: raw values, no calculation
        // but the game's own divisor. They include what timed buffs add
        // while those last: `buffsInStats` names the ones on at `statsAt`.
        // A stat the game never sent is absent; a 0 it sent is a 0.
        "stats": stats,
        "statsAt": sheet.stats_at,
        "buffsInStats": buffs,
        // The whole sheet as sent at the last login or character switch
        // (buffs on then included), before any change after it; null when
        // the meter wasn't running at that login.
        "baseStats": (!sheet.base_stats.is_empty()).then(|| stat_map(&sheet.base_stats)),
        "baseStatsAt": sheet.base_stats_at,
        // null: the Genus window hasn't been opened while the meter ran.
        "genus": genus,
        "genusAt": sheet.genus_at,
    })
}

/// The character code: `A2TOOLS_CHAR_V1:` and the sheet's JSON, gzipped,
/// in base64url without padding.
pub fn code(sheet: &Sheet, now_ms: i64) -> String {
    let json = code_json(sheet, now_ms).to_string();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    let _ = gz.write_all(json.as_bytes());
    let bytes = gz.finish().unwrap_or_default();
    format!("{CODE_PREFIX}{}", base64url(&bytes))
}

fn base64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn game_class(english: &str) -> Option<&'static str> {
    use crate::entity::job_class::JobClass::*;
    [Gladiator, Templar, Ranger, Assassin, Sorcerer, Cleric, Elementalist, Chanter, Fighter]
        .into_iter()
        .find(|c| format!("{c:?}") == english)
        .map(|c| c.class_name())
}

/// A sheet for plugins: as kept, with its stats by name and its code.
pub fn for_plugin(sheet: &Sheet, now_ms: i64) -> serde_json::Value {
    let mut v = serde_json::to_value(sheet).unwrap_or_default();
    v["key"] = serde_json::json!(key(sheet.server_id, &sheet.name));
    // The class as the `character` event names it.
    v["className"] = serde_json::json!(sheet.class.as_deref().and_then(game_class));
    v["code"] = serde_json::json!(code(sheet, now_ms));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn sheet() -> Sheet {
        let g = genus::parse(include_bytes!("capture/genus_sample.bin")).unwrap();
        Sheet {
            name: "Tester".into(),
            server_id: 2303,
            class: Some("Chanter".into()),
            level: Some(45),
            combat_power: Some(119018),
            gear_score: Some(2458),
            stats: BTreeMap::from([(56, 74), (206, 100), (215, 650), (298, 623123), (385, -190)]),
            stats_at: Some(1),
            genus: Some(g),
            genus_at: Some(2),
            seen_at: 3,
            character_id: Some(0x08ff_0000_0012_3456),
            base_stats: BTreeMap::from([(56, 70), (215, 650), (298, 623123), (385, -190)]),
            base_stats_at: Some(0),
            buffs_at_stats: vec![1_000_101],
        }
    }

    fn unpack(code: &str) -> serde_json::Value {
        let b64 = code.strip_prefix(CODE_PREFIX).unwrap();
        let mut bits = Vec::new();
        let (mut acc, mut n) = (0u32, 0);
        for ch in b64.bytes() {
            let v = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_".iter().position(|&a| a == ch).unwrap() as u32;
            acc = acc << 6 | v;
            n += 6;
            if n >= 8 {
                n -= 8;
                bits.push((acc >> n & 0xff) as u8);
            }
        }
        let mut text = String::new();
        flate2::read::GzDecoder::new(&bits[..]).read_to_string(&mut text).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn a_code_carries_the_sheet_in_names_a_site_reads() {
        let v = unpack(&code(&sheet(), 1_795_782_712_975));
        assert_eq!(v["format"], "a2tools-character");
        assert_eq!(v["character"]["server"], "Triniel");
        assert_eq!(v["character"]["region"], "eu");
        // Version 1's fields are kept as they were.
        assert_eq!((v["stats"]["PvE Attack"]["value"].as_f64(), v["stats"]["PvE Attack"]["percent"].as_bool()), (Some(74.0), Some(false)));
        assert_eq!((v["stats"]["Cooldown Reduction"]["value"].as_f64(), v["stats"]["Cooldown Reduction"]["percent"].as_bool()), (Some(6.5), Some(true)));
        assert_eq!(v["stats"]["Cooldown"]["value"], -1.9);
        // Flight Power comes in hundredths; a stat the game doesn't name is left out.
        assert_eq!(v["stats"]["Flight Power"]["value"], 6231.23);
        assert!(v["stats"].as_object().unwrap().keys().all(|k| !k.starts_with("Stat ")));
        let cogni = &v["genus"]["insights"][0];
        assert_eq!((cogni["genus"].as_str(), cogni["level"].as_u64()), (Some("Cogni"), Some(7)));
        for (k, want) in [("stat", serde_json::json!("Cogni Block")), ("value", serde_json::json!(12.0)), ("percent", serde_json::json!(false)),
                          ("grade", serde_json::json!("Common")), ("locked", serde_json::json!(false))] {
            assert_eq!(cogni["lines"][1][k], want, "{k}");
        }
        assert_eq!(cogni["lines"][0]["grade"], "Legend");
        assert_eq!(cogni["lines"][0]["locked"], true);
        assert_eq!(v["genus"]["insights"].as_array().unwrap().len(), 5);
    }

    /// What version 2 adds for sites that calculate from it (aion2lab.dev's
    /// review, 2026-11-28): ids, raw values, every Genus type and slot, the
    /// character's id, the login sheet and the buffs the stats include.
    #[test]
    fn a_code_gives_ids_raw_values_every_genus_slot_and_the_buffs_in_its_stats() {
        let v = unpack(&code(&sheet(), 1_795_782_712_975));
        assert_eq!(v["version"], 2);
        assert_eq!(v["character"]["characterId"], (0x08ff_0000_0012_3456u64).to_string());
        // Raw and unrounded: Flight Power is 623123 hundredths.
        let fp = &v["stats"]["Flight Power"];
        assert_eq!((fp["raw"].as_i64(), fp["divide"].as_u64(), fp["value"].as_f64()), (Some(623123), Some(2), Some(6231.23)));
        assert_eq!((v["stats"]["PvE Attack"]["id"].as_u64(), v["stats"]["PvE Attack"]["key"].as_str()), (Some(56), Some("PvEAddDamage")));
        // The login sheet apart from the changes since, and the buffs on.
        assert_eq!(v["baseStats"]["PvE Attack"]["raw"], 70);
        assert_eq!(v["buffsInStats"][0]["id"], 1_000_101);
        // Every Genus type, the active preset's seven slots numbered from 0,
        // the empty one marked.
        let types = v["genus"]["types"].as_array().unwrap();
        assert_eq!(types.iter().map(|t| t["genusId"].as_u64().unwrap()).collect::<Vec<_>>(), [2, 3, 4, 5, 6]);
        let cogni = &types[0];
        assert_eq!((cogni["present"].as_bool(), cogni["level"].as_u64(), cogni["exp"].as_u64()), (Some(true), Some(7), Some(3350)));
        let active: Vec<_> = cogni["presets"].as_array().unwrap().iter().filter(|p| p["active"] == true).collect();
        assert_eq!(active.len(), 1);
        let slots = active[0]["slots"].as_array().unwrap();
        assert_eq!(slots.len(), 7);
        assert_eq!(slots.iter().map(|s| s["slot"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(slots[6], serde_json::json!({ "slot": 6, "empty": true }));
        let first = &slots[0];
        assert_eq!((first["statId"].as_u64(), first["raw"].as_i64(), first["gradeId"].as_u64(), first["locked"].as_bool()), (Some(56), Some(12), Some(3), Some(true)));
        // A sheet never given a Genus says so: null, not an empty one.
        let none = unpack(&code(&Sheet { genus: None, genus_at: None, ..sheet() }, 0));
        assert!(none["genus"].is_null());
    }

    #[test]
    fn base64url_matches_the_standard_alphabet_without_padding() {
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }
}
