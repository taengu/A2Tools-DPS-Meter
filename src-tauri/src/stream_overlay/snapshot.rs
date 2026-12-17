//! What the stream overlay shows: the meter's rows, cut down to what a viewer
//! sees on the meter itself.
//!
//! Built from the same `DpsData` the meter window renders (`get_dps_snapshot`),
//! and shaped the way `core.js` / `meter.js` shape it: rows without an id are
//! dropped, duplicate names collapse to the best-known row, the list is sorted
//! by the metric the meter shows (DPS, damage, healing, …), cut to the top N
//! plus the local player, and a row's share is of the damage the displayed
//! rows did. Names show as the meter shows them, except yours, which shows as
//! the streamer chose (`dpsMeter.streamOverlayName`), else as your character
//! name. Beside a name goes what the meter puts there (combat power or gear
//! score, as formatted figures), and only when the meter shows it.
//!
//! How the meter looks (theme, font, bar texture, opacities, the metrics, the
//! title it shows) comes from the meter window itself (`MeterLook`, sent by
//! `core.js` whenever it changes), so the overlay draws what the player sees.

use serde::{Deserialize, Serialize};

use crate::entity::dps_data::DpsData;
use crate::entity::job_class::JobClass;

/// The overlay's view of the meter, sent to OBS as JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OverlaySnapshot {
    /// Shape version, so a page left open across an update can tell.
    pub v: u8,
    /// The meter's title: the boss, dungeon or mode as the meter window
    /// labels it, else the raw target name ("" for none).
    pub target: String,
    /// The meter's target mode (`lastHitByMe`, `bossTargets`, `allTargets`,
    /// `trainTargets`).
    pub mode: String,
    /// Fight length so far, in milliseconds.
    #[serde(rename = "timeMs")]
    pub time_ms: i64,
    /// Target HP left, in percent, when a single target with known HP is tracked.
    pub hp: Option<f64>,
    /// HP left and the most, as the HP bar's right end shows them.
    #[serde(rename = "hpLeft")]
    pub hp_left: i64,
    #[serde(rename = "hpMax")]
    pub hp_max: i64,
    /// How far the target's stagger gauge is worn down, in percent, when known.
    pub stag: Option<f64>,
    /// How the meter looks.
    pub look: MeterLook,
    pub rows: Vec<OverlayRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OverlayRow {
    /// The player's id in this fight, kept here for the companion app's
    /// Details (`/overlay/details`), never sent; 0 for the "others" row.
    #[serde(skip)]
    pub aid: i32,
    /// The name the meter shows; for you, the name chosen for the stream. For
    /// a row still being identified, the number the meter shows in its place.
    pub name: String,
    /// Class key (`gladiator`, `cleric`, …) for the colour and icon; `None`
    /// while the class is not known yet.
    pub cls: Option<&'static str>,
    pub dps: i64,
    /// Total damage.
    pub dmg: i64,
    pub hps: i64,
    /// Total healing.
    pub heal: i64,
    /// Damage taken.
    pub taken: i64,
    /// Stagger gauge points dealt.
    pub stagger: i64,
    /// Share of the displayed rows' damage, in percent, one decimal.
    pub pct: f64,
    /// Place by the shown metric, 1 = most, whatever the order shown.
    pub rank: usize,
    /// The local player.
    pub you: bool,
    /// What the meter shows beside the name ("889k", "2,410", both, or "").
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stat: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub deaths: i32,
    /// A supporter (gold name and crown), when the meter shows supporters.
    #[serde(skip_serializing_if = "is_false")]
    pub sup: bool,
    /// A party member who runs A2Tools too (the "A2" tag).
    #[serde(skip_serializing_if = "is_false")]
    pub a2: bool,
    /// Everyone outside your party on an open-world boss, as one row.
    #[serde(skip_serializing_if = "is_false")]
    pub others: bool,
    /// Not named yet: the page shows it the way the meter does ("#1234").
    #[serde(skip_serializing_if = "is_false")]
    pub ident: bool,
    /// The DPS percentile once the boss is dead (`crate::ranks`), as the
    /// meter shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parse: Option<crate::ranks::Parse>,
    /// With "By CP" chosen, the parse shown is the overall one: no CP known,
    /// or no pool by CP for it (the meter marks it "~", as ~85).
    #[serde(rename = "parseOverall", skip_serializing_if = "is_false")]
    pub parse_overall: bool,
}

