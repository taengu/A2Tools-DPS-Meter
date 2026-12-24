use std::collections::HashMap;

use parking_lot::RwLock;

/// Skill code to skill name lookup. Thread-safe and reloadable.
pub struct SkillLookup {
    skills: RwLock<HashMap<i32, String>>,
}

impl SkillLookup {
    pub fn new() -> Self {
        Self { skills: RwLock::new(HashMap::new()) }
    }

    pub fn load_from_json(&self, json_text: &str) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(json_text) {
            let mut skills = self.skills.write();
            skills.clear();
            for (key, value) in map {
                if let Ok(code) = key.parse::<i32>() {
                    skills.insert(code, value);
                }
            }
        }
    }

    pub fn get_skill_name(&self, code: i32) -> String {
        self.skills.read().get(&code).cloned().unwrap_or_default()
    }

    pub fn lookup_skill_name(&self, code: i32) -> String {
        let skills = self.skills.read();
        if let Some(name) = skills.get(&code) {
            return name.clone();
        }
        if (3_000_000..=3_099_999).contains(&code) {
            if let Some(name) = skills.get(&(code * 10 + 1)) {
                return name.clone();
            }
        }
        String::new()
    }

    pub fn contains(&self, code: i32) -> bool {
        self.skills.read().contains_key(&code)
    }
}

/// NPC/boss code to name lookup. Thread-safe and reloadable.
pub struct NpcLookup {
    npcs: RwLock<HashMap<i32, NpcInfo>>,
}

struct NpcInfo {
    name: String,
    is_boss: bool,
    /// A training dummy: a scarecrow, a punching bag, a test target.
    is_dummy: bool,
    /// The instance (dungeon and difficulty) this boss is fought in; 0 when
    /// the table does not say, as for field bosses and some instances.
    dungeon_id: i32,
}

/// English names of training dummies, for a table that does not flag them all
/// (`isDummy`). The rule a2tools.app uses too.
const DUMMY_NAMES: &[&str] = &["Training Scarecrow", "Punching Bag"];

impl NpcLookup {
    pub fn new() -> Self {
        Self { npcs: RwLock::new(HashMap::new()) }
    }

    pub fn load_from_json(&self, json_text: &str) {
        if let Ok(map) = serde_json::from_str::<HashMap<String, serde_json::Value>>(json_text) {
            let mut npcs = self.npcs.write();
            npcs.clear();
            for (key, value) in &map {
                let code = match key.parse::<i32>() {
                    Ok(c) => c,
                    Err(_) => continue,
                };
                if let Some(obj) = value.as_object() {
                    let name = obj.get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let is_boss = obj.get("isBoss")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let is_dummy = obj.get("isDummy").and_then(|v| v.as_bool()).unwrap_or(false)
                        || DUMMY_NAMES.iter().any(|d| name.contains(d));
                    let dungeon_id = obj.get("dungeonId").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                    npcs.insert(code, NpcInfo { name, is_boss, is_dummy, dungeon_id });
                } else if let Some(name) = value.as_str() {
                    let is_dummy = DUMMY_NAMES.iter().any(|d| name.contains(d));
                    npcs.insert(code, NpcInfo { name: name.to_string(), is_boss: false, is_dummy, dungeon_id: 0 });
                }
            }
        }
    }

    pub fn get_npc_name(&self, code: i32) -> String {
        self.npcs.read().get(&code).map(|n| n.name.clone()).unwrap_or_default()
    }

    pub fn is_boss(&self, code: i32) -> bool {
        self.npcs.read().get(&code).is_some_and(|n| n.is_boss)
    }

    /// Whether `code` is an NPC the table names that no player's skill
    /// spawns: a monster, a monster's summon, a townsperson. A spawn of one
    /// is no player's summon, whatever player its record names.
    pub fn is_no_players_summon(&self, code: i32) -> bool {
        !PLAYER_SUMMON_NPCS.is_empty() && self.npcs.read().contains_key(&code) && !PLAYER_SUMMON_NPCS.contains(&code)
    }

    /// The instance the table says boss `code` is fought in, if it says.
    pub fn dungeon_of(&self, code: i32) -> Option<i32> {
        self.npcs.read().get(&code).map(|n| n.dungeon_id).filter(|&d| d > 0)
    }

    /// Whether `code` is a training dummy. Fights against one are training,
    /// not boss fights: History marks them so and they are never uploaded.
    ///
    /// Taken from the NPC table, every language of which flags them
    /// (`isDummy`), plus the English names a2tools.app also goes by. A list
    /// kept by hand fell behind: it missed three scarecrows the table marks
    /// as bosses, so fights on them were saved, and uploaded, as boss fights.
    /// `TRAINING_DUMMY_CODES` still answers before a table has loaded.
    pub fn is_training_dummy(&self, code: i32) -> bool {
        TRAINING_DUMMY_CODES.contains(&code)
            || self.npcs.read().get(&code).is_some_and(|n| n.is_dummy)
    }
}

