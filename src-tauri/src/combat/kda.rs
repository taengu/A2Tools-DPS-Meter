//! Your kills, assists and deaths against other players, counted.
//!
//! The record that names who killed a player (`04 8D`) comes for every
//! player who dies in range, not only for you. When it names you, that is a
//! kill. When it names someone on your side and you hit the player a moment
//! before, that is an assist: your "hits" take in buffs on players near you,
//! so an ally an enemy killed is no assist (the caller decides the sides).
//! Your own deaths come from the death recap.
//!
//! The Abyss comes with them: the Abyss Points you gain (`points`, with the
//! `amount`, the week's total so far, `week`, and its cap, `limit`) and
//! entering or leaving the Abyss (`zone`, with `abyss`).
//!
//! A kill or assist names the player killed (`Victim`: name, server, class,
//! legion, as their record gave them), for the plugin's history of them.
//! Plugins get them with the `events:kda` permission.

use std::collections::{HashMap, VecDeque};

use serde::Serialize;

/// A hit of yours counts toward an assist this long.
const ASSIST_MS: i64 = 15_000;
/// The same death, as one record read again.
const SAME_DEATH_MS: i64 = 10_000;
/// Events kept for plugins whose window opens later.
const MAX_EVENTS: usize = 50;
/// Targets' last hits kept.
const MAX_TARGETS: usize = 512;
/// The most Abyss Points one update can be told as earned. A bigger jump is
/// another character's total at a login, not a gain.
const MAX_GAIN: u64 = 20_000;
/// The maps of the Abyss: Lower Reshanta (seen in a 2026-11-02 capture),
/// Middle Reshanta (open from 2026-12-30) and Outer Reshanta (map 23,
/// Abyss_Reshanta_D: entered 2026-12-30, its usage time ticket 13 falling 19 s
/// for 19 s inside).
const ABYSS_MAPS: [i32; 3] = [20, 22, 23];

/// Whether a player of `killer` (server) killing one of `victim` (server, if
/// known) is your side winning, for a player of `own`. `pairing` is the
/// game's Abyss pairing (server, side), when it was sent.
///
/// The pairing decides when it names your server: the Abyss can pair two
/// servers of one faction (2026-11-25, Asmodian 2303 against 2304, where a
/// 2303 player's assist went uncounted because both looked like one side).
/// Without it: a killer of your own server who killed someone not of it, or
/// one of your faction (a server's first digit) who killed someone not of it.
pub fn killer_on_your_side(own: u16, killer: u16, victim: Option<u16>, pairing: Option<&[(u16, u8)]>) -> bool {
    if own == 0 {
        return false;
    }
    let side_in = |pairs: &[(u16, u8)], server: u16| pairs.iter().find(|&&(s, _)| s == server).map(|&(_, side)| side);
    if let Some(pairs) = pairing {
        if let Some(mine) = side_in(pairs, own) {
            return side_in(pairs, killer) == Some(mine) && victim.and_then(|v| side_in(pairs, v)) != Some(mine);
        }
    }
    if killer == own && victim != Some(own) {
        return true;
    }
    let faction = |s: u16| (s != 0).then_some(s / 1000);
    faction(killer) == faction(own) && victim.and_then(faction) != faction(own)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Kill,
    Assist,
    Death,
    Points,
    Zone,
}

/// The player a kill or assist was on, as their record gave them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Victim {
    pub name: Option<String>,
    pub server_id: Option<u16>,
    /// "gladiator", "templar", ...
    pub class: Option<&'static str>,
    pub level: Option<u32>,
    pub legion: Option<String>,
    /// Their Abyss rank, 1-19 (see `death_recap::Profile::abyss_grade`).
    pub abyss_grade: Option<u8>,
}

/// One kill, assist or death, as plugins get it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KdaEvent {
    /// When (unix ms).
    pub at: i64,
    /// The event's number, counting from 1: two in the same millisecond
    /// differ by it.
    pub seq: u64,
    pub kind: Kind,
    /// Abyss Points gained (`Points`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<u64>,
    /// Whether the map is the Abyss (`Zone`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abyss: Option<bool>,
    /// The Abyss map entered (`Zone`, `abyss` true): 20, 22 or 23, the Lower,
    /// Middle or Outer Reshanta, whose usage times are tickets 3, 9 and 13.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map: Option<i32>,
    /// The week's Abyss Points so far and their cap (`Points`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub week: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// Who was killed (`Kill`, `Assist`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub victim: Option<Victim>,
}

