use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::combat::data_storage::{DataStorage, TargetCombatData, OTHERS_ROW_ID, PARTY_ROW_ID_BASE};
use crate::combat::ping_tracker::PingTracker;
use crate::entity::details_context::*;
use crate::entity::dps_data::DpsData;
use crate::entity::fight_record::FightRecord;
use crate::entity::job_class::JobClass;
use crate::entity::personal_data::PersonalData;
use crate::entity::summon_resolver;
use crate::i18n::lookup::{NpcLookup, SkillLookup};

/// A death this long after a fight's last hit still belongs to it: in a
/// wipe the last of the party can fall after the boss's last damage.
const DEATH_GRACE_MS: i64 = 5_000;

/// The local player's ids (theirs and their summons'), the party's names,
/// and what resolves an actor to a name: what `DpsCalculator::fight_is_ours`
/// holds a fight's actors to.
struct OurSide {
    local: Option<HashSet<i32>>,
    party: HashSet<String>,
    nicknames: HashMap<i32, String>,
    summons: HashMap<i32, i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetSelectionMode {
    BossTargets,
    MostDamage,
    MostRecent,
    LastHitByMe,
    AllTargets,
    TrainTargets,
}

impl TargetSelectionMode {
    pub fn from_id(id: &str) -> Self {
        match id {
            "bossTargets" => Self::BossTargets,
            "mostDamage" => Self::MostDamage,
            "mostRecent" => Self::MostRecent,
            "lastHitByMe" => Self::LastHitByMe,
            "allTargets" => Self::AllTargets,
            "trainTargets" => Self::TrainTargets,
            _ => Self::LastHitByMe,
        }
    }

    pub fn id(&self) -> &'static str {
        match self {
            Self::BossTargets => "bossTargets",
            Self::MostDamage => "mostDamage",
            Self::MostRecent => "mostRecent",
            Self::LastHitByMe => "lastHitByMe",
            Self::AllTargets => "allTargets",
            Self::TrainTargets => "trainTargets",
        }
    }
}

/// The HP baseline and last sampled aggregate of one field-boss fight.
/// Sampling advances only with that target's hits: a late name or another
/// target's hit must not add later HP loss to an already ended duration.
struct WorldBossObservation {
    first_hit: i64,
    last_hit: i64,
    tracked_damage: i64,
    start_hp: i64,
    damage: i64,
}

pub struct DpsCalculator {
    data_storage: Arc<DataStorage>,
    skill_lookup: Arc<SkillLookup>,
    npc_lookup: Arc<NpcLookup>,
    ping_tracker: Arc<PingTracker>,
    current_target: i32,
    last_dps_snapshot: Option<DpsData>,
    last_damage_gen: i64,
    /// `DataStorage::names_generation` at the last computed snapshot: a name
    /// that arrives after the last hit must still reach the meter.
    last_names_gen: u64,
    /// `DataStorage::party_placeholders_wanted` at the last computed snapshot:
    /// the party rows go when it turns false, ten minutes after the roster.
    last_party_rows: bool,
    /// Retain the HP baseline when switching targets, and the matching
    /// aggregate for History. Bounded and cleared with combat data.
    world_boss_observations: HashMap<i32, WorldBossObservation>,
    target_selection_mode: TargetSelectionMode,
    last_known_local_id: Option<i64>,
    all_targets_window_ms: i64,
    nickname_job_cache: HashMap<String, String>,
    /// Boss targets saved as ended, with the time of their last hit then. A
    /// target hit again after that is saved again, so a fight with a long
    /// pause keeps its second half.
    saved_boss_targets: HashMap<i32, i64>,
    /// Count every boss fight as ours (`set_every_fight`).
    every_fight: bool,
}

impl DpsCalculator {
    pub fn new(
        data_storage: Arc<DataStorage>,
        skill_lookup: Arc<SkillLookup>,
        npc_lookup: Arc<NpcLookup>,
        ping_tracker: Arc<PingTracker>,
    ) -> Self {
        Self {
            data_storage,
            skill_lookup,
            npc_lookup,
            ping_tracker,
            current_target: 0,
            last_dps_snapshot: None,
            last_damage_gen: -1,
            last_names_gen: 0,
            last_party_rows: false,
            world_boss_observations: HashMap::new(),
            target_selection_mode: TargetSelectionMode::BossTargets,
            last_known_local_id: None,
            all_targets_window_ms: 120_000,
            nickname_job_cache: HashMap::new(),
            saved_boss_targets: HashMap::new(),
            every_fight: false,
        }
    }

    /// Snapshot every boss fight, whoever fought it, skipping `is_our_fight`.
    /// For checking tools that replay a capture to hold another reading of
    /// it (a slice, another meter's slice) to the same fights: an open-world
    /// boss fought by others is a fight to compare all the same. The meter
    /// itself never sets this.
    pub fn set_every_fight(&mut self, on: bool) {
        self.every_fight = on;
    }

    pub fn set_target_selection_mode(&mut self, id: &str) {
        let mode = TargetSelectionMode::from_id(id);
        if mode != self.target_selection_mode {
            // Recompute on the next update even without new damage: the
            // cached result still names the old mode and its target, so the
            // meter went on as if nothing had changed until someone hit
            // something.
            self.last_damage_gen = -1;
        }
        self.target_selection_mode = mode;
        self.data_storage.set_train_mode(mode == TargetSelectionMode::TrainTargets);
    }

    pub fn set_all_targets_window_ms(&mut self, ms: i64) {
        let ms = ms.clamp(10_000, 900_000);
        if ms != self.all_targets_window_ms {
            self.last_damage_gen = -1;
        }
        self.all_targets_window_ms = ms;
    }

    pub fn mark_all_targets_saved(&mut self) {
        let combat = self.data_storage.get_combat_snapshot_light();
        for (&tid, td) in &combat {
            self.saved_boss_targets.insert(tid, td.last_damage_time);
        }
    }

    pub fn restart_target_selection(&mut self, clear_damage: bool) {
        self.current_target = 0;
        self.last_dps_snapshot = None;
        self.saved_boss_targets.clear();
        self.last_damage_gen = -1;
        if clear_damage {
            self.world_boss_observations.clear();
            self.data_storage.flush();
        }
        self.data_storage.set_current_target(0);
    }

    pub fn get_dps(&mut self) -> DpsData {
        // A zone change flushed combat data; drop our cached snapshot and saved-target
        // state so the meter resets this cycle instead of returning the stale snapshot.
        if self.data_storage.take_combat_reset_requested() {
            self.last_dps_snapshot = None;
            self.world_boss_observations.clear();
            self.saved_boss_targets.clear();
            self.last_damage_gen = -1;
            self.current_target = 0;
            self.data_storage.set_current_target(0);
        }

        let current_local_id = self.data_storage.local_player_id();
        if current_local_id != self.last_known_local_id {
            // The local player can churn entity ids several times per fight, so
            // this fires repeatedly. Only invalidate the snapshot so the "you"
            // highlight follows the new id — do NOT restart target selection,
            // which would drop the current target/segment on every change.
            self.last_known_local_id = current_local_id;
            self.last_damage_gen = -1;
        }

        // If no new damage since last cycle, return cached result
        // ...nor a name bound since. History saves a fight again after it ends
        // and so picked up a name that arrived late; the meter kept the
        // `#id` until someone hit something.
        let current_gen = self.data_storage.damage_generation();
        let names_gen = self.data_storage.names_generation();
        let party_rows = self.data_storage.party_placeholders_wanted();
        if current_gen == self.last_damage_gen
            && names_gen == self.last_names_gen
            && party_rows == self.last_party_rows
            && self.last_dps_snapshot.is_some()
        {
            let mut snap = self.last_dps_snapshot.as_ref().unwrap().clone();
            self.finalize_rows(&mut snap);
            return snap;
        }
        self.last_damage_gen = current_gen;
        self.last_names_gen = names_gen;
        self.last_party_rows = party_rows;

        // Every target's totals to pick from, then the picked ones in full
        // (skills, without per-hit timestamps). Copying every target in full
        // took 400 ms a tick at 2,000 targets (an evening in the Abyss), with
        // the parser waiting on the lock all that time (Hirai, SV46X3).
        let mut combat_data = self.data_storage.get_combat_summary();
        let nickname_data = self.data_storage.get_nicknames();
        let summon_data = self.data_storage.get_summon_data();

        let mut dps_data = DpsData::new();
        dps_data.local_player_id = current_local_id;
        dps_data.dungeon_id = self.data_storage.current_dungeon_id();

        // Decide target
        let (target_ids, target_name, tracking_id) = self.decide_target(&combat_data, &summon_data);
        combat_data.extend(self.data_storage.get_combat_light_for(target_ids.iter().chain(std::iter::once(&tracking_id))));
        dps_data.target_name = target_name;
        dps_data.target_mode = self.target_selection_mode.id().to_string();
        self.current_target = tracking_id;
        dps_data.target_id = self.current_target;
        dps_data.detail_target_ids = target_ids.iter().copied().collect();
        dps_data.detail_target_ids.sort_unstable();
        self.data_storage.set_current_target(self.current_target);

        // Boss HP bar source: spawn-time max HP of the single boss target. Only
        // meaningful for a single target (multi-target HP can't be summed sanely),
        // so leave it 0 otherwise and let the frontend hide the bar.
        let target_max_hp = if self.current_target != 0 {
            self.data_storage.get_mob_hp(self.current_target).unwrap_or(0) as i64
        } else {
            0
        };
        dps_data.target_max_hp = target_max_hp;

        // Real current HP from the live feed (-1 if none seen). Preferred over the
        // derived max-minus-damage bar when available.
        let target_current_hp = if self.current_target != 0 {
            self.data_storage
                .get_mob_current_hp(self.current_target)
                .map(|h| h as i64)
                .unwrap_or(-1)
        } else {
            -1
        };
        dps_data.target_current_hp = target_current_hp;
        let target_stagger_pct = if self.current_target != 0 {
            self.data_storage.stagger_pct(self.current_target).unwrap_or(-1.0)
        } else {
            -1.0
        };
        dps_data.target_stagger_pct = target_stagger_pct;
        let target_is_boss = self.current_target != 0
            && self.data_storage.mob_code(self.current_target).is_some_and(|code| {
                self.npc_lookup.is_boss(code) && !self.npc_lookup.is_training_dummy(code)
            });
        dps_data.target_is_boss = target_is_boss;
        let train_limit_reached = self.data_storage.train_limit_reached();
        dps_data.train_limit_reached = train_limit_reached;
        let target_mob_code = if self.current_target != 0 {
            self.data_storage.mob_code(self.current_target).unwrap_or(0)
        } else {
            0
        };
        dps_data.target_mob_code = target_mob_code;

        // Collect actors from selected targets
        let mut combined_actors: HashMap<i32, i64> = HashMap::new();
        let mut combined_jobs: HashMap<i32, Option<JobClass>> = HashMap::new();
        for &tid in &target_ids {
            if let Some(target_data) = combat_data.get(&tid) {
                for (&actor_id, actor_data) in &target_data.actors {
                    *combined_actors.entry(actor_id).or_insert(0) += actor_data.total_damage;
                    if actor_data.job.is_some() && combined_jobs.get(&actor_id).and_then(|j| j.as_ref()).is_none() {
                        combined_jobs.insert(actor_id, actor_data.job);
                    }
                }
            }
        }

        // Calculate battle time
        let battle_time = if self.current_target != 0 {
            combat_data.get(&self.current_target)
                .map(|td| (td.last_damage_time - td.first_damage_time).max(0))
                .unwrap_or(0)
        } else if !target_ids.is_empty() {
            // Multi-target: use max battle time across selected targets
            target_ids.iter()
                .filter_map(|tid| combat_data.get(tid))
                .map(|td| (td.last_damage_time - td.first_damage_time).max(0))
                .max()
                .unwrap_or(0)
        } else {
            0
        };

        // Fight window for windowed heal totals (union of all target windows)
        let (fight_start, fight_end) = {
            let mut first = i64::MAX;
            let mut last = 0i64;
            for &tid in &target_ids {
                if let Some(td) = combat_data.get(&tid) {
                    first = first.min(td.first_damage_time);
                    last = last.max(td.last_damage_time);
                }
            }
            if first == i64::MAX { (0i64, 0i64) } else { (first, last) }
        };

        if (battle_time == 0 && combined_actors.is_empty()) || combined_actors.is_empty() {
            if let Some(ref mut snapshot) = self.last_dps_snapshot {
                snapshot.target_name = dps_data.target_name.clone();
                snapshot.target_mode = dps_data.target_mode.clone();
                snapshot.target_id = dps_data.target_id;
                snapshot.target_max_hp = target_max_hp;
                snapshot.target_total_damage = 0;
                snapshot.target_current_hp = target_current_hp;
                snapshot.target_stagger_pct = target_stagger_pct;
                snapshot.target_is_boss = target_is_boss;
                snapshot.train_limit_reached = train_limit_reached;
                snapshot.target_mob_code = target_mob_code;
                snapshot.dungeon_id = dps_data.dungeon_id;
                let mut snap = snapshot.clone();
                self.finalize_rows(&mut snap);
                return snap;
            }
            self.last_dps_snapshot = Some(dps_data.clone());
            self.finalize_rows(&mut dps_data);
            return dps_data;
        }

        // Build canonical nickname map from aggregates
        let canonical = build_nickname_canonical_map_from_aggregates(&combined_actors, &summon_data, &nickname_data, current_local_id.map(|v| v as i32));

        let mut total_damage: f64 = 0.0;

        // Build PersonalData from aggregates (no packet iteration!), in a fixed
        // order: a row is a player and their summons, and it takes its job
        // from the first of them with one. In the map's order that was any of
        // them, and a player's class flipped between derives of the same slice
        // (2026-10-17). The player's own entity comes first, then by id.
        let mut actors: Vec<(i32, i64)> = combined_actors.iter().map(|(&a, &d)| (a, d)).collect();
        actors.sort_unstable_by_key(|&(actor_id, _)| (summon_resolver::resolve(actor_id, &summon_data) != actor_id, actor_id));
        // The players behind each row (a summon's owner; one character under
        // an old entity id), for the row's death count.
        let mut row_players: HashMap<i32, HashSet<i32>> = HashMap::new();
        for (actor_id, damage) in actors {
            let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
            if raw_uid <= 0 { continue; }
            let nickname = resolve_nickname(raw_uid, &nickname_data, &summon_data);
            let uid = *canonical.get(&nickname).unwrap_or(&raw_uid);
            row_players.entry(uid).or_default().insert(raw_uid);

            total_damage += damage as f64;

            let entry = dps_data.map.entry(uid).or_insert_with(|| {
                let cached_job = self.cached_job(&nickname);
                if let Some(job) = cached_job {
                    PersonalData::with_job(nickname.clone(), job)
                } else {
                    PersonalData::new(nickname.clone())
                }
            });

            if entry.nickname != nickname {
                entry.nickname = nickname.clone();
            }

            entry.amount += damage as f64;

            // The class this player is seen to play wins over the cache, which
            // is keyed by name alone and outlives the session's fights: a name
            // once cached with another class (a stale binding, or a namesake
            // on another server) showed the wrong class, and in an instance
            // the class rule then merged two players' rows. A summon's own
            // class never decides its owner's.
            if let Some(job) = combined_jobs.get(&actor_id).and_then(|j| *j) {
                let player_itself = actor_id == raw_uid;
                if entry.job.is_empty() || (player_itself && entry.job != job.class_name()) {
                    entry.job = job.class_name().to_string();
                    self.cache_job(&nickname, job.class_name());
                }
            }
        }

        // Stagger taken off the shown targets' gauges in the fight, on the
        // rows of who took it (Stagger mode). Before the orphan merges
        // below, which carry it along with the damage.
        let stagger_targets: HashSet<i32> = target_ids.iter().copied().collect();
        for ((actor_id, skill), stagger) in self.data_storage.stagger_totals(fight_start, fight_end, &stagger_targets) {
            let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
            let nickname = resolve_nickname(raw_uid, &nickname_data, &summon_data);
            let uid = *canonical.get(&nickname).unwrap_or(&raw_uid);
            if let Some(entry) = dps_data.map.get_mut(&uid) {
                entry.stagger += stagger;
                let shown = crate::capture::stream_processor::normalize_skill_id(&self.skill_lookup, skill);
                *entry.stagger_skills.entry(shown).or_default() += stagger;
            }
        }

        // Incoming hits are stored on the player in the same target aggregates.
        // Do this before orphan merges so their received damage moves with the row.
        for &tid in &target_ids {
            if let Some(target) = combat_data.get(&tid) {
                for (&actor_id, actor) in &target.actors {
                    if actor.damage_received <= 0 { continue; }
                    let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
                    let nickname = resolve_nickname(raw_uid, &nickname_data, &summon_data);
                    let uid = *canonical.get(&nickname).unwrap_or(&raw_uid);
                    if let Some(entry) = dps_data.map.get_mut(&uid) {
                        entry.damage_received += actor.damage_received;
                    }
                }
            }
        }

        // Orphan summon inference: attribute an entity that is really a summon to
        // the player who owns it, for the summons the spawn packet never covered.
        //
        // Two things used to make this miss the case it exists for. It required the
        // owner to be NAMED, and it skipped anything in `known_player_ids` — but a
        // summon lands in that set automatically, because skills like Divine Aura
        // (17153450) sit in the player band and `append_damage` classifies any
        // actor using one as a player. So a Cleric's aura was filed as a player and
        // then never reconsidered, which is why it showed as its own `#id` row next
        // to an equally-unnamed Cleric.
        //
        // The discriminator is the power scalar carried in every damage record: a
        // summon inherits its owner's (see `DataStorage::actor_power_scalars`).
        // Matched against ground truth from a capture where the spawn packets DID
        // arrive — 81 known summon/owner pairs — scalar + class + "the owner has a
        // real rotation" decided 43 of them with **zero** wrong answers and never
        // merged a real player into another.
        let known_players = self.data_storage.get_known_player_ids();
        let scalars = self.data_storage.get_power_scalars();
        // Distinct skills per actor, taken from the combat aggregates — this fast
        // path builds PersonalData from totals and leaves `analyzed_data` empty,
        // so counting that instead would silently read zero for everyone.
        let mut skill_counts: HashMap<i32, HashSet<i32>> = HashMap::new();
        for &tid in &target_ids {
            if let Some(target_data) = combat_data.get(&tid) {
                for (&actor_id, actor_data) in &target_data.actors {
                    let e = skill_counts.entry(actor_id).or_default();
                    for &(code, _) in actor_data.skills.keys() {
                        e.insert(code);
                    }
                }
            }
        }
        let skill_counts: HashMap<i32, usize> =
            skill_counts.into_iter().map(|(k, v)| (k, v.len())).collect();
        let local_ids = self.resolve_local_ids(&summon_data);
        let mut orphan_merges: Vec<(i32, i32)> = Vec::new();
        for (&uid, data) in &dps_data.map {
            if summon_data.contains_key(&uid) { continue; }
            if nickname_data.contains_key(&uid) { continue; }
            // You are nobody's summon. Unnamed, you looked like one to the
            // power-scalar rule below whenever another player of your class
            // with a longer rotation shared a scalar with you: your row was
            // folded into theirs, your damage with it (2026-10-07, an
            // Assassin among other Assassins at the training dummies).
            // Details and history never merge a known player, so they were
            // right while the meter was not.
            if local_ids.as_ref().is_some_and(|ids| ids.contains(&uid)) { continue; }
            let job = &data.job;
            // A classless entity was dropped here, and with it its damage. Some
            // spirits only use skills that name no class (16110004, 100044…), so
            // another Elementalist's spirits lost about a tenth of a boss fight
            // (2026-10-03). One that never acted as a player can still go to
            // its owner by power scalar, matched against players of any class;
            // anything else classless is left for the row filter as before.
            let classless = job.is_empty();
            if classless && known_players.contains(&uid) { continue; }
            let my_skills = skill_counts.get(&uid).copied().unwrap_or(0);

            // Original path, unchanged: an entity never classified as a player,
            // attributed to the one NAMED same-class player on the meter. The
            // "named" test is what makes "exactly one candidate" meaningful here —
            // without it, other unnamed orphans of the same class count as
            // candidates and the rule stops firing at all.
            if !classless && !known_players.contains(&uid) {
                let same_job: Vec<_> = dps_data.map.iter()
                    .filter(|(oid, od)| **oid != uid && od.job == *job && nickname_data.contains_key(oid))
                    .map(|(&oid, _)| oid)
                    .collect();
                if same_job.len() == 1 {
                    orphan_merges.push((uid, same_job[0]));
                    continue;
                }
            }

            // Scalar path, for a summon that skill band alone made look like a
            // player. A summon spams one or two abilities; a real player runs a
            // rotation, so requiring the candidate to show at least three times as
            // many distinct skills keeps two genuine players apart even when their
            // scalars happen to coincide.
            let Some(my_scalars) = scalars.get(&uid) else { continue };
            if my_scalars.is_empty() || my_skills == 0 {
                continue;
            }
            // The skill-count guard is only for an actor that might be a real
            // player. One that was never classified as a player (it spawned as
            // a summon) cannot be, and holding it to the guard failed: another
            // player's Elementalist spirits use four to six skills each, more
            // than a third of what their owner showed in a one-minute boss
            // fight, so each stayed its own `#id` row (2026-10-03, two
            // Elementalists in one party). The owner must be a real player,
            // so one orphan never claims another that shares its scalar.
            let needs_rotation = known_players.contains(&uid);
            let owners: Vec<i32> = dps_data.map.iter()
                .filter(|(oid, od)| {
                    **oid != uid
                        && (od.job == *job || (classless && !od.job.is_empty()))
                        && known_players.contains(*oid)
                        && (!needs_rotation
                            || skill_counts.get(*oid).copied().unwrap_or(0) >= 3 * my_skills)
                        && scalars.get(*oid).is_some_and(|s| !s.is_disjoint(my_scalars))
                })
                .map(|(&oid, _)| oid)
                .collect();
            if owners.len() == 1 {
                tracing::debug!(
                    "Summon {} attributed to owner {} by power scalar {:?}",
                    uid, owners[0], my_scalars
                );
                orphan_merges.push((uid, owners[0]));
            }
        }
        // The instance rule from `get_target_details`: an actor of a class
        // only one party member has is that member, or their summon.
        let rows: Vec<(i32, String, usize, i64)> = dps_data.map.iter()
            .map(|(&id, d)| (id, d.job.clone(), skill_counts.get(&id).copied().unwrap_or(0), d.amount as i64))
            .collect();
        if let Some(owners) = self.instance_class_owners(self.target_dungeon(self.current_target), &rows) {
            let merged: HashSet<i32> = orphan_merges.iter().map(|(o, _)| *o).collect();
            for (id, job, _, _) in &rows {
                if merged.contains(id) || local_ids.as_ref().is_some_and(|ids| ids.contains(id)) {
                    continue;
                }
                if let Some(&owner) = owners.get(job) {
                    if owner != *id {
                        orphan_merges.push((*id, owner));
                    }
                }
            }
        }
        for (orphan, owner) in orphan_merges {
            if let Some(orphan_data) = dps_data.map.remove(&orphan) {
                if let Some(owner_data) = dps_data.map.get_mut(&owner) {
                    owner_data.merge_from(&orphan_data);
                }
            }
        }

        // Heal data: per-actor totals windowed to the fight
        let heal_totals = self.data_storage.get_heal_totals_in_window(fight_start, fight_end);
        let mut resolved_heals: HashMap<i32, i64> = HashMap::new();
        // Under a Train time limit the fight is the player's alone: no one
        // else's heals either.
        let own_only = (self.target_selection_mode == TargetSelectionMode::TrainTargets
            && self.data_storage.train_limit_on())
        .then(|| self.data_storage.local_player_id().map(|id| id as i32));
        for (&actor_id, &heal) in &heal_totals {
            let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
            if raw_uid <= 0 { continue; }
            if own_only.is_some_and(|me| me != Some(raw_uid)) { continue; }
            let nickname = resolve_nickname(raw_uid, &nickname_data, &summon_data);
            let uid = *canonical.get(&nickname).unwrap_or(&raw_uid);
            *resolved_heals.entry(uid).or_insert(0) += heal;
        }
        let bt = battle_time.max(1000);
        for (&uid, &heal) in &resolved_heals {
            let entry = dps_data.map.entry(uid).or_insert_with(|| {
                let nickname = resolve_nickname(uid, &nickname_data, &summon_data);
                let cached_job = self.cached_job(&nickname);
                if let Some(job) = cached_job {
                    PersonalData::with_job(nickname, job)
                } else {
                    PersonalData::new(nickname)
                }
            });
            entry.heal_amount = heal as f64;
            entry.hps = heal as f64 / bt as f64 * 1000.0;
        }

        // Filter and compute DPS
        let party_members = self.data_storage.get_party_members();
        // Gear score and combat power from the roster a fight's saves take
        // them from (fight_roster): members who leave the party after the
        // boss falls keep theirs on the meter as in the saved fight. Three
        // of a Fire Temple party left 12 s after the kill, and their rows
        // lost their CP and their parse by CP (2027-01-01). Who is in the
        // party (a world boss's party and Others) is still `party_members`.
        let roster = self.data_storage.fight_roster();
        // Yours when no roster names you (solo): your row's by your entity
        // ids or your character's name, never over a roster's.
        let own_cp = self.data_storage.own_combat_power();
        let own_name = self.data_storage.local_character_name();
        let fight_deaths = if fight_start <= fight_end { self.data_storage.deaths_between(fight_start, fight_end) } else { Vec::new() };
        let mut to_remove = Vec::new();
        for (&uid, data) in &mut dps_data.map {
            if let Some(ids) = row_players.get(&uid) {
                data.deaths = fight_deaths.iter().filter(|(entity, _, _)| ids.contains(entity)).count() as i32;
            }
            // Combat power joins on the character name: the roster carries an
            // account-level dbid, not the session entity id keyed here.
            let member = roster.get(&data.nickname);
            data.combat_power = member.map(|m| m.combat_power).unwrap_or(0);
            let is_self = local_ids.as_ref().is_some_and(|ids| ids.contains(&uid))
                || own_name.as_deref().is_some_and(|n| !n.trim().is_empty() && n.trim() == data.nickname.trim());
            data.combat_power = with_own_cp(data.combat_power, is_self && !data.is_others, own_cp);
            data.gear_score = member.map(|m| m.gear_score).unwrap_or(0);
            if data.job.is_empty() {
                if local_ids.as_ref().is_some_and(|ids| ids.contains(&uid))
                    || data.heal_amount > 0.0
                {
                    // A class seen earlier this session survives a reset
                    // (issue #9); "Unknown" draws no icon.
                    data.job = self.cached_job(&data.nickname).unwrap_or_else(|| "Unknown".to_string());
                } else {
                    to_remove.push(uid);
                    continue;
                }
            }
            data.dps = data.amount / bt as f64 * 1000.0;
            data.damage_contribution = if total_damage > 0.0 {
                data.amount / total_damage * 100.0
            } else {
                0.0
            };
        }
        for uid in to_remove {
            dps_data.map.remove(&uid);
        }

        if let Some(shown) = self.world_boss_rows(&mut dps_data, &combat_data, &local_ids, &party_members, total_damage, target_current_hp, bt) {
            total_damage = shown;
        }

        dps_data.battle_time = battle_time;
        // total_damage here is the cumulative damage to the selected target(s).
        // Paired with target_max_hp it yields remaining = max(0, max_hp - dealt).
        dps_data.target_total_damage = total_damage as i64;
        // If the boss is dead, force the bar to empty. The derived remaining can
        // leave a sliver because the meter never observes every last hit (there is
        // no live boss HP packet), so a kill should still read 0%.
        if target_max_hp > 0
            && self.current_target != 0
            && self.data_storage.is_entity_dead(self.current_target)
        {
            dps_data.target_total_damage = target_max_hp;
            dps_data.target_current_hp = 0;
        }
        self.last_dps_snapshot = Some(dps_data.clone());
        self.finalize_rows(&mut dps_data);
        dps_data
    }

