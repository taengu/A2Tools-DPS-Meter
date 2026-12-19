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
use crate::capture::skills::{SkillLevel, Specialities};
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
    /// Every skill's level and the specialities chosen (`capture::skills`),
    /// as sent at the last login or map load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SkillLevel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub specialities: Vec<Specialities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_at: Option<i64>,
    /// The quick-slot bar as last read (`capture::quick_slots`): with
    /// `skills`, what a meter started mid-game gives Cooldowns' "Only
    /// skills on your skill bar" until the game sends them again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_bar: Vec<crate::capture::quick_slots::Slot>,
    /// The titles the character has and wears `(category, title)`, and its
    /// wings `(wing, enchant level)`, as their windows last listed them
    /// (`capture::titles_wings`): game ids, for the build code Roster makes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub titles: Option<Vec<i32>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub titles_worn: Vec<(u8, i32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub titles_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wings: Option<Vec<(i32, u8)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wings_at: Option<i64>,
    /// The closet's Collection Effect points `(category, points)`, as sent
    /// at the last login (`capture::titles_wings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closet: Option<Vec<(u8, i32)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closet_at: Option<i64>,
    /// The Pantheon pieces `(piece, display slot or 0)`, as at the last login
    /// and display change since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pantheon: Option<Vec<(u32, u8)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pantheon_at: Option<i64>,
}

#[derive(Default)]
struct Store {
    sheets: BTreeMap<String, Sheet>,
    seq: u64,
    dirty: bool,
    genus_seq: u64,
    stats_seq: u64,
    skills_seq: u64,
    titles_wings_seq: u64,
    /// Whether this run has assumed a character (`assume_last`).
    assumed: bool,
    /// The name kept skills were last given for before its server was
    /// known (`seed_by_name`).
    seeded_name: Option<String>,
    /// The character `seen_at` was last set for this run.
    seen: Option<String>,
}