/// An event of `kind` at `at` with nothing more to it.
fn event(at: i64, kind: Kind) -> KdaEvent {
    KdaEvent { at, seq: 0, kind, amount: None, abyss: None, map: None, week: None, limit: None, victim: None }
}

#[derive(Default)]
pub struct Kda {
    /// Your last hit on each target (time).
    my_hits: HashMap<i32, i64>,
    /// Players already counted as dead, and when.
    told: HashMap<i32, i64>,
    events: VecDeque<KdaEvent>,
    seq: u64,
    /// The Abyss Points total and cap as last sent.
    points: Option<(u64, u64)>,
    /// Whether the last map loaded was the Abyss.
    in_abyss: Option<bool>,
    /// The Abyss map you are on, if you are.
    abyss_map: Option<i32>,
}

impl Kda {
    /// A hit of yours on `target`.
    pub fn note_my_hit(&mut self, target: i32, at: i64) {
        self.my_hits.insert(target, at);
        if self.my_hits.len() > MAX_TARGETS {
            self.my_hits.retain(|_, last| *last >= at - ASSIST_MS);
            if self.my_hits.len() > MAX_TARGETS {
                self.my_hits.clear();
            }
        }
    }

    /// How long before `at` your last hit on `target` was (ms), if you hit it.
    pub fn hit_age(&self, target: i32, at: i64) -> Option<i64> {
        self.my_hits.get(&target).map(|last| at - last)
    }

    /// Player `victim` died at `at`; `by_me` when the record names you,
    /// `ally_killer` when it names someone on your side. Returns what it
    /// counts as, if anything; `who` goes with it.
    pub fn player_died(&mut self, victim: i32, by_me: bool, ally_killer: bool, at: i64, who: Victim) -> Option<Kind> {
        if self.told.get(&victim).is_some_and(|when| (at - when).abs() < SAME_DEATH_MS) {
            return None;
        }
        let kind = if by_me {
            Kind::Kill
        } else if ally_killer && self.my_hits.get(&victim).is_some_and(|last| at - last <= ASSIST_MS && at >= last - 1_000) {
            Kind::Assist
        } else {
            return None;
        };
        self.told.insert(victim, at);
        self.my_hits.remove(&victim);
        if self.told.len() > MAX_TARGETS {
            self.told.retain(|_, when| *when >= at - SAME_DEATH_MS);
        }
        self.push_event(KdaEvent { victim: Some(who), ..event(at, kind) });
        Some(kind)
    }

    /// A player killed you (the death recap has already left out repeats).
    pub fn died(&mut self, at: i64) {
        self.push_event(event(at, Kind::Death));
    }

    /// The week's Abyss Points total and cap the game just sent: told when
    /// either changed, a rise as earned (`amount`). The first, at a login,
    /// and a fall (the weekly reset) only give the week.
    pub fn abyss_points(&mut self, total: u64, limit: u64, at: i64) {
        let before = self.points.replace((total, limit));
        if before == Some((total, limit)) {
            return;
        }
        let amount = before.map(|(b, _)| b).filter(|b| total > *b && total - b <= MAX_GAIN).map(|b| total - b);
        self.push_event(KdaEvent { amount, week: Some(total), limit: Some(limit), ..event(at, Kind::Points) });
    }

    /// A map loaded: told when it is the Abyss and the last was not, or the
    /// other way round, and when it is another of the Abyss's maps (Lower to
    /// Middle Reshanta), with the map: a zone's usage time runs only inside
    /// it, and the game sends it as you leave, not as you come in.
    pub fn map_loaded(&mut self, map_id: i32, at: i64) {
        let abyss = ABYSS_MAPS.contains(&map_id);
        let before = self.in_abyss.replace(abyss);
        let map = abyss.then_some(map_id);
        let moved = abyss && before == Some(true) && self.abyss_map != map;
        self.abyss_map = map;
        if (before != Some(abyss) && (abyss || before.is_some())) || moved {
            self.push_event(KdaEvent { abyss: Some(abyss), map, ..event(at, Kind::Zone) });
        }
    }

    fn push_event(&mut self, mut event: KdaEvent) {
        self.seq += 1;
        event.seq = self.seq;
        self.events.push_back(event);
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
    }