    /// An open-world boss shows you, your party and one Others row. Since the
    /// Global update of 2026-10-15 the server sends no one else's direct hits
    /// on these bosses, only their damage over time, so their rows showed a
    /// few percent of what they did (Furious Saursus, 2026-10-17: 7.8M of the
    /// 152M it lost; #55). Others is the HP the boss has lost since this meter
    /// first saw the fight, less what your and your party's rows show.
    /// Returns the total the rows now add up to. `None` when the target is no
    /// field boss.
    #[allow(clippy::too_many_arguments)]
    fn world_boss_rows(
        &mut self,
        dps_data: &mut DpsData,
        combat_data: &HashMap<i32, TargetCombatData>,
        local_ids: &Option<HashSet<i32>>,
        party: &HashMap<String, crate::combat::data_storage::PartyMember>,
        tracked: f64,
        current_hp: i64,
        battle_time_ms: i64,
    ) -> Option<f64> {
        let target = self.current_target;
        let code = (target != 0).then(|| self.data_storage.mob_code(target)).flatten()?;
        // In an instance everyone there is your party, and before the meter
        // knows who you are it cannot tell who is yours.
        if !crate::capture::field_bosses::is_field_boss(code)
            || self.data_storage.current_dungeon_id() != 0
            || local_ids.is_none()
        {
            return None;
        }
        let local_name = self.data_storage.local_character_name();
        dps_data.map.retain(|uid, d| {
            let name = d.nickname.trim();
            local_ids.as_ref().is_some_and(|ids| ids.contains(uid))
                || local_name.as_deref().is_some_and(|n| n.trim() == name)
                || party.contains_key(name)
        });
        let listed: f64 = dps_data.map.values().map(|d| d.amount).sum();

        let hp_now = if self.data_storage.is_entity_dead(target) { 0 } else { current_hp };
        let fight = combat_data.get(&target)?;
        let mut others = 0.0;
        if hp_now >= 0 {
            self.world_boss_observations.retain(|id, observation| {
                combat_data.get(id).is_some_and(|fight| fight.first_damage_time == observation.first_hit)
            });
            if !self.world_boss_observations.contains_key(&target) && self.world_boss_observations.len() >= 64 {
                if let Some(oldest) = self.world_boss_observations.iter().min_by_key(|(_, v)| v.last_hit).map(|(&id, _)| id) {
                    self.world_boss_observations.remove(&oldest);
                }
            }
            // The first look at a fight takes its HP then, plus what was
            // already tracked: the hits before that look are counted, the
            // fight before this meter came is not.
            let observation = self.world_boss_observations.entry(target).or_insert_with(|| WorldBossObservation {
                first_hit: fight.first_damage_time,
                last_hit: fight.last_damage_time,
                tracked_damage: fight.total_damage as i64,
                start_hp: hp_now + tracked as i64,
                damage: tracked as i64,
            });
            let observed = (observation.start_hp - hp_now).max(0);
            if fight.last_damage_time > observation.last_hit {
                observation.last_hit = fight.last_damage_time;
                observation.tracked_damage = fight.total_damage as i64;
                observation.damage = observed;
            }
            others = (observed as f64 - listed).max(0.0);
        }
        if others > 0.0 {
            let mut row = PersonalData::new("Others".to_string());
            row.is_others = true;
            row.amount = others;
            dps_data.map.insert(OTHERS_ROW_ID, row);
        }
        let total = listed + others;
        let bt = battle_time_ms.max(1000) as f64;
        for d in dps_data.map.values_mut() {
            d.dps = d.amount / bt * 1000.0;
            d.damage_contribution = if total > 0.0 { d.amount / total * 100.0 } else { 0.0 };
        }
        Some(total)
    }

    /// Give every party member a row as soon as they join, damage or not, so the
    /// meter shows the group you are actually in rather than only whoever has
    /// swung. The roster is keyed by character name — its `dbid` is an account
    /// id, unrelated to the session entity ids used everywhere else — so bind to
    /// the entity id when it is known and otherwise use a synthetic key placed
    /// above the entity-id range (ids top out at 9,999,999), so it cannot collide
    /// with a real one. The placeholder disappears on its own once real damage
    /// arrives under the player's true id. Not a negative key: the frontend drops
    /// non-positive ids as junk.
    /// Everything that has to happen to a row set before it goes on screen,
    /// in one place so a new return path cannot quietly skip half of it.
    /// Run on every result, the cached one too, and never saved into
    /// `last_dps_snapshot`: a party row kept there outlived the party, and
    /// one added only on a fresh result vanished on the next cached one.
    fn finalize_rows(&self, dps_data: &mut DpsData) {
        dps_data.party_generation = self.data_storage.party_generation();
        (dps_data.zone_generation, dps_data.instance_generation) = self.data_storage.zone_generations();
        // Under a Train time limit the fight is the player's alone.
        if !(self.target_selection_mode == TargetSelectionMode::TrainTargets && self.data_storage.train_limit_on()) {
            self.add_party_rows(dps_data);
        }
        self.mark_supporters(dps_data);
        self.mark_parses(dps_data);
    }

    /// Each row's parse once the fight is won (`crate::ranks`): only when the
    /// target shown has died, as a log is ranked for a kill; then its DPS
    /// against the pool for this boss, instance and class, its share of the
    /// damage shown, among the rows that did damage; by CP too, with the
    /// row's combat power (the party roster's). The saved fight gets its
    /// own, from its record (`ranks::stamp_record`).
    fn mark_parses(&self, dps_data: &mut DpsData) {
        let (mob, dungeon) = (dps_data.target_mob_code, dps_data.dungeon_id);
        if mob == 0 || dps_data.target_id == 0 || !self.data_storage.is_dead(dps_data.target_id) {
            return;
        }
        let server = self.data_storage.self_record_server();
        let (ranks, cp_ranks) = (crate::ranks::current(server), crate::ranks::current_cp(server));
        if ranks.is_none() && cp_ranks.is_none() {
            return;
        }
        let dealt = dps_data.map.values().filter(|d| d.amount > 0.0 && !d.is_others).count();
        let total: f64 = dps_data.map.values().map(|d| d.amount).sum();
        for row in dps_data.map.values_mut() {
            let job = if row.is_others || row.amount <= 0.0 { None } else { JobClass::from_class_name(&row.job) };
            let job = job.map(|j| j.class_prefix());
            row.parse = job
                .zip(ranks.as_deref())
                .and_then(|(job, r)| r.parse_for(mob, dungeon, job, row.dps, row.amount, total, dealt));
            row.parse_cp = job
                .zip(cp_ranks.as_deref())
                .and_then(|(job, r)| r.parse_for(mob, dungeon, job, row.combat_power, row.dps, row.amount, total, dealt));
        }
    }

    /// Flag supporters so the UI can render their names gold.
    ///
    /// Resolved here rather than in the frontend because the roster is hashed
    /// and the join needs `dbid`, which the frontend never sees. Runs on the
    /// 500ms tick, so it returns immediately when there is no roster — which is
    /// the normal case until one is published.
    fn mark_supporters(&self, dps_data: &mut DpsData) {
        let roster = self.data_storage.supporters();
        if roster.is_empty() {
            return;
        }
        // Members who have left keep their badge, as their CP (get_dps).
        let party = self.data_storage.fight_roster();
        let local_server = self.data_storage.fight_server_id();
        for row in dps_data.map.values_mut() {
            let name = row.nickname.trim();
            if name.is_empty() {
                continue;
            }
            let dbid = party.get(name).map(|m| m.dbid).unwrap_or(0);
            let server = match self.data_storage.player_server(name) {
                0 => local_server,
                s => s,
            };
            row.is_supporter = roster.contains(name, dbid, server);
        }
        // Party members who also run A2Tools (party_presence.rs).
        let users = self.data_storage.a2tools_users();
        if !users.is_empty() {
            for row in dps_data.map.values_mut() {
                row.uses_a2tools = users.contains(row.nickname.trim());
            }
        }
    }