fn is_zero(n: &i32) -> bool {
    *n == 0
}
fn is_false(b: &bool) -> bool {
    !*b
}

/// How the meter window looks and what it shows, as `core.js` applied it.
/// Every field is checked (`sanitized`): this is drawn on someone else's PC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MeterLook {
    /// `data-theme` (`aion2`, `ember`, …).
    pub theme: String,
    /// `data-font` (`meter`, `inter`, …).
    pub font: String,
    /// `data-bar-texture`, only when the meter draws one ("" none).
    pub texture: String,
    pub texture_offset: bool,
    /// The texture on your own bar only ("Only apply to my bar").
    pub texture_mine: bool,
    /// Bar opacity and colour strength, in percent.
    pub fill_opacity: f64,
    pub fill_saturation: f64,
    /// Panel and title bar opacity, in percent (title: `None` = the panel's).
    pub window_opacity: f64,
    pub title_opacity: Option<f64>,
    /// Spacing between bars, px (`None` = the layout's own).
    pub bar_gap: Option<f64>,
    /// The title's size, px.
    pub boss_name_size: f64,
    /// The meter's width, CSS px.
    pub width: f64,
    pub slim: bool,
    pub names_bold: bool,
    pub dps_bold: bool,
    pub stat_colours: bool,
    pub deaths: bool,
    /// The rank numbers before the rows (off in the meter's display menu).
    pub rank: bool,
    /// DPS percentiles shown (the meter's setting, in a build that ranks).
    pub parse: bool,
    /// Which: against players of like combat power ("By CP", the default),
    /// else everyone.
    pub parse_cp: bool,
    pub boss_stagger: bool,
    /// The party total in the footer.
    pub total: bool,
    pub round_dps: bool,
    pub dps_suffix: bool,
    /// The metric the rows are sorted and drawn by, and the extra columns.
    pub metric: String,
    pub extras: Vec<String>,
    pub sort_asc: bool,
    /// The title the meter shows ("" = the target's name).
    pub title: String,
    /// Language of the meter window.
    pub lang: String,
}

impl Default for MeterLook {
    fn default() -> Self {
        Self {
            theme: String::new(),
            font: String::new(),
            texture: String::new(),
            texture_offset: false,
            texture_mine: false,
            fill_opacity: 80.0,
            fill_saturation: 100.0,
            window_opacity: 40.0,
            title_opacity: None,
            bar_gap: None,
            boss_name_size: 15.0,
            width: 380.0,
            slim: false,
            names_bold: true,
            dps_bold: true,
            stat_colours: true,
            deaths: false,
            rank: true,
            parse: false,
            parse_cp: true,
            boss_stagger: false,
            total: true,
            round_dps: true,
            dps_suffix: true,
            metric: "dps".into(),
            extras: Vec::new(),
            sort_asc: false,
            title: String::new(),
            lang: String::new(),
        }
    }
}

/// The metrics a row can be sorted and drawn by, as `core.js` names them.
pub const METRICS: [&str; 6] = ["dps", "totalDamage", "damageReceived", "hps", "totalHeal", "stagger"];

/// A token such as a theme id: letters, digits and dashes, short.
fn token(s: &str) -> String {
    let s = s.trim();
    if s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') { s.to_string() } else { String::new() }
}

fn clamp(x: f64, lo: f64, hi: f64, fallback: f64) -> f64 {
    if x.is_finite() { x.clamp(lo, hi) } else { fallback }
}