static STORE: Mutex<Store> = Mutex::new(Store {
    sheets: BTreeMap::new(),
    seq: 0,
    dirty: false,
    genus_seq: 0,
    stats_seq: 0,
    skills_seq: 0,
    titles_wings_seq: 0,
    assumed: false,
    seeded_name: None,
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

/// A meter started mid-game: the game names the character playing only at
/// login or a map load, so until then the last one played is taken to be,
/// with their kept bar and skills (Cooldowns' "Only skills on your skill
/// bar" showed every ticked skill after a restart, 2026-12-19). Once a run.
fn assume_last(storage: &DataStorage) {
    let mut s = store();
    if s.assumed {
        return;
    }
    s.assumed = true;
    let Some(last) = s.sheets.values().filter(|sh| sh.server_id != 0).max_by_key(|sh| sh.seen_at) else { return };
    tracing::info!("character sheets: no character named yet, {} taken to be playing", last.name);
    storage.assume_character(&last.name, last.server_id, last.skill_bar.clone(), last.skills.clone());
}

/// A name known before its server (the last session's, set as the meter
/// starts): the kept bar and skills of the latest sheet with that name,
/// once a name. Without them the meter had a name but no bar, and Cooldowns
/// showed every ticked skill (2026-12-19).
fn seed_by_name(storage: &DataStorage, name: &str) {
    let mut s = store();
    if s.seeded_name.as_deref() == Some(name) {
        return;
    }
    s.seeded_name = Some(name.to_string());
    let Some(sheet) = s.sheets.values().filter(|sh| sh.name.trim() == name).max_by_key(|sh| sh.seen_at) else { return };
    storage.seed_skill_data(name, sheet.skill_bar.clone(), sheet.skills.clone());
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
    let Some(name) = profile.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
        assume_last(storage);
        return;
    };
    if profile.server_id == 0 {
        seed_by_name(storage, name);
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
        skills: Vec::new(),
        specialities: Vec::new(),
        skills_at: None,
        skill_bar: Vec::new(),
        titles: None,
        titles_worn: Vec::new(),
        titles_at: None,
        wings: None,
        wings_at: None,
        closet: None,
        closet_at: None,
        pantheon: None,
        pantheon_at: None,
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
        storage.seed_skill_data(name, sheet.skill_bar.clone(), sheet.skills.clone());
    }
    if let Some(bar) = storage.own_bar_slots()
        && !bar.is_empty()
        && sheet.skill_bar != bar
    {
        sheet.skill_bar = bar;
    }
    if let Some((seq, who, g)) = storage.genus_since(s.genus_seq) {
        s.genus_seq = seq;
        if who.trim() == name && sheet.genus.as_ref() != Some(&g) {
            sheet.genus = Some(g);
            sheet.genus_at = Some(now_ms);
        }
    }
    if let Some((seq, who, skills)) = storage.skills_since(s.skills_seq) {
        s.skills_seq = seq;
        let changed = (!skills.levels.is_empty() && sheet.skills != skills.levels)
            || (!skills.specialities.is_empty() && sheet.specialities != skills.specialities);
        if who.trim() == name && changed {
            if !skills.levels.is_empty() {
                sheet.skills = skills.levels;
            }
            if !skills.specialities.is_empty() {
                sheet.specialities = skills.specialities;
            }
            sheet.skills_at = Some(now_ms);
        }
    }
    if let Some((seq, who, tw)) = storage.titles_wings_since(s.titles_wings_seq) {
        s.titles_wings_seq = seq;
        if who.trim() == name {
            if tw.titles.is_some() && (sheet.titles != tw.titles || sheet.titles_worn != tw.titles_worn) {
                sheet.titles = tw.titles;
                sheet.titles_worn = tw.titles_worn;
                sheet.titles_at = Some(now_ms);
            }
            if tw.wings.is_some() && sheet.wings != tw.wings {
                sheet.wings = tw.wings;
                sheet.wings_at = Some(now_ms);
            }
            if tw.closet.is_some() && sheet.closet != tw.closet {
                sheet.closet = tw.closet;
                sheet.closet_at = Some(now_ms);
            }
            if tw.pantheon.is_some() && sheet.pantheon != tw.pantheon {
                sheet.pantheon = tw.pantheon;
                sheet.pantheon_at = Some(now_ms);
            }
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
    crate::data_files::table("stat_names.json", include_str!("../../src/data/stat_names.json")).unwrap_or_default()
});

#[derive(Deserialize, Default)]
struct ServerTable {
    servers: BTreeMap<String, BTreeMap<String, String>>,
}

static SERVERS: std::sync::LazyLock<ServerTable> = std::sync::LazyLock::new(|| {
    crate::data_files::table("servers.json", include_str!("../../src/data/servers.json")).unwrap_or_default()
});

const GRADES: [&str; 7] = ["None", "Common", "Rare", "Legend", "Unique", "Epic", "Mythic"];

/// Skill names in English by id.
static SKILL_NAMES: std::sync::LazyLock<BTreeMap<String, String>> = std::sync::LazyLock::new(|| {
    crate::data_files::table("i18n/skills/en.json", include_str!("../../src/data/i18n/skills/en.json")).unwrap_or_default()
});

/// Speciality texts in English by id (`tools/game-data/specialities.py`).
static SPECIALITY_TEXT: std::sync::LazyLock<BTreeMap<String, String>> = std::sync::LazyLock::new(|| {
    crate::data_files::table("i18n/specialities/en.json", include_str!("../../src/data/i18n/specialities/en.json")).unwrap_or_default()
});

/// Abnormal (buff) names in English by id.
static ABNORMAL_NAMES: std::sync::LazyLock<BTreeMap<String, String>> = std::sync::LazyLock::new(|| {
    crate::data_files::table("i18n/abnormals/en.json", include_str!("../../src/data/i18n/abnormals/en.json")).unwrap_or_default()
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

/// Each skill of the class (actives, passives and stigmas; the base id,
/// not its speciality forms) with its level and the specialities chosen,
/// in slot order, by id.
fn skills_json(sheet: &Sheet) -> Vec<serde_json::Value> {
    let mut levels: Vec<_> = sheet
        .skills
        .iter()
        .filter(|l| l.skill >= 10_000_000 && l.skill % 10_000 == 0 && SKILL_NAMES.contains_key(&l.skill.to_string()))
        .collect();
    levels.sort_by_key(|l| l.skill);
    levels.dedup_by_key(|l| l.skill);
    levels
        .into_iter()
        .map(|l| {
            let chosen = sheet.specialities.iter().find(|s| s.skill == l.skill);
            let mut picked: Vec<_> = chosen.map(|s| s.chosen.clone()).unwrap_or_default();
            picked.sort_by_key(|&(slot, _)| slot);
            let specialities: Vec<_> = picked
                .iter()
                .map(|&(slot, id)| serde_json::json!({ "slot": slot, "id": id, "text": SPECIALITY_TEXT.get(&id.to_string()) }))
                .collect();
            serde_json::json!({
                "id": l.skill,
                "name": SKILL_NAMES.get(&l.skill.to_string()),
                "level": l.level,
                "baseLevel": l.base_level,
                "slots": chosen.map(|s| s.slots),
                "specialities": specialities,
            })
        })
        .collect()
}

/// Stats worked out from the sheet as the game's stat page totals them:
/// (base + Bonus) x (1 + increase %), the regens with Natural Regen added,
/// Cooldown less Cooldown Reduction, Attack with the mean of Min and Max
/// Attack added. Each is given when its own stat or a part of it is on the
/// sheet.
fn calculated_stats(stats: &serde_json::Map<String, serde_json::Value>) -> serde_json::Map<String, serde_json::Value> {
    let get = |n: &str| stats.get(n).and_then(|v| v["value"].as_f64());
    let has = |ns: &[&str]| ns.iter().any(|n| !n.is_empty() && get(n).is_some());
    let v = |n: &str| get(n).unwrap_or(0.0);
    let mut out = serde_json::Map::new();
    let mut put = |name: &str, value: f64, percent: bool| {
        // Rounded past float noise only: the game's values carry 2
        // decimals, a product of two of them 4.
        let value = (value * 1e6).round() / 1e6;
        out.insert(name.to_string(), serde_json::json!({ "value": value, "percent": percent }));
    };
    let scaled = [
        ("Accuracy", "Accuracy Bonus", "Accuracy increase"),
        ("Block", "", "Block increase"),
        ("Critical Hit", "", "Critical Hit increase"),
        ("Critical Hit Resist", "", "Critical Hit Resist increase"),
        ("Defense", "Defense Bonus", "Defense increase"),
        ("Evasion", "Evasion Bonus", "Evasion increase"),
        ("HP", "", "HP increase"),
        ("MP", "", "MP increase"),
        ("PvP Block", "", "Block increase"),
    ];
    for (base, bonus, increase) in scaled {
        if has(&[base, bonus]) {
            put(base, (v(base) + v(bonus)) * (1.0 + v(increase) / 100.0), false);
        }
    }
    for (regen, natural) in [
        ("Combat Natural HP Regen", "Natural HP Regen"),
        ("Combat Natural MP Regen", "Natural MP Regen"),
        ("Out-of-Combat Natural HP Regen", "Natural HP Regen"),
        ("Out-of-Combat Natural MP Regen", "Natural MP Regen"),
    ] {
        if has(&[regen, natural]) {
            put(regen, v(regen) + v(natural), false);
        }
    }
    if has(&["Cooldown", "Cooldown Reduction"]) {
        put("Cooldown", v("Cooldown") - v("Cooldown Reduction"), true);
    }
    if has(&["Attack", "Attack Bonus", "Max Attack", "Min Attack"]) {
        let base = v("Attack") + v("Attack Bonus") + (v("Max Attack") + v("Min Attack")) / 2.0;
        put("Attack", base * (1.0 + v("Attack increase") / 100.0), false);
    }
    out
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

/// Collection Effect points by category name.
fn closet_json(points: &[(u8, i32)]) -> serde_json::Map<String, serde_json::Value> {
    points
        .iter()
        .filter_map(|&(c, p)| crate::capture::titles_wings::closet_category(c).map(|name| (name.to_string(), serde_json::json!(p))))
        .collect()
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
                let mut lines = g.active_lines(i);
                lines.sort_by_key(|l| l.slot);
                let lines: Vec<_> = lines.iter().map(genus_line).collect();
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
        // 2 adds ids, raw values, every Genus type and slot, the login sheet,
        // the buffs in the stats, worked-out stats and the skills; every
        // field of 1 is kept as it was.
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
        // The game sends only the stats the character has: one absent is 0
        // on its stat page (a 0 it sent after a change is kept as 0).
        "calculatedStats": calculated_stats(&stats),
        "stats": stats,
        "statsAt": sheet.stats_at,
        "buffsInStats": buffs.clone(),
        // The timed buffs on when the stats were read (as buffsInStats).
        "buffs": buffs,
        // Every skill with its level (base + bonuses) and the specialities
        // chosen; empty until a login or map load was read.
        "skills": skills_json(sheet),
        "skillsAt": sheet.skills_at,
        // The closet's Collection Effect points by category (Helmet,
        // Shoulder, ... Mace, Earring, Necklace), as at the last login;
        // null until one was read.
        "closetPoints": sheet.closet.as_deref().map(closet_json),
        "closetAt": sheet.closet_at,
        // The Pantheon pieces had, by the game's id (artworks 1-205, statues
        // from 1000, large pieces from 5000), each with the display slot it
        // is in (null: not displayed); null until a login was read.
        "pantheon": sheet.pantheon.as_ref().map(|pieces| {
            pieces.iter().map(|&(id, slot)| serde_json::json!({ "id": id, "slot": (slot != 0).then_some(slot) })).collect::<Vec<_>>()
        }),
        "pantheonAt": sheet.pantheon_at,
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

/// The build code aion2maps.com's Build Analyzer loads (`A2P1.`, its
/// companion app's "Copy build code"): titles, wings, pets, Genus and combat
/// power, from what the sheet has. A JSON object (`v` 1; `t` title ids, `w`
/// `[wing, enchant]`, `p` `{pet: level}`, `g` `{board: {l: Insight level, s:
/// [[slot 1-based, EStat, raw value]]}}` with the preset in use, `c` the
/// closet's Collection Effect points `{category name: points}`, `k` `[combat
/// power, unix s]`), zlib, base64url without padding. A part not seen yet is
/// left out; `None` with none at all. The format as its app writes it
/// (2026-12-18): no checksum or signature, only `v`.
pub fn planner_code(sheet: &Sheet, now_ms: i64) -> Option<String> {
    use serde_json::{json, Map, Value};
    let mut m = Map::new();
    m.insert("v".into(), json!(1));
    if let Some(titles) = &sheet.titles {
        let mut t = titles.clone();
        t.sort_unstable();
        t.dedup();
        m.insert("t".into(), json!(t));
    }
    if let Some(wings) = &sheet.wings {
        let mut w = wings.clone();
        w.sort_unstable();
        w.dedup_by_key(|x| x.0);
        m.insert("w".into(), Value::Array(w.into_iter().map(|(id, lv)| json!([id, lv])).collect()));
    }
    // The closet's Collection Effect points by category name (`c`).
    if let Some(points) = &sheet.closet {
        m.insert("c".into(), Value::Object(closet_json(points)));
    }
    if let Some(g) = &sheet.genus {
        if !g.pets.is_empty() {
            let mut pets = g.pets.clone();
            pets.sort_unstable();
            let p: Map<String, Value> = pets.into_iter().map(|(id, lv)| (id.to_string(), json!(lv))).collect();
            m.insert("p".into(), Value::Object(p));
        }
        let mut boards = Map::new();
        for i in &g.insights {
            let Some(board) = genus::name(i.genus) else { continue };
            let slots: Vec<Value> = i
                .presets
                .iter()
                .find(|p| p.id == g.preset)
                .map(|p| p.lines.iter().map(|l| json!([u32::from(l.slot) + 1, l.stat, l.value])).collect())
                .unwrap_or_default();
            boards.insert(board.into(), json!({ "l": i.level, "s": slots }));
        }
        if !boards.is_empty() {
            m.insert("g".into(), Value::Object(boards));
        }
    }
    if m.len() == 1 {
        return None;
    }
    if let Some(cp) = sheet.combat_power {
        m.insert("k".into(), json!([cp, now_ms / 1000]));
    }
    let json = Value::Object(m).to_string();
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(json.as_bytes()).ok()?;
    Some(format!("A2P1.{}", base64url(&z.finish().ok()?)))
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
    // aion2maps.com's Build Analyzer's (Roster's "Copy build code").
    v["plannerCode"] = serde_json::json!(planner_code(sheet, now_ms));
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
            skills: crate::capture::skills::parse_levels(include_bytes!("capture/skill_levels_sample.bin")).unwrap(),
            specialities: crate::capture::skills::parse_specialities(include_bytes!("capture/skill_specialities_sample.bin")).unwrap(),
            skills_at: Some(4),
            skill_bar: Vec::new(),
            titles: None,
            titles_worn: Vec::new(),
            titles_at: None,
            wings: None,
            wings_at: None,
            closet: None,
            closet_at: None,
            pantheon: None,
            pantheon_at: None,
        }
    }

    /// The build code as aion2maps.com's companion writes it: what the
    /// sheet has, zlib'd JSON after `A2P1.`; nothing without any of it.
    #[test]
    fn the_planner_code_reads_back() {
        use std::io::Read;
        let mut s = sheet();
        s.titles = Some(vec![1002, 1001, 1002]);
        s.wings = Some(vec![(30002, 0), (30001, 3)]);
        let code = planner_code(&s, 1_766_012_345_000).unwrap();
        let b64 = code.strip_prefix("A2P1.").unwrap();
        assert!(!b64.contains('=') && !b64.contains('+') && !b64.contains('/'));
        let bytes = unbase64url(b64);
        let mut json = String::new();
        flate2::read::ZlibDecoder::new(&bytes[..]).read_to_string(&mut json).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["t"], serde_json::json!([1001, 1002]));
        assert_eq!(v["w"], serde_json::json!([[30001, 3], [30002, 0]]));
        assert_eq!(v["k"], serde_json::json!([119018, 1_766_012_345]));
        let g = s.genus.as_ref().unwrap();
        let board = genus::name(g.insights[0].genus).unwrap();
        assert_eq!(v["g"][board]["l"], g.insights[0].level);
        assert!(v["g"][board]["s"].as_array().unwrap().iter().all(|l| l[0].as_u64().unwrap() >= 1));
        let none = Sheet { genus: None, titles: None, wings: None, ..sheet() };
        assert_eq!(planner_code(&none, 0), None, "combat power alone is no code");
    }

    fn unbase64url(s: &str) -> Vec<u8> {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let vals: Vec<u32> = s.bytes().map(|c| A.iter().position(|&a| a == c).unwrap() as u32).collect();
        let mut out = Vec::new();
        for c in vals.chunks(4) {
            let n = c.iter().enumerate().fold(0u32, |n, (i, &v)| n | (v << (18 - 6 * i)));
            for i in 0..c.len() - 1 {
                out.push((n >> (16 - 8 * i)) as u8);
            }
        }
        out
    }

    /// The rest of aion2lab.dev's review (2026-11-28): worked-out stats,
    /// the skills with levels and specialities, the buffs, Genus by slot.
    #[test]
    fn a_code_gives_calculated_stats_skills_and_buffs() {
        // A reference sheet's Defense, HP and Attack as the stat page totals them.
        let stats = BTreeMap::from([
            (307, 11207),
            (52, 2260),
            (426, 510),
            (193, 20483),
            (196, 4386),
            (385, -190),
            (215, 650),
            (317, 2313),
            (19, 370),
            (31, 772),
            (33, 575),
            (425, 2933),
        ]);
        let v = unpack(&code(&Sheet { stats, ..sheet() }, 0));
        let calc = &v["calculatedStats"];
        assert_eq!(calc["Defense"]["value"].as_f64(), Some(14153.817));
        assert_eq!(calc["HP"]["value"].as_f64(), Some(29466.8438));
        assert_eq!((calc["Cooldown"]["value"].as_f64(), calc["Cooldown"]["percent"].as_bool()), (Some(-8.4), Some(true)));
        // (2313 + 370 + (772 + 575) / 2) x 1.2933, unrounded.
        assert_eq!(calc["Attack"]["value"].as_f64(), Some(4340.96145));

        let skills = v["skills"].as_array().unwrap();
        assert!(skills.windows(2).all(|w| w[0]["id"].as_u64() < w[1]["id"].as_u64()), "by id, once each");
        assert!(skills.iter().all(|s| s["id"].as_u64().unwrap() % 10_000 == 0));
        let er = skills.iter().find(|s| s["id"] == 17_010_000).unwrap();
        assert_eq!((er["name"].as_str(), er["level"].as_u64(), er["baseLevel"].as_u64()), (Some("Earth's Retribution"), Some(13), Some(10)));
        let picked: Vec<_> = er["specialities"].as_array().unwrap().iter().map(|p| (p["slot"].as_u64().unwrap(), p["id"].as_u64().unwrap())).collect();
        assert_eq!(picked, [(1, 17_010_030), (2, 17_010_040)]);
        assert!(er["specialities"][0]["text"].as_str().is_some_and(|t| !t.is_empty() && !t.contains('{')));
        // Passives (no specialities) and stigmas (four) are listed too.
        let veil = skills.iter().find(|s| s["id"] == 17_750_000).unwrap();
        assert_eq!((veil["level"].as_u64(), veil["specialities"].as_array().unwrap().len()), (Some(12), 0));
        assert_eq!(skills.iter().find(|s| s["id"] == 17_400_000).unwrap()["specialities"].as_array().unwrap().len(), 4);

        assert_eq!(v["buffs"], v["buffsInStats"]);
        for i in v["genus"]["insights"].as_array().unwrap() {
            let slots: Vec<_> = i["lines"].as_array().unwrap().iter().map(|l| l["slot"].as_u64().unwrap()).collect();
            assert!(slots.windows(2).all(|w| w[0] < w[1]), "slot order");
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