    /// The events made since `seq` was read, and the count to ask with next
    /// time; None when there are none.
    pub fn since(&self, seq: u64) -> Option<(u64, Vec<KdaEvent>)> {
        if self.seq == seq {
            return None;
        }
        let new = (self.seq - seq).min(self.events.len() as u64) as usize;
        Some((self.seq, self.events.iter().skip(self.events.len() - new).cloned().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-25, a 2303 player's log: Asmodian 2303 against Asmodian 2304
    /// in the Abyss. A 2303 killer of a 2304 player is your side, a 2304
    /// killer is not, with the game's pairing or without it.
    #[test]
    fn a_pairing_within_one_faction_has_two_sides() {
        let pairs: &[(u16, u8)] = &[(2304, 1), (2303, 2)];
        for pairing in [Some(pairs), None] {
            assert!(killer_on_your_side(2303, 2303, Some(2304), pairing), "{pairing:?}");
            assert!(killer_on_your_side(2303, 2303, None, pairing), "{pairing:?}");
            assert!(!killer_on_your_side(2303, 2304, Some(2303), pairing), "{pairing:?}");
            assert!(!killer_on_your_side(2303, 2303, Some(2303), pairing), "{pairing:?}");
        }
        // The pairing knows a 2304 killer is not yours even when the
        // victim's server is unknown; the faction guess can't.
        assert!(!killer_on_your_side(2303, 2304, None, Some(pairs)));
    }

    /// Elyos against Asmodians, as before: your faction's killer of one of
    /// theirs, and the pairing's other server on your side.
    #[test]
    fn factions_and_a_cross_faction_pairing() {
        assert!(killer_on_your_side(1304, 1301, Some(2303), None));
        assert!(!killer_on_your_side(1304, 2303, Some(1304), None));
        assert!(!killer_on_your_side(1304, 2303, Some(1301), None));
        let pairs: &[(u16, u8)] = &[(1304, 1), (2303, 2)];
        assert!(killer_on_your_side(1304, 1304, Some(2303), Some(pairs)));
        assert!(!killer_on_your_side(1304, 2303, Some(1304), Some(pairs)));
        // A pairing that leaves your server out (another character's) is
        // no help: the server and faction rules decide.
        let other: &[(u16, u8)] = &[(2304, 1), (2302, 2)];
        assert!(killer_on_your_side(1304, 1304, Some(2304), Some(other)));
        assert!(!killer_on_your_side(0, 1304, Some(2304), None));
    }

    fn died(kda: &mut Kda, victim: i32, by_me: bool, at: i64) -> Option<Kind> {
        kda.player_died(victim, by_me, true, at, Victim::default())
    }

    #[test]
    fn a_record_naming_you_is_a_kill() {
        let mut kda = Kda::default();
        let who = Victim { name: Some("Enemy".into()), server_id: Some(2004), class: Some("ranger"), level: Some(45), legion: None, abyss_grade: Some(12) };
        assert_eq!(kda.player_died(7, true, false, 1_000, who.clone()), Some(Kind::Kill));
        let (seq, events) = kda.since(0).unwrap();
        assert_eq!(seq, 1);
        assert_eq!(events, vec![KdaEvent { seq: 1, victim: Some(who), ..event(1_000, Kind::Kill) }]);
        assert!(kda.since(seq).is_none());
    }

    #[test]
    fn a_player_you_hit_just_before_another_killed_them_is_an_assist() {
        let mut kda = Kda::default();
        kda.note_my_hit(7, 1_000);
        kda.note_my_hit(7, 1_400);
        assert_eq!(died(&mut kda, 7, false, 1_800), Some(Kind::Assist));
    }

    /// Your buff on a player near you, then an enemy killed them: their
    /// death, not your assist.
    #[test]
    fn an_ally_an_enemy_killed_is_no_assist() {
        let mut kda = Kda::default();
        kda.note_my_hit(7, 1_000);
        assert_eq!(kda.player_died(7, false, false, 1_800, Victim::default()), None);
        assert!(kda.since(0).is_none());
    }

    #[test]
    fn a_player_you_never_hit_counts_for_nothing() {
        let mut kda = Kda::default();
        kda.note_my_hit(8, 1_000);
        assert_eq!(died(&mut kda, 7, false, 1_800), None);
        assert!(kda.since(0).is_none());
    }

    #[test]
    fn an_old_hit_is_no_assist() {
        let mut kda = Kda::default();
        kda.note_my_hit(7, 1_000);
        assert_eq!(died(&mut kda, 7, false, 1_000 + ASSIST_MS + 1), None);
    }

    #[test]
    fn the_same_death_read_again_counts_once() {
        let mut kda = Kda::default();
        assert_eq!(died(&mut kda, 7, true, 1_000), Some(Kind::Kill));
        assert_eq!(died(&mut kda, 7, true, 1_050), None);
        // Killed again later is another kill.
        assert_eq!(died(&mut kda, 7, true, 1_000 + SAME_DEATH_MS + 1), Some(Kind::Kill));
        assert_eq!(kda.since(0).unwrap().1.len(), 2);
    }

    #[test]
    fn your_deaths_are_told_with_the_rest_in_order() {
        let mut kda = Kda::default();
        died(&mut kda, 7, true, 1_000);
        kda.died(2_000);
        let (seq, events) = kda.since(1).unwrap();
        assert_eq!(seq, 2);
        assert_eq!(events, vec![KdaEvent { seq: 2, ..event(2_000, Kind::Death) }]);
    }

    #[test]
    fn a_rise_in_the_abyss_points_is_told_as_earned() {
        let mut kda = Kda::default();
        // The first total, at a login, gives the week; the same again is nothing.
        kda.abyss_points(132_456, 3_500_000, 1_000);
        kda.abyss_points(132_456, 3_500_000, 2_000);
        let (seq, events) = kda.since(0).unwrap();
        assert_eq!(events.iter().map(|e| (e.amount, e.week, e.limit)).collect::<Vec<_>>(), vec![(None, Some(132_456), Some(3_500_000))]);
        kda.abyss_points(133_369, 3_500_000, 3_000);
        let (_, events) = kda.since(seq).unwrap();
        assert_eq!(events, vec![KdaEvent { amount: Some(913), week: Some(133_369), limit: Some(3_500_000), seq: 2, ..event(3_000, Kind::Points) }]);
    }

    #[test]
    fn a_lower_or_far_higher_total_is_not_a_gain() {
        let mut kda = Kda::default();
        kda.abyss_points(500, 3_500_000, 1_000);
        kda.abyss_points(100, 3_500_000, 2_000);
        kda.abyss_points(100 + MAX_GAIN + 1, 3_500_000, 3_000);
        kda.abyss_points(100 + MAX_GAIN + 11, 3_500_000, 4_000);
        let amounts: Vec<_> = kda.since(0).unwrap().1.iter().map(|e| e.amount).collect();
        assert_eq!(amounts, vec![None, None, None, Some(10)]);
    }

    #[test]
    fn entering_leaving_and_each_abyss_map_are_told_once() {
        let mut kda = Kda::default();
        kda.map_loaded(1010, 1_000);
        assert!(kda.since(0).is_none());
        kda.map_loaded(20, 2_000);
        kda.map_loaded(20, 2_500); // a teleport within Lower Reshanta
        kda.map_loaded(22, 3_000);
        kda.map_loaded(23, 3_500);
        kda.map_loaded(1010, 4_000);
        let (_, events) = kda.since(0).unwrap();
        let told: Vec<_> = events.iter().map(|e| (e.at, e.abyss, e.map)).collect();
        assert_eq!(told, vec![
            (2_000, Some(true), Some(20)),
            (3_000, Some(true), Some(22)),
            (3_500, Some(true), Some(23)),
            (4_000, Some(false), None),
        ]);
        let json = serde_json::to_value(&events[0]).unwrap();
        assert_eq!((json["kind"].as_str(), json["abyss"].as_bool(), json["map"].as_i64()), (Some("zone"), Some(true), Some(20)));
        assert!(serde_json::to_value(&events[3]).unwrap().get("map").is_none());
    }

    #[test]
    fn a_meter_started_in_the_abyss_hears_it_at_the_first_load() {
        let mut kda = Kda::default();
        kda.map_loaded(20, 1_000);
        assert_eq!(kda.since(0).unwrap().1[0].abyss, Some(true));
    }

    #[test]
    fn two_kills_in_the_same_millisecond_are_two_events() {
        let mut kda = Kda::default();
        died(&mut kda, 7, true, 1_000);
        died(&mut kda, 8, true, 1_000);
        let events = kda.since(0).unwrap().1;
        assert_eq!(events.iter().map(|e| (e.at, e.seq)).collect::<Vec<_>>(), vec![(1_000, 1), (1_000, 2)]);
    }
}