impl MeterLook {
    /// The look with every field within bounds.
    pub fn sanitized(mut self) -> Self {
        let d = Self::default();
        self.theme = token(&self.theme);
        self.font = token(&self.font);
        self.texture = token(&self.texture);
        self.lang = token(&self.lang);
        self.fill_opacity = clamp(self.fill_opacity, 0.0, 100.0, d.fill_opacity);
        self.fill_saturation = clamp(self.fill_saturation, 0.0, 200.0, d.fill_saturation);
        self.window_opacity = clamp(self.window_opacity, 0.0, 100.0, d.window_opacity);
        self.title_opacity = self.title_opacity.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 100.0));
        self.bar_gap = self.bar_gap.filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 16.0));
        self.boss_name_size = clamp(self.boss_name_size, 8.0, 20.0, d.boss_name_size);
        self.width = clamp(self.width, 200.0, 1600.0, d.width);
        if !METRICS.contains(&self.metric.as_str()) {
            self.metric = "dps".into();
        }
        let metric = self.metric.clone();
        self.extras.retain(|m| METRICS.contains(&m.as_str()) && *m != metric);
        self.extras.dedup();
        self.extras.truncate(METRICS.len());
        self.title = self.title.chars().filter(|c| !c.is_control()).take(160).collect::<String>().trim().to_string();
        self
    }
}

/// The meter settings the overlay follows, so it lists who the meter lists.
#[derive(Debug, Clone)]
pub struct ViewOptions {
    /// `dpsMeter.playerLimit`.
    pub limit: usize,
    /// `dpsMeter.pinMeToTop`.
    pub pin_you: bool,
    /// `dpsMeter.streamOverlayName`: the name to show for you on stream.
    pub your_name: Option<String>,
    /// `dpsMeter.partyStat`: `combatPower`, `gearScore`, `both` or `off`.
    pub party_stat: String,
    /// `dpsMeter.showSupporterColors`.
    pub supporters: bool,
    /// The metric the rows are sorted by, and whether lowest first.
    pub metric: String,
    pub ascending: bool,
}

/// The longest custom name kept, in characters.
const NAME_CHARS: usize = 24;

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            limit: 6,
            pin_you: false,
            your_name: None,
            party_stat: "combatPower".into(),
            supporters: true,
            metric: "dps".into(),
            ascending: false,
        }
    }
}

impl ViewOptions {
    pub fn from_settings(get: impl Fn(&str) -> Option<String>) -> Self {
        let limit = get("dpsMeter.playerLimit")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n >= 1)
            .unwrap_or(10);
        let pin_you = get("dpsMeter.pinMeToTop").as_deref() == Some("true");
        let your_name = get("dpsMeter.streamOverlayName")
            .map(|n| n.trim().chars().filter(|c| !c.is_control()).take(NAME_CHARS).collect::<String>())
            .filter(|n| !n.is_empty());
        let party_stat = get("dpsMeter.partyStat")
            .filter(|s| ["combatPower", "gearScore", "both", "off"].contains(&s.as_str()))
            .unwrap_or_else(|| "combatPower".into());
        let supporters = get("dpsMeter.showSupporterColors").as_deref() != Some("false");
        Self { limit, pin_you, your_name, party_stat, supporters, ..Default::default() }
    }

    /// The metric and order the meter window shows.
    pub fn with_look(mut self, look: &MeterLook) -> Self {
        self.metric = look.metric.clone();
        self.ascending = look.sort_asc;
        self
    }
}

const ALL_CLASSES: [JobClass; 9] = [
    JobClass::Gladiator,
    JobClass::Templar,
    JobClass::Ranger,
    JobClass::Assassin,
    JobClass::Sorcerer,
    JobClass::Cleric,
    JobClass::Elementalist,
    JobClass::Chanter,
    JobClass::Fighter,
];