    /// The server a name-and-server supporter roster checks `name` on, when no
    /// dbid states it (a party member's does, and wins in `Roster::contains`):
    /// the one a self, loot or summon record placed them on, else yours, since
    /// the open world around you is your server's; 0 when nothing has said,
    /// which matches nobody.
    fn supporter_server(&self, name: &str) -> u16 {
        match self.data_storage.player_server(name) {
            0 => self.data_storage.fight_server_id(),
            s => s,
        }
    }

    fn add_party_rows(&self, dps_data: &mut DpsData) {
        if !self.data_storage.party_placeholders_wanted() {
            return;
        }
        let party_members = self.data_storage.get_party_members();
        if party_members.is_empty() {
            return;
        }
        let present: HashSet<String> = dps_data
            .map
            .values()
            .map(|d| d.nickname.trim().to_string())
            .collect();
        for (name, member) in &party_members {
            if present.contains(name.trim()) {
                continue;
            }
            let uid = self
                .data_storage
                .find_id_by_nickname(name)
                .filter(|id| !dps_data.map.contains_key(id))
                .unwrap_or(PARTY_ROW_ID_BASE + member.slot.min(64) as i32);
            let mut entry = PersonalData::new(name.clone());
            // The row filter drops anything without a job. These have not
            // attacked yet: their class from the roster, else from earlier
            // this session, else "Unknown", which draws no icon (issue #9).
            entry.job = member
                .job
                .map(|j| j.class_name().to_string())
                .or_else(|| self.cached_job(name))
                .unwrap_or_else(|| "Unknown".to_string());
            entry.combat_power = member.combat_power;
            entry.gear_score = member.gear_score;
            dps_data.map.entry(uid).or_insert(entry);
        }
    }

    fn decide_target(
        &mut self,
        combat_data: &HashMap<i32, TargetCombatData>,
        summon_data: &HashMap<i32, i32>,
    ) -> (HashSet<i32>, String, i32) {
        let mob_data = self.data_storage.get_mob_data();

        match self.target_selection_mode {
            TargetSelectionMode::MostDamage => {
                let best = combat_data.iter()
                    .max_by_key(|(_, td)| td.total_damage);
                match best {
                    Some((&id, _)) => {
                        let name = self.resolve_target_name(id);
                        (HashSet::from([id]), name, id)
                    }
                    None => (HashSet::new(), String::new(), 0),
                }
            }
            TargetSelectionMode::MostRecent => {
                let best = combat_data.iter()
                    .max_by_key(|(_, td)| td.last_damage_time);
                match best {
                    Some((&id, _)) => {
                        let name = self.resolve_target_name(id);
                        (HashSet::from([id]), name, id)
                    }
                    None => (HashSet::new(), String::new(), 0),
                }
            }
            TargetSelectionMode::BossTargets => {
                // Only a boss that is ours, by the rule the history uses
                // (`is_our_fight`), and nothing before the meter knows who
                // you are. Any boss in range used to count: a world boss
                // others fought out of your sight took the meter for hours
                // after, a row of `#id`s for players never spawned near you
                // (2026-10-08, Centurion Demiros).
                let us = self.our_side();
                let boss_targets: Vec<_> = combat_data.iter()
                    .filter(|&(&tid, td)| {
                        mob_data.get(&tid).is_some_and(|&mob_code| self.npc_lookup.is_boss(mob_code))
                            && self.fight_is_ours(td, &us, false)
                    })
                    .map(|(&tid, _)| tid)
                    .collect();

                if let Some(best) = self.pick_boss(&boss_targets, combat_data, us.local.as_ref(), summon_data) {
                    let name = self.resolve_target_name(best);
                    (HashSet::from([best]), name, best)
                } else {
                    // No boss: show nothing ("Waiting for a boss"). Boss mode
                    // used to fall back to the mob you or your party hit
                    // hardest outside a dungeon, and "outside a dungeon"
                    // includes any instance the meter cannot place: one it
                    // was opened inside (no map load seen), or one that is not
                    // a party dungeon. On 2026-10-14 that put Grandios's
                    // spirit adds on the meter before the boss was hit, and
                    // after leaving, every open-world mob the player one-shot
                    // (Mutated Dratonas, mobs whose spawn was never seen).
                    // Single non-boss targets are what Target mode is for.
                    (HashSet::new(), String::new(), 0)
                }
            }
            TargetSelectionMode::AllTargets => {
                // The targets hit within the time range the settings offer
                // ("All Targets time range"), counted back from the latest
                // hit. The setting was never applied: every target since the
                // last zone change stayed in, so a dungeon's first sub-boss
                // went on being added to the second (2026-10-07).
                let latest = combat_data.values().map(|td| td.last_damage_time).max().unwrap_or(0);
                let all: HashSet<i32> = combat_data.iter()
                    .filter(|(_, td)| td.last_damage_time >= latest - self.all_targets_window_ms)
                    .map(|(&id, _)| id)
                    .collect();
                (all, "All Targets".to_string(), 0)
            }
            TargetSelectionMode::TrainTargets => {
                // A dummy whose spawn the meter missed (it started next to
                // it) has no NPC code; it is known by its HP instead.
                let trains: HashSet<i32> = combat_data.keys()
                    .filter(|&&tid| match mob_data.get(&tid) {
                        Some(&code) => self.npc_lookup.is_training_dummy(code),
                        None => self.data_storage.is_hp_reset_dummy(tid),
                    })
                    .cloned()
                    .collect();
                (trains, "Train".to_string(), 0)
            }
            TargetSelectionMode::LastHitByMe => {
                let local_ids = self.resolve_local_ids(summon_data);
                if let Some(ref ids) = local_ids {
                    // Find the target most recently damaged by the local player
                    let mut best_target: Option<(i32, i64)> = None;
                    for (&target_id, target_data) in combat_data {
                        for (&actor_id, actor_data) in &target_data.actors {
                            let resolved = summon_resolver::resolve(actor_id, summon_data);
                            if ids.contains(&resolved) {
                                let ts = actor_data.last_damage_time;
                                if best_target.is_none() || ts > best_target.unwrap().1 {
                                    best_target = Some((target_id, ts));
                                }
                            }
                        }
                    }
                    match best_target {
                        Some((id, _)) => {
                            let name = self.resolve_target_name(id);
                            (HashSet::from([id]), name, id)
                        }
                        None => (HashSet::new(), String::new(), 0),
                    }
                } else {
                    // Not identified — fall back to most recently damaged target
                    let best = combat_data.iter()
                        .max_by_key(|(_, td)| td.last_damage_time);
                    match best {
                        Some((&id, _)) => {
                            let name = self.resolve_target_name(id);
                            (HashSet::from([id]), name, id)
                        }
                        None => (HashSet::new(), String::new(), 0),
                    }
                }
            }
        }
    }

    /// Boss mode's boss among `bosses` (ours, by `fight_is_ours`): the one
    /// you are fighting. It was the one hit last by anyone, and with the
    /// party split between two bosses the meter went to the other every
    /// time a party member's hit on it came last: 48 changes in 39 s in a
    /// Fire Temple run, where the player fought Red Spark Ignus and a
    /// Sorcerer took Silver Blade Rotan next to it (2027-01-01).
    ///
    /// The boss shown stays while your hits on it (yours or your summons')
    /// are within `HOLD_MS` of your latest on any boss, so one area hit
    /// landing on the other changes nothing; when you hit no boss (healing,
    /// dodging), while anyone hits it within `HOLD_MS` of the latest hit.
    /// Otherwise the boss you hit last, else the one hit last. A dead boss
    /// gives way to the living, so the next boss of a run shows as soon as
    /// the last falls; your hits count only from `YOURS_MS` back, so a boss
    /// you fought minutes ago does not take the meter from your party's.
    fn pick_boss(
        &self,
        bosses: &[i32],
        combat_data: &HashMap<i32, TargetCombatData>,
        local: Option<&HashSet<i32>>,
        summon_data: &HashMap<i32, i32>,
    ) -> Option<i32> {
        const HOLD_MS: i64 = 2_000;
        const YOURS_MS: i64 = 20_000;
        let last = |tid: i32| combat_data.get(&tid).map_or(0, |td| td.last_damage_time);
        let alive: Vec<i32> = bosses.iter().copied().filter(|&t| !self.data_storage.is_entity_dead(t)).collect();
        let pool = if alive.is_empty() { bosses.to_vec() } else { alive };
        let now = pool.iter().map(|&t| last(t)).max()?;
        let yours = |tid: i32| -> Option<i64> {
            let ids = local?;
            combat_data
                .get(&tid)?
                .actors
                .iter()
                .filter(|&(&actor, _)| ids.contains(&actor) || ids.contains(&summon_resolver::resolve(actor, summon_data)))
                .map(|(_, a)| a.last_damage_time)
                .max()
                .filter(|&at| at >= now - YOURS_MS)
        };
        let your_latest = pool.iter().filter_map(|&t| yours(t)).max();
        let shown = self.current_target;
        if pool.contains(&shown) {
            let held = match your_latest {
                Some(latest) => yours(shown).is_some_and(|at| at >= latest - HOLD_MS),
                None => last(shown) >= now - HOLD_MS,
            };
            if held {
                return Some(shown);
            }
        }
        // Ties go to the boss shown, then the lower id: the choice was the
        // map's order, which changes with every copy of it.
        pool.iter().copied().max_by_key(|&t| {
            let mine = if your_latest.is_some() { yours(t).unwrap_or(i64::MIN) } else { 0 };
            (mine, last(t), t == shown, std::cmp::Reverse(t))
        })
    }

    /// In an instance the party roster names each member's class. For a class
    /// only one member has, every actor of that class in the fight is that
    /// member, under an older entity id (meters before 2.0.42 lost track of
    /// the local player's), or one of their summons whose owner the capture
    /// never named. Returns each such class with the actor to credit: the one
    /// with the most distinct skills (a player's rotation, against a summon's
    /// one or two), then the most damage.
    ///
    /// None outside an instance, when the roster leaves a member's class
    /// unknown, or when more actors run a rotation than the party has members:
    /// then another party is in the fight and a class says nothing.
    ///
    /// `dungeon_id`: the fight's, from `target_dungeon`.
    /// `actors`: (row id, class name, distinct skills, damage).
    fn instance_class_owners(&self, dungeon_id: i32, actors: &[(i32, String, usize, i64)]) -> Option<HashMap<String, i32>> {
        const ROTATION_SKILLS: usize = 5;
        if dungeon_id <= 0 {
            return None;
        }
        let party = self.data_storage.get_party_members();
        if party.len() < 2 {
            return None;
        }
        let mut members_of: HashMap<String, usize> = HashMap::new();
        for member in party.values() {
            *members_of.entry(member.job?.class_name().to_string()).or_default() += 1;
        }
        if actors.iter().filter(|a| a.2 >= ROTATION_SKILLS).count() > party.len() {
            return None;
        }
        let mut best: HashMap<String, (i32, usize, i64)> = HashMap::new();
        for (id, job, skills, damage) in actors {
            if members_of.get(job) != Some(&1) {
                continue;
            }
            if best.get(job).is_none_or(|&(_, s, d)| (*skills, *damage) > (s, d)) {
                best.insert(job.clone(), (*id, *skills, *damage));
            }
        }
        Some(best.into_iter().map(|(job, (id, _, _))| (job, id)).collect())
    }

    /// The instance a fight on `target_id` was in; see `fight_dungeon`.
    fn target_dungeon(&self, target_id: i32) -> i32 {
        let roster = self.data_storage.current_dungeon_id();
        match self.data_storage.mob_code(target_id) {
            Some(code) => fight_dungeon(&self.npc_lookup, code, roster),
            None => roster,
        }
    }

    fn resolve_target_name(&self, target_id: i32) -> String {
        let mob_data = self.data_storage.get_mob_data();
        if let Some(&code) = mob_data.get(&target_id) {
            let name = self.npc_lookup.get_npc_name(code);
            if !name.is_empty() {
                return name;
            }
        }
        String::new()
    }

    fn resolve_local_ids(&self, summon_data: &HashMap<i32, i32>) -> Option<HashSet<i32>> {
        let local_id = self.data_storage.local_player_id()? as i32;
        let mut ids = HashSet::new();
        ids.insert(local_id);
        for (&summon, &owner) in summon_data {
            if summon_resolver::resolve(owner, summon_data) == local_id {
                ids.insert(summon);
            }
        }
        Some(ids)
    }

    fn cached_job(&self, nickname: &str) -> Option<String> {
        let key = nickname.trim().to_lowercase();
        if key.is_empty() || key.chars().all(|c| c.is_ascii_digit()) { return None; }
        self.nickname_job_cache.get(&key)
            .filter(|j| !j.is_empty() && *j != "Unknown")
            .cloned()
    }

    fn cache_job(&mut self, nickname: &str, job: &str) {
        if job.is_empty() || job == "Unknown" { return; }
        let key = nickname.trim().to_lowercase();
        if key.is_empty() || key.chars().all(|c| c.is_ascii_digit()) { return; }
        self.nickname_job_cache.insert(key, job.to_string());
    }

    /// Whether the local player, one of their summons or a party member hit
    /// this target. Every boss and training dummy in range used to be saved,
    /// whoever fought it, and a field boss fought only by two strangers was
    /// auto-uploaded under the local player's account (issue #19). Without
    /// either a local id or a party to go on, every fight counts, as before.
    fn is_our_fight(&self, target: &TargetCombatData) -> bool {
        self.fight_is_ours(target, &self.our_side(), true)
    }

    /// Who counts as "us" for `fight_is_ours`, read once for many targets.
    fn our_side(&self) -> OurSide {
        let summons = self.data_storage.get_summon_data();
        OurSide {
            local: self.resolve_local_ids(&summons),
            party: self.data_storage.get_party_members().into_keys().collect(),
            nicknames: self.data_storage.get_nicknames(),
            summons,
        }
    }

    /// `is_our_fight`, with `us` read beforehand. `unknown_counts`: the
    /// answer when there is neither a local id nor a party to go on (the
    /// history keeps such fights; the live Boss mode does not show them).
    fn fight_is_ours(&self, target: &TargetCombatData, us: &OurSide, unknown_counts: bool) -> bool {
        if self.every_fight {
            return true;
        }
        // An instance holds only the party: every fight in it is ours. Slices
        // from older meters often lack the self record and tie the party's
        // names to stale ids, and the checks below refused the uploader's
        // own dungeon runs when re-derived (2026-10-05).
        if self.target_dungeon(target.target_id) > 0 {
            return true;
        }
        if us.local.is_none() && us.party.is_empty() {
            return unknown_counts;
        }
        target.actors.keys().any(|&actor| {
            let owner = summon_resolver::resolve(actor, &us.summons);
            us.local.as_ref().is_some_and(|ids| ids.contains(&actor) || ids.contains(&owner))
                || us.nicknames.get(&owner).is_some_and(|name| us.party.contains(name))
        })
    }

    /// Forget open-world targets not hit for 20 minutes, past the longest
    /// All Targets range (15), except bosses and training dummies, which the
    /// history saves (`DataStorage::forget_stale_targets`).
    pub fn forget_stale_targets(&mut self) -> usize {
        const IDLE_MS: i64 = 20 * 60 * 1000;
        let mob_data = self.data_storage.get_mob_data();
        let npc = &self.npc_lookup;
        let gone = self.data_storage.forget_stale_targets(IDLE_MS, |tid| {
            mob_data.get(&tid).is_some_and(|&code| npc.is_boss(code) || npc.is_training_dummy(code))
        });
        if gone > 0 {
            self.last_damage_gen = -1;
        }
        gone
    }

    pub fn snapshot_boss_fights(&mut self) -> Vec<FightRecord> {
        self.snapshot_boss_fights_inner(false)
    }

    pub fn snapshot_boss_fights_force(&mut self) -> Vec<FightRecord> {
        self.snapshot_boss_fights_inner(true)
    }

