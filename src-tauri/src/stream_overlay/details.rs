//! A player's skill breakdown for the companion app's Details
//! (`/overlay/details?name=<shown name>`, or `?you=1`): what the meter's Details window shows for
//! the live fight, as numbers.
//!
//! Read the way Details reads it (`tauriBridge.js` `getBattleDetail`): the
//! skills on every target the meter shows together (`detail_target_ids`),
//! merged by skill. Hit timestamps and per-hit flags stay out: the app shows
//! totals, and they would make each answer many times larger.
//!
//! Only rows the overlay already shows can be asked for, by the name it shows,
//! and the answer carries no player id (the overlay never sends one).

use std::collections::HashMap;

use serde::Serialize;

use crate::entity::details_context::{DetailSkillEntry, TargetDetailsResponse};

/// One player's Details, as the app draws it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionDetails {
    /// Fight length, ms.
    pub battle_time_ms: i64,
    /// Damage everyone did to the targets, for each skill's share of it.
    pub target_damage: i64,
    pub skills: Vec<CompanionSkill>,
    pub heals: Vec<CompanionSkill>,
}

/// One skill's totals.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionSkill {
    /// The skill's code: the app names it from the meter's skill names.
    pub code: i32,
    /// The name the meter read from the game, for a code it has no name for.
    pub name: String,
    /// The class (Korean name), for the icon of a skill the table lacks.
    pub job: String,
    /// Damage (or healing) over time.
    pub dot: bool,
    pub dmg: i64,
    /// Hits (ticks, for a DoT).
    pub hits: i64,
    pub crit: i64,
    pub back: i64,
    pub perfect: i64,
    pub double: i64,
    pub parry: i64,
    pub multi_hits: i64,
    pub min: i64,
    pub max: i64,
}

impl CompanionSkill {
    fn from_entry(e: &DetailSkillEntry) -> Self {
        Self {
            code: e.code,
            name: e.name.clone(),
            job: e.job.clone(),
            dot: e.is_dot,
            dmg: i64::from(e.dmg),
            hits: i64::from(e.time),
            crit: i64::from(e.crit),
            back: i64::from(e.back),
            perfect: i64::from(e.perfect),
            double: i64::from(e.double),
            parry: i64::from(e.parry),
            multi_hits: i64::from(e.multi_hit_count),
            min: i64::from(e.min_dmg.max(0)),
            max: i64::from(e.max_dmg.max(0)),
        }
    }

    fn add(&mut self, e: &DetailSkillEntry) {
        self.dmg += i64::from(e.dmg);
        self.hits += i64::from(e.time);
        self.crit += i64::from(e.crit);
        self.back += i64::from(e.back);
        self.perfect += i64::from(e.perfect);
        self.double += i64::from(e.double);
        self.parry += i64::from(e.parry);
        self.multi_hits += i64::from(e.multi_hit_count);
        let min = i64::from(e.min_dmg);
        if min > 0 && (self.min == 0 || min < self.min) {
            self.min = min;
        }
        self.max = self.max.max(i64::from(e.max_dmg));
    }
}

/// Every target's answer for one actor, merged by skill, most damage first.
pub fn merge(actor: i32, battle_time_ms: i64, per_target: &[TargetDetailsResponse]) -> CompanionDetails {
    let merge_field = |pick: fn(&TargetDetailsResponse) -> &Vec<DetailSkillEntry>| {
        let mut by_skill: HashMap<(i32, bool), CompanionSkill> = HashMap::new();
        let mut order: Vec<(i32, bool)> = Vec::new();
        for response in per_target {
            for entry in pick(response).iter().filter(|e| e.actor_id == actor) {
                let key = (entry.code, entry.is_dot);
                match by_skill.get_mut(&key) {
                    Some(skill) => skill.add(entry),
                    None => {
                        by_skill.insert(key, CompanionSkill::from_entry(entry));
                        order.push(key);
                    }
                }
            }
        }
        let mut skills: Vec<CompanionSkill> = order.into_iter().filter_map(|k| by_skill.remove(&k)).collect();
        skills.retain(|s| s.dmg > 0 || s.hits > 0);
        skills.sort_by(|a, b| b.dmg.cmp(&a.dmg).then(a.code.cmp(&b.code)));
        skills
    };
    CompanionDetails {
        battle_time_ms: battle_time_ms.max(0),
        target_damage: per_target.iter().map(|r| r.total_target_damage.max(0)).sum(),
        skills: merge_field(|r| &r.skills),
        heals: merge_field(|r| &r.heal_skills),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(actor: i32, code: i32, dmg: i32, hits: i32, crit: i32, min: i32, max: i32) -> DetailSkillEntry {
        serde_json::from_value(serde_json::json!({
            "actorId": actor, "code": code, "name": format!("s{code}"), "time": hits, "dmg": dmg,
            "multiHitCount": 0, "multiHitDamage": 0, "minDmg": min, "maxDmg": max, "crit": crit,
            "parry": 0, "back": 1, "perfect": 0, "double": 0, "regen": 0, "job": "검성", "isDot": false
        }))
        .unwrap()
    }

    fn target(total: i64, skills: Vec<DetailSkillEntry>) -> TargetDetailsResponse {
        TargetDetailsResponse {
            target_id: 1,
            max_hp: 0,
            total_target_damage: total,
            battle_time: 0,
            start_time: 0,
            skills,
            ping_history: Vec::new(),
            heal_skills: Vec::new(),
            deaths: None,
        }
    }

    #[test]
    fn skills_on_several_targets_add_up_and_sort_by_damage() {
        let a = target(1000, vec![entry(7, 100, 300, 3, 1, 80, 120), entry(7, 200, 100, 1, 0, 100, 100), entry(8, 100, 999, 9, 9, 1, 999)]);
        let b = target(500, vec![entry(7, 100, 200, 2, 2, 60, 110), entry(7, 300, 500, 5, 0, 90, 110)]);
        let d = merge(7, 65_000, &[a, b]);
        assert_eq!(d.target_damage, 1500);
        assert_eq!(d.skills.iter().map(|s| s.code).collect::<Vec<_>>(), vec![100, 300, 200]);
        let first = &d.skills[0];
        assert_eq!((first.dmg, first.hits, first.crit, first.back), (500, 5, 3, 2));
        assert_eq!((first.min, first.max), (60, 120));
        assert!(d.heals.is_empty());
        assert!(!serde_json::to_string(&d).unwrap().contains("actor"), "no player id leaves the meter");
    }
}