/// Class key as the overlay page and its icon route name it. The same keys
/// as the Discord activity's art.
pub fn class_key(class: JobClass) -> &'static str {
    match class {
        JobClass::Gladiator => "gladiator",
        JobClass::Templar => "templar",
        JobClass::Ranger => "ranger",
        JobClass::Assassin => "assassin",
        JobClass::Sorcerer => "sorcerer",
        JobClass::Cleric => "cleric",
        JobClass::Elementalist => "spiritmaster",
        JobClass::Chanter => "chanter",
        JobClass::Fighter => "brawler",
    }
}

/// A row's `job` is the Korean class name (`JobClass::class_name`), or
/// "Unknown"/"" before it is known.
fn class_of_job(job: &str) -> Option<JobClass> {
    let job = job.trim();
    ALL_CLASSES.into_iter().find(|c| c.class_name() == job)
}

/// The class icon the meter itself shows, by class key.
pub fn class_icon(key: &str) -> Option<&'static [u8]> {
    Some(match key {
        "gladiator" => include_bytes!("../../../public/assets/검성.png"),
        "templar" => include_bytes!("../../../public/assets/수호성.png"),
        "ranger" => include_bytes!("../../../public/assets/궁성.png"),
        "assassin" => include_bytes!("../../../public/assets/살성.png"),
        "sorcerer" => include_bytes!("../../../public/assets/마도성.png"),
        "cleric" => include_bytes!("../../../public/assets/치유성.png"),
        "spiritmaster" => include_bytes!("../../../public/assets/정령성.png"),
        "chanter" => include_bytes!("../../../public/assets/호법성.png"),
        "brawler" => include_bytes!("../../../public/assets/권성.png"),
        _ => return None,
    })
}