    fn snapshot_boss_fights_inner(&mut self, force: bool) -> Vec<FightRecord> {
        let mob_data = self.data_storage.get_mob_data();
        // Every target's totals (filtering, and per-actor aggregates across
        // targets), the candidates in full below; the saved record's
        // timestamps come from get_target_details. Every 30 s this copied all
        // targets in full, a pause for the parser in a long Abyss session.
        let mut combat_data = self.data_storage.get_combat_summary();
        // Once per snapshot rather than once per actor: the roster is a clone
        // behind a lock, and it does not change between targets here. With
        // those who have left: this fight may be saved again after they go.
        let party_members = self.data_storage.fight_roster();
        let supporters = self.data_storage.supporters();
        let roster_dungeon = self.data_storage.current_dungeon_id();
        let now_ms = crate::clock::now_ms();

        let mut records = Vec::new();

        let boss_target_ids: Vec<i32> = combat_data.keys()
            .filter(|&&tid| {
                // Saved as ended and not hit since: nothing new to save.
                let last_hit = combat_data.get(&tid).map(|td| td.last_damage_time).unwrap_or(0);
                if self.saved_boss_targets.get(&tid).is_some_and(|&saved| saved >= last_hit) {
                    return false;
                }
                if let Some(&code) = mob_data.get(&tid) {
                    self.npc_lookup.is_boss(code) || self.npc_lookup.is_training_dummy(code)
                } else {
                    false
                }
            })
            .cloned()
            .collect();

        if !boss_target_ids.is_empty() {
            tracing::trace!("snapshot_boss_fights: {} candidate targets", boss_target_ids.len());
            combat_data.extend(self.data_storage.get_combat_light_for(&boss_target_ids));
        }

        for target_id in boss_target_ids {
            let target_data = match combat_data.get(&target_id) {
                Some(td) => td,
                None => continue,
            };

            let battle_time = (target_data.last_damage_time - target_data.first_damage_time).max(0);
            if battle_time < 5_000 || target_data.total_damage <= 0 {
                continue;
            }
            if !self.is_our_fight(target_data) {
                continue;
            }

            let idle_time = now_ms - target_data.last_damage_time;
            let is_ended = idle_time >= 10_000;
            let is_periodic = battle_time >= 15_000;
            if !force && !is_ended && !is_periodic {
                continue;
            }

            // Generate fight record
            let details = self.get_target_details(target_id, None);
            let nickname_data = self.data_storage.get_nicknames();
            let summon_data_snap = self.data_storage.get_summon_data();

            let mut record_actors: HashMap<i32, (String, String)> = HashMap::new();
            for skill in &details.skills {
                let uid = skill.actor_id;
                record_actors.entry(uid).or_insert_with(|| {
                    let nick = resolve_nickname(uid, &nickname_data, &summon_data_snap);
                    let job = class_by_damage(details.skills.iter().filter(|s| s.actor_id == uid).map(|s| (s.code, s.dmg)))
                        .map(|j| j.class_name().to_string())
                        .unwrap_or_default();
                    (nick, job)
                });
            }
            // A player who only healed (a Cleric who never hit the boss) has
            // no damage row, and was left out of the record with their heals.
            // Their heals name them: one of their own class's skills.
            let heal_class = |uid: i32| {
                class_by_damage(details.heal_skills.iter().filter(|s| s.actor_id == uid).map(|s| (s.code, s.dmg)))
            };
            for skill in &details.heal_skills {
                let uid = skill.actor_id;
                if record_actors.contains_key(&uid) {
                    continue;
                }
                if let Some(job) = heal_class(uid) {
                    let nick = resolve_nickname(uid, &nickname_data, &summon_data_snap);
                    record_actors.insert(uid, (nick, job.class_name().to_string()));
                }
            }

            let local_id = self.data_storage.local_player_id().unwrap_or(-1) as i32;
            let (own_cp, own_name) = (self.data_storage.own_combat_power(), self.data_storage.local_character_name());
            let actors: Vec<DetailsActorSummary> = record_actors.iter()
                .map(|(&id, (nick, job))| {
                    let display_nick = if id == local_id {
                        nick.clone()
                    } else {
                        crate::entity::fight_record::obscure_nickname(nick)
                    };
                    let job_class = class_by_damage(
                        details.skills.iter().filter(|s| s.actor_id == id).map(|s| (s.code, s.dmg)),
                    )
                    .or_else(|| heal_class(id));
                    // Aggregate per-actor stats across all targets
                    let (mut party_heal, mut regen, mut dmg_recv, mut hits_recv) = (0i64, 0i64, 0i64, 0i32);
                    let mut received = crate::entity::details_context::ReceivedHits::default();
                    for td in combat_data.values() {
                        if let Some(ad) = td.actors.get(&id) {
                            party_heal += ad.party_heal;
                            regen += ad.regen;
                            dmg_recv += ad.damage_received;
                            hits_recv += ad.hits_received;
                            received.add(ad.received);
                        }
                    }
                    // Joined on the unobscured nickname: the roster is keyed by
                    // name, and `display_nick` above has already been masked for
                    // everyone but the local player.
                    let roster = party_members.get(nick.as_str());
                    let is_self = id == local_id
                        || own_name.as_deref().is_some_and(|n| !n.trim().is_empty() && n.trim() == nick.trim());
                    DetailsActorSummary {
                        actor_id: id,
                        nickname: display_nick,
                        job: job.clone(),
                        job_id: job_class.map(|j| j.class_prefix()).unwrap_or(0),
                        party_heal,
                        regen,
                        damage_received: dmg_recv,
                        hits_received: hits_recv,
                        received: Some(received),
                        dbid: roster.map(|m| m.dbid).unwrap_or(0),
                        // The server the game's records state: yours from your
                        // self record, or unknown, never the roster's, which is
                        // its id's top bits, kept by a character moved to
                        // another server (Nemon for an Israphel player, #128).
                        // Others': a self or loot record's, else the roster's.
                        server_id: self
                            .data_storage
                            .stated_server(nick)
                            .unwrap_or_else(|| roster.map(|m| m.server_id).unwrap_or(0)),
                        is_supporter: supporters.contains(
                            nick,
                            roster.map(|m| m.dbid).unwrap_or(0),
                            self.supporter_server(nick),
                        ),
                        level: roster.map(|m| m.level).unwrap_or(0),
                        gear_score: roster.map(|m| m.gear_score).unwrap_or(0),
                        // Yours from the game's own word when no roster
                        // names you, so a solo fight is ranked by CP too.
                        combat_power: with_own_cp(roster.map(|m| m.combat_power).unwrap_or(0), is_self, own_cp),
                        parse: None,
                        parse_now: None,
                        parse_cp: None,
                        parse_cp_now: None,
                    }
                })
                .collect();

            let mob_code = mob_data.get(&target_id).copied().unwrap_or(0);
            let boss_name = self.resolve_target_name(target_id);

            let job_ids: Vec<i32> = actors.iter()
                .filter(|a| a.job_id > 0)
                .map(|a| a.job_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let jobs: Vec<String> = actors.iter()
                .filter(|a| !a.job.is_empty() && a.job != "Unknown")
                .map(|a| a.job.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();

            let id = format!("auto_{}_{}", target_id, target_data.first_damage_time);

            // One known by its HP alone has no NPC code to say so.
            let is_train = self.npc_lookup.is_training_dummy(mob_code) || self.data_storage.is_dummy(target_id);
            let buffs = crate::combat::fight_buffs::for_fight(
                &self.data_storage,
                target_id,
                target_data.first_damage_time,
                target_data.last_damage_time,
                actors.iter().map(|a| a.actor_id),
            );
            // Every gauge that took a deduction in the fight, not only the
            // target's. A window still open is saved as missed, and stays
            // open here: this fight is saved again while it goes on.
            let stagger = self.data_storage.fight_stagger(target_data.first_damage_time, target_data.last_damage_time);
            let record = FightRecord {
                id,
                boss_name,
                target_id,
                start_time_ms: target_data.first_damage_time,
                duration_ms: battle_time,
                total_damage: target_data.total_damage,
                world_boss_observed_damage: self.world_boss_observations.get(&target_id)
                    .filter(|o| o.first_hit == target_data.first_damage_time
                        && o.last_hit == target_data.last_damage_time
                        && o.tracked_damage == target_data.total_damage as i64)
                    .map(|o| o.damage)
                    .filter(|&damage| damage > target_data.total_damage as i64),
                jobs,
                job_ids,
                details,
                actors,
                is_train,
                app_version: crate::entity::fight_record::APP_VERSION.to_string(),
                mob_code,
                dungeon_id: fight_dungeon(&self.npc_lookup, mob_code, roster_dungeon),
                // Your self record's, or unknown: never a guess (#128).
                server_id: self.data_storage.self_record_server(),
                buffs: Some(buffs),
                stagger: Some(stagger),
                local_actor_id: self.data_storage.local_player_id().and_then(|id| i32::try_from(id).ok()),
                killed: Some(self.data_storage.get_dead_entities().contains(&target_id)),
                max_hp_from_spawn: Some(self.data_storage.spawn_max_hp(target_id).is_some()),
                player_stats: self.data_storage.fight_stats(target_data.first_damage_time, target_data.last_damage_time),
                player_genus: self.data_storage.own_genus(),
                local_names: HashMap::new(),
            };
            // Each player's parse against the pools held now: a fight is
            // saved again as it goes, so the one kept is its end's.
            let mut record = record;
            // The party members' names before the record masked them, for
            // this PC's History (`FightHistoryManager` keeps them unless
            // Settings → Privacy says not to). Not yours, which is kept
            // whole, nor an unnamed actor's id.
            record.local_names = record
                .actors
                .iter()
                .filter(|a| a.actor_id != local_id)
                .filter_map(|a| {
                    let (nick, _) = record_actors.get(&a.actor_id)?;
                    let nick = nick.trim();
                    let named = !nick.is_empty() && !nick.bytes().all(|b| b.is_ascii_digit());
                    (named && nick != a.nickname).then(|| (a.actor_id, nick.to_string()))
                })
                .collect();
            let (ranks, cp_ranks) = (crate::ranks::current(record.server_id), crate::ranks::current_cp(record.server_id));
            crate::ranks::stamp_record(&mut record, ranks.as_deref(), cp_ranks.as_deref(), false);
            // Each player's character key, from their full name before the
            // record masked it: kept in memory for the upload, never in the
            // record or on disk (crate::char_keys).
            let keys: HashMap<i32, String> = record
                .actors
                .iter()
                .filter_map(|a| {
                    let (nick, _) = record_actors.get(&a.actor_id)?;
                    Some((a.actor_id, crate::char_keys::key(nick, a.server_id)?))
                })
                .collect();
            crate::char_keys::remember(&record.id, keys);

            if is_ended {
                self.saved_boss_targets.insert(target_id, target_data.last_damage_time);
            }
            records.push(record);
        }

        records
    }

    /// The buffs and debuffs of the fight on `target_id` so far, for Details
    /// on a live fight: the same tracks a saved fight keeps, on the actors the
    /// saved record would list; and its stagger windows, as a saved fight's.
    ///
    /// `shown`: every target Details shows together (All targets), whose
    /// timeline starts at the first of them. The stagger windows are those of
    /// that whole span, on its time: the gauge can be on another target than
    /// the first one listed (Shaman Kumbahum among his Brawlers, 2026-10-22).
    pub fn live_fight_buffs(&self, target_id: i32, shown: &[i32]) -> Option<crate::combat::fight_buffs::LiveFightBuffs> {
        let target = self.data_storage.get_target_snapshot_light(target_id)?;
        let (start, end) = (target.first_damage_time, target.last_damage_time.max(target.first_damage_time));
        let details = self.get_hover_details(target_id, None);
        let actors: HashSet<i32> = details.skills.iter().map(|s| s.actor_id).collect();
        let (mut span_start, mut span_end) = (start, end);
        for &id in shown {
            if let Some(t) = self.data_storage.get_target_snapshot_light(id) {
                span_start = span_start.min(t.first_damage_time);
                span_end = span_end.max(t.last_damage_time);
            }
        }
        Some(crate::combat::fight_buffs::LiveFightBuffs {
            target_id,
            start_time_ms: start,
            duration_ms: end - start,
            buffs: crate::combat::fight_buffs::for_fight(&self.data_storage, target_id, start, end, actors),
            stagger: self.data_storage.fight_stagger(span_start, span_end),
        })
    }

    pub fn get_details_context(&self) -> DetailsContext {
        // Light snapshot: this builds per-target/per-actor summaries only — the
        // per-hit timeline is fetched separately via get_target_details.
        let combat_data = self.data_storage.get_combat_snapshot_light();
        let nickname_data = self.data_storage.get_nicknames();
        let summon_data = self.data_storage.get_summon_data();
        let supporters = self.data_storage.supporters();
        let party_members = self.data_storage.get_party_members();
        let mob_hp_data = self.data_storage.get_mob_hp_data();
        let mob_data = self.data_storage.get_mob_data();
        // Each player's parse as the meter's rows show it (mark_parses, on
        // the last rows): the live Details list showed none, only saved
        // fights had them.
        type Parses = (Option<crate::ranks::Parse>, Option<crate::ranks::Parse>);
        let parses: HashMap<i32, Parses> = self
            .last_dps_snapshot
            .clone()
            .map(|mut rows| {
                self.mark_parses(&mut rows);
                rows.map.iter().map(|(&id, row)| (id, (row.parse, row.parse_cp))).collect()
            })
            .unwrap_or_default();

        let mut actor_meta: HashMap<i32, (String, String)> = HashMap::new();
        let mut targets = Vec::new();

        for (&target_id, target_data) in &combat_data {
            let mut actor_damage: HashMap<i32, i64> = HashMap::new();
            let canonical = build_nickname_canonical_map_from_aggregates(
                &target_data.actors.iter().map(|(&id, ad)| (id, ad.total_damage)).collect(),
                &summon_data,
                &nickname_data,
                self.data_storage.local_player_id().map(|v| v as i32),
            );

            for (&actor_id, actor_data) in &target_data.actors {
                let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
                if raw_uid <= 0 { continue; }
                let nickname = resolve_nickname(raw_uid, &nickname_data, &summon_data);
                let uid = *canonical.get(&nickname).unwrap_or(&raw_uid);
                *actor_damage.entry(uid).or_insert(0) += actor_data.total_damage;

                actor_meta.entry(uid).or_insert_with(|| {
                    (resolve_nickname(uid, &nickname_data, &summon_data), String::new())
                });

                if actor_meta.get(&uid).unwrap().1.is_empty() {
                    if let Some(job) = actor_data.job {
                        actor_meta.get_mut(&uid).unwrap().1 = job.class_name().to_string();
                    }
                }
            }

            // Orphan summon inference: merge true orphans (not known players) into
            // the same-class player when there is exactly one — an unambiguous
            // owner even if several such orphans share the class.
            let target_actor_ids: HashSet<i32> = actor_damage.keys().copied().collect();
            let known_players = self.data_storage.get_known_player_ids();
            let mut orphan_merges: Vec<(i32, i32)> = Vec::new();
            for (&uid, (_, job)) in &actor_meta {
                if !target_actor_ids.contains(&uid) { continue; }
                if summon_data.contains_key(&uid) { continue; }
                if nickname_data.contains_key(&uid) { continue; }
                if known_players.contains(&uid) { continue; }
                if job.is_empty() { continue; }
                let same_job: Vec<i32> = actor_meta.iter()
                    .filter(|(oid, (_, oj))| **oid != uid && *oj == *job
                        && nickname_data.contains_key(oid)
                        && target_actor_ids.contains(oid))
                    .map(|(oid, _)| *oid)
                    .collect();
                if same_job.len() == 1 {
                    orphan_merges.push((uid, same_job[0]));
                }
            }
            for (orphan, owner) in &orphan_merges {
                if let Some(dmg) = actor_damage.remove(orphan) {
                    *actor_damage.entry(*owner).or_insert(0) += dmg;
                }
                actor_meta.remove(orphan);
            }
            // Remove actors with no job and no nickname
            let remove_ids: Vec<i32> = actor_damage.keys()
                .filter(|id| {
                    actor_meta.get(id).is_some_and(|(_, job)| job.is_empty() && !nickname_data.contains_key(id))
                })
                .copied().collect();
            for id in remove_ids {
                actor_damage.remove(&id);
                actor_meta.remove(&id);
            }

            let target_name = if let Some(&code) = mob_data.get(&target_id) {
                self.npc_lookup.get_npc_name(code)
            } else {
                String::new()
            };

            targets.push(DetailsTargetSummary {
                target_id,
                target_name,
                max_hp: mob_hp_data.get(&target_id).copied().unwrap_or(0),
                battle_time: (target_data.last_damage_time - target_data.first_damage_time).max(0),
                last_damage_time: target_data.last_damage_time,
                total_damage: target_data.total_damage,
                actor_damage,
            });
        }

        let actors: Vec<DetailsActorSummary> = actor_meta.iter()
            .map(|(&id, (nick, job))| {
                let job_id = class_by_damage(
                    combat_data.values()
                        .flat_map(|td| td.actors.get(&id))
                        .flat_map(|ad| ad.skills.values())
                        .map(|sd| (sd.skill_code, sd.total_damage)),
                ).map_or(0, |jc| jc.class_prefix());
                // Aggregate per-actor stats
                let (mut party_heal, mut regen, mut dmg_recv, mut hits_recv) = (0i64, 0i64, 0i64, 0i32);
                    let mut received = crate::entity::details_context::ReceivedHits::default();
                for td in combat_data.values() {
                    if let Some(ad) = td.actors.get(&id) {
                        party_heal += ad.party_heal;
                        regen += ad.regen;
                        dmg_recv += ad.damage_received;
                        hits_recv += ad.hits_received;
                            received.add(ad.received);
                    }
                }
                DetailsActorSummary {
                    actor_id: id,
                    nickname: nick.clone(),
                    job: job.clone(),
                    job_id,
                    party_heal,
                    regen,
                    damage_received: dmg_recv,
                    hits_received: hits_recv,
                        received: Some(received),
                    // The live view is never uploaded: nothing here reads the
                    // identity a saved record keeps.
                    dbid: 0,
                    server_id: 0,
                    // Joined to the party roster as the meter rows are: the
                    // published roster is keyed by dbid, and by name alone no
                    // supporter ever turned gold here (2026-10-05).
                    is_supporter: supporters.contains(
                        nick,
                        party_members.get(nick.as_str()).map(|m| m.dbid).unwrap_or(0),
                        self.supporter_server(nick),
                    ),
                    // Same reason again: the live rows already show combat
                    // power from the roster; the saved record is where it
                    // has to persist.
                    level: 0,
                    gear_score: 0,
                    combat_power: 0,
                    parse: parses.get(&id).and_then(|p| p.0),
                    parse_now: None,
                    parse_cp: parses.get(&id).and_then(|p| p.1),
                    parse_cp_now: None,
                }
            })
            .collect();

        DetailsContext {
            current_target_id: self.data_storage.current_target(),
            targets,
            actors,
        }
    }

    pub fn get_target_details(&self, target_id: i32, actor_ids: Option<&[i32]>) -> TargetDetailsResponse {
        self.target_details(target_id, actor_ids, false).0
    }

    pub fn get_hover_details(&self, target_id: i32, actor_ids: Option<&[i32]>) -> TargetDetailsResponse {
        self.target_details(target_id, actor_ids, true).0
    }

    /// Whose row each attacker of `target_id` lands on in its details: the
    /// raw actor id a damage packet carries (a summon's own id, a stale id,
    /// one of two ids for one name) to the `actor_id` of the skill rows built
    /// from it. For a per-hit record that has to agree with the rows
    /// (`rederive::derive_hits`), worked out where the rows are, not again.
    pub fn target_attribution(&self, target_id: i32) -> HashMap<i32, i32> {
        self.target_details(target_id, None, false).1
    }

    /// The code a skill's row is filed under: a variant (the last four
    /// digits) folds into its base skill when the two share a name.
    pub fn row_skill_code(&self, raw_skill: i32) -> i32 {
        let base = raw_skill - (raw_skill % 10000);
        let base_name = self.skill_lookup.get_skill_name(base);
        if !base_name.is_empty() {
            let raw_name = self.skill_lookup.get_skill_name(raw_skill);
            if raw_name.is_empty() || raw_name == base_name { base } else { raw_skill }
        } else { raw_skill }
    }

    fn target_details(&self, target_id: i32, actor_ids: Option<&[i32]>, summary_only: bool) -> (TargetDetailsResponse, HashMap<i32, i32>) {
        let target = if summary_only {
            self.data_storage.get_target_snapshot_light(target_id)
        } else {
            self.data_storage.get_target_snapshot(target_id)
        };
        let target_data = match target.as_ref() {
            Some(td) => td,
            None => return (TargetDetailsResponse {
                target_id,
                max_hp: 0,
                total_target_damage: 0,
                battle_time: 0,
                start_time: 0,
                skills: Vec::new(),
                ping_history: Vec::new(),
                heal_skills: Vec::new(),
                deaths: None,
            }, HashMap::new()),
        };

        let summon_data = self.data_storage.get_summon_data();
        let nickname_data = self.data_storage.get_nicknames();
        let actor_damage_map: HashMap<i32, i64> = target_data.actors.iter()
            .map(|(&id, ad)| (id, ad.total_damage))
            .collect();
        let canonical = build_nickname_canonical_map_from_aggregates(&actor_damage_map, &summon_data, &nickname_data, self.data_storage.local_player_id().map(|v| v as i32));

        // Build orphan summon map
        let mut orphan_to_owner: HashMap<i32, i32> = HashMap::new();
        {
            let known_players = self.data_storage.get_known_player_ids();
            let mut actor_jobs: HashMap<i32, String> = HashMap::new();
            for (&actor_id, actor_data) in &target_data.actors {
                let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
                if raw_uid <= 0 { continue; }
                let uid = *canonical.get(&resolve_nickname(raw_uid, &nickname_data, &summon_data)).unwrap_or(&raw_uid);
                // The player's own class, never a summon's: which of a row's
                // entities came first was the map's order, and a summon's
                // class (its first skill's) then named the row.
                let own = actor_id == raw_uid;
                if !own && actor_jobs.contains_key(&uid) { continue; }
                if let Some(job) = actor_data.job {
                    actor_jobs.insert(uid, job.class_name().to_string());
                }
            }
            let scalars = self.data_storage.get_power_scalars();
            // Players who hit this target, as the rows they end up on.
            let player_ids: HashSet<i32> = target_data.actors.keys()
                .map(|&id| summon_resolver::resolve(id, &summon_data))
                .filter(|id| known_players.contains(id))
                .map(|id| *canonical.get(&resolve_nickname(id, &nickname_data, &summon_data)).unwrap_or(&id))
                .collect();
            // Distinct skills per row, for the rotation test below.
            let mut skill_sets: HashMap<i32, HashSet<i32>> = HashMap::new();
            for (&actor_id, actor_data) in &target_data.actors {
                let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
                if raw_uid <= 0 { continue; }
                let uid = *canonical.get(&resolve_nickname(raw_uid, &nickname_data, &summon_data)).unwrap_or(&raw_uid);
                skill_sets.entry(uid).or_default().extend(actor_data.skills.keys().map(|k| k.0));
            }
            let skills_of = |id: i32| skill_sets.get(&id).map_or(0, |s| s.len());
            let local_ids = self.resolve_local_ids(&summon_data);
            let mut seen = HashSet::new();
            for (&actor_id, actor_data) in &target_data.actors {
                let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
                if raw_uid <= 0 { continue; }
                if summon_data.contains_key(&raw_uid) || nickname_data.contains_key(&raw_uid) { continue; }
                if local_ids.as_ref().is_some_and(|ids| ids.contains(&raw_uid)) { continue; }
                // An actor that used a class's skills is filed as a player, and
                // so is a summon casting its owner's class skills: a
                // Spiritmaster's spirits use 16xxxxxx codes. Such an actor goes
                // only by power scalar, and only to a player with three times
                // its distinct skills, as in `get_dps`. Skipping them outright
                // left five spirits of a Spiritmaster whose spawns were before
                // the slice as rows of their own (2026-10-10, Krao Cave), while
                // the live meter merged them.
                let is_player = known_players.contains(&raw_uid);
                if !seen.insert(raw_uid) { continue; }
                // Use loose detection from any skill this actor used
                let job = actor_data.skills.keys()
                    .find_map(|&(sc, _)| JobClass::convert_from_skill_loose(sc))
                    .map(|j| j.class_name().to_string());
                if let Some(job) = job.as_ref().filter(|_| !is_player) {
                    let matching: Vec<i32> = actor_jobs.iter()
                        .filter(|(id, j)| **id != raw_uid && *j == job && nickname_data.contains_key(id))
                        .map(|(id, _)| *id)
                        .collect();
                    if matching.len() == 1 {
                        orphan_to_owner.insert(raw_uid, matching[0]);
                        continue;
                    }
                }
                // The power scalar, as in `get_dps`: with two players of a
                // class named, the class says nothing, and a spirit whose
                // skills name no class has none to go on. History showed
                // another Elementalist's spirits as their own rows, or folded
                // every spirit into one of the two (2026-10-03).
                let Some(mine) = scalars.get(&raw_uid).filter(|s| !s.is_empty()) else { continue };
                let my_skills = skills_of(raw_uid);
                if is_player && my_skills == 0 { continue; }
                let owners: Vec<i32> = player_ids.iter()
                    .copied()
                    .filter(|&id| {
                        id != raw_uid
                            && job.as_ref().is_none_or(|j| actor_jobs.get(&id) == Some(j))
                            && (!is_player || skills_of(id) >= 3 * my_skills)
                            && scalars.get(&id).is_some_and(|s| !s.is_disjoint(mine))
                    })
                    .collect();
                if owners.len() == 1 {
                    orphan_to_owner.insert(raw_uid, owners[0]);
                }
            }

            // In an instance, an actor of a class only one party member has
            // is that member or their summon. Slices from older meters carry
            // no spawn packets, lost track of the local player's id, and tie
            // names to stale ids, so neither the names nor the scalar above can
            // place them: one Vakron log kept 14 rows of a Sorcerer's summons
            // and the uploader split in two (2026-10-05).
            let mut rows: HashMap<i32, (String, HashSet<i32>, i64)> = HashMap::new();
            for (&actor_id, actor_data) in &target_data.actors {
                let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
                if raw_uid <= 0 || orphan_to_owner.contains_key(&raw_uid) { continue; }
                let job = actor_data.job
                    .or_else(|| actor_data.skills.keys()
                        .find_map(|&(sc, _)| JobClass::convert_from_skill_loose(sc)))
                    .map(|j| j.class_name().to_string())
                    .unwrap_or_default();
                let row = rows.entry(raw_uid).or_insert_with(|| (String::new(), HashSet::new(), 0));
                // The player's own entity names the row's class; a summon only
                // when nothing else does. It was whichever came first in the
                // map, so half the derives of one slice took a Sorcerer's row
                // for a Gladiator's and the instance rule folded the party's
                // Gladiator into it (two logs, 2026-12-14).
                if row.0.is_empty() || (actor_id == raw_uid && !job.is_empty()) { row.0 = job; }
                row.1.extend(actor_data.skills.keys().map(|k| k.0));
                row.2 += actor_data.total_damage;
            }
            let rows: Vec<(i32, String, usize, i64)> = rows.into_iter()
                .map(|(id, (job, skills, damage))| (id, job, skills.len(), damage))
                .collect();
            if let Some(owners) = self.instance_class_owners(self.target_dungeon(target_id), &rows) {
                for (id, job, _, _) in &rows {
                    if let Some(&owner) = owners.get(job) {
                        if owner != *id {
                            orphan_to_owner.insert(*id, owner);
                        }
                    }
                }
            }
        }

        // Build expanded actor ID set for filtering
        let filter_uids: Option<HashSet<i32>> = actor_ids.map(|ids| {
            let canonical_ids: HashSet<i32> = ids.iter()
                .map(|&id| {
                    let nick = resolve_nickname(id, &nickname_data, &summon_data);
                    *canonical.get(&nick).unwrap_or(&id)
                })
                .collect();
            let mut expanded = HashSet::from_iter(ids.iter().copied());
            for (&actor_id, _) in &target_data.actors {
                let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
                if raw_uid <= 0 { continue; }
                let remapped = *orphan_to_owner.get(&raw_uid).unwrap_or(&raw_uid);
                let nick = resolve_nickname(remapped, &nickname_data, &summon_data);
                let uid = *canonical.get(&nick).unwrap_or(&remapped);
                if canonical_ids.contains(&uid) {
                    expanded.insert(raw_uid);
                }
            }
            for (&orphan, &owner) in &orphan_to_owner {
                let nick = resolve_nickname(owner, &nickname_data, &summon_data);
                let uid = *canonical.get(&nick).unwrap_or(&owner);
                if canonical_ids.contains(&uid) {
                    expanded.insert(orphan);
                }
            }
            expanded
        });

        // Build skill entries from aggregates (no packet iteration!)
        let mut skill_map: HashMap<(i32, i32), DetailSkillEntry> = HashMap::new();
        let fight_start = target_data.first_damage_time;
        let mut uid_of: HashMap<i32, i32> = HashMap::new();

        for (&actor_id, actor_data) in &target_data.actors {
            let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
            if raw_uid <= 0 { continue; }

            if let Some(ref filter) = filter_uids {
                if !filter.contains(&raw_uid) { continue; }
            }

            let remapped = *orphan_to_owner.get(&raw_uid).unwrap_or(&raw_uid);
            let nickname = resolve_nickname(remapped, &nickname_data, &summon_data);
            let uid = *canonical.get(&nickname).unwrap_or(&remapped);
            uid_of.insert(actor_id, uid);

            for (&(raw_skill, is_dot), skill_data) in &actor_data.skills {
                // Normalize skill code
                let skill_code = self.row_skill_code(raw_skill);

                let dot_offset = if is_dot { 1_000_000_000 } else { 0 };
                let key = (uid, skill_code + dot_offset);
                let mut skill_name = self.skill_lookup.lookup_skill_name(skill_code);
                if is_dot && !skill_name.is_empty() {
                    skill_name = format!("{} - DOT", skill_name);
                }
                let job = JobClass::convert_from_skill(skill_code)
                    .map(|j| j.class_name().to_string())
                    .unwrap_or_default();

                let entry = skill_map.entry(key).or_insert_with(|| DetailSkillEntry {
                    actor_id: uid,
                    code: skill_code,
                    name: skill_name,
                    time: 0,
                    dmg: 0,
                    multi_hit_count: 0,
                    multi_hit_damage: 0,
                    multi_hit_hits: 0,
                    min_dmg: i32::MAX,
                    max_dmg: 0,
                    crit: 0,
                    shield_block: 0,
                    parry: 0,
                    back: 0,
                    frontal: 0,
                    perfect: 0,
                    double: 0,
                    iron_wall: 0,
                    regeneration: 0,
                    perfect_block: 0,
                    miss: 0,
                    resist: 0,
                    regen: 0,
                    job,
                    is_dot,
                    hit_timestamps: Vec::new(),
                    specs: skill_data.spec_flags.to_vec(),
                });

                entry.time += skill_data.hit_count;
                // saturating: damage sums are i32 and can exceed i32::MAX across
                // a long fight / many actors — avoid overflow panic (debug) and
                // wrap-to-negative (release).
                entry.dmg = entry.dmg.saturating_add(skill_data.total_damage);
                entry.multi_hit_count += skill_data.multi_hit_count;
                entry.multi_hit_damage = entry.multi_hit_damage.saturating_add(skill_data.multi_hit_damage);
                entry.multi_hit_hits += skill_data.multi_hit_hits;
                if skill_data.min_damage < entry.min_dmg { entry.min_dmg = skill_data.min_damage; }
                if skill_data.max_damage > entry.max_dmg { entry.max_dmg = skill_data.max_damage; }
                entry.crit += skill_data.crit_count;
                entry.back += skill_data.back_count;
                entry.frontal += skill_data.frontal_count;
                entry.shield_block += skill_data.shield_block_count;
                entry.parry += skill_data.parry_count;
                entry.perfect += skill_data.perfect_count;
                entry.double += skill_data.double_count;
                entry.iron_wall += skill_data.iron_wall_count;
                entry.regeneration += skill_data.regeneration_count;
                entry.perfect_block += skill_data.perfect_block_count;
                entry.miss += skill_data.miss_count;
                entry.resist += skill_data.resist_count;
                entry.regen = entry.regen.saturating_add(skill_data.heal_amount);
                // Add timestamps relative to fight start
                for &ts in &skill_data.hit_timestamps {
                    entry.hit_timestamps.push(ts - fight_start);
                }
                // Merge spec flags
                for (i, &flag) in skill_data.spec_flags.iter().enumerate() {
                    if flag && i < entry.specs.len() { entry.specs[i] = true; }
                }
            }
        }

        // Fix min_dmg sentinel
        for entry in skill_map.values_mut() {
            if entry.min_dmg == i32::MAX { entry.min_dmg = 0; }
        }

        if summary_only {
            return (TargetDetailsResponse {
                target_id,
                max_hp: 0,
                total_target_damage: target_data.total_damage,
                battle_time: (target_data.last_damage_time - target_data.first_damage_time).max(0),
                start_time: fight_start,
                skills: skill_map.into_values().collect(),
                ping_history: Vec::new(),
                heal_skills: Vec::new(),
                deaths: None,
            }, uid_of);
        }

        // Healing done this segment, per healer/skill. Keyed by the canonical actor
        // (same nickname/orphan resolution as damage). Reuses DetailSkillEntry:
        // dmg = heal amount, time = tick count, is_dot = HoT.
        let mut heal_map: HashMap<(i32, i32), DetailSkillEntry> = HashMap::new();
        // Under a Train time limit a dummy fight is the player's alone: no one
        // else's heals (the saved fight's players come from these too).
        let own_only = (self.data_storage.train_limit_on() && self.data_storage.is_dummy(target_id))
            .then(|| self.data_storage.local_player_id().map(|id| id as i32));
        // The fight's window, which the heals counted must fall in.
        let (from, to) = (target_data.first_damage_time, target_data.last_damage_time);
        for (&actor_id, skills) in &self.data_storage.get_heal_snapshot() {
            let raw_uid = summon_resolver::resolve(actor_id, &summon_data);
            if raw_uid <= 0 { continue; }
            if own_only.is_some_and(|me| me != Some(raw_uid)) { continue; }
            let remapped = *orphan_to_owner.get(&raw_uid).unwrap_or(&raw_uid);
            let nickname = resolve_nickname(remapped, &nickname_data, &summon_data);
            let uid = *canonical.get(&nickname).unwrap_or(&remapped);
            if let Some(ref filter) = filter_uids {
                if !filter.contains(&uid) { continue; }
            }
            for (&(skill_code, is_hot), hd) in skills {
                // Only the heals inside this fight's window count: healing is
                // kept for the whole session, so the totals used to include
                // every heal since the last reset (777 ticks for both bosses of
                // the 2026-10-02 capture). Their times, from the fight's first
                // hit as damage's are, feed HEAL's HPS chart and cast lanes.
                //
                // A skill with no heal in the window gets no row at all. Its
                // empty row used to stay, and a row is what makes a healer one
                // of the fight's players (`snapshot_boss_fights_inner`): a
                // two-player Krao Cave kill was saved with 115 players, 113 of
                // them seen healing in the open world earlier that evening
                // (1,204 heal rows, nearly all zero; 2026-11-17).
                let mut ticks = hd.ticks.iter().filter(|(t, _)| *t >= from && *t <= to).peekable();
                if ticks.peek().is_none() {
                    continue;
                }
                let mut skill_name = self.skill_lookup.lookup_skill_name(skill_code);
                if is_hot && !skill_name.is_empty() {
                    skill_name = format!("{} - HoT", skill_name);
                }
                let job = JobClass::convert_from_skill(skill_code)
                    .map(|j| j.class_name().to_string())
                    .unwrap_or_default();
                let key = (uid, skill_code + if is_hot { 1_000_000_000 } else { 0 });
                let entry = heal_map.entry(key).or_insert_with(|| DetailSkillEntry {
                    actor_id: uid,
                    code: skill_code,
                    name: skill_name,
                    time: 0,
                    dmg: 0,
                    multi_hit_count: 0,
                    multi_hit_damage: 0,
                    multi_hit_hits: 0,
                    min_dmg: 0,
                    max_dmg: 0,
                    crit: 0,
                    shield_block: 0,
                    parry: 0,
                    back: 0,
                    frontal: 0,
                    perfect: 0,
                    double: 0,
                    iron_wall: 0,
                    regeneration: 0,
                    perfect_block: 0,
                    miss: 0,
                    resist: 0,
                    regen: 0,
                    job,
                    is_dot: is_hot,
                    hit_timestamps: Vec::new(),
                    specs: Vec::new(),
                });
                let mut healed: i64 = 0;
                for &(t, amount) in ticks {
                    healed += amount;
                    entry.time += 1;
                    entry.hit_timestamps.push(t - from);
                }
                entry.dmg = entry.dmg.saturating_add(healed.min(i32::MAX as i64) as i32);
            }
        }

        let battle_time = (target_data.last_damage_time - target_data.first_damage_time).max(0);

        let ping_history = self.ping_tracker.get_ping_history(
            target_data.first_damage_time, target_data.last_damage_time
        ).into_iter()
            .map(|(ts, ping)| PingPoint { ts_ms: ts - fight_start, ping_ms: ping })
            .collect();

        // The players who died while the fight went on, or just after its last
        // hit (a wipe), each under the id its rows use. A monster's death is
        // left out: only a known player or a named actor is a player.
        let known_players = self.data_storage.get_known_player_ids();
        let deaths = self
            .data_storage
            .deaths_between(target_data.first_damage_time, target_data.last_damage_time + DEATH_GRACE_MS)
            .into_iter()
            .filter(|(id, _, _)| known_players.contains(id) || nickname_data.contains_key(id))
            .map(|(id, t, revived)| {
                let uid = *orphan_to_owner.get(&id).unwrap_or(&id);
                let uid = *canonical.get(&resolve_nickname(uid, &nickname_data, &summon_data)).unwrap_or(&uid);
                DeathPoint {
                    actor_id: uid,
                    ts_ms: (t - fight_start).min(battle_time),
                    // Back up after the fight ended: down to its end.
                    revived_ms: revived.map(|r| r - fight_start).filter(|&r| r <= battle_time),
                }
            })
            .collect();

        (TargetDetailsResponse {
            target_id,
            max_hp: self.data_storage.get_mob_hp_data().get(&target_id).copied().unwrap_or(0),
            total_target_damage: target_data.total_damage,
            battle_time,
            start_time: target_data.first_damage_time,
            skills: skill_map.into_values().collect(),
            ping_history,
            heal_skills: heal_map.into_values().collect(),
            deaths: Some(deaths),
        }, uid_of)
    }
}

fn resolve_nickname(uid: i32, nicknames: &HashMap<i32, String>, summon_data: &HashMap<i32, i32>) -> String {
    if let Some(name) = nicknames.get(&uid) {
        return name.clone();
    }
    let resolved = summon_resolver::resolve(uid, summon_data);
    if let Some(name) = nicknames.get(&resolved) {
        return name.clone();
    }
    uid.to_string()
}

/// The instance a fight on NPC `mob_code` was in, given the one the party
/// roster last named (`roster`, 0 for none).
///
/// The NPC table names the instance of 563 bosses, and that wins: the roster
/// is not sent again after a load inside an instance until well after a fight
/// can be over, and it never says when you have left one. Any other boss
/// keeps the roster's id.
///
/// Checked on replays (2026-10-05): the last boss of a 600011 run, fought
/// after a teleport and before the roster came back, keeps 600011, which
/// clearing the id on every load (PR #25) lost. On the 2,080 uploaded logs it
/// gives 134 a dungeon they lacked and moves 57 off a stale one (Urugugu
/// bosses filed under Vakron Sky Island). It does not clear a dungeon for a
/// boss the table leaves unplaced: the table misses bosses of instances it
/// otherwise covers (Vakron, in 175 logs of Vakron Sky Island), so "not one
/// of that instance's bosses" cannot be told from "not in an instance".
fn fight_dungeon(npcs: &NpcLookup, mob_code: i32, roster: i32) -> i32 {
    npcs.dungeon_of(mob_code).unwrap_or(roster)
}

/// An actor's class, by which class's skills did the most damage (each skill
/// counts at least 1, so a class seen only in heals still counts), then the
/// lower class id. Not the first skill that names a class: skills come in a
/// HashMap's order, and one stray code of another class then decided it, so a
/// player's class flipped between derives of the same slice (2026-10-17).
fn class_by_damage(skills: impl Iterator<Item = (i32, i32)>) -> Option<JobClass> {
    let mut by_class: std::collections::BTreeMap<i32, (i64, JobClass)> = std::collections::BTreeMap::new();
    for (code, dmg) in skills {
        if let Some(job) = JobClass::convert_from_skill(code) {
            by_class.entry(job.class_prefix()).or_insert((0, job)).0 += i64::from(dmg.max(0)) + 1;
        }
    }
    by_class.into_iter()
        .max_by_key(|&(prefix, (dmg, _))| (dmg, std::cmp::Reverse(prefix)))
        .map(|(_, (_, job))| job)
}

fn build_nickname_canonical_map_from_aggregates(
    actor_damage: &HashMap<i32, i64>,
    summon_data: &HashMap<i32, i32>,
    nickname_data: &HashMap<i32, String>,
    local_player_id: Option<i32>,
) -> HashMap<String, i32> {
    let mut nickname_damage: HashMap<String, HashMap<i32, i64>> = HashMap::new();

    for (&actor_id, &damage) in actor_damage {
        let uid = summon_resolver::resolve(actor_id, summon_data);
        if uid <= 0 { continue; }
        let nickname = resolve_nickname(uid, nickname_data, summon_data);
        *nickname_damage.entry(nickname).or_default().entry(uid).or_insert(0) += damage;
    }

    let mut result = HashMap::new();
    for (nickname, id_damage) in &nickname_damage {
        // Pin the local player's row to their bound id so it doesn't oscillate
        // between co-existing self-ids as damage accumulates (which made the
        // frontend re-bind and thrash the meter).
        if let Some(lid) = local_player_id {
            if id_damage.contains_key(&lid) {
                result.insert(nickname.clone(), lid);
                continue;
            }
        }
        // Most damage, then the lower id: never the map's order, which differs
        // from one map to the next and flipped rows between derives.
        let pick = |only_owner: bool| id_damage.iter()
            .filter(|(id, _)| !only_owner || nickname_data.get(id).is_some_and(|n| n == nickname))
            .max_by_key(|&(&id, &d)| (d, std::cmp::Reverse(id)))
            .map(|(&id, _)| id);
        let canonical = pick(true).or_else(|| pick(false));
        if let Some(id) = canonical {
            result.insert(nickname.clone(), id);
        }
    }
    result
}

/// A row's or a record actor's combat power: the roster's when it gave one,
/// else, for yours, the one the game stated for you.
fn with_own_cp(roster_cp: i64, is_self: bool, own: Option<i64>) -> i64 {
    if roster_cp > 0 || !is_self {
        roster_cp
    } else {
        own.unwrap_or(roster_cp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::damage_packet::ParsedDamagePacket;

    #[test]
    fn a_solo_row_takes_your_own_combat_power_and_is_ranked_by_it() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        storage.set_local_character_name(Some("Naicha".into()));
        storage.append_nickname(2259, "Naicha");
        storage.append_nickname(2260, "Faffy");
        storage.note_self_combat_power("Naicha", 141_421);
        storage.append_damage(hit(2259, 50_000, 1_000));
        storage.append_damage(hit(2260, 50_000, 1_100));
        let mut calc = meter(&storage);
        calc.set_target_selection_mode("lastHitByMe");
        let rows = calc.get_dps();
        // No roster: yours from the game's word, nobody else's.
        assert_eq!(rows.map.get(&2259).map(|r| r.combat_power), Some(141_421));
        assert_eq!(rows.map.get(&2260).map(|r| r.combat_power), Some(0));
        // That CP gives a parse by CP (on the trend: the pool's middle).
        let pools = crate::ranks::CpRanks::parse(
            br#"{"v":2,"pools":{"1:2":{"11":{"t":[[100000,100000],[200000,400000]],"r":[-300,-200,-100,0,100,200,300]}}}}"#,
        )
        .unwrap();
        let cp = rows.map[&2259].combat_power;
        assert_eq!(pools.parse_for(1, 2, 11, cp, 200_000.0, 1.0, 1.0, 1).and_then(|p| p.pct), Some(50));
        // A roster's CP is never overridden; others never take yours.
        assert_eq!(with_own_cp(90_000, true, Some(141_421)), 90_000);
        assert_eq!(with_own_cp(0, false, Some(141_421)), 0);
        assert_eq!(with_own_cp(0, true, None), 0);
    }

    /// Members who leave the party after the boss falls keep their gear
    /// score and combat power on the meter, as the saved fight keeps them:
    /// three of a Fire Temple party left 12 s after the kill, and their rows
    /// lost their CP and their parse by CP (2027-01-01).
    #[test]
    fn members_who_leave_after_the_kill_keep_their_combat_power() {
        use crate::combat::data_storage::PartyMember;
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        storage.set_local_character_name(Some("Naicha".into()));
        storage.append_nickname_authoritative(2259, "Naicha");
        storage.append_nickname_authoritative(2260, "Faffy");
        let naicha = || ("Naicha".to_string(), PartyMember { slot: 1, gear_score: 2_472, combat_power: 148_436, ..Default::default() });
        let oppi = || ("Oppi".to_string(), PartyMember { slot: 3, gear_score: 2_845, combat_power: 137_942, ..Default::default() });
        let faffy = ("Faffy".to_string(), PartyMember { slot: 2, gear_score: 2_385, combat_power: 96_774, ..Default::default() });
        storage.set_party_roster(vec![naicha(), faffy, oppi()], true);
        storage.append_damage(hit(2259, 50_000, 1_000));
        storage.append_damage(hit(2260, 50_000, 1_100));
        let mut calc = meter(&storage);
        calc.set_target_selection_mode("lastHitByMe");
        assert_eq!(calc.get_dps().map.get(&2260).map(|r| r.combat_power), Some(96_774));

        // Faffy leaves: out of the party, but their row keeps what it had.
        storage.set_party_roster(vec![naicha(), oppi()], true);
        assert!(!storage.get_party_members().contains_key("Faffy"));
        let rows = calc.get_dps();
        assert_eq!(rows.map.get(&2260).map(|r| (r.combat_power, r.gear_score)), Some((96_774, 2_385)));
        assert_eq!(rows.map.get(&2259).map(|r| r.combat_power), Some(148_436));
    }

    /// Two bosses at once, the party split between them: Boss mode stays on
    /// the one you fight (a Fire Temple run of 2027-01-01 changed 48 times
    /// in 39 s), moves on when you do or when it falls, and with you hitting
    /// neither keeps the one shown while it is fought.
    #[test]
    fn boss_mode_stays_on_the_boss_you_fight() {
        use crate::combat::data_storage::PartyMember;
        let (ignus, rotan) = (38_369, 114_483);
        let setup = || {
            let npcs = Arc::new(NpcLookup::new());
            npcs.load_from_json(r#"{"2300311": {"name": "Red Spark Ignus", "isBoss": true},
                                    "2300310": {"name": "Silver Blade Rotan", "isBoss": true}}"#);
            let storage = Arc::new(DataStorage::new());
            storage.set_local_player_id(Some(12_968));
            storage.append_nickname_authoritative(12_968, "Naicha");
            storage.append_nickname_authoritative(12_636, "Oppi");
            storage.append_nickname_authoritative(14_577, "Faffy");
            storage.set_party_roster(vec![
                ("Naicha".into(), PartyMember { slot: 1, ..Default::default() }),
                ("Oppi".into(), PartyMember { slot: 2, ..Default::default() }),
                ("Faffy".into(), PartyMember { slot: 3, ..Default::default() }),
            ], true);
            storage.append_mob(ignus, 2300311);
            storage.append_mob(rotan, 2300310);
            let calc = DpsCalculator::new(storage.clone(), Arc::new(SkillLookup::new()), npcs, Arc::new(PingTracker::new()));
            (storage, calc)
        };
        let (storage, mut calc) = setup();
        let mut shown = |at: i64, actor: i32, target: i32| {
            storage.append_damage(hit(actor, target, at));
            calc.get_dps().target_id
        };

        // You on Ignus; Oppi's hit on Rotan lands after each of yours.
        for i in 0..10 {
            assert_eq!(shown(1_000 + i * 500, 12_968, ignus), ignus);
            assert_eq!(shown(1_100 + i * 500, 12_636, rotan), ignus, "Oppi's hit at {}", 1_100 + i * 500);
        }
        // One area hit of yours on both: still Ignus.
        shown(6_000, 12_968, rotan);
        assert_eq!(shown(6_000, 12_968, ignus), ignus);
        // You turn to Rotan: it shows once Ignus has had none of yours for 2 s.
        assert_eq!(shown(7_000, 12_968, rotan), ignus);
        assert_eq!(shown(8_100, 12_968, rotan), rotan);
        // And back, by the same rule.
        assert_eq!(shown(9_000, 12_968, ignus), rotan);
        assert_eq!(shown(10_200, 12_968, ignus), ignus);
        // Ignus falls: Rotan at once, whoever hits it.
        storage.mark_entity_dead(ignus);
        assert_eq!(shown(10_300, 12_636, rotan), rotan);

        // A healer hitting neither: the boss shown stays while it is fought.
        let (storage, mut calc) = setup();
        let mut shown = |at: i64, actor: i32, target: i32| {
            storage.append_damage(hit(actor, target, at));
            calc.get_dps().target_id
        };
        assert_eq!(shown(1_000, 12_636, ignus), ignus);
        for i in 0..6 {
            assert_eq!(shown(1_100 + i * 300, 14_577, rotan), ignus);
            assert_eq!(shown(1_200 + i * 300, 12_636, ignus), ignus);
        }
        // Nobody on Ignus for 2 s: Rotan.
        assert_eq!(shown(4_800, 14_577, rotan), rotan);
    }

    fn hit(actor: i32, target: i32, at: i64) -> ParsedDamagePacket {
        let mut p = ParsedDamagePacket::new();
        p.set_actor_id(actor);
        p.set_target_id(target);
        p.set_skill_code(11010000);
        p.set_damage(500);
        p.set_timestamp(at);
        p
    }

    fn meter(storage: &Arc<DataStorage>) -> DpsCalculator {
        DpsCalculator::new(storage.clone(), Arc::new(SkillLookup::new()),
            Arc::new(NpcLookup::new()), Arc::new(PingTracker::new()))
    }

    fn assert_hover_matches_full(calc: &DpsCalculator, target: i32, actors: Option<&[i32]>) {
        let mut full = calc.get_target_details(target, actors);
        let mut summary = calc.get_hover_details(target, actors);
        assert!(summary.skills.iter().all(|s| s.hit_timestamps.is_empty()));
        assert!(summary.heal_skills.is_empty());
        assert!(summary.ping_history.is_empty());
        full.max_hp = 0;
        full.heal_skills.clear();
        full.ping_history.clear();
        full.deaths = None;
        for skill in &mut full.skills { skill.hit_timestamps.clear(); }
        full.skills.sort_by_key(|s| (s.actor_id, s.code, s.is_dot));
        summary.skills.sort_by_key(|s| (s.actor_id, s.code, s.is_dot));
        assert_eq!(serde_json::to_value(full).unwrap(), serde_json::to_value(summary).unwrap());
    }

    #[test]
    fn hover_omits_timelines_without_changing_damage_or_actor_filtering() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        storage.append_damage(hit(2259, 50_000, 1_000));
        storage.append_damage(hit(2259, 50_000, 1_100));
        storage.append_damage(hit(2260, 50_000, 1_200));
        storage.append_damage(hit(2259, 50_001, 1_300));
        let mut dot = hit(2259, 50_000, 1_400);
        dot.set_dot(true);
        storage.append_damage(dot);
        let calc = meter(&storage);
        assert!(calc.get_hover_details(50_000, Some(&[2259])).skills.iter().any(|s| s.is_dot));
        assert!(!calc.get_target_details(50_000, Some(&[2259])).skills[0].hit_timestamps.is_empty());
        for actors in [None, Some(&[2259][..]), Some(&[2260][..]), Some(&[999][..])] {
            assert_hover_matches_full(&calc, 50_000, actors);
        }
        assert_hover_matches_full(&calc, 99999, None);
        // Reading the summary must not strip the stored timeline.
        assert_eq!(calc.get_target_details(50_000, Some(&[2259])).skills.iter()
            .find(|s| !s.is_dot).unwrap().hit_timestamps.len(), 2);
    }

    #[test]
    fn a_party_members_deaths_and_revives_are_marked_and_a_monsters_or_a_later_ones_are_not() {
        let storage = Arc::new(DataStorage::new());
        storage.append_nickname(2259, "Naicha");
        storage.append_nickname(2260, "Faffy");
        storage.append_damage(hit(2259, 50_000, 1_000));
        storage.append_damage(hit(2260, 50_000, 9_000));
        let at = |ms| crate::clock::set_override(Some(ms));
        at(2_000);
        storage.note_hp(2259, 5_000);
        storage.note_hp(2260, 5_000);
        at(4_000);
        storage.note_hp(2259, 0); // Naicha dies (HP to 0) ...
        at(4_500);
        storage.note_hp(2259, 0); // ... (still down: no second death)
        at(6_000);
        storage.note_hp(2259, 2_500); // ... and is revived
        at(5_000);
        storage.mark_entity_dead(50_001); // a monster
        at(8_500);
        storage.note_hp(2260, 0); // Faffy dies and stays down
        at(30_000);
        storage.note_hp(2259, 0); // long after: another fight's
        crate::clock::set_override(None);
        let deaths = meter(&storage).get_target_details(50_000, None).deaths.unwrap();
        assert_eq!(deaths, vec![
            DeathPoint { actor_id: 2259, ts_ms: 3_000, revived_ms: Some(5_000) },
            DeathPoint { actor_id: 2260, ts_ms: 7_500, revived_ms: None },
        ]);
        // A summary carries none, so its count reads as unknown, not 0.
        assert!(meter(&storage).get_hover_details(50_000, None).deaths.is_none());
    }

    #[test]
    fn independent_details_reader_matches_live_calculator_and_ignores_unrelated_hits() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        storage.append_damage(hit(2259, 50_000, 1_000));
        let mut live = meter(&storage);
        live.get_dps();
        let reader = meter(&storage);
        assert_eq!(serde_json::to_value(reader.get_details_context()).unwrap(),
            serde_json::to_value(live.get_details_context()).unwrap());
        let before = serde_json::to_value(reader.get_target_details(50_000, Some(&[2259]))).unwrap();
        for target in 50_001..50_065 {
            for i in 0..100 { storage.append_damage(hit(2259, target, 2_000 + i)); }
        }
        assert_eq!(serde_json::to_value(reader.get_target_details(50_000, Some(&[2259]))).unwrap(), before);
        let snapshot = storage.get_target_snapshot(50_000).unwrap();
        assert_eq!(snapshot.actors.values().flat_map(|a| a.skills.values())
            .map(|s| s.hit_timestamps.len()).sum::<usize>(), 1);
        assert!(storage.get_target_snapshot(99999).is_none());
        live.restart_target_selection(true);
        assert_eq!(reader.get_details_context().current_target_id, live.get_details_context().current_target_id);
    }

    #[test]
    #[ignore = "manual synthetic hover resource benchmark"]
    fn hover_resource_benchmark() {
        use std::hint::black_box;
        use std::time::Instant;
        for hits_per_target in [1_000, 10_000] {
            let storage = Arc::new(DataStorage::new());
            storage.set_local_player_id(Some(2259));
            for target in 50_000..50_064 {
                for i in 0..hits_per_target {
                    let mut packet = hit(2259, target, 1_000 + i);
                    packet.set_skill_code(11_010_000 + (i as i32 % 20) * 10_000);
                    storage.append_damage(packet);
                }
            }
            let snapshot = storage.get_combat_snapshot();
            assert_eq!(snapshot.len(), 64);
            let timestamps: usize = snapshot.values().flat_map(|t| t.actors.values())
                .flat_map(|a| a.skills.values()).map(|s| s.hit_timestamps.len()).sum();
            assert_eq!(timestamps, 64 * hits_per_target as usize);
            drop(snapshot);
            let calc = meter(&storage);
            assert_hover_matches_full(&calc, 50_000, Some(&[2259]));
            for summary in [false, true] {
                let start = Instant::now();
                let mut bytes = 0;
                for _ in 0..200 {
                    let details = if summary { calc.get_hover_details(50_000, Some(&[2259])) }
                        else { calc.get_target_details(50_000, Some(&[2259])) };
                    let json = serde_json::to_vec(&details).unwrap();
                    bytes = json.len();
                    black_box(json);
                }
                eprintln!("hits_per_target={hits_per_target} summary={summary} requests=200 elapsed_us={} response_bytes={bytes}", start.elapsed().as_micros());
            }
        }
    }

    #[test]
    fn displayed_rows_keep_their_detail_targets_until_reset() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        storage.append_damage(hit(2259, 50_000, 1_000));
        let mut calc = meter(&storage);
        calc.set_target_selection_mode("lastHitByMe");
        let shown = calc.get_dps();
        assert_eq!(shown.detail_target_ids, vec![50_000]);
        assert!(!calc.get_target_details(50_000, Some(&[2259])).skills.is_empty());

        calc.set_target_selection_mode("trainTargets");
        let retained = calc.get_dps();
        assert_eq!(retained.target_id, 0);
        assert!(!retained.map.is_empty());
        assert_eq!(retained.detail_target_ids, vec![50_000]);

        calc.restart_target_selection(true);
        let reset = calc.get_dps();
        assert!(reset.map.is_empty());
        assert!(reset.detail_target_ids.is_empty());
    }

