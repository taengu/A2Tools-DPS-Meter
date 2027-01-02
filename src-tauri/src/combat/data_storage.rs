use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};

use crate::capture::abnormal;
use crate::combat::death_recap::{self, DeathRecaps};
use crate::combat::kda::{Kda, KdaEvent, Kind as KdaKind};
use crate::combat::stagger::{End, Outcome, StaggerHit, StaggerLog, StaggerWindow};

use crate::entity::damage_packet::ParsedDamagePacket;
use crate::entity::job_class::JobClass;
use crate::entity::special_damage::SpecialDamage;
use crate::entity::summon_resolver;

/// Maximum idle gap before a fight is considered ended and a new one begins.
const IDLE_RESET_MS: i64 = 30_000;

/// A zone-change auto-reset is ignored if any damage was recorded within this
/// window, so an in-combat self-teleport (boss knockback/pull) can't wipe an
/// active fight. Real zone transitions always follow a travel/load lull.
const ZONE_RESET_LULL_MS: i64 = 1_500;
/// Minimum spacing between two zone-change resets (debounce).
const ZONE_RESET_DEBOUNCE_MS: i64 = 4_000;

/// Capture time while replaying, wall clock while capturing. See `crate::clock`
/// — the idle-reset and zone-reset decisions below are timing decisions, so
/// reading the replaying machine's clock made replays non-deterministic.
/// How long party members who have not fought stay on the meter after the
/// last roster. See `DataStorage::party_placeholders_wanted`.
const PARTY_PLACEHOLDER_MS: i64 = 10 * 60 * 1000;
/// Synthetic row ids for party members whose entity id we do not know yet
/// (this plus their roster slot). Sits above the entity-id range (real ids top
/// out at 9,999,999) so it can never collide, and stays positive because the
/// frontend discards non-positive ids.
pub const PARTY_ROW_ID_BASE: i32 = 90_000_000;
/// The Others row on an open-world boss (`world_boss_rows`), below the party
/// rows' ids and above every entity's.
pub const OTHERS_ROW_ID: i32 = PARTY_ROW_ID_BASE - 1;

/// `id` is one of the meter's own rows (a party member's placeholder or the
/// Others row), which no entity has.
pub fn is_meter_row(id: i64) -> bool {
    id >= OTHERS_ROW_ID as i64
}
/// A "no longer in a party" record this soon after the party ended is about
/// that same party. See `DataStorage::note_party_left`.
const PARTY_LEFT_AFTER_END_MS: i64 = 10 * 1000;
/// Whether a player other than you has damage on the meter (a summon counts
/// as its owner). With no local player known, any player counts.
fn others_on_meter(inner: &Inner) -> bool {
    let me = inner.local_player_id.and_then(|id| i32::try_from(id).ok());
    inner.target_combat.values().flat_map(|t| t.actors.keys()).any(|&actor| {
        let owner = inner.summon_storage.get(&actor).copied().unwrap_or(actor);
        Some(owner) != me && (inner.known_player_ids.contains(&owner) || inner.nickname_storage.contains_key(&owner))
    })
}

/// "Has not happened" for the times below. Not 0: a replayed slice's clock
/// starts before 0 (the lead-in runs at negative offsets from the pull), so
/// a 0 there read as "a moment ago" and suppressed every zone reset in the
/// lead-in, which ran a wiped pull's damage into the next pull (Gargaum,
/// 2026-07 capture: 114M derived for a 69M pull).
const NEVER_MS: i64 = i64::MIN;
/// Deaths kept for Details' DPS chart (`Inner::death_log`): far more than
/// a session's fights need, small enough never to matter.
const MAX_DEATHS: usize = 2_000;
/// How often, in damage records, unnamed party members are matched to the
/// roster by class. A fight brings a few hundred records a second, so this
/// names them within the first moments of combat.
const ROSTER_BIND_EVERY: u32 = 64;
/// How long the buff timeline keeps an abnormal after it ended: long enough
/// to look back over any fight, short enough that a meter left running all
/// day holds a bounded amount (a busy boss fight brings a few thousand
/// instances a minute).
const ABNORMAL_RETENTION_MS: i64 = 30 * 60 * 1000;
/// How often, in capture time, the timeline drops what is past retention.
const ABNORMAL_PRUNE_EVERY_MS: i64 = 60 * 1000;

/// Daily Duty's count among the content counts (`content_counts`): an id
/// the game's entries never have (the entry parser turns away id 0).
pub const DAILY_DUTY_ID: u32 = 0;

/// A Daily Duty offer of the board (see
/// `StreamProcessor::parse_daily_duty_packet`). State 01 is open, 02 taken,
/// 04 completed (handed in).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DutyOffer {
    pub offer: u32,
    pub quest: u32,
    /// Your quest number, once taken (what giving it up names).
    pub number: u32,
    pub state: u8,
}

/// The Daily Duty board: its offers, the next reset (unix ms, moved on when
/// played through it), and the reset the game sent it with.
#[derive(Debug, Clone)]
struct DutyBoard {
    offers: Vec<DutyOffer>,
    reset_ms: i64,
    sent_reset_ms: i64,
}

fn now_ms() -> i64 {
    crate::clock::now_ms()
}

/// One hit of yours (or your summon's), for Damage Numbers
/// (`damage_numbers`): what its page draws.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnHit {
    /// Packet time, unix ms.
    pub at: i64,
    pub skill: i32,
    /// With a multi-hit's extra hits.
    pub damage: i64,
    /// 1, or the hits a multi-hit landed.
    pub hits: u32,
    pub crit: bool,
    /// Where the hit landed, from the damage record's angle byte: behind
    /// the target (`back`) or in front of it (`front`); neither for a hit
    /// the game gives no position.
    pub back: bool,
    pub front: bool,
    pub perfect: bool,
    pub double: bool,
    pub dot: bool,
    pub target: i32,
    /// A heal of yours (or your summon's), not damage: `damage` is the HP
    /// healed, `dot` a heal over time; no target, crit or labels.
    pub heal: bool,
    /// On you, from someone else: a monster's or player's hit (`heal` false)
    /// or another's heal (`heal` true), for Floating Numbers' incoming side.
    pub incoming: bool,
    /// A consumable's heal (a potion, serum, elixir or food: skills 2-2.99M
    /// and their 8-digit forms), yours on yourself.
    pub item: bool,
    /// A hit of yours (or your summon's) that missed: `damage` is 0.
    pub miss: bool,
}

/// How many skill slots differ between a bar and a preset's record (its
/// skill slots), a slot's skill and the skills stacked on it compared.
fn skill_slots_apart(bar: &[crate::capture::quick_slots::Slot], preset: &[crate::capture::quick_slots::Slot]) -> usize {
    use std::collections::BTreeMap;
    let ids = |s: &crate::capture::quick_slots::Slot| {
        std::iter::once(s.skill).chain(s.stack.iter().copied()).filter(|&id| id > 0).collect::<Vec<_>>()
    };
    let of = |slots: &[crate::capture::quick_slots::Slot]| {
        slots.iter().filter(|s| s.kind == 0).map(|s| (s.slot, ids(s))).filter(|(_, v)| !v.is_empty()).collect::<BTreeMap<_, _>>()
    };
    let (a, b) = (of(bar), of(preset));
    a.keys().chain(b.keys()).collect::<std::collections::BTreeSet<_>>().into_iter().filter(|k| a.get(k) != b.get(k)).count()
}

/// Whether a skill is a consumable's (a potion, serum, elixir, food or
/// scroll): 2,000,000-2,999,999 in the game's tables (2011101 Life Potion),
/// and the 8-digit forms the game also sends (20111021).
fn is_item_skill(skill: i32) -> bool {
    (2_000_000..=2_999_999).contains(&skill) || (20_000_000..=29_999_999).contains(&skill)
}

/// Whether a heal on you from someone else is one to show: a player's skill
/// (11-19M) healing more than 1 HP. A replay of a real fight (2026-12-06,
/// a Cleric in a party) also gave a boss's skills (1604521, 1604531) as heals
/// on the player, and buffs as heals of 1 HP.
fn incoming_heal_shown(skill: i32, amount: i64) -> bool {
    (11_000_000..=19_999_999).contains(&skill) && amount > 1
}

/// At most this many hits wait for Damage Numbers to take them.
const OWN_HITS_KEPT: usize = 512;

/// Open-world map ids from the game's Map table: the overworld maps and their
/// world layers (the overworld itself, split off for quest scenes).
static OPEN_WORLD_MAPS: std::sync::LazyLock<HashSet<i32>> = std::sync::LazyLock::new(|| {
    #[derive(serde::Deserialize)]
    struct Table {
        maps: HashSet<i32>,
    }
    crate::data_files::table::<Table>("open_world_maps.json", include_str!("../../../src/data/open_world_maps.json"))
        .map(|t| t.maps)
        .unwrap_or_default()
});

/// True for a map of the open world. Unknown ids (a map added by a later
/// patch) count as instances, which keeps the dungeon id as before.
pub fn is_open_world_map(map_id: i32) -> bool {
    OPEN_WORLD_MAPS.contains(&map_id)
}

/// The dungeon the player is in, from the roster's dungeon and the last map
/// load.
///
/// The roster (`02 97`) names the dungeon the PARTY is for, not where anyone
/// is: in captures it names the dungeon minutes before the load into it, while
/// the party is still in the open world (600163 on 2026-08-15, 610073 on
/// 2026-07-04), and again on every roster update after the party has left. A
/// roster update after leaving set the old id back, and fights in the open
/// world or other instances were filed under the last dungeon (76 public logs
/// of Vakron Sky Island, 600072, on open-world bosses).
///
/// A map load is where the player is. An instance's map id is its dungeon id
/// (600011, 600021, 600163 and 610073 in captures, on entry and on every
/// teleport inside), so:
/// - no map load seen yet (a meter opened mid-session, a slice whose prelude
///   holds none): the roster's dungeon, the only evidence there is;
/// - the open world: none;
/// - a dungeon's map (600000-699999, or the roster's own id): that dungeon;
/// - any other instance (a seal, a quest scene): none, whatever the roster
///   says.
fn dungeon_of_map(roster_dungeon: i32, map: Option<i32>) -> i32 {
    match map {
        None => roster_dungeon,
        Some(m) if is_open_world_map(m) => 0,
        Some(m) if (600_000..700_000).contains(&m) || (m > 0 && m == roster_dungeon) => m,
        Some(_) => 0,
    }
}

/// A dungeon run as the game states it (`00 61`): its content id, state (1
/// entered, 2 running, 3 cleared, 4 leaving), the state's time and the
/// deadline (0: none), unix ms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DungeonRun {
    pub content: u32,
    pub state: u8,
    pub time: i64,
    pub deadline: i64,
}

// ───── Aggregate data structures ─────

/// Healing done, aggregated per (healer actor, skill, is_hot). Healing is keyed by
/// the HEALER (not the boss target), since the meter shows "healing done" per player.
#[derive(Debug, Clone, Default)]
pub struct HealSkillData {
    pub total_heal: i64,
    pub tick_count: i32,
    /// Each tick: when it landed (ms, the capture clock) and how much it
    /// healed. Healing is kept per healer for the whole session; a fight's
    /// details count only the ticks inside its window (its totals, its HPS
    /// chart and its heal cast lanes).
    pub ticks: Vec<(i64, i64)>,
}

/// A hit the game reports with no damage, by its hit type (`EHitType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoDamageHit {
    /// Hit type 1.
    Miss,
    /// Hit type 6. In the 2026-10-04 captures nearly every one comes with a
    /// damage record of the same skill on the same target: what was resisted
    /// is the skill's effect, not its damage.
    Resist,
}

impl NoDamageHit {
    pub fn from_hit_type(hit_type: i32) -> Option<Self> {
        match hit_type {
            1 => Some(Self::Miss),
            6 => Some(Self::Resist),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SkillCombatData {
    pub skill_code: i32,
    pub is_dot: bool,
    pub hit_count: i32,
    pub total_damage: i32,
    pub min_damage: i32,
    pub max_damage: i32,
    pub crit_count: i32,
    pub back_count: i32,
    pub frontal_count: i32,
    pub shield_block_count: i32,
    pub parry_count: i32,
    pub perfect_count: i32,
    pub double_count: i32,
    pub iron_wall_count: i32,
    pub regeneration_count: i32,
    pub perfect_block_count: i32,
    /// Hits with no damage: hit type 1 (Miss) and 6 (Resist). Not in
    /// `hit_count`.
    pub miss_count: i32,
    pub resist_count: i32,
    pub multi_hit_count: i32,
    pub multi_hit_damage: i32,
    pub multi_hit_hits: i32,
    pub heal_amount: i32,
    pub hit_timestamps: Vec<i64>,
    pub spec_flags: [bool; 5],
}

impl SkillCombatData {
    /// Clone every aggregate field but leave `hit_timestamps` empty.
    /// The timestamp Vec grows by one entry per hit (unbounded over a long
    /// fight) and is only ever consumed by `get_target_details` (the details
    /// panel chart). Every other consumer clones it for nothing, so the hot
    /// 500ms paths use this to keep per-tick clone cost flat over fight time.
    /// Spelled out manually rather than `Vec::new(), ..self.clone()` because
    /// the latter would copy `hit_timestamps` only to throw it away.
    fn clone_light(&self) -> Self {
        Self {
            skill_code: self.skill_code,
            is_dot: self.is_dot,
            hit_count: self.hit_count,
            total_damage: self.total_damage,
            min_damage: self.min_damage,
            max_damage: self.max_damage,
            crit_count: self.crit_count,
            back_count: self.back_count,
            frontal_count: self.frontal_count,
            shield_block_count: self.shield_block_count,
            parry_count: self.parry_count,
            perfect_count: self.perfect_count,
            double_count: self.double_count,
            iron_wall_count: self.iron_wall_count,
            regeneration_count: self.regeneration_count,
            perfect_block_count: self.perfect_block_count,
            miss_count: self.miss_count,
            resist_count: self.resist_count,
            multi_hit_count: self.multi_hit_count,
            multi_hit_damage: self.multi_hit_damage,
            multi_hit_hits: self.multi_hit_hits,
            heal_amount: self.heal_amount,
            hit_timestamps: Vec::new(),
            spec_flags: self.spec_flags,
        }
    }

    /// Add `other`'s hits to these: the same skill, recorded under two ids.
    fn absorb(&mut self, other: SkillCombatData) {
        self.hit_count += other.hit_count;
        self.total_damage = self.total_damage.saturating_add(other.total_damage);
        self.min_damage = self.min_damage.min(other.min_damage);
        self.max_damage = self.max_damage.max(other.max_damage);
        self.crit_count += other.crit_count;
        self.back_count += other.back_count;
        self.frontal_count += other.frontal_count;
        self.shield_block_count += other.shield_block_count;
        self.parry_count += other.parry_count;
        self.perfect_count += other.perfect_count;
        self.double_count += other.double_count;
        self.iron_wall_count += other.iron_wall_count;
        self.regeneration_count += other.regeneration_count;
        self.perfect_block_count += other.perfect_block_count;
        self.miss_count += other.miss_count;
        self.resist_count += other.resist_count;
        self.multi_hit_count += other.multi_hit_count;
        self.multi_hit_damage = self.multi_hit_damage.saturating_add(other.multi_hit_damage);
        self.multi_hit_hits += other.multi_hit_hits;
        self.heal_amount = self.heal_amount.saturating_add(other.heal_amount);
        self.hit_timestamps.extend(other.hit_timestamps);
        self.hit_timestamps.sort_unstable();
        for (mine, theirs) in self.spec_flags.iter_mut().zip(other.spec_flags) {
            *mine |= theirs;
        }
    }

    fn new(skill_code: i32, is_dot: bool) -> Self {
        Self {
            skill_code,
            is_dot,
            hit_count: 0,
            total_damage: 0,
            min_damage: i32::MAX,
            max_damage: 0,
            crit_count: 0,
            back_count: 0,
            frontal_count: 0,
            shield_block_count: 0,
            parry_count: 0,
            perfect_count: 0,
            double_count: 0,
            iron_wall_count: 0,
            regeneration_count: 0,
            perfect_block_count: 0,
            miss_count: 0,
            resist_count: 0,
            multi_hit_count: 0,
            multi_hit_damage: 0,
            multi_hit_hits: 0,
            heal_amount: 0,
            hit_timestamps: Vec::new(),
            spec_flags: [false; 5],
        }
    }
}

/// Who the local player is playing. See `DataStorage::local_profile`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LocalProfile {
    pub name: Option<String>,
    /// 0 when unknown.
    pub server_id: u16,
    pub class: Option<JobClass>,
    pub level: Option<u32>,
    /// Equipment item level: as the game last sent it (`1d 56`, the self
    /// record), else your own entry in the party roster.
    pub gear_score: Option<i32>,
    /// Combat power, from the same two places.
    pub combat_power: Option<i64>,
}

/// A value the self record gave, if it was for this character.
fn stated_for<T: Copy>(stated: &Option<(String, T)>, me: Option<&str>) -> Option<T> {
    stated.as_ref().filter(|(name, _)| Some(name.trim()) == me).map(|(_, v)| *v)
}

/// One entry of the party roster packet (`0x9702`). Keyed by character name,
/// because the roster carries the account-level `dbid` rather than the
/// session-scoped entity id — the name is the only field that joins it to the
/// in-world entities the meter tracks.
#[derive(Debug, Clone, Default)]
pub struct PartyMember {
    /// 1-based party slot.
    pub slot: u8,
    pub level: i32,
    /// Equipment item level ("gear score").
    pub gear_score: i32,
    /// Combat power — the number the game shows on the character sheet.
    pub combat_power: i64,
    /// World/server id (the bracket tag next to a cross-server player's name).
    /// This is the top `u16` of `dbid`, kept separately because the roster parse
    /// anchors on it.
    pub server_id: u16,
    /// The roster's own id for this member, server-assigned and stable across
    /// renames — the whole 64 bits, of which `server_id` is the top sixteen.
    ///
    /// Kept because it is the only identifier here that is *not* a name. Log
    /// sharing needs to say "this row is the same person as that row" without
    /// putting a character name on the wire, and a name cannot do that job: it
    /// changes on rename, and it is re-usable by a stranger once freed, which
    /// would silently hand them the previous owner's consent.
    pub dbid: u64,
    /// The member's class, as the roster states it. Lets a member be named
    /// before their entity id is known: see `bind_roster_names_by_class`.
    pub job: Option<JobClass>,
    /// Marked Ready in a party formed for a dungeon: bit 0x02 of the record's
    /// mask byte in a roster, then `16 97` (another member) or `15 97` (you)
    /// as it changes. The leader has none of their own (2026-12-12).
    pub ready: bool,
}

/// Your party's Ready marks, for plugins with `events:ready`: no names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartyReady {
    /// The roster's party key: one party, whoever comes and goes in it.
    pub party: Option<u32>,
    /// What the party is formed for (0: nothing).
    pub dungeon: i32,
    /// You lead it (the leader has no Ready of their own).
    pub leader: bool,
    /// You are marked Ready.
    pub ready: bool,
    /// The members besides you and the leader, and how many of them are Ready.
    pub others: u32,
    pub others_ready: u32,
}

#[derive(Debug, Clone)]
pub struct ActorCombatData {
    pub total_damage: i64,
    pub party_heal: i64,
    pub regen: i64,
    pub damage_received: i64,
    pub hits_received: i32,
    /// How the hits taken were met (shield blocks, parries...).
    pub received: crate::entity::details_context::ReceivedHits,
    pub last_damage_time: i64,
    pub job: Option<JobClass>,
    /// Skills keyed by (raw_skill_code, is_dot)
    pub skills: HashMap<(i32, bool), SkillCombatData>,
}

impl ActorCombatData {
    /// Add everything `other` recorded: one character, under an old entity id.
    fn absorb(&mut self, other: ActorCombatData) {
        self.total_damage += other.total_damage;
        self.party_heal += other.party_heal;
        self.regen += other.regen;
        self.damage_received += other.damage_received;
        self.hits_received += other.hits_received;
        self.received.add(other.received);
        self.last_damage_time = self.last_damage_time.max(other.last_damage_time);
        self.job = self.job.or(other.job);
        for (key, skill) in other.skills {
            match self.skills.get_mut(&key) {
                Some(mine) => mine.absorb(skill),
                None => {
                    self.skills.insert(key, skill);
                }
            }
        }
    }

    fn new() -> Self {
        Self {
            total_damage: 0,
            party_heal: 0,
            regen: 0,
            damage_received: 0,
            hits_received: 0,
            received: Default::default(),
            last_damage_time: 0,
            job: None,
            skills: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TargetCombatData {
    pub target_id: i32,
    pub total_damage: i64,
    pub first_damage_time: i64,
    pub last_damage_time: i64,
    pub last_packet_id: i64,
    /// Per raw-actor aggregated combat data
    pub actors: HashMap<i32, ActorCombatData>,
}

impl TargetCombatData {
    fn clone_light(&self) -> Self {
        self.clone_with(true)
    }

    /// Totals only: each actor without its per-skill table. Picking a target
    /// needs no more, and the meter's tick copied every target's skills
    /// while holding the lock the parser writes under: 400 ms at 2,000
    /// targets, an Abyss evening's worth (Hirai, SV46X3, 2026-12).
    fn clone_summary(&self) -> Self {
        self.clone_with(false)
    }

    fn clone_with(&self, skills: bool) -> Self {
        let actors = self.actors.iter().map(|(&id, actor)| {
            (id, ActorCombatData {
                total_damage: actor.total_damage,
                party_heal: actor.party_heal,
                regen: actor.regen,
                damage_received: actor.damage_received,
                hits_received: actor.hits_received,
                received: actor.received,
                last_damage_time: actor.last_damage_time,
                job: actor.job,
                skills: if skills {
                    actor.skills.iter().map(|(&key, skill)| (key, skill.clone_light())).collect()
                } else {
                    HashMap::new()
                },
            })
        }).collect();
        Self {
            target_id: self.target_id,
            total_damage: self.total_damage,
            first_damage_time: self.first_damage_time,
            last_damage_time: self.last_damage_time,
            last_packet_id: self.last_packet_id,
            actors,
        }
    }

    fn new(target_id: i32, timestamp: i64) -> Self {
        Self {
            target_id,
            total_damage: 0,
            first_damage_time: timestamp,
            last_damage_time: timestamp,
            last_packet_id: -1,
            actors: HashMap::new(),
        }
    }
}

// ───── Main storage ─────

/// A field boss kill or HP milestone in the open world, for
/// `boss_report.rs` to share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BossEvent {
    /// The boss's NPC code (`capture::field_bosses`).
    pub npc: i32,
    pub kind: BossEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BossEventKind {
    /// Killed at this moment (unix ms).
    Killed { at_ms: i64 },
    /// Seen up: its spawn came, as it spawned or came into view (unix ms).
    /// Only for the Abyss's cores, whose maps say nothing of them.
    Seen { at_ms: i64 },
}

/// Unsent boss events kept at most (the sender drains them every second).
#[cfg(feature = "online")]
const MAX_BOSS_EVENTS: usize = 64;

/// A field boss counts as being fought while its HP changed, or it took
/// damage, this recently.
const IN_COMBAT_MS: i64 = 10_000;
/// The passive HP regen everyone gets ("Restore HP"), not a heal anyone cast.
const PASSIVE_REGEN_SKILL: i32 = 1_900_001;
/// While it is fought and its HP holds, the same HP goes again this often:
/// the site takes a repeat as "still being fought" once a minute and ignores
/// the rest. A change goes on the next pass (every 3 s), as always.
const BOSS_HP_KEEP_ALIVE_MS: i64 = 60_000;

/// The boss the meter is fighting, for plugins with `events:encounter-boss`
/// (`DataStorage::encounter_boss_state`). Read-only, and only what the game
/// shows: its HP and its stagger gauge.
#[derive(Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EncounterBossState {
    /// This boss's spawn, numbered this run: a new boss, at the same entity
    /// id or not, gets a new one.
    pub encounter_id: u64,
    pub entity_id: i32,
    pub npc_code: i32,
    pub current_hp: Option<i64>,
    pub max_hp: Option<i64>,
    pub hp_percent: Option<f64>,
    pub stagger_percent: Option<f64>,
    /// Broken and not yet refilled; `None` without a gauge.
    pub stagger_broken: Option<bool>,
    /// Locked (the gauge's status `03`): the boss can't be staggered for now,
    /// and the gauge takes nothing until it opens again (meter 2.1.33 on);
    /// `None` without a gauge.
    pub stagger_locked: Option<bool>,
}

/// A boss entity as plugins see it (`Inner::encounter_bosses`), kept apart
/// from the meter's own sets: resets and re-sent spawn records must not move
/// what the meter counts.
#[derive(Debug, Clone, Copy)]
struct EncounterTrack {
    encounter_id: u64,
    npc_code: i32,
    /// Died, and no live spawn record since.
    dead: bool,
    /// The max HP its spawn record gave, and the fight
    /// (`Inner::encounter_generation`) it came in: a reset clears the meter's
    /// HP readings, and plugins lose this with them.
    max_hp: Option<(i64, u64)>,
}

fn stagger_percent(max: u32, rest: u32) -> Option<f64> {
    (max > 0).then(|| f64::from(max.saturating_sub(rest)) * 100.0 / f64::from(max))
}
/// A field boss's HP back up by this many points or more has reset (kited
/// out of range, or left alone until it recovered).
const RESET_RISE: u8 = 5;

/// A field boss's HP for the sender (`take_boss_hp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BossHp {
    /// The boss's NPC code.
    pub npc: i32,
    /// Whole percent left.
    pub percent: u8,
    /// Back up from what was last sent: it reset.
    pub reset: bool,
}


#[cfg(feature = "online")]
fn push_boss_event(inner: &mut Inner, event: BossEvent) {
    inner.boss_events.push_back(event);
    while inner.boss_events.len() > MAX_BOSS_EVENTS {
        inner.boss_events.pop_front();
    }
}

/// See `DataStorage::set_on_hit`.
type HitHook = Arc<dyn Fn(&ParsedDamagePacket) + Send + Sync>;

/// Casts `recent_casts` keeps: a minute or two of a busy fight's.
const RECENT_CASTS: usize = 4096;

pub struct DataStorage {
    inner: RwLock<Inner>,
    damage_generation: AtomicI64,
    /// Wall-clock ms of the last damage record — gates the zone-change lull check.
    last_damage_ms: AtomicI64,
    /// Wall-clock ms of the last honored zone-change reset — debounce.
    last_zone_reset_ms: AtomicI64,
    /// Set when a zone change clears combat; the dps calculator consumes it to
    /// drop its cached snapshot / saved-target state on the next cycle.
    combat_reset_requested: AtomicBool,
    /// Run just before combat data is cleared by a zone change or the end of a
    /// party, with no lock of ours held, so the fights can still be saved.
    before_reset: RwLock<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Sees every hit that counts as damage, see `set_on_hit`.
    on_hit: RwLock<Option<HitHook>>,
    /// Sees every damage record as parsed, see `set_on_any_damage`.
    on_any_damage: RwLock<Option<HitHook>>,
    /// Your own hits and your summons' since Damage Numbers last took them
    /// (`take_own_hits`), kept only while it is on (`want_own_hits`).
    own_hits: Mutex<Vec<OwnHit>>,
    own_hits_wanted: AtomicBool,
    /// Buffs, debuffs and stats as the server reports them (see
    /// `capture::abnormal`). Recorded only, nothing reads it into a fight
    /// yet. Its own lock: it is fed every packet, and nothing here needs it
    /// together with `inner`.
    abnormals: Mutex<AbnormalLog>,
    /// The latest skills going off, every field (`capture::skill_cast`),
    /// with when (ms): kept for a use not found yet, nothing reads them.
    /// Its own lock, as `abnormals`: a crowd sends thousands a second.
    recent_casts: Mutex<VecDeque<(i64, crate::capture::skill_cast::SkillCast)>>,
    /// Stagger gauges and their windows (see `combat::stagger`). Its own
    /// lock, as `abnormals`: fed by its own records, read when a fight is
    /// saved.
    stagger: Mutex<StaggerLog>,
    /// The map load, roster and spawns of the zone you are in (and the one
    /// you left), for slices (see `entry_ledger`). A boss spawns when the
    /// party enters; one pulled more than the slice's prelude after that
    /// (Ludra's runs last up to two hours) had no spawn in its slice, so the
    /// log service found no boss and refused it (~4,000 a week, 2026-11).
    entry: Mutex<super::entry_ledger::EntryLedger>,
    /// Who killed you (see `combat::death_recap`). Its own lock, as
    /// `stagger`.
    death_recaps: Mutex<DeathRecaps>,
    /// Dice Roll loot as read (`capture::loot_rolls`), for plugins.
    loot_rolls: Mutex<crate::capture::loot_rolls::LootRolls>,
    /// Your Genus (`capture::genus`) with the character it was read for, and
    /// a number that moves on each change. The game sends it only when the
    /// Genus window opens; the app seeds it from what it kept
    /// (`character_sheets`), so a fight has it from the login on.
    genus: Mutex<(u64, Option<(Option<String>, crate::capture::genus::Genus)>)>,
    /// Your skills' levels and chosen specialities (`capture::skills`), with
    /// the character they were read for and a number that moves on each
    /// change. The game sends both at login and on each map load.
    skills: Mutex<(u64, Option<(Option<String>, OwnSkills)>)>,
    /// Your titles and wings (`capture::titles_wings`), as `skills`.
    titles_wings: Mutex<(u64, Option<(Option<String>, OwnTitlesWings)>)>,
    /// Your blocks and evades, numbered, for plugins (`own_events_since`).
    own_events: Mutex<OwnEvents>,
    /// Your skills' charges as your casts give them, numbered, for plugins
    /// (`own_charges_since`).
    own_charges: Mutex<OwnCharges>,
    /// Your quick-slot bar's slots (`capture::quick_slots`), with whose.
    skill_bar: Mutex<Option<(Option<String>, Vec<crate::capture::quick_slots::Slot>)>>,
    /// The character a meter started mid-game takes to be playing, with its
    /// server, until the game names one (`character_sheets`: the last
    /// played): its kept bar and skills stand for it meanwhile.
    assumed: Mutex<Option<(String, u16)>>,
    /// The skill preset in use (`90 e2`) and whose: kept through map loads
    /// (they don't change it), not for another character.
    skill_preset: Mutex<Option<(Option<String>, u8)>>,
    /// Items gained and gathers (`capture::loot`), for plugins.
    loot: Mutex<crate::capture::loot::Loot>,
    /// Gathering skills and finished gathers, for the shared gathering stats.
    gathering: Mutex<crate::capture::gathering::Tracker>,
    /// Your combat power's changes, to share (`power_changes`).
    power: Mutex<crate::power_changes::PowerLog>,
    /// The Black Cloud Merchant's stock as read (`capture::black_market`),
    /// for plugins.
    black_markets: Mutex<crate::capture::black_market::BlackMarkets>,
    /// Flight power as read (`capture::flight_power`), for the FP timer.
    flight_powers: Mutex<crate::capture::flight_power::FlightPowers>,
    /// Your kills, assists and deaths (see `combat::kda`). Its own lock.
    kda: Mutex<Kda>,
    /// What you have selected (`capture::target`), for plugins.
    target: Mutex<TargetState>,
}

/// Your target as plugins hear it: the entity and, for a player, their record.
#[derive(Default)]
struct TargetState {
    entity: Option<i32>,
    seq: u64,
    event: serde_json::Value,
    /// When a clear your client sent takes effect, unless a pick comes first
    /// (`note_client_targeting`).
    clear_due: Option<i64>,
}

/// How long a clear your client sent waits for a pick. Clicking a target
/// sends a clear and then the pick within 0.5 s (0.46 s the longest of six in
/// the 2026-12-21 recording); an Esc is followed by nothing.
const TARGET_CLEAR_GRACE_MS: i64 = 600;

/// The timeline and when it was last pruned.
struct AbnormalLog {
    timeline: abnormal::Timeline,
    pruned_ms: i64,
}

struct Inner {
    /// Aggregated combat data per target (replaces raw packet storage)
    target_combat: HashMap<i32, TargetCombatData>,
    /// The target each actor hit last, and when (`fight_of`): looking it up
    /// meant a walk through every target on each heal and each hit taken,
    /// thousands of them after hours in the Abyss (Hirai, SV46X3). It can
    /// name a target since cleared; `fight_of` then walks after all.
    last_target: HashMap<i32, (i64, i32)>,
    /// Job class detected per actor (across all targets, for summon matching)
    actor_jobs: HashMap<i32, JobClass>,
    /// Each player's class by the skills they use (`ClassVotes`): what
    /// `actor_jobs` and their rows' `job` follow. Not for summons.
    class_votes: HashMap<i32, ClassVotes>,

    nickname_storage: HashMap<i32, String>,
    /// Bumped whenever `nickname_storage` changes, so the meter redraws a
    /// name that arrives after the last hit (see `names_generation`).
    names_generation: u64,
    /// Changes when the party's members change, or it ends (see
    /// `party_generation`).
    party_generation: u64,
    /// Counted at each map load (`zone_generation`), and at each one that
    /// enters or leaves an instance (`instance_generation`).
    zone_generation: u64,
    instance_generation: u64,
    /// When the party last ended (`end_party`), clock ms; `NEVER_MS` if it
    /// has not.
    party_ended_at_ms: i64,
    pending_nicknames: HashMap<i32, String>,
    permanent_nicknames: HashMap<i32, String>,
    summon_storage: HashMap<i32, i32>,
    mob_storage: HashMap<i32, i32>,
    /// Healing done per (healer actor) -> (skill_code, is_hot) -> aggregate.
    heal_storage: HashMap<i32, HashMap<(i32, bool), HealSkillData>>,
    /// Spawn-time / observed-peak MAX HP per entity (denominator for the HP bar).
    mob_hp_data: HashMap<i32, i64>,
    /// Live CURRENT HP per entity, from the in-place `8D <id> 02 01 00 <u32>` feed.
    mob_current_hp: HashMap<i32, i64>,
    known_player_ids: HashSet<i32>,
    /// Ids whose nickname came from an authoritative source (a 45/44 36 player
    /// spawn or the account char-list). Lower-confidence parsers may not steal
    /// such a name onto a different id. Lives parallel to `nickname_storage`:
    /// survives a combat flush, cleared by `reset_nicknames`, evicted alongside.
    authoritative_name_ids: HashSet<i32>,
    confirmed_summon_ids: HashSet<i32>,
    /// Ids that spawned via a `40/41 36` mob/summon spawn (as opposed to a
    /// `44/45 36` player spawn). A real player never spawns this way, so an
    /// entity here that deals class-band damage is a summon / spell-effect
    /// entity — it must not be flagged as a known player, and is a candidate for
    /// attribution to the same-class player.
    summon_spawn_ids: HashSet<i32>,
    /// Entity ids below the usual `>= 100` sanity floor that a spawn or identity
    /// record has proven real. The damage parser uses `>= 100` as a resync gate
    /// while walking varints, which silently discarded every hit from players
    /// whose session entity id happened to be tiny (observed live: an
    /// Elementalist at id 48 lost 939 hits plus all 114 of their pets). Ids
    /// confirmed here are allowed through that gate; unconfirmed low values are
    /// still rejected, so the gate keeps its resync value.
    low_id_entities: HashSet<i32>,
    /// Party roster from the `0x9702` packet, keyed by character name.
    party_members: HashMap<String, PartyMember>,
    party_requests: crate::capture::party_requests::Pending,
    /// Members who have left the roster, as it last had them. A fight is saved
    /// again every 30 s until the next one, and members who leave the party
    /// before its last save would otherwise go out with no level, gear score
    /// or combat power (Vakron, 2026-10-17: three of five, who left at the
    /// end of the run). See `fight_roster`.
    former_party_members: HashMap<String, PartyMember>,
    /// Members known only from a join notice (`0B 97`), not yet named by a
    /// roster. See `note_party_join`.
    joined_only: HashSet<String>,
    /// When the last roster arrived, and whether its members who have not
    /// fought should still get rows. See `party_placeholders_wanted`.
    party_roster_at_ms: i64,
    party_placeholders_hidden: bool,
    /// The party key of the last roster that had you in it; `None` outside a
    /// party. See `is_other_party`.
    own_party_key: Option<u32>,
    /// Whether a roster since the party began has had you in it. Only then
    /// does a whole roster without you say you left (see `set_party_roster_of`).
    self_in_roster: bool,
    /// The party leader's `dbid`, as the last roster of your party named it.
    party_leader: Option<u64>,
    /// Damage records since `bind_roster_names_by_class` last ran. Counted in
    /// records rather than time so a replay names players where a live meter
    /// did.
    damage_since_roster_bind: u32,
    /// Instance id the party is in. Encodes the dungeon and its difficulty
    /// tier; resolved to a name by the frontend's dungeon table. Derived from
    /// `roster_dungeon_id` and `current_map_id` by `dungeon_of_map`.
    current_dungeon_id: i32,
    /// The dungeon the party roster (`02 97`) names. It is the party's, not
    /// the player's: the roster names it while the party queues in the open
    /// world, and keeps naming it after the party has left.
    roster_dungeon_id: i32,
    /// The map the last zone load (`21 36`) named; None until one is seen.
    current_map_id: Option<i32>,
    /// The game's last word on the dungeon run (`00 61`).
    dungeon_run: Option<DungeonRun>,
    /// Your character's id, from the login record (`53 20`).
    local_dbid: Option<u64>,
    /// Login records read this run (`note_local_dbid`).
    login_records_read: u32,
    /// Power-scalar values observed per actor in its damage records. A summon
    /// inherits its owner's, so this links the two when no spawn packet (and
    /// therefore no `parent_key`) ever arrives — the case for a Cleric's Divine
    /// Aura, which the server creates without announcing. A set rather than one
    /// value because the scalar shifts as buffs come and go, and owner and summon
    /// are not always in the same buff state at the same instant.
    actor_power_scalars: HashMap<i32, HashSet<i32>>,
    hostile_target_ids: HashSet<i32>,
    dead_entity_ids: HashSet<i32>,
    /// Every death with its time and, once back up, the revive's: monsters'
    /// (`42 36` flag 3) and party members' (`note_hp`). Details marks the
    /// players' on its DPS chart. The last `MAX_DEATHS` only.
    death_log: VecDeque<(i32, i64, Option<i64>)>,
    /// The maps the player last opened, one per map (`capture::boss_map`),
    /// and a count that moves with each, for `boss_maps_since`.
    boss_maps: Vec<crate::capture::boss_map::BossMap>,
    boss_map_seq: u64,
    /// Who holds each Abyss artifact, as last told (`capture::abyss_artifacts`):
    /// each war and artifact replaced by its newer word. When it was told,
    /// and a count that moves with each, for `abyss_artifacts_since`.
    abyss_artifacts: crate::capture::abyss_artifacts::ArtifactState,
    abyss_artifacts_seen_ms: i64,
    abyss_artifacts_seq: u64,
    /// The Supply Requests boards, as last told at login
    /// (`capture::supply_requests`), and a count that moves with each.
    supply_requests: Vec<crate::capture::supply_requests::Board>,
    supply_requests_seq: u64,
    /// Ranking tables the player opened, not yet taken by the reporter
    /// (`capture::rankings`); a few at most.
    rankings: Vec<crate::capture::rankings::Ranking>,
    /// Entities whose max HP came from their spawn record, so a percentage of
    /// it can be trusted (a peak seen later may be below the real max).
    spawn_hp_ids: HashSet<i32>,
    /// Plugin SDK only (`encounter_boss_state`): each boss entity's spawn as
    /// plugins see it. Nothing the meter counts reads it.
    encounter_bosses: HashMap<i32, EncounterTrack>,
    /// The last `EncounterTrack::encounter_id` handed out.
    encounter_serial: u64,
    /// Counts resets (`flush`, `flush_combat_only`), for
    /// `EncounterTrack::max_hp`.
    encounter_generation: u64,
    /// A field boss's HP now (NPC code, whole percent, when it last changed),
    /// per entity, and the percent last handed to the sender (`take_boss_hp`).
    boss_hp_now: HashMap<i32, (i32, u8, i64)>,
    /// Each fought boss's HP as last sent, and when (`take_boss_hp`).
    boss_hp_sent: HashMap<i32, (u8, i64)>,
    /// Field boss kills and HP milestones in the open world, not yet sent
    /// (`boss_report.rs`).
    boss_events: VecDeque<BossEvent>,
    /// Party members who also run A2Tools, by name (`party_presence.rs`).
    a2tools_users: HashSet<String>,
    /// Each party member's last HP (`1b 92`): falling to 0 from above is a
    /// death. The game sends no `42 36` death for a player (Ultimate Berk,
    /// 2026-10-11: 184 monster deaths, not one of the four that died).
    last_hp: HashMap<i32, i32>,
    /// Each player's maximum HP, as the game last said
    /// (`flight_power::hp_entries`).
    hp_max: HashMap<i32, i32>,
    /// Entities whose HP is only their maximum yet (at login no HP comes
    /// before it): it rises with the maximum as that is worked out.
    hp_from_max: HashSet<i32>,
    /// Linked summons that left the world (`42 36` flag 7). Their damage over
    /// time ticks on, but the game's Damage Analyzer counts no tick after the
    /// spirit is gone, so the meter does not either. Kept through a reset, like
    /// the links; cleared when the id comes back.
    despawned_summon_ids: HashSet<i32>,
    /// Boss entity IDs identified from NPC DB boss flags
    boss_entity_ids: HashSet<i32>,
    /// Training dummies (scarecrows, punching bags) among the entities spawned,
    /// from the NPC table. Damage on them follows `held_dot_ticks`.
    training_dummy_ids: HashSet<i32>,
    /// Entities whose live HP was seen at exactly 1, the floor a training
    /// dummy stops at instead of dying.
    hp_floored_ids: HashSet<i32>,
    /// Entities that came back up from that floor without dying: training
    /// dummies, for those whose spawn (and with it the NPC code) the meter
    /// never saw. Town dummies are spawned once, so a meter started, or
    /// restarted, next to them never learned what they were, and Train mode
    /// showed nothing however long the player hit them (2026-10-07).
    hp_reset_dummy_ids: HashSet<i32>,
    /// Train time limit (Settings): how long after the player's first hit on
    /// a training dummy its damage counts; 0, no limit. Past it, every hit on
    /// a dummy is left out until the meter's refresh starts the clock again.
    train_limit_ms: i64,
    /// The meter is in Train mode: the limit applies only there.
    train_mode: bool,
    /// When that first hit landed (packet time), since the last refresh.
    train_started_at: Option<i64>,
    /// A hit was left out for it: the limit has run out.
    train_limit_hit: bool,
    /// Train mode auto-reset (Settings): your direct hit on a training dummy
    /// this long after your last one starts a new dummy fight, as the
    /// refresh would; 0, off. Until then the last one stays on the meter.
    train_auto_reset_ms: i64,
    /// Your last direct hit on a training dummy (packet time), for it.
    train_last_hit_at: Option<i64>,
    /// On a training dummy, DoT ticks that landed after their actor's latest
    /// direct hit, keyed (target, actor). They are counted when that actor
    /// hits directly again; if the player has stopped attacking, they never
    /// are, and the fight's time ends at the last direct hit. A player asked
    /// for this (issue #6): DoTs ticking on after you stop dragged a training
    /// fight's DPS down. Bosses keep every tick, since there players stop
    /// attacking to dodge.
    held_dot_ticks: HashMap<(i32, i32), Vec<ParsedDamagePacket>>,
    /// Whether the current combat segment has any boss damage
    has_boss_in_segment: bool,
    current_target: i32,

    /// The address of the game server the locked connection reads from.
    /// Korea and Taiwan share their server ids (10xx/20xx), so field boss
    /// reports from them carry it for a2tools.app to tell the two apart
    /// (`boss_report::with_host`).
    game_host: Option<std::net::Ipv4Addr>,
    /// See `note_host_server`.
    host_server: u16,

    /// Odyle energy, (basic, charged), as the game last sent it. See
    /// `StreamProcessor::parse_odyle_energy_packet`.
    odyle_energy: Option<(u32, u32)>,
    /// When the account's membership ends (unix ms; 0: the account's list
    /// holds none), from the subscription list each login sends. None until
    /// one came. See `StreamProcessor::parse_subscription_packet`.
    membership_ends: Option<i64>,
    /// The character that energy is, for the window to remember it by
    /// across a meter restart, and the content counts and Daily Duty board
    /// with it. A login's list comes some seconds before the self record
    /// naming who logged in, so until that record it has no owner
    /// (`odyle_awaits_self_record`): the name still known then can be the
    /// character before a switch. An update or a board in a session the game
    /// has named (a meter started mid-session) is theirs.
    odyle_owner: Option<String>,
    odyle_awaits_self_record: bool,
    /// The game's entry counts by entry id (`0b 61` / `0c 61`), whose owner
    /// is Odyle energy's (they come in the same list).
    content_counts: std::collections::BTreeMap<u32, [u32; 2]>,
    /// The shop's purchase limits by item id: (bought, next reset unix ms).
    /// See `parse_shop_and_craft_packet`.
    shop_limits: std::collections::BTreeMap<u32, (u32, i64)>,
    /// Crafts made by recipe id, as the crafting window or a craft last said.
    craft_counts: std::collections::BTreeMap<u32, u32>,
    /// Kinah gained today with the game's time of it (unix ms), and Abyss
    /// Points this week with the week's limit and when seen (`a5 ff` /
    /// `a6 ff`, `a9 ff`; `a7 ff` and `ac ff` since a December 2026 build). A
    /// login's (`a9 ff` just before its list, `a5 ff`
    /// just after) wait in `login_kinah` / `login_abyss_points` for the self
    /// record, so they never show under the character before.
    kinah_today: Option<(u64, i64)>,
    abyss_points: Option<(u64, u64, i64)>,
    login_kinah: Option<(u64, i64)>,
    login_abyss_points: Option<(u64, u64, i64)>,
    /// Combat power (`56 36`) that came with a login (`LOGIN_POWER_MS` after
    /// its Abyss Points), with when: whose it is waits for the self record,
    /// as `login_abyss_points` does. Taken as yours after
    /// `LOGIN_POWER_CLAIM_MS` alone.
    login_combat_power: Option<(i64, i64)>,
    /// When the game last began a login (`63 E2`, `note_login_start`): the
    /// combat power right behind it is the character being logged into's.
    login_started: Option<i64>,
    /// The game moved you to another entity (`bind_unnamed_self`), and its
    /// self record has not named that one yet: a name from the window title
    /// or Settings would be the last character's, so none is taken.
    name_awaits_game: bool,
    /// The Daily Duty board. See `parse_daily_duty_packet`.
    daily_duty: Option<DutyBoard>,
    /// The entry list's time entries (kind `01`) by id: the time and when it
    /// was seen (unix ms). An Abyss passage's usage time left (ms), the times
    /// of others. Gone again as a count.
    content_times: std::collections::BTreeMap<u32, (u64, i64)>,
    /// The time items added to each time entry (ms), by id (see
    /// `content_entry_at`): the Abyss zones' Rift Stone hours.
    content_added: std::collections::BTreeMap<u32, u64>,
    /// The character's stacks in the bag, the personal warehouse and the
    /// Server Storage (shared, so the same at each of the server's logins), by
    /// instance (`capture::inventory`), and whether a login's list came: the
    /// list at each login, then each change. Odyle energy's owner.
    inventory: std::collections::BTreeMap<u32, crate::capture::inventory::Stack>,
    inventory_known: bool,

    // Local player
    local_player_id: Option<i64>,
    /// Behind an Arc because `get_dps` reads it every 500ms and the set can hold
    /// thousands of entries; cloning it on each tick would be pure waste.
    supporters: std::sync::Arc<crate::supporters::Roster>,
    local_character_name: Option<String>,
    /// Set once the game itself has said who the local player is (the `33 36`
    /// self record). That outranks the window title and any name the UI has
    /// remembered, which can be a different character entirely. While set,
    /// `local_character_name` is the game's; `None` there means a tutorial
    /// character, which the game names with a `$`-prefixed placeholder until
    /// the player picks a name.
    local_identity_from_game: bool,
    /// Who the loot records (`04 8d` after a kill) say owns the drops, and
    /// what that has been used for. See `note_loot_owner`.
    loot_identity: LootIdentity,
    /// Each character's home server, by name, from the records that state it:
    /// the self record and loot records. See `fight_server_id`.
    player_servers: HashMap<String, u16>,
    /// The names in `player_servers` a self record placed: yours. A loot
    /// record no longer moves them, since it states a moved character's old
    /// server (#133), and the Roster then got a second row for it on that
    /// server (MattTheHuman, Beritra for a Zikel character, 2026-12-02).
    self_stated_servers: HashSet<String>,
    /// The server your last self record stated (0 when none, or when the
    /// last one was a tutorial character's). Outlives the local name, which
    /// is dropped while the game moves you to a new entity (`note_self_stats`)
    /// and comes back with the next self record: a fight saved in between is
    /// still yours, on your server. See `fight_server_id`.
    self_server: u16,
    /// The character `self_server` was stated for: another one the game
    /// names (a switch, named by loot before its own self record) forgets
    /// it, so it does not inherit the last one's server (#133).
    self_server_owner: Option<String>,
    /// The class and level your own self record last stated, with the name it
    /// was for, so a character switch does not carry the last one's over.
    self_profile: Option<(String, Option<JobClass>, Option<u32>)>,
    /// The gear score the last self record gave, with the name it was for.
    self_gear_score: Option<(String, i32)>,
    /// The combat power the last self record gave, with the name it was for.
    self_combat_power: Option<(String, i64)>,
}

#[derive(Default)]
struct LootIdentity {
    /// Each owner the loot records have named this session: the entity id
    /// they gave, and the kills (mob ids) they named them for. Kills, not
    /// records: the embedded scan sees one record again on every read of the
    /// buffer it sits in, which counted one kill dozens of times.
    owners: HashMap<String, (i32, HashSet<i32>)>,
    /// Entities the server has sent a `06 38` record about. Those go to you
    /// and your party, never to strangers fighting nearby, so a loot owner
    /// outside this set is someone else's kill. See `note_party_scope`.
    party_scope: HashSet<i32>,
    /// How many `06 38` records named each entity. See `scope_leader`.
    scope_counts: HashMap<i32, u32>,
    /// The local id in force was read from those counts, not stated by the
    /// game or chosen in the UI. See `note_party_scope`.
    local_from_scope: bool,
    /// The local id in force was read from `4A 36` records (see
    /// `note_self_stats`). `local_from_scope` is set with it, since such an id
    /// has no name either; this one keeps the `06 38` counts from moving it.
    local_from_stats: bool,
    /// The last entity `4A 36` records named in a row, other than the local
    /// id in force, and how many times in a row.
    stats_streak: Option<(i32, u32)>,
    /// The local identity currently in force came from them, not from the
    /// self record.
    applied: bool,
}

impl DataStorage {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(Inner {
                target_combat: HashMap::new(),
                last_target: HashMap::new(),
                actor_jobs: HashMap::new(),
                class_votes: HashMap::new(),
                nickname_storage: HashMap::new(),
                names_generation: 0,
                party_generation: 0,
                zone_generation: 0,
                instance_generation: 0,
                party_ended_at_ms: NEVER_MS,
                pending_nicknames: HashMap::new(),
                permanent_nicknames: HashMap::new(),
                summon_storage: HashMap::new(),
                mob_storage: HashMap::new(),
                heal_storage: HashMap::new(),
                mob_hp_data: HashMap::new(),
                mob_current_hp: HashMap::new(),
                known_player_ids: HashSet::new(),
                authoritative_name_ids: HashSet::new(),
                confirmed_summon_ids: HashSet::new(),
                summon_spawn_ids: HashSet::new(),
                low_id_entities: HashSet::new(),
                party_members: HashMap::new(),
                party_requests: Default::default(),
                former_party_members: HashMap::new(),
                joined_only: HashSet::new(),
                party_roster_at_ms: 0,
                own_party_key: None,
                self_in_roster: false,
                party_leader: None,
                damage_since_roster_bind: 0,
                party_placeholders_hidden: false,
                current_dungeon_id: 0,
                roster_dungeon_id: 0,
                current_map_id: None,
                dungeon_run: None,
                local_dbid: None,
                login_records_read: 0,
                actor_power_scalars: HashMap::new(),
                hostile_target_ids: HashSet::new(),
                dead_entity_ids: HashSet::new(),
                death_log: VecDeque::new(),
                boss_maps: Vec::new(),
                boss_map_seq: 0,
                abyss_artifacts: crate::capture::abyss_artifacts::ArtifactState { wars: Vec::new(), artifacts: Vec::new() },
                abyss_artifacts_seen_ms: 0,
                abyss_artifacts_seq: 0,
                supply_requests: Vec::new(),
                supply_requests_seq: 0,
                rankings: Vec::new(),
                spawn_hp_ids: HashSet::new(),
                encounter_bosses: HashMap::new(),
                encounter_serial: 0,
                encounter_generation: 0,
                boss_hp_now: HashMap::new(),
                boss_hp_sent: HashMap::new(),
                boss_events: VecDeque::new(),
                a2tools_users: HashSet::new(),
                last_hp: HashMap::new(),
                hp_max: HashMap::new(),
                hp_from_max: HashSet::new(),
                despawned_summon_ids: HashSet::new(),
                boss_entity_ids: HashSet::new(),
                training_dummy_ids: HashSet::new(),
                hp_floored_ids: HashSet::new(),
                hp_reset_dummy_ids: HashSet::new(),
                train_limit_ms: 0,
                train_mode: false,
                train_started_at: None,
                train_limit_hit: false,
                train_auto_reset_ms: 0,
                train_last_hit_at: None,
                held_dot_ticks: HashMap::new(),
                has_boss_in_segment: false,
                current_target: 0,
                game_host: None,
                host_server: 0,
                odyle_energy: None,
                membership_ends: None,
                odyle_owner: None,
                odyle_awaits_self_record: false,
                content_counts: Default::default(),
                shop_limits: Default::default(),
                craft_counts: Default::default(),
                kinah_today: None,
                abyss_points: None,
                login_kinah: None,
                login_abyss_points: None,
                login_combat_power: None,
                login_started: None,
                name_awaits_game: false,
                daily_duty: None,
                content_times: Default::default(),
                content_added: Default::default(),
                inventory: Default::default(),
                inventory_known: false,
                local_player_id: None,
                supporters: std::sync::Arc::new(crate::supporters::Roster::default()),
                local_character_name: None,
                local_identity_from_game: false,
                loot_identity: LootIdentity::default(),
                player_servers: HashMap::new(),
                self_stated_servers: HashSet::new(),
                self_server: 0,
                self_server_owner: None,
                self_profile: None,
                self_gear_score: None,
                self_combat_power: None,
            }),
            damage_generation: AtomicI64::new(0),
            last_damage_ms: AtomicI64::new(NEVER_MS),
            last_zone_reset_ms: AtomicI64::new(NEVER_MS),
            combat_reset_requested: AtomicBool::new(false),
            before_reset: RwLock::new(None),
            on_hit: RwLock::new(None),
            on_any_damage: RwLock::new(None),
            own_hits: Mutex::new(Vec::new()),
            own_hits_wanted: AtomicBool::new(false),
            abnormals: Mutex::new(AbnormalLog { timeline: abnormal::Timeline::default(), pruned_ms: NEVER_MS }),
            recent_casts: Mutex::new(VecDeque::with_capacity(RECENT_CASTS)),
            stagger: Mutex::new(StaggerLog::default()),
            entry: Mutex::new(Default::default()),
            death_recaps: Mutex::new(DeathRecaps::default()),
            loot_rolls: Mutex::new(Default::default()),
            genus: Mutex::new((0, None)),
            skills: Mutex::new((0, None)),
            titles_wings: Mutex::new((0, None)),
            skill_bar: Mutex::new(None),
            assumed: Mutex::new(None),
            skill_preset: Mutex::new(None),
            own_events: Mutex::new(OwnEvents::default()),
            own_charges: Mutex::new(OwnCharges::default()),
            loot: Mutex::new(Default::default()),
            gathering: Mutex::new(Default::default()),
            power: Mutex::new(Default::default()),
            black_markets: Mutex::new(Default::default()),
            flight_powers: Mutex::new(Default::default()),
            kda: Mutex::new(Kda::default()),
            target: Mutex::new(TargetState::default()),
        }
    }

    /// Each stacking abnormal's stack limit (`abnormal::stack_limits`), so a
    /// stack pushed out past it ends where the game ends it.
    pub fn set_abnormal_stack_limits(&self, limits: HashMap<u32, u32>) {
        self.abnormals.lock().timeline.set_stack_limits(limits);
    }

    /// Hand one framed packet to the buff timeline, at the current time.
    pub fn note_abnormal_packet(&self, packet: &[u8]) {
        let ms = now_ms();
        let mut log = self.abnormals.lock();
        // A replay's clock can jump back, to another capture: prune again.
        if ms >= log.pruned_ms.saturating_add(ABNORMAL_PRUNE_EVERY_MS) || ms < log.pruned_ms {
            log.timeline.prune(ms.saturating_sub(ABNORMAL_RETENTION_MS));
            log.pruned_ms = ms;
        }
        log.timeline.note(ms, packet);
    }

    /// Every abnormal instance on any time from `start_ms` to `end_ms`.
    pub fn abnormal_instances(&self, start_ms: i64, end_ms: i64) -> Vec<abnormal::Instance> {
        self.abnormals.lock().timeline.instances_between(start_ms, end_ms)
    }

    /// Stat records (your own stat sheet) from `start_ms` to `end_ms`.
    pub fn stat_events(&self, start_ms: i64, end_ms: i64) -> Vec<abnormal::StatEvent> {
        let log = self.abnormals.lock();
        log.timeline.stats.iter().filter(|s| s.ms >= start_ms && s.ms <= end_ms).cloned().collect()
    }

    /// Your stats in a fight from `start_ms` to `end_ms` (the sheet at its
    /// start, the changes in it), for its record.
    pub fn fight_stats(&self, start_ms: i64, end_ms: i64) -> Option<abnormal::FightStats> {
        self.abnormals.lock().timeline.fight_stats(start_ms, end_ms)
    }

    /// A framed packet: a map load, roster or spawn is kept for slices
    /// (`entry_ledger`).
    pub fn note_entry_packet(&self, packet: &[u8]) {
        self.entry.lock().note(now_ms(), packet);
    }

    /// The map loads, rosters and spawns kept for slices.
    pub fn entry_packets(&self) -> super::entry_ledger::EntryPackets {
        self.confirm_restored_entry();
        self.entry.lock().packets(now_ms())
    }

    /// Read back the ledger a previous run of the meter kept at `path`. It
    /// waits for the game to name you before it is used (`entry_ledger`).
    pub fn restore_entry_ledger(&self, path: &std::path::Path) {
        if let Some(saved) = super::entry_ledger::load(path, now_ms()) {
            tracing::info!("entry ledger: read back for map {}, entity {}", saved.map_id, saved.local_id);
            self.entry.lock().restore(saved);
        }
    }

    /// The ledger to write, if it changed (`EntryLedger::take_save`).
    pub fn entry_ledger_to_save(&self) -> Option<Option<super::entry_ledger::Saved>> {
        self.confirm_restored_entry();
        let (local_id, roster_dungeon) = {
            let inner = self.inner.read();
            (game_local_id(&inner), inner.roster_dungeon_id)
        };
        self.entry.lock().take_save(local_id, roster_dungeon)
    }

    /// Once the game has named you, a ledger read back is this instance's or
    /// none; this one's also says where you are, when nothing else has yet.
    fn confirm_restored_entry(&self) {
        if !self.entry.lock().has_restored() {
            return;
        }
        let Some(local_id) = game_local_id(&self.inner.read()) else { return };
        let Some(saved) = self.entry.lock().confirm(local_id) else { return };
        let mut inner = self.inner.write();
        if inner.current_map_id.is_none() {
            inner.current_map_id = Some(saved.map_id);
            if inner.roster_dungeon_id == 0 {
                inner.roster_dungeon_id = saved.roster_dungeon;
            }
            inner.current_dungeon_id = dungeon_of_map(inner.roster_dungeon_id, inner.current_map_id);
        }
    }

    /// The stat records to put in a slice: the last whole sheet and the
    /// changes since, as framed packets with their capture times.
    pub fn stat_packets(&self) -> Vec<(i64, Vec<u8>)> {
        self.abnormals.lock().timeline.stat_packets.clone()
    }

    /// Your stat sheet as it is now.
    pub fn own_stat_sheet(&self) -> abnormal::StatSheet {
        self.abnormals.lock().timeline.stat_sheet_at(i64::MAX)
    }

    /// Your stat sheet as it is now, when stat records were read since
    /// `seq`: the next `seq` with it.
    pub fn own_stats_since(&self, seq: u64) -> Option<(u64, abnormal::StatSheet)> {
        let log = self.abnormals.lock();
        let now = log.timeline.stat_seq;
        (now != seq).then(|| (now, log.timeline.stat_sheet_at(i64::MAX)))
    }

    /// Instances held by the buff timeline, ended and still on.
    pub fn abnormal_count(&self) -> usize {
        self.abnormals.lock().timeline.len()
    }

    /// A fight's buffs and debuffs: the tracks (`abnormal::tracks`) on any
    /// time from `start_ms` to `end_ms` on `entities` and on their summons,
    /// every entity's when `entities` is empty. A caster is resolved to the
    /// owner of its summon chain, so a spirit's buff is its summoner's.
    pub fn fight_abnormal_tracks(&self, start_ms: i64, end_ms: i64, entities: &HashSet<i32>) -> Vec<abnormal::Track> {
        let links = self.get_summon_data();
        let instances: Vec<abnormal::Instance> = self
            .abnormal_instances(start_ms, end_ms)
            .into_iter()
            .filter(|i| {
                entities.is_empty()
                    || entities.contains(&i.entity)
                    || entities.contains(&summon_resolver::resolve(i.entity, &links))
            })
            .collect();
        abnormal::tracks(&instances, |caster| summon_resolver::resolve(caster, &links))
    }

    /// Forget the buff timeline, for a capture from another session.
    pub fn forget_abnormals(&self) {
        self.abnormals.lock().timeline.clear();
    }

    /// The stagger gauge an entity's spawn carries (its starting value).
    pub fn note_stagger_spawn(&self, entity: i32, max: u32, rest: u32) {
        self.stagger.lock().note_spawn(entity, max, rest);
    }

    /// How far `entity`'s stagger gauge is worn down, 0-100, if it has one.
    pub fn stagger_pct(&self, entity: i32) -> Option<f64> {
        let (max, rest) = self.stagger.lock().gauge(entity)?;
        stagger_percent(max, rest)
    }

    /// A gauge update (`05 E0 .. 03 01`), at the current time.
    pub fn note_stagger_gauge(&self, entity: i32, max: u32, rest: u32, status: u8) {
        tracing::debug!("Stagger gauge: entity {} at {}/{} status {}", entity, rest, max, status);
        self.stagger.lock().note_gauge(entity, max, rest, status, now_ms());
    }

    /// A gauge broke (`05 E0 .. 00 03 02`), at the current time.
    pub fn note_stagger_break(&self, entity: i32) {
        tracing::debug!("Stagger gauge: entity {} broken", entity);
        self.stagger.lock().note_break(entity, now_ms());
    }

    /// A hit with a value, or a DoT tick, that the next update of the
    /// target's gauge may take (`StaggerLog::note_hit`).
    pub fn note_stagger_hit(&self, target: i32, actor: i32, skill: i32, dot: bool) {
        self.stagger.lock().note_hit(target, actor, skill, now_ms(), dot);
    }

    /// An entry of a hit with no value (`StaggerLog::note_hit_entry`).
    pub fn note_stagger_hit_entry(&self, target: i32, actor: i32, skill: i32) {
        self.stagger.lock().note_hit_entry(target, actor, skill);
    }

    /// The gauge of `entity` as last known: (max, rest).
    #[cfg(test)]
    pub fn stagger_gauge(&self, entity: i32) -> Option<(u32, u32)> {
        self.stagger.lock().gauge(entity)
    }

    /// Stagger taken off the gauges of `entities` by each actor and skill
    /// from `start_ms` to `end_ms`, summons as themselves (the meter resolves
    /// them as it does damage). Deductions with no actor are left out.
    pub fn stagger_totals(&self, start_ms: i64, end_ms: i64, entities: &HashSet<i32>) -> HashMap<(i32, i32), i64> {
        let mut out: HashMap<(i32, i32), i64> = HashMap::new();
        for w in self.stagger.lock().windows_between(start_ms, end_ms) {
            if !entities.contains(&w.entity) {
                continue;
            }
            for h in w.hits.iter().filter(|h| h.actor != 0 && h.ms >= start_ms && h.ms <= end_ms) {
                *out.entry((h.actor, h.skill)).or_default() += h.value as i64;
            }
        }
        out
    }

    /// The stagger window open on `entity`, if any.
    #[cfg(test)]
    pub fn stagger_open_window(&self, entity: i32) -> Option<crate::combat::stagger::Window> {
        self.stagger.lock().open_window(entity).cloned()
    }

    /// The stagger windows with a deduction from `start_ms` to `end_ms`
    /// (`StaggerLog::windows_between`), for a fight starting at `start_ms`:
    /// times from its start, summons resolved to their owners.
    pub fn fight_stagger(&self, start_ms: i64, end_ms: i64) -> Vec<StaggerWindow> {
        let windows = self.stagger.lock().windows_between(start_ms, end_ms);
        let inner = self.inner.read();
        windows
            .into_iter()
            .map(|w| StaggerWindow {
                entity: w.entity,
                mob_code: inner.mob_storage.get(&w.entity).copied().unwrap_or(0),
                max: w.max,
                start: w.start_ms - start_ms,
                end: w.end_ms.unwrap_or(end_ms) - start_ms,
                result: w.outcome().unwrap_or(Outcome::Missed),
                ended: w.ended.unwrap_or(End::FightEnd),
                missing: w.missing,
                incomplete: w.incomplete,
                hits: w
                    .hits
                    .iter()
                    .map(|h| StaggerHit {
                        t: h.ms - start_ms,
                        actor: summon_resolver::resolve(h.actor, &inner.summon_storage),
                        skill: h.skill,
                        value: h.value,
                        ambiguous: h.ambiguous,
                    })
                    .collect(),
            })
            .collect()
    }

    /// Called when a self/world teleport (zone-change opcode) is seen. Resets
    /// combat data only if not in active combat (lull) and not recently reset
    /// (debounce), so the meter starts clean on entering a dungeon/instance
    /// without ever wiping an in-progress fight. Returns true if it reset.
    pub fn note_zone_change(&self) -> bool {
        let now = now_ms();
        if now.saturating_sub(self.last_damage_ms.load(Ordering::Relaxed)) < ZONE_RESET_LULL_MS {
            return false; // mid-combat teleport — ignore
        }
        if now.saturating_sub(self.last_zone_reset_ms.load(Ordering::Relaxed)) < ZONE_RESET_DEBOUNCE_MS {
            return false; // already reset moments ago
        }
        {
            let inner = self.inner.read();
            if inner.target_combat.is_empty() {
                return false; // nothing to clear
            }
        }
        self.last_zone_reset_ms.store(now, Ordering::Relaxed);
        self.run_before_reset();
        // Preserve identity across the reset: a teleport within the same instance
        // keeps everyone's entity ids, so wiping nicknames/known-players/summons
        // would drop your party (and you) to raw ids until they happen to be
        // re-broadcast. Clear only the per-segment damage aggregates.
        self.flush_combat_only();
        self.combat_reset_requested.store(true, Ordering::Relaxed);
        tracing::info!("Zone change detected — combat data reset (identity preserved)");
        true
    }

    /// Have `hook` run before every automatic combat reset (zone change, end of
    /// a party). Combat data used to be cleared without saving: leaving an
    /// instance right after a kill lost everything since the last auto-save
    /// (issue #19).
    pub fn set_before_reset(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.before_reset.write() = Some(Arc::new(hook));
    }

    /// Called with every hit that counts as damage on a target, right after it
    /// is applied, for a program built on this crate that keeps its own record
    /// of hits. The aggregates keep only each hit's time; this is where a
    /// hit's own damage and flags can still be seen. Runs under the storage
    /// lock: copy what is needed and return, never call back in here.
    pub fn set_on_hit(&self, hook: impl Fn(&ParsedDamagePacket) + Send + Sync + 'static) {
        *self.on_hit.write() = Some(Arc::new(hook));
    }

    /// Called with every damage record as parsed, before anything decides
    /// whether it counts: also an NPC's hit on a player whose spawn the
    /// capture never had (`rederive::boss_from_skills` names a boss by its
    /// own skills). Runs with no lock of ours held.
    pub fn set_on_any_damage(&self, hook: impl Fn(&ParsedDamagePacket) + Send + Sync + 'static) {
        *self.on_any_damage.write() = Some(Arc::new(hook));
    }

    /// Damage Numbers on or off: while off, no hit is kept for it.
    pub fn want_own_hits(&self, on: bool) {
        self.own_hits_wanted.store(on, Ordering::Relaxed);
        if !on {
            self.own_hits.lock().clear();
        }
    }

    /// Your hits and your summons' since the last call, oldest first.
    pub fn take_own_hits(&self) -> Vec<OwnHit> {
        std::mem::take(&mut *self.own_hits.lock())
    }

    /// Keep `pdp` for Damage Numbers if it is yours (or your summon's,
    /// `actor` resolved) and not on yourself.
    fn capture_own_hit(&self, inner: &Inner, pdp: &ParsedDamagePacket, actor: i32) {
        if !self.own_hits_wanted.load(Ordering::Relaxed) {
            return;
        }
        let Some(me) = inner.local_player_id else { return };
        if i64::from(actor) != me || i64::from(pdp.target_id()) == me || pdp.total_damage() <= 0 {
            return;
        }
        let has = |s: SpecialDamage| pdp.specials().contains(&s);
        let hit = OwnHit {
            at: pdp.timestamp(),
            skill: pdp.skill_code(),
            damage: i64::from(pdp.total_damage()),
            hits: 1 + pdp.multi_hit_count().max(0) as u32,
            crit: has(SpecialDamage::Critical),
            back: has(SpecialDamage::Back),
            front: has(SpecialDamage::Frontal),
            perfect: has(SpecialDamage::Perfect),
            double: has(SpecialDamage::Double),
            dot: pdp.is_dot(),
            target: pdp.target_id(),
            heal: false,
            incoming: false,
            item: false,
            miss: false,
        };
        let mut hits = self.own_hits.lock();
        // Nobody took them (the window closed in between): the newest only.
        if hits.len() >= OWN_HITS_KEPT {
            hits.drain(..OWN_HITS_KEPT / 2);
        }
        hits.push(hit);
    }

    /// Keep a miss for Damage Numbers if the hit was yours (or your summon's).
    fn capture_own_miss(&self, inner: &Inner, target: i32, actor: i32, skill: i32) {
        if !self.own_hits_wanted.load(Ordering::Relaxed) {
            return;
        }
        let Some(me) = inner.local_player_id else { return };
        if i64::from(summon_resolver::resolve(actor, &inner.summon_storage)) != me || i64::from(target) == me {
            return;
        }
        self.keep_own_hit(OwnHit {
            at: now_ms(),
            skill,
            damage: 0,
            hits: 1,
            crit: false,
            back: false,
            front: false,
            perfect: false,
            double: false,
            dot: false,
            target,
            heal: false,
            incoming: false,
            item: false,
            miss: true,
        });
    }

    /// Keep a heal for Damage Numbers if it is yours (or your summon's). Not
    /// passive HP regeneration (`PASSIVE_REGEN_SKILL`), which everyone has.
    fn capture_own_heal(&self, inner: &Inner, actor: i32, target: i32, skill: i32, amount: i64, is_hot: bool, at: i64) {
        if !self.own_hits_wanted.load(Ordering::Relaxed) || skill == PASSIVE_REGEN_SKILL {
            return;
        }
        let Some(me) = inner.local_player_id else { return };
        if i64::from(summon_resolver::resolve(actor, &inner.summon_storage)) != me {
            // Another's heal on you: the incoming side.
            if target != 0
                && incoming_heal_shown(skill, amount)
                && i64::from(summon_resolver::resolve(target, &inner.summon_storage)) == me
            {
                self.keep_own_hit(OwnHit {
                    at,
                    skill,
                    damage: amount,
                    hits: 1,
                    crit: false,
                    back: false,
                    front: false,
                    perfect: false,
                    double: false,
                    dot: is_hot,
                    target,
                    heal: true,
                    incoming: true,
                    item: false,
                    miss: false,
                });
            }
            return;
        }
        let hit = OwnHit {
            at,
            skill,
            damage: amount,
            hits: 1,
            crit: false,
            back: false,
            front: false,
            perfect: false,
            double: false,
            dot: is_hot,
            target: 0,
            heal: true,
            incoming: false,
            item: is_item_skill(skill),
            miss: false,
        };
        let mut hits = self.own_hits.lock();
        if hits.len() >= OWN_HITS_KEPT {
            hits.drain(..OWN_HITS_KEPT / 2);
        }
        hits.push(hit);
    }

    /// Keep a hit on you from someone else (a monster, a player) for
    /// Floating Numbers' incoming side: `heal` for another player's heal or
    /// buff that the game sends as a hit (`is_friendly_action`).
    fn capture_incoming(&self, inner: &Inner, pdp: &ParsedDamagePacket, heal: bool) {
        if !self.own_hits_wanted.load(Ordering::Relaxed) || pdp.total_damage() <= 0 {
            return;
        }
        let Some(me) = inner.local_player_id else { return };
        let actor = summon_resolver::resolve(pdp.actor_id(), &inner.summon_storage);
        let target = summon_resolver::resolve(pdp.target_id(), &inner.summon_storage);
        if i64::from(target) != me || i64::from(actor) == me {
            return;
        }
        if heal && !incoming_heal_shown(pdp.skill_code(), i64::from(pdp.total_damage())) {
            return;
        }
        let has = |s: SpecialDamage| pdp.specials().contains(&s);
        self.keep_own_hit(OwnHit {
            at: pdp.timestamp(),
            skill: pdp.skill_code(),
            damage: i64::from(pdp.total_damage()),
            hits: 1 + pdp.multi_hit_count().max(0) as u32,
            crit: !heal && has(SpecialDamage::Critical),
            back: !heal && has(SpecialDamage::Back),
            front: !heal && has(SpecialDamage::Frontal),
            perfect: false,
            double: false,
            dot: pdp.is_dot(),
            target: pdp.target_id(),
            heal,
            incoming: true,
            item: false,
            miss: false,
        });
    }

    /// A damage-over-time tick on you from a monster, for Floating Numbers'
    /// incoming side: the parser keeps only players' DoTs (an allowlist), so
    /// a monster's ticks never reach `append_damage`.
    pub fn note_incoming_dot(&self, actor: i32, target: i32, skill: i32, amount: i64, at: i64) {
        if !self.own_hits_wanted.load(Ordering::Relaxed) || amount <= 1 || !(1_000_000..=9_999_999).contains(&skill) {
            return;
        }
        let inner = self.inner.read();
        let Some(me) = inner.local_player_id else { return };
        let actor = summon_resolver::resolve(actor, &inner.summon_storage);
        let on = summon_resolver::resolve(target, &inner.summon_storage);
        if i64::from(on) != me || i64::from(actor) == me || inner.known_player_ids.contains(&actor) {
            return;
        }
        drop(inner);
        self.keep_own_hit(OwnHit {
            at,
            skill,
            damage: amount,
            hits: 1,
            crit: false,
            back: false,
            front: false,
            perfect: false,
            double: false,
            dot: true,
            target,
            heal: false,
            incoming: true,
            item: false,
            miss: false,
        });
    }

    fn keep_own_hit(&self, hit: OwnHit) {
        let mut hits = self.own_hits.lock();
        if hits.len() >= OWN_HITS_KEPT {
            hits.drain(..OWN_HITS_KEPT / 2);
        }
        hits.push(hit);
    }

    fn notify_hit(&self, pdp: &ParsedDamagePacket) {
        if let Some(hook) = self.on_hit.read().as_ref() {
            hook(pdp);
        }
    }

    fn run_before_reset(&self) {
        let hook = self.before_reset.read().clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// When the meter last counted damage, dealt or taken (clock ms);
    /// `None` if it has not since the meter started. "Hide out of combat"
    /// (app.rs) times its wait from it.
    pub fn last_damage_ms(&self) -> Option<i64> {
        Some(self.last_damage_ms.load(Ordering::Relaxed)).filter(|&ms| ms != NEVER_MS)
    }

    /// When the last zone-change combat reset happened (clock ms), `NEVER_MS`
    /// if it has not.
    pub fn last_zone_reset_ms(&self) -> i64 {
        self.last_zone_reset_ms.load(Ordering::Relaxed)
    }

    /// When the party last ended (`end_party`, which resets combat too),
    /// clock ms; `NEVER_MS` if it has not.
    pub fn party_ended_at_ms(&self) -> i64 {
        self.inner.read().party_ended_at_ms
    }

    /// Consumed by the dps calculator to drop its cached snapshot/saved-target
    /// state after a zone-change combat reset.
    pub fn take_combat_reset_requested(&self) -> bool {
        self.combat_reset_requested.swap(false, Ordering::Relaxed)
    }

    pub fn damage_generation(&self) -> i64 {
        self.damage_generation.load(Ordering::Relaxed)
    }

    /// A blank name is none: the last session's, set as the meter starts, can
    /// be "", and held as a name it kept the meter from taking the last
    /// character played, and with them their kept skill bar (2026-12-19).
    pub fn set_local_character_name(&self, name: Option<String>) {
        self.inner.write().local_character_name = name.filter(|n| !n.trim().is_empty());
    }

    /// A name the player typed: theirs to give, even after a switch the
    /// game's self record has not named yet.
    pub fn set_typed_character_name(&self, name: Option<String>) {
        let mut inner = self.inner.write();
        inner.name_awaits_game = false;
        inner.local_character_name = name.filter(|n| !n.trim().is_empty());
    }

    /// The game moved you to another entity and has not said who that is:
    /// a name from the window title or Settings is not taken (#213).
    pub fn name_awaits_game(&self) -> bool {
        self.inner.read().name_awaits_game
    }

    /// The game began a login (`63 E2`): sent first in every login,
    /// character switches and reconnects alike, and at no other time
    /// (#213: 10 of 10 logins; 5 of 5 here, 6-9 s before the self record).
    /// Unlike `53 20`, which some players never get, it always comes; it
    /// names no one.
    pub fn note_login_start(&self) {
        tracing::info!("login started");
        let mut inner = self.inner.write();
        inner.login_started = Some(now_ms());
        inner.party_requests = Default::default();
    }

    pub fn local_character_name(&self) -> Option<String> {
        self.inner.read().local_character_name.clone()
    }

    /// Record who the game says the local player is. `name` is `None` for a
    /// tutorial character. Returns whether anything changed.
    pub fn set_local_identity_from_game(&self, id: i64, name: Option<String>) -> bool {
        let mut inner = self.inner.write();
        let changed = !inner.local_identity_from_game
            || inner.local_player_id != Some(id)
            || inner.local_character_name != name
            || inner.loot_identity.applied;
        inner.loot_identity.applied = false;
        inner.login_started = None;
        if let Some(kinah) = inner.login_kinah.take() {
            inner.kinah_today = Some(kinah);
        }
        if let Some(points) = inner.login_abyss_points.take() {
            inner.abyss_points = Some(points);
        }
        // The login's combat power is this character's. Their self record's
        // own, if it states one, replaces it straight after.
        // Only the login just before it: the self record follows within
        // seconds (4-8 s), and an older one was the last character's.
        if let (Some((cp, at)), Some(n)) = (inner.login_combat_power.take(), name.as_deref()) {
            if now_ms() - at <= LOGIN_POWER_CLAIM_MS {
                inner.self_combat_power = Some((n.to_string(), cp));
            } else if inner.local_character_name.is_some() {
                // Held past its wait, it was taken as the one then named.
                inner.self_combat_power = inner.local_character_name.clone().map(|o| (o, cp));
            }
        }
        let known = inner.odyle_energy.is_some()
            || !inner.content_counts.is_empty()
            || !inner.content_times.is_empty()
            || inner.inventory_known
            || inner.daily_duty.is_some()
            || !inner.shop_limits.is_empty()
            || !inner.craft_counts.is_empty()
            || inner.kinah_today.is_some()
            || inner.abyss_points.is_some();
        if known && (inner.odyle_awaits_self_record || inner.odyle_owner.is_none()) {
            inner.odyle_owner = name.clone();
            inner.odyle_awaits_self_record = false;
        }
        // The game hands entity ids out again (zone loads, character
        // switches), and the class an id's skills voted for was then its
        // last holder's. Another player's spawn record clears it; you never
        // get one for yourself, so a settled vote stayed on your row until
        // the meter restarted: an alt Chanter shown as a Gladiator
        // (2026-12-28). The self record comes on every login and zone load:
        // an id that isn't the one you had, or another character's name,
        // starts over (and `note_self_profile` names the class).
        let other_character = inner.local_identity_from_game && inner.local_character_name != name;
        if other_character {
            inner.party_requests = Default::default();
        }
        if inner.local_player_id != Some(id) || other_character {
            let key = id as i32;
            inner.class_votes.remove(&key);
            inner.actor_jobs.remove(&key);
        }
        set_game_identity(&mut inner, id, name);
        changed
    }

    /// The loot from a mob that just died belongs to `owner_id`, named `name`.
    ///
    /// The self record that names you arrives on login and zone loads, so a
    /// meter started mid-session can go a long while without it. Loot records
    /// fill that gap: they name the player whose kill it was, and mostly that
    /// is you. Not always: a kill by someone nearby reaches you too, inside
    /// another packet (2026-10-04, "Deityclaire" a second into a capture whose
    /// player was Naicha). So they are a vote. Until the self record arrives,
    /// you are the owner named most often, while that owner leads outright;
    /// a tie means not knowing. A configured name already matched to a player
    /// in the world is kept. Returns whether the local identity changed.
    ///
    /// Taking the first name and ignoring loot records for good once a second
    /// appeared left that capture with no local player at all.
    pub fn note_loot_owner(&self, mob_id: i32, owner_id: i32, name: &str) -> bool {
        let mut inner = self.inner.write();
        let loot = &mut inner.loot_identity;
        let entry = loot.owners.entry(name.to_string()).or_insert_with(|| (owner_id, HashSet::new()));
        entry.0 = owner_id;
        if entry.1.len() < 10_000 {
            entry.1.insert(mob_id);
        }
        // Only you and your party: a stranger farming nearby out-killed the
        // player in one capture, 3 to 2, and took over as "you".
        let scope = &loot.party_scope;
        let mut ranked: Vec<(&String, i32, usize)> = loot
            .owners
            .iter()
            .filter(|(_, (id, _))| scope.contains(id))
            .map(|(n, (id, kills))| (n, *id, kills.len()))
            .collect();
        ranked.sort_by(|a, b| b.2.cmp(&a.2));
        let leader = match ranked.as_slice() {
            [] => return false, // nobody of yours yet: not evidence either way
            [first] => Some((first.0.clone(), first.1)),
            [first, second, ..] if first.2 > second.2 => Some((first.0.clone(), first.1)),
            _ => None,
        };
        let Some((name, owner_id)) = leader else {
            let was_applied = std::mem::take(&mut loot.applied);
            tracing::info!("loot records name several players equally; not using them to identify you");
            if was_applied {
                // Back to not knowing: the UI's name and the self record decide.
                inner.local_identity_from_game = false;
                inner.local_player_id = None;
                return true;
            }
            return false;
        };
        let name = name.as_str();
        if inner.local_identity_from_game && !inner.loot_identity.applied {
            return false; // the self record has spoken
        }
        // Your own-stats records have said which entity is you: loot can
        // name that entity, not move you off it.
        if inner.loot_identity.local_from_stats && inner.local_player_id != Some(owner_id as i64) {
            return false;
        }
        let configured_and_found = inner.local_player_id.is_some_and(|id| {
            let configured = inner.local_character_name.as_deref().map(str::trim);
            configured.is_some() && inner.nickname_storage.get(&(id as i32)).map(String::as_str) == configured
        });
        if configured_and_found && inner.local_character_name.as_deref().map(str::trim) != Some(name) {
            return false;
        }
        if inner.local_identity_from_game
            && inner.local_player_id == Some(owner_id as i64)
            && inner.local_character_name.as_deref() == Some(name)
        {
            return false;
        }
        inner.loot_identity.applied = true;
        set_game_identity(&mut inner, owner_id as i64, Some(name.to_string()));
        true
    }

    /// The server sent a `06 38` record about `entity_id`.
    ///
    /// Measured on every capture at hand: in the Global ones it names the
    /// local player hundreds of times and players nearby never; in older
    /// Korean/Taiwanese ones, party members too. So it marks you and your
    /// party, which is what tells your loot from a stranger's.
    pub fn note_party_scope(&self, entity_id: i32) {
        if !(100..=9_999_999).contains(&entity_id) {
            return;
        }
        let mut inner = self.inner.write();
        let scope = &mut inner.loot_identity.party_scope;
        if scope.len() < 10_000 {
            scope.insert(entity_id);
        }
        let counts = &mut inner.loot_identity.scope_counts;
        if counts.len() >= 10_000 && !counts.contains_key(&entity_id) {
            return;
        }
        let count = counts.entry(entity_id).or_insert(0);
        *count += 1;
        // A meter opened mid-session has no self record until the next zone
        // load, and loot records only come with kills: at the training dummies
        // that was 18 minutes of not knowing who you are (2026-10-07), so no
        // fight of yours in Boss mode and your row unmarked. These records
        // name you all along, so until the game says otherwise, you are the
        // player they name far more often than anyone.
        if *count % 8 != 0 {
            return;
        }
        let undecided = inner.local_player_id.is_none() || inner.loot_identity.local_from_scope;
        if inner.local_identity_from_game || !undecided || inner.loot_identity.local_from_stats {
            return;
        }
        if let Some(leader) = scope_leader(&inner) {
            if inner.local_player_id != Some(leader as i64) {
                tracing::info!("party-scope records: local player -> entity {}", leader);
                inner.local_player_id = Some(leader as i64);
                inner.loot_identity.local_from_scope = true;
            }
        }
    }

    /// The server sent a `4A 36` record about `entity_id`.
    ///
    /// These go to the local player about the local player alone: in every
    /// capture at hand that has them (EU, 2026-10-01 to 2026-10-09) each
    /// entity they name is one the self record names as you, never a party
    /// member, a spirit or a mob. They start the moment a zone loads, ahead
    /// of the self record, and keep coming while you play.
    ///
    /// The self record (`33 36`) is sent on a zone load and, at best, every
    /// few minutes after, so an id it stated goes stale whenever a load's copy
    /// is missed: a 17 KB bundle at a dungeon's entrance threw the framing
    /// out and swallowed it (2026-10-09), and the meter kept the previous
    /// zone's id for two and a half minutes, a boss fight with it, your row
    /// saved as a masked `#id`. So when these name another entity three times
    /// running, that entity is you. It gets no name: the one the game last
    /// stated, like the UI's, can be another character's after a switch. The
    /// next self record names it.
    /// Returns whether the local identity changed.
    pub fn note_self_stats(&self, entity_id: i32) -> bool {
        const RECORDS_IN_A_ROW: u32 = 3;
        if !(100..=9_999_999).contains(&entity_id) {
            return false;
        }
        let mut inner = self.inner.write();
        if inner.local_player_id == Some(entity_id as i64) {
            inner.loot_identity.stats_streak = None;
            return false;
        }
        let streak = match inner.loot_identity.stats_streak {
            Some((id, n)) if id == entity_id => n + 1,
            _ => 1,
        };
        inner.loot_identity.stats_streak = Some((entity_id, streak));
        if streak < RECORDS_IN_A_ROW {
            return false;
        }
        tracing::info!(
            "own-stats records: local player -> entity {} (was {:?})",
            entity_id,
            inner.local_player_id
        );
        bind_unnamed_self(&mut inner, entity_id);
        true
    }

    /// The server's login record (`53 20`; `17 D2` since the December 2026
    /// build) named `entity_id` as you.
    ///
    /// It is sent once as you enter the world (login, character switch,
    /// server transfer), just before the map load: on 2026-11-12 (Global)
    /// 0.17 s ahead of the `4A 36` records that would have moved you and 8 s
    /// ahead of the self record. It names no one but you, so one is enough.
    /// Like the `4A 36` records it carries no name, and the name the game
    /// last stated may be another character's; the self record that follows
    /// names this one.
    /// Returns whether the local identity changed.
    pub fn note_login_record(&self, entity_id: i32) -> bool {
        if !(100..=9_999_999).contains(&entity_id) {
            return false;
        }
        let mut inner = self.inner.write();
        if inner.local_player_id == Some(entity_id as i64) {
            return false;
        }
        tracing::info!(
            "login record: local player -> entity {} (was {:?})",
            entity_id,
            inner.local_player_id
        );
        bind_unnamed_self(&mut inner, entity_id);
        true
    }

    /// Whether the UI may make `actor_id` the local player (`bind_local_actor_id`).
    ///
    /// Each meter window (the meter, History, every Details window) sends
    /// back the id it last saw whenever that changes, and binding one puts
    /// the local name on it, which takes the name off whichever entity had
    /// it. So once the self record has named you, only an id the player typed
    /// (`manual`) may move you; an echo of an older one is dropped. A player's
    /// fight (2026-10-09) was saved with their own row a masked, nameless
    /// `#id`, though the self record had named them on that entity six
    /// minutes before and a replay of the packets keeps the name on it: a
    /// bind like this is the one path that takes both the name and "you"
    /// off an entity.
    ///
    /// Never one of the meter's own rows, even typed: a meter started inside
    /// a dungeon (2026-12-28) gets the roster before anyone's entity, so you
    /// too have a placeholder row under your name, and the window bound it.
    /// Your name went onto the placeholder, and your own entity's row read as
    /// its bare id for the whole fight.
    pub fn ui_may_bind_local_id(&self, actor_id: i64, manual: bool) -> bool {
        !is_meter_row(actor_id)
            && (manual || !self.local_identity_from_self_record() || self.local_player_id() == Some(actor_id))
    }

    /// The local id was read from `06 38` counts rather than stated by the
    /// game or the UI. Such an id has no name: the UI's is not attached to it,
    /// since after a character switch the window title and the remembered
    /// name can be another character's.
    pub fn local_id_from_scope(&self) -> bool {
        self.inner.read().loot_identity.local_from_scope
    }

    /// `name`'s home server, as a loot record states it: not for a name your
    /// own self record placed (`note_self_record_server`).
    pub fn note_player_server(&self, name: &str, server_id: u16) {
        if self.inner.read().self_stated_servers.contains(name) {
            return;
        }
        self.put_player_server(name, server_id, false);
    }

    /// Your `name`'s server, as your own self record states it: where the
    /// character is now, which no loot record overrides.
    pub fn note_self_record_server(&self, name: &str, server_id: u16) {
        self.put_player_server(name, server_id, true);
    }

    fn put_player_server(&self, name: &str, server_id: u16, from_self: bool) {
        // Only a server that exists: a misread one stuck to a player and went
        // out with their boss reports (2258 for ten days, 2026-10-27).
        if !crate::capture::servers::exists(server_id) {
            return;
        }
        let mut inner = self.inner.write();
        if from_self && inner.self_stated_servers.len() < 1_000 {
            inner.self_stated_servers.insert(name.to_string());
        }
        // Bounded: one entry per character met, and a session meets hundreds.
        if inner.player_servers.len() < 10_000 || inner.player_servers.contains_key(name) {
            inner.player_servers.insert(name.to_string(), server_id);
        }
    }

    /// `name`'s home server, if a self or loot record has stated it; else 0.
    pub fn player_server(&self, name: &str) -> u16 {
        self.inner.read().player_servers.get(name.trim()).copied().unwrap_or(0)
    }

    /// The server to file `name` under in a saved fight, as the game's
    /// records state it. You: your self record's, the game's word on where you
    /// are, and Some(0), unknown, when none has come this session, never a
    /// guess (#128). Anyone else: what a self or loot record stated, None when
    /// nothing has, for the caller's roster value. Both come before the
    /// roster's, the top bits of an id a character moved to another server
    /// keeps, so it names the old one.
    pub fn stated_server(&self, name: &str) -> Option<u16> {
        let name = name.trim();
        let inner = self.inner.read();
        if inner.local_character_name.as_deref().map(str::trim) == Some(name) {
            return Some(inner.self_server);
        }
        inner.player_servers.get(name).copied()
    }

    /// The server a saved fight is filed under: your self record's, 0
    /// (unknown) when none has come this session. Not `fight_server_id`,
    /// whose fallbacks (your roster entry, the connected host's server, the
    /// party's majority) guess, and guessed wrong for a moved character or in
    /// a cross-server dungeon (#128). The game sends the record on every zone
    /// you enter.
    pub fn self_record_server(&self) -> u16 {
        self.inner.read().self_server
    }

    /// Your home server, as your own self record states it; 0 for a record
    /// that states none (a tutorial character), which forgets the last one.
    pub fn note_self_server(&self, server_id: u16) {
        if server_id == 0 || crate::capture::servers::exists(server_id) {
            let mut inner = self.inner.write();
            inner.self_server = server_id;
            inner.self_server_owner = inner.local_character_name.as_deref().map(|n| n.trim().to_string());
        }
    }

    /// Your class and level, as your own self record states them.
    ///
    /// A record whose level did not read (a partial copy, the scan having met
    /// one in still-compressed bytes) keeps the level already known for that
    /// character rather than erasing it.
    pub fn note_self_profile(&self, name: &str, class: Option<JobClass>, level: Option<u32>) {
        let mut inner = self.inner.write();
        let (old_class, old_level) = match &inner.self_profile {
            Some((n, c, l)) if n == name => (*c, *l),
            _ => (None, None),
        };
        inner.self_profile = Some((name.to_string(), class.or(old_class), level.or(old_level)));
        // The game's word on your class decides your entity's, over what its
        // skills vote for (a borrowed skill, or a class the id's last holder
        // left; see `set_local_identity_from_game`).
        let yours = inner.local_identity_from_game && inner.local_character_name.as_deref() == Some(name);
        if let (Some(job), Some(id), true) = (class, inner.local_player_id, yours) {
            settle_class(&mut inner, id as i32, job);
        }
    }

    /// Your gear score as the self record states it (sent on login and on
    /// every teleport).
    pub fn note_self_gear_score(&self, name: &str, gear_score: i32) {
        self.inner.write().self_gear_score = Some((name.to_string(), gear_score));
    }

    /// Your combat power as the self record states it.
    pub fn note_self_combat_power(&self, name: &str, combat_power: i64) {
        self.inner.write().self_combat_power = Some((name.to_string(), combat_power));
    }

    /// Your own combat power as the game stated it for the character you
    /// play (`local_profile`'s, without the roster's): what your row and
    /// your fights take when no party roster names you (playing solo).
    pub fn own_combat_power(&self) -> Option<i64> {
        let inner = self.inner.read();
        let me = inner.local_character_name.as_deref().map(str::trim);
        let held = inner.login_combat_power.filter(|(_, at)| now_ms() - at > LOGIN_POWER_CLAIM_MS).map(|(cp, _)| cp);
        held.or_else(|| stated_for(&inner.self_combat_power, me)).filter(|&c| c > 0)
    }

    /// Your gear score as the game sent it on a change (`1d 56`), for the
    /// character you are playing (as `note_own_combat_power`).
    pub fn note_own_gear_score(&self, gear_score: i32) {
        let name = {
            let mut inner = self.inner.write();
            let Some(name) = inner.local_character_name.clone() else { return };
            inner.self_gear_score = Some((name.clone(), gear_score));
            name
        };
        let stats_since = |from: i64| self.abnormals.lock().timeline.stat_changes_since(from);
        let profile = self.local_profile();
        let ctx = crate::power_changes::Context { stats_since: &stats_since, class: profile.class.map(|c| format!("{c:?}")), level: profile.level };
        self.power.lock().gear_score(name.trim(), now_ms(), gear_score, ctx);
    }

    /// Your combat power as the game worked it out again (`56 36`), for the
    /// character you are playing. Before the meter knows who that is, the
    /// self record that names you brings it.
    pub fn note_own_combat_power(&self, combat_power: i64) {
        let name = {
            let mut inner = self.inner.write();
            // A login's (right behind its Abyss Points): the character being
            // logged into, whose self record has not come yet. Booked to the
            // one still named, a switch gave the last character the next
            // one's combat power (MattTheHuman: 193389 to 56141, 2026-12-01).
            // Some logins send no Abyss Points before it (#213: one
            // character's, every time); the login's start comes first in all.
            let now = now_ms();
            let after_points = inner.login_abyss_points.is_some_and(|(_, _, at)| (0..=LOGIN_POWER_MS).contains(&(now - at)));
            let after_start = inner.login_started.is_some_and(|at| (0..=LOGIN_START_POWER_MS).contains(&(now - at)));
            if after_points || after_start {
                tracing::info!("Combat power {combat_power} at login, held for the self record");
                inner.login_combat_power = Some((combat_power, now));
                return;
            }
            inner.login_combat_power = None;
            let Some(name) = inner.local_character_name.clone() else { return };
            let was = inner.self_combat_power.as_ref().filter(|(n, _)| n.trim() == name.trim()).map(|(_, cp)| *cp);
            match was {
                Some(w) if w != combat_power => tracing::info!("Combat power {combat_power} ({:+})", combat_power - w),
                None => tracing::info!("Combat power {combat_power}"),
                _ => {}
            }
            inner.self_combat_power = Some((name.clone(), combat_power));
            name
        };
        let now = now_ms();
        let stats_since = |from: i64| self.abnormals.lock().timeline.stat_changes_since(from);
        let profile = self.local_profile();
        let ctx = crate::power_changes::Context { stats_since: &stats_since, class: profile.class.map(|c| format!("{c:?}")), level: profile.level };
        self.power.lock().combat_power(name.trim(), now, combat_power, ctx);
    }

    /// Combat power changes waiting to be shared: how many, and the oldest's
    /// time (unix s).
    pub fn power_changes_waiting(&self) -> Option<(usize, i64)> {
        self.power.lock().waiting()
    }

    /// The changes whose item packets are all in.
    pub fn take_power_changes(&self) -> Vec<crate::power_changes::PowerChange> {
        self.power.lock().take(now_ms())
    }

    /// An item packet (`power_changes::ITEM_OPCODES`), for the changes
    /// around it.
    pub fn note_power_packet(&self, packet: &[u8]) {
        self.power.lock().packet(now_ms(), packet);
    }

    pub fn put_back_power_changes(&self, changes: Vec<crate::power_changes::PowerChange>) {
        self.power.lock().put_back(changes);
    }

    /// Who you are playing, as far as the game has said: name, server, class
    /// and level. Class falls back to the one your skills show, for a meter
    /// started before the self record came; level has no such fallback.
    pub fn local_profile(&self) -> LocalProfile {
        let server = self.fight_server_id();
        let inner = self.inner.read();
        let name = inner.local_character_name.clone();
        let (mut class, mut level) = (None, None);
        if let (Some(n), Some((pn, pc, pl))) = (name.as_deref(), inner.self_profile.as_ref()) {
            if n.trim() == pn.trim() {
                class = *pc;
                level = *pl;
            }
        }
        if class.is_none() {
            class = inner.local_player_id.and_then(|id| inner.actor_jobs.get(&(id as i32)).copied());
        }
        // Yours as the game last sent it (`1d 56`, `56 36`: on every change)
        // comes first; the party roster's when none was read.
        let me = name.as_deref().map(str::trim);
        let roster = me.and_then(|n| inner.party_members.get(n));
        let gear_score =
            stated_for(&inner.self_gear_score, me).or_else(|| roster.map(|m| m.gear_score).filter(|&g| g > 0));
        // A login's held past its wait with no self record: yours.
        let held = inner.login_combat_power.filter(|(_, at)| now_ms() - at > LOGIN_POWER_CLAIM_MS).map(|(cp, _)| cp);
        let combat_power = held
            .or_else(|| stated_for(&inner.self_combat_power, me))
            .or_else(|| roster.map(|m| m.combat_power).filter(|&c| c > 0));
        LocalProfile { name, server_id: server, class, level, gear_score, combat_power }
    }

    /// The server the fights being recorded are on: the local player's home
    /// server, else the party's. 0 when nothing has said.
    ///
    /// The local player's is the uploader's: the site files the log under it
    /// (server filter, region). It is not the instance's: a dungeon party can
    /// be cross-server, every member keeping their own id.
    ///
    /// A server id names its region (`1304` is Europe), which is what this is
    /// for: uploaded logs are grouped by region. The local player's own server
    /// comes from the self record (or a loot record naming them); the roster's
    /// is the fallback, by majority, since in a cross-server party each member
    /// keeps their own server but all share the region.
    pub fn fight_server_id(&self) -> u16 {
        let own = self.own_server();
        if own != 0 {
            return own;
        }
        let inner = self.inner.read();
        let local = inner.local_character_name.as_deref().map(str::trim);
        if let Some(member) = local.and_then(|n| inner.party_members.get(n)) {
            if member.server_id != 0 {
                return member.server_id;
            }
        }
        // A meter started mid-game: the server this game server's address
        // was last seen to be (`note_host_server`), before a party's
        // majority, which can be another server's.
        if inner.host_server != 0 {
            return inner.host_server;
        }
        let mut counts: HashMap<u16, usize> = HashMap::new();
        for member in inner.party_members.values() {
            if member.server_id != 0 {
                *counts.entry(member.server_id).or_default() += 1;
            }
        }
        counts.into_iter().max_by_key(|&(server, n)| (n, std::cmp::Reverse(server))).map_or(0, |(s, _)| s)
    }

    /// The local player's own server as the game stated it (a self or loot
    /// record), 0 when it hasn't yet. Unlike `fight_server_id`, never a
    /// guess from the party or the connection. The self record's first: a
    /// loot record states a moved character's old server (#133).
    pub fn own_server(&self) -> u16 {
        let inner = self.inner.read();
        if inner.self_server != 0 {
            return inner.self_server;
        }
        let local = inner.local_character_name.as_deref().map(str::trim);
        if let Some(&server) = local.and_then(|n| inner.player_servers.get(n)) {
            return server;
        }
        // No name in force, or one no record has placed: the last self
        // record's. Between a server move's own-stats records (which drop
        // the name) and the next self record, the fight just ended was saved
        // with no local name, and the roster majority filed it under a party
        // member's server (1014 for a 2014 player, 2026-08-15).
        inner.self_server
    }

    /// The server the game server's address was last seen to be (see
    /// `boss_report::report_server`); 0 when not known.
    pub fn note_host_server(&self, server: u16) {
        let mut inner = self.inner.write();
        if inner.host_server != server {
            inner.host_server = server;
        }
    }

    /// Whether the game itself named the local player (the self record or the
    /// character list), not a guess from loot records. Only this may stand
    /// over a name the player typed (issue #13): a loot guess can be a
    /// bystander's kill.
    pub fn local_identity_from_self_record(&self) -> bool {
        let inner = self.inner.read();
        inner.local_identity_from_game && !inner.loot_identity.applied
    }

    /// Whether the local player's identity came from the game rather than from
    /// the UI (window title, settings, a remembered name).
    pub fn local_identity_from_game(&self) -> bool {
        self.inner.read().local_identity_from_game
    }

    /// Replace the supporter roster. Called after each download.
    pub fn set_supporters(&self, roster: crate::supporters::Roster) {
        self.inner.write().supporters = std::sync::Arc::new(roster);
    }

    pub fn supporters(&self) -> std::sync::Arc<crate::supporters::Roster> {
        self.inner.read().supporters.clone()
    }

    pub fn set_local_player_id(&self, id: Option<i64>) {
        let mut inner = self.inner.write();
        if inner.local_player_id != id {
            inner.loot_identity.local_from_scope = false;
            inner.loot_identity.local_from_stats = false;
        }
        inner.local_player_id = id;
    }

    /// Genus read from the game, for the character playing now. Read before
    /// the meter knows who that is (a meter started mid-session learns the
    /// name later), it waits for the name: Genus comes from the playing
    /// character's own window.
    pub fn note_genus(&self, genus: crate::capture::genus::Genus) {
        let name = self.inner.read().local_character_name.clone();
        let mut held = self.genus.lock();
        if held.1.as_ref() != Some(&(name.clone(), genus.clone())) {
            tracing::info!("Genus: {} insights, preset {}", genus.insights.len(), genus.preset);
            *held = (held.0 + 1, Some((name, genus)));
        }
    }

    /// Your skills' levels (`00 51`), for the character playing now.
    pub fn note_skill_levels(&self, levels: Vec<crate::capture::skills::SkillLevel>) {
        self.note_skills(|s| s.levels = levels);
    }

    /// One skill learnt, levelled or unlearnt (`0f 38`, `10 38`), onto the
    /// list held (none held: left for the whole list). An unlearnt form
    /// takes the skill's base id with it once no other form is left: Noble
    /// Aura unlearnt came as its 17440020 alone, 17440000 staying listed
    /// until the next whole list.
    pub fn note_skill_change(&self, change: crate::capture::skills::SkillChange) {
        use crate::capture::skills::SkillChange;
        let held = matches!(&self.skills.lock().1, Some((n, s)) if self.holds_own(n) && !s.levels.is_empty());
        if !held {
            return;
        }
        self.note_skills(|s| match change {
            SkillChange::Set(level) => match s.levels.iter_mut().find(|l| l.skill == level.skill) {
                Some(l) => *l = level,
                None => s.levels.push(level),
            },
            SkillChange::Removed(id) => {
                s.levels.retain(|l| l.skill != id);
                let base = id - id % 10_000;
                if !s.levels.iter().any(|l| l.skill / 10_000 == id / 10_000 && l.skill != base) {
                    s.levels.retain(|l| l.skill != base);
                }
            }
        });
    }

    /// Your skills' chosen specialities (`00 39`), for the character playing now.
    pub fn note_specialities(&self, specialities: Vec<crate::capture::skills::Specialities>) {
        self.note_skills(|s| s.specialities = specialities);
    }

    /// Whether skills or a bar held for `held` are the playing character's:
    /// read without a name (this run's, before the game named anyone), the
    /// one named, or the one assumed while none is.
    fn holds_own(&self, held: &Option<String>) -> bool {
        let local = self.inner.read().local_character_name.clone();
        let trim = |n: &Option<String>| n.as_deref().map(str::trim).map(str::to_owned);
        held.is_none() || trim(held) == trim(&local) || (local.is_none() && held.is_some() && trim(held) == trim(&self.assumed_now().map(|(n, _)| n)))
    }

    /// The character assumed while the game names none. Ended for good by
    /// the first name the game gives: the name goes again between zones,
    /// and the guess must not come back then.
    fn assumed_now(&self) -> Option<(String, u16)> {
        let mut assumed = self.assumed.lock();
        if self.inner.read().local_character_name.is_some() {
            *assumed = None;
        }
        assumed.clone()
    }

    fn note_skills(&self, change: impl FnOnce(&mut OwnSkills)) {
        let name = self.inner.read().local_character_name.clone();
        let mut held = self.skills.lock();
        let mut next = match &held.1 {
            Some((n, s)) if *n == name || self.holds_own(n) => s.clone(),
            _ => OwnSkills::default(),
        };
        change(&mut next);
        if held.1.as_ref().map(|(_, s)| s) != Some(&next) {
            *held = (held.0 + 1, Some((name, next)));
        }
    }

    /// A title or wing list, or a title gained (`capture::titles_wings`), for
    /// the character playing now.
    pub fn note_titles_wings(&self, record: crate::capture::titles_wings::Record) {
        use crate::capture::titles_wings::Record;
        let name = self.inner.read().local_character_name.clone();
        let mut held = self.titles_wings.lock();
        let mut next = match &held.1 {
            Some((n, s)) if *n == name || n.is_none() => s.clone(),
            _ => OwnTitlesWings::default(),
        };
        match record {
            Record::Titles { owned, worn } => {
                next.titles = Some(owned);
                next.titles_worn = worn;
            }
            Record::TitleGained(id) => {
                // Only onto a list read: alone it would pass for all of them.
                if let Some(titles) = next.titles.as_mut()
                    && !titles.contains(&id)
                {
                    titles.push(id);
                }
            }
            Record::Wings(wings) => next.wings = Some(wings),
            Record::Closet(points) => next.closet = Some(points),
            Record::Pantheon(pieces) => next.pantheon = Some(pieces),
            // Onto the pieces read: the piece in that slot, the one there before out.
            Record::PantheonShown(shown, at) => {
                if let Some(pieces) = next.pantheon.as_mut() {
                    for (piece, slot) in pieces.iter_mut() {
                        if *piece == shown {
                            *slot = at;
                        } else if *slot == at {
                            *slot = 0;
                        }
                    }
                }
            }
        }
        if held.1.as_ref().map(|(_, s)| s) != Some(&next) {
            tracing::info!(
                "Titles {}, wings {}, closet points {}",
                next.titles.as_ref().map_or(0, Vec::len),
                next.wings.as_ref().map_or(0, Vec::len),
                next.closet.as_ref().map_or(0, |c| c.iter().map(|(_, p)| *p).sum::<i32>())
            );
            *held = (held.0 + 1, Some((name, next)));
        }
    }

    /// Your quick-slot bar, for the character playing now: the whole bar
    /// (`00 56`) and the slots that changed (`05 56`), a preset switch's
    /// included (slot 22 going Noble Aura, empty, Noble Aura, Assault Mark
    /// through presets 1-4, 2026-12-19), and the record of a preset edited
    /// (`93 e2`) when it is the one in use: no `05 56` comes for that. The
    /// preset in use is the last switched to (`90 e2`), kept through map
    /// loads; before any switch since the character's login, the edited one when it is the bar but for the slots
    /// an edit moves (two at most). Any other's record is left: Catson's
    /// Assault Shock, edited into a preset he doesn't play, showed
    /// (2026-12-18).
    pub fn note_quick_slots(&self, record: crate::capture::quick_slots::Record) {
        use crate::capture::quick_slots::Record;
        let mut held = self.skill_bar.lock();
        match record {
            // Under no name: it comes only as a character enters the world
            // (login, map load), so it is the one playing until the next.
            // Under the name held then it was lost when that was the last
            // session's (set as the meter starts) and the game's differed:
            // no bar all session, every ticked skill shown (2026-12-19).
            Record::Whole(all) => *held = Some((None, all)),
            // Onto the playing character's bar only: alone, the slots that
            // changed are no bar (a meter started mid-game took them for one).
            Record::Changed(changed) => {
                let Some((n, slots)) = held.as_mut() else { return };
                if !self.holds_own(n) {
                    return;
                }
                for s in changed {
                    slots.retain(|k| k.slot != s.slot);
                    slots.push(s);
                }
            }
            Record::Switched(preset) => {
                let name = self.inner.read().local_character_name.clone();
                *self.skill_preset.lock() = Some((name, preset));
            }
            Record::Loadout(preset, skills) => {
                let Some((n, slots)) = held.as_mut() else { return };
                if !self.holds_own(n) {
                    return;
                }
                let name = self.inner.read().local_character_name.clone();
                let trim = |n: &Option<String>| n.as_deref().map(str::trim).map(str::to_owned);
                let mut in_use = self.skill_preset.lock();
                let known = in_use.as_ref().filter(|(n, _)| n.is_none() || trim(n) == trim(&name)).map(|(_, p)| *p);
                let ours = match known {
                    Some(p) => p == preset,
                    None => skill_slots_apart(slots, &skills) <= 2,
                };
                if ours {
                    *in_use = Some((name, preset));
                    slots.retain(|k| k.kind != 0);
                    slots.extend(skills);
                }
            }
        }
    }

    /// The skills on the playing character's bar (and their stacks) that it
    /// has: once the game has sent the bar; none for a bar read for another
    /// character. A skill the skill list (`00 51`, sent again on each
    /// preset switch) doesn't have is left out: a Stigma unlearned in the
    /// preset in use stays on the bar, locked (Noble Aura in preset 3).
    pub fn own_skill_bar(&self) -> Option<Vec<i32>> {
        let local = self.inner.read().local_character_name.clone();
        if local.is_none() && self.assumed_now().is_none() {
            return None;
        }
        let has: Option<std::collections::HashSet<u32>> = match &self.skills.lock().1 {
            Some((n, s)) if self.holds_own(n) && !s.levels.is_empty() => Some(s.levels.iter().map(|l| l.skill / 10_000).collect()),
            _ => None,
        };
        let held = self.skill_bar.lock();
        let (name, slots) = held.as_ref()?;
        if !self.holds_own(name) {
            return None;
        }
        let mut skills = crate::capture::quick_slots::skills(slots);
        if let Some(has) = has {
            skills.retain(|&id| u32::try_from(id).is_ok_and(|id| has.contains(&(id / 10_000))));
        }
        Some(skills)
    }

    /// The playing character's bar as read, to keep (`character_sheets`):
    /// once the game has named them.
    pub fn own_bar_slots(&self) -> Option<Vec<crate::capture::quick_slots::Slot>> {
        let local = self.inner.read().local_character_name.clone()?;
        let held = self.skill_bar.lock();
        let (name, slots) = held.as_ref()?;
        (name.as_deref().is_none_or(|n| n == local)).then(|| slots.clone())
    }

    /// The bar and skills kept for `name` (`character_sheets`), each where
    /// none was read this run.
    pub fn seed_skill_data(&self, name: &str, bar: Vec<crate::capture::quick_slots::Slot>, levels: Vec<crate::capture::skills::SkillLevel>) {
        if !bar.is_empty() {
            let mut held = self.skill_bar.lock();
            if held.is_none() {
                *held = Some((Some(name.to_string()), bar));
            }
        }
        if !levels.is_empty() {
            let mut held = self.skills.lock();
            if held.1.as_ref().is_none_or(|(_, s)| s.levels.is_empty()) {
                let specialities = held.1.as_ref().map(|(_, s)| s.specialities.clone()).unwrap_or_default();
                *held = (held.0 + 1, Some((Some(name.to_string()), OwnSkills { levels, specialities })));
            }
        }
    }

    /// A meter started mid-game, the game naming no one yet: `name` (the
    /// last played) taken to be playing, with what was kept for them. Gone
    /// once the game names a character.
    pub fn assume_character(&self, name: &str, server_id: u16, bar: Vec<crate::capture::quick_slots::Slot>, levels: Vec<crate::capture::skills::SkillLevel>) {
        if self.inner.read().local_character_name.is_some() {
            return;
        }
        *self.assumed.lock() = Some((name.to_string(), server_id));
        self.seed_skill_data(name, bar, levels);
    }

    /// The character assumed to be playing (`assume_character`), while the
    /// game names none.
    pub fn assumed_character(&self) -> Option<(String, u16)> {
        self.assumed_now()
    }

    /// The titles and wings held since `seq`, with whose they are (once
    /// known): the next `seq` with them.
    pub fn titles_wings_since(&self, seq: u64) -> Option<(u64, String, OwnTitlesWings)> {
        let now_name = self.inner.read().local_character_name.clone();
        let mut held = self.titles_wings.lock();
        let at = held.0;
        (at != seq).then_some(())?;
        let (name, tw) = held.1.as_mut()?;
        if name.is_none() {
            *name = now_name;
        }
        Some((at, name.clone()?, tw.clone()))
    }

    /// The skills held since `seq`, with whose they are (once known): the
    /// next `seq` with them.
    pub fn skills_since(&self, seq: u64) -> Option<(u64, String, OwnSkills)> {
        let now_name = self.inner.read().local_character_name.clone();
        let mut held = self.skills.lock();
        let at = held.0;
        (at != seq).then_some(())?;
        let (name, skills) = held.1.as_mut()?;
        if name.is_none() {
            *name = now_name;
        }
        Some((at, name.clone()?, skills.clone()))
    }

    /// Genus kept from before (`character_sheets`), for `name`: taken only
    /// while none was read for them since.
    pub fn seed_genus(&self, name: &str, genus: crate::capture::genus::Genus) {
        let mut held = self.genus.lock();
        if held.1.as_ref().and_then(|(n, _)| n.as_deref()) != Some(name) {
            *held = (held.0 + 1, Some((Some(name.to_string()), genus)));
        }
    }

    /// The held Genus with whose it is, a nameless one given the name the
    /// meter has now.
    fn named_genus(&self) -> Option<(String, crate::capture::genus::Genus)> {
        let now = self.inner.read().local_character_name.clone();
        let mut held = self.genus.lock();
        let (name, genus) = held.1.as_mut()?;
        if name.is_none() {
            *name = now;
        }
        Some((name.clone()?, genus.clone()))
    }

    /// Your Genus, when it is the playing character's.
    pub fn own_genus(&self) -> Option<crate::capture::genus::Genus> {
        let me = self.inner.read().local_character_name.clone()?;
        self.named_genus().filter(|(n, _)| n.trim() == me.trim()).map(|(_, g)| g)
    }

    /// The Genus held since `seq`, with whose it is (once known): the next
    /// `seq` with them.
    pub fn genus_since(&self, seq: u64) -> Option<(u64, String, crate::capture::genus::Genus)> {
        let now = self.genus.lock().0;
        (now != seq).then_some(())?;
        self.named_genus().map(|(n, g)| (now, n, g))
    }

    pub fn local_player_id(&self) -> Option<i64> {
        self.inner.read().local_player_id
    }

    /// The Odyle energy the game sent: basic (spent first, recharged every
    /// cycle) and charged (from items). `whole_list`: the list sent at login
    /// and after a server transfer, whose owner the next self record names.
    pub fn set_odyle_energy(&self, basic: u32, charged: u32, whole_list: bool) {
        let mut inner = self.inner.write();
        own_list(&mut inner, whole_list);
        if inner.odyle_energy != Some((basic, charged)) {
            tracing::info!("Odyle energy: {basic} basic, {charged} charged");
            inner.odyle_energy = Some((basic, charged));
        }
    }

    /// The game's entry counts, without the energy or times (see
    /// `set_entry_list`).
    pub fn set_content_counts(&self, counts: crate::capture::stream_processor::ContentCounts, whole_list: bool) {
        let entries = crate::capture::stream_processor::ContentEntries { counts, times: Vec::new(), added: Vec::new() };
        self.set_entry_list(entries, None, whole_list, now_ms());
    }

    /// The game's entry counts, its times seen at `now` (unix ms) and the
    /// Odyle energy among them, at once: the whole list (`whole_list`, at
    /// login and after a server transfer) or the entries that changed. A
    /// whole list replaces the last character's counts, times and energy,
    /// even one that didn't read (no entries, no `energy`). A time sent again
    /// unchanged keeps when it was first seen. Logged, so the ids not yet
    /// known can be matched to what the game shows.
    pub fn set_entry_list(
        &self,
        entries: crate::capture::stream_processor::ContentEntries,
        energy: Option<(u32, u32)>,
        whole_list: bool,
        now: i64,
    ) {
        let crate::capture::stream_processor::ContentEntries { counts, times, added } = entries;
        let mut inner = self.inner.write();
        own_list(&mut inner, whole_list);
        if let Some((basic, charged)) = energy.filter(|&e| inner.odyle_energy != Some(e)) {
            tracing::info!("Odyle energy: {basic} basic, {charged} charged");
        }
        if whole_list || energy.is_some() {
            inner.odyle_energy = energy;
        }
        if whole_list {
            inner.content_counts.clear();
            // Each character has its own Daily Duty board, sent right after
            // the list when it is sent at all (not at Nully's logins,
            // 2026-10-24): the last character's isn't theirs. The limit is
            // the server's, the sum of each character's today: a plugin
            // keeping each character's adds them up.
            inner.daily_duty = None;
            // The shop's limits and the crafts are the character's too
            // (a server-wide recipe's count is the same on each).
            inner.shop_limits.clear();
            inner.craft_counts.clear();
            // Kinah and Abyss Points too: the new character's come with the
            // login (held until its self record, `login_kinah`).
            inner.kinah_today = None;
            inner.abyss_points = None;
            inner.content_times.clear();
            inner.content_added.clear();
            // The new character's items come in their own list just after.
            inner.inventory.clear();
            inner.inventory_known = false;
            let list: Vec<String> = counts.iter().map(|(id, v)| format!("{id}={}+{}", v[0], v[1])).collect();
            tracing::debug!("Content counts: {}", list.join(" "));
        }
        for (id, v) in counts {
            inner.content_times.remove(&id);
            if !whole_list && inner.content_counts.get(&id) != Some(&v) {
                tracing::debug!("Content count {id}: {} (+{})", v[0], v[1]);
            }
            inner.content_counts.insert(id, v);
        }
        for (id, time) in times {
            inner.content_counts.remove(&id);
            match inner.content_times.get(&id) {
                Some(&(t, _)) if t == time => {}
                _ => {
                    tracing::info!("Content time {id}: {time}");
                    inner.content_times.insert(id, (time, now));
                }
            }
        }
        for (id, ms) in added {
            if ms == 0 {
                inner.content_added.remove(&id);
            } else if inner.content_added.insert(id, ms) != Some(ms) {
                tracing::info!("Content time {id}: {ms} added");
            }
        }
    }

    /// The character's items, a login's whole list (`whole`) or the stacks
    /// that changed: a stack used up, or gone from the bag, the warehouse and
    /// the Server Storage (worn, sold), leaves.
    pub fn set_inventory(&self, stacks: impl IntoIterator<Item = crate::capture::inventory::Stack>, whole: bool) {
        use crate::capture::inventory::{BAG, SERVER_STORAGE, WAREHOUSE};
        let mut inner = self.inner.write();
        own_list(&mut inner, false);
        if whole {
            inner.inventory.clear();
            inner.inventory_known = true;
        }
        for s in stacks {
            if s.count == 0 || ![BAG, WAREHOUSE, SERVER_STORAGE].contains(&s.place) {
                inner.inventory.remove(&s.instance);
            } else {
                inner.inventory.insert(s.instance, s);
            }
        }
        if whole {
            let shared = inner.inventory.values().filter(|s| s.place == SERVER_STORAGE).count();
            tracing::info!(
                "Items: {} stacks in the bag and warehouse, {shared} in the Server Storage",
                inner.inventory.len() - shared
            );
        }
    }

    /// The entry list's times by id: `(time, seen at unix ms)`.
    pub fn content_times(&self) -> std::collections::BTreeMap<u32, (u64, i64)> {
        self.inner.read().content_times.clone()
    }

    /// The entry counts, and Daily Duty as id 0 (no entry of the game's):
    /// `[completed, taken]` today, both 0 once its reset has passed.
    pub fn content_counts(&self) -> std::collections::BTreeMap<u32, [u32; 2]> {
        content_counts_of(&self.inner.read(), now_ms())
    }

    /// The entry list as plugins see it, read at one moment: whose it is,
    /// the Odyle energy, the counts and the times.
    pub fn entry_list(&self) -> EntryList {
        let inner = self.inner.read();
        let now = now_ms();
        EntryList {
            owner: inner.odyle_owner.clone(),
            odyle_energy: inner.odyle_energy,
            counts: content_counts_of(&inner, now),
            shop_limits: shop_limits_of(&inner, now),
            crafts: inner.craft_counts.clone(),
            kinah_today: kinah_today_of(&inner, now),
            abyss_points: abyss_points_of(&inner, now),
            times: inner.content_times.clone(),
            added: inner.content_added.clone(),
            inventory: inner.inventory_known.then(|| inner.inventory.values().copied().collect()),
        }
    }

    /// Shop purchase limits: `(item id, bought, next reset unix ms)`, the
    /// whole list (`whole`, replacing the last) or the ones that changed.
    /// One shop's list seen (seven items, the same at each opening): if other
    /// shops send their own, each whole list would replace the other's.
    pub fn set_shop_limits(&self, limits: &[(u32, u32, i64)], whole: bool) {
        let mut inner = self.inner.write();
        own_list(&mut inner, false);
        if whole {
            inner.shop_limits.retain(|id, _| limits.iter().any(|l| l.0 == *id));
        }
        for &(id, bought, reset_ms) in limits {
            if inner.shop_limits.insert(id, (bought, reset_ms)) != Some((bought, reset_ms)) {
                tracing::info!("Shop limit {id}: {bought} bought (resets {reset_ms})");
            }
        }
    }

    /// The shop's purchase limits by item id, `(bought, next reset unix ms)`.
    /// Once its reset has passed, 0 bought and the next reset unknown (`None`)
    /// until the shop opens again: the game doesn't say how often each resets.
    pub fn shop_limits_at(&self, now: i64) -> std::collections::BTreeMap<u32, (u32, Option<i64>)> {
        shop_limits_of(&self.inner.read(), now)
    }

    /// Crafts made by recipe: the crafting window's whole list (`whole`) or
    /// one recipe after a craft.
    pub fn set_craft_counts(&self, counts: &[(u32, u32)], whole: bool) {
        let mut inner = self.inner.write();
        own_list(&mut inner, false);
        if whole {
            inner.craft_counts.clear();
        }
        for &(recipe, n) in counts {
            if !whole && inner.craft_counts.get(&recipe) != Some(&n) {
                tracing::info!("Craft count {recipe}: {n}");
            }
            inner.craft_counts.insert(recipe, n);
        }
    }

    pub fn craft_counts(&self) -> std::collections::BTreeMap<u32, u32> {
        self.inner.read().craft_counts.clone()
    }

    /// Kinah gained today as of `at` (the game's unix ms): at a login
    /// (`login`, held for the self record) or a gain.
    pub fn set_kinah_today(&self, kinah: u64, at: i64, login: bool) {
        let mut inner = self.inner.write();
        tracing::debug!("Kinah today: {kinah}{}", if login { " (login)" } else { "" });
        if login {
            inner.login_kinah = Some((kinah, at));
        } else {
            own_list(&mut inner, false);
            // Newer than a login's still held.
            inner.login_kinah = None;
            inner.kinah_today = Some((kinah, at));
        }
    }

    /// Kinah gained today at `now` (unix ms): 0 once a daily reset has
    /// passed since the game said it.
    pub fn kinah_today_at(&self, now: i64) -> Option<u64> {
        kinah_today_of(&self.inner.read(), now)
    }

    /// The week's Abyss Points and limit, seen at `at` (unix ms). Held for the
    /// self record, which follows a login's within a second; one that comes
    /// alone (a gain) is taken as the character's after `ABYSS_POINTS_HOLD_MS`.
    pub fn set_abyss_points(&self, points: u64, limit: u64, at: i64) {
        let mut inner = self.inner.write();
        tracing::debug!("Abyss Points: {points} of {limit}");
        // The last one, past its hold, was the character's: kept as theirs,
        // so this one's hold shows it rather than the points of the last self
        // record (the login's). The value dropped back to those for 3 s after
        // every kill, and Shugo's Ledger counted the climb back each time.
        if let Some(last) = inner.login_abyss_points.filter(|(_, _, seen)| at - seen >= ABYSS_POINTS_HOLD_MS) {
            inner.abyss_points = Some(last);
        }
        inner.login_abyss_points = Some((points, limit, at));
    }

    /// The week's Abyss Points and cap the game just sent, for the K/D/A feed.
    pub fn note_abyss_points_total(&self, total: u64, limit: u64, at: i64) {
        self.kda.lock().abyss_points(total, limit, at);
    }

    /// The week's Abyss Points and limit at `now` (unix ms): 0 points once a
    /// weekly reset has passed since seen.
    pub fn abyss_points_at(&self, now: i64) -> Option<(u64, u64)> {
        abyss_points_of(&self.inner.read(), now)
    }

    /// Daily Duty at `now` (unix ms): `(completed, taken)`, taken counting
    /// the completed too (the game's n/5 is taken). 0 once the board's reset
    /// has passed, until an offer is taken (`daily_duty_taken`); None before
    /// a board was seen. Completed is state 04 (a
    /// turn-in, 2026-10-24; 03 would be ready to hand in, not counted).
    pub fn daily_duty_at(&self, now: i64) -> Option<(u32, u32)> {
        daily_duty_of(&self.inner.read(), now)
    }

    pub fn set_daily_duty_board(&self, offers: Vec<DutyOffer>, reset_ms: i64) {
        let taken = offers.iter().filter(|o| o.state != 1).count();
        let states: Vec<String> = offers.iter().filter(|o| o.state != 1).map(|o| format!("{}={:02x}", o.offer, o.state)).collect();
        tracing::info!("Daily Duty: {taken} of {} offers taken ({})", offers.len(), states.join(" "));
        let mut inner = self.inner.write();
        own_list(&mut inner, false);
        inner.daily_duty = Some(DutyBoard { offers, reset_ms, sent_reset_ms: reset_ms });
    }

    /// A quest taken at `now` (unix ms) (`20 8d 01`, which may not be only
    /// Daily Duty's): it counts when it is an offer of the board, and is
    /// known by the quest number from then. Past the board's reset the board
    /// is the day before's, and the game sends the new one only at the next
    /// login, transfer or turn-in: the new day starts with none taken (the
    /// old day's go, handed in or not), and a quest taken counts when it
    /// looks like a duty offer (`looks_like_duty`).
    pub fn daily_duty_taken(&self, offer: u32, quest: u32, number: u32, now: i64) {
        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        let mut inner = self.inner.write();
        let Some(board) = inner.daily_duty.as_mut() else { return };
        let duty = DutyOffer { offer, quest, number, state: 2 };
        let new_day = now >= board.reset_ms;
        if new_day && !looks_like_duty(&board.offers, &duty) {
            return;
        }
        if new_day {
            for o in board.offers.iter_mut() {
                o.number = 0;
                o.state = 1;
            }
            board.reset_ms += ((now - board.reset_ms) / DAY_MS + 1) * DAY_MS;
        }
        // The board is the day before's until the game sends the new one.
        let stale = board.reset_ms != board.sent_reset_ms;
        let like = looks_like_duty(&board.offers, &duty);
        match board.offers.iter_mut().find(|o| o.offer == offer && o.quest == quest) {
            Some(o) => *o = duty,
            None if stale && like => {
                // Counted by the rule alone: logged, to check it against
                // the board the game sends next.
                tracing::info!("Daily Duty: quest {quest} counted as like the board's, before the new board");
                board.offers.push(duty);
            }
            None => return,
        }
        own_list(&mut inner, false);
        tracing::info!("Daily Duty: offer {offer} taken (quest {quest}, number {number})");
    }

    /// A quest given up: if one of the board's, it is open again.
    pub fn daily_duty_given_up(&self, number: u32) {
        let mut inner = self.inner.write();
        if let Some(o) = inner.daily_duty.as_mut().and_then(|b| b.offers.iter_mut().find(|o| o.number == number && o.state != 1)) {
            o.number = 0;
            o.state = 1;
            tracing::info!("Daily Duty: offer {} given up", o.offer);
        }
    }


    pub fn odyle_energy(&self) -> Option<(u32, u32)> {
        self.inner.read().odyle_energy
    }

    /// The account's membership end, as the last subscription list said it.
    pub fn set_membership_ends(&self, ends: i64) {
        let mut inner = self.inner.write();
        if inner.membership_ends != Some(ends) {
            tracing::info!("Membership ends: {ends} (unix ms; 0 none)");
            inner.membership_ends = Some(ends);
        }
    }

    pub fn membership_ends(&self) -> Option<i64> {
        self.inner.read().membership_ends
    }

    /// The game server the locked connection reads from (see `game_host`).
    pub fn set_game_host(&self, host: Option<std::net::Ipv4Addr>) {
        self.inner.write().game_host = host;
    }

    pub fn game_host(&self) -> Option<std::net::Ipv4Addr> {
        self.inner.read().game_host
    }

    /// Whose the Odyle energy is, once the game has said (see `odyle_owner`).
    pub fn odyle_owner(&self) -> Option<String> {
        self.inner.read().odyle_owner.clone()
    }

    pub fn append_damage(&self, pdp: ParsedDamagePacket) {
        if let Some(hook) = self.on_any_damage.read().as_ref() {
            hook(&pdp);
        }
        let mut inner = self.inner.write();
        let skill_code = pdp.skill_code();
        let actor_id = pdp.actor_id();
        let target_id = pdp.target_id();

        // Not damage: a spirit and its owner naming each other.
        if let Some((summon, owner)) = owner_link(skill_code, actor_id, target_id) {
            // Sent only while the spirit is out.
            inner.despawned_summon_ids.remove(&summon);
            if link_summon(&mut inner, summon, owner) {
                tracing::debug!("Summon {} linked to owner {} by skill {}", summon, owner, skill_code);
                self.damage_generation.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }

        // Your blocks, for plugins: the game takes time off some skills
        // with charges on a block and sends no new time for those (Focused
        // Block, Shield of Protection, Focused Defense; Cooldowns,
        // `own_events`). On a kill it does send one: kills aren't kept.
        if inner.local_player_id.and_then(|id| i32::try_from(id).ok()) == Some(target_id)
            && pdp.specials().iter().any(|s| matches!(s, SpecialDamage::ShieldBlock | SpecialDamage::PerfectBlock))
        {
            self.note_own_event("block");
        }

        // A tick from a spirit that has left the world: the game does not
        // count it. A direct hit means the id is back.
        if pdp.is_dot() {
            if inner.despawned_summon_ids.contains(&actor_id) {
                return;
            }
        } else {
            inner.despawned_summon_ids.remove(&actor_id);
        }

        // NPC actors using NPC skills: track damage received on the player target, then skip
        let uses_npc_skill = (1_000_000..=9_999_999).contains(&skill_code);
        if inner.mob_storage.contains_key(&actor_id)
            && !inner.summon_storage.contains_key(&actor_id)
            && uses_npc_skill
        {
            // Track damage received on the player target
            let resolved_target = summon_resolver::resolve(target_id, &inner.summon_storage);
            self.capture_incoming(&inner, &pdp, false);
            if inner.known_player_ids.contains(&resolved_target) {
                let dmg = pdp.total_damage() as i64;
                if let Some(actor_data) = fight_of(&mut inner, resolved_target, Some(actor_id)) {
                    actor_data.damage_received += dmg;
                    actor_data.hits_received += 1;
                    actor_data.received.note(pdp.specials());
                    self.damage_generation.fetch_add(1, Ordering::Relaxed);
                }
            }
            return;
        }

        // Track player skill usage. Exclude anything that spawned via a mob/summon
        // spawn (40/41 36) or has an owner: a real player never does, so such an
        // entity dealing class-band damage is a summon / spell-effect, not a player.
        if is_player_skill(skill_code)
            && !inner.confirmed_summon_ids.contains(&actor_id)
            && !inner.summon_spawn_ids.contains(&actor_id)
            && !inner.summon_storage.contains_key(&actor_id)
            && inner.known_player_ids.insert(actor_id)
        {
            purge_friendly_damage(&mut inner, actor_id);
        }

        // Another player's hit on you, for a death recap.
        if let Some(me) = inner.local_player_id.and_then(|id| i32::try_from(id).ok()) {
            let attacker = summon_resolver::resolve(actor_id, &inner.summon_storage);
            if summon_resolver::resolve(target_id, &inner.summon_storage) == me
                && attacker != me
                && inner.known_player_ids.contains(&attacker)
            {
                self.death_recaps.lock().note_hit(attacker, pdp.timestamp(), pdp.total_damage() as i64, skill_code);
            }
            // Your own hit on an enemy, for an assist: a heal or buff on
            // someone in your party is no part of one.
            let target = summon_resolver::resolve(target_id, &inner.summon_storage);
            if attacker == me && target_id != me && !in_party(&inner, target) {
                self.kda.lock().note_my_hit(target, pdp.timestamp());
            }
        }

        // Party healing: player-on-player damage is actually healing/buffs
        if is_friendly_action(&inner, actor_id, target_id) {
            // On you: a party member's heal or buff; another player's (an
            // enemy in PvP) a hit.
            let healer = summon_resolver::resolve(actor_id, &inner.summon_storage);
            self.capture_incoming(&inner, &pdp, in_party(&inner, healer));
            // Yours on a player outside your party: a hit on an enemy in
            // PvP, for Floating Numbers, as the incoming side and assists
            // read it (Kenski, 2026-12-11).
            if !in_party(&inner, summon_resolver::resolve(target_id, &inner.summon_storage)) {
                self.capture_own_hit(&inner, &pdp, healer);
            }
            let heal_amount = pdp.total_damage();
            if heal_amount > 0 {
                if let Some(actor_data) = fight_of(&mut inner, actor_id, None) {
                    actor_data.party_heal += heal_amount as i64;
                }
                // Also record per-skill so ally heals show in the HEAL view (the
                // self-heal path does this via append_heal; mirror it for ally heals).
                let e = inner
                    .heal_storage
                    .entry(actor_id)
                    .or_default()
                    .entry((pdp.skill_code(), false))
                    .or_default();
                e.total_heal += heal_amount as i64;
                e.tick_count += 1;
                e.ticks.push((pdp.timestamp(), heal_amount as i64));
            }
            return;
        }

        // Track hostile targets
        let resolved = summon_resolver::resolve(actor_id, &inner.summon_storage);
        if inner.known_player_ids.contains(&resolved) {
            inner.hostile_target_ids.insert(target_id);
        }

        // Track actor job: a player's by most skills (`ClassVotes`), a
        // summon's by its first.
        match vote_class(&mut inner, actor_id, skill_code) {
            Some(Some(job)) => {
                inner.actor_jobs.insert(actor_id, job);
            }
            Some(None) => {}
            None => {
                if let Some(job) = JobClass::convert_from_skill(skill_code) {
                    inner.actor_jobs.entry(actor_id).or_insert(job);
                }
            }
        }

        // Boss encounter auto-reset: if this target is a boss and the current
        // segment has no boss yet, clear the trash segment so boss gets clean data.
        let is_boss_target = inner.boss_entity_ids.contains(&target_id);
        if is_boss_target && !inner.has_boss_in_segment && !inner.target_combat.is_empty() {
            tracing::info!("Boss encounter auto-reset: boss entity {} hit, clearing trash segment", target_id);
            inner.target_combat.clear();
            inner.last_target.clear();
            inner.held_dot_ticks.clear();
            inner.dead_entity_ids.clear();
            inner.has_boss_in_segment = true;
        } else if is_boss_target {
            inner.has_boss_in_segment = true;
        }

        // Train mode auto-reset: your direct hit on a dummy after a pause of
        // the setting's length clears the dummies' fights first, as the
        // refresh does, so the meter shows the last fight until you start
        // the next one.
        let on_dummy = inner.training_dummy_ids.contains(&target_id) || inner.hp_reset_dummy_ids.contains(&target_id);
        if inner.train_mode && inner.train_auto_reset_ms > 0 && on_dummy && !pdp.is_dot()
            && inner.local_player_id == Some(resolved as i64)
        {
            let at = pdp.timestamp();
            if inner.train_last_hit_at.is_some_and(|last| at - last >= inner.train_auto_reset_ms) {
                clear_dummy_fights(&mut inner);
                inner.train_started_at = None;
                inner.train_limit_hit = false;
            }
            inner.train_last_hit_at = Some(at);
        }

        // The Train time limit: on a dummy, only the player's own damage (and
        // their summons'), from their first direct hit, for train_limit_ms;
        // nothing after it until the refresh. Other players at the dummies
        // don't start the clock or show in the fight.
        if train_limit_active(&inner)
            && (inner.training_dummy_ids.contains(&target_id) || inner.hp_reset_dummy_ids.contains(&target_id))
        {
            let me = inner.local_player_id.and_then(|id| i32::try_from(id).ok());
            if me != Some(resolved) {
                return;
            }
            match inner.train_started_at {
                None if pdp.is_dot() => return,
                None => {
                    // The fight starts here: what the dummies hold from before
                    // (another mode's hits, everyone's) is not part of it.
                    clear_dummy_fights(&mut inner);
                    inner.train_started_at = Some(pdp.timestamp());
                }
                Some(_) if train_time_up(&inner, pdp.timestamp()) => {
                    if !inner.train_limit_hit {
                        end_train_fight(&mut inner);
                        self.damage_generation.fetch_add(1, Ordering::Relaxed);
                    }
                    return;
                }
                Some(_) => {}
            }
        }
        self.capture_own_hit(&inner, &pdp, resolved);
        self.capture_incoming(&inner, &pdp, false);
        if inner.training_dummy_ids.contains(&target_id) {
            let key = (target_id, actor_id);
            if pdp.is_dot() {
                inner.held_dot_ticks.entry(key).or_default().push(pdp);
                return;
            }
            // A direct hit: the DoT ticks since the last one count after all.
            for tick in inner.held_dot_ticks.remove(&key).unwrap_or_default() {
                apply_damage(&mut inner, &tick);
                self.notify_hit(&tick);
            }
        }
        apply_damage(&mut inner, &pdp);
        self.notify_hit(&pdp);

        self.damage_generation.fetch_add(1, Ordering::Relaxed);
        self.last_damage_ms.store(now_ms(), Ordering::Relaxed);

        // Apply pending nickname
        apply_pending_nickname(&mut inner, actor_id);

        inner.damage_since_roster_bind += 1;
        if inner.damage_since_roster_bind >= ROSTER_BIND_EVERY {
            inner.damage_since_roster_bind = 0;
            bind_roster_names_by_class(&mut inner);
        }
    }

    /// A hit that did no damage, on the skill's row: only where the actor
    /// already has damage on this target, so no target or meter row appears
    /// and no total, hit count or fight time moves. False when not counted.
    pub fn append_no_damage_hit(&self, target_id: i32, actor_id: i32, skill_code: i32, kind: NoDamageHit) -> bool {
        let mut inner = self.inner.write();
        // Before the lookup below: a miss that opens a fight has no actor yet,
        // and Damage Numbers shows it all the same.
        if matches!(kind, NoDamageHit::Miss) {
            self.capture_own_miss(&inner, target_id, actor_id, skill_code);
            // A hit on you that missed: your evade (`own_events`).
            if inner.local_player_id.and_then(|id| i32::try_from(id).ok()) == Some(target_id) {
                self.note_own_event("evade");
            }
        }
        let Some(actor) = inner.target_combat.get_mut(&target_id).and_then(|t| t.actors.get_mut(&actor_id)) else {
            return false;
        };
        let skill = actor
            .skills
            .entry((skill_code, false))
            .or_insert_with(|| SkillCombatData::new(skill_code, false));
        match kind {
            NoDamageHit::Miss => skill.miss_count += 1,
            NoDamageHit::Resist => skill.resist_count += 1,
        }
        drop(inner);
        self.damage_generation.fetch_add(1, Ordering::Relaxed);
        true
    }

    pub fn append_mob(&self, mid: i32, code: i32) {
        let mut inner = self.inner.write();
        let before = inner.mob_storage.insert(mid, code);
        // An Abyss core seen up, once per entity (online builds only, as kills).
        #[cfg(feature = "online")]
        if before != Some(code)
            && crate::capture::abyss_cores::is_core(code)
            && inner.current_dungeon_id <= 0
            && !inner.dead_entity_ids.contains(&mid)
        {
            push_boss_event(&mut inner, BossEvent { npc: code, kind: BossEventKind::Seen { at_ms: now_ms() } });
        }
        #[cfg(not(feature = "online"))]
        let _ = before;
        // A spawn names the NPC: the table says what it is from here on
        // (register_training_dummy follows for a dummy).
        inner.training_dummy_ids.remove(&mid);
        inner.hp_floored_ids.remove(&mid);
        inner.hp_reset_dummy_ids.remove(&mid);

        // NPC unclassification: if this entity was previously classified as a player
        // (damage with player-band skills arrived before the 0x3640 spawn packet),
        // undo the classification and scrub ghost player damage from aggregates.
        if inner.known_player_ids.remove(&mid) {
            tracing::trace!("NPC unclassification: entity {} reclassified as mob (code {})", mid, code);
            // Subtract ghost player damage from target totals
            for target_data in inner.target_combat.values_mut() {
                if let Some(actor_data) = target_data.actors.remove(&mid) {
                    target_data.total_damage -= actor_data.total_damage;
                }
            }
        }
    }

    /// The max HP an entity's spawn record gave, if one came.
    pub fn spawn_max_hp(&self, id: i32) -> Option<i64> {
        let inner = self.inner.read();
        inner.spawn_hp_ids.contains(&id).then(|| inner.mob_hp_data.get(&id).copied()).flatten()
    }

    pub fn append_mob_hp(&self, mid: i32, hp: i64) {
        if hp > 0 {
            let mut inner = self.inner.write();
            inner.mob_hp_data.insert(mid, hp);
            inner.spawn_hp_ids.insert(mid);
            inner.boss_hp_now.remove(&mid);
            inner.boss_hp_sent.remove(&mid);
            // For plugins: a boss's spawn record with HP left is a live boss.
            // One that had died is a new boss at a reused id (a corpse's
            // record has no HP left, and never gets here).
            if let Some(t) = inner.encounter_bosses.get(&mid).copied() {
                if t.dead {
                    new_encounter(&mut inner, mid, t.npc_code, false);
                }
                let generation = inner.encounter_generation;
                if let Some(t) = inner.encounter_bosses.get_mut(&mid) {
                    t.max_hp = Some((hp, generation));
                }
            }
        }
    }

    /// The party members who also run A2Tools (`party_presence.rs`).
    pub fn set_a2tools_users(&self, names: HashSet<String>) {
        self.inner.write().a2tools_users = names;
    }

    pub fn a2tools_users(&self) -> HashSet<String> {
        self.inner.read().a2tools_users.clone()
    }

    /// The field bosses to report now (`boss_report.rs`, every 3 seconds):
    /// each whose HP changed since the last call, and each still being
    /// fought (its HP moving or it taking damage in the last IN_COMBAT_MS),
    /// changed or not. One whose HP came back up RESET_RISE points or more
    /// is marked as reset. A boss out of range sends nothing (no HP, no
    /// damage); back in range after resetting, its first reading is the jump.
    pub fn take_boss_hp(&self, now_ms: i64) -> Vec<BossHp> {
        let mut inner = self.inner.write();
        let bosses: Vec<(i32, i32, u8, i64)> =
            inner.boss_hp_now.iter().map(|(&id, &(npc, pct, changed))| (id, npc, pct, changed)).collect();
        let mut out = Vec::new();
        for (id, npc, pct, changed) in bosses {
            let hit = inner.target_combat.get(&id).map_or(0, |t| t.last_damage_time);
            let fought = now_ms - changed.max(hit) < IN_COMBAT_MS;
            let sent = inner.boss_hp_sent.get(&id).copied();
            let keep_alive_due = sent.is_some_and(|(_, at)| now_ms - at >= BOSS_HP_KEEP_ALIVE_MS);
            if sent.map(|(p, _)| p) == Some(pct) && !(fought && keep_alive_due) {
                continue;
            }
            let reset = sent.is_some_and(|(s, _)| pct >= s.saturating_add(RESET_RISE));
            inner.boss_hp_sent.insert(id, (pct, now_ms));
            out.push(BossHp { npc, percent: pct, reset });
        }
        out
    }

    /// The field boss kills seen since the last call.
    pub fn take_boss_events(&self) -> Vec<BossEvent> {
        self.inner.write().boss_events.drain(..).collect()
    }

    pub fn mark_entity_dead(&self, entity_id: i32) {
        let mut inner = self.inner.write();
        if let Some(t) = inner.encounter_bosses.get_mut(&entity_id) {
            t.dead = true;
        }
        // A field boss killed in the open world: its exact time, to share
        // (online builds only: boss_report.rs sends it).
        #[cfg(feature = "online")]
        if inner.current_dungeon_id <= 0 && !inner.dead_entity_ids.contains(&entity_id) {
            if let Some(&code) = inner.mob_storage.get(&entity_id) {
                if crate::capture::field_bosses::is_reported(code) {
                    push_boss_event(&mut inner, BossEvent { npc: code, kind: BossEventKind::Killed { at_ms: now_ms() } });
                }
            }
        }
        inner.boss_hp_now.remove(&entity_id);
        inner.boss_hp_sent.remove(&entity_id);
        self.stagger.lock().note_gone(entity_id, now_ms(), true);
        let first_death = inner.dead_entity_ids.insert(entity_id);
        inner.hp_floored_ids.remove(&entity_id);
        inner.death_log.push_back((entity_id, now_ms(), None));
        while inner.death_log.len() > MAX_DEATHS {
            inner.death_log.pop_front();
        }
        // A monster's death, for drop rates: who of yours hit it.
        let kill = inner.mob_storage.get(&entity_id).copied().filter(|_| first_death).map(|mob| {
            let me = inner.local_player_id.and_then(|id| i32::try_from(id).ok());
            let hitters: Vec<i32> = inner
                .target_combat
                .get(&entity_id)
                .map(|t| t.actors.keys().map(|a| inner.summon_storage.get(a).copied().unwrap_or(*a)).collect())
                .unwrap_or_default();
            let by_you = me.is_some_and(|me| hitters.contains(&me));
            let by_party = hitters.iter().any(|a| {
                Some(*a) != me
                    && inner.nickname_storage.get(a).is_some_and(|name| inner.party_members.contains_key(name))
            });
            (mob, by_you, by_party)
        });
        drop(inner);
        if let Some((mob, by_you, by_party)) = kill {
            let place = self.loot_place();
            self.loot.lock().kill(now_ms(), entity_id, mob, by_you, by_party, place);
        }
    }

    /// The party members whose HP the game sends (`1b 92`, everyone but you):
    /// each one's id, name and class where known, by id. For plugins with
    /// `events:party` (Heal Alert's pin).
    pub fn party_hp_members(&self) -> Vec<(i32, Option<String>, Option<JobClass>)> {
        let inner = self.inner.read();
        let mut out: Vec<_> = inner
            .last_hp
            .keys()
            .map(|&id| (id, inner.nickname_storage.get(&id).cloned(), inner.actor_jobs.get(&id).copied()))
            .collect();
        out.sort_by_key(|m| m.0);
        out
    }

    /// A party member's HP (`1b 92`). Dropping to 0 from above logs a death;
    /// coming back up (revived) arms the next one.
    pub fn note_hp(&self, entity_id: i32, hp: i32) {
        let mut inner = self.inner.write();
        inner.hp_from_max.remove(&entity_id);
        let before = inner.last_hp.insert(entity_id, hp);
        if hp == 0 && before.is_some_and(|b| b > 0) {
            inner.death_log.push_back((entity_id, now_ms(), None));
            while inner.death_log.len() > MAX_DEATHS {
                inner.death_log.pop_front();
            }
        } else if hp > 0 && before == Some(0) {
            let now = now_ms();
            if let Some(death) = inner.death_log.iter_mut().rev().find(|d| d.0 == entity_id && d.2.is_none()) {
                death.2 = Some(now);
            }
        }
    }

    /// The last HP read for an entity (`note_hp`): players, yours included.
    pub fn last_hp_of(&self, entity_id: i32) -> Option<i32> {
        self.inner.read().last_hp.get(&entity_id).copied()
    }

    /// Your HP and its maximum: the HP as last read (the live HP records in
    /// combat packets, `StreamProcessor::scan_for_entity_hp`, or a resource
    /// sheet's tail), the maximum as the sheet last said; None until known.
    /// The resource entries never carry the HP: their first one is the mana.
    pub fn own_hp(&self) -> Option<(i32, Option<i32>)> {
        let inner = self.inner.read();
        let me = i32::try_from(inner.local_player_id?).ok()?;
        let hp = *inner.last_hp.get(&me)?;
        Some((hp, inner.hp_max.get(&me).copied()))
    }

    /// An HP entry of a `00 8D` (`flight_power::hp_entries`): the maximum or
    /// the HP now.
    pub fn note_hp_tail(&self, tail: crate::capture::flight_power::HpTail) {
        let Ok(hp) = i32::try_from(tail.hp) else { return };
        if tail.max {
            let mut inner = self.inner.write();
            inner.hp_max.insert(tail.entity, hp);
            // At login it comes before any HP, rising as it is worked out
            // (14552 ... 19604): you are full then, so the HP goes with it
            // until an HP comes. After that the game sends the HP itself
            // (a gear swap back to more: the HP stayed and refilled).
            if !inner.last_hp.contains_key(&tail.entity) || inner.hp_from_max.contains(&tail.entity) {
                inner.last_hp.insert(tail.entity, hp);
                inner.hp_from_max.insert(tail.entity);
            }
        } else {
            self.note_hp(tail.entity, hp);
        }
    }

    /// `note_hp` for a player only: yours or one known by name, never a
    /// monster (whose deaths would crowd the players' out of the log).
    pub fn note_player_hp(&self, entity_id: i32, hp: i32) {
        {
            let inner = self.inner.read();
            let is_player = inner.local_player_id == Some(entity_id as i64)
                || inner.known_player_ids.contains(&entity_id);
            if !is_player || inner.mob_storage.contains_key(&entity_id) {
                return;
            }
        }
        self.note_hp(entity_id, hp);
    }

    /// The deaths from `from` to `to` (ms), oldest first: (entity, time, the
    /// revive's time if they are back up).
    /// A map the player opened, with its field bosses: kept until the same
    /// map is opened again.
    pub fn note_boss_map(&self, map: crate::capture::boss_map::BossMap) {
        let mut inner = self.inner.write();
        inner.boss_maps.retain(|m| m.map_id != map.map_id);
        inner.boss_maps.push(map);
        inner.boss_map_seq += 1;
    }

    /// What another player's record says of them, kept for a death recap.
    pub fn note_player_profile(&self, id: i32, profile: death_recap::Profile) {
        self.death_recaps.lock().note_profile(id, profile);
    }

    /// You were killed: the recap, unless this death was already told. It is
    /// kept only once handed back to `push_death_recap`.
    pub fn died(&self, killer: death_recap::Killer, at_ms: i64) -> Option<death_recap::DeathRecap> {
        let party: Vec<String> = self.get_party_members().into_keys().collect();
        self.death_recaps.lock().died(killer, at_ms, &party)
    }

    pub fn push_death_recap(&self, recap: death_recap::DeathRecap) {
        self.kda.lock().died(recap.at);
        self.death_recaps.lock().push(recap);
    }

    /// The record that names who killed `victim` (`killer`, of server
    /// `killer_server`) came at `at`. Counted when the victim is a player and
    /// the record names you (a kill), or names someone on your side and you
    /// hit the victim just before (an assist). Your side: your party, or as
    /// `kda::killer_on_your_side` has it (the game's Abyss pairing, else your
    /// server or faction). Your "hits" take in buffs on players near you, and
    /// an ally an enemy killed was counted as your assist.
    pub fn note_player_killed(&self, victim: i32, killer: i32, killer_server: u16, at_ms: i64) -> Option<KdaKind> {
        let own_server = self.own_server();
        let (by_me, ally_killer, who) = {
            let inner = self.inner.read();
            let me = inner.local_player_id.and_then(|id| i32::try_from(id).ok())?;
            if victim == me {
                return None;
            }
            let recaps = self.death_recaps.lock();
            let player = inner.known_player_ids.contains(&victim) || recaps.knows(victim);
            if !player {
                // A mob's loot record, unless you had just hit it.
                if let Some(age) = self.kda.lock().hit_age(victim, at_ms) {
                    tracing::debug!("KDA: {victim} died {age} ms after your hit, not known as a player");
                }
                return None;
            }
            let profile = recaps.profile_of(victim).cloned().unwrap_or_default();
            let name = profile.name.clone().or_else(|| inner.nickname_storage.get(&victim).cloned());
            let server = profile
                .server_id
                .or_else(|| name.as_deref().and_then(|n| inner.player_servers.get(n.trim()).copied()))
                .filter(|&s| s != 0);
            let pairing = crate::capture::matchup::latest().map(|m| m.servers);
            let ally_killer = in_party(&inner, killer)
                || crate::combat::kda::killer_on_your_side(own_server, killer_server, server, pairing.as_deref());
            let who = crate::combat::kda::Victim {
                name,
                server_id: server,
                class: profile.class.map(death_recap::class_key),
                level: profile.level,
                legion: profile.legion,
                abyss_grade: profile.abyss_grade,
            };
            (killer == me, ally_killer, who)
        };
        let kind = self.kda.lock().player_died(victim, by_me, ally_killer, at_ms, who);
        tracing::debug!(
            "KDA: player {victim} died, killer {killer} of {killer_server}{}: {kind:?}",
            if by_me { " (you)" } else if ally_killer { " (your side)" } else { "" }
        );
        kind
    }

    /// You selected `entity` (`capture::target`). Told only when it changed:
    /// the game sends it again as the target's own target changes. Clearing
    /// the target the server doesn't answer: your client's word for it is
    /// read instead (`note_client_targeting`).
    pub fn note_target(&self, entity: i32) {
        {
            let mut target = self.target.lock();
            target.clear_due = None;
            if target.entity == Some(entity) {
                return;
            }
        }
        let event = {
            let inner = self.inner.read();
            let recaps = self.death_recaps.lock();
            let profile = recaps.profile_of(entity).cloned();
            let player = profile.is_some();
            let profile = profile.unwrap_or_default();
            let name = profile.name.clone().or_else(|| inner.nickname_storage.get(&entity).cloned());
            let me = inner.local_player_id.and_then(|id| i32::try_from(id).ok());
            let own_region = (inner.self_server != 0).then_some(inner.self_server / 100 % 10);
            // Their legion's server, else one a kill or loot record named,
            // else the record's own field for it, the first of your region.
            let server = profile
                .server_id
                .or_else(|| name.as_deref().and_then(|n| inner.player_servers.get(n.trim()).copied()))
                .or_else(|| profile.home_servers.iter().copied().find(|s| own_region.is_none_or(|r| s / 100 % 10 == r)))
                .filter(|&s| s != 0);
            // Ally or enemy, as kills are counted: your party, else your side
            // of the Abyss pairing, else your faction. Unknown without a server.
            let side = if !player {
                None
            } else if Some(entity) == me || in_party(&inner, entity) {
                Some("ally")
            } else {
                drop(inner);
                let own = self.own_server();
                let pairing = crate::capture::matchup::latest().map(|m| m.servers);
                server.filter(|_| own != 0).map(|s| {
                    if crate::combat::kda::killer_on_your_side(own, s, None, pairing.as_deref()) { "ally" } else { "enemy" }
                })
            };
            serde_json::json!({
                "at": now_ms(),
                "entityId": entity,
                "player": player,
                "name": if player { name } else { None },
                "serverId": server.filter(|_| player),
                "legion": profile.legion,
                "class": profile.class.map(death_recap::class_key),
                "level": profile.level,
                "gearScore": profile.gear_score,
                "combatPower": profile.combat_power,
                "abyssGrade": profile.abyss_grade,
                "side": side,
            })
        };
        {
            let mut target = self.target.lock();
            target.entity = Some(entity);
            target.seq += 1;
            target.event = event;
        }
        crate::capture::frame_tap::wake();
    }

    /// `id` left your view (`47 36`, out of range) or the world: if it was
    /// your target, you have none now (the game drops it too).
    pub fn note_left_view(&self, id: i32) {
        let mut target = self.target.lock();
        if target.entity == Some(id) {
            Self::drop_target(&mut target);
            drop(target);
            crate::capture::frame_tap::wake();
        }
    }

    /// A segment your client sent (`capture::target::client_targeting`), at
    /// `at_ms`. A clear takes effect once `TARGET_CLEAR_GRACE_MS` pass with no
    /// pick: looked at as the client's next segment comes, which it sends
    /// every 50 ms or so.
    pub fn note_client_targeting(&self, data: &[u8], at_ms: i64) {
        let said = crate::capture::target::client_targeting(data);
        let mut target = self.target.lock();
        if target.clear_due.is_none() && said.is_empty() {
            return;
        }
        let mut cleared = false;
        if target.clear_due.is_some_and(|due| at_ms >= due) {
            target.clear_due = None;
            if target.entity.is_some() {
                Self::drop_target(&mut target);
                cleared = true;
            }
        }
        for s in said {
            target.clear_due = match s {
                crate::capture::target::ClientTargeting::Pick => None,
                crate::capture::target::ClientTargeting::Clear => Some(at_ms + TARGET_CLEAR_GRACE_MS),
            };
        }
        drop(target);
        if cleared {
            crate::capture::frame_tap::wake();
        }
    }

    /// No target now, as plugins hear it.
    fn drop_target(target: &mut TargetState) {
        target.entity = None;
        target.seq += 1;
        target.event = serde_json::json!({ "at": now_ms(), "entityId": null, "player": false });
    }

    /// Your target, if it changed since `seq` was read, and the count to ask
    /// with next time. Only the latest: a window opened later gets what is
    /// selected now.
    pub fn target_since(&self, seq: u64) -> Option<(u64, serde_json::Value)> {
        let target = self.target.lock();
        (target.seq > seq).then(|| (target.seq, target.event.clone()))
    }

    /// One of your blocks or evades (`own_events`).
    fn note_own_event(&self, kind: &'static str) {
        let mut log = self.own_events.lock();
        log.seq += 1;
        let seq = log.seq;
        if log.events.len() == 256 {
            log.events.pop_front();
        }
        log.events.push_back((seq, now_ms(), kind));
        drop(log);
        // Sent at once, as a target is: the plugins' flusher otherwise slept
        // up to a second with nothing queued, and a cut came that late.
        crate::capture::frame_tap::wake();
    }

    /// Your blocks and evades since `seq` was read (`(at ms, kind)`),
    /// and the count to ask with next time; None when there are none.
    pub fn own_events_since(&self, seq: u64) -> Option<(u64, Vec<(i64, &'static str)>)> {
        let log = self.own_events.lock();
        (log.seq != seq).then(|| (log.seq, log.events.iter().filter(|(s, _, _)| *s > seq).map(|(_, at, k)| (*at, *k)).collect()))
    }

    /// Your skills' charges since `seq` was read, as your casts gave them,
    /// and the count to ask with next time; None when there are none.
    pub fn own_charges_since(&self, seq: u64) -> Option<(u64, Vec<OwnCharge>)> {
        let log = self.own_charges.lock();
        (log.seq != seq).then(|| (log.seq, log.events.iter().filter(|e| e.seq > seq).cloned().collect()))
    }

    /// The kills, assists and deaths counted since `seq` was read, and the
    /// count to ask with next time; None when there are none.
    pub fn kda_since(&self, seq: u64) -> Option<(u64, Vec<KdaEvent>)> {
        self.kda.lock().since(seq)
    }

    /// The death recaps made since `seq` was read, and the count to ask with
    /// next time; None when there are none.
    pub fn death_recaps_since(&self, seq: u64) -> Option<(u64, Vec<death_recap::DeathRecap>)> {
        self.death_recaps.lock().since(seq)
    }

    /// A flight power reading (`capture::flight_power`).
    pub fn note_flight_power(&self, reading: crate::capture::flight_power::Reading) {
        self.flight_powers.lock().note(reading, crate::clock::now_ms());
    }

    /// Your flight power, once the game has sent it.
    pub fn flight_power(&self) -> Option<crate::capture::flight_power::FlightPower> {
        let me = i32::try_from(self.local_player_id()?).ok()?;
        self.flight_powers.lock().of(me)
    }

    /// A Dice Roll packet read, kept for plugins.
    pub fn note_loot_roll(&self, roll: crate::capture::loot_rolls::LootRoll) {
        let at = crate::clock::now_ms();
        self.loot_rolls.lock().push(crate::capture::loot_rolls::LootRollEvent { at, roll });
    }

    /// Where the player is, for loot: the map, the dungeon and the timed
    /// content the game last stated.
    fn loot_place(&self) -> crate::capture::loot::Whereabouts {
        let inner = self.inner.read();
        crate::capture::loot::Whereabouts {
            map: inner.current_map_id.unwrap_or(0),
            dungeon: inner.current_dungeon_id,
            content: inner.dungeon_run.map_or(0, |r| r.content),
            content_state: inner.dungeon_run.map_or(0, |r| r.state),
        }
    }

    /// Items gained (`1B 56`), kept for plugins.
    pub fn note_items(&self, entries: &[crate::capture::loot::ItemEntry]) {
        let place = self.loot_place();
        self.loot.lock().items(crate::clock::now_ms(), entries, place);
    }

    /// Your character's id, from the login record (`53 20`): the id drops
    /// name their owner by. Logged (not the id), as "login record: local
    /// player" is only when the entity changes: a "login started" with no
    /// "your character's id read" after it is a login record the game moved.
    pub fn note_local_dbid(&self, dbid: u64) {
        let mut inner = self.inner.write();
        inner.local_dbid = Some(dbid);
        inner.login_records_read += 1;
        tracing::info!("login record: your character's id read");
    }

    /// Login records read this run, and whether a login has begun with no
    /// self record since: what a replay checks each login by.
    pub fn login_progress(&self) -> (u32, bool) {
        let inner = self.inner.read();
        (inner.login_records_read, inner.login_started.is_some())
    }

    /// Your character's id from the login record, when read this run.
    pub fn local_dbid(&self) -> Option<u64> {
        self.inner.read().local_dbid
    }

    /// The timed abnormals (buffs and debuffs) on your character now, by
    /// abnormal id: what the stat records include while they last.
    pub fn own_timed_abnormals(&self) -> Vec<u32> {
        let Some(me) = self.local_player_id().and_then(|v| i32::try_from(v).ok()) else { return Vec::new() };
        let now = now_ms();
        let mut ids: Vec<u32> = self
            .abnormal_instances(now, now)
            .into_iter()
            .filter(|i| i.entity == me && !i.endless && i.end_ms.is_none())
            .map(|i| i.abnormal)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Drops seen (`1E 56`), kept for plugins: each with its monster's NPC
    /// code, and whose it is (yours, a party member's, someone else's).
    pub fn note_drops(&self, drops: &[crate::capture::loot::Drop]) {
        use crate::capture::loot::{DropSeen, Owner};
        let place = self.loot_place();
        let seen: Vec<DropSeen> = {
            let inner = self.inner.read();
            drops
                .iter()
                .map(|d| {
                    let owner = if d.owner_kind == 2 && inner.local_dbid == Some(d.owner) {
                        Owner::You
                    } else if d.owner_kind == 2 && inner.party_members.values().any(|m| m.dbid == d.owner) {
                        Owner::Party
                    } else {
                        Owner::Other
                    };
                    let mob = i32::try_from(d.source).ok().and_then(|e| inner.mob_storage.get(&e).copied());
                    DropSeen { source: d.source, mob, item: d.item, count: d.count, owner }
                })
                .collect()
        };
        self.loot.lock().drops(now_ms(), seen, place);
    }

    /// A timed content's reward cards (`0A 57`), kept for plugins.
    pub fn note_reward_cards(&self, cards: Vec<crate::capture::reward_cards::Card>) {
        let place = self.loot_place();
        let count = cards.len();
        if self.loot.lock().cards(now_ms(), cards, place) {
            tracing::info!("Reward cards: {count} read");
        }
    }

    /// A gather (`31 8D`, `33 8D`), kept for plugins.
    pub fn note_gather(&self, gather: crate::capture::loot::Gather) {
        let place = self.loot_place();
        let now = crate::clock::now_ms();
        if let crate::capture::loot::Gather::Done { node, status, item, count, bonus, extra_item, .. } = gather {
            self.gathering.lock().done(now, node, status, item, count, bonus, extra_item);
        }
        self.loot.lock().gather(now, gather, place);
    }

    pub fn note_gather_skills(&self, change: crate::capture::gathering::SkillChange) {
        self.gathering.lock().skill_change(change);
    }

    pub fn note_gather_start(&self, start: crate::capture::gathering::StartOutcome) {
        self.gathering.lock().started(crate::clock::now_ms(), start);
    }

    /// The gathers waiting to be shared: how many, and the oldest's time (unix s).
    pub fn gathers_waiting(&self) -> Option<(usize, i64)> {
        self.gathering.lock().waiting()
    }

    pub fn take_gathers(&self) -> Vec<crate::capture::gathering::Gathered> {
        self.gathering.lock().take()
    }

    pub fn put_back_gathers(&self, gathers: Vec<crate::capture::gathering::Gathered>) {
        self.gathering.lock().put_back(gathers);
    }

    /// The loot events read since `seq`, and the count to ask with next
    /// time; None when there are none.
    pub fn loot_since(&self, seq: u64) -> Option<(u64, Vec<crate::capture::loot::LootEvent>)> {
        self.loot.lock().since(seq)
    }

    /// The roll events read since `seq`, and the count to ask with next
    /// time; None when there are none.
    pub fn loot_rolls_since(&self, seq: u64) -> Option<(u64, Vec<crate::capture::loot_rolls::LootRollEvent>)> {
        self.loot_rolls.lock().since(seq)
    }

    /// The Black Cloud Merchant's stock, as a tab of the shop was opened.
    pub fn note_black_market(&self, market: crate::capture::black_market::BlackMarket) {
        let at = crate::clock::now_ms();
        self.black_markets.lock().push(crate::capture::black_market::BlackMarketEvent { at, market });
    }

    /// The stocks read since `seq`, and the count to ask with next time;
    /// None when there are none.
    pub fn black_markets_since(&self, seq: u64) -> Option<(u64, Vec<crate::capture::black_market::BlackMarketEvent>)> {
        self.black_markets.lock().since(seq)
    }

    /// The maps opened since `seq` was read (all of them, newest last), and
    /// the count to ask with next time; None when nothing is new.
    pub fn boss_maps_since(&self, seq: u64) -> Option<(u64, Vec<crate::capture::boss_map::BossMap>)> {
        let inner = self.inner.read();
        (inner.boss_map_seq != seq).then(|| (inner.boss_map_seq, inner.boss_maps.clone()))
    }

    /// Who holds the Abyss artifacts, as the game just said: each war and
    /// artifact it names replaces what was known of it.
    pub fn note_abyss_artifacts(&self, told: crate::capture::abyss_artifacts::ArtifactState) {
        let mut inner = self.inner.write();
        let known = &mut inner.abyss_artifacts;
        for war in told.wars {
            known.wars.retain(|w| w.event_id != war.event_id);
            known.wars.push(war);
        }
        for artifact in told.artifacts {
            known.artifacts.retain(|a| a.id != artifact.id);
            known.artifacts.push(artifact);
        }
        known.wars.sort_by_key(|w| w.event_id);
        known.artifacts.sort_by_key(|a| a.id);
        inner.abyss_artifacts_seen_ms = now_ms();
        inner.abyss_artifacts_seq += 1;
    }

    /// The artifact owners and when they were last told, if told since
    /// `seq`, and the count to ask with next time.
    pub fn abyss_artifacts_since(&self, seq: u64) -> Option<(u64, crate::capture::abyss_artifacts::ArtifactState, i64)> {
        let inner = self.inner.read();
        (inner.abyss_artifacts_seq != seq)
            .then(|| (inner.abyss_artifacts_seq, inner.abyss_artifacts.clone(), inner.abyss_artifacts_seen_ms))
    }

    /// The Supply Requests boards the game just sent (at login).
    pub fn note_supply_requests(&self, boards: Vec<crate::capture::supply_requests::Board>) {
        let mut inner = self.inner.write();
        inner.supply_requests = boards;
        inner.supply_requests_seq += 1;
    }

    /// A ranking table the player just opened. Only the newest few wait: a
    /// table opened again replaces the one waiting.
    pub fn note_ranking(&self, table: crate::capture::rankings::Ranking) {
        let mut inner = self.inner.write();
        inner.rankings.retain(|t| (t.table, t.class) != (table.table, table.class));
        if inner.rankings.len() >= 16 {
            inner.rankings.remove(0);
        }
        inner.rankings.push(table);
    }

    /// The ranking tables waiting, taken.
    pub fn take_rankings(&self) -> Vec<crate::capture::rankings::Ranking> {
        std::mem::take(&mut self.inner.write().rankings)
    }

    /// The boards as last told (empty before the login sends them).
    pub fn supply_requests(&self) -> Vec<crate::capture::supply_requests::Board> {
        self.inner.read().supply_requests.clone()
    }

    /// The boards, when told since `seq`: (the new seq, the boards).
    pub fn supply_requests_since(&self, seq: u64) -> Option<(u64, Vec<crate::capture::supply_requests::Board>)> {
        let inner = self.inner.read();
        (inner.supply_requests_seq != seq).then(|| (inner.supply_requests_seq, inner.supply_requests.clone()))
    }

    pub fn deaths_between(&self, from: i64, to: i64) -> Vec<(i32, i64, Option<i64>)> {
        self.inner.read().death_log.iter().filter(|d| d.1 >= from && d.1 <= to).copied().collect()
    }

    /// `id` left the world. Only a linked summon is marked: see
    /// `Inner::despawned_summon_ids`. A stagger window open on it is missed.
    pub fn note_despawn(&self, id: i32) {
        self.stagger.lock().note_gone(id, now_ms(), false);
        // Gone from the world: no longer anything you have selected.
        self.note_left_view(id);
        let mut inner = self.inner.write();
        inner.encounter_bosses.remove(&id);
        if inner.summon_storage.contains_key(&id) {
            inner.despawned_summon_ids.insert(id);
        }
    }

    pub fn is_entity_dead(&self, entity_id: i32) -> bool {
        self.inner.read().dead_entity_ids.contains(&entity_id)
    }

    pub fn get_dead_entities(&self) -> HashSet<i32> {
        self.inner.read().dead_entity_ids.clone()
    }

    /// Whether `entity_id` has died, without copying the set.
    pub fn is_dead(&self, entity_id: i32) -> bool {
        self.inner.read().dead_entity_ids.contains(&entity_id)
    }

    pub fn register_boss(&self, entity_id: i32) {
        let mut inner = self.inner.write();
        inner.boss_entity_ids.insert(entity_id);
        // For plugins: a boss not seen at this id, or another NPC there. The
        // same boss's record sent again (back in view, or its corpse) is the
        // same spawn; a live one after a death is `append_mob_hp`'s.
        let Some(&code) = inner.mob_storage.get(&entity_id) else { return };
        if inner.encounter_bosses.get(&entity_id).is_none_or(|t| t.npc_code != code) {
            // A corpse back in view after it left is still dead.
            let dead = inner.dead_entity_ids.contains(&entity_id);
            new_encounter(&mut inner, entity_id, code, dead);
        }
    }

    /// An entity the NPC table calls a training dummy. See `held_dot_ticks`.
    pub fn register_training_dummy(&self, entity_id: i32) {
        self.inner.write().training_dummy_ids.insert(entity_id);
    }

    /// The Train time limit, in ms (0: none). A change starts it again.
    pub fn set_train_limit_ms(&self, ms: i64) {
        let mut inner = self.inner.write();
        inner.train_limit_ms = ms.max(0);
        inner.train_started_at = None;
        inner.train_limit_hit = false;
    }

    /// Train mode auto-reset (Settings → Advanced), in ms; 0 turns it off.
    pub fn set_train_auto_reset_ms(&self, ms: i64) {
        let mut inner = self.inner.write();
        inner.train_auto_reset_ms = ms.max(0);
        inner.train_last_hit_at = None;
    }

    /// Whether the meter is in Train mode, the only one the time limit
    /// applies in. A change starts the limit again.
    pub fn set_train_mode(&self, on: bool) {
        let mut inner = self.inner.write();
        if inner.train_mode != on {
            inner.train_mode = on;
            inner.train_started_at = None;
            inner.train_limit_hit = false;
            // Into Train mode under a limit: the dummies' hits so far were
            // recorded for another mode, everyone's, and are no fight of yours.
            if train_limit_active(&inner) {
                clear_dummy_fights(&mut inner);
                self.damage_generation.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The meter's refresh: the Train time limit counts from the next hit.
    pub fn restart_train_limit(&self) {
        let mut inner = self.inner.write();
        inner.train_started_at = None;
        inner.train_limit_hit = false;
    }

    /// A training dummy: by the NPC table, or for one whose spawn the meter
    /// missed, by its HP.
    pub fn is_dummy(&self, id: i32) -> bool {
        let inner = self.inner.read();
        inner.training_dummy_ids.contains(&id) || inner.hp_reset_dummy_ids.contains(&id)
    }

    /// Whether a Train time limit is set and the meter is in Train mode.
    pub fn train_limit_on(&self) -> bool {
        train_limit_active(&self.inner.read())
    }

    /// Whether the Train time limit has run out: hits on dummies no longer count.
    /// Read every meter update, so the fight ends when its time is up, not
    /// only at the next hit after it: a player who stops then kept the time
    /// of their last hit (0:27 of 0:30).
    pub fn train_limit_reached(&self) -> bool {
        {
            let inner = self.inner.read();
            if inner.train_limit_hit || !train_time_up(&inner, now_ms()) {
                return inner.train_limit_hit;
            }
        }
        let mut inner = self.inner.write();
        if !inner.train_limit_hit && train_time_up(&inner, now_ms()) {
            end_train_fight(&mut inner);
            self.damage_generation.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    pub fn is_boss(&self, entity_id: i32) -> bool {
        self.inner.read().boss_entity_ids.contains(&entity_id)
    }

    pub fn is_mob(&self, id: i32) -> bool {
        self.inner.read().mob_storage.contains_key(&id)
    }

    pub fn is_damage_target(&self, id: i32) -> bool {
        self.inner.read().target_combat.contains_key(&id)
    }

    pub fn is_summon(&self, id: i32) -> bool {
        self.inner.read().summon_storage.contains_key(&id)
    }

    pub fn is_confirmed_summon(&self, id: i32) -> bool {
        self.inner.read().confirmed_summon_ids.contains(&id)
    }

    /// Record that `id` appeared in a `40/41 36` mob/summon spawn (never a player
    /// spawn). Used to keep summon / spell-effect entities out of the known-player
    /// set and make them attributable to their same-class player.
    ///
    /// The game reuses entity ids, so a spawn is a new entity: whatever owner,
    /// summon or player mark the id had belongs to the one before. Entity 65746
    /// was one player's pet and then, 14 minutes later, another Spiritmaster's
    /// spirit, whose 7,032 damage went to the first owner (2026-10-04).
    pub fn note_summon_spawn(&self, id: i32) {
        let mut inner = self.inner.write();
        forget_entity(&mut inner, id);
        // A name the game gave this id outranks a spawn read out of a scan.
        if !inner.authoritative_name_ids.contains(&id) {
            inner.known_player_ids.remove(&id);
        }
        inner.summon_spawn_ids.insert(id);
    }

    /// A `44/45 36` player spawn for `id`: a player, not anyone's summon.
    pub fn note_player_spawn(&self, id: i32) {
        let mut inner = self.inner.write();
        inner.encounter_bosses.remove(&id);
        forget_entity(&mut inner, id);
    }

    pub fn get_summon_spawn_ids(&self) -> HashSet<i32> {
        self.inner.read().summon_spawn_ids.clone()
    }

    /// Confirm that a sub-100 entity id is a real entity (seen in a spawn or an
    /// identity record), so the damage parser's `>= 100` resync gate lets it
    /// through. See `Inner::low_id_entities`.
    pub fn note_low_id_entity(&self, id: i32) {
        if (1..100).contains(&id) {
            self.inner.write().low_id_entities.insert(id);
        }
    }

    /// True when `id` passes the entity-id sanity gate used while walking damage
    /// records: anything at or above the usual floor, plus tiny ids the game has
    /// explicitly announced.
    pub fn is_plausible_entity_id(&self, id: i32) -> bool {
        if id >= 100 {
            return true;
        }
        id >= 1 && self.inner.read().low_id_entities.contains(&id)
    }

    /// Take a party roster from a `0x9702` packet.
    ///
    /// `complete` says whether every member the packet declared was decoded. A
    /// complete roster replaces what we had, so a member who left the party
    /// disappears; a partial one only updates the members it did decode, so a
    /// record this parser trips over costs that member a refresh rather than
    /// costing the whole party their combat power.
    pub fn set_party_roster(&self, members: Vec<(String, PartyMember)>, complete: bool) {
        self.set_party_roster_of(None, members, complete);
    }

    /// Is this roster another party's? A whole roster without you, of a party
    /// that is not yours: the finder sends the rosters of other parties too,
    /// and a leader who re-forms a party sends one per party key, the same
    /// title and leader on each. Taken as yours, one of them said you had
    /// left, and the party's end cleared the fight in progress: 38 logs a
    /// re-derive at 2.0.76.4 could not update (2026-10-23). A roster stopped
    /// at a member visiting another world hid it until 0272d47 read them.
    /// When it is your own party's key, it is you who left. Until a roster
    /// with you in it has given your party's key, every roster is taken as
    /// before: in a slice your name and your roster entry can be blinded
    /// apart, and the only roster then has no "you" in it (2026-10-24).
    pub fn is_other_party(&self, key: u32, members: &[(String, PartyMember)], complete: bool) -> bool {
        let inner = self.inner.read();
        let Some(local) = inner.local_character_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
            return false;
        };
        complete
            && inner.own_party_key.is_some_and(|own| own != key)
            && !members.iter().any(|(name, _)| name.trim() == local)
    }

    /// `set_party_roster` for a roster of party `key`, as `0x9702` gives it.
    pub fn set_party_roster_of(&self, key: Option<u32>, members: Vec<(String, PartyMember)>, complete: bool) {
        if members.is_empty() {
            return;
        }
        let mut inner = self.inner.write();
        let local = inner.local_character_name.as_deref().map(str::trim).unwrap_or_default().to_string();
        if !local.is_empty() && members.iter().any(|(name, _)| name.trim() == local) {
            inner.self_in_roster = true;
            if key.is_some() {
                inner.own_party_key = key;
            }
        }
        inner.party_roster_at_ms = now_ms();
        inner.party_placeholders_hidden = false;
        // The meter's rows name the party: someone joining between fights
        // must show without waiting for a hit (see `names_generation`).
        inner.names_generation += 1;

        // Leaving, being kicked, or the party disbanding all show up the same way:
        // the next complete roster has you on your own. Going from a real party
        // down to one member means the party is over, so drop the roster rows and
        // ask for a combat reset — otherwise the meter keeps showing teammates who
        // are no longer with you.
        let was_in_party = inner.party_members.len() >= 2;
        let now_alone = complete && members.len() <= 1;
        let local_name = inner.local_character_name.clone();
        // Not when no roster has had you yet: in a slice your name and your
        // roster entry can be blinded apart, and each whole roster then
        // ended the party, and the fight with it (2026-10-24).
        let dropped_self = complete
            && inner.self_in_roster
            && local_name.as_ref().is_some_and(|n| {
                !n.trim().is_empty() && !members.iter().any(|(name, _)| name.trim() == n.trim())
            });

        if was_in_party && (now_alone || dropped_self) {
            tracing::info!(
                "Party ended ({} -> {} members) — clearing party rows",
                inner.party_members.len(),
                members.len()
            );
            drop(inner);
            self.end_party();
            return;
        }

        // Members known only from a join notice: the game's roster can leave
        // them out (a slot freed by a kick, see `note_party_join`). Kept
        // while the roster is the same party as before and their slot still
        // empty in it; a roster that changes says the party moved on, and
        // the game sends nothing when such a member is kicked.
        let carried: Vec<(String, PartyMember)> = if complete {
            let before: HashSet<&String> =
                inner.party_members.keys().filter(|n| !inner.joined_only.contains(*n)).collect();
            let now: HashSet<&String> = members.iter().map(|(n, _)| n).collect();
            if before == now {
                inner
                    .joined_only
                    .iter()
                    .filter(|n| !now.contains(n))
                    .filter_map(|n| inner.party_members.get(n).map(|m| (n.clone(), m.clone())))
                    .filter(|(_, m)| !members.iter().any(|(_, x)| x.slot == m.slot))
                    .collect()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let kept = |name: &String| members.iter().any(|(n, _)| n == name) || carried.iter().any(|(n, _)| n == name);
        let joined = members.iter().any(|(name, _)| !inner.party_members.contains_key(name));
        let left = complete && inner.party_members.keys().any(|name| !kept(name));
        if joined || left {
            inner.party_generation += 1;
        }
        if complete {
            let gone: Vec<String> = inner.party_members.keys().filter(|n| !kept(n)).cloned().collect();
            for name in gone {
                if let Some(member) = inner.party_members.remove(&name) {
                    inner.former_party_members.insert(name, member);
                }
            }
            inner.party_members.clear();
        }
        for (name, _) in &members {
            inner.joined_only.remove(name);
        }
        if complete {
            inner.joined_only.retain(|n| carried.iter().any(|(c, _)| c == n));
        }
        for (name, member) in members.into_iter().chain(carried) {
            inner.party_members.insert(name, member);
        }
        bind_roster_names_by_class(&mut inner);
    }

    /// Someone joined your party (`0B 97`), with their roster record. The
    /// roster that follows normally names them, but after a kick it can
    /// leave the freed slot empty while the game's party has the newcomer in
    /// it: BeeG and Luxvile in a lobby party (2026-11-27) never showed. Taken
    /// only while you are in a party; whoever had their slot has gone.
    pub fn note_party_join(&self, name: String, member: PartyMember) {
        let mut inner = self.inner.write();
        inner.party_requests.remove(member.dbid);
        if inner.party_members.is_empty() || !inner.self_in_roster {
            return;
        }
        let replaced: Vec<String> = inner
            .party_members
            .iter()
            .filter(|(n, m)| m.slot == member.slot && **n != name)
            .map(|(n, _)| n.clone())
            .collect();
        for n in replaced {
            inner.joined_only.remove(&n);
            if let Some(m) = inner.party_members.remove(&n) {
                inner.former_party_members.insert(n, m);
            }
        }
        tracing::info!("Party join: {name} in slot {}", member.slot);
        if !inner.party_members.contains_key(&name) {
            inner.joined_only.insert(name.clone());
        }
        inner.party_members.insert(name, member);
        inner.party_generation += 1;
        inner.names_generation += 1;
        inner.party_roster_at_ms = now_ms();
        inner.party_placeholders_hidden = false;
        bind_roster_names_by_class(&mut inner);
    }

    /// You are no longer in a party: drop the roster rows and ask for a
    /// combat reset, so the meter stops showing teammates who are no longer
    /// with you. The fights so far are saved first.
    fn end_party(&self) {
        // Save the party's fights while the roster and instance still say
        // whose they are; the hook reads this storage, so no lock is held.
        self.run_before_reset();
        let mut inner = self.inner.write();
        inner.party_requests = Default::default();
        let members = std::mem::take(&mut inner.party_members);
        inner.former_party_members.extend(members);
        inner.joined_only.clear();
        inner.party_generation += 1;
        inner.party_ended_at_ms = now_ms();
        inner.own_party_key = None;
        inner.party_leader = None;
        inner.self_in_roster = false;
        inner.roster_dungeon_id = 0;
        inner.current_dungeon_id = dungeon_of_map(0, inner.current_map_id);
        drop(inner);
        self.flush_combat_only();
        self.combat_reset_requested.store(true, Ordering::Relaxed);
    }

    /// The game said you are no longer in a party: `13 92` for an open-world
    /// party, `1d 97` for a dungeon or raid party (the finder's, whose roster
    /// is `02 97`). You left, were kicked, or it disbanded. An open-world
    /// party sends no roster at all, and leaving a raid others are still in
    /// sends none that has you on your own, so this is the only sign. When
    /// the roster has just ended the party (`1d 97` came 3 s after it at
    /// 00:58 on 2026-10-14), it is not ended again.
    ///
    /// Nor is anything cleared when there is no party to clear: no roster and
    /// nobody but you on the meter. Should the game ever send one of these in
    /// another case (an invite declined or failed, a login, a zone change
    /// while solo), a fight of your own is not wiped.
    /// The leader of the roster just taken for your party.
    pub fn set_party_leader(&self, leader: u64) {
        self.inner.write().party_leader = (leader != 0).then_some(leader);
    }

    /// Another member marked Ready or not (`16 97`), by their `dbid`.
    pub fn note_member_ready(&self, dbid: u64, ready: bool) -> bool {
        let mut inner = self.inner.write();
        let Some(member) = inner.party_members.values_mut().find(|m| m.dbid == dbid) else { return false };
        member.ready = ready;
        true
    }

    /// You marked Ready or not (`15 97`).
    pub fn note_self_ready(&self, ready: bool) -> bool {
        let mut inner = self.inner.write();
        let Some(local) = inner.local_character_name.clone() else { return false };
        let Some(member) = inner.party_members.iter_mut().find(|(n, _)| n.trim() == local.trim()).map(|(_, m)| m) else {
            return false;
        };
        member.ready = ready;
        true
    }

    /// Your party's Ready marks; None outside a party of two or more with you in it.
    pub fn party_ready(&self) -> Option<PartyReady> {
        let inner = self.inner.read();
        if inner.party_members.len() < 2 || !inner.self_in_roster {
            return None;
        }
        let local = inner.local_character_name.as_deref().map(str::trim)?;
        let me = inner.party_members.iter().find(|(n, _)| n.trim() == local).map(|(_, m)| m)?;
        let leader = inner.party_leader;
        let others: Vec<&PartyMember> = inner
            .party_members
            .values()
            .filter(|m| m.dbid != me.dbid && Some(m.dbid) != leader)
            .collect();
        Some(PartyReady {
            party: inner.own_party_key,
            dungeon: inner.roster_dungeon_id,
            leader: leader == Some(me.dbid),
            ready: me.ready,
            others: others.len() as u32,
            others_ready: others.iter().filter(|m| m.ready).count() as u32,
        })
    }

    pub(crate) fn note_party_request(&self, update: crate::capture::party_requests::Update, now: u64) {
        self.inner.write().party_requests.apply(update, now);
    }

    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) fn clear_party_requests(&self) {
        self.inner.write().party_requests = Default::default();
    }

    #[cfg_attr(not(feature = "desktop"), allow(dead_code))]
    pub(crate) fn party_requests(&self) -> Vec<crate::capture::party_requests::Application> {
        let now = crate::capture::party_requests::now_ms();
        self.inner.read().party_requests.snapshot(now)
    }

    pub fn note_party_left(&self) {
        {
            let mut inner = self.inner.write();
            inner.party_requests = Default::default();
            if now_ms().saturating_sub(inner.party_ended_at_ms) < PARTY_LEFT_AFTER_END_MS {
                return;
            }
            if inner.party_members.is_empty() && !others_on_meter(&inner) {
                tracing::info!("Party left, but no party and nobody else on the meter: nothing to clear");
                return;
            }
        }
        tracing::info!("Party left — clearing party rows");
        self.end_party();
    }

    /// The game's word on a dungeon run (`00 61`, see
    /// `stream_processor::dungeon_state`). Kept as the run now; a dungeon's
    /// id (600000-699999) is also where the player is when no map load has
    /// said (a meter started inside the run).
    pub fn note_dungeon_state(&self, run: DungeonRun) {
        let mut inner = self.inner.write();
        if inner.dungeon_run != Some(run) {
            tracing::info!(
                "Dungeon state: {} state {} at {} (deadline {})",
                run.content,
                run.state,
                run.time,
                run.deadline
            );
        }
        inner.dungeon_run = Some(run);
        let id = run.content as i32;
        if inner.current_map_id.is_none() && (600_000..700_000).contains(&id) && inner.current_dungeon_id != id {
            tracing::info!("Dungeon {id} from its run state (no map load seen)");
            inner.current_dungeon_id = id;
        }
    }

    /// The last dungeon run state the game sent, if any.
    pub fn dungeon_run(&self) -> Option<DungeonRun> {
        self.inner.read().dungeon_run
    }

    /// A zone load named the map it loads (`21 36`). The map, once known, is
    /// what says where the player is; see `dungeon_of_map`.
    pub fn note_map_load(&self, map_id: i32) {
        let mut inner = self.inner.write();
        // A load hands out new entity ids: counts of the old ones would name
        // an entity that is gone.
        inner.loot_identity.scope_counts.clear();
        inner.encounter_bosses.clear();
        let from = inner.current_map_id.replace(map_id);
        self.kda.lock().map_loaded(map_id, crate::clock::now_ms());
        inner.zone_generation += 1;
        if !(from.is_some_and(is_open_world_map) && is_open_world_map(map_id)) {
            inner.instance_generation += 1;
        }
        let dungeon = dungeon_of_map(inner.roster_dungeon_id, Some(map_id));
        if dungeon != inner.current_dungeon_id {
            tracing::debug!("Map {map_id}: dungeon {} -> {dungeon}", inner.current_dungeon_id);
            inner.current_dungeon_id = dungeon;
        }
    }

    /// The dungeon a party roster names. Taken as the player's only when no
    /// map load says otherwise (`dungeon_of_map`).
    pub fn set_current_dungeon(&self, dungeon_id: i32) {
        if dungeon_id > 0 {
            let mut inner = self.inner.write();
            inner.roster_dungeon_id = dungeon_id;
            inner.current_dungeon_id = dungeon_of_map(dungeon_id, inner.current_map_id);
        }
    }

    pub fn current_dungeon_id(&self) -> i32 {
        self.inner.read().current_dungeon_id
    }

    pub fn get_party_members(&self) -> HashMap<String, PartyMember> {
        self.inner.read().party_members.clone()
    }

    /// The roster a saved fight takes its players' level, gear score, combat
    /// power and identity from: the party now, and those who have left it as
    /// it last had them. Only for what a fight record keeps; who is in the
    /// party is `get_party_members`.
    pub fn fight_roster(&self) -> HashMap<String, PartyMember> {
        let inner = self.inner.read();
        let mut roster = inner.former_party_members.clone();
        roster.extend(inner.party_members.iter().map(|(n, m)| (n.clone(), m.clone())));
        roster
    }

    /// Whether party members who have not fought should still be shown, with
    /// 0 damage, as a reminder of who is in the party.
    ///
    /// The game sends a roster on every party change, but nothing reliable
    /// when you go off on your own afterwards, so a dungeon party could stay
    /// on the meter long after (a player saw theirs 15 minutes on, through
    /// resets). These rows are for the start of a run: they show for
    /// `PARTY_PLACEHOLDER_MS` after the last roster, and a manual reset clears
    /// them until the next one. Members who fight are shown regardless.
    pub fn party_placeholders_wanted(&self) -> bool {
        let inner = self.inner.read();
        !inner.party_placeholders_hidden
            && now_ms() - inner.party_roster_at_ms < PARTY_PLACEHOLDER_MS
    }

    /// The player reset the meter: stop showing party members who have not
    /// fought, until the game sends the next roster.
    pub fn hide_party_placeholders(&self) {
        let mut inner = self.inner.write();
        inner.party_placeholders_hidden = true;
        inner.names_generation += 1;
    }

    /// Record a power-scalar reading for an actor. See `Inner::actor_power_scalars`.
    pub fn note_power_scalar(&self, actor_id: i32, scalar: i32) {
        if actor_id <= 0 || scalar <= 0 {
            return;
        }
        let mut inner = self.inner.write();
        let set = inner.actor_power_scalars.entry(actor_id).or_default();
        // Bounded: buff churn produces a handful of distinct values, not many.
        if set.len() < 16 {
            set.insert(scalar);
        }
    }

    pub fn get_power_scalars(&self) -> HashMap<i32, HashSet<i32>> {
        self.inner.read().actor_power_scalars.clone()
    }

    pub fn register_confirmed_summon_by_id(&self, summon_id: i32, owner_id: i32) {
        tracing::trace!("Summon confirmed (5F 00): {} owned by {}", summon_id, owner_id);
        if link_summon(&mut self.inner.write(), summon_id, owner_id) {
            self.damage_generation.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn append_summon(&self, summoner: i32, summon: i32) {
        let mut inner = self.inner.write();

        // Guards from Kotlin
        if inner.nickname_storage.contains_key(&summon) { return; }
        if inner.known_player_ids.contains(&summon) { return; }
        if inner.hostile_target_ids.contains(&summon) { return; }
        if inner.summon_storage.contains_key(&summoner) { return; }
        if inner.mob_storage.contains_key(&summoner) && !inner.summon_storage.contains_key(&summoner) { return; }

        // Job compatibility check
        let summon_job = inner.actor_jobs.get(&summon).copied();
        let owner_job = inner.actor_jobs.get(&summoner).copied();
        if let (Some(sj), Some(oj)) = (summon_job, owner_job) {
            if sj != oj { return; }
        }

        tracing::debug!("Summon linked: {} owned by {}", summon, summoner);
        inner.summon_storage.insert(summon, summoner);
    }

    /// Bind a nickname from a LOWER-CONFIDENCE source (fuzzy actor-name rules,
    /// loot attribution, nickname scan). Gated so it can't corrupt naming:
    ///  1. It may only name an id that is already a real entity — seen in combat,
    ///     a known player, spawn-authoritative, a summon, or already named. This
    ///     rejects names being bound to counter/terminator-derived junk ids (e.g.
    ///     the sequence counter in a `0E 00 36 <counter>` record), which would
    ///     otherwise evict a correct spawn name via the name-eviction rule.
    ///  2. It may not steal a name that an authoritative source already bound to a
    ///     different id.
    pub fn append_nickname(&self, uid: i32, nickname: &str) {
        let mut inner = self.inner.write();
        if !fuzzy_bind_allowed(&inner, uid, nickname) {
            return;
        }
        append_nickname_inner(&mut inner, uid, nickname);
        rebind_roster_after_naming(&mut inner, nickname);
    }

    /// Bind a nickname from an AUTHORITATIVE source (a masked identity record, a
    /// 45/44 36 player spawn, or the account char-list). Not gated — the id↔name
    /// pairing is stated by the protocol — and marks the id so fuzzy parsers
    /// can't later steal the name. A stale/junk prior binding of this name is
    /// evicted, reclaiming the name to the real id.
    ///
    /// Applied with `force`, so the length/script heuristics that protect against
    /// bad fuzzy scan results cannot reject a real name. Those heuristics cost a
    /// live capture its Ranger: a fuzzy parser had bound the LEGION name
    /// "BaroqueWorks" to that player, and the "don't replace a longer name with a
    /// short ASCII one" rule then refused their actual name, "M7".
    pub fn append_nickname_authoritative(&self, uid: i32, nickname: &str) {
        let mut inner = self.inner.write();
        inner.authoritative_name_ids.insert(uid);
        append_nickname_inner_with_force(&mut inner, uid, nickname, true);
        rebind_roster_after_naming(&mut inner, nickname);
    }

    pub fn set_permanent_nickname(&self, uid: i32, nickname: &str) {
        let mut inner = self.inner.write();
        inner.permanent_nicknames.insert(uid, nickname.to_string());
        // User explicitly set this in settings: authoritative, and force-apply to
        // bypass length/CJK heuristics that protect against bad packet scan results.
        inner.authoritative_name_ids.insert(uid);
        append_nickname_inner_with_force(&mut inner, uid, nickname, true);
    }

    pub fn cache_pending_nickname(&self, uid: i32, nickname: &str) {
        let mut inner = self.inner.write();
        if inner.nickname_storage.contains_key(&uid) { return; }
        inner.pending_nicknames.insert(uid, nickname.to_string());
    }

    pub fn has_nickname(&self, uid: i32) -> bool {
        self.inner.read().nickname_storage.contains_key(&uid)
    }

    pub fn get_nickname(&self, uid: i32) -> Option<String> {
        self.inner.read().nickname_storage.get(&uid).cloned()
    }

    /// Reverse lookup: find entity ID by nickname (for summon owner resolution).
    pub fn find_id_by_nickname(&self, name: &str) -> Option<i32> {
        let inner = self.inner.read();
        for (&id, nick) in &inner.nickname_storage {
            if nick == name {
                return Some(id);
            }
        }
        None
    }

    pub fn actor_appears_in_combat(&self, actor_id: i32) -> bool {
        let inner = self.inner.read();
        // Check if actor appears as an attacker in any target
        for target_data in inner.target_combat.values() {
            if target_data.actors.contains_key(&actor_id) {
                return true;
            }
        }
        // Check if actor is a target
        if inner.target_combat.contains_key(&actor_id) {
            return true;
        }
        inner.summon_storage.contains_key(&actor_id)
    }

    pub fn get_nicknames(&self) -> HashMap<i32, String> {
        self.inner.read().nickname_storage.clone()
    }

    pub fn get_summon_data(&self) -> HashMap<i32, i32> {
        self.inner.read().summon_storage.clone()
    }

    pub fn get_known_player_ids(&self) -> HashSet<i32> {
        self.inner.read().known_player_ids.clone()
    }

    pub fn is_known_player(&self, id: i32) -> bool {
        self.inner.read().known_player_ids.contains(&id)
    }

    pub fn get_mob_hp_data(&self) -> HashMap<i32, i64> {
        self.inner.read().mob_hp_data.clone()
    }

    pub fn get_mob_hp(&self, id: i32) -> Option<i64> {
        self.inner.read().mob_hp_data.get(&id).copied()
    }

    /// Record a live current-HP reading for an entity (from the `8D ... 02 01 00`
    /// feed). Also seeds/raises the entity's MAX HP from the observed peak, so a
    /// boss whose spawn packet was missed still gets a usable denominator (current
    /// HP never exceeds max in-game, so taking the max never overstates it).
    pub fn set_mob_current_hp(&self, id: i32, hp: i64) {
        if hp < 0 {
            return;
        }
        let mut inner = self.inner.write();
        inner.mob_current_hp.insert(id, hp);
        if hp == 1 {
            inner.hp_floored_ids.insert(id);
        } else if hp > 1
            && inner.hp_floored_ids.contains(&id)
            && !inner.dead_entity_ids.contains(&id)
        {
            // Under a Train time limit, a dummy known only now (by its HP)
            // starts clean: what came before is other players' and uncounted.
            if inner.hp_reset_dummy_ids.insert(id) && train_limit_active(&inner) {
                if inner.train_started_at.is_none() {
                    inner.target_combat.remove(&id);
                    inner.held_dot_ticks.retain(|&(target, _), _| target != id);
                } else {
                    // Your timed fight is under way: only the others' hits go.
                    let me = inner.local_player_id.and_then(|v| i32::try_from(v).ok());
                    let summons = inner.summon_storage.clone();
                    if let Some(t) = inner.target_combat.get_mut(&id) {
                        let others: Vec<i32> = t
                            .actors
                            .keys()
                            .copied()
                            .filter(|&a| me != Some(summon_resolver::resolve(a, &summons)))
                            .collect();
                        for a in others {
                            if let Some(data) = t.actors.remove(&a) {
                                t.total_damage -= data.total_damage;
                            }
                        }
                    }
                    inner
                        .held_dot_ticks
                        .retain(|&(target, actor), _| target != id || me == Some(summon_resolver::resolve(actor, &summons)));
                }
            }
        }
        let max = inner.mob_hp_data.entry(id).or_insert(0);
        if hp > *max {
            *max = hp;
        }
        // A field boss in the open world whose max HP is known from its spawn:
        // its HP now, for the sender's next pass (online builds only, as kills).
        #[cfg(feature = "online")]
        if let Some(max) = inner.mob_hp_data.get(&id).copied()
            && inner.current_dungeon_id <= 0
            && max > 0
            && inner.spawn_hp_ids.contains(&id)
        {
            if let Some(&code) = inner.mob_storage.get(&id) {
                if crate::capture::field_bosses::is_reported(code) {
                    let pct = ((hp as i64 * 100) / max as i64).clamp(0, 100) as u8;
                    let changed = match inner.boss_hp_now.get(&id) {
                        Some(&(_, before, at)) if before == pct => at,
                        _ => now_ms(),
                    };
                    inner.boss_hp_now.insert(id, (code, pct, changed));
                }
            }
        }
    }

    /// Whether `id` behaved as a training dummy does: its HP stopped at 1 and
    /// came back up, without it dying. Only for an entity whose NPC code is
    /// unknown is this the answer; one whose spawn was seen goes by the table.
    pub fn is_hp_reset_dummy(&self, id: i32) -> bool {
        self.inner.read().hp_reset_dummy_ids.contains(&id)
    }

    pub fn get_mob_current_hp(&self, id: i32) -> Option<i64> {
        self.inner.read().mob_current_hp.get(&id).copied()
    }

    /// Record a heal tick done by `actor_id` with `skill_code` (is_hot marks a HoT).
    /// Keyed by the healer so "healing done" can be shown per player. Self-heals count.
    pub fn append_heal(&self, actor_id: i32, skill_code: i32, amount: i64, is_hot: bool, timestamp: i64) {
        self.append_heal_on(actor_id, 0, skill_code, amount, is_hot, timestamp);
    }

    /// `append_heal` with whom it healed (`target_id`, 0 unknown): another's
    /// heal on you shows on Floating Numbers' incoming side.
    pub fn append_heal_on(&self, actor_id: i32, target_id: i32, skill_code: i32, amount: i64, is_hot: bool, timestamp: i64) {
        if amount <= 0 || !self.is_plausible_entity_id(actor_id) {
            return;
        }
        let mut inner = self.inner.write();
        self.capture_own_heal(&inner, actor_id, target_id, skill_code, amount, is_hot, timestamp);
        let e = inner
            .heal_storage
            .entry(actor_id)
            .or_default()
            .entry((skill_code, is_hot))
            .or_default();
        e.total_heal += amount;
        e.tick_count += 1;
        e.ticks.push((timestamp, amount));
        drop(inner);
        self.damage_generation.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get_heal_snapshot(&self) -> HashMap<i32, HashMap<(i32, bool), HealSkillData>> {
        let inner = self.inner.read();
        inner
            .heal_storage
            .iter()
            .filter(|(id, _)| !is_mob(&inner, **id))
            .map(|(&id, skills)| (id, skills.clone()))
            .collect()
    }

    /// Per-actor heal totals within a fight window. Iterates ticks without
    /// cloning the vectors — much cheaper than `get_heal_snapshot`.
    ///
    /// Passive HP regen ("Restore HP", 1900001) is left out: everyone gets it,
    /// and it would inflate every player's HPS. It is still stored, as
    /// Details shows it on its own.
    pub fn get_heal_totals_in_window(&self, from_ms: i64, to_ms: i64) -> HashMap<i32, i64> {
        let inner = self.inner.read();
        let mut totals: HashMap<i32, i64> = HashMap::new();
        for (&actor_id, skills) in &inner.heal_storage {
            if is_mob(&inner, actor_id) {
                continue;
            }
            let mut actor_total: i64 = 0;
            for (&(code, _), skill_data) in skills {
                if code == PASSIVE_REGEN_SKILL {
                    continue;
                }
                for &(ts, amount) in &skill_data.ticks {
                    if ts >= from_ms && ts <= to_ms {
                        actor_total += amount;
                    }
                }
            }
            if actor_total > 0 {
                totals.insert(actor_id, actor_total);
            }
        }
        totals
    }

    /// The NPC code entity `id` spawned as, if it is a known mob.
    pub fn mob_code(&self, id: i32) -> Option<i32> {
        self.inner.read().mob_storage.get(&id).copied()
    }

    /// Whether `id` is a monster, a boss or an add: its spawn named an NPC,
    /// or it has HP readings and is neither a known player nor a summon, and
    /// it has never used a class's skill. That last test is what tells the
    /// players whose names the meter missed (in view before it started: 580
    /// of them in a capture begun mid-Abyss, 2026-12-14, a third of the casts
    /// left after the other tests) and summons spawned like NPCs
    /// (Elementalists' spirits) from monsters, whose skills are no class's.
    /// For the plugin decoders' `"npc"` filter, on every frame.
    pub fn is_monster(&self, id: i32) -> bool {
        let inner = self.inner.read();
        !inner.actor_jobs.contains_key(&id)
            && !inner.known_player_ids.contains(&id)
            && !inner.summon_storage.contains_key(&id)
            && (inner.mob_storage.contains_key(&id) || inner.mob_hp_data.contains_key(&id))
    }

    /// A whole `02 38` as `capture::skill_cast` reads it, at `at_ms`: the
    /// latest RECENT_CASTS are kept (`recent_casts`).
    pub fn keep_cast(&self, at_ms: i64, cast: crate::capture::skill_cast::SkillCast) {
        // One of yours with its charges: how many are left and when the next
        // is back, as the game counts them (`skill_cast`'s charge fields).
        if cast.extras & 0x0C != 0 && self.local_player_id() == Some(i64::from(cast.caster)) {
            let mut log = self.own_charges.lock();
            log.seq += 1;
            let seq = log.seq;
            if log.events.len() == 256 {
                log.events.pop_front();
            }
            log.events.push_back(OwnCharge {
                seq,
                at: at_ms,
                skill: cast.skill,
                charges: cast.charge_level.unwrap_or(0),
                next_ms: cast.charge_ms.unwrap_or(0),
            });
            drop(log);
            // At once, as blocks and evades are.
            crate::capture::frame_tap::wake();
        }
        let mut casts = self.recent_casts.lock();
        if casts.len() == RECENT_CASTS {
            casts.pop_front();
        }
        casts.push_back((at_ms, cast));
    }

    /// The kept casts, oldest first, with when (ms).
    pub fn recent_casts(&self) -> Vec<(i64, crate::capture::skill_cast::SkillCast)> {
        self.recent_casts.lock().iter().cloned().collect()
    }

    /// A skill `caster` used (`02 38`): a class's skill names its class,
    /// as a hit with it does. Kept as the first class seen, like a hit's.
    /// Thousands of casts a second in a crowd: the write lock is taken only
    /// for an actor not classed yet, the rest only read.
    pub fn note_cast(&self, caster: i32, skill: i32) {
        if JobClass::convert_from_skill(skill).is_none() {
            return;
        }
        {
            let inner = self.inner.read();
            if is_summon_entity(&inner, caster) {
                if inner.actor_jobs.contains_key(&caster) {
                    return;
                }
            } else if inner.class_votes.get(&caster).is_some_and(|v| !v.counts(skill)) {
                return;
            }
        }
        let mut inner = self.inner.write();
        match vote_class(&mut inner, caster, skill) {
            Some(Some(job)) => {
                inner.actor_jobs.insert(caster, job);
            }
            Some(None) => {}
            None => {
                if let Some(job) = JobClass::convert_from_skill(skill) {
                    inner.actor_jobs.entry(caster).or_insert(job);
                }
            }
        }
    }

    /// Whether `id` is you or a member of your party (by the roster's
    /// names). For the plugin decoders' `"party"` filter: a mark on a
    /// teammate still reaches Boss Telegraph, the crowd's buffs don't.
    pub fn is_party_or_self(&self, id: i32) -> bool {
        let inner = self.inner.read();
        inner.local_player_id == Some(id as i64) || in_party(&inner, id)
    }

    pub fn get_mob_data(&self) -> HashMap<i32, i32> {
        self.inner.read().mob_storage.clone()
    }

    /// In the open world, forget the targets not hit for `idle_ms` (counted
    /// back from the latest hit) that `keep` does not want: nothing clears
    /// them there, and an Abyss evening collected thousands, every tick and
    /// save copying them all (Hirai, SV46X3, 2026-12). The current target
    /// stays. An instance is left alone: its zone change clears it. Returns
    /// how many went.
    pub fn forget_stale_targets(&self, idle_ms: i64, keep: impl Fn(i32) -> bool) -> usize {
        let mut inner = self.inner.write();
        if inner.current_dungeon_id != 0 {
            return 0;
        }
        let Some(latest) = inner.target_combat.values().map(|td| td.last_damage_time).max() else { return 0 };
        let current = inner.current_target;
        let before = inner.target_combat.len();
        inner.target_combat.retain(|&tid, td| {
            tid == current || td.last_damage_time >= latest - idle_ms || keep(tid)
        });
        before - inner.target_combat.len()
    }

    pub fn set_current_target(&self, target: i32) {
        self.inner.write().current_target = target;
    }

    pub fn current_target(&self) -> i32 {
        self.inner.read().current_target
    }

    /// The boss the meter's combat display is on (`current_target`), for
    /// plugins with `events:encounter-boss`: `None` when that is no boss, a
    /// training dummy, or dead. It only reads.
    pub fn encounter_boss_state(&self) -> Option<EncounterBossState> {
        let (entity_id, track, max_hp, current_hp) = {
            let inner = self.inner.read();
            let entity_id = inner.current_target;
            let track = *inner.encounter_bosses.get(&entity_id)?;
            if track.dead
                || inner.training_dummy_ids.contains(&entity_id)
                || inner.mob_storage.get(&entity_id) != Some(&track.npc_code)
            {
                return None;
            }
            let max_hp = track.max_hp.filter(|m| m.1 == inner.encounter_generation).map(|m| m.0);
            (entity_id, track, max_hp, inner.mob_current_hp.get(&entity_id).copied())
        };
        let hp_percent = current_hp
            .zip(max_hp)
            .filter(|&(hp, max)| max > 0 && hp <= max)
            .map(|(hp, max)| hp as f64 * 100.0 / max as f64);
        let gauge = self.stagger.lock().encounter_gauge(entity_id);
        Some(EncounterBossState {
            encounter_id: track.encounter_id,
            entity_id,
            npc_code: track.npc_code,
            current_hp,
            max_hp,
            hp_percent,
            stagger_percent: gauge.and_then(|(max, rest, _, _)| stagger_percent(max, rest)),
            stagger_broken: gauge.map(|g| g.2),
            stagger_locked: gauge.map(|g| g.3),
        })
    }

    /// Get a snapshot of all target combat aggregates.
    /// This is cheap: clones a small map of aggregates, not raw packets.
    pub fn get_combat_snapshot(&self) -> HashMap<i32, TargetCombatData> {
        self.inner.read().target_combat.clone()
    }

    /// Full details need this target's timeline, never other targets' hits.
    pub fn get_target_snapshot(&self, target_id: i32) -> Option<TargetCombatData> {
        self.inner.read().target_combat.get(&target_id).cloned()
    }

    /// Like `get_combat_snapshot` but without per-skill `hit_timestamps`.
    /// `hit_timestamps` grows unbounded over a fight and is only needed by
    /// `get_target_details`. The 500ms hot paths (`get_dps`,
    /// `get_details_context`, boss auto-save) never read it, so this keeps
    /// their per-tick clone cost flat over fight duration instead of growing
    /// linearly — the root cause of the long-fight FPS drops.
    /// Every target, its actors' totals without their skills (see
    /// `TargetCombatData::clone_summary`).
    pub fn get_combat_summary(&self) -> HashMap<i32, TargetCombatData> {
        self.inner.read().target_combat.iter()
            .map(|(&tid, td)| (tid, td.clone_summary()))
            .collect()
    }

    /// These targets as `get_combat_snapshot_light` has them, skills and all.
    pub fn get_combat_light_for<'a>(&self, ids: impl IntoIterator<Item = &'a i32>) -> HashMap<i32, TargetCombatData> {
        let inner = self.inner.read();
        ids.into_iter()
            .filter_map(|tid| inner.target_combat.get(tid).map(|td| (*tid, td.clone_light())))
            .collect()
    }

    pub fn get_combat_snapshot_light(&self) -> HashMap<i32, TargetCombatData> {
        self.inner.read().target_combat.iter()
            .map(|(&tid, td)| (tid, td.clone_light()))
            .collect()
    }

    /// Hover needs one target's aggregates, never the per-hit timeline or
    /// unrelated targets. Release the capture lock before resolving actors.
    pub fn get_target_snapshot_light(&self, target_id: i32) -> Option<TargetCombatData> {
        self.inner.read().target_combat.get(&target_id).map(TargetCombatData::clone_light)
    }

    /// Clear combat. Who owns which summon is kept: a summon is linked when it
    /// spawns or sends its owner a link record, and one that did that before the
    /// reset would otherwise stay unlinked for good. Ids that are reused get
    /// their links dropped by the new spawn (see `note_summon_spawn`).
    pub fn flush(&self) {
        self.stagger.lock().forget_pending();
        let mut inner = self.inner.write();
        inner.encounter_generation += 1;
        inner.target_combat.clear();
        inner.last_target.clear();
        inner.held_dot_ticks.clear();
        inner.actor_jobs.clear();
        inner.class_votes.clear();
        inner.known_player_ids.clear();
        inner.actor_power_scalars.clear();
        inner.hostile_target_ids.clear();
        inner.dead_entity_ids.clear();
        inner.has_boss_in_segment = false;
        inner.mob_hp_data.clear();
        inner.mob_current_hp.clear();
        inner.hp_floored_ids.clear();
        inner.heal_storage.clear();
        inner.current_target = 0;
    }

    /// Clear only the per-segment combat/damage aggregates, preserving player
    /// identity: nicknames, known-player ids, summon ownership, and job classes.
    /// Used on a zone-change / in-instance-teleport reset so the meter starts on
    /// clean numbers without dropping who your party and you are.
    pub fn flush_combat_only(&self) {
        self.stagger.lock().forget_pending();
        let mut inner = self.inner.write();
        inner.encounter_generation += 1;
        inner.target_combat.clear();
        inner.last_target.clear();
        inner.held_dot_ticks.clear();
        inner.hostile_target_ids.clear();
        inner.dead_entity_ids.clear();
        inner.has_boss_in_segment = false;
        inner.mob_hp_data.clear();
        inner.mob_current_hp.clear();
        inner.hp_floored_ids.clear();
        inner.hp_reset_dummy_ids.clear();
        inner.heal_storage.clear();
        inner.current_target = 0;
    }

    /// Drop every summon link, for a capture from another session (a replay),
    /// whose entity ids mean something else.
    pub fn forget_summon_links(&self) {
        // The buffs those ids had on are as foreign as the links, and so
        // are their stagger gauges.
        self.forget_abnormals();
        self.stagger.lock().clear();
        let mut inner = self.inner.write();
        inner.summon_storage.clear();
        inner.confirmed_summon_ids.clear();
        inner.summon_spawn_ids.clear();
        inner.despawned_summon_ids.clear();
    }

    /// What the reset button and hotkey do to names: forget the ones only a
    /// loose scan guessed, keep the ones the game stated.
    ///
    /// The game names a player once, in the spawn (`44/45 36`) sent when they
    /// come into view, and you in the self record (`33 36`) on a zone load.
    /// Nothing repeats them while everyone stays put, so a reset that cleared
    /// every name left the party, the players around and the local player as
    /// `#id` rows until the next zone load. Replayed with three resets in
    /// town, a player's two-hour capture (2026-10-07, EU) went from 23 ticks
    /// of Boss mode with such a row to 2,326, her own row among them, and a
    /// nameless row of yours was not marked as yours, so it could fall off
    /// the bottom of the meter. A wrong name from a loose scan is still
    /// dropped here, which is what the reset is for.
    pub fn forget_guessed_nicknames(&self) {
        let mut inner = self.inner.write();
        let local = inner.local_player_id.map(|id| id as i32);
        let local_name = inner.local_character_name.clone();
        let Inner { nickname_storage, authoritative_name_ids, .. } = &mut *inner;
        nickname_storage.retain(|id, name| {
            authoritative_name_ids.contains(id)
                || (Some(*id) == local && local_name.as_deref().map(str::trim) == Some(name.trim()))
        });
        inner.pending_nicknames.clear();
        let permanent: Vec<(i32, String)> = inner.permanent_nicknames.iter().map(|(&k, v)| (k, v.clone())).collect();
        for (uid, nick) in permanent {
            inner.nickname_storage.insert(uid, nick);
        }
        inner.names_generation += 1;
    }

    /// Changes when someone joins or leaves the party, or it ends: the meter
    /// then drops the rows it kept from the last fight, which name the old
    /// party. Not with every roster; the game resends it on each map load.
    pub fn party_generation(&self) -> u64 {
        self.inner.read().party_generation
    }

    /// Counts of map loads: every one, and those entering or leaving an
    /// instance (a dungeon, entered again with "go again" too; anything but
    /// the open world to the open world). The meter clears the last fight
    /// off the screen on one, as its setting says.
    pub fn zone_generations(&self) -> (u64, u64) {
        let inner = self.inner.read();
        (inner.zone_generation, inner.instance_generation)
    }

    /// Changes whenever a name is bound, replaced or dropped, and with each
    /// party roster (the meter's rows for members who haven't fought).
    pub fn names_generation(&self) -> u64 {
        self.inner.read().names_generation
    }

    pub fn reset_nicknames(&self) {
        let mut inner = self.inner.write();
        inner.names_generation += 1;
        inner.nickname_storage.clear();
        inner.pending_nicknames.clear();
        inner.authoritative_name_ids.clear();
        let permanent: Vec<(i32, String)> = inner.permanent_nicknames.iter().map(|(&k, v)| (k, v.clone())).collect();
        for (uid, nick) in permanent {
            inner.nickname_storage.insert(uid, nick);
        }
    }
}

/// Gate for lower-confidence nickname bindings (see `append_nickname`).
fn fuzzy_bind_allowed(inner: &Inner, uid: i32, nickname: &str) -> bool {
    // (1) The id must already be a real entity. A counter/terminator-derived
    // junk id (e.g. `0E 00 36 <counter>`) never appears in combat, is never a
    // known player/summon, was never spawned, and has no name yet — so it is
    // rejected here, and can no longer evict a correct spawn name.
    let is_real_entity = inner.nickname_storage.contains_key(&uid)
        || inner.known_player_ids.contains(&uid)
        || inner.authoritative_name_ids.contains(&uid)
        || inner.summon_storage.contains_key(&uid)
        || inner.target_combat.contains_key(&uid)
        || inner
            .target_combat
            .values()
            .any(|t| t.actors.contains_key(&uid));
    if !is_real_entity {
        return false;
    }
    // (2) Don't let a fuzzy source steal a name an authoritative source already
    // bound to a different id.
    for (&id, name) in &inner.nickname_storage {
        if id != uid && name == nickname && inner.authoritative_name_ids.contains(&id) {
            return false;
        }
    }
    // (3) Don't let a fuzzy source rename an id the protocol already named. The
    // spawn packets carry the owner's LEGION name a few fields past their
    // character name, and the loose scanners happily bind that to the player —
    // which is how a live capture ended up showing a legion ("BaroqueWorks")
    // where a Ranger's name should have been.
    if inner.authoritative_name_ids.contains(&uid)
        && inner.nickname_storage.get(&uid).is_some_and(|n| n != nickname)
    {
        return false;
    }
    true
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|ch| {
        let cp = ch as u32;
        (0x4E00..=0x9FFF).contains(&cp) || (0xAC00..=0xD7AF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp) || (0x20000..=0x2A6DF).contains(&cp)
        || (0x1100..=0x11FF).contains(&cp)
    })
}

/// Whether the Train time limit's time is up at `now`.
fn train_time_up(inner: &Inner, now: i64) -> bool {
    train_limit_active(inner) && inner.train_started_at.is_some_and(|at| now > at + inner.train_limit_ms)
}

/// Forget what the training dummies hold, for a Train fight to start clean.
fn clear_dummy_fights(inner: &mut Inner) {
    let dummies: Vec<i32> = inner.training_dummy_ids.iter().chain(&inner.hp_reset_dummy_ids).copied().collect();
    for id in dummies {
        inner.target_combat.remove(&id);
        inner.held_dot_ticks.retain(|&(target, _), _| target != id);
    }
}

/// A Train time limit is set and the meter is in Train mode.
fn train_limit_active(inner: &Inner) -> bool {
    inner.train_limit_ms > 0 && inner.train_mode
}

/// The Train time limit has run out: the dummy fight is the limit long, on
/// every dummy in it. Its time ends there, not at the last hit before it, and
/// starts at the player's first hit on any of them (one first hit later, its
/// own fight read 0:27 of 0:30).
fn end_train_fight(inner: &mut Inner) {
    inner.train_limit_hit = true;
    let Some(at) = inner.train_started_at else { return };
    let end = at + inner.train_limit_ms;
    let dummies: Vec<i32> = inner.training_dummy_ids.iter().chain(&inner.hp_reset_dummy_ids).copied().collect();
    for id in dummies {
        if let Some(t) = inner.target_combat.get_mut(&id) {
            if t.first_damage_time <= end {
                t.first_damage_time = at;
                t.last_damage_time = t.last_damage_time.max(end);
            }
        }
    }
}

/// Distinct class skills after which a player's class is settled.
const CLASS_DECIDED_AFTER: usize = 8;

/// A player's class, by the class most of their distinct skills belong to.
/// It was the class of their first class skill, and a party effect filed
/// under whoever it hits for (Predation, Earth's Blessing) decided it when
/// it came first: a Cleric opening with the Gladiator's Predation was a
/// Gladiator, and in a party with one Gladiator the instance rule then
/// folded the real Gladiator's row into hers (2026-12-13). One borrowed
/// skill can't outvote a rotation. Skills count by family (code / 10,000),
/// so a skill's variants are one; after `CLASS_DECIDED_AFTER` of them the
/// class is settled and nothing more is counted.
#[derive(Debug, Default)]
struct ClassVotes {
    families: HashSet<i32>,
    by_class: HashMap<JobClass, u16>,
    leader: Option<JobClass>,
    settled: bool,
}

impl ClassVotes {
    /// Whether `skill` would still change anything.
    fn counts(&self, skill: i32) -> bool {
        !self.settled && !self.families.contains(&(skill / 10_000))
    }

    /// Count `skill`; the class now. The leader changes only when another
    /// class has strictly more skills, so a tie keeps the first.
    fn vote(&mut self, skill: i32) -> Option<JobClass> {
        if !self.counts(skill) {
            return self.leader;
        }
        let Some(job) = JobClass::convert_from_skill(skill) else { return self.leader };
        self.families.insert(skill / 10_000);
        let n = {
            let c = self.by_class.entry(job).or_default();
            *c += 1;
            *c
        };
        match self.leader {
            Some(leader) if leader != job => {
                if n > self.by_class.get(&leader).copied().unwrap_or(0) {
                    self.leader = Some(job);
                }
            }
            Some(_) => {}
            None => self.leader = Some(job),
        }
        if self.families.len() >= CLASS_DECIDED_AFTER {
            self.settled = true;
            self.families = HashSet::new();
        }
        self.leader
    }
}

/// A summon by anything the meter knows of it: its class is its first
/// skill's, as before (`vote_class`).
fn is_summon_entity(inner: &Inner, id: i32) -> bool {
    inner.summon_storage.contains_key(&id)
        || inner.confirmed_summon_ids.contains(&id)
        || inner.summon_spawn_ids.contains(&id)
}

/// Count `skill` for `actor`'s class (`ClassVotes`): `Some(class so far)`,
/// or `None` for a summon, whose class stays its first skill's.
fn vote_class(inner: &mut Inner, actor: i32, skill: i32) -> Option<Option<JobClass>> {
    if is_summon_entity(inner, actor) {
        return None;
    }
    Some(inner.class_votes.entry(actor).or_default().vote(skill))
}

/// `actor` is `job`, settled: no skill it uses changes that (`ClassVotes`).
fn settle_class(inner: &mut Inner, actor: i32, job: JobClass) {
    inner.class_votes.insert(actor, ClassVotes { leader: Some(job), settled: true, ..Default::default() });
    inner.actor_jobs.insert(actor, job);
}

/// Count one damage record into its target's and actor's aggregates.
fn apply_damage(inner: &mut Inner, pdp: &ParsedDamagePacket) {
    let skill_code = pdp.skill_code();
    let actor_id = pdp.actor_id();
    let target_id = pdp.target_id();
    let timestamp = pdp.timestamp();
    let packet_id = pdp.id();
    let voted = vote_class(inner, actor_id, skill_code);

    // Get or create target combat data
    let target_data = inner.target_combat.entry(target_id).or_insert_with(|| {
        TargetCombatData::new(target_id, timestamp)
    });

    // Idle reset check (30s gap)
    if target_data.last_damage_time > 0
        && timestamp - target_data.last_damage_time > IDLE_RESET_MS
    {
        tracing::info!("Idle reset: target {} — gap {}ms", target_id,
            timestamp - target_data.last_damage_time);
        *target_data = TargetCombatData::new(target_id, timestamp);
    }

    // Update target timing
    if timestamp < target_data.first_damage_time {
        target_data.first_damage_time = timestamp;
    }
    if timestamp > target_data.last_damage_time {
        target_data.last_damage_time = timestamp;
    }
    let total_dmg = pdp.total_damage();
    target_data.total_damage += total_dmg as i64;
    target_data.last_packet_id = packet_id;

    // Update actor data within target
    let actor_data = target_data.actors.entry(actor_id).or_insert_with(ActorCombatData::new);
    match inner.last_target.get(&actor_id) {
        Some(&(at, tid)) if at > timestamp || (at == timestamp && tid <= target_id) => {}
        _ => {
            inner.last_target.insert(actor_id, (timestamp, target_id));
        }
    }
    actor_data.total_damage += total_dmg as i64;
    if timestamp > actor_data.last_damage_time {
        actor_data.last_damage_time = timestamp;
    }
    match voted {
        Some(Some(job)) => actor_data.job = Some(job),
        Some(None) => {}
        None => {
            if actor_data.job.is_none() {
                actor_data.job = JobClass::convert_from_skill(skill_code);
            }
        }
    }

    // Update skill data
    let skill_key = (skill_code, pdp.is_dot());
    let skill_data = actor_data.skills.entry(skill_key).or_insert_with(|| {
        SkillCombatData::new(skill_code, pdp.is_dot())
    });
    skill_data.hit_count += 1;
    // saturating_add: per-skill totals are i32 and a long boss fight can
    // exceed i32::MAX — overflow panics in debug and wraps to negative in
    // release. Cap instead of crashing/wrapping.
    skill_data.total_damage = skill_data.total_damage.saturating_add(total_dmg);
    let hit_dmg = pdp.damage();
    if hit_dmg < skill_data.min_damage { skill_data.min_damage = hit_dmg; }
    if hit_dmg > skill_data.max_damage { skill_data.max_damage = hit_dmg; }
    if pdp.is_crit() { skill_data.crit_count += 1; }
    if pdp.specials().contains(&SpecialDamage::Back) { skill_data.back_count += 1; }
    if pdp.specials().contains(&SpecialDamage::Frontal) { skill_data.frontal_count += 1; }
    for special in pdp.specials() {
        match special {
            SpecialDamage::ShieldBlock => skill_data.shield_block_count += 1,
            SpecialDamage::Parry => skill_data.parry_count += 1,
            SpecialDamage::Perfect => skill_data.perfect_count += 1,
            SpecialDamage::Double => skill_data.double_count += 1,
            SpecialDamage::IronWall => skill_data.iron_wall_count += 1,
            SpecialDamage::Regeneration => skill_data.regeneration_count += 1,
            SpecialDamage::PerfectBlock => skill_data.perfect_block_count += 1,
            SpecialDamage::Back | SpecialDamage::Frontal | SpecialDamage::Critical => {}
        }
    }
    if pdp.multi_hit_count() > 0 {
        skill_data.multi_hit_count += 1;
        skill_data.multi_hit_damage = skill_data.multi_hit_damage.saturating_add(pdp.multi_hit_damage());
        skill_data.multi_hit_hits += pdp.multi_hit_count();
    }
    skill_data.heal_amount = skill_data.heal_amount.saturating_add(pdp.heal_amount());
    // Track regen (life-steal) on the actor aggregate
    if pdp.heal_amount() > 0 {
        actor_data.regen += pdp.heal_amount() as i64;
    }
    skill_data.hit_timestamps.push(timestamp);
    for (i, &flag) in pdp.spec_flags().iter().enumerate() {
        if flag { skill_data.spec_flags[i] = true; }
    }
}

/// Skill codes of the records a Spiritmaster's spirit sends its owner (about
/// once a second) and the owner sends its spirits. Damage-shaped `04 38`
/// records, but the amount is no damage, and the pair is the most reliable
/// owner link there is: across five captures (2026-10-04) 1,251 spirits were
/// linked this way and none to two owners in one lifetime. Seen: 16990002,
/// 16990003 and 16770000.
const SPIRIT_TO_OWNER: std::ops::RangeInclusive<i32> = 16_990_000..=16_999_999;
const OWNER_TO_SPIRIT: std::ops::RangeInclusive<i32> = 16_770_000..=16_779_999;

/// `(summon, owner)` if this record is a link record.
fn owner_link(skill_code: i32, actor_id: i32, target_id: i32) -> Option<(i32, i32)> {
    if SPIRIT_TO_OWNER.contains(&skill_code) {
        Some((actor_id, target_id))
    } else if OWNER_TO_SPIRIT.contains(&skill_code) {
        Some((target_id, actor_id))
    } else {
        None
    }
}

/// Link `summon` to `owner` as a confirmed summon. Returns whether anything
/// changed: the link records repeat every second.
fn link_summon(inner: &mut Inner, summon: i32, owner: i32) -> bool {
    if summon <= 0 || owner <= 0 || summon == owner {
        return false;
    }
    if inner.summon_storage.get(&summon) == Some(&owner) && inner.confirmed_summon_ids.contains(&summon) {
        return false;
    }
    // A link through the summon back to itself would hide both.
    if summon_resolver::resolve(owner, &inner.summon_storage) == summon {
        return false;
    }
    // Another owner means another entity under a reused id whose spawn went
    // unseen: what the old one did stays with its owner.
    if inner.summon_storage.get(&summon).is_some_and(|&old| old != owner) {
        forget_entity(inner, summon);
    }
    inner.confirmed_summon_ids.insert(summon);
    inner.known_player_ids.remove(&summon);
    inner.summon_storage.insert(summon, owner);
    purge_friendly_damage(inner, summon);
    true
}

/// A new entity under `id`: drop the old one's owner link and summon marks.
/// What a linked summon did moves onto its owner, where it was shown anyway,
/// so the new entity's owner does not inherit it.
/// A new boss spawn at `id`, for plugins (`Inner::encounter_bosses`).
fn new_encounter(inner: &mut Inner, id: i32, npc_code: i32, dead: bool) {
    inner.encounter_serial += 1;
    let encounter_id = inner.encounter_serial;
    inner.encounter_bosses.insert(id, EncounterTrack { encounter_id, npc_code, dead, max_hp: None });
}

fn forget_entity(inner: &mut Inner, id: i32) {
    inner.despawned_summon_ids.remove(&id);
    inner.confirmed_summon_ids.remove(&id);
    inner.summon_spawn_ids.remove(&id);
    inner.actor_jobs.remove(&id);
    inner.class_votes.remove(&id);
    inner.hostile_target_ids.remove(&id);
    let Some(owner) = inner.summon_storage.remove(&id) else { return };
    let owner = summon_resolver::resolve(owner, &inner.summon_storage);
    if owner <= 0 || owner == id {
        return;
    }
    for target in inner.target_combat.values_mut() {
        if let Some(data) = target.actors.remove(&id) {
            target.actors.entry(owner).or_insert_with(ActorCombatData::new).absorb(data);
        }
    }
    move_heals(inner, id, owner);
    let held: Vec<(i32, i32)> = inner.held_dot_ticks.keys().filter(|k| k.1 == id).copied().collect();
    for key in held {
        let mut ticks = inner.held_dot_ticks.remove(&key).unwrap_or_default();
        for t in &mut ticks {
            t.set_actor_id(owner);
        }
        inner.held_dot_ticks.entry((key.0, owner)).or_default().extend(ticks);
    }
}

/// The entry counts with Daily Duty (`DataStorage::content_counts`).
fn content_counts_of(inner: &Inner, now: i64) -> std::collections::BTreeMap<u32, [u32; 2]> {
    let mut counts = inner.content_counts.clone();
    if let Some((done, taken)) = daily_duty_of(inner, now) {
        counts.insert(DAILY_DUTY_ID, [done, taken]);
    }
    counts
}

/// Daily Duty at `now` (`DataStorage::daily_duty_at`).
fn daily_duty_of(inner: &Inner, now: i64) -> Option<(u32, u32)> {
    let board = inner.daily_duty.as_ref()?;
    if now >= board.reset_ms {
        return Some((0, 0));
    }
    let count = |f: fn(u8) -> bool| board.offers.iter().filter(|o| f(o.state)).count() as u32;
    Some((count(|s| s >= 4), count(|s| s != 1)))
}

/// The entry list at one moment (`DataStorage::entry_list`).
#[derive(Debug, Clone, Default)]
pub struct EntryList {
    pub owner: Option<String>,
    pub odyle_energy: Option<(u32, u32)>,
    pub counts: std::collections::BTreeMap<u32, [u32; 2]>,
    /// `(bought, next reset)` by item id (`DataStorage::shop_limits_at`).
    pub shop_limits: std::collections::BTreeMap<u32, (u32, Option<i64>)>,
    pub crafts: std::collections::BTreeMap<u32, u32>,
    /// As `DataStorage::kinah_today_at` and `abyss_points_at`.
    pub kinah_today: Option<u64>,
    pub abyss_points: Option<(u64, u64)>,
    /// `(time, seen at unix ms)` by id.
    pub times: std::collections::BTreeMap<u32, (u64, i64)>,
    /// The time items added (ms) by id, where any.
    pub added: std::collections::BTreeMap<u32, u64>,
    /// The bag's and personal warehouse's stacks, once a login's list came.
    pub inventory: Option<Vec<crate::capture::inventory::Stack>>,
}

/// The shop's limits at `now` (`DataStorage::shop_limits_at`).
fn shop_limits_of(inner: &Inner, now: i64) -> std::collections::BTreeMap<u32, (u32, Option<i64>)> {
    inner
        .shop_limits
        .iter()
        .map(|(&id, &(bought, reset_ms))| (id, if now >= reset_ms { (0, None) } else { (bought, Some(reset_ms)) }))
        .collect()
}

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const WEEK_MS: i64 = 7 * DAY_MS;
/// Your entity id, when the game stated it: a self record, the `4A 36`
/// records or the login record. Not one the UI sent back, which after a
/// restart can be the last session's.
fn game_local_id(inner: &Inner) -> Option<i64> {
    (inner.local_identity_from_game || inner.loot_identity.local_from_stats)
        .then_some(inner.local_player_id)
        .flatten()
}

/// You are `entity_id`, by the game's word but without a name: the `4A 36`
/// records or the login record (`DataStorage::note_self_stats`,
/// `note_login_record`).
fn bind_unnamed_self(inner: &mut Inner, entity_id: i32) {
    inner.loot_identity.stats_streak = None;
    // Moved off another entity: a switch, whoever named the last one. A name
    // from Settings stayed on before (#213: after a meter restart, the next
    // character's gear score and stats went on the last one's sheet). A
    // meter's first id keeps it: then it is most likely the one playing.
    if inner.local_player_id.is_some() {
        inner.local_character_name = None;
        inner.name_awaits_game = true;
    }
    inner.local_player_id = Some(entity_id as i64);
    inner.loot_identity.local_from_scope = true;
    inner.loot_identity.local_from_stats = true;
    inner.loot_identity.applied = false;
    if inner.local_identity_from_game {
        // What the game said is about an entity no longer you; the UI's
        // name may come back, but only as a name, not on this id.
        inner.local_identity_from_game = false;
        inner.local_character_name = None;
    }
}

/// How long the Abyss Points the game sent wait for a self record before
/// they count as the current character's.
const ABYSS_POINTS_HOLD_MS: i64 = 3_000;
/// How soon after a login's Abyss Points its combat power comes: the same
/// millisecond in every login of 2026-12-01's log; a change later than this
/// is a recalculation.
const LOGIN_POWER_MS: i64 = 500;
/// How soon after a login's start (`63 E2`) its combat power comes: in the
/// first packets of the login (#213), well inside this.
const LOGIN_START_POWER_MS: i64 = 3_000;
/// How long a login's combat power waits for the self record (4.2 s after it
/// in that log, up to 8 s elsewhere) before it is taken as the character
/// already named.
const LOGIN_POWER_CLAIM_MS: i64 = 15_000;
/// The daily reset, 07:00 UTC, and the weekly, Wednesday 07:00 UTC (the
/// Daily Duty board's, the Supply Requests', the shop's weekly limits'), as
/// offsets from the epoch (a Thursday).
const DAILY_RESET_MS: i64 = 7 * 60 * 60 * 1000;
const WEEKLY_RESET_MS: i64 = 6 * DAY_MS + DAILY_RESET_MS;

/// The last reset at or before `now`, of a reset every `period` from
/// `offset` (all unix ms).
fn last_reset(now: i64, period: i64, offset: i64) -> i64 {
    (now - offset).div_euclid(period) * period + offset
}

/// Kinah gained today at `now` (`DataStorage::kinah_today_at`).
fn kinah_today_of(inner: &Inner, now: i64) -> Option<u64> {
    let (kinah, at) = inner.kinah_today?;
    Some(if last_reset(now, DAY_MS, DAILY_RESET_MS) > at { 0 } else { kinah })
}

/// The week's Abyss Points at `now` (`DataStorage::abyss_points_at`).
fn abyss_points_of(inner: &Inner, now: i64) -> Option<(u64, u64)> {
    let held = inner.login_abyss_points.filter(|(_, _, at)| now - at >= ABYSS_POINTS_HOLD_MS);
    let (points, limit, at) = held.or(inner.abyss_points)?;
    Some((if last_reset(now, WEEK_MS, WEEKLY_RESET_MS) > at { 0 } else { points }, limit))
}

/// Whether a quest taken that isn't on the board looks like a new day's duty
/// offer: a quest from the same thousand as one of the board's. Every board
/// quest seen was 2302xxx in decimal (49 quests, 2302010 to 2302172, on the
/// boards of 2026-10-24 and -25).
fn looks_like_duty(offers: &[DutyOffer], taken: &DutyOffer) -> bool {
    offers.iter().any(|o| o.quest / 1000 == taken.quest / 1000)
}

/// Who the entry-count list is (`odyle_owner`): a whole list waits for the
/// next self record; anything else, in a session the game has named
/// already (a meter started mid-session), is theirs.
fn own_list(inner: &mut Inner, whole_list: bool) {
    if whole_list {
        inner.odyle_owner = None;
        inner.odyle_awaits_self_record = true;
    } else if inner.odyle_owner.is_none() && !inner.odyle_awaits_self_record && inner.local_identity_from_game {
        inner.odyle_owner = inner.local_character_name.clone();
    }
}

fn set_game_identity(inner: &mut Inner, id: i64, name: Option<String>) {
    inner.loot_identity.local_from_scope = false;
    inner.loot_identity.local_from_stats = false;
    inner.loot_identity.stats_streak = None;
    inner.local_identity_from_game = true;
    inner.name_awaits_game = false;
    inner.local_player_id = Some(id);
    // Another character: the last one's self record is not this one's.
    let named = name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if named.is_some() && inner.self_server_owner.as_deref().is_some_and(|o| Some(o) != named) {
        inner.self_server = 0;
        inner.self_server_owner = None;
    }
    inner.local_character_name = name;
}

/// The player the `06 38` records name far more than anyone: at least 24
/// times, and four times as often as the next player. Only entities that
/// fought as players count; the records also name the mobs you hit.
///
/// On the captures at hand: the local player 2,421 times in 18 minutes at the
/// training dummies, with a dozen other players around and none of them
/// named once (2026-10-07, EU).
fn scope_leader(inner: &Inner) -> Option<i32> {
    const MIN_RECORDS: u32 = 24;
    const LEAD: u32 = 4;
    let mut best: Option<(i32, u32)> = None;
    let mut second = 0;
    for (&id, &n) in &inner.loot_identity.scope_counts {
        let player = inner.known_player_ids.contains(&id)
            && !inner.summon_storage.contains_key(&id)
            && !inner.summon_spawn_ids.contains(&id)
            && !inner.mob_storage.contains_key(&id);
        if !player {
            continue;
        }
        match best {
            Some((_, top)) if n <= top => second = second.max(n),
            _ => {
                if let Some((_, top)) = best {
                    second = second.max(top);
                }
                best = Some((id, n));
            }
        }
    }
    let (id, n) = best?;
    (n >= MIN_RECORDS && n >= LEAD * second.max(1)).then_some(id)
}

/// For diagnostics and tests: who `scope_leader` would pick now.
impl DataStorage {
    pub fn party_scope_leader(&self) -> Option<i32> {
        scope_leader(&self.inner.read())
    }
}

fn append_nickname_inner(inner: &mut Inner, uid: i32, nickname: &str) {
    append_nickname_inner_with_force(inner, uid, nickname, false);
}

fn append_nickname_inner_with_force(inner: &mut Inner, uid: i32, nickname: &str, force: bool) {
    let existing = inner.nickname_storage.get(&uid);
    if let Some(existing) = existing {
        if existing == nickname {
            if let Some(ref local_name) = inner.local_character_name {
                if local_name.trim() == nickname.trim() {
                    inner.local_player_id = Some(uid as i64);
                }
            }
            return;
        }
        if !force {
            // Don't replace a CJK name with a shorter ASCII-only name (likely false positive)
            let existing_cjk = has_cjk(existing);
            let new_cjk = has_cjk(nickname);
            if existing_cjk && !new_cjk && nickname.len() < existing.len() {
                tracing::debug!("Nickname: keeping CJK '{}' for {}, rejecting ASCII '{}'", existing, uid, nickname);
                return;
            }
            // Don't replace a longer name with a short ASCII-only name (2-byte rule generalized)
            if !new_cjk && nickname.as_bytes().len() <= 5 && existing.as_bytes().len() > nickname.as_bytes().len() {
                tracing::debug!("Nickname: keeping '{}' for {}, rejecting shorter '{}'", existing, uid, nickname);
                return;
            }
        }
        tracing::trace!("Nickname: replacing '{}' with '{}' for {}{}",
            existing, nickname, uid, if force { " (forced)" } else { "" });
    } else {
        tracing::trace!("Nickname: setting '{}' for {}{}",
            nickname, uid, if force { " (forced)" } else { "" });
    }

    // Name eviction: character names are unique per server, so if this name
    // already belongs to a different entity ID, that old ID is stale. Evict the
    // old entity's name, player status, and summon mappings regardless of
    // whether the old entity was ever classified as a player.
    let evicted_ids: Vec<i32> = inner.nickname_storage.iter()
        .filter(|&(&old_id, old_name)| old_name == nickname && old_id != uid)
        .map(|(&old_id, _)| old_id)
        .collect();
    for old_id in evicted_ids {
        tracing::debug!("Name eviction: '{}' moved from entity {} to {}", nickname, old_id, uid);
        // When the game itself named both ids (a spawn or self record each
        // time), they are one character who came back as a new entity: after
        // dying, or as the local player does several times a fight. What the
        // old id did in this segment is theirs, so it moves to the new id. It
        // used to be deleted: a Cleric re-entering mid-pull lost ~55M of a
        // Gargaum fight (2026-07 capture). A name that only a fuzzy rule had
        // bound may have been on someone else, so that damage is still dropped.
        let same_character = force && inner.authoritative_name_ids.contains(&old_id);
        inner.nickname_storage.remove(&old_id);
        inner.names_generation += 1;
        inner.known_player_ids.remove(&old_id);
        inner.authoritative_name_ids.remove(&old_id);
        inner.pending_nicknames.remove(&old_id);
        if same_character {
            for owner in inner.summon_storage.values_mut() {
                if *owner == old_id {
                    *owner = uid;
                }
            }
        } else {
            // Remove summon mappings pointing to the stale owner
            inner.summon_storage.retain(|_, &mut owner| owner != old_id);
        }
        for target_data in inner.target_combat.values_mut() {
            if let Some(actor_data) = target_data.actors.remove(&old_id) {
                if same_character {
                    target_data.actors.entry(uid).or_insert_with(ActorCombatData::new).absorb(actor_data);
                } else {
                    target_data.total_damage -= actor_data.total_damage;
                }
            }
        }
        // Their healing goes the same way. Left on the old id, which has no
        // name any more, it made a row of its own: a Cleric back in the lobby
        // after a run saw "#10230" under her own row, heals only, and the
        // Chanter and a Ranger the same at the next run (2026-11-27).
        if same_character {
            move_heals(inner, old_id, uid);
        } else {
            inner.heal_storage.remove(&old_id);
        }
    }

    inner.nickname_storage.insert(uid, nickname.to_string());
    inner.names_generation += 1;

    if !inner.confirmed_summon_ids.contains(&uid) {
        inner.summon_storage.remove(&uid);
    }

    if !inner.confirmed_summon_ids.contains(&uid) {
        let is_new = inner.known_player_ids.insert(uid);
        if is_new {
            purge_friendly_damage(inner, uid);
        }
    }

    if let Some(ref local_name) = inner.local_character_name {
        if local_name.trim() == nickname.trim() {
            inner.local_player_id = Some(uid as i64);
        }
    }
}

/// `from`'s healing, as `to`'s.
fn move_heals(inner: &mut Inner, from: i32, to: i32) {
    if let Some(heals) = inner.heal_storage.remove(&from) {
        let mine = inner.heal_storage.entry(to).or_default();
        for (key, h) in heals {
            let e = mine.entry(key).or_default();
            e.total_heal += h.total_heal;
            e.tick_count += h.tick_count;
            e.ticks.extend(h.ticks);
        }
    }
}

/// Name party members whose entity id no packet has tied to their name yet,
/// by class: the roster gives each member's class, and so does the damage of
/// each player on the meter.
///
/// A player's id and name arrive together in their spawn (`45 36`), which the
/// game sends when they come into view. Start the meter with the party
/// already together and those spawns have been and gone: a player's capture
/// started in a dungeon showed four of five members as bare ids through two
/// bosses, until a later area re-sent the spawns (2026-10-03). The roster
/// arrived within seconds.
///
/// Only a pairing nothing else could explain is used: exactly one roster
/// member of a class without an entity, and exactly one unnamed player of
/// that class fighting now. Two of a class on either side are left alone,
/// unless one of the players clearly runs a rotation and the others only
/// repeat a skill or two (an aura or a spirit the spawn never covered).
/// When a party member has just been named, match the rest of the roster at
/// once. Naming one of two Spiritmasters settles the other by elimination,
/// but the match ran only every 64 damage records of the current fight, so
/// between pulls the other waited: 30 and 105 seconds in a 2026-10-02 run
/// with two Gladiators and two Spiritmasters, the second being the player.
fn rebind_roster_after_naming(inner: &mut Inner, nickname: &str) {
    if inner.party_members.contains_key(nickname.trim()) {
        bind_roster_names_by_class(inner);
    }
}

fn bind_roster_names_by_class(inner: &mut Inner) {
    if inner.party_members.len() < 2 {
        return;
    }
    let named: HashSet<&str> = inner.nickname_storage.values().map(|n| n.trim()).collect();
    let mut open: HashMap<JobClass, Vec<String>> = HashMap::new();
    for (name, member) in &inner.party_members {
        if let Some(job) = member.job
            && !named.contains(name.trim())
        {
            open.entry(job).or_default().push(name.clone());
        }
    }
    if open.is_empty() {
        return;
    }
    // Unnamed players in the current fight, with how many distinct skills each used.
    let mut skills: HashMap<i32, HashSet<i32>> = HashMap::new();
    for target in inner.target_combat.values() {
        for (&actor, data) in &target.actors {
            if inner.known_player_ids.contains(&actor)
                && !inner.nickname_storage.contains_key(&actor)
                && !inner.summon_storage.contains_key(&actor)
            {
                skills.entry(actor).or_default().extend(data.skills.keys().map(|&(code, _)| code));
            }
        }
    }
    // More unnamed players than unbound members means someone fighting is not
    // in the party (open world), and a stranger of the right class could be
    // the one matched. A rotation-less extra (a stray aura) counts here too;
    // that only delays naming until its owner's spawn does it.
    let open_names: usize = open.values().map(Vec::len).sum();
    if skills.len() > open_names {
        return;
    }
    let mut binds = Vec::new();
    for (job, names) in open {
        let [name] = names.as_slice() else { continue };
        let mut players: Vec<(i32, usize)> = skills
            .iter()
            .filter(|(id, _)| inner.actor_jobs.get(id) == Some(&job))
            .map(|(&id, s)| (id, s.len()))
            .collect();
        players.sort_by_key(|&(id, n)| (std::cmp::Reverse(n), id));
        let chosen = match players.as_slice() {
            [(id, _)] => *id,
            [(id, top), (_, next), ..] if *top >= 3 * *next => *id,
            _ => continue,
        };
        binds.push((chosen, name.clone()));
    }
    for (id, name) in binds {
        tracing::info!("Roster: {} is entity {}, the one unnamed player of their class", name, id);
        append_nickname_inner(inner, id, &name);
    }
}

fn apply_pending_nickname(inner: &mut Inner, uid: i32) {
    if inner.nickname_storage.contains_key(&uid) { return; }
    if let Some(pending) = inner.pending_nicknames.remove(&uid) {
        append_nickname_inner(inner, uid, &pending);
    }
}

/// Where healing or damage taken by `actor` counts: neither has a target of
/// its own. The fight against `mob` when the actor is in it, else the target
/// the actor hit last (ties to the lowest id), so it is never left to the
/// map's order.
fn fight_of(inner: &mut Inner, actor: i32, mob: Option<i32>) -> Option<&mut ActorCombatData> {
    let fights = |tid: &i32| inner.target_combat.get(tid).is_some_and(|td| td.actors.contains_key(&actor));
    let last = inner.last_target.get(&actor).map(|&(_, tid)| tid).filter(fights);
    let tid = mob.filter(fights).or(last).or_else(|| {
        inner
            .target_combat
            .iter()
            .filter_map(|(&tid, td)| td.actors.get(&actor).map(|a| (a.last_damage_time, std::cmp::Reverse(tid))))
            .max()
            .map(|(_, std::cmp::Reverse(tid))| tid)
    })?;
    inner.target_combat.get_mut(&tid)?.actors.get_mut(&actor)
}

/// Whether `entity` is a member of your party (by the roster's names).
fn in_party(inner: &Inner, entity: i32) -> bool {
    inner.nickname_storage.get(&entity).is_some_and(|name| inner.party_members.contains_key(name))
}

fn is_friendly_action(inner: &Inner, actor_id: i32, target_id: i32) -> bool {
    let resolved_actor = summon_resolver::resolve(actor_id, &inner.summon_storage);
    let resolved_target = summon_resolver::resolve(target_id, &inner.summon_storage);
    inner.known_player_ids.contains(&resolved_actor) && inner.known_player_ids.contains(&resolved_target)
}

/// Remove friendly-fire damage from aggregates when a new player is identified.
/// Only fights with `uid` on one side can have become player-on-player: its
/// own (as the target), and those of other players it is in. Every actor of
/// every target was checked, a walk through thousands for each new player id
/// in the Abyss, where ids change all evening (Hirai, SV46X3).
fn purge_friendly_damage(inner: &mut Inner, uid: i32) {
    let mut to_remove: Vec<(i32, Vec<i32>)> = Vec::new();

    for (&target_id, target_data) in &inner.target_combat {
        let resolved_target = summon_resolver::resolve(target_id, &inner.summon_storage);
        let mut actors_to_remove = Vec::new();
        if resolved_target == uid {
            for &actor_id in target_data.actors.keys() {
                if is_friendly_action(inner, actor_id, target_id) {
                    actors_to_remove.push(actor_id);
                }
            }
        } else if inner.known_player_ids.contains(&resolved_target) {
            for &actor_id in target_data.actors.keys() {
                if summon_resolver::resolve(actor_id, &inner.summon_storage) == uid {
                    actors_to_remove.push(actor_id);
                }
            }
        }
        if !actors_to_remove.is_empty() {
            to_remove.push((target_id, actors_to_remove));
        }
    }

    for (target_id, actor_ids) in to_remove {
        if let Some(target_data) = inner.target_combat.get_mut(&target_id) {
            for actor_id in actor_ids {
                if let Some(actor_data) = target_data.actors.remove(&actor_id) {
                    target_data.total_damage -= actor_data.total_damage;
                }
            }
            if target_data.actors.is_empty() {
                inner.target_combat.remove(&target_id);
            }
        }
    }
}

pub fn is_player_skill(skill_code: i32) -> bool {
    // Class skills: 11M-19M (post-divide 110K-190K, encodes class in first 2 digits)
    // Alternate band: 3M-3.99M (post-divide 30K-39.9K)
    // Basic/special attacks: 100K-199K (post-divide 1K-1.9K)
    (11_000_000..=19_999_999).contains(&skill_code)
        || (3_000_000..=3_999_999).contains(&skill_code)
        || (100_000..=199_999).contains(&skill_code)
}

/// A mob is no healer. Protection Circle HoT ticks on a player carry a mob
/// in the healer field (the boss, 2026-10-05), and saved boss fights listed
/// the boss as a healer. A summon spawns like a mob, so a linked one is kept;
/// so is an id the game named as a player since.
fn is_mob(inner: &Inner, id: i32) -> bool {
    inner.mob_storage.contains_key(&id)
        && !inner.summon_storage.contains_key(&id)
        && !inner.known_player_ids.contains(&id)
        && !inner.nickname_storage.contains_key(&id)
}

/// Your blocks and evades, numbered (`DataStorage::own_events_since`).
#[derive(Default)]
struct OwnEvents {
    seq: u64,
    events: VecDeque<(u64, i64, &'static str)>,
}

/// Your skills' charges, numbered (`DataStorage::own_charges_since`).
#[derive(Default)]
struct OwnCharges {
    seq: u64,
    events: VecDeque<OwnCharge>,
}

/// One of your casts of a skill with charges: the charges left after it and
/// the ms until the next is back (0 when all are), when (`at`, unix ms).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnCharge {
    #[serde(skip)]
    pub seq: u64,
    pub at: i64,
    pub skill: i32,
    pub charges: u8,
    pub next_ms: u32,
}

/// Your titles and wings as last listed; `None` until a list came.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnTitlesWings {
    pub titles: Option<Vec<i32>>,
    /// `(category, title)` worn.
    pub titles_worn: Vec<(u8, i32)>,
    /// `(wing, enchant level)`.
    pub wings: Option<Vec<(i32, u8)>>,
    /// The closet's Collection Effect points, `(category, points)`.
    pub closet: Option<Vec<(u8, i32)>>,
    /// The Pantheon pieces you have, `(piece, display slot or 0)`.
    pub pantheon: Option<Vec<(u32, u8)>>,
}

/// Your skills as last read (`capture::skills`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnSkills {
    pub levels: Vec<crate::capture::skills::SkillLevel>,
    pub specialities: Vec<crate::capture::skills::Specialities>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A boss at `id` as its spawn record makes it: NPC code, boss, max HP.
    fn spawn_boss(s: &DataStorage, id: i32, code: i32, max_hp: Option<i64>) {
        s.note_summon_spawn(id);
        s.append_mob(id, code);
        s.register_boss(id);
        if let Some(hp) = max_hp {
            s.append_mob_hp(id, hp);
        }
    }

    #[test]
    fn encounter_boss_state_reads_hp_and_stagger_and_keeps_unknowns_null() {
        let s = DataStorage::new();
        spawn_boss(&s, 501, 2_980_040, None);
        s.set_current_target(501);
        let sample = || s.encounter_boss_state().unwrap();
        assert_eq!((sample().current_hp, sample().max_hp, sample().stagger_percent), (None, None, None));
        s.set_mob_current_hp(501, 800);
        assert_eq!((sample().current_hp, sample().hp_percent), (Some(800), None));

        s.append_mob_hp(501, 1000);
        s.set_mob_current_hp(501, 1200);
        assert_eq!((sample().max_hp, sample().hp_percent), (Some(1000), None), "HP above the max: no percent");
        s.set_mob_current_hp(501, 250);
        s.note_stagger_spawn(501, 100, 75);
        let id = sample().encounter_id;
        assert_eq!(serde_json::to_value(sample()).unwrap(), serde_json::json!({
            "encounterId": id, "entityId": 501, "npcCode": 2_980_040, "currentHp": 250,
            "maxHp": 1000, "hpPercent": 25.0, "staggerPercent": 25.0, "staggerBroken": false,
            "staggerLocked": false
        }));
        // Locked (status 03, Kromede's Desire's fire wall) and open again (02), at the same rest.
        s.note_stagger_gauge(501, 100, 75, 3);
        assert_eq!((sample().stagger_percent, sample().stagger_locked), (Some(25.0), Some(true)));
        s.note_stagger_gauge(501, 100, 75, 2);
        assert_eq!(sample().stagger_locked, Some(false));
        s.note_stagger_break(501);
        assert_eq!((sample().stagger_percent, sample().stagger_broken), (Some(100.0), Some(true)));

        // Not a boss, a training dummy, or dead: nothing.
        s.append_mob(600, 1);
        s.set_current_target(600);
        assert_eq!(s.encounter_boss_state(), None);
        s.register_training_dummy(501);
        s.set_current_target(501);
        assert_eq!(s.encounter_boss_state(), None);
    }

    /// A reset with the boss alive (a manual reset, a party change, an
    /// in-instance teleport) leaves the meter's spawn-HP set as it was: the
    /// live-HP bound, the field boss feed and saved fights' max_hp_from_spawn
    /// read it. Only plugins lose the max HP, until a spawn record gives it.
    #[test]
    fn a_reset_with_the_boss_alive_keeps_the_meter_hp_bound() {
        let s = DataStorage::new();
        spawn_boss(&s, 25_839, 2_980_040, Some(810_000_000));
        s.set_current_target(25_839);
        assert_eq!(s.spawn_max_hp(25_839), Some(810_000_000));
        let before = s.encounter_boss_state().unwrap().encounter_id;
        for reset in [DataStorage::flush_combat_only as fn(&DataStorage), DataStorage::flush] {
            s.append_mob_hp(25_839, 810_000_000);
            s.note_stagger_spawn(25_839, 100, 50);
            reset(&s);
            // The meter's HP readings go with a reset (as before); the next
            // live reading is a max the spawn set still vouches for.
            s.set_mob_current_hp(25_839, 90_000_000);
            assert_eq!(s.spawn_max_hp(25_839), Some(90_000_000));
            assert!(s.inner.read().spawn_hp_ids.contains(&25_839));
            s.set_current_target(25_839);
            let boss = s.encounter_boss_state().unwrap();
            assert_eq!(boss.encounter_id, before, "the same boss");
            assert_eq!((boss.current_hp, boss.max_hp, boss.hp_percent), (Some(90_000_000), None, None));
            assert_eq!(boss.stagger_percent, None, "the gauge comes back when it moves");
            s.note_stagger_gauge(25_839, 100, 40, 2);
            assert_eq!(s.encounter_boss_state().unwrap().stagger_percent, Some(60.0));
        }
        s.append_mob_hp(25_839, 810_000_000);
        assert_eq!(s.encounter_boss_state().unwrap().hp_percent, Some(90_000_000.0 * 100.0 / 810_000_000.0));
    }

    /// A boss's spawn record sent again (back in view, its corpse) moves
    /// nothing the meter knows of it: dead stays dead, its HP stays.
    #[test]
    fn a_resent_spawn_record_keeps_the_dead_flag_and_hp() {
        let s = DataStorage::new();
        spawn_boss(&s, 501, 2_980_040, Some(1000));
        s.set_mob_current_hp(501, 400);
        s.set_current_target(501);
        let id = s.encounter_boss_state().unwrap().encounter_id;
        // Alive: a record with no HP read leaves its HP and its spawn.
        spawn_boss(&s, 501, 2_980_040, None);
        assert_eq!(s.spawn_max_hp(501), Some(1000));
        assert_eq!(s.get_mob_current_hp(501), Some(400));
        assert_eq!(s.encounter_boss_state().unwrap().encounter_id, id);
        assert_eq!(s.encounter_boss_state().unwrap().hp_percent, Some(40.0));

        s.mark_entity_dead(501);
        assert_eq!(s.encounter_boss_state(), None);
        // Its corpse's record: no HP left in it.
        spawn_boss(&s, 501, 2_980_040, None);
        assert!(s.is_dead(501));
        assert!(s.inner.read().boss_entity_ids.contains(&501));
        assert_eq!(s.spawn_max_hp(501), Some(1000));
        assert_eq!(s.encounter_boss_state(), None);
        // Gone from view and back: still dead.
        s.note_despawn(501);
        spawn_boss(&s, 501, 2_980_040, None);
        s.set_current_target(501);
        assert!(s.is_dead(501));
        assert_eq!(s.encounter_boss_state(), None);
    }

    /// Plugins get a new encounter for a new boss: at a reused id after a
    /// death, after it left, another NPC at its id, or a new map.
    #[test]
    fn the_encounter_boss_resets_on_a_new_boss() {
        let s = DataStorage::new();
        spawn_boss(&s, 501, 2_980_040, Some(1000));
        s.set_current_target(501);
        s.set_mob_current_hp(501, 0);
        s.note_stagger_spawn(501, 100, 50);
        let first = s.encounter_boss_state().unwrap().encounter_id;
        s.mark_entity_dead(501);
        assert_eq!(s.encounter_boss_state(), None);

        // A live boss at the dead one's id: new, with its own readings.
        s.set_mob_current_hp(501, 2000);
        spawn_boss(&s, 501, 2_980_040, Some(2000));
        let second = s.encounter_boss_state().unwrap();
        assert_ne!(second.encounter_id, first);
        assert_eq!((second.max_hp, second.hp_percent, second.stagger_percent), (Some(2000), Some(100.0), None));
        // The meter's own dead set is left as it was (cleared by its resets).
        assert!(s.is_dead(501));

        // Another boss at the id.
        spawn_boss(&s, 501, 2_920_174, Some(3000));
        let third = s.encounter_boss_state().unwrap();
        assert_ne!(third.encounter_id, second.encounter_id);
        assert_eq!(third.npc_code, 2_920_174);

        // Gone, then the same boss spawned again.
        s.note_despawn(501);
        spawn_boss(&s, 501, 2_920_174, Some(3000));
        s.set_current_target(501);
        let fourth = s.encounter_boss_state().unwrap();
        assert_ne!(fourth.encounter_id, third.encounter_id);

        // A map load hands out new ids: nothing until the boss spawns again.
        s.note_map_load(600_012);
        assert_eq!(s.encounter_boss_state(), None);
        spawn_boss(&s, 501, 2_920_174, Some(3000));
        assert_ne!(s.encounter_boss_state().unwrap().encounter_id, fourth.encounter_id);
        // A player at the id.
        s.note_player_spawn(501);
        assert_eq!(s.encounter_boss_state(), None);
    }

    /// The bar plugins see: the quick-slot bar's skills the skill list has.
    /// A preset's record (`93 e2`) leaves it (Catson); a Stigma unlearned in
    /// the preset in use is left out though still on the bar (preset 3's
    /// Noble Aura, 2026-12-19).
    #[test]
    fn the_bar_holds_skills_you_have_on_it() {
        use crate::capture::quick_slots::{Record, Slot};
        use crate::capture::skills::SkillLevel;
        let slot = |slot: u8, skill: i32| Slot { slot, kind: 0, item: 0, skill, stack: vec![skill, 0, 0, 0] };
        let has = |ids: &[u32]| ids.iter().map(|&skill| SkillLevel { skill, level: 10, base_level: 10 }).collect::<Vec<_>>();
        let s = DataStorage::new();
        s.set_local_character_name(Some("Mira".into()));
        s.note_quick_slots(Record::Whole(vec![slot(0, 17_010_000), slot(22, 17_440_000)]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000, 17_440_000], "no skill list yet: the bar as it is");
        s.note_quick_slots(Record::Loadout(1, vec![slot(3, 18_700_000), slot(4, 18_420_000), slot(5, 18_250_000)]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000, 17_440_000], "another preset's record leaves the bar");
        // The preset in use edited: Noble Aura off slot 22.
        s.note_quick_slots(Record::Loadout(1, vec![slot(0, 17_010_000)]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000], "the bar but for the edit: the preset in use");
        s.note_quick_slots(Record::Loadout(2, vec![slot(0, 17_010_000), slot(22, 17_440_000)]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000], "preset 1 is in use");
        s.note_quick_slots(Record::Switched(2));
        s.note_quick_slots(Record::Loadout(2, vec![slot(0, 17_010_000), slot(22, 17_440_000)]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000, 17_440_000], "switched to 2");
        s.note_skill_levels(has(&[17_010_000, 17_700_000, 17_700_020]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000], "Noble Aura unlearned");
        s.note_quick_slots(Record::Changed(vec![slot(22, 17_700_000)]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000, 17_700_000]);
        // Unlearnt between whole lists: its form, then the base with it.
        use crate::capture::skills::SkillChange;
        s.note_skill_change(SkillChange::Removed(17_700_020));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000], "Assault Mark unlearnt");
        // A tier up: the lower form goes as the higher comes, either order.
        let set = |skill| SkillChange::Set(SkillLevel { skill, level: 5, base_level: 5 });
        s.note_skill_change(set(17_700_000));
        s.note_skill_change(set(17_700_010));
        s.note_skill_change(set(17_700_020));
        s.note_skill_change(SkillChange::Removed(17_700_010));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000, 17_700_000], "kept");
    }

    /// A meter started mid-game takes the last character played, with their
    /// kept bar and skills, until the game names one: a change of bar or a
    /// preset's skill list goes onto those; another character's login (its
    /// bar before its name) is theirs, nothing of the assumed one's kept.
    #[test]
    fn a_mid_game_start_assumes_the_last_character() {
        use crate::capture::quick_slots::{Record, Slot};
        use crate::capture::skills::SkillLevel;
        let slot = |slot: u8, skill: i32| Slot { slot, kind: 0, item: 0, skill, stack: vec![skill, 0, 0, 0] };
        let has = |ids: &[u32]| ids.iter().map(|&skill| SkillLevel { skill, level: 10, base_level: 10 }).collect::<Vec<_>>();
        let s = DataStorage::new();
        // The last session's name, blank: no name.
        s.set_local_character_name(Some(String::new()));
        assert_eq!(s.own_skill_bar(), None, "no one");
        s.assume_character("Mira", 2010, vec![slot(0, 17_010_000), slot(22, 17_440_000)], has(&[17_010_000, 17_700_000]));
        assert_eq!(s.assumed_character(), Some(("Mira".into(), 2010)));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000], "Noble Aura not learnt");
        s.note_quick_slots(Record::Changed(vec![slot(22, 17_700_000)]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000, 17_700_000], "onto the kept bar");
        s.note_skill_levels(has(&[17_010_000]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![17_010_000], "a preset's list");
        // Another logs in: their bar comes before their name.
        s.note_quick_slots(Record::Whole(vec![slot(0, 11_010_000)]));
        s.set_local_character_name(Some("Kai".into()));
        assert_eq!(s.assumed_character(), None);
        assert_eq!(s.own_bar_slots().unwrap().len(), 1);
        s.note_skill_levels(has(&[11_010_000]));
        assert_eq!(s.own_skill_bar().unwrap(), vec![11_010_000]);
        // Between zones the name goes again: the guess stays gone.
        s.set_local_character_name(None);
        assert_eq!(s.assumed_character(), None);
    }

    /// The last session's name, set as the meter starts, can differ from the
    /// game's: the login bar under it was never the playing character's
    /// again, and the bar was lost all session (2026-12-19).
    #[test]
    fn a_login_bar_holds_whatever_name_came_before_it() {
        use crate::capture::quick_slots::{Record, Slot};
        let slot = |slot: u8, skill: i32| Slot { slot, kind: 0, item: 0, skill, stack: vec![skill, 0, 0, 0] };
        for before in ["Someone else", "Naicha "] {
            let s = DataStorage::new();
            s.set_local_character_name(Some(before.into()));
            s.note_quick_slots(Record::Whole(vec![slot(0, 17_010_000)]));
            s.set_local_character_name(Some("Naicha".into()));
            assert_eq!(s.own_skill_bar(), Some(vec![17_010_000]), "{before}");
            assert!(s.own_bar_slots().is_some(), "kept for Naicha");
        }
    }

    /// A miss on you is your evade, for plugins (Cooldowns: the game takes
    /// time off Evasion Stance's charges on one and says nothing).
    #[test]
    fn your_evades_are_numbered_for_plugins() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(42));
        s.append_no_damage_hit(42, 900, 1_000_000, NoDamageHit::Miss);
        s.append_no_damage_hit(77, 42, 11_010_000, NoDamageHit::Miss);
        let (seq, events) = s.own_events_since(0).unwrap();
        assert_eq!(events.iter().map(|(_, k)| *k).collect::<Vec<_>>(), vec!["evade"], "only a miss on you");
        assert!(s.own_events_since(seq).is_none());
        s.append_no_damage_hit(42, 900, 1_000_000, NoDamageHit::Miss);
        assert_eq!(s.own_events_since(seq).unwrap().1.len(), 1, "only the new one");
    }

    /// Your client's clear drops the target once no pick follows it; one with
    /// a pick right after (clicking a target) doesn't. Frames from the
    /// 2026-12-21 recording.
    #[test]
    fn a_clear_your_client_sends_drops_the_target_unless_a_pick_follows() {
        let hex = |s: &str| -> Vec<u8> { (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect() };
        let (clear, pick, tick) = (hex("087AA366EB"), hex("092ABF3FE2D6"), hex("0EFC89506B8001633EC8C3"));
        let s = DataStorage::new();
        s.note_target(6478);
        let (seq, picked) = s.target_since(0).unwrap();
        assert_eq!(picked["entityId"], 6478);

        // Clicked again: a clear, then the pick 0.46 s later.
        s.note_client_targeting(&clear, 10_000);
        s.note_client_targeting(&tick, 10_300);
        s.note_client_targeting(&pick, 10_460);
        s.note_client_targeting(&tick, 11_200);
        assert!(s.target_since(seq).is_none(), "still the same target");

        // The server's pick answers a pending clear as well.
        s.note_client_targeting(&clear, 20_000);
        s.note_target(6478);
        s.note_client_targeting(&tick, 21_000);
        assert!(s.target_since(seq).is_none());

        // Esc: nothing follows.
        s.note_client_targeting(&clear, 30_000);
        s.note_client_targeting(&tick, 30_550);
        assert!(s.target_since(seq).is_none(), "not before the grace");
        s.note_client_targeting(&tick, 30_610);
        let (seq, gone) = s.target_since(seq).unwrap();
        assert!(gone["entityId"].is_null());

        // With no target, a clear changes nothing.
        s.note_client_targeting(&clear, 40_000);
        s.note_client_targeting(&tick, 41_000);
        assert!(s.target_since(seq).is_none());
    }

    /// Your casts' charges go to plugins (Cooldowns), as the game counts them;
    /// anyone else's and casts without charges don't.
    #[test]
    fn your_casts_charges_are_numbered_for_plugins() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(0x2494));
        let frame = |hex: &str| {
            let body: Vec<u8> = hex.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
            let mut f = vec![(body.len() + 3 + 3) as u8, 0x02, 0x38];
            f.extend(body);
            crate::capture::skill_cast::parse(&f).unwrap()
        };
        s.keep_cast(1_000, frame("94 49 0c 5e 4e a9 00 e4 00 94 49 27 47 da 42 90 4e 01 00 01 e8 84 01"));
        s.keep_cast(2_000, frame("94 49 08 5e 4e a9 00 e4 00 94 49 27 47 da 42 90 4e 01 00 d0 5a"));
        s.keep_cast(3_000, frame("94 49 00 a8 f5 ae 00 02 00 94 49 04 b6 ba c0 e1 75 01 b8 8e 03"));
        let (seq, events) = s.own_charges_since(0).unwrap();
        assert_eq!(
            events.iter().map(|e| (e.at, e.skill, e.charges, e.next_ms)).collect::<Vec<_>>(),
            vec![(1_000, 11_095_646, 1, 17_000), (2_000, 11_095_646, 0, 11_600)],
            "one left, then none; the cast without charges isn't one"
        );
        assert!(s.own_charges_since(seq).is_none());
        s.set_local_player_id(Some(7));
        s.keep_cast(4_000, frame("94 49 0c 5e 4e a9 00 e4 00 94 49 27 47 da 42 90 4e 01 00 01 e8 84 01"));
        assert!(s.own_charges_since(seq).is_none(), "someone else's");
    }

    /// The plugin decoders' `"npc"` filter: a spawned monster, or an unnamed
    /// entity with HP; never a player or a summon, even one with HP.
    #[test]
    fn is_monster_takes_npcs_not_players_or_summons() {
        let s = DataStorage::new();
        s.append_mob(500, 2_400_001);
        s.append_mob_hp(501, 1_000_000);
        s.append_nickname_authoritative(600, "Player");
        s.append_mob_hp(600, 50_000);
        s.append_summon(600, 700);
        s.append_mob_hp(700, 10_000);
        // Unnamed with HP, but it used a Gladiator's skill: a player whose
        // name the meter missed, or a summon that spawned like an NPC.
        s.append_mob_hp(502, 40_000);
        s.append_damage(hit(502, 500, 1_000, 100, false));
        s.append_mob(503, 2_400_002);
        s.append_damage(hit(503, 600, 1_000, 100, false));
        assert!(!s.is_monster(502));
        assert!(!s.is_monster(503));
        assert!(s.is_monster(500));
        assert!(s.is_monster(501));
        assert!(!s.is_monster(600));
        assert!(!s.is_monster(700));
        assert!(!s.is_monster(999));
    }

    /// A Cleric's first hit is the Gladiator's Predation-like borrowed
    /// skill; her own skills then outvote it. A tie keeps the first class,
    /// and after `CLASS_DECIDED_AFTER` families nothing changes it.
    #[test]
    fn a_players_class_is_the_class_of_most_of_their_skills() {
        let s = DataStorage::new();
        let cleric = 3359;
        let mut p = hit(cleric, 900, 1, 100, false);
        p.set_skill_code(11_010_000); // a Gladiator skill first
        s.append_damage(p);
        assert_eq!(s.inner.read().actor_jobs.get(&cleric), Some(&JobClass::Gladiator));
        for (i, code) in [17_010_000, 17_020_000].into_iter().enumerate() {
            let mut p = hit(cleric, 900, 2 + i as i64, 100, false);
            p.set_skill_code(code);
            s.append_damage(p);
        }
        assert_eq!(s.inner.read().actor_jobs.get(&cleric), Some(&JobClass::Cleric));
        let row = s.inner.read().target_combat[&900].actors[&cleric].job;
        assert_eq!(row, Some(JobClass::Cleric), "the row follows");
        // The same skill again counts once.
        for t in 10..20 {
            let mut p = hit(cleric, 900, t, 100, false);
            p.set_skill_code(11_010_010);
            s.append_damage(p);
        }
        assert_eq!(s.inner.read().actor_jobs.get(&cleric), Some(&JobClass::Cleric));
        // Settled after eight families: more Gladiator skills change nothing.
        for (i, f) in (3..9).enumerate() {
            let mut p = hit(cleric, 900, 30 + i as i64, 100, false);
            p.set_skill_code(17_000_000 + f * 10_000);
            s.append_damage(p);
        }
        for f in 2..12 {
            let mut p = hit(cleric, 900, 50 + f as i64, 100, false);
            p.set_skill_code(11_000_000 + f * 10_000);
            s.append_damage(p);
        }
        assert_eq!(s.inner.read().actor_jobs.get(&cleric), Some(&JobClass::Cleric));
        // A cast counts like a hit.
        s.note_cast(4062, 11_020_000);
        assert_eq!(s.inner.read().actor_jobs.get(&4062), Some(&JobClass::Gladiator));
    }

    /// A summon keeps its first skill's class: an Elementalist's spirit
    /// using a borrowed skill stays as it was.
    #[test]
    fn a_summons_class_is_still_its_first_skills() {
        let s = DataStorage::new();
        s.append_summon(100, 200);
        let mut p = hit(200, 900, 1, 100, false);
        p.set_skill_code(16_010_000);
        s.append_damage(p);
        for (i, code) in [15_010_000, 15_020_000, 15_030_000].into_iter().enumerate() {
            let mut p = hit(200, 900, 2 + i as i64, 100, false);
            p.set_skill_code(code);
            s.append_damage(p);
        }
        assert_eq!(s.inner.read().actor_jobs.get(&200), Some(&JobClass::Elementalist));
        assert!(!s.inner.read().class_votes.contains_key(&200));
    }

    /// An id a Gladiator held (settled after eight families) given to you,
    /// an alt Chanter, at a zone load or character switch. You get no spawn
    /// record for yourself, so the Gladiator stayed on your row until the
    /// meter restarted (2026-12-28). The self record starts the id over, and
    /// its class then decides yours.
    #[test]
    fn your_class_is_not_the_last_holder_of_your_id() {
        let class_of = |s: &DataStorage, id: i32| s.inner.read().actor_jobs.get(&id).copied();
        let use_skill = |s: &DataStorage, id: i32, code: i32, at: i64| {
            let mut p = hit(id, 900, at, 100, false);
            p.set_skill_code(code);
            s.append_damage(p);
        };
        let gladiator_holds = |s: &DataStorage, id: i32| {
            for f in 1..=8 {
                use_skill(s, id, 11_000_000 + f * 10_000, f as i64);
            }
            assert_eq!(class_of(s, id), Some(JobClass::Gladiator));
        };

        // A self record without the class: your own skills vote afresh.
        let s = DataStorage::new();
        s.set_local_identity_from_game(17, Some("Main".into()));
        gladiator_holds(&s, 5841);
        s.set_local_identity_from_game(5841, Some("Alt".into()));
        assert_eq!(class_of(&s, 5841), None, "the last holder's class goes");
        use_skill(&s, 5841, 18_010_000, 20);
        assert_eq!(class_of(&s, 5841), Some(JobClass::Chanter));

        // With the class: yours at once, and a borrowed skill doesn't move it.
        let s = DataStorage::new();
        gladiator_holds(&s, 5841);
        s.set_local_identity_from_game(5841, Some("Alt".into()));
        s.note_self_profile("Alt", Some(JobClass::Chanter), Some(45));
        assert_eq!(class_of(&s, 5841), Some(JobClass::Chanter));
        for f in 1..=3 {
            use_skill(&s, 5841, 11_000_000 + f * 10_000, 30 + f as i64);
        }
        assert_eq!(class_of(&s, 5841), Some(JobClass::Chanter));
        assert_eq!(s.inner.read().target_combat[&900].actors[&5841].job, Some(JobClass::Chanter), "the row follows");

        // The same character's self record again (a zone load that kept
        // the id) keeps what your skills said.
        let s = DataStorage::new();
        s.set_local_identity_from_game(5841, Some("Alt".into()));
        use_skill(&s, 5841, 18_010_000, 1);
        s.set_local_identity_from_game(5841, Some("Alt".into()));
        assert_eq!(class_of(&s, 5841), Some(JobClass::Chanter));

        // Someone else's profile names no class for you.
        s.note_self_profile("Other", Some(JobClass::Templar), None);
        assert_eq!(class_of(&s, 5841), Some(JobClass::Chanter));
    }

    #[test]
    fn is_party_or_self_takes_you_and_the_roster() {
        let s = DataStorage::new();
        s.set_local_identity_from_game(100, Some("Me".into()));
        s.append_nickname_authoritative(101, "Mate");
        s.append_nickname_authoritative(102, "Stranger");
        assert!(s.is_party_or_self(100));
        assert!(!s.is_party_or_self(101));
        s.set_party_roster(vec![("Me".into(), PartyMember { slot: 1, ..Default::default() }), ("Mate".into(), PartyMember { slot: 2, ..Default::default() })], true);
        assert!(s.is_party_or_self(101));
        assert!(!s.is_party_or_self(102));
        assert!(!s.is_party_or_self(999));
    }

    /// Your HP from the resource sheets' tails: at login the maximum rises as
    /// it is worked out and you are full with it; a hit then lowers the HP,
    /// not the maximum (the capture of 2026-12-05).
    #[test]
    fn your_hp_and_its_maximum_from_the_sheets() {
        use crate::capture::flight_power::HpTail;
        let s = DataStorage::new();
        s.set_local_identity_from_game(387, Some("Main".into()));
        assert_eq!(s.own_hp(), None);
        for max in [14531, 15763, 18738, 19580] {
            s.note_hp_tail(HpTail { entity: 387, max: true, hp: max });
        }
        assert_eq!(s.own_hp(), Some((19580, Some(19580))));
        s.note_hp_tail(HpTail { entity: 387, max: false, hp: 19422 });
        assert_eq!(s.own_hp(), Some((19422, Some(19580))));
        // A maximum while hurt leaves the HP as it is; so does one after a
        // gear swap, the game sending the HP as it refills.
        s.note_hp_tail(HpTail { entity: 387, max: true, hp: 20000 });
        assert_eq!(s.own_hp(), Some((19422, Some(20000))));
        s.note_hp_tail(HpTail { entity: 387, max: false, hp: 19418 });
        s.note_hp_tail(HpTail { entity: 387, max: true, hp: 19418 });
        s.note_hp_tail(HpTail { entity: 387, max: true, hp: 19604 });
        assert_eq!(s.own_hp(), Some((19418, Some(19604))));
    }

    /// Your party's members are told by the roster's names, so a heal on one
    /// is no hit on an enemy (an assist counts only those).
    #[test]
    fn party_members_are_not_enemies() {
        let s = DataStorage::new();
        s.set_party_roster(vec![("Ally".into(), PartyMember { slot: 1, ..Default::default() })], true);
        s.append_nickname_authoritative(500, "Ally");
        s.append_nickname_authoritative(501, "Stranger");
        let inner = s.inner.read();
        assert!(in_party(&inner, 500));
        assert!(!in_party(&inner, 501));
        assert!(!in_party(&inner, 502));
    }

    #[test]
    fn your_own_and_a_known_players_hp_log_deaths_and_a_strangers_does_not() {
        let storage = DataStorage::new();
        storage.set_local_player_id(Some(2695));
        storage.append_nickname_authoritative(14106, "Faffy");
        crate::clock::set_override(Some(1_000));
        for id in [2695, 14106, 777] { storage.note_player_hp(id, 9_000); }
        crate::clock::set_override(Some(2_000));
        for id in [2695, 14106, 777] { storage.note_player_hp(id, 0); }
        crate::clock::set_override(Some(42_000));
        storage.note_player_hp(2695, 12_419); // you are revived 40 s later
        crate::clock::set_override(None);
        assert_eq!(storage.deaths_between(0, 50_000), vec![(2695, 2_000, Some(42_000)), (14106, 2_000, None)]);
    }

    /// The Abyss, 2026-11-14 (an Elyos of 1304): your buffs and hits on the
    /// players around you, then the kill records. One named Shiozuki of 1304
    /// (your side) is an assist and names the player; one named Tayna of
    /// 2303 killing your ally was counted as an assist too, and is none.
    #[test]
    fn an_assist_is_on_an_enemy_your_side_killed() {
        let storage = DataStorage::new();
        storage.set_local_player_id(Some(1000));
        storage.note_self_server(1304);
        storage.append_nickname_authoritative(3312, "Mocha");
        storage.note_player_server("Mocha", 2303);
        storage.note_player_profile(3312, death_recap::Profile { legion: Some("Dusk".into()), ..Default::default() });
        storage.append_nickname_authoritative(3533, "Ally");
        storage.note_player_server("Ally", 1304);
        {
            let mut kda = storage.kda.lock();
            kda.note_my_hit(3312, 1_000);
            kda.note_my_hit(3533, 1_000);
        }
        assert_eq!(storage.note_player_killed(3533, 16233, 2303, 2_000), None);
        assert_eq!(storage.note_player_killed(3312, 3396, 1304, 2_000), Some(KdaKind::Assist));
        let (_, events) = storage.kda_since(0).unwrap();
        let victim = events[0].victim.clone().unwrap();
        assert_eq!((victim.name.as_deref(), victim.server_id, victim.legion.as_deref()), (Some("Mocha"), Some(2303), Some("Dusk")));
    }

    /// 2026-11-25, a 2303 player's log: the Abyss pairs Asmodian 2303 with
    /// Asmodian 2304. A 2303 player killed one of 2304 the player had just
    /// hit, and it was no assist, because both servers looked like one side.
    #[test]
    fn an_assist_counts_when_the_abyss_pairs_one_faction() {
        let storage = DataStorage::new();
        storage.set_local_player_id(Some(5005));
        storage.note_self_server(2303);
        storage.append_nickname_authoritative(2545, "Foe");
        storage.note_player_server("Foe", 2304);
        storage.note_player_profile(2545, death_recap::Profile::default());
        storage.append_nickname_authoritative(3223, "Friend");
        storage.note_player_server("Friend", 2303);
        storage.note_player_profile(3223, death_recap::Profile::default());
        {
            let mut kda = storage.kda.lock();
            kda.note_my_hit(2545, 1_000);
            kda.note_my_hit(3223, 1_000);
        }
        assert_eq!(storage.note_player_killed(3223, 1371, 2304, 2_000), None);
        assert_eq!(storage.note_player_killed(2545, 1623, 2303, 2_000), Some(KdaKind::Assist));
    }

    fn who(s: &DataStorage) -> (Option<i64>, Option<String>, bool) {
        (s.local_player_id(), s.local_character_name(), s.local_identity_from_game())
    }

    #[test]
    fn naming_one_of_two_same_class_members_names_the_other_at_once() {
        let s = DataStorage::new();
        let sm = |slot| PartyMember { slot, job: Some(JobClass::Elementalist), ..Default::default() };
        s.set_party_roster(vec![("Thermi".into(), sm(1)), ("Nyxie".into(), sm(2))], true);
        // Two unnamed Spiritmasters, each running a rotation.
        for (actor, base) in [(1792, 16_010_000), (13520, 16_010_000)] {
            for i in 0..4 {
                let mut p = ParsedDamagePacket::new();
                p.set_actor_id(actor);
                p.set_target_id(900);
                p.set_skill_code(base + i * 10_000);
                p.set_damage(100);
                s.append_damage(p);
            }
        }
        assert!(s.get_nickname(13520).is_none(), "two of a class: the roster cannot tell");
        s.append_nickname_authoritative(1792, "Thermi");
        assert_eq!(s.get_nickname(13520).as_deref(), Some("Nyxie"), "the other one, by elimination");
    }

    #[test]
    fn fights_can_be_saved_before_a_zone_change_clears_them() {
        let s = Arc::new(DataStorage::new());
        let seen = Arc::new(std::sync::atomic::AtomicI64::new(-1));
        {
            let (s2, seen) = (s.clone(), seen.clone());
            // The hook can read the storage: no lock of ours is held.
            s.set_before_reset(move || {
                let damage: i64 = s2.get_combat_snapshot_light().values().map(|t| t.total_damage).sum();
                seen.store(damage, Ordering::Relaxed);
            });
        }
        let mut p = ParsedDamagePacket::new();
        p.set_actor_id(2259);
        p.set_target_id(50_000);
        p.set_skill_code(11010000);
        p.set_damage(700);
        s.append_damage(p);
        // A teleport well after the last hit.
        s.last_damage_ms.store(now_ms() - 10_000, Ordering::Relaxed);
        assert!(s.note_zone_change());
        assert_eq!(seen.load(Ordering::Relaxed), 700, "the hook saw the fight before it was cleared");
        assert!(s.get_combat_snapshot_light().is_empty());
    }

    #[test]
    fn the_hit_hook_sees_each_counted_hit_with_its_own_damage() {
        let s = DataStorage::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let seen = seen.clone();
            s.set_on_hit(move |p| seen.lock().push((p.timestamp(), p.total_damage(), p.is_dot())));
        }
        s.append_damage(hit(2259, 50_000, 1_000, 700, false));
        s.append_damage(hit(2259, 50_000, 1_400, 300, false));
        assert_eq!(*seen.lock(), vec![(1_000, 700, false), (1_400, 300, false)]);
    }

    #[test]
    fn the_hit_hook_sees_held_dot_ticks_when_they_count() {
        let s = DataStorage::new();
        s.inner.write().training_dummy_ids.insert(50_000);
        s.set_local_player_id(Some(2259));
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let seen = seen.clone();
            s.set_on_hit(move |p| seen.lock().push((p.timestamp(), p.is_dot())));
        }
        s.append_damage(hit(2259, 50_000, 1_000, 700, false));
        s.append_damage(hit(2259, 50_000, 1_500, 50, true)); // held until the next direct hit
        assert_eq!(seen.lock().len(), 1, "a held tick is not counted yet");
        s.append_damage(hit(2259, 50_000, 2_000, 700, false));
        assert_eq!(*seen.lock(), vec![(1_000, false), (1_500, true), (2_000, false)]);
    }

    #[test]
    fn loot_owner_is_you_until_the_self_record_says_otherwise() {
        let s = DataStorage::new();
        s.set_local_character_name(Some("Aveline".into()));
        s.note_party_scope(1454);
        assert!(s.note_loot_owner(900, 1454, "ApexZ"));
        assert_eq!(who(&s), (Some(1454), Some("ApexZ".into()), true));
        assert!(!s.note_loot_owner(900, 1454, "ApexZ"), "same owner again changes nothing");

        // A zone load brings the self record, which wins.
        assert!(s.set_local_identity_from_game(2001, Some("ApexZ".into())));
        assert!(!s.note_loot_owner(900, 1454, "ApexZ"));
        assert_eq!(who(&s), (Some(2001), Some("ApexZ".into()), true));
    }

    #[test]
    fn loot_naming_two_of_yours_equally_withdraws_the_guess_until_one_leads() {
        let s = DataStorage::new();
        s.note_party_scope(1454);
        s.note_party_scope(3583);
        s.note_loot_owner(900, 1454, "ApexZ");
        assert!(s.note_loot_owner(901, 3583, "Galaaadriel"), "the guess is withdrawn");
        assert_eq!(who(&s), (None, Some("ApexZ".into()), false));
        assert!(!s.note_loot_owner(900, 1454, "ApexZ"), "the same kill again is no new vote");
        assert_eq!(s.local_player_id(), None);
        assert!(s.note_loot_owner(902, 1454, "ApexZ"), "a second kill leads");
        assert_eq!(who(&s), (Some(1454), Some("ApexZ".into()), true));
    }

    /// Issue #12's two orders: you then a bystander, and a bystander then you.
    #[test]
    fn a_bystanders_loot_never_takes_over_whichever_comes_first() {
        let s = DataStorage::new();
        s.set_local_character_name(Some("PlayerA".into()));
        s.note_party_scope(13978);
        assert!(s.note_loot_owner(1, 13978, "PlayerA"));
        assert!(!s.note_loot_owner(2, 15855, "PlayerB"));
        assert_eq!(s.local_player_id(), Some(13978));

        let s = DataStorage::new();
        s.set_local_character_name(Some("PlayerA".into()));
        s.note_party_scope(13978);
        assert!(!s.note_loot_owner(1, 15855, "PlayerB"));
        assert!(s.note_loot_owner(2, 13978, "PlayerA"));
        assert_eq!(s.local_player_id(), Some(13978));
        assert!(!s.local_identity_from_self_record(), "a loot guess is not the game's own word");
    }

    #[test]
    fn a_strangers_kill_says_nothing_about_who_you_are() {
        // Loot from kills by players nearby reaches you too; the server's
        // `06 38` records, which name only you and your party, tell them apart.
        let s = DataStorage::new();
        s.note_party_scope(14957);
        assert!(!s.note_loot_owner(22965, 11937, "Deityclaire"));
        assert!(s.note_loot_owner(46643, 14957, "Naicha"));
        for mob in [40758, 63645, 74428] {
            assert!(!s.note_loot_owner(mob, 892, "Dandelion"));
        }
        assert_eq!(who(&s), (Some(14957), Some("Naicha".into()), true));
    }

    fn member(slot: u8) -> PartyMember {
        PartyMember { slot, level: 45, gear_score: 3000, combat_power: 39_000, ..Default::default() }
    }

    /// #221: counts of the members besides you and the leader, and how many
    /// are Ready, from the roster and as marks change (2026-12-12 capture's
    /// shape: three Ready when the player joined, the player not leading).
    #[test]
    fn party_ready_counts_the_others_besides_you_and_the_leader() {
        let s = DataStorage::new();
        assert_eq!(s.party_ready(), None, "no party");
        s.set_local_character_name(Some("Me".into()));
        let at = |slot: u8, id: u64, ready: bool| PartyMember { dbid: (1304u64 << 48) | id, ready, ..member(slot) };
        s.set_party_roster_of(
            Some(7),
            vec![
                ("Lead".into(), at(1, 1, false)),
                ("A".into(), at(2, 2, true)),
                ("B".into(), at(3, 3, true)),
                ("C".into(), at(4, 4, false)),
                ("Me".into(), at(5, 5, false)),
            ],
            true,
        );
        s.set_party_leader((1304u64 << 48) | 1);
        let r = s.party_ready().unwrap();
        assert_eq!((r.party, r.leader, r.ready, r.others, r.others_ready), (Some(7), false, false, 3, 2));
        assert!(s.note_member_ready((1304u64 << 48) | 4, true));
        assert!(s.note_self_ready(true));
        let r = s.party_ready().unwrap();
        assert_eq!((r.ready, r.others, r.others_ready), (true, 3, 3));
        assert!(!s.note_member_ready((1304u64 << 48) | 99, true), "nobody of ours");
        // B leaves: the roster without them.
        s.set_party_roster_of(
            Some(7),
            vec![
                ("Lead".into(), at(1, 1, false)),
                ("A".into(), at(2, 2, true)),
                ("C".into(), at(4, 4, true)),
                ("Me".into(), at(5, 5, true)),
            ],
            true,
        );
        let r = s.party_ready().unwrap();
        assert_eq!((r.others, r.others_ready), (2, 2));
        // You lead: the four others count.
        s.set_party_leader((1304u64 << 48) | 5);
        let r = s.party_ready().unwrap();
        assert_eq!((r.leader, r.others, r.others_ready), (true, 3, 2));
    }

    #[test]
    fn party_members_who_have_not_fought_are_shown_for_a_while() {
        let s = DataStorage::new();
        assert!(!s.party_placeholders_wanted(), "no roster yet");
        s.set_party_roster(vec![("Prenses".into(), member(2)), ("adam".into(), member(3))], true);
        assert!(s.party_placeholders_wanted());

        // A reset clears them until the next roster.
        s.hide_party_placeholders();
        assert!(!s.party_placeholders_wanted());
        s.set_party_roster(vec![("Prenses".into(), member(2)), ("adam".into(), member(3))], true);
        assert!(s.party_placeholders_wanted());

        // And they expire: a dungeon party 15 minutes on is not "your party".
        s.inner.write().party_roster_at_ms -= 15 * 60 * 1000;
        assert!(!s.party_placeholders_wanted());
        assert_eq!(s.get_party_members().len(), 2, "the roster itself is kept, for combat power");
    }

    /// A meter started mid-game: the fights go under the server learnt for
    /// the connection, ahead of a party's majority; the game's own word
    /// still wins once it comes (Harvest Manager Moshav, 2026-10-18).
    #[test]
    fn fights_take_the_connection_server_until_the_game_says() {
        let s = DataStorage::new();
        let on = |server: u16| PartyMember { server_id: server, ..member(1) };
        s.set_party_roster(vec![("A".into(), on(2304)), ("B".into(), on(2304)), ("C".into(), on(1307))], true);
        assert_eq!(s.fight_server_id(), 2304, "the party's majority, as before");
        s.note_host_server(1304);
        assert_eq!(s.fight_server_id(), 1304, "the connection's server over the majority");
        assert_eq!(s.own_server(), 0, "never taken as the player's own");
        s.note_self_server(1305);
        assert_eq!(s.fight_server_id(), 1305, "the game's own word wins");
    }

    /// Another party's roster (the finder's, or the leader's next party) is
    /// not word that you left yours: it changes nothing. Your own party's
    /// roster without you still ends it (2026-10-23).
    #[test]
    fn another_partys_roster_leaves_yours_alone() {
        let s = DataStorage::new();
        s.set_local_character_name(Some("Me".into()));
        let ours = || vec![("Lead".into(), member(1)), ("Me".into(), member(2)), ("Tank".into(), member(3))];
        let theirs = vec![("Lead".into(), member(1)), ("Other".into(), member(2))];
        assert!(!s.is_other_party(8, &theirs, true), "no party of yours known yet: as before");
        assert!(!s.is_other_party(7, &ours(), true));
        s.set_party_roster_of(Some(7), ours(), true);
        assert!(s.is_other_party(8, &theirs, true), "a whole roster without you, of another key");
        assert!(!s.is_other_party(8, &theirs, false), "a partial one may have stopped before you");
        let gone = vec![("Lead".into(), member(1)), ("Tank".into(), member(3))];
        assert!(!s.is_other_party(7, &gone, true), "your own party without you");
        s.set_party_roster_of(Some(7), gone, true);
        assert!(s.get_party_members().is_empty(), "you left it");
    }

    /// Members leaving after the boss falls (Vakron, 2026-10-17) keep their
    /// combat power in the fight's later saves, but are no longer the party.
    #[test]
    fn a_fight_keeps_the_stats_of_members_who_have_left() {
        let s = DataStorage::new();
        let three = || vec![("Nyxera".into(), member(1)), ("Alfira".into(), member(2)), ("Sherhana".into(), member(3))];
        s.set_party_roster(three(), true);
        s.set_party_roster(vec![("Nyxera".into(), member(1)), ("Sherhana".into(), member(3))], true);
        assert!(!s.get_party_members().contains_key("Alfira"));
        assert_eq!(s.fight_roster().get("Alfira").map(|m| m.combat_power), Some(39_000));

        // The roster now wins over what a member had before they left.
        s.set_party_roster(vec![("Nyxera".into(), member(1)), ("Sherhana".into(), member(3)), ("Alfira".into(), PartyMember { combat_power: 41_000, ..member(2) })], true);
        assert_eq!(s.fight_roster().get("Alfira").map(|m| m.combat_power), Some(41_000));

        // The party ending keeps them too.
        s.set_party_roster(vec![("Nyxera".into(), member(1))], true);
        assert!(s.get_party_members().is_empty());
        assert_eq!(s.fight_roster().len(), 3);
    }

    fn hit(actor: i32, target: i32, at: i64, damage: i32, dot: bool) -> ParsedDamagePacket {
        let mut p = ParsedDamagePacket::new();
        p.set_actor_id(actor);
        p.set_target_id(target);
        p.set_skill_code(11010000);
        p.set_damage(damage);
        p.set_dot(dot);
        p.set_timestamp(at);
        p
    }

    fn of_class(slot: u8, job: JobClass) -> PartyMember {
        PartyMember { job: Some(job), ..member(slot) }
    }

    /// 64 hits from each of `actors`, taking turns, each using `skills`
    /// distinct skills of the class with skill prefix `prefix`.
    fn fight_together(s: &DataStorage, actors: &[i32], prefix: i32, skills: i32) {
        for i in 0..64 {
            for &actor in actors {
                let mut p = hit(actor, 900, i, 100, false);
                p.set_skill_code(prefix * 1_000_000 + 10_000 + (i as i32 % skills) * 10);
                s.append_damage(p);
            }
        }
    }

    fn fight(s: &DataStorage, actor: i32, prefix: i32, skills: i32) {
        fight_together(s, &[actor], prefix, skills);
    }

    #[test]
    fn a_record_without_a_readable_level_keeps_the_known_one() {
        let s = DataStorage::new();
        s.set_local_identity_from_game(14957, Some("Naicha".into()));
        s.note_self_profile("Naicha", Some(JobClass::Cleric), Some(29));
        s.note_self_profile("Naicha", Some(JobClass::Cleric), None);
        assert_eq!(s.local_profile().level, Some(29));
        s.note_self_profile("Naicha", Some(JobClass::Cleric), Some(30));
        assert_eq!(s.local_profile().level, Some(30), "a level-up replaces it");
        s.note_self_profile("Other", None, None);
        s.set_local_identity_from_game(1, Some("Other".into()));
        assert_eq!(s.local_profile().level, None, "another character starts unknown");
    }

    #[test]
    fn a_character_back_as_a_new_entity_keeps_their_damage() {
        let s = DataStorage::new();
        s.append_nickname_authoritative(101, "Cleric");
        s.append_damage(hit(101, 900, 1_000, 500, false));
        s.append_nickname_authoritative(202, "Cleric");
        s.append_damage(hit(202, 900, 2_000, 300, false));
        let snap = s.get_combat_snapshot();
        let boss = &snap[&900];
        assert!(!boss.actors.contains_key(&101));
        assert_eq!(boss.actors[&202].total_damage, 800, "the earlier hits moved with the name");
        assert_eq!(boss.total_damage, 800);

        // A name a fuzzy rule had put on some id says nothing about whose
        // damage that id dealt, so it is not moved.
        let s = DataStorage::new();
        s.append_damage(hit(303, 900, 1_000, 500, false));
        s.append_nickname(303, "Cleric");
        s.append_nickname_authoritative(404, "Cleric");
        assert!(!s.get_combat_snapshot()[&900].actors.contains_key(&404));
    }

    #[test]
    fn a_zone_change_resets_on_a_replays_clock_before_zero() {
        // A slice replays at offsets from the pull, so its lead-in runs at
        // negative times; "never" must still read as long ago there.
        let s = DataStorage::new();
        crate::clock::set_override(Some(-40_000));
        s.append_damage(hit(5, 900, -40_000, 100, false));
        crate::clock::set_override(Some(-30_000));
        assert!(s.note_zone_change(), "a wipe's teleport in the lead-in clears the pull before");
        crate::clock::set_override(None);
    }

    #[test]
    fn fights_are_on_your_server_else_your_partys() {
        let s = DataStorage::new();
        assert_eq!(s.fight_server_id(), 0, "nothing has said");
        let on = |server: u16| PartyMember { server_id: server, ..member(1) };
        s.set_party_roster(vec![("A".into(), on(2304)), ("B".into(), on(2304)), ("C".into(), on(1307))], true);
        assert_eq!(s.fight_server_id(), 2304, "the party's, by majority");
        s.set_local_identity_from_game(7, Some("C".into()));
        assert_eq!(s.fight_server_id(), 1307, "your own place in the roster");
        s.note_player_server("C", 1304);
        assert_eq!(s.fight_server_id(), 1304, "what your own record says");
        s.note_player_server("C", 99);
        assert_eq!(s.fight_server_id(), 1304, "a value no server has is not taken");
    }

    #[test]
    fn instances_entered_and_left_are_counted_apart_from_open_world_moves() {
        let s = DataStorage::new();
        let open = *OPEN_WORLD_MAPS.iter().next().unwrap();
        s.note_map_load(open);
        let (_, at_start) = s.zone_generations();
        s.note_map_load(open);
        assert_eq!(s.zone_generations().1, at_start, "a teleport in the open world");
        s.note_map_load(610_001);
        assert_eq!(s.zone_generations().1, at_start + 1, "into a dungeon");
        s.note_map_load(610_001);
        assert_eq!(s.zone_generations().1, at_start + 2, "go again: the same dungeon loaded again");
        s.note_map_load(open);
        assert_eq!(s.zone_generations(), (5, at_start + 3), "back to the open world");
    }

    #[test]
    fn a_fight_saved_while_the_game_moves_you_stays_on_your_server() {
        // A cross-server party: you on 2014, two members on 1014. The game
        // moves you (a server change after the boss), own-stats records name
        // a new entity, which drops the local name until the next self record.
        let s = DataStorage::new();
        let on = |server: u16| PartyMember { server_id: server, ..member(1) };
        s.set_party_roster(
            vec![("Me".into(), on(2014)), ("P1".into(), on(1014)), ("P2".into(), on(1014)), ("P3".into(), on(1013))],
            true,
        );
        s.set_local_identity_from_game(4099, Some("Me".into()));
        s.note_player_server("Me", 2014);
        s.note_self_server(2014);
        assert_eq!(s.fight_server_id(), 2014);
        for _ in 0..3 {
            s.note_self_stats(5120);
        }
        assert_eq!(s.local_character_name(), None, "the move drops the name");
        assert_eq!(s.fight_server_id(), 2014, "still your server, not the party's majority");
        s.note_self_server(99);
        assert_eq!(s.fight_server_id(), 2014, "a value no server has is not taken");
        s.note_self_server(0);
        assert_eq!(s.fight_server_id(), 1014, "a tutorial character's record forgets it");
    }

    #[test]
    fn a_logins_combat_power_is_the_character_logged_into() {
        // MattTheHuman, 2026-12-01 22:13: Amadani at 193389 switches to
        // Matthaius; the login sends Matthaius's 56141 four seconds before
        // Matthaius's self record.
        let s = DataStorage::new();
        crate::clock::set_override(Some(1_000_000));
        s.set_local_identity_from_game(13670, Some("Amadani".into()));
        s.note_own_combat_power(193_389);
        crate::clock::set_override(Some(2_000_000));
        s.set_abyss_points(0, 4_500_000, 2_000_000);
        s.note_own_combat_power(56_141);
        assert_eq!(s.local_profile().combat_power, Some(193_389), "not Amadani's");
        crate::clock::set_override(Some(2_004_200));
        assert_eq!(s.local_profile().combat_power, Some(193_389), "still waiting for the self record");
        s.set_local_identity_from_game(8148, Some("Matthaius".into()));
        assert_eq!(s.local_profile().combat_power, Some(56_141), "Matthaius's");
        // A recalculation later is the one playing's at once.
        crate::clock::set_override(Some(2_100_000));
        s.note_own_combat_power(56_200);
        assert_eq!(s.local_profile().combat_power, Some(56_200));
        // A login whose self record never comes: the one named, after the wait.
        crate::clock::set_override(Some(3_000_000));
        s.set_abyss_points(0, 4_500_000, 3_000_000);
        s.note_own_combat_power(57_000);
        crate::clock::set_override(Some(3_000_000 + LOGIN_POWER_CLAIM_MS + 1));
        assert_eq!(s.local_profile().combat_power, Some(57_000));
        crate::clock::set_override(None);
    }

    #[test]
    fn a_login_with_no_abyss_points_first_still_holds_its_combat_power() {
        // #213: switching A -> C, C's login sends `63 E2`, then its combat
        // power with no Abyss Points before it; the self record 6 s later.
        let s = DataStorage::new();
        crate::clock::set_override(Some(1_000_000));
        s.set_local_identity_from_game(6854, Some("A".into()));
        s.note_own_combat_power(110_980);
        crate::clock::set_override(Some(2_000_000));
        s.note_login_start();
        crate::clock::set_override(Some(2_000_234));
        s.note_own_combat_power(176_650);
        assert_eq!(s.local_profile().combat_power, Some(110_980), "not A's");
        crate::clock::set_override(Some(2_006_117));
        s.set_local_identity_from_game(12_082, Some("C".into()));
        assert_eq!(s.local_profile().combat_power, Some(176_650), "C's");
        // Later recalculations, no login in sight: the one playing's.
        crate::clock::set_override(Some(2_100_000));
        s.note_own_combat_power(176_700);
        assert_eq!(s.local_profile().combat_power, Some(176_700));
        crate::clock::set_override(None);
    }

    #[test]
    fn a_switch_drops_a_settings_name_until_the_game_names_the_next() {
        // #213: a meter restarted while playing C, C's name from Settings;
        // switching to B must not file B's gear score on C's sheet.
        let s = DataStorage::new();
        s.set_local_character_name(Some("C".into()));
        for _ in 0..3 {
            s.note_self_stats(10_449);
        }
        assert_eq!(s.local_character_name().as_deref(), Some("C"), "the meter's first id keeps it");
        assert!(!s.name_awaits_game());
        for _ in 0..3 {
            s.note_self_stats(6075);
        }
        assert_eq!(s.local_character_name(), None, "another entity: a switch");
        assert!(s.name_awaits_game(), "the window's or Settings' name is not taken back");
        s.note_own_gear_score(2107);
        assert_eq!(s.local_profile().gear_score, None);
        s.set_local_identity_from_game(6075, Some("B".into()));
        assert!(!s.name_awaits_game());
        assert_eq!(s.local_character_name().as_deref(), Some("B"));
        // A name typed meanwhile is taken.
        for _ in 0..3 {
            s.note_self_stats(7000);
        }
        s.set_typed_character_name(Some("D".into()));
        assert!(!s.name_awaits_game());
        assert_eq!(s.local_character_name().as_deref(), Some("D"));
    }

    #[test]
    fn a_loot_record_does_not_move_a_character_your_self_record_placed() {
        // A Zikel character made on Beritra: loot records name Beritra (#133).
        let s = DataStorage::new();
        s.set_local_identity_from_game(4099, Some("Me".into()));
        s.note_self_record_server("Me", 2302);
        s.note_self_server(2302);
        s.note_player_server("Me", 2308);
        assert_eq!(s.player_server("Me"), 2302);
        // Another character and back: until the self record comes again, the
        // fallback is still where the self record put you.
        s.set_local_identity_from_game(5000, Some("Alt".into()));
        s.set_local_identity_from_game(4099, Some("Me".into()));
        assert_eq!(s.own_server(), 2302);
        s.note_player_server("Ally", 2308);
        assert_eq!(s.player_server("Ally"), 2308, "anyone else's loot record still counts");
    }

    #[test]
    fn a_party_member_is_named_by_class_when_only_one_fits() {
        let s = DataStorage::new();
        s.set_party_roster(
            vec![("Glad".into(), of_class(1, JobClass::Gladiator)), ("Temp".into(), of_class(2, JobClass::Templar))],
            true,
        );
        fight(&s, 101, 11, 6);
        fight(&s, 102, 12, 6);
        assert_eq!(s.get_nickname(101).as_deref(), Some("Glad"));
        assert_eq!(s.get_nickname(102).as_deref(), Some("Temp"));
    }

    #[test]
    fn two_of_a_class_on_either_side_stay_unnamed() {
        // Two Gladiators in the roster, one fighting: either could be them.
        let s = DataStorage::new();
        s.set_party_roster(
            vec![("GladA".into(), of_class(1, JobClass::Gladiator)), ("GladB".into(), of_class(2, JobClass::Gladiator))],
            true,
        );
        fight(&s, 101, 11, 6);
        assert_eq!(s.get_nickname(101), None);

        // One Gladiator in the roster, two with equal rotations fighting.
        let s = DataStorage::new();
        s.set_party_roster(
            vec![("Glad".into(), of_class(1, JobClass::Gladiator)), ("Temp".into(), of_class(2, JobClass::Templar))],
            true,
        );
        fight_together(&s, &[101, 103], 11, 6);
        assert_eq!(s.get_nickname(101), None);
        assert_eq!(s.get_nickname(103), None);

        // Once the other is named by their own spawn, the one left is the match.
        s.append_nickname_authoritative(103, "Stranger");
        fight(&s, 101, 11, 6);
        assert_eq!(s.get_nickname(101).as_deref(), Some("Glad"));
    }

    #[test]
    fn strangers_fighting_alongside_stop_the_match() {
        // Open world: the party's Gladiator plus two players from outside it.
        // Only one is a Gladiator, but with more unnamed players than open
        // roster names the meter cannot know a stranger is not the one.
        let s = DataStorage::new();
        s.set_party_roster(
            vec![("Glad".into(), of_class(1, JobClass::Gladiator)), ("Me".into(), of_class(2, JobClass::Templar))],
            true,
        );
        s.append_nickname_authoritative(100, "Me");
        fight(&s, 100, 12, 6);
        for (actor, prefix) in [(102, 14), (104, 17), (101, 11)] {
            fight(&s, actor, prefix, 6);
        }
        assert_eq!(s.get_nickname(101), None);
    }

    #[test]
    fn a_member_whose_name_is_on_an_entity_is_not_bound_again() {
        let s = DataStorage::new();
        s.append_nickname_authoritative(101, "Glad");
        s.set_party_roster(
            vec![("Glad".into(), of_class(1, JobClass::Gladiator)), ("Temp".into(), of_class(2, JobClass::Templar))],
            true,
        );
        fight(&s, 101, 11, 6);
        fight(&s, 105, 11, 6);
        assert_eq!(s.get_nickname(101).as_deref(), Some("Glad"));
        assert_eq!(s.get_nickname(105), None);
    }

    fn totals(s: &DataStorage, target: i32) -> (i64, i64) {
        let snap = s.get_combat_snapshot();
        let t = &snap[&target];
        (t.total_damage, t.last_damage_time - t.first_damage_time)
    }

    #[test]
    fn on_a_training_dummy_dot_after_the_last_direct_hit_does_not_count() {
        let s = DataStorage::new();
        s.register_training_dummy(500);
        s.append_damage(hit(1454, 500, 1_000, 100, false));
        s.append_damage(hit(1454, 500, 2_000, 50, true));
        assert_eq!(totals(&s, 500), (100, 0), "the tick waits for the next direct hit");

        s.append_damage(hit(1454, 500, 3_000, 100, false));
        assert_eq!(totals(&s, 500), (250, 2_000), "a direct hit brings the tick in");

        // The player stops; their DoT ticks on.
        s.append_damage(hit(1454, 500, 4_000, 50, true));
        s.append_damage(hit(1454, 500, 5_000, 50, true));
        assert_eq!(totals(&s, 500), (250, 2_000), "time ends at the last direct hit");
    }

    /// With a Train time limit, a dummy fight is the player's own: from their
    /// first direct hit, for the limit. Other players' hits never count,
    /// nothing on a dummy counts after it, a boss still does, and only the
    /// refresh starts it again (after which the dummy is still known for one).
    #[test]
    fn damage_numbers_get_your_hits_and_your_summons_only_while_on() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(1454));
        s.append_summon(1454, 7001);
        s.append_damage(hit(1454, 500, 1_000, 100, false));
        assert!(s.take_own_hits().is_empty(), "off: nothing kept");
        s.want_own_hits(true);
        let mut crit = hit(1454, 500, 2_000, 250, false);
        crit.set_specials(vec![SpecialDamage::Critical, SpecialDamage::Back]);
        s.append_damage(crit);
        s.append_damage(hit(7001, 500, 2_100, 40, true));
        s.append_damage(hit(2000, 500, 2_200, 999, false));
        let hits = s.take_own_hits();
        assert_eq!(hits.len(), 2, "yours and your summon's, not another player's");
        assert!(hits[0].crit && hits[0].back && !hits[0].perfect && hits[0].damage == 250);
        assert!(hits[1].dot && hits[1].damage == 40);
        assert!(s.take_own_hits().is_empty(), "taken");
        // Heals: yours and your summon's, not passive regeneration or another's.
        s.append_heal(1454, 17090000, 800, true, 2_300);
        s.append_heal(7001, 17100000, 300, false, 2_400);
        s.append_heal(1454, PASSIVE_REGEN_SKILL, 50, true, 2_500);
        s.append_heal(2000, 17090000, 999, false, 2_600);
        let heals = s.take_own_hits();
        assert_eq!(heals.len(), 2);
        assert!(heals.iter().all(|h| h.heal) && heals[0].dot && heals[0].damage == 800);
        // A potion of yours: a heal, marked as an item's.
        s.append_heal(1454, 2011102, 2_200, true, 2_650);
        let potion = s.take_own_hits();
        assert!(potion.len() == 1 && potion[0].item && potion[0].heal && !potion[0].incoming);
        // A monster's tick on you, which the DoT allowlist leaves out.
        s.note_incoming_dot(9001, 1454, 1604425, 900, 2_660);
        s.note_incoming_dot(9001, 3000, 1604425, 900, 2_661);
        let ticks = s.take_own_hits();
        assert!(ticks.len() == 1 && ticks[0].incoming && ticks[0].dot && !ticks[0].heal && ticks[0].damage == 900);
        // On you: a monster's hit and another player's heal, as incoming.
        s.append_heal_on(2000, 1454, 17090000, 640, true, 2_700);
        s.append_heal_on(2000, 3000, 17090000, 640, true, 2_710);
        let incoming = s.take_own_hits();
        assert_eq!(incoming.len(), 1, "only the heal on you");
        assert!(incoming[0].incoming && incoming[0].heal && incoming[0].damage == 640);
        // A miss of yours or your summon's, even on a target with no fight yet;
        // not another player's, and a resist is not a miss.
        s.append_no_damage_hit(600, 1454, 11010000, NoDamageHit::Miss);
        s.append_no_damage_hit(600, 7001, 11010000, NoDamageHit::Miss);
        s.append_no_damage_hit(600, 2000, 11010000, NoDamageHit::Miss);
        s.append_no_damage_hit(600, 1454, 11010000, NoDamageHit::Resist);
        let misses = s.take_own_hits();
        assert_eq!(misses.len(), 2);
        assert!(misses.iter().all(|h| h.miss && h.damage == 0));
        s.want_own_hits(false);
        s.append_damage(hit(1454, 500, 3_000, 100, false));
        assert!(s.take_own_hits().is_empty());
    }

    /// Kenski (2026-12-11): no floating numbers on players in PvP. A hit
    /// between two players went the party-heal way only.
    #[test]
    fn damage_numbers_get_your_hits_on_players_outside_your_party() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(1454));
        s.append_nickname_authoritative(1454, "Me");
        s.append_nickname_authoritative(2000, "Friend");
        s.append_nickname_authoritative(3000, "Foe");
        s.set_party_roster(vec![("Me".into(), member(1)), ("Friend".into(), member(2))], true);
        // Each known as a player by a player skill of their own.
        for (actor, at) in [(1454, 900), (2000, 910), (3000, 920)] {
            s.append_damage(hit(actor, 500, at, 10, false));
        }
        s.want_own_hits(true);
        s.append_damage(hit(1454, 3000, 1_000, 4_200, false));
        s.append_damage(hit(1454, 2000, 1_100, 800, false));
        s.append_damage(hit(2000, 3000, 1_200, 999, false));
        s.append_damage(hit(1454, 1454, 1_300, 50, false));
        let hits = s.take_own_hits();
        assert_eq!(hits.len(), 1, "yours on the enemy only, not your heal on your party, another's hit or one on you");
        assert!(hits[0].target == 3000 && hits[0].damage == 4_200 && !hits[0].heal && !hits[0].incoming);
    }

    #[test]
    fn train_mode_auto_reset_starts_a_new_dummy_fight_after_a_pause() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(1454));
        s.register_training_dummy(500);
        s.set_train_auto_reset_ms(10_000);
        let total = |s: &DataStorage| s.get_combat_snapshot().get(&500).map(|t| t.total_damage);
        // Not in Train mode: no reset.
        s.append_damage(hit(1454, 500, 0, 100, false));
        s.append_damage(hit(1454, 500, 30_000, 100, false));
        assert_eq!(total(&s), Some(200));
        s.set_train_mode(true);
        s.append_damage(hit(1454, 500, 31_000, 100, false));
        s.append_damage(hit(1454, 500, 40_999, 100, false));
        assert_eq!(total(&s), Some(400), "9.999 s apart: the same fight");
        // A DoT or another player in the pause neither resets nor keeps it going.
        s.append_damage(hit(2000, 500, 45_000, 10, false));
        s.append_damage(hit(1454, 500, 51_000, 100, false));
        assert_eq!(total(&s), Some(100), "10 s after your last hit: a new fight");
        s.set_train_auto_reset_ms(0);
        s.append_damage(hit(1454, 500, 52_000, 100, false));
        assert_eq!(total(&s), Some(200), "off");
    }

    #[test]
    fn the_train_time_limit_ends_a_dummy_fight_until_the_refresh() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(1454));
        s.register_training_dummy(500);
        s.set_train_limit_ms(60_000);
        // Hits from before Train mode: no part of the fight.
        s.append_damage(hit(2000, 500, -20_000, 999, false));
        s.set_train_mode(true);
        assert!(s.get_combat_snapshot().get(&500).is_none(), "Train mode under a limit starts clean");
        s.append_damage(hit(2000, 500, 0, 10, false));
        s.append_damage(hit(1454, 500, 5_000, 100, false));
        s.append_damage(hit(2000, 500, 20_000, 10, false));
        s.append_damage(hit(1454, 500, 30_000, 100, false));
        s.append_damage(hit(1454, 500, 55_000, 100, false));
        s.append_damage(hit(1454, 500, 65_000, 100, false));
        // A second dummy, first hit 15 s in.
        s.register_training_dummy(501);
        s.append_damage(hit(1454, 501, 20_000, 100, false));
        s.append_damage(hit(1454, 501, 45_000, 100, false));
        crate::clock::set_override(Some(65_000));
        assert!(!s.train_limit_reached());
        assert_eq!(totals(&s, 500), (400, 60_000), "the player's first minute, from their first hit, and no one else's");
        s.append_damage(hit(1454, 500, 65_001, 100, false));
        s.append_damage(hit(2000, 500, 70_000, 10, false));
        s.append_damage(hit(1454, 600, 70_000, 100, false));
        assert!(s.train_limit_reached());
        assert_eq!(totals(&s, 500), (400, 60_000), "nothing after it");
        assert_eq!(totals(&s, 501), (200, 60_000), "every dummy's fight the whole minute");
        assert_eq!(totals(&s, 600).0, 100, "not a dummy: counted");

        // An hour later: still over until the refresh.
        s.append_damage(hit(1454, 500, 3_600_000, 100, false));
        assert_eq!(totals(&s, 500).0, 400);
        s.flush();
        s.restart_train_limit();
        assert!(!s.train_limit_reached());
        s.append_damage(hit(2000, 500, 3_650_000, 10, false));
        s.append_damage(hit(1454, 500, 3_660_000, 5, true));
        assert!(s.get_combat_snapshot().get(&500).is_none(), "before the player's first direct hit, nothing");
        s.append_damage(hit(1454, 500, 3_700_000, 100, false));
        crate::clock::set_override(Some(3_740_000));
        assert!(!s.train_limit_reached());
        // The player stops; the minute runs out with no hit after it.
        crate::clock::set_override(Some(3_760_001));
        assert!(s.train_limit_reached());
        assert_eq!(totals(&s, 500), (100, 60_000), "a new minute from the refresh, the time the whole minute");
        s.append_damage(hit(1454, 500, 3_760_002, 1, true));
        s.append_damage(hit(1454, 500, 3_780_000, 100, false));
        assert_eq!(totals(&s, 500), (100, 60_000), "nothing after it");
        crate::clock::set_override(None);
    }

    /// After the time runs out on the clock, the refresh (as `reset_combat`
    /// does it) starts a new timed fight at the next hit.
    #[test]
    fn after_the_time_runs_out_the_refresh_starts_again() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(1454));
        s.register_training_dummy(500);
        s.set_train_limit_ms(30_000);
        s.set_train_mode(true);
        s.append_damage(hit(1454, 500, 1_000, 100, false));
        crate::clock::set_override(Some(40_000));
        assert!(s.train_limit_reached());
        s.append_damage(hit(1454, 500, 45_000, 100, false));
        s.flush();
        s.forget_guessed_nicknames();
        s.hide_party_placeholders();
        s.restart_train_limit();
        crate::clock::set_override(Some(50_000));
        assert!(!s.train_limit_reached());
        s.append_damage(hit(1454, 500, 50_000, 100, false));
        s.append_damage(hit(1454, 500, 55_000, 100, false));
        assert!(!s.train_limit_reached());
        assert_eq!(totals(&s, 500), (200, 5_000));
        crate::clock::set_override(None);
    }

    /// The Train time limit is Train mode's: in the others, everyone's hits
    /// on a dummy count, for as long as they go on.
    #[test]
    fn the_train_time_limit_is_only_for_train_mode() {
        let s = DataStorage::new();
        s.set_local_player_id(Some(1454));
        s.register_training_dummy(500);
        s.set_train_limit_ms(30_000);
        for at in (0..=60_000).step_by(10_000) {
            s.append_damage(hit(1454, 500, at, 100, false));
            s.append_damage(hit(2000, 500, at, 10, false));
        }
        assert_eq!(totals(&s, 500), (770, 60_000));
        assert!(!s.train_limit_on());
        crate::clock::set_override(Some(60_000));
        assert!(!s.train_limit_reached());
        crate::clock::set_override(None);
    }

    #[test]
    fn on_anything_else_every_dot_tick_counts() {
        let s = DataStorage::new();
        s.append_damage(hit(1454, 600, 1_000, 100, false));
        s.append_damage(hit(1454, 600, 2_000, 50, true));
        assert_eq!(totals(&s, 600), (150, 1_000));
    }

    fn with_skill(mut p: ParsedDamagePacket, skill: i32) -> ParsedDamagePacket {
        p.set_skill_code(skill);
        p
    }

    fn dealt(s: &DataStorage, target: i32, actor: i32) -> i64 {
        s.get_combat_snapshot().get(&target).and_then(|t| t.actors.get(&actor)).map_or(0, |a| a.total_damage)
    }

    /// Bodyguard Teegant (NPC 2100079), a Verteron field boss.
    #[cfg(feature = "online")]
    #[test]
    fn a_field_boss_kill_in_the_open_world_is_queued_with_its_time() {
        let s = DataStorage::new();
        s.append_mob(500, 2100079);
        s.mark_entity_dead(500);
        s.mark_entity_dead(500); // the same death again: once
        let events = s.take_boss_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], BossEvent { npc: 2100079, kind: BossEventKind::Killed { .. } }));
        // Not a field boss, or inside a dungeon: nothing.
        s.append_mob(501, 2100080);
        s.mark_entity_dead(501);
        s.set_current_dungeon(600012);
        s.append_mob(502, 2100079);
        s.mark_entity_dead(502);
        assert!(s.take_boss_events().is_empty());
    }

    #[cfg(feature = "online")]
    #[test]
    fn a_fought_boss_goes_every_pass_and_a_reset_is_marked() {
        let s = DataStorage::new();
        s.append_mob(500, 2100079);
        s.append_mob_hp(500, 1000);
        s.set_mob_current_hp(500, 950);
        let t = now_ms();
        let pct = |v: Vec<BossHp>| v.into_iter().map(|h| (h.percent, h.reset)).collect::<Vec<_>>();
        assert_eq!(pct(s.take_boss_hp(t)), vec![(95, false)]);
        // Still being fought but unchanged: not again until a minute has
        // passed since it went (the site uses a repeat once a minute).
        assert!(s.take_boss_hp(t + 3_000).is_empty());
        // Left alone: nothing once the fight has gone quiet.
        assert!(s.take_boss_hp(t + 60_000).is_empty());
        s.set_mob_current_hp(500, 400);
        assert_eq!(pct(s.take_boss_hp(now_ms())), vec![(40, false)]);
        // Kited away and reset: back at full, marked.
        s.set_mob_current_hp(500, 1000);
        assert_eq!(pct(s.take_boss_hp(now_ms())), vec![(100, true)]);
        // Dead: no more HP for it.
        s.mark_entity_dead(500);
        assert!(s.take_boss_hp(now_ms()).is_empty());
        // Its spawn unseen: its max is a guess, so no percentages.
        s.append_mob(501, 2100079);
        s.set_mob_current_hp(501, 800);
        assert!(s.take_boss_hp(now_ms()).is_empty());
    }

    #[test]
    fn damage_taken_and_party_heal_land_on_the_fight_they_belong_to() {
        let s = DataStorage::new();
        // You and a party member, on fifty mobs; mob 830 last.
        for (i, t) in (800..850).filter(|&t| t != 830).chain([830]).enumerate() {
            s.append_mob(t, 1);
            s.append_damage(hit(100, t, 1_000 + i as i64, 500, false));
            s.append_damage(hit(200, t, 1_000 + i as i64, 500, false));
        }
        let taken = |s: &DataStorage, t: i32| s.get_combat_snapshot_light()[&t].actors[&100].damage_received;
        let before_hit = s.damage_generation();
        s.append_damage(with_skill(hit(810, 100, 3_000, 300, false), 1_200_001));
        assert_eq!(taken(&s, 810), 300, "on the fight with the mob that hit you");
        assert!(s.damage_generation() > before_hit, "incoming damage refreshes the live meter");

        // A mob you never hit: the fight you were in last.
        s.append_mob(900, 1);
        s.append_damage(with_skill(hit(900, 100, 3_100, 70, false), 1_200_001));
        assert_eq!(taken(&s, 830), 70);

        s.append_damage(hit(200, 100, 3_200, 400, false));
        let snapshot = s.get_combat_snapshot_light();
        assert_eq!(snapshot[&830].actors[&200].party_heal, 400);
        assert_eq!(snapshot.values().map(|t| t.actors[&200].party_heal).sum::<i64>(), 400);
    }

    #[test]
    fn a_new_player_id_takes_its_fights_with_players_out_of_the_damage() {
        let s = DataStorage::new();
        // Player 100 hits 300 and a mob; 300 is not known as a player yet.
        s.append_mob(900, 1);
        s.append_damage(hit(100, 300, 1_000, 500, false));
        s.append_damage(hit(100, 900, 1_100, 700, false));
        // 400 hits player 100 before anyone knows 400 is one... as a mob would.
        s.append_damage(with_skill(hit(400, 100, 1_150, 60, false), 1_200_001));
        assert!(s.get_combat_snapshot_light().contains_key(&300));
        // 300 uses a class skill: a player, so 100 on 300 was player on player.
        s.append_damage(hit(300, 900, 1_200, 200, false));
        let snapshot = s.get_combat_snapshot_light();
        assert!(!snapshot.contains_key(&300), "100's hits on player 300 went");
        assert_eq!(snapshot[&900].actors[&100].total_damage, 700, "the mob fight stays");
        assert_eq!(snapshot[&900].actors[&300].total_damage, 200);
        assert_eq!(snapshot[&900].total_damage, 900);
    }

    #[test]
    fn open_world_targets_not_hit_for_a_while_are_forgotten() {
        let s = DataStorage::new();
        for t in 800..810 {
            s.append_mob(t, 1);
            s.append_damage(hit(100, t, 1_000 + t as i64, 500, false));
        }
        s.set_current_target(801);
        s.append_damage(hit(100, 900, 100_000, 500, false));
        let kept = |id: i32| id == 805;
        assert_eq!(s.forget_stale_targets(60_000, kept), 8, "all but the current, the kept and the recent");
        let mut left: Vec<i32> = s.get_combat_snapshot_light().into_keys().collect();
        left.sort();
        assert_eq!(left, vec![801, 805, 900]);

        // An instance is left to its zone change.
        s.set_current_dungeon(600012);
        s.append_damage(hit(100, 901, 900_000, 500, false));
        assert_eq!(s.forget_stale_targets(60_000, |_| false), 0);
    }

    #[test]
    fn only_players_and_their_summons_heal() {
        let s = DataStorage::new();
        s.append_mob(22809, 2310171);
        s.append_mob(500, 1);
        s.append_summon(14409, 500);
        s.append_nickname_authoritative(14274, "Templar");
        for (actor, skill) in [(22809, 18_730_003), (500, 16_770_000), (14274, 18_730_003), (14409, 2_011_101)] {
            s.append_heal(actor, skill, 100, true, 0);
        }
        let mut healers: Vec<i32> = s.get_heal_snapshot().into_keys().collect();
        healers.sort();
        assert_eq!(healers, vec![500, 14274, 14409], "the boss is not one");
    }

    #[test]
    fn link_records_link_a_spirit_and_are_not_damage() {
        let s = DataStorage::new();
        s.append_nickname_authoritative(100, "Owner");
        // A spirit with no spawn link hits first; its damage waits under its id.
        s.append_damage(with_skill(hit(500, 900, 1_000, 300, false), 16_010_000));
        assert!(!s.is_summon(500));
        // Spirit to owner.
        s.append_damage(with_skill(hit(500, 100, 1_500, 20, false), 16_990_002));
        assert_eq!(s.get_summon_data().get(&500), Some(&100));
        assert!(s.is_confirmed_summon(500));
        // Owner to spirit.
        s.append_damage(with_skill(hit(100, 501, 1_600, 197, false), 16_770_000));
        assert_eq!(s.get_summon_data().get(&501), Some(&100));

        let snap = s.get_combat_snapshot();
        assert!(!snap.contains_key(&100), "the owner is no target");
        assert!(!snap.contains_key(&501), "nor is the spirit");
        assert_eq!(snap[&900].total_damage, 300);
        assert!(s.get_heal_snapshot().is_empty(), "nor is it healing");
        assert!(!s.is_known_player(500));
    }

    #[test]
    fn a_new_spawn_under_an_id_starts_without_the_old_owner() {
        let s = DataStorage::new();
        s.append_damage(with_skill(hit(500, 100, 1_000, 20, false), 16_990_002));
        s.append_damage(with_skill(hit(500, 900, 1_100, 300, false), 16_010_000));
        // The id comes back as someone else's spirit.
        s.note_summon_spawn(500);
        assert!(!s.is_summon(500));
        assert!(!s.is_confirmed_summon(500));
        assert_eq!(dealt(&s, 900, 100), 300, "the old spirit's damage stays its owner's");
        assert_eq!(dealt(&s, 900, 500), 0);
        s.append_damage(with_skill(hit(500, 200, 2_000, 20, false), 16_990_002));
        s.append_damage(with_skill(hit(500, 900, 2_100, 50, false), 16_010_000));
        assert_eq!(s.get_summon_data().get(&500), Some(&200));
        assert_eq!(dealt(&s, 900, 500), 50);
        assert_eq!(dealt(&s, 900, 100), 300);

        // A player spawn under a summon's id ends the summon too.
        s.note_player_spawn(500);
        assert!(!s.is_summon(500));
        assert_eq!(dealt(&s, 900, 200), 50);
    }

    #[test]
    fn a_link_to_another_owner_keeps_what_the_old_entity_did() {
        // The spawn between the two went unseen.
        let s = DataStorage::new();
        s.append_damage(with_skill(hit(500, 100, 1_000, 20, false), 16_990_002));
        s.append_damage(with_skill(hit(500, 900, 1_100, 300, false), 16_010_000));
        s.append_damage(with_skill(hit(200, 500, 5_000, 197, false), 16_770_000));
        assert_eq!(s.get_summon_data().get(&500), Some(&200));
        assert_eq!(dealt(&s, 900, 100), 300);
        assert_eq!(dealt(&s, 900, 500), 0);
    }

    #[test]
    fn a_summon_using_a_class_skill_is_no_player() {
        let s = DataStorage::new();
        s.register_confirmed_summon_by_id(500, 100);
        s.append_damage(with_skill(hit(500, 900, 1_000, 300, false), 16_010_000));
        assert!(!s.is_known_player(500));
        assert_eq!(s.get_summon_data().get(&500), Some(&100));

        // Spawned as a summon, owner not known yet.
        s.note_summon_spawn(501);
        s.append_damage(with_skill(hit(501, 900, 1_000, 300, false), 16_010_000));
        assert!(!s.is_known_player(501));

        // A link through the summon back to itself is refused.
        s.append_damage(with_skill(hit(100, 500, 1_000, 20, false), 16_990_002));
        assert_eq!(s.get_summon_data().get(&100), None);
    }

    #[test]
    fn summon_links_survive_a_reset() {
        let s = DataStorage::new();
        s.append_damage(with_skill(hit(500, 100, 1_000, 20, false), 16_990_002));
        s.register_confirmed_summon_by_id(501, 100);
        s.note_summon_spawn(502);
        s.flush();
        assert_eq!(s.get_summon_data().get(&500), Some(&100));
        assert_eq!(s.get_summon_data().get(&501), Some(&100));
        assert!(s.get_summon_spawn_ids().contains(&502));
        s.append_damage(with_skill(hit(502, 900, 2_000, 300, false), 16_010_000));
        assert!(!s.is_known_player(502), "still a summon after the reset");

        s.forget_summon_links();
        assert!(s.get_summon_data().is_empty());
    }

    #[test]
    fn a_configured_name_found_in_the_world_is_kept() {
        let s = DataStorage::new();
        s.set_local_character_name(Some("Misti".into()));
        s.append_nickname_authoritative(4099, "Misti");
        assert_eq!(s.local_player_id(), Some(4099));
        assert!(!s.note_loot_owner(900, 1454, "ApexZ"));
        assert_eq!(who(&s), (Some(4099), Some("Misti".into()), false));
    }

    /// A dummy is one whose HP came back up from 1; a mob that died on the
    /// way, or one whose spawn said what it is, is not.
    #[test]
    fn hp_back_up_from_the_floor_marks_a_dummy() {
        let s = DataStorage::new();
        for (id, hp) in [(500, 40_000), (500, 1), (500, 119_700)] {
            s.set_mob_current_hp(id, hp);
        }
        assert!(s.is_hp_reset_dummy(500));

        // Died at the floor; the id later reused by something at full HP.
        s.set_mob_current_hp(501, 1);
        s.mark_entity_dead(501);
        s.set_mob_current_hp(501, 90_000);
        assert!(!s.is_hp_reset_dummy(501));

        // Never at 1: a heal or a phase is not a dummy.
        for hp in [50_000, 20_000, 60_000] {
            s.set_mob_current_hp(502, hp);
        }
        assert!(!s.is_hp_reset_dummy(502));

        // A spawn names the NPC, and the table decides from then on.
        s.append_mob(500, 2_300_401);
        assert!(!s.is_hp_reset_dummy(500));

        s.set_mob_current_hp(503, 1);
        s.set_mob_current_hp(503, 2);
        assert!(s.is_hp_reset_dummy(503));
        s.flush_combat_only();
        assert!(!s.is_hp_reset_dummy(503), "a zone change: ids may name other entities now");
    }

    fn player_hit(s: &DataStorage, actor: i32, target: i32) {
        let mut p = ParsedDamagePacket::new();
        p.set_actor_id(actor);
        p.set_target_id(target);
        p.set_skill_code(13_720_000);
        p.set_damage(100);
        s.append_damage(p);
    }

    /// The reset button forgets damage, and names only a loose scan guessed.
    /// The ones the game stated (spawns, the self record) are not sent again
    /// until everyone respawns, so dropping them left every row an `#id`.
    #[test]
    fn a_reset_keeps_the_names_the_game_stated() {
        let s = DataStorage::new();
        s.set_local_identity_from_game(2737, Some("Mine".into()));
        s.append_nickname_authoritative(2737, "Mine");
        s.append_nickname_authoritative(4227, "Spawned");
        player_hit(&s, 5001, 900);
        s.append_nickname(5001, "Guessed");
        s.set_permanent_nickname(6001, "Typed");
        let generation = s.names_generation();

        s.flush();
        s.forget_guessed_nicknames();
        assert_eq!(s.get_nickname(2737).as_deref(), Some("Mine"));
        assert_eq!(s.get_nickname(4227).as_deref(), Some("Spawned"));
        assert_eq!(s.get_nickname(6001).as_deref(), Some("Typed"));
        assert_eq!(s.get_nickname(5001), None, "a guess goes");
        assert_ne!(s.names_generation(), generation);

        // A local name from a loot record (no self record) is yours, and stays.
        let loot = DataStorage::new();
        loot.note_party_scope(1454);
        player_hit(&loot, 1454, 900);
        loot.append_nickname(1454, "Looter"); // as the parser does with a loot record
        assert!(loot.note_loot_owner(900, 1454, "Looter"));
        loot.forget_guessed_nicknames();
        assert_eq!(loot.get_nickname(1454).as_deref(), Some("Looter"));

        // Loading a replay still starts from nothing.
        s.reset_nicknames();
        assert_eq!(s.get_nickname(4227), None);
    }

    fn own_stats(s: &DataStorage, id: i32, times: usize) {
        for _ in 0..times {
            s.note_self_stats(id);
        }
    }

    /// A zone load whose self record was missed left the meter on the last
    /// zone's entity (2026-10-09: two and a half minutes, a boss fight saved
    /// with your row a masked `#id`). The `4A 36` records about your own stats
    /// name the new entity from the first seconds.
    #[test]
    fn genus_read_before_the_name_is_known_goes_to_the_character_named_next() {
        let s = DataStorage::new();
        let genus = crate::capture::genus::parse(include_bytes!("../capture/genus_sample.bin")).unwrap();
        s.note_genus(genus.clone());
        assert_eq!(s.own_genus(), None, "no character yet");
        s.set_local_character_name(Some("Naicha".into()));
        assert_eq!(s.own_genus(), Some(genus.clone()));
        let (_, who, _) = s.genus_since(0).unwrap();
        assert_eq!(who, "Naicha");
        // Another character's login: not theirs, and a kept one for them
        // is taken.
        s.set_local_character_name(Some("Alt".into()));
        assert_eq!(s.own_genus(), None);
        s.seed_genus("Alt", genus.clone());
        assert_eq!(s.own_genus(), Some(genus));
    }

    #[test]
    fn own_stats_records_follow_you_past_a_missed_self_record() {
        let s = DataStorage::new();
        s.set_local_identity_from_game(4294, Some("Mine".into()));
        s.append_nickname_authoritative(4294, "Mine");
        player_hit(&s, 7001, 900);
        player_hit(&s, 8123, 900); // a party member

        own_stats(&s, 7001, 2);
        s.note_self_stats(4294); // still about the id in force: no streak
        own_stats(&s, 7001, 2);
        assert_eq!(s.local_player_id(), Some(4294), "not on two in a row");
        assert!(s.note_self_stats(7001), "three in a row");
        assert_eq!(s.local_player_id(), Some(7001));
        assert!(s.local_id_from_scope(), "an id without a name, like the 06 38 one");
        assert!(!s.local_identity_from_game());
        assert_eq!(s.local_character_name(), None, "the last character's name is not assumed");
        assert_eq!(s.get_nickname(7001), None);
        assert_eq!(s.get_nickname(4294).as_deref(), Some("Mine"), "the old entity keeps its name");

        // Neither a party member's 06 38 lead nor their loot moves you off it.
        scope(&s, 8123, 200);
        s.note_party_scope(7001);
        assert!(!s.note_loot_owner(900, 8123, "Partner"));
        assert_eq!(s.local_player_id(), Some(7001));
        // Your own loot names you, once it leads.
        s.note_loot_owner(901, 7001, "Mine");
        assert!(s.note_loot_owner(902, 7001, "Mine"));
        assert_eq!((s.local_player_id(), s.local_character_name().as_deref()), (Some(7001), Some("Mine")));

        // And the next self record has the last word.
        s.set_local_identity_from_game(7001, Some("Mine".into()));
        assert!(!s.local_id_from_scope());
        assert!(s.local_identity_from_self_record());
    }

    /// The fight of 2026-10-09: the self record named you on a new entity at
    /// a zone load, and the fight after it was saved with that entity
    /// nameless, masked and not you. Binding the id a window still showed
    /// from before the load does exactly that: the name goes to the old id.
    #[test]
    fn an_old_id_echoed_by_a_window_does_not_take_you_off_your_entity() {
        let s = DataStorage::new();
        s.set_local_identity_from_game(5100, Some("Mine".into()));
        s.append_nickname_authoritative(5100, "Mine");
        // Zone load: a new entity, named by the self record.
        s.set_local_identity_from_game(6200, Some("Mine".into()));
        s.append_nickname_authoritative(6200, "Mine");
        assert_eq!(s.get_nickname(5100), None);

        assert!(!s.ui_may_bind_local_id(5100, false), "an echo of the old id");
        assert!(s.ui_may_bind_local_id(6200, false));
        assert!(s.ui_may_bind_local_id(5100, true), "a typed id is the player's call");

        // What binding it did (bind_local_actor_id before this check)...
        s.set_local_player_id(Some(5100));
        s.set_permanent_nickname(5100, "Mine");
        assert_eq!(s.get_nickname(6200), None, "the failure: your entity loses its name");
        // ...is undone by your own-stats records, which keep naming 6200.
        own_stats(&s, 6200, 3);
        assert_eq!(s.local_player_id(), Some(6200));
    }

    /// A meter started inside a dungeon (2026-12-28): the roster came before
    /// anyone's entity, the window bound your placeholder row (it had your
    /// name) as you, your name moved onto it, and your own row read "4550"
    /// for the whole fight. No placeholder or Others row is anyone.
    #[test]
    fn a_meter_row_is_never_bound_as_you() {
        let s = DataStorage::new();
        for row in [PARTY_ROW_ID_BASE + 2, OTHERS_ROW_ID] {
            assert!(is_meter_row(row as i64));
            assert!(!s.ui_may_bind_local_id(row as i64, false), "the window's echo of row {row}");
            assert!(!s.ui_may_bind_local_id(row as i64, true), "row {row}, even typed: no entity has it");
        }
        assert!(!is_meter_row(9_999_999));
        assert!(s.ui_may_bind_local_id(4550, false));
        assert!(s.ui_may_bind_local_id(9_999_999, true));
    }

    fn scope(s: &DataStorage, id: i32, times: usize) {
        for _ in 0..times {
            s.note_party_scope(id);
        }
    }

    /// A meter opened mid-session knows who you are from the `06 38` records
    /// long before the next zone load or kill: they name you several times a
    /// second, and the players around you not at all.
    #[test]
    fn party_scope_records_name_you_until_the_game_does() {
        let s = DataStorage::new();
        s.set_local_character_name(Some("Remembered".into()));
        player_hit(&s, 2737, 25_839);
        player_hit(&s, 4227, 25_839);
        s.append_mob(25_839, 2_000_001);
        scope(&s, 25_839, 200); // the dummy you hit: not a player
        scope(&s, 2737, 23);
        assert_eq!(s.local_player_id(), None, "not on a handful of records");
        scope(&s, 2737, 1);
        assert_eq!(s.local_player_id(), Some(2737));
        assert!(s.local_id_from_scope());
        assert!(!s.local_identity_from_game());
        assert_eq!(s.get_nickname(2737), None, "no name comes with it");
        assert_eq!(s.local_character_name().as_deref(), Some("Remembered"));

        // The self record has the last word, and the counts no longer matter.
        s.set_local_identity_from_game(12_870, Some("Mine".into()));
        assert!(!s.local_id_from_scope());
        scope(&s, 2737, 200);
        assert_eq!(s.local_player_id(), Some(12_870));
    }

    #[test]
    fn party_scope_records_decide_nothing_without_a_clear_lead() {
        // Older Korean/Taiwanese captures name party members too.
        let s = DataStorage::new();
        player_hit(&s, 101, 900);
        player_hit(&s, 202, 900);
        for _ in 0..40 {
            scope(&s, 101, 3);
            scope(&s, 202, 1);
        }
        assert_eq!(s.local_player_id(), None, "three to one is no lead");
        scope(&s, 101, 40);
        assert_eq!(s.local_player_id(), Some(101), "four to one is");

        // A zone load hands out new ids: the old counts go with them.
        let s = DataStorage::new();
        player_hit(&s, 101, 900);
        scope(&s, 101, 16);
        s.note_map_load(1);
        scope(&s, 101, 16);
        assert_eq!(s.local_player_id(), None);

        // An id chosen in the UI is not overridden.
        let s = DataStorage::new();
        s.set_local_player_id(Some(303));
        player_hit(&s, 101, 900);
        scope(&s, 101, 200);
        assert_eq!(s.local_player_id(), Some(303));
    }

    /// The roster names the party's dungeon, not where the player is
    /// (`dungeon_of_map`). Map ids from captures: 1011 World_L_A layer,
    /// 610073 and 600072 instances, 151007 a non-dungeon instance.
    #[test]
    fn a_stale_roster_does_not_file_open_world_fights_under_the_last_dungeon() {
        // Meter opened mid-session: the roster is all there is.
        let s = DataStorage::new();
        s.set_current_dungeon(600072);
        assert_eq!(s.current_dungeon_id(), 600072);

        // Leave Vakron Sky Island: the load into the open world ends it, and
        // the roster updates the party sends afterwards do not restore it.
        s.note_map_load(1011);
        assert_eq!(s.current_dungeon_id(), 0);
        s.set_current_dungeon(600072);
        assert_eq!(s.current_dungeon_id(), 0, "roster in the open world");

        // Another instance that is no dungeon: none, whatever the roster says.
        s.note_map_load(151007);
        s.set_current_dungeon(600072);
        assert_eq!(s.current_dungeon_id(), 0);

        // A dungeon the roster does not name: the map's.
        s.note_map_load(600011);
        assert_eq!(s.current_dungeon_id(), 600011);
        s.set_current_dungeon(600072);
        assert_eq!(s.current_dungeon_id(), 600011, "the map wins over the roster");

        // An instance outside the dungeon table's range that the roster names.
        s.set_current_dungeon(710001);
        s.note_map_load(710001);
        assert_eq!(s.current_dungeon_id(), 710001);

        // Queued for a dungeon while in the open world, then loaded into it.
        let s = DataStorage::new();
        s.note_map_load(1010);
        s.set_current_dungeon(610073);
        assert_eq!(s.current_dungeon_id(), 0, "queued, not in it yet");
        s.note_map_load(610073);
        assert_eq!(s.current_dungeon_id(), 610073);
        s.note_map_load(610073);
        assert_eq!(s.current_dungeon_id(), 610073, "a teleport inside keeps it");
    }

    /// A character the game names again as a new entity (back in the lobby
    /// after a run, 2026-11-27) takes their healing with them, as their
    /// damage: left on the old id it was a row of its own, "#10230".
    #[test]
    fn healing_follows_a_character_to_their_new_entity() {
        let s = DataStorage::new();
        s.append_nickname_authoritative(10230, "Naicha");
        s.append_heal(10230, 17010000, 5_000, false, 1_000);
        s.append_nickname_authoritative(8620, "Naicha");
        let heals = s.get_heal_totals_in_window(0, 10_000);
        assert_eq!(heals.get(&8620), Some(&5_000));
        assert_eq!(heals.get(&10230), None);
    }

    /// A "no longer in a party" record with no party to clear (no roster,
    /// nobody but you on the meter) leaves your fight alone; with another
    /// player on the meter (an open-world party has no roster), it clears.
    #[test]
    fn leaving_a_party_clears_only_when_there_was_one() {
        let s = DataStorage::new();
        s.note_party_left();
        assert!(!s.take_combat_reset_requested(), "an empty meter");

        s.set_local_player_id(Some(101));
        s.append_nickname_authoritative(101, "Nullception");
        s.append_damage(hit(101, 900, 1_000, 500, false));
        s.register_confirmed_summon_by_id(5_000, 101);
        s.append_damage(hit(5_000, 900, 1_500, 200, false));
        s.note_party_left();
        assert!(!s.take_combat_reset_requested(), "only you, and your summon");
        assert!(s.get_combat_snapshot()[&900].total_damage > 0, "your fight is kept");

        s.append_nickname_authoritative(202, "JinSoul");
        s.append_damage(hit(202, 900, 2_000, 300, false));
        s.note_party_left();
        assert!(s.take_combat_reset_requested(), "an open-world party: someone else on the meter");
    }
    #[test]
    fn a_moved_character_is_filed_under_the_server_its_records_state() {
        // An Israphel player whose id was made on Nemon (#128).
        let s = DataStorage::new();
        s.set_local_identity_from_game(7, Some("Arid".into()));
        // No self record yet: you are on no known server, not a guessed one.
        s.note_player_server("Arid", 2109);
        assert_eq!(s.stated_server("Arid"), Some(0));
        assert_eq!(s.self_record_server(), 0);
        s.note_self_server(2101);
        // A later loot record must not move you back.
        s.note_player_server("Arid", 2109);
        assert_eq!(s.stated_server("Arid"), Some(2101));
        assert_eq!(s.self_record_server(), 2101);
        // Someone else: what a loot record stated, else nothing (the roster's).
        s.note_player_server("Other", 1102);
        assert_eq!(s.stated_server("Other"), Some(1102));
        assert_eq!(s.stated_server("Nobody"), None);
        // Live profiles and reports too, not only saved fights.
        assert_eq!(s.own_server(), 2101);
    }

    #[test]
    fn a_switch_named_by_loot_does_not_inherit_the_last_server() {
        let s = DataStorage::new();
        s.set_local_identity_from_game(7, Some("Arid".into()));
        s.note_self_server(2101);
        // A zone move drops the name; the same character keeps its server.
        s.set_local_identity_from_game(8, Some("Arid".into()));
        assert_eq!(s.self_record_server(), 2101);
        // Another character, named by loot before its own self record.
        s.set_local_identity_from_game(9, Some("Alt".into()));
        assert_eq!(s.self_record_server(), 0);
        assert_eq!(s.stated_server("Alt"), Some(0));
        s.note_self_server(1102);
        assert_eq!(s.own_server(), 1102);
    }

}