/// 1234567 as "1,234,567", as the meter's `toLocaleString` writes it.
fn grouped(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// The figure beside a name (`meter.js` partyStatText): combat power in
/// thousands ("889k"; below 500 the raw number), gear score in full, or both.
pub fn party_stat_text(combat_power: i64, gear_score: i64, stat: &str) -> String {
    if stat == "off" {
        return String::new();
    }
    let gear = if gear_score > 0 { grouped(gear_score) } else { String::new() };
    if stat == "gearScore" {
        return gear;
    }
    let thousands = (combat_power as f64 / 1000.0).round() as i64;
    let cp = if combat_power <= 0 {
        String::new()
    } else if thousands > 0 {
        format!("{}k", grouped(thousands))
    } else {
        grouped(combat_power)
    };
    if stat == "both" {
        return [cp, gear].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    }
    cp
}

struct Candidate {
    id: i32,
    name: String,
    identified: bool,
    others: bool,
    class: Option<JobClass>,
    dps: i64,
    dmg: i64,
    hps: i64,
    heal: i64,
    taken: i64,
    stagger: i64,
    combat_power: i64,
    gear_score: i64,
    deaths: i32,
    sup: bool,
    a2: bool,
    parse: Option<crate::ranks::Parse>,
    parse_cp: Option<crate::ranks::Parse>,
}

impl Candidate {
    fn metric(&self, metric: &str) -> i64 {
        match metric {
            "totalDamage" => self.dmg,
            "damageReceived" => self.taken,
            "hps" => self.hps,
            "totalHeal" => self.heal,
            "stagger" => self.stagger,
            _ => self.dps,
        }
    }
}

fn whole(x: f64) -> i64 {
    if x.is_finite() { x.trunc() as i64 } else { 0 }
}

pub fn build(dps: &DpsData, opts: ViewOptions, look: &MeterLook) -> OverlaySnapshot {
    // Rows as core.js builds them (`buildRowsFromMapObject`).
    let mut by_name: Vec<Candidate> = Vec::new();
    for (&id, row) in &dps.map {
        if id <= 0 || (!row.dps.is_finite() && row.heal_amount <= 0.0) {
            continue;
        }
        let id_text = id.to_string();
        let identified = !row.nickname.is_empty() && row.nickname != id_text;
        let name = if row.is_others {
            String::new()
        } else if identified {
            row.nickname.clone()
        } else {
            id_text
        };
        let next = Candidate {
            id,
            name,
            identified,
            others: row.is_others,
            class: class_of_job(&row.job),
            dps: whole(row.dps),
            dmg: whole(row.amount),
            hps: whole(row.hps),
            heal: whole(row.heal_amount),
            taken: row.damage_received,
            stagger: row.stagger,
            combat_power: row.combat_power,
            gear_score: row.gear_score as i64,
            deaths: row.deaths.max(0),
            sup: row.is_supporter && opts.supporters,
            a2: row.uses_a2tools,
            parse: row.parse,
            parse_cp: row.parse_cp,
        };
        // One row per name: the one with a class, then a name, then the
        // newer id — the meter's dedupe.
        let score = |c: &Candidate| (c.class.is_some() as u8) * 2 + c.identified as u8;
        match by_name.iter_mut().find(|c| c.name == next.name && c.others == next.others) {
            None => by_name.push(next),
            Some(existing) => {
                let (old, new) = (score(existing), score(&next));
                if new > old || (new == old && next.id > existing.id) {
                    *existing = next;
                }
            }
        }
    }

    let local = dps.local_player_id.and_then(|id| i32::try_from(id).ok());
    let is_you = |c: &Candidate| !c.others && local.is_some_and(|id| id == c.id);

    // Training: the meter shows only the local player.
    if dps.target_mode == "trainTargets" && by_name.iter().any(&is_you) {
        by_name.retain(|c| is_you(c));
    }

    // Place by the metric, most first; ties by id so it does not flicker.
    let metric = opts.metric.as_str();
    by_name.sort_by(|a, b| b.metric(metric).cmp(&a.metric(metric)).then(a.id.cmp(&b.id)));
    let ranks: Vec<(i32, usize)> = by_name.iter().enumerate().map(|(i, c)| (c.id, i + 1)).collect();
    // The order shown (the meter's sort direction).
    if opts.ascending {
        by_name.reverse();
    }

    // Top N, plus the local player when outside it (`getDisplayRows`).
    let limit = opts.limit.max(1);
    let mut shown: Vec<&Candidate> = by_name.iter().take(limit).collect();
    if let Some(you) = by_name.iter().find(|c| is_you(c)) {
        if opts.pin_you {
            shown.retain(|c| !is_you(c));
            shown.insert(0, you);
        } else if !shown.iter().any(|c| is_you(c)) {
            shown.push(you);
        }
    }

    let total: i64 = shown.iter().map(|c| c.dmg.max(0)).sum();
    // The parse the meter shows: by CP when chosen, the overall one where
    // there is none by CP.
    let parse_of = |c: &Candidate| match (look.parse_cp, c.parse_cp) {
        _ if c.others => (None, false),
        (true, Some(p)) => (Some(p), false),
        (true, None) => (c.parse, c.parse.is_some()),
        (false, _) => (c.parse, false),
    };
    let rows = shown
        .into_iter()
        .map(|c| OverlayRow {
            aid: if c.others { 0 } else { c.id },
            name: match &opts.your_name {
                Some(chosen) if is_you(c) => chosen.clone(),
                _ => c.name.clone(),
            },
            cls: c.class.map(class_key),
            dps: c.dps,
            dmg: c.dmg,
            hps: c.hps,
            heal: c.heal,
            taken: c.taken,
            stagger: c.stagger,
            pct: if total > 0 { round1(c.dmg.max(0) as f64 * 100.0 / total as f64) } else { 0.0 },
            rank: ranks.iter().find(|(id, _)| *id == c.id).map(|(_, r)| *r).unwrap_or(0),
            you: is_you(c),
            stat: party_stat_text(c.combat_power, c.gear_score, &opts.party_stat),
            deaths: c.deaths,
            sup: c.sup,
            a2: c.a2 && !is_you(c),
            others: c.others,
            ident: !c.identified && !c.others && !(is_you(c) && opts.your_name.is_some()),
            parse: parse_of(c).0,
            parse_overall: parse_of(c).1,
        })
        .collect();

    let (hp, hp_left) = if dps.target_max_hp > 0 {
        let left = if dps.target_current_hp >= 0 {
            dps.target_current_hp.min(dps.target_max_hp)
        } else {
            (dps.target_max_hp - dps.target_total_damage.max(0)).max(0)
        };
        (Some(round1((left as f64 * 100.0 / dps.target_max_hp as f64).clamp(0.0, 100.0))), left)
    } else {
        (None, 0)
    };
    let stag = (dps.target_stagger_pct.is_finite() && dps.target_stagger_pct >= 0.0)
        .then(|| round1(dps.target_stagger_pct.min(100.0)));

    OverlaySnapshot {
        v: 2,
        target: if look.title.is_empty() { dps.target_name.trim().to_string() } else { look.title.clone() },
        mode: dps.target_mode.clone(),
        time_ms: dps.battle_time.max(0),
        hp,
        hp_left,
        hp_max: dps.target_max_hp.max(0),
        stag,
        look: look.clone(),
        rows,
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::personal_data::PersonalData;

    fn row(nick: &str, job: &str, dps: f64, amount: f64) -> PersonalData {
        let mut p = PersonalData::with_job(nick.to_string(), job.to_string());
        p.dps = dps;
        p.amount = amount;
        p.combat_power = 123_456;
        p
    }

    fn sample() -> DpsData {
        let mut d = DpsData::new();
        d.target_name = " Urugugu ".into();
        d.battle_time = 65_000;
        d.target_max_hp = 1000;
        d.target_total_damage = 250;
        d.local_player_id = Some(3);
        d.map.insert(1, row("Alpha", "검성", 3000.0, 300_000.0));
        d.map.insert(2, row("Bravo", "치유성", 1000.0, 100_000.0));
        d.map.insert(3, row("Me", "Unknown", 2000.0, 200_000.0));
        d.map.insert(-5, row("Ghost", "검성", 9999.0, 1.0));
        d.map.insert(7, row("7", "", 10.0, 1000.0));
        d
    }

    fn build_default(d: &DpsData, opts: ViewOptions) -> OverlaySnapshot {
        build(d, opts, &MeterLook::default())
    }

    #[test]
    fn the_snapshot_json_has_the_overlay_shape_and_nothing_else() {
        let snap = build_default(&sample(), ViewOptions { party_stat: "off".into(), ..Default::default() });
        let json = serde_json::to_value(&snap).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["hp", "hpLeft", "hpMax", "look", "mode", "rows", "stag", "target", "timeMs", "v"]);
        assert_eq!(json["target"], "Urugugu");
        assert_eq!(json["timeMs"], 65_000);
        assert_eq!(json["hp"], 75.0);
        assert_eq!(json["hpLeft"], 750);
        let first = json["rows"][0].as_object().unwrap();
        let mut row_keys: Vec<_> = first.keys().cloned().collect();
        row_keys.sort();
        assert_eq!(row_keys, ["cls", "dmg", "dps", "heal", "hps", "name", "pct", "rank", "stagger", "taken", "you"]);
        // With the party stat off, combat power stays home; ids always do.
        let text = json.to_string();
        assert!(!text.contains("123"), "{text}");
        assert!(!text.contains("combat"));
    }

    #[test]
    fn the_party_stat_shows_as_the_meter_formats_it() {
        let snap = build_default(&sample(), ViewOptions::default());
        assert_eq!(snap.rows[0].stat, "123k");
        assert!(!serde_json::to_string(&snap).unwrap().contains("123456"), "never the raw figure");
        assert_eq!(party_stat_text(889_400, 2410, "both"), "889k · 2,410");
        assert_eq!(party_stat_text(1_234_567, 0, "combatPower"), "1,235k");
        assert_eq!(party_stat_text(420, 0, "combatPower"), "420");
        assert_eq!(party_stat_text(0, 0, "both"), "");
        assert_eq!(party_stat_text(5000, 2410, "gearScore"), "2,410");
        assert_eq!(party_stat_text(5000, 2410, "off"), "");
    }

    #[test]
    fn rows_are_ranked_named_and_shared_like_the_meter() {
        let snap = build_default(&sample(), ViewOptions::default());
        let classes: Vec<_> = snap.rows.iter().map(|r| r.cls).collect();
        // The negative id is dropped.
        assert_eq!(classes, [Some("gladiator"), None, Some("cleric"), None]);
        let names: Vec<_> = snap.rows.iter().map(|r| r.name.as_str()).collect();
        // An unnamed row shows its id, as on the meter.
        assert_eq!(names, ["Alpha", "Me", "Bravo", "7"]);
        assert!(snap.rows[3].ident && !snap.rows[0].ident);
        assert!(snap.rows[1].you && !snap.rows[0].you);
        let ranks: Vec<_> = snap.rows.iter().map(|r| r.rank).collect();
        assert_eq!(ranks, [1, 2, 3, 4]);
        let total: f64 = snap.rows.iter().map(|r| r.pct).sum();
        assert!((total - 100.0).abs() < 0.3, "{total}");
        assert_eq!(snap.rows[0].pct, 49.9);
    }

    #[test]
    fn rows_follow_the_metric_and_order_the_meter_shows() {
        let mut d = sample();
        d.map.get_mut(&2).unwrap().heal_amount = 50_000.0;
        let look = MeterLook { metric: "totalHeal".into(), ..Default::default() }.sanitized();
        let snap = build(&d, ViewOptions::default().with_look(&look), &look);
        assert_eq!(snap.rows[0].name, "Bravo");
        assert_eq!(snap.rows[0].rank, 1);

        let look = MeterLook { sort_asc: true, ..Default::default() };
        let snap = build(&d, ViewOptions::default().with_look(&look), &look);
        let names: Vec<_> = snap.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["7", "Bravo", "Me", "Alpha"]);
        assert_eq!(snap.rows[3].rank, 1, "rank 1 is always the most");
    }

    #[test]
    fn the_player_limit_keeps_the_local_player_and_can_pin_them() {
        let snap = build_default(&sample(), ViewOptions { limit: 1, ..Default::default() });
        let names: Vec<_> = snap.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "Me"]);
        assert_eq!(snap.rows[1].rank, 2, "your real place, past the limit");
        assert_eq!(snap.rows[0].pct, 60.0);

        let snap = build_default(&sample(), ViewOptions { pin_you: true, ..Default::default() });
        assert_eq!(snap.rows[0].name, "Me");
        assert_eq!(snap.rows.len(), 4);
    }

    #[test]
    fn your_name_on_stream_can_be_your_own_choice() {
        let get = |name: &'static str| move |k: &str| (k == "dpsMeter.streamOverlayName").then(|| name.to_string());
        let snap = build_default(&sample(), ViewOptions::from_settings(get("  Twitch\u{7}Tear\n ")));
        let text = serde_json::to_string(&snap).unwrap();
        assert_eq!(snap.rows[1].name, "TwitchTear");
        assert_eq!(snap.rows[0].name, "Alpha", "everyone else keeps the meter's name");
        assert!(!text.contains("\"Me\""), "the character name is replaced");

        let blank = build_default(&sample(), ViewOptions::from_settings(get("   ")));
        assert_eq!(blank.rows[1].name, "Me", "a blank choice keeps your name");
        let long = ViewOptions::from_settings(get("abcdefghijklmnopqrstuvwxyz0123"));
        assert_eq!(long.your_name.as_deref(), Some("abcdefghijklmnopqrstuvwx"));
    }

    #[test]
    fn training_shows_only_the_local_player() {
        let mut d = sample();
        d.target_mode = "trainTargets".into();
        let snap = build_default(&d, ViewOptions::default());
        assert_eq!(snap.rows.len(), 1);
        assert!(snap.rows[0].you);
        assert_eq!(snap.rows[0].pct, 100.0);
    }

    #[test]
    fn duplicate_names_keep_the_row_with_a_class() {
        let mut d = DpsData::new();
        d.map.insert(10, row("Same", "", 5.0, 5.0));
        d.map.insert(4, row("Same", "궁성", 4.0, 4.0));
        let snap = build_default(&d, ViewOptions::default());
        assert_eq!(snap.rows.len(), 1);
        assert_eq!(snap.rows[0].cls, Some("ranger"));
        assert_eq!(snap.hp, None);
    }

    #[test]
    fn badges_follow_the_row_and_the_meter_settings() {
        let mut d = sample();
        let alpha = d.map.get_mut(&1).unwrap();
        alpha.is_supporter = true;
        alpha.uses_a2tools = true;
        alpha.deaths = 2;
        let snap = build_default(&d, ViewOptions::default());
        assert!(snap.rows[0].sup && snap.rows[0].a2);
        assert_eq!(snap.rows[0].deaths, 2);
        let get = |k: &str| (k == "dpsMeter.showSupporterColors").then(|| "false".to_string());
        let snap = build_default(&d, ViewOptions::from_settings(get));
        assert!(!snap.rows[0].sup, "supporter colours turned off");
    }

    #[test]
    fn the_look_is_kept_within_bounds() {
        let look = MeterLook {
            theme: "ember\" onload=x".into(),
            font: "inter".into(),
            fill_opacity: f64::NAN,
            window_opacity: 400.0,
            metric: "secret".into(),
            extras: vec!["hps".into(), "dps".into(), "nope".into()],
            title: format!("Boss\u{0}{}", "x".repeat(400)),
            ..Default::default()
        }
        .sanitized();
        assert_eq!(look.theme, "");
        assert_eq!(look.font, "inter");
        assert_eq!(look.fill_opacity, 80.0);
        assert_eq!(look.window_opacity, 100.0);
        assert_eq!(look.metric, "dps");
        assert_eq!(look.extras, ["hps"]);
        assert_eq!(look.title.chars().count(), 160);
        assert!(!look.title.contains('\u{0}'));
        // The meter's title, when it sent one, is the overlay's.
        let look = MeterLook { title: "Urugugu Lv.45".into(), ..Default::default() };
        assert_eq!(build(&sample(), ViewOptions::default(), &look).target, "Urugugu Lv.45");
    }

    #[test]
    fn every_class_has_an_icon() {
        for class in ALL_CLASSES {
            let icon = class_icon(class_key(class)).unwrap();
            assert!(icon.starts_with(b"\x89PNG"), "{class:?}");
            assert_eq!(class_of_job(class.class_name()), Some(class));
        }
        assert!(class_icon("../secret").is_none());
    }

    #[test]
    fn the_parse_shown_follows_the_meters_choice() {
        let p = |pct| crate::ranks::Parse { pct: Some(pct), n: 50, built_ms: 1, fig: None };
        let mut d = sample();
        d.map.get_mut(&1).unwrap().parse = Some(p(40));
        d.map.get_mut(&1).unwrap().parse_cp = Some(p(80));
        d.map.get_mut(&2).unwrap().parse = Some(p(60));
        let row = |snap: &OverlaySnapshot, name: &str| {
            let r = snap.rows.iter().find(|r| r.name == name).unwrap();
            (r.parse.and_then(|p| p.pct), r.parse_overall)
        };
        let overall = build(&d, ViewOptions::default(), &MeterLook { parse_cp: false, ..Default::default() });
        assert_eq!(row(&overall, "Alpha"), (Some(40), false));
        assert_eq!(row(&overall, "Bravo"), (Some(60), false));
        // By CP, the default.
        let by_cp = build_default(&d, ViewOptions::default());
        assert_eq!(row(&by_cp, "Alpha"), (Some(80), false));
        // None by CP: the overall one, marked.
        assert_eq!(row(&by_cp, "Bravo"), (Some(60), true));
        assert_eq!(row(&by_cp, "Me"), (None, false));
        let json = serde_json::to_value(&by_cp).unwrap();
        assert!(json["rows"].as_array().unwrap().iter().any(|r| r["parseOverall"] == true));
    }
}