    #[test]
    fn all_targets_exposes_each_target_behind_the_displayed_damage() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        storage.append_damage(hit(2259, 50_000, 1_000));
        storage.append_damage(hit(2259, 60_000, 2_000));
        let mut calc = meter(&storage);
        calc.set_target_selection_mode("allTargets");
        let shown = calc.get_dps();
        assert_eq!(shown.target_id, 0);
        assert!(!shown.map.is_empty());
        assert_eq!(shown.detail_target_ids, vec![50_000, 60_000]);
    }

    /// A party of a Spiritmaster, a Cleric and two Gladiators, by class.
    fn roster(storage: &DataStorage) {
        use crate::combat::data_storage::PartyMember;
        use crate::entity::job_class::JobClass;
        let member = |slot, job| PartyMember { slot, job: Some(job), ..Default::default() };
        storage.set_party_roster(vec![
            ("TieuPhung".into(), member(1, JobClass::Elementalist)),
            ("Bong".into(), member(2, JobClass::Cleric)),
            ("Glad1".into(), member(3, JobClass::Gladiator)),
            ("Glad2".into(), member(4, JobClass::Gladiator)),
        ], true);
    }

    /// `skills` distinct skills of a class (prefix: 16 Spiritmaster, 17 Cleric,
    /// 11 Gladiator) from `actor` on `target`.
    fn rotation(storage: &DataStorage, actor: i32, target: i32, prefix: i32, skills: i32) {
        for i in 0..skills {
            let mut p = hit(actor, target, 1_000 + i as i64);
            p.set_skill_code(prefix * 1_000_000 + (i + 1) * 10_000);
            storage.append_damage(p);
        }
    }

    #[test]
    fn in_an_instance_an_actor_goes_to_the_one_party_member_of_its_class() {
        let storage = Arc::new(DataStorage::new());
        storage.set_current_dungeon(600_072);
        roster(&storage);
        rotation(&storage, 1490, 50_000, 16, 8);           // the Spiritmaster
        rotation(&storage, 5886, 50_000, 17, 8);           // the Cleric, under a new id
        rotation(&storage, 5844, 50_000, 17, 1);           // ...and its old one
        rotation(&storage, 7001, 50_000, 11, 8);           // two Gladiators
        rotation(&storage, 7002, 50_000, 11, 8);
        let mut spirit = hit(34_784, 50_000, 1_500);        // a spirit, owner never seen
        spirit.set_skill_code(16_130_004);
        storage.append_damage(spirit);
        let mut aura = hit(17_001, 50_000, 1_600);          // a Divine Aura
        aura.set_skill_code(17_150_000);
        storage.append_damage(aura);
        let mut stray = hit(119, 50_000, 1_700);            // a Gladiator-class summon
        stray.set_skill_code(11_390_000);
        storage.append_damage(stray);

        let calc = meter(&storage);
        assert_hover_matches_full(&calc, 50_000, None);
        assert_hover_matches_full(&calc, 50_000, Some(&[1490]));
        assert_hover_matches_full(&calc, 50_000, Some(&[5886]));
        let details = calc.get_target_details(50_000, None);
        let rows: HashSet<i32> = details.skills.iter().map(|s| s.actor_id).collect();
        assert_eq!(rows, HashSet::from([1490, 5886, 7001, 7002, 119]),
            "spirit to the Spiritmaster; the old id and the aura to the Cleric; two Gladiators: unknown");
    }

    /// A main-window row's class came from a cache keyed by name alone and was
    /// never corrected, so a Sorcerer whose name had once been cached as a
    /// Templar showed as one, and in an instance the class rule then merged
    /// the two players' rows (Details, which reads the class seen, kept them
    /// apart). Reported 2026-10-17, log tMRqyYEStEUK7HJPC9GS6g.
    #[test]
    fn the_class_seen_on_a_player_beats_a_stale_cached_class() {
        use crate::combat::data_storage::PartyMember;
        use crate::entity::job_class::JobClass;
        let storage = Arc::new(DataStorage::new());
        storage.set_current_dungeon(600_072);
        let member = |slot, job| PartyMember { slot, job: Some(job), ..Default::default() };
        storage.set_party_roster(vec![
            ("Tank".into(), member(1, JobClass::Templar)),
            ("X".into(), member(2, JobClass::Sorcerer)),
        ], true);
        storage.append_nickname_authoritative(4186, "Tank");
        storage.append_nickname_authoritative(5740, "X");
        rotation(&storage, 4186, 50_000, 12, 8);     // the Templar
        rotation(&storage, 5740, 50_000, 15, 8);     // the Sorcerer
        let mut calc = meter(&storage);
        calc.cache_job("X", JobClass::Templar.class_name());   // a stale class for the name
        calc.set_target_selection_mode("allTargets");
        let shown = calc.get_dps();
        let mut rows: Vec<(String, String)> = shown.map.values().map(|d| (d.nickname.clone(), d.job.clone())).collect();
        rows.sort();
        let (templar, sorcerer) = (JobClass::Templar.class_name().to_string(), JobClass::Sorcerer.class_name().to_string());
        assert_eq!(rows, vec![("Tank".to_string(), templar), ("X".to_string(), sorcerer.clone())]);
        assert_eq!(calc.cached_job("X"), Some(sorcerer), "the cache is corrected");
    }

    #[test]
    fn the_class_rule_stays_off_outside_an_instance_and_with_another_party() {
        // Open world: an actor of the class may be a stranger.
        let open = Arc::new(DataStorage::new());
        roster(&open);
        rotation(&open, 1490, 50_000, 16, 8);
        rotation(&open, 34_784, 50_000, 16, 1);
        let rows: HashSet<i32> = meter(&open).get_target_details(50_000, None)
            .skills.iter().map(|s| s.actor_id).collect();
        assert!(rows.contains(&34_784));

        // More players running a rotation than the party has: another party.
        let raid = Arc::new(DataStorage::new());
        raid.set_current_dungeon(600_072);
        roster(&raid);
        for (i, id) in [1490, 1491, 5886, 7001, 7002].into_iter().enumerate() {
            rotation(&raid, id, 50_000, [16, 16, 17, 11, 11][i], 8);
        }
        let rows: HashSet<i32> = meter(&raid).get_target_details(50_000, None)
            .skills.iter().map(|s| s.actor_id).collect();
        assert!(rows.contains(&1490) && rows.contains(&1491), "two Spiritmasters: both kept");
    }

    #[test]
    fn a_fight_only_strangers_had_is_not_ours() {
        let storage = Arc::new(DataStorage::new());
        storage.append_damage(hit(11_345, 60_000, 1_000));     // a stranger alone on a boss
        let calc = meter(&storage);
        let combat = storage.get_combat_snapshot_light();
        assert!(calc.is_our_fight(&combat[&60_000]), "not knowing who we are, everything counts");

        storage.set_local_player_id(Some(2259));
        storage.append_damage(hit(2259, 50_000, 1_000));        // ours
        let combat = storage.get_combat_snapshot_light();
        assert!(calc.is_our_fight(&combat[&50_000]));
        assert!(!calc.is_our_fight(&combat[&60_000]), "a stranger's boss is not saved or uploaded");

        // In an instance only the party is there, whatever ids say.
        storage.set_current_dungeon(600_021);
        assert!(calc.is_our_fight(&combat[&60_000]));
    }

    /// Boss mode shows bosses only: never a trash mob, in the open world or
    /// in an instance the meter cannot place (2026-10-14: Grandios's spirit
    /// adds before the boss was hit, the meter having been opened inside the
    /// instance; open-world mobs one-shot after leaving).
    #[test]
    fn boss_mode_never_shows_a_trash_mob() {
        let open_world = Arc::new(DataStorage::new());
        open_world.set_local_player_id(Some(2259));
        open_world.append_damage(hit(2259, 50_000, 1_000));
        for t in 0..5 {
            open_world.append_damage(hit(11_345, 60_000, 1_000 + t));
        }
        let shown = meter(&open_world).get_dps();
        assert_eq!(shown.target_id, 0, "your own trash mob is not a boss");
        assert!(shown.map.is_empty());

        let unknown = Arc::new(DataStorage::new());
        unknown.append_damage(hit(2259, 50_000, 1_000));
        let shown = meter(&unknown).get_dps();
        assert_eq!(shown.target_id, 0);
        assert!(shown.map.is_empty());

        let dungeon = Arc::new(DataStorage::new());
        dungeon.set_local_player_id(Some(2259));
        dungeon.set_current_dungeon(600_011);
        dungeon.append_damage(hit(2259, 50_000, 1_000));
        let shown = meter(&dungeon).get_dps();
        assert_eq!(shown.target_id, 0);
        assert!(shown.map.is_empty());

        // Your trash mob next to your boss: the boss, whichever was hit last.
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        let mut calc = boss_meter(&storage);
        storage.append_damage(hit(7983, 44_090, 1_000));
        storage.append_damage(hit(7983, 51_473, 2_000));
        assert_eq!(calc.get_dps().target_id, 44_090);
    }

    /// A Boss-mode meter over `storage`, with 2100708 a boss (open world)
    /// and 2100704 trash.
    fn boss_meter(storage: &Arc<DataStorage>) -> DpsCalculator {
        let npcs = Arc::new(NpcLookup::new());
        npcs.load_from_json(r#"{"2100708": {"name": "Centurion Demiros", "isBoss": true},
                                "2100704": {"name": "Cairn"}}"#);
        storage.append_mob(44_090, 2100708);
        storage.append_mob(51_473, 2100704);
        DpsCalculator::new(storage.clone(), Arc::new(SkillLookup::new()), npcs, Arc::new(PingTracker::new()))
    }

    /// A world boss strangers fought out of your sight (2026-10-08: eight
    /// players never spawned near you, so eight `#id` rows) is not put on
    /// your meter in Boss mode, nor kept there for hours after. Once you hit
    /// the boss it is yours, with everyone on it.
    #[test]
    fn boss_mode_shows_a_boss_only_once_you_or_your_party_hit_it() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        let mut calc = boss_meter(&storage);
        storage.append_damage(hit(7983, 51_473, 1_000));
        for (i, stranger) in [2653, 15468, 13179].into_iter().enumerate() {
            storage.append_damage(hit(stranger, 44_090, 2_000 + i as i64));
        }
        let shown = calc.get_dps();
        assert_eq!(shown.target_id, 0, "not a stranger's boss, nor your trash mob");
        assert!(shown.map.is_empty());

        // Only strangers on the boss and nothing of yours: nothing at all.
        let alone = Arc::new(DataStorage::new());
        alone.set_local_player_id(Some(7983));
        alone.append_damage(hit(2653, 44_090, 2_000));
        let shown = boss_meter(&alone).get_dps();
        assert_eq!(shown.target_id, 0);
        assert!(shown.map.is_empty());

        // You join in: the boss is yours. Strangers are no rows on an
        // open-world boss: the server sends little of theirs (#55), and they
        // are in Others, from the boss's HP (none read here, so no row).
        storage.append_damage(hit(7983, 44_090, 3_000));
        let shown = calc.get_dps();
        assert_eq!(shown.target_id, 44_090);
        assert_eq!(shown.map.keys().copied().collect::<Vec<_>>(), vec![7983]);
    }

    /// On an open-world boss the rows are you, your party and Others: what
    /// the boss lost since the meter first saw the fight, less those rows.
    #[test]
    fn a_world_boss_shows_others_from_the_hp_it_lost() {
        use crate::combat::data_storage::PartyMember;
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        storage.append_nickname_authoritative(7983, "Naicha");
        storage.set_party_roster(vec![
            ("Naicha".into(), PartyMember { slot: 1, ..Default::default() }),
            ("Oppi".into(), PartyMember { slot: 2, ..Default::default() }),
        ], true);
        storage.append_nickname_authoritative(15_130, "Oppi");
        let mut calc = boss_meter(&storage);
        storage.set_mob_current_hp(44_090, 1_000_000);
        storage.append_damage(hit(7983, 44_090, 1_000));
        let first = calc.get_dps();
        assert!(!first.map.contains_key(&OTHERS_ROW_ID), "nothing lost yet beyond your own hits");

        // Strangers take 500,000 that the server never shows; you and Oppi
        // land hits of your own, and a stranger's damage over time shows.
        storage.append_damage(hit(15_130, 44_090, 2_000));
        storage.append_damage(hit(2653, 44_090, 2_100));
        let mine = first.map[&7983].amount;
        let shown_before = mine + calc.get_dps().map[&15_130].amount;
        storage.set_mob_current_hp(44_090, 1_000_000 - 500_000 - (shown_before - mine) as i64);
        storage.append_damage(hit(7983, 44_090, 3_000));
        let shown = calc.get_dps();
        let mut ids: Vec<i32> = shown.map.keys().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![7983, 15_130, OTHERS_ROW_ID]);
        let others = &shown.map[&OTHERS_ROW_ID];
        assert!(others.is_others);
        let listed: f64 = shown.map.iter().filter(|(id, _)| **id != OTHERS_ROW_ID).map(|(_, d)| d.amount).sum();
        let lost = (1_000_000 + mine as i64) - (1_000_000 - 500_000 - (shown_before - mine) as i64);
        assert_eq!((listed + others.amount) as i64, lost, "the rows add up to what the boss lost");
        let share: f64 = shown.map.values().map(|d| d.damage_contribution).sum();
        assert!((share - 100.0).abs() < 0.01);
    }

    fn observed_boss() -> (Arc<DataStorage>, DpsCalculator) {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        storage.append_nickname_authoritative(7983, "Naicha");
        let mut calc = boss_meter(&storage);
        storage.append_mob_hp(44_090, 1_000_000);
        // Arrive after other players already took 400,000 HP.
        storage.set_mob_current_hp(44_090, 600_000);
        storage.append_damage(hit(7983, 44_090, 1_000));
        calc.get_dps();
        (storage, calc)
    }

    #[test]
    fn history_keeps_observed_others_separate_from_recorded_and_personal_damage() {
        let (storage, mut calc) = observed_boss();
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(2653, 44_090, 6_000));
        storage.append_damage(hit(7983, 44_090, 7_000));
        calc.get_dps();
        let record = calc.snapshot_boss_fights_force().pop().unwrap();
        assert_eq!(record.world_boss_observed_damage, Some(500_500));
        assert_eq!(record.total_damage, 1_500);
        assert_eq!(record.details.total_target_damage, 1_500);
        assert_eq!(record.details.skills.iter().map(|s| s.dmg).sum::<i32>(), 1_500);
        #[cfg(feature = "desktop")]
        {
            let summary = crate::history::summary::of(&record);
            assert_eq!(summary.total_damage, 1_500);
            assert_eq!(summary.my_damage, 1_000);
            assert_eq!(summary.world_boss_observed_damage, Some(500_500));
        }
    }

    #[test]
    fn history_does_not_add_idle_hp_loss_or_the_death_bars_full_max_hp() {
        let (storage, mut calc) = observed_boss();
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(7983, 44_090, 7_000));
        calc.get_dps();
        // The target receives no further tracked hits. A late name forces a
        // live recomputation, but this later HP loss is outside its duration.
        storage.mark_entity_dead(44_090);
        storage.append_nickname_authoritative(999, "LateName");
        let shown = calc.get_dps();
        assert_eq!(shown.target_total_damage, 1_000_000, "the HP bar empties on death");
        let record = calc.snapshot_boss_fights_force().pop().unwrap();
        assert_eq!(record.world_boss_observed_damage, Some(500_500));
        assert_eq!(record.duration_ms, 6_000);
    }

    #[test]
    fn history_drops_an_estimate_when_the_final_hit_has_not_been_sampled() {
        let (storage, mut calc) = observed_boss();
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(7983, 44_090, 7_000));
        calc.get_dps();
        storage.append_damage(hit(7983, 44_090, 8_000));
        assert_eq!(calc.snapshot_boss_fights_force()[0].world_boss_observed_damage, None);

        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        let mut unsampled = boss_meter(&storage);
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(7983, 44_090, 1_000));
        storage.append_damage(hit(7983, 44_090, 7_000));
        assert_eq!(unsampled.snapshot_boss_fights_force()[0].world_boss_observed_damage, None);
    }

    #[test]
    fn another_hit_at_the_same_millisecond_invalidates_the_saved_sample() {
        let (storage, mut calc) = observed_boss();
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(7983, 44_090, 7_000));
        calc.get_dps();
        storage.append_damage(hit(7983, 44_090, 7_000));
        // An unchanged end time is not proof that all recorded hits were in
        // the HP sample. Fall back rather than claim a mismatched aggregate.
        assert_eq!(calc.snapshot_boss_fights_force()[0].world_boss_observed_damage, None);
    }

    #[test]
    fn a_new_fight_on_the_same_entity_never_reuses_the_old_hp_baseline() {
        let (storage, mut calc) = observed_boss();
        storage.flush();
        storage.set_local_player_id(Some(7983));
        storage.append_mob(44_090, 2100708);
        storage.set_mob_current_hp(44_090, 2_000_000);
        storage.append_damage(hit(7983, 44_090, 10_000));
        calc.get_dps();
        storage.set_mob_current_hp(44_090, 1_900_000);
        storage.append_damage(hit(7983, 44_090, 16_000));
        calc.get_dps();
        assert_eq!(calc.snapshot_boss_fights_force()[0].world_boss_observed_damage, Some(100_500));
    }

    #[test]
    fn missing_hp_or_all_targets_mode_keeps_only_the_recorded_hits() {
        for all_targets in [false, true] {
            let storage = Arc::new(DataStorage::new());
            storage.set_local_player_id(Some(7983));
            let mut calc = boss_meter(&storage);
            if all_targets {
                calc.set_target_selection_mode("allTargets");
                storage.set_mob_current_hp(44_090, 100_000);
            }
            storage.append_damage(hit(7983, 44_090, 1_000));
            storage.append_damage(hit(7983, 44_090, 7_000));
            calc.get_dps();
            assert_eq!(calc.snapshot_boss_fights_force()[0].world_boss_observed_damage, None);
        }
    }

    #[test]
    fn a_world_boss_keeps_its_baseline_across_target_switches() {
        let (storage, mut calc) = observed_boss();
        calc.set_target_selection_mode("mostRecent");
        storage.set_mob_current_hp(44_090, 400_000);
        storage.append_damage(hit(7983, 44_090, 7_000));
        calc.get_dps();
        storage.append_mob(44_091, 2100708);
        storage.set_mob_current_hp(44_091, 200_000);
        storage.append_damage(hit(7983, 44_091, 8_000));
        assert_eq!(calc.get_dps().target_id, 44_091);
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(7983, 44_090, 9_000));
        assert_eq!(calc.get_dps().target_id, 44_090);
        let record = calc.snapshot_boss_fights_force().into_iter().find(|r| r.target_id == 44_090).unwrap();
        assert_eq!(record.world_boss_observed_damage, Some(500_500));
    }

    #[test]
    fn healing_and_reset_never_turn_into_extra_observed_damage() {
        let (storage, mut calc) = observed_boss();
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(7983, 44_090, 7_000));
        calc.get_dps();
        storage.set_mob_current_hp(44_090, 500_000);
        storage.append_damage(hit(7983, 44_090, 8_000));
        calc.get_dps();
        assert_eq!(calc.world_boss_observations[&44_090].damage, 100_500);
        storage.set_mob_current_hp(44_090, 700_000);
        storage.append_damage(hit(7983, 44_090, 9_000));
        calc.get_dps();
        let record = calc.snapshot_boss_fights_force().pop().unwrap();
        assert_eq!(record.world_boss_observed_damage, None, "recorded hits exceed observed net HP loss");
        assert_eq!(record.total_damage, 2_000);
        calc.restart_target_selection(true);
        assert!(calc.world_boss_observations.is_empty());
    }

    #[test]
    fn a_party_fight_can_keep_others_without_a_local_damage_row() {
        use crate::combat::data_storage::PartyMember;
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        storage.append_nickname_authoritative(7983, "Naicha");
        storage.append_nickname_authoritative(15_130, "Oppi");
        storage.set_party_roster(vec![("Oppi".into(), PartyMember { slot: 2, ..Default::default() })], true);
        let mut calc = boss_meter(&storage);
        storage.set_mob_current_hp(44_090, 600_000);
        storage.append_damage(hit(15_130, 44_090, 1_000));
        calc.get_dps();
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(15_130, 44_090, 7_000));
        calc.get_dps();
        let record = calc.snapshot_boss_fights_force().pop().unwrap();
        assert_eq!(record.world_boss_observed_damage, Some(500_500));
        #[cfg(feature = "desktop")]
        assert_eq!(crate::history::summary::of(&record).my_damage, 0);
    }

    #[test]
    fn a_party_change_does_not_change_the_observed_world_boss_aggregate() {
        use crate::combat::data_storage::PartyMember;
        let (storage, mut calc) = observed_boss();
        storage.append_nickname_authoritative(15_130, "Oppi");
        storage.set_mob_current_hp(44_090, 100_000);
        storage.append_damage(hit(15_130, 44_090, 6_000));
        storage.append_damage(hit(7983, 44_090, 7_000));
        calc.get_dps();
        storage.set_party_roster(vec![("Oppi".into(), PartyMember { slot: 2, ..Default::default() })], true);
        calc.get_dps();
        let record = calc.snapshot_boss_fights_force().pop().unwrap();
        assert_eq!(record.world_boss_observed_damage, Some(500_500));
        assert_eq!(record.total_damage, 1_500);
    }

    /// Someone joining between fights shows at once, not at the next hit:
    /// the roster changes no damage and binds no name, and the cached
    /// result was returned until one of those did (2026-10-13: Boushii
    /// joined in town and stayed off the meter).
    #[test]
    fn a_new_party_member_shows_without_a_hit() {
        use crate::combat::data_storage::PartyMember;
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        let member = |slot| PartyMember { slot, ..Default::default() };
        storage.set_party_roster(vec![("Nullception".into(), member(1)), ("Real".into(), member(2))], true);
        let mut calc = meter(&storage);
        let names = |calc: &mut DpsCalculator| {
            let mut n: Vec<String> = calc.get_dps().map.values().map(|d| d.nickname.clone()).collect();
            n.sort();
            n
        };
        assert_eq!(names(&mut calc), ["Nullception", "Real"]);
        // The same party again (a map load) is no party change.
        let party = calc.get_dps().party_generation;
        storage.set_party_roster(vec![("Nullception".into(), member(1)), ("Real".into(), member(2))], true);
        assert_eq!(calc.get_dps().party_generation, party);
        storage.set_party_roster(
            vec![("Nullception".into(), member(1)), ("Real".into(), member(2)), ("Boushii".into(), member(3))],
            true,
        );
        assert_ne!(calc.get_dps().party_generation, party, "someone joined");
        assert_eq!(names(&mut calc), ["Boushii", "Nullception", "Real"]);
        // And on the next update, a cached one: the row was added only to the
        // fresh result, so it showed for one tick.
        assert_eq!(names(&mut calc), ["Boushii", "Nullception", "Real"]);

        // Leaving: the roster has you alone, and the others' rows go.
        storage.set_party_roster(vec![("Nullception".into(), member(1))], true);
        assert!(!names(&mut calc).contains(&"Boushii".to_string()));
    }

    #[test]
    fn boss_mode_shows_a_party_members_boss() {
        use crate::combat::data_storage::PartyMember;
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(7983));
        storage.set_party_roster(vec![
            ("Naicha".into(), PartyMember { slot: 1, ..Default::default() }),
            ("Oppi".into(), PartyMember { slot: 2, ..Default::default() }),
        ], true);
        storage.append_nickname_authoritative(15_130, "Oppi");
        let mut calc = boss_meter(&storage);
        storage.append_damage(hit(7983, 51_473, 1_000));
        storage.append_damage(hit(15_130, 44_090, 2_000));
        storage.append_damage(hit(2653, 44_090, 2_100));
        let shown = calc.get_dps();
        assert_eq!(shown.target_id, 44_090);
        // Oppi's; the stranger beside them is in Others on a world boss.
        assert!(shown.map.contains_key(&15_130) && !shown.map.contains_key(&2653));
    }

    /// Before the meter knows who you are, an open-world boss is no one's
    /// and stays off; in an instance (only your party there) any boss shows,
    /// as before, identified or not.
    #[test]
    fn boss_mode_unidentified_and_in_an_instance() {
        let unknown = Arc::new(DataStorage::new());
        let mut calc = boss_meter(&unknown);
        unknown.append_damage(hit(2653, 44_090, 2_000));
        let shown = calc.get_dps();
        assert_eq!(shown.target_id, 0);
        assert!(shown.map.is_empty());
        unknown.set_current_dungeon(600_011);
        unknown.append_damage(hit(2653, 44_090, 2_500));
        assert_eq!(calc.get_dps().target_id, 44_090);

        let dungeon = Arc::new(DataStorage::new());
        dungeon.set_local_player_id(Some(7983));
        dungeon.set_current_dungeon(600_011);
        let mut calc = boss_meter(&dungeon);
        dungeon.append_damage(hit(2653, 44_090, 2_000));
        let shown = calc.get_dps();
        assert_eq!(shown.target_id, 44_090);
        assert_eq!(shown.map.keys().copied().collect::<Vec<_>>(), vec![2653]);
    }

    /// Two Assassins at a training dummy, both unnamed (2026-10-07, after the
    /// reset button had cleared every name): you, with two skills so far, and
    /// a stranger with a full rotation and the same power scalar. The scalar
    /// rule took you for the stranger's summon and folded your row into theirs.
    #[test]
    fn your_row_is_never_folded_into_another_player_of_your_class() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2737));
        rotation(&storage, 2737, 25_839, 13, 2);
        rotation(&storage, 8260, 25_839, 13, 9);
        storage.note_power_scalar(2737, 4_000);
        storage.note_power_scalar(8260, 4_000);
        let mut calc = meter(&storage);
        calc.set_target_selection_mode("allTargets");
        let rows = calc.get_dps();
        assert!(rows.map.contains_key(&2737), "your row: {:?}", rows.map.keys().collect::<Vec<_>>());
        assert!(rows.map.contains_key(&8260));

        // Anyone else is still folded into their owner by that rule.
        let stranger = Arc::new(DataStorage::new());
        rotation(&stranger, 3001, 25_839, 13, 2);
        rotation(&stranger, 8260, 25_839, 13, 9);
        stranger.note_power_scalar(3001, 4_000);
        stranger.note_power_scalar(8260, 4_000);
        let mut calc = meter(&stranger);
        calc.set_target_selection_mode("allTargets");
        assert!(!calc.get_dps().map.contains_key(&3001));
    }

    /// History saves a fight again once it is over, and so has a name that
    /// arrived after the last hit; the meter has to show it too.
    #[test]
    fn a_name_that_arrives_after_the_last_hit_reaches_the_meter() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        storage.append_damage(hit(2259, 50_000, 1_000));
        storage.append_damage(hit(4227, 50_000, 1_100));
        let mut calc = meter(&storage);
        calc.set_target_selection_mode("allTargets");
        assert_eq!(calc.get_dps().map[&4227].nickname, "4227");
        storage.append_nickname_authoritative(4227, "Ab");
        assert_eq!(calc.get_dps().map[&4227].nickname, "Ab");
    }

    /// Healing is kept for the whole session, a fight's record only has what
    /// fell inside it. A stranger who healed before the pull has no heal row
    /// in the fight, and so is not one of its players; a party member who
    /// only healed during it still is (a Cleric who never hit the boss).
    #[test]
    fn a_healer_from_before_the_pull_is_not_one_of_the_fights_players() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        // In town, long before: a stranger's heal, and one of your own.
        storage.append_heal(7_000, 17010000, 900, false, 10_000);
        storage.append_heal(2259, 11010000, 300, true, 12_000);
        // The pull: you hit the boss for half a minute, the Cleric heals twice.
        for at in [100_000, 110_000, 130_000] {
            storage.append_damage(hit(2259, 44_090, at));
        }
        storage.append_heal(2260, 17010000, 1_200, false, 105_000);
        storage.append_heal(2260, 17010000, 800, false, 120_000);
        // And a heal after the last hit, which is not the fight's either.
        storage.append_heal(7_001, 17010000, 500, false, 140_000);
        let mut calc = boss_meter(&storage);

        let details = calc.get_target_details(44_090, None);
        let healers: Vec<(i32, i32, i32)> = details.heal_skills.iter().map(|s| (s.actor_id, s.dmg, s.time)).collect();
        assert_eq!(healers, vec![(2260, 2_000, 2)], "only the heals inside the fight have a row");
        assert_eq!(details.heal_skills[0].hit_timestamps, vec![5_000, 20_000]);

        let record = calc.snapshot_boss_fights_force().pop().expect("the boss fight");
        let mut players: Vec<i32> = record.actors.iter().map(|a| a.actor_id).collect();
        players.sort();
        assert_eq!(players, vec![2259, 2260], "you and the Cleric, not the healers of before and after");
    }

    #[test]
    fn a_fight_takes_its_dungeon_from_the_boss_when_the_table_names_it() {
        let npcs = NpcLookup::new();
        npcs.load_from_json(r#"{
            "2310218": {"name": "Divine Auldor", "isBoss": true, "dungeonId": 600011},
            "2310206": {"name": "Guardian Captain Raur", "isBoss": true, "dungeonId": 600011},
            "2300475": {"name": "Gargaum", "isBoss": true},
            "2701090": {"name": "Mutated Bargott", "isBoss": true},
            "2310219": {"name": "Auldor Sanctum Gatekeeper"}
        }"#);
        // After a teleport, before the roster names the instance again.
        assert_eq!(fight_dungeon(&npcs, 2310218, 0), 600011);
        assert_eq!(fight_dungeon(&npcs, 2310206, 600011), 600011);
        // A stale roster id gives way to the boss's own instance.
        assert_eq!(fight_dungeon(&npcs, 2310206, 600072), 600011);
        // A boss the table does not place keeps the roster's id: Gargaum in
        // its instance, or a boss of a covered instance the table misses.
        assert_eq!(fight_dungeon(&npcs, 2300475, 610073), 610073);
        assert_eq!(fight_dungeon(&npcs, 2701090, 600011), 600011);
        assert_eq!(fight_dungeon(&npcs, 2701090, 0), 0);
        // Trash keeps the roster's.
        assert_eq!(fight_dungeon(&npcs, 2310219, 600011), 600011);
    }

    /// Train mode follows the dummies the NPC table names, and, for a dummy
    /// whose spawn the meter never saw, the one its HP gave away. Before
    /// that, a meter started next to the scarecrows showed nothing however
    /// long the player hit them (2026-10-07).
    #[test]
    fn train_mode_shows_a_dummy_known_by_its_hp() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        let npcs = Arc::new(NpcLookup::new());
        npcs.load_from_json(r#"{"2400032": {"name": "Training Scarecrow", "isBoss": true, "isDummy": true},
                                "2310401": {"name": "Phantasmal Lakshmi", "isBoss": true}}"#);
        let mut calc = DpsCalculator::new(storage.clone(), Arc::new(SkillLookup::new()), npcs, Arc::new(PingTracker::new()));
        calc.set_target_selection_mode("trainTargets");
        // 600: a scarecrow spawned in view. 601: one spawned before the meter
        // started. 602: a mob nobody named. 603: a boss whose HP behaved so.
        storage.append_mob(600, 2400032);
        storage.append_mob(603, 2310401);
        for (target, at) in [(600, 1_000), (601, 1_100), (602, 1_200), (603, 1_300)] {
            storage.append_damage(hit(2259, target, at));
        }
        for target in [601, 602, 603] {
            storage.set_mob_current_hp(target, 1);
        }
        assert_eq!(calc.get_dps().detail_target_ids, vec![600]);

        for target in [601, 603] {
            storage.set_mob_current_hp(target, 119_700);
        }
        storage.append_damage(hit(2259, 601, 1_400));
        let shown = calc.get_dps();
        assert_eq!(shown.detail_target_ids, vec![600, 601]);
        assert_eq!(shown.map[&2259].amount, 1_500.0);
    }

    /// All Targets keeps the targets hit within its time range (Settings),
    /// counted back from the latest hit. The setting was never applied, so a
    /// dungeon's first sub-boss went on being added to the second.
    #[test]
    fn all_targets_keeps_its_time_range() {
        let storage = Arc::new(DataStorage::new());
        storage.set_local_player_id(Some(2259));
        let mut calc = meter(&storage);
        calc.set_target_selection_mode("allTargets");
        storage.append_damage(hit(2259, 50_000, 1_000));
        storage.append_damage(hit(2259, 50_000, 64_000));
        storage.append_damage(hit(2259, 60_000, 138_000));
        // The default two minutes: the first boss's last hit is 74 s back.
        assert_eq!(calc.get_dps().detail_target_ids, vec![50_000, 60_000]);
        calc.set_all_targets_window_ms(30_000);
        let shown = calc.get_dps();
        assert_eq!(shown.detail_target_ids, vec![60_000]);
        assert_eq!(shown.map[&2259].amount, 500.0);
        storage.append_damage(hit(2259, 50_000, 140_000));
        assert_eq!(calc.get_dps().detail_target_ids, vec![50_000, 60_000]);
    }
}