/// The NPCs a player's skill spawns (NpcData `RelationshipEntity` PC_Summon):
/// spirits, a Sorcerer's ground spells and the like.
static PLAYER_SUMMON_NPCS: std::sync::LazyLock<std::collections::HashSet<i32>> = std::sync::LazyLock::new(|| {
    #[derive(serde::Deserialize)]
    struct Table {
        npcs: Vec<i32>,
    }
    crate::data_files::table::<Table>("player_summon_npcs.json", include_str!("../../../src/data/player_summon_npcs.json"))
        .map(|t| t.npcs.into_iter().collect())
        .unwrap_or_default()
});

/// Whether `code` is an NPC a player's skill spawns (PC_Summon): a spirit,
/// a Sorcerer's ground spell, a Cleric's Divine Aura. Its spawn says which
/// classes are in the party, never which boss is being fought.
pub fn is_player_summon(code: i32) -> bool {
    PLAYER_SUMMON_NPCS.contains(&code)
}

/// Training scarecrows known before the NPC table flagged dummies, kept so a
/// lookup with no table loaded still recognises them.
const TRAINING_DUMMY_CODES: &[i32] = &[
    2300229, 2300919, 2310229, 2310919, 2320229, 2320919,
    2400032, 2400035, 2400392, 2500075, 2500076, 2701376,
    2090773, 2702605,
];

/// Load skill and NPC data for a specific language from a data directory.
pub fn load_language(
    skill_lookup: &SkillLookup,
    npc_lookup: &NpcLookup,
    data_dir: &std::path::Path,
    language: &str,
) {
    // Every locale shipped under src/data/i18n. Anything else falls back to
    // English rather than loading nothing, so an unknown setting degrades to
    // readable names instead of bare ids.
    let lang = match language {
        "de" | "en" | "es" | "fr" | "ja" | "ko" | "pt" | "ru" | "zh-Hans" | "zh-Hant" => language,
        _ => "en",
    };

    // Built into the app, else the data folder (crate::data_files).
    let read = |kind: &str, lang: &str| crate::data_files::read(Some(data_dir), &format!("i18n/{kind}/{lang}.json"));
    if let Some(text) = read("skills", lang).or_else(|| read("skills", "en")) {
        skill_lookup.load_from_json(&text);
        tracing::info!("Loaded skills ({})", lang);
    } else {
        tracing::warn!("No skill names found (built in or under {}): skills show as ids", data_dir.display());
    }
    if let Some(text) = read("npcs", lang).or_else(|| read("npcs", "en")) {
        npc_lookup.load_from_json(&text);
        tracing::info!("Loaded NPCs ({})", lang);
    } else {
        // Without them no monster counts as a boss: Boss mode stays empty.
        tracing::warn!("No NPC names found (built in or under {}): no bosses are known", data_dir.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three scarecrows the old hand-kept list missed (two of them flagged
    /// as bosses), recognised whatever language the table is in.
    #[test]
    fn every_language_table_knows_the_scarecrows() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data/i18n/npcs");
        for lang in ["en", "ko", "zh-Hans", "zh-Hant", "ja", "de", "fr", "es", "pt", "ru"] {
            let lookup = NpcLookup::new();
            lookup.load_from_json(&std::fs::read_to_string(dir.join(format!("{lang}.json"))).unwrap());
            for code in [2090773, 2400035, 2702605, 2300229, 2090458] {
                assert!(lookup.is_training_dummy(code), "{lang}: {code}");
            }
            // A real boss (Terminator Bargott) is not one.
            assert!(lookup.is_boss(2301208) && !lookup.is_training_dummy(2301208), "{lang}");
        }
    }

    #[test]
    fn monsters_summons_are_no_players_and_spirits_are() {
        let lookup = NpcLookup::new();
        assert!(!lookup.is_no_players_summon(2920063), "nothing known before a table loads");
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data/i18n/npcs");
        lookup.load_from_json(&std::fs::read_to_string(dir.join("zh-Hant.json")).unwrap());
        // Blazing Totem, Kromede's Desire, Gas Rock.
        for code in [2920063, 2920342, 2920091] {
            assert!(lookup.is_no_players_summon(code), "{code}");
        }
        // Wind and Fire Spirit, a Sorcerer's ground spell, and a code no table names.
        for code in [2920149, 2920112, 2920011, 1] {
            assert!(!lookup.is_no_players_summon(code), "{code}");
        }
    }

    #[test]
    fn dummies_by_flag_by_name_and_before_any_table() {
        let lookup = NpcLookup::new();
        assert!(lookup.is_training_dummy(2400035), "known before a table loads");
        assert!(!lookup.is_training_dummy(1));
        lookup.load_from_json(
            r#"{"1": {"name": "Punching Bag", "isBoss": false},
                "2": {"name": "Odd Target", "isBoss": true, "isDummy": true},
                "3": {"name": "Ancient Dragon", "isBoss": true}}"#,
        );
        assert!(lookup.is_training_dummy(1), "by name");
        assert!(lookup.is_training_dummy(2), "by flag");
        assert!(!lookup.is_training_dummy(3));
    }
}
