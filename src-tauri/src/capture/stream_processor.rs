use std::collections::HashSet;
use std::sync::Arc;


use crate::combat::data_storage::{DataStorage, DutyOffer, NoDamageHit};
use crate::combat::death_recap::{self, Killer};
use crate::entity::damage_packet::ParsedDamagePacket;
use crate::entity::job_class::JobClass;
use crate::entity::special_damage::{self, SpecialDamage};
use crate::i18n::lookup::{NpcLookup, SkillLookup};

/// VarInt decode result.
#[derive(Debug, Clone, Copy)]
pub struct VarIntResult {
    pub value: i32,
    pub length: i32,
}

impl VarIntResult {
    pub fn invalid() -> Self {
        Self { value: -1, length: -1 }
    }
}

/// Context for resolving a compact skill aggregation packet.
#[derive(Debug, Clone)]
struct PendingCompactSkillContext {
    actor_id: i32,
    skill_raw: i32,
}

/// Bounded set for deduplication: the oldest key goes when it is full. A
/// hash set, with the order kept beside it: a list scanned up to 16 384
/// times per lookup cost a crafted packet a lot (audit L8).
struct BoundedHashSet {
    set: HashSet<String>,
    order: std::collections::VecDeque<String>,
    max_size: usize,
}

impl BoundedHashSet {
    fn new(max_size: usize) -> Self {
        Self {
            set: HashSet::new(),
            order: std::collections::VecDeque::new(),
            max_size,
        }
    }

    fn contains(&self, key: &str) -> bool {
        self.set.contains(key)
    }

    fn insert(&mut self, key: String) -> bool {
        if self.contains(&key) {
            return false;
        }
        if self.order.len() >= self.max_size {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
        self.set.insert(key.clone());
        self.order.push_back(key);
        true
    }
}

/// The core binary protocol parser for AION 2 game packets.
/// Ported exactly from Kotlin StreamProcessor.
pub struct StreamProcessor {
    data_storage: Arc<DataStorage>,
    skill_lookup: Arc<SkillLookup>,
    npc_lookup: Arc<NpcLookup>,
    seen_embedded_hexes: BoundedHashSet,
    dot_damage_skill_ids: HashSet<i32>,
    pending_compact_skill_context: Option<PendingCompactSkillContext>,
    /// When set, override the timestamp on all created packets (for replay mode).
    override_timestamp: Option<i64>,
    /// The game's bytes out of a tunnel's envelope, for a connection that has
    /// one (`capture::tunnel`).
    tunnel: super::tunnel::Unwrapper,
}

/// The `42 36` flag of an entity leaving the world, a spirit unsummoned among
/// others (197 of the 370 in a 2026-10-06 capture were linked spirits).
const DESPAWN_FLAG: i32 = 7;

impl StreamProcessor {
    pub fn new(data_storage: Arc<DataStorage>, skill_lookup: Arc<SkillLookup>, npc_lookup: Arc<NpcLookup>) -> Self {
        Self {
            data_storage,
            skill_lookup,
            npc_lookup,
            seen_embedded_hexes: BoundedHashSet::new(16_384),
            dot_damage_skill_ids: HashSet::new(), // loaded lazily
            pending_compact_skill_context: None,
            override_timestamp: None,
            tunnel: Default::default(),
        }
    }

    pub fn set_dot_skill_ids(&mut self, ids: HashSet<i32>) {
        self.dot_damage_skill_ids = ids;
    }

    /// Set an override timestamp for all packets created by this processor.
    /// Used in replay mode to use capture-time timestamps instead of wall clock.
    ///
    /// This also pins the thread's clock (`crate::clock`), because the processor
    /// is not the only thing that reads "now" while consuming a packet:
    /// `DataStorage` makes idle-reset and zone-reset decisions against it. Those
    /// used to be taken against the replaying machine's wall clock, so a replay
    /// of the same capture could produce different fights depending on when it
    /// was run. The override is thread-local, so a replay on a blocking thread
    /// cannot disturb a live capture running alongside it.
    pub fn set_override_timestamp(&mut self, ts: Option<i64>) {
        self.override_timestamp = ts;
        crate::clock::set_override(ts);
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn set_live_capture_timestamp(&mut self, ts: Option<i64>) {
        self.override_timestamp = ts;
        crate::clock::set_live_capture_time(ts);
    }

    /// Parse as many complete packets as possible from the buffer.
    /// Returns the number of bytes consumed.
    pub fn consume_stream(&mut self, buffer: &[u8]) -> usize {
        // A tunnelled connection: the game's bytes are framed out of its
        // envelope, and the envelope bytes it used are what is consumed.
        if let Some(used) = self.tunnel.feed(buffer) {
            let game = self.tunnel.game().to_vec();
            let framed = self.consume_game(&game);
            self.tunnel.consumed(framed);
            return used;
        }
        self.consume_game(buffer)
    }

    fn consume_game(&mut self, buffer: &[u8]) -> usize {
        // Framing lives in `capture::framing` so the Evidence Slice builder can
        // split a capture the same way this does. See that module.
        let framing = super::framing::walk(buffer);
        let offset = framing.consumed;

        for frame in &framing.frames {
            match frame.kind {
                super::framing::FrameKind::Bundle => {
                    super::framing::new_read();
                    self.unwrap_bundle(frame.payload(buffer), 1);
                }
                super::framing::FrameKind::Packet => {
                    // Bundles carried inside it are opened (identity).
                    super::framing::new_read();
                    self.parse_perfect_packet(frame.bytes(buffer));
                    self.scan_embedded_bundles_for_identity(frame.bytes(buffer));
                }
            }
        }

        // The unconsumed tail (a frame still arriving) is its own region.
        let regions = super::framing::regions(&framing.frames, buffer.len());
        self.scan_records(buffer, &regions);

        offset
    }

    /// The scans for records that sit anywhere in a packet, each run over one
    /// frame (or stretch between frames) at a time, so no record borrows the
    /// next frame's bytes: a `2a 37` record ending `44 36 33 ..`, read on into
    /// the next frame's length `8f 01` and spawn `41 36`, named entity 51 "A"
    /// (2026-10-06). Each scan still runs over all of `data` before the next.
    fn scan_records(&mut self, data: &[u8], regions: &[std::ops::Range<usize>]) {
        // Embedded 04 8D ownership and loot records.
        for r in regions {
            self.scan_for_embedded_04_8d(&data[r.clone()]);
        }
        if data.len() >= 4 {
            self.scan_for_entity_hp(data);
        }
        // Embedded spawn opcodes (40/41/44/45 36). Player spawns (45 36) also
        // sit mid-packet, where parse_summon_packet at the packet front never
        // looks: party members announced only that way stayed unnamed (#id).
        for r in regions {
            self.scan_for_embedded_40_36(&data[r.clone()]);
        }
        // Bind the local player from the account character-select list, which
        // arrives as plaintext (uncompressed) and can land in a standalone packet.
        for r in regions {
            self.scan_char_list_self(&data[r.clone()]);
        }
        // Mask-driven id<->name records: the self record (33 36) and every other
        // player's record (45 36). This is the primary naming source: it covers
        // the already-loaded case where no login char-list is in the capture.
        for r in regions {
            self.scan_masked_identity(&data[r.clone()]);
        }
        // Party roster (names, levels, gear score, combat power).
        for r in regions {
            self.scan_party_roster(&data[r.clone()]);
        }
    }

    /// Who you are, from compressed bundles that sit inside another packet.
    ///
    /// The game sends your self record (`33 36`: name, server, class, level)
    /// on zone loads and then every few minutes, and those later copies arrive
    /// in a bundle carried inside a larger packet, where the framing never
    /// opens it. A meter started mid-session therefore never learned your
    /// level: five copies went unread in one hour of a capture (2026-10-04),
    /// the player levelling 29 to 30 among them. Only identity is read from
    /// these: what else they hold is left as it was, so no fight changes.
    fn scan_embedded_bundles_for_identity(&self, packet: &[u8]) {
        let mut i = 1;
        while i + 8 < packet.len() {
            if packet[i] != 0xFF || packet[i + 1] != 0xFF {
                i += 1;
                continue;
            }
            // `<varint len> FF FF <size u32> <lz4>`, sized as `framing` does.
            let bundle = (1..=3usize).rev().find_map(|n| {
                let at = i.checked_sub(n)?;
                let len = read_varint(packet, at);
                if len.length != n as i32 {
                    return None;
                }
                let end = at + super::framing::frame_size(len.value, len.length)?;
                let data = super::framing::decompress_bundle(packet.get(i..end)?)?;
                Some((end, data))
            });
            match bundle {
                Some((end, data)) => {
                    let walk = super::framing::walk_inner(&data);
                    let regions = super::framing::regions(&walk.frames, data.len());
                    for r in &regions {
                        self.scan_masked_identity(&data[r.clone()]);
                    }
                    for r in &regions {
                        self.scan_party_roster(&data[r.clone()]);
                    }
                    i = end;
                }
                None => i += 1,
            }
        }
    }

    /// `depth` is 1 for a bundle in the stream, one more for each bundle it
    /// sits in. Past `MAX_BUNDLE_DEPTH` it is skipped, as the slice builder does.
    fn unwrap_bundle(&mut self, payload: &[u8], depth: usize) {
        // payload starts at FF FF
        // Format: FF FF (2) + decompressed_size (4 LE) + LZ4 compressed data
        if payload.len() < 7 || depth > super::framing::MAX_BUNDLE_DEPTH {
            return;
        }

        let decompressed = match super::framing::decompress_bundle(payload) {
            Some(d) => d,
            None => return,
        };

        // Walk decompressed data as varint-framed inner packets. The walk lives
        // in `capture::framing` so the Evidence Slice builder splits a bundle
        // exactly the way this does.
        self.pending_compact_skill_context = None;

        let walk = super::framing::walk_inner(&decompressed);
        for frame in &walk.frames {
            match frame.kind {
                super::framing::FrameKind::Bundle => {
                    self.unwrap_bundle(frame.payload(&decompressed), depth + 1);
                }
                super::framing::FrameKind::Packet => {
                    let inner_packet = frame.bytes(&decompressed);
                    if let Some(ctx) = self.extract_pending_compact_skill_context(inner_packet) {
                        self.pending_compact_skill_context = Some(ctx);
                    }
                    self.parse_perfect_packet(inner_packet);
                }
            }
        }

        // The same record scans as a stream gets, over the decompressed data.
        let regions = super::framing::regions(&walk.frames, decompressed.len());
        self.scan_records(&decompressed, &regions);

        self.pending_compact_skill_context = None;
    }

    fn parse_perfect_packet(&mut self, packet: &[u8]) -> bool {
        if packet.len() < 3 {
            return false;
        }

        // A skill going off names its caster's class, before the plugin
        // decoders see the frame: their `"npc"` filter must know a player
        // from a monster at the first cast (see `skill_use`).
        if let Some((caster, skill)) = skill_use(packet) {
            self.data_storage.note_cast(caster, skill);
            // Every field of it, kept for later (`capture::skill_cast`).
            if let Some(cast) = crate::capture::skill_cast::parse(packet) {
                let at = self.override_timestamp.unwrap_or_else(crate::clock::now_ms);
                self.data_storage.keep_cast(at, cast);
            }
        }
        // Plugin decoders (`crate::plugins`); nothing when none is loaded.
        crate::capture::frame_tap::frame(packet);

        // Buffs, debuffs and stats, recorded alongside (see `capture::abnormal`).
        self.data_storage.note_abnormal_packet(packet);
        // Map loads, rosters and spawns, kept for slices of fights long after
        // them.
        self.data_storage.note_entry_packet(packet);

        let parsed_damage = self.parsing_damage(packet, true, false);
        let parsed_ownership = self.parse_summon_ownership_packet(packet);
        let parsed_summon = self.parse_summon_packet(packet);
        let parsed_name = self.parse_actor_name_binding_rules(packet)
            || self.parse_loot_attribution_actor_name(packet)
            || self.parsing_nickname(packet);
        let parsed_hp = self.parse_hp_mp_update_packet(packet);
        self.parse_party_scope_packet(packet);
        self.parse_party_left_packet(packet);
        self.parse_party_join_packet(packet);
        let prefix = read_varint(packet, 0).length;
        if prefix > 0
            && let Some(update) = packet.get(prefix as usize..).and_then(crate::capture::party_requests::parse)
        {
            // Live packet timestamps are pinned PC time. Adjust them to
            // server time for deadlines, and keep replay timestamps as captured.
            let now = crate::capture::party_requests::now_ms();
            self.data_storage.note_party_request(update, now);
        }
        self.parse_ready_packet(packet);
        self.parse_odyle_energy_packet(packet);
        self.parse_subscription_packet(packet);
        self.parse_daily_duty_packet(packet);
        self.parse_shop_and_craft_packet(packet);
        self.parse_kinah_and_abyss_points_packet(packet);
        self.parse_stagger_gauge_packet(packet);
        self.parse_self_stats_packet(packet);
        // The desktop meter's capture follows it; a replay has nothing to follow.
        #[cfg(feature = "desktop")]
        if let Some((ip, port)) = server_move(packet) {
            tracing::info!("server move: the game goes to {ip}:{port}");
            crate::capture::combat_port_detector::announce_port(port);
        }
        if login_start(packet) {
            self.data_storage.note_login_start();
        }
        if let Some((dbid, id)) = login_record(packet) {
            self.data_storage.note_login_record(id);
            if self.data_storage.local_dbid().is_some_and(|previous| previous != dbid) {
                self.data_storage.clear_party_requests();
            }
            self.data_storage.note_local_dbid(dbid);
        }
        self.parse_death_packet(packet);
        self.parse_zone_change_packet(packet);
        self.parse_map_load_packet(packet);
        if let Some(run) = dungeon_state(packet) {
            self.data_storage.note_dungeon_state(run);
        }
        // Timed events' openings, logged to learn their schedule.
        if let Some(line) = timed_event(packet) {
            tracing::info!("Timed event: {line}");
        }
        // What you selected (`capture::target`), for plugins.
        if let Some((target, _)) = crate::capture::target::parse(packet) {
            self.data_storage.note_target(target);
        } else if let Some(gone) = crate::capture::target::left_view(packet) {
            self.data_storage.note_left_view(gone);
        }
        // The server yours is matched against for PvP (Spacetime Rift).
        if let Some(matchup) = crate::capture::matchup::parse(packet) {
            crate::capture::matchup::note(matchup);
        }
        // Your combat power, each time the game works it out again.
        if let Some(cp) = combat_power_update(packet) {
            self.data_storage.note_own_combat_power(cp);
        }
        // Item packets, kept with the combat power changes around them.
        if crate::power_changes::is_item_packet(packet) {
            self.data_storage.note_power_packet(packet);
        }
        // Your gear score, at login and each time it changes (an enhance).
        if let Some(gs) = gear_score_update(packet) {
            self.data_storage.note_own_gear_score(gs);
        }
        // Your skills' levels and specialities, at login and each map load.
        if let Some(levels) = crate::capture::skills::parse_levels(packet) {
            self.data_storage.note_skill_levels(levels);
        }
        // One learnt, levelled or unlearnt between them (a Stigma's points).
        if let Some(change) = crate::capture::skills::parse_change(packet) {
            self.data_storage.note_skill_change(change);
        }
        if let Some(chosen) = crate::capture::skills::parse_specialities(packet) {
            self.data_storage.note_specialities(chosen);
        }
        // Your skill bar, on entering the world (Cooldowns' loadout filter).
        if let Some(record) = crate::capture::quick_slots::parse_record(packet) {
            self.data_storage.note_quick_slots(record);
        }
        // Your titles and wings, as you enter the world.
        if let Some(record) = crate::capture::titles_wings::parse(packet) {
            self.data_storage.note_titles_wings(record);
        }
        // Your Genus, when its window opens (`capture::genus`).
        if let Some(genus) = crate::capture::genus::parse(packet) {
            self.data_storage.note_genus(genus);
        }
        // The field bosses on a map the player opened (boss timers).
        if let Some(map) = crate::capture::boss_map::parse(packet, crate::clock::now_ms()) {
            self.data_storage.note_boss_map(map);
        }
        // A ranking table the player opened.
        if let Some(table) = crate::capture::rankings::parse(packet) {
            self.data_storage.note_ranking(table);
        }
        // Who holds the Abyss artifacts (with the Abyss map, and on entry).
        if let Some(state) = crate::capture::abyss_artifacts::parse(packet) {
            self.data_storage.note_abyss_artifacts(state);
        }
        // Flight power, for the FP timer.
        if let Some(reading) = crate::capture::flight_power::parse(packet) {
            self.data_storage.note_flight_power(reading);
        }
        // Your HP and its maximum, after a whole resource sheet's entries.
        for entry in crate::capture::flight_power::hp_entries(packet) {
            self.data_storage.note_hp_tail(entry);
        }
        // The Black Cloud Merchant's stock, as a tab of the shop is opened.
        if let Some(market) = crate::capture::black_market::parse(packet) {
            self.data_storage.note_black_market(market);
        }
        // Dice Roll loot: an item rolled for, each roll, and who won it.
        if let Some(roll) = crate::capture::loot_rolls::parse(packet) {
            self.data_storage.note_loot_roll(roll);
        }
        // Gathering skills, and what a gather's start decided, for the
        // shared gathering stats.
        if let Some(change) = crate::capture::gathering::skills(packet) {
            self.data_storage.note_gather_skills(change);
        } else if let Some(start) = crate::capture::gathering::start(packet) {
            self.data_storage.note_gather_start(start);
        }
        // The character's bag and personal warehouse: the whole list at
        // login, then each stack that changed.
        if let Some(stacks) = crate::capture::inventory::list(packet) {
            self.data_storage.set_inventory(stacks.into_values(), true);
        } else if let Some(stacks) = crate::capture::inventory::changes(packet) {
            if !stacks.is_empty() {
                self.data_storage.set_inventory(stacks, false);
            }
        }
        // Items gained (pickups, rewards), gathers and drops, for drop rates.
        if let Some(entries) = crate::capture::loot::item_entries(packet) {
            self.data_storage.note_items(&entries);
        } else if let Some(gather) = crate::capture::loot::gather(packet) {
            self.data_storage.note_gather(gather);
        } else if let Some(drops) = crate::capture::loot::drops(packet) {
            self.data_storage.note_drops(&drops);
        } else if let Some(cards) = crate::capture::reward_cards::parse(packet) {
            self.data_storage.note_reward_cards(cards);
        }
        // The Supply Requests boards (at login), for Profiteer.
        if let Some(boards) = crate::capture::supply_requests::parse(packet) {
            self.data_storage.note_supply_requests(boards);
        }

        if !parsed_damage && !parsed_name && !parsed_summon && !parsed_ownership && !parsed_hp {
            self.parse_dot_packet(packet);
        }

        parsed_damage || parsed_name
    }

    // ===== PARTY SCOPE (06 38) =====

    /// `<len> 06 38 <entity_id varint> ...`: a record the server sends about
    /// you and your party only. What it carries is not decoded; who it is
    /// about is what identifies your loot (see `DataStorage::note_party_scope`).
    fn parse_party_scope_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        if offset + 3 >= packet.len() || packet[offset] != 0x06 || packet[offset + 1] != 0x38 {
            return;
        }
        let id = read_varint(packet, offset + 2);
        if id.length > 0 {
            self.data_storage.note_party_scope(id.value);
        }
    }

    // ===== PARTY JOIN (0B 97) =====

    /// `<len> 0B 97 <mask u8> <slot u8> <dbid u64> <name len> <name> ...`:
    /// someone joined your party, their record as a roster has it. The
    /// roster that follows usually names them too, but not always: after
    /// EOxx was kicked from slot 5, BeeG and then Luxvile joined into it and
    /// the rosters after each still had slot 5 empty, so neither ever showed
    /// on the meter (2026-11-27, a lobby party).
    fn parse_party_join_packet(&self, packet: &[u8]) {
        if let Some((name, member)) = party_join(packet) {
            self.data_storage.note_party_join(name, member);
        }
    }

    // ===== READY MARKS (16 97, 15 97) =====

    /// A party member, or you, marked Ready or undid it (`ready_mark`).
    fn parse_ready_packet(&self, packet: &[u8]) {
        match ready_mark(packet) {
            Some(ReadyMark::Member(dbid, ready)) => {
                self.data_storage.note_member_ready(dbid, ready);
            }
            Some(ReadyMark::Own(ready)) => {
                self.data_storage.note_self_ready(ready);
            }
            None => {}
        }
    }

    // ===== PARTY LEFT (13 92, 1D 97) =====

    /// `<len> 13 92 00 00` (an open-world party) or `<len> 1D 97 00 00` (a
    /// dungeon or raid party): you are no longer in a party.
    ///
    /// `13 92` was on leaving an open-world party at 23:39:12 and 23:43:42 on
    /// 2026-10-13 (the second after `1f 92 03`, the last member having gone
    /// at 23:43:12). `1d 97` was on leaving a dungeon party at 00:34:56 and
    /// 00:58:58 and a raid at 03:18:39 on 2026-10-14 (followed by `1b 97` and
    /// the party's key). Neither was in any other capture.
    fn parse_party_left_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        let record = packet.get(offset..);
        if record == Some(&[0x13, 0x92, 0x00, 0x00][..]) || record == Some(&[0x1D, 0x97, 0x00, 0x00][..]) {
            self.data_storage.note_party_left();
        }
    }

    // ===== ODYLE ENERGY (0B 61, 0C 61) =====

    /// The game's entry counts (see `content_entry_at`), Odyle energy among
    /// them: entry id 60000001, `0c 01 87 93 03 <basic> <charged>`. `0b 61`
    /// holds the whole list, at login and after a server transfer, among
    /// other things before it; `0c 61 <count> <entries>` the entries that
    /// changed.
    ///
    /// Seen on 2026-10-14: the list at 03:18:42 (15 basic, 605 charged, after
    /// a raid) and at 21:16:50 (30, 840, at login; the game's tooltip said
    /// 30/840 and 840/2000); a recharge item at 21:24:45 sent
    /// `0c 61 01 0c 01 87 93 03 1e f0 06 01 28 00 00 00` (charged 880).
    fn parse_odyle_energy_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        let whole_list = match packet.get(offset..offset + 2) {
            Some([0x0B, 0x61]) => true,
            Some([0x0C, 0x61]) => false,
            _ => return,
        };
        let body = &packet[offset + 2..];
        let entries = if whole_list { content_counts_in_list(body) } else { content_counts_in_update(body) };
        let energy = entries
            .as_ref()
            .and_then(|e| odyle_energy_in(&e.counts))
            .or_else(|| if whole_list { odyle_energy_in_list(body) } else { None });
        // A whole list that doesn't read still says a character logged in:
        // the last one's counts go, with nothing in their place.
        if entries.is_some() || whole_list {
            let now = self.override_timestamp.unwrap_or_else(crate::clock::now_ms);
            self.data_storage.set_entry_list(entries.unwrap_or_default(), energy, whole_list, now);
        }
    }

    // ===== SUBSCRIPTIONS (3B E3) =====

    /// The account's subscriptions, sent at each login: `3b e3 <count>`, then
    /// per benefit `<benefit u8> <subscription u32> <start u64 ms> <end u64
    /// ms>`, ended ones too. Membership (the game's Subscribe table, id 4;
    /// 1, 3, 5-7 retired versions of it) raises the Odyle energy cap from
    /// 560 to 840 and the Shugo keys' from 12 to 21; 8 is auto-loot only.
    ///
    /// Read 2026-12-01: a member's login listed eight benefits of id 4 ending
    /// 2026-12-03 03:34:33 UTC (the game said 1d 9h left), one of id 8; a
    /// player whose membership had ended listed the same, ended 2026-11-29,
    /// and the game showed 240/560.
    fn parse_subscription_packet(&self, packet: &[u8]) {
        if let Some(ends) = membership_ends_in(packet) {
            self.data_storage.set_membership_ends(ends);
        }
    }

    // ===== DAILY DUTY BOARD (1C 8D, 20 8D, 0D 8D) =====

    /// Daily Duty: the character's daily board of quest offers, and how many
    /// of them were taken today (the game's "Per Server Daily Completion"
    /// n/5: taken ones count, done or not, and giving one up frees it). Each
    /// character has its own board, but the limit is the server's: the sum of
    /// each character's today (5 taken on Nulli, none could be taken on
    /// Nullception). A board not used since a reset still comes, with that
    /// reset (Nullception's of yesterday, all completed): it counts 0. A
    /// login's list drops the last board (`set_content_counts`).
    ///
    /// `1c 8d` is the board, at login and after a server transfer:
    /// `<8 bytes> <count varint>`, then each offer `<offer u32> <quest u32>
    /// <your quest number u32> <u32> <state u8> <rewards n u8>` and n rewards
    /// `<item u32> <count varint> <u8> <u64>`, then the next reset (u64 ms),
    /// a byte and the reset again. State 01 is open, 02 taken, 04
    /// completed (handed in). The game sends the board again at a turn-in. `20 8d 01 00 00 <offer u32> <quest
    /// u32> <your quest number u32>` is an offer taken; `0d 8d 00 00 <your
    /// quest number u32>` a quest given up.
    ///
    /// Seen on 2026-10-24 (Nullception): the board at a transfer with three
    /// taken (the game said 3/5); Defiance II taken as offer 37, quest
    /// 2302143, number 263; Weaken Blades Defenses taken (offer 45, number
    /// 266) and given up 3 s later. At 17:54:26 a turn-in (quest number
    /// 268, after `0f 8d 00 00 0c 01 00 00 ...`) sent the board again at
    /// once: 20 offers, five taken, that one at 04.
    fn parse_daily_duty_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        let body = packet.get(offset + 2..).unwrap_or_default();
        match packet.get(offset..offset + 2) {
            Some([0x1C, 0x8D]) => {
                if let Some((offers, reset_ms)) = daily_duty_board(body) {
                    self.data_storage.set_daily_duty_board(offers, reset_ms);
                } else {
                    // Rare (login, transfer, turn-in): one that doesn't read
                    // as a board is logged, to see how it differs.
                    let hex: String = body.iter().take(64).map(|b| format!("{b:02x}")).collect();
                    tracing::info!("Daily Duty: unreadable board ({} bytes): {hex}", body.len());
                }
            }
            Some([0x20, 0x8D]) if body.len() >= 15 && body[..3] == [0x01, 0x00, 0x00] => {
                let offer = u32::from_le_bytes(body[3..7].try_into().unwrap());
                let quest = u32::from_le_bytes(body[7..11].try_into().unwrap());
                let number = u32::from_le_bytes(body[11..15].try_into().unwrap());
                let now = self.override_timestamp.unwrap_or_else(crate::clock::now_ms);
                self.data_storage.daily_duty_taken(offer, quest, number, now);
            }
            Some([0x0D, 0x8D]) if body.len() >= 6 && body[..2] == [0x00, 0x00] => {
                let number = u32::from_le_bytes(body[2..6].try_into().unwrap());
                self.data_storage.daily_duty_given_up(number);
            }
            _ => {}
        }
    }

    // ===== SHOP LIMITS AND CRAFTS (8E 56, 8F 56, 8F 8D, 8B 8D) =====

    /// The shop's weekly purchase limits and the crafts made, for plugins.
    ///
    /// `8e 56 00 00 <count u8>` then each `<item id u32> <bought u32> <next
    /// reset u64 ms>`: the whole list as the shop opens, or the one bought;
    /// `8f 56` is one such entry alone. `8f 8d` is the crafting window's
    /// recipes as it opens, `00 00 00 00` then sections `<count u8>` of
    /// `<recipe u32> <crafted u32>`; `8b 8d` a craft done, `00 00 01
    /// <recipe u32> 50 05 <recipe u32> ...` with the server's count at 33
    /// and the character's at 37 (a recipe has one or the other).
    ///
    /// Seen on 2026-10-25 (Nulli, Nullception): Buy Odyle Energy (item
    /// 100134) at 20 as the game said 20/20, Buy Rift Stones (100135) 0 then
    /// 1 as one was bought (both weekly, reset Wednesday 07:00 UTC); Odyle
    /// Energy crafts, recipe 32070001 (server-wide, the game's 3/16) going
    /// 1, 2, 3 and 32070002 (each character's, 1/4) going 0 to 1.
    fn parse_shop_and_craft_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        let body = packet.get(offset + 2..).unwrap_or_default();
        match packet.get(offset..offset + 2) {
            Some([0x8E, 0x56]) => {
                // More than one is the shop's whole list (as it opens); one
                // is what was just bought, or a shop with one limit.
                if let Some(limits) = shop_limits(body) {
                    self.data_storage.set_shop_limits(&limits, limits.len() > 1);
                }
            }
            Some([0x8F, 0x56]) => {
                if let Some(limit) = shop_limit_at(body, 0).filter(|_| body.len() == 16) {
                    self.data_storage.set_shop_limits(&[limit], false);
                }
            }
            Some([0x8F, 0x8D]) => {
                if let Some(counts) = craft_list(body) {
                    self.data_storage.set_craft_counts(&counts, true);
                }
            }
            Some([0x8B, 0x8D]) => {
                if let Some(count) = craft_done(body) {
                    self.data_storage.set_craft_counts(&[count], false);
                }
            }
            _ => {}
        }
    }

    // ===== KINAH TODAY AND ABYSS POINTS (A5-A7 FF, A9 FF, AB-AC FF) =====

    /// The Kinah gained today and the week's Abyss Points, for plugins. At a
    /// login or transfer the Abyss Points come just before the list and
    /// again with the self record, the Kinah (`a5`) just after the list;
    /// the Kinah comes again at each gain (`a6`).
    ///
    /// Seen on 2026-10-25 (Nullception): the Abyss Points 50659 of 2000000
    /// as the game said, and Kinah 520, 1017, 1534 as it was picked up (the
    /// game: 1534 of its daily 1000000).
    fn parse_kinah_and_abyss_points_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        let body = packet.get(offset + 2..).unwrap_or_default();
        match packet.get(offset..offset + 2) {
            // Kinah gained today, at login (`a5`) and each gain (`a6`):
            // `<kinah u64> <now u64 ms>`, at most the daily 1000000, the
            // time between 2025 and 2028. A December 2026 build moved this
            // run of opcodes up by one: the gains come as `a7` (297, 583,
            // 825 as picked up, 2026-12-19) and no `a6` or `a5` came in hours
            // of play, so a login's is likely `a6` now. Taken as a gain, it
            // still comes after the login's list (which clears the last
            // character's) and goes to whoever the self record names.
            Some([op @ (0xA5 | 0xA6 | 0xA7), 0xFF]) if body.len() == 16 => {
                let kinah = u64::from_le_bytes(body[..8].try_into().unwrap());
                let at = i64::from_le_bytes(body[8..].try_into().unwrap());
                if kinah <= 1_000_000 && (1_735_689_600_000..1_861_920_000_000).contains(&at) {
                    self.data_storage.set_kinah_today(kinah, at, *op == 0xA5);
                }
            }
            // Abyss Points this week and the week's limit: `<points u64>
            // <limit u64>`.
            Some([0xA9, 0xFF]) if body.len() == 16 => {
                let points = u64::from_le_bytes(body[..8].try_into().unwrap());
                let limit = u64::from_le_bytes(body[8..].try_into().unwrap());
                if (1..=1_000_000_000).contains(&limit) && points <= limit {
                    let now = self.override_timestamp.unwrap_or_else(crate::clock::now_ms);
                    self.data_storage.set_abyss_points(points, limit, now);
                }
            }
            // Since the game's 2026-10-29 build the Abyss Points come as `ab`,
            // not `a9` (its `a9` is two bytes now): the same `<points u64>
            // <limit u64>`, at a login and with every gain (132456 of
            // 2500000, then 133369 for the 913 the game said, 2026-11-02).
            // `ac` since the December 2026 build (72549 of 6000000,
            // 2026-12-19), with no 16-byte `ab` left.
            Some([0xAB | 0xAC, 0xFF]) if body.len() == 16 => {
                let points = u64::from_le_bytes(body[..8].try_into().unwrap());
                let limit = u64::from_le_bytes(body[8..].try_into().unwrap());
                if (1..=1_000_000_000).contains(&limit) && points <= limit {
                    let now = self.override_timestamp.unwrap_or_else(crate::clock::now_ms);
                    self.data_storage.set_abyss_points(points, limit, now);
                    self.data_storage.note_abyss_points_total(points, limit, now);
                }
            }
            _ => {}
        }
    }

    // ===== STAGGER GAUGE (05 E0) =====

    /// A monster's stagger gauge, sent after every hit that takes stagger off
    /// it:
    ///
    /// ```text
    /// <len> 05 E0 <entity varint> 03 01 <max u32 LE> <rest u32 LE> <status u8>   its state
    /// <len> 05 E0 <entity varint> 00 03 02                                         broken
    /// ```
    ///
    /// The gauge counts down: `rest` is what is left. No update ever has
    /// `rest` 0: the break is its own record. `max` is its size
    /// (40 on Transcendent Bakarma in Story mode, solo; 150 on the two
    /// minibosses before it). Who took what off it is `combat::stagger`'s.
    ///
    /// Seen on 2026-10-22 (Global EU, Story mode, solo Templar): 45 records,
    /// all at the top level, none in a bundle (read there all the same,
    /// since bundled packets come through here too). Punishment taking
    /// Bakarma (entity 54651, `fb aa 03`) from 40 to 5:
    /// `14 05e0 fbaa03 0301 28000000 05000000 02`, and Annihilate breaking a
    /// miniboss (24627) at 9 left: `0c 05e0 b3c001 000302`.
    ///
    /// The status byte, as far as three monsters show it: `02` active (the
    /// usual), `03` once as Bakarma's gauge came on at its phase (`02` 150 ms
    /// later), `00` then `01` back at full after a wipe. Once after that reset
    /// came `03 01 3c000000 28000000 00` (max 60, rest 40), not understood.
    /// It is logged; it decides nothing but when a window opens.
    fn parse_stagger_gauge_packet(&self, packet: &[u8]) {
        match stagger_gauge_record(packet) {
            Some(StaggerRecord::Gauge { entity, max, rest, status }) => {
                self.data_storage.note_stagger_gauge(entity, max, rest, status);
            }
            Some(StaggerRecord::Break { entity }) => self.data_storage.note_stagger_break(entity),
            None => {}
        }
    }

    // ===== OWN STATS (4A 36) =====

    /// `<len> 4A 36 <entity_id varint> ...`: a record the server sends about
    /// the local player only (see `DataStorage::note_self_stats`). What it
    /// carries is not decoded.
    fn parse_self_stats_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        if offset + 3 >= packet.len() || packet[offset] != 0x4A || packet[offset + 1] != 0x36 {
            return;
        }
        let id = read_varint(packet, offset + 2);
        if id.length > 0 {
            self.data_storage.note_self_stats(id.value);
        }
    }

    // ===== ZONE CHANGE (23 36) =====

    /// Self/world teleport packet: `<len varint> 23 36 <entity_id varint = 0> <x><y><z> ...`.
    /// This fires once on entering a zone/instance (the local player is teleported in)
    /// and not during combat, so it drives a combat reset — the actual reset is gated
    /// by a lull + debounce in `note_zone_change`, so an in-combat teleport (a boss
    /// knockback/pull) never wipes an active fight. The June 2026 +1 opcode shift moved
    /// the spawn/death family but this position opcode (0x23) is unaffected.
    fn parse_zone_change_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length < 0 {
            return;
        }
        let offset = length_info.length as usize;
        if offset + 2 >= packet.len() {
            return;
        }
        if packet[offset] != 0x23 || packet[offset + 1] != 0x36 {
            return;
        }
        // entity id 0 == the local player being teleported (a zone load), as opposed
        // to another entity's routine position update.
        if packet[offset + 2] != 0x00 {
            return;
        }
        self.data_storage.note_zone_change();
    }

    // ===== MAP LOAD (21 36) =====

    /// `<len> 21 36 <u32 count> <u32 map id> ...`: sent on every zone load,
    /// naming the map from the game's Map table. A teleport inside an instance
    /// names the instance again; leaving names an open-world map. Seen on all
    /// 36 loads in a 2026-10-04 capture, each 52 bytes long.
    fn parse_map_load_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 {
            return;
        }
        let offset = length_info.length as usize;
        if offset + 10 > packet.len() || packet[offset] != 0x21 || packet[offset + 1] != 0x36 {
            return;
        }
        let map_id = parse_u32_le(packet, offset + 6) as i32;
        self.data_storage.note_map_load(map_id);
    }

    // ===== DEATH PACKET (41 36) =====

    fn parse_death_packet(&self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length < 0 {
            return;
        }
        let offset = length_info.length as usize;
        if offset + 1 >= packet.len() {
            return;
        }
        // Death opcode. Pre-2026-06 it was 0x3641 ([0x41,0x36]); the June 2026
        // update shifted the 0x36 spawn/death family by +1, so it is now 0x3642
        // ([0x42,0x36]). Accept both — the flag==3 check below rejects anything
        // that isn't actually a combat death.
        if packet[offset + 1] != 0x36 || (packet[offset] != 0x41 && packet[offset] != 0x42) {
            return;
        }
        let mut pos = offset + 2;

        let entity_info = read_varint(packet, pos);
        if entity_info.length <= 0 {
            return;
        }
        let entity_id = entity_info.value;
        pos += entity_info.length as usize;

        // Skip VarInt (always 0)
        let skip_info = read_varint(packet, pos);
        if skip_info.length <= 0 {
            return;
        }
        pos += skip_info.length as usize;

        // Death flag: 1 = zone-init (entity loaded dead), 3 = combat death,
        // 7 = gone from the world.
        let flag_info = read_varint(packet, pos);
        if flag_info.length <= 0 {
            return;
        }

        if flag_info.value == 3 {
            tracing::trace!("Death event: entity {} killed in combat", entity_id);
            self.data_storage.mark_entity_dead(entity_id);
        }
        // Only under the current opcode: under the old one (`41 36`, now the
        // spawn) a summon's spawn mask can read as flag 7.
        if flag_info.value == DESPAWN_FLAG && packet[offset] == 0x42 {
            self.data_storage.note_despawn(entity_id);
        }
    }

    // ===== DOT PACKET =====

    fn parse_dot_packet(&mut self, packet: &[u8]) {
        let length_info = read_varint(packet, 0);
        if length_info.length < 0 {
            return;
        }
        let offset = length_info.length as usize;

        if packet.len() <= offset + 1 {
            return;
        }
        if packet[offset] != 0x05 || packet[offset + 1] != 0x38 {
            return;
        }
        let mut offset = offset + 2;
        let target_info = read_varint(packet, offset);
        if target_info.length < 0 {
            return;
        }
        offset += target_info.length as usize;

        if offset >= packet.len() {
            return;
        }
        let effect_type = packet[offset] as u32;
        offset += 1;
        // Effect type: 0x02/0x0A = damage; 0x01/0x09 = heal; 0x0B = HoT.
        // 0x00 = status, 0x08 = buff. Exact match, NOT bitmask — 0x0B (HoT) has bit
        // 1 set and would leak through a mask. Damage into a shield adds 0x04
        // (0x06/0x0E), with the absorbing effects after the amount (#94).
        let is_damage = matches!(effect_type, 0x02 | 0x0A | 0x06 | 0x0E);
        let is_heal = effect_type == 0x01 || effect_type == 0x09 || effect_type == 0x0B;
        if !is_damage && !is_heal {
            return;
        }

        let actor_info = read_varint(packet, offset);
        // Damage-on-self is rejected as noise; a self-HEAL is legitimate healing.
        if actor_info.length < 0 || (is_damage && actor_info.value == target_info.value) {
            tracing::debug!("DOT: bad actor or self-damage");
            return;
        }
        offset += actor_info.length as usize;

        let unknown_info = read_varint(packet, offset);
        if unknown_info.length < 0 {
            return;
        }
        offset += unknown_info.length as usize;

        if offset + 4 > packet.len() {
            return;
        }
        let skill_code = parse_u32_le(packet, offset) as i32 / 100;
        offset += 4;

        if !is_valid_skill_code(skill_code) {
            return;
        }

        let amount_info = read_varint(packet, offset);
        if amount_info.length < 0 || amount_info.value <= 0 || amount_info.value > 99_999_999 {
            return;
        }

        if is_heal {
            // Healing done — recorded per healer. No allowlist (the heal effect_type
            // is the gate). HoT = 0x0B. This runs on framed perfect packets only, so
            // there is no embedded over-read into adjacent records (the artifact that
            // produced bogus multi-million single-tick "heals" in offline scans).
            self.data_storage.append_heal_on(
                actor_info.value,
                target_info.value,
                skill_code,
                amount_info.value as i64,
                effect_type == 0x0B,
                self.override_timestamp.unwrap_or_else(crate::clock::now_ms),
            );
            return;
        }

        // Damage DoT: gated by the curated dot-skill allowlist.
        // A tick may have taken stagger, if no hit is waiting for the gauge.
        self.data_storage.note_stagger_hit(target_info.value, actor_info.value, skill_code, true);

        if !self.dot_damage_skill_ids.contains(&skill_code) {
            tracing::trace!("DOT: skill {} not in dot_ids (set size={})", skill_code, self.dot_damage_skill_ids.len());
            // A monster's tick on you still shows in Floating Numbers.
            self.data_storage.note_incoming_dot(
                actor_info.value,
                target_info.value,
                skill_code,
                amount_info.value as i64,
                self.override_timestamp.unwrap_or_else(crate::clock::now_ms),
            );
            return;
        }

        let mut pdp = ParsedDamagePacket::new();
        if let Some(ts) = self.override_timestamp {
            pdp.set_timestamp(ts);
        }
        pdp.set_dot(true);
        pdp.set_target_id(target_info.value);
        pdp.set_actor_id(actor_info.value);
        pdp.set_skill_code(skill_code);
        pdp.set_damage(amount_info.value);

        if pdp.actor_id() != pdp.target_id() {
            self.data_storage.append_damage(pdp);
        }
    }

    // ===== HP/MP UPDATE =====

    fn parse_hp_mp_update_packet(&self, packet: &[u8]) -> bool {
        let length_info = read_varint(packet, 0);
        if length_info.length < 0 {
            return false;
        }
        let offset = length_info.length as usize;
        if offset + 1 >= packet.len() {
            return false;
        }
        if packet[offset] != 0x1B || packet[offset + 1] != 0x92 {
            return false;
        }

        let mut pos = offset + 2;
        let actor_info = read_varint(packet, pos);
        if actor_info.length <= 0 || actor_info.value < 100 || actor_info.value > 9_999_999 {
            return false;
        }
        let actor_id = actor_info.value;
        pos += actor_info.length as usize;

        let hp_info = read_varint(packet, pos);
        if hp_info.length <= 0 {
            return false;
        }
        pos += hp_info.length as usize;

        let hp_max_info = read_varint(packet, pos);
        if hp_max_info.length <= 0 || hp_max_info.value <= 0 || hp_max_info.value > 50_000_000 {
            return false;
        }

        // Always store HP — the entity may not be in mob_data yet if spawn
        // packet arrived before the capture started
        self.data_storage.append_mob_hp(actor_id, hp_max_info.value as i64);
        // A party member's HP reaching 0 is how their death shows (Details'
        // DPS chart marks it).
        self.data_storage.note_hp(actor_id, hp_info.value);

        true
    }

    // ===== SUMMON OWNERSHIP (04 8D) =====

    fn parse_summon_ownership_packet(&self, packet: &[u8]) -> bool {
        let Some((summon_id, owner_id, name)) = ownership_at_front(packet) else {
            return false;
        };

        // Only link confirmed summons
        if self.data_storage.is_confirmed_summon(summon_id) {
            self.data_storage.append_summon(owner_id, summon_id);
        }

        // Name field after owner ID
        if let Some((start, len)) = name {
            self.register_utf8_nickname(packet, owner_id, start, len);
        }

        true
    }

    // ===== EMBEDDED 04 8D SCAN =====

    // ===== LIVE ENTITY HP (8D <id> 02 01 00 <u32 LE current HP>) =====

    /// Live current-HP feed. Combat packets embed, per affected entity, a record
    /// `8D <entityId varint> <disc 3 bytes> <u32 LE current HP> 00 00 00 00`, where
    /// `disc` is `02 01 00` for NPCs/mobs and `01 01 01` for the local player. We
    /// capture the NPC readings so the boss bar can show REAL current HP — it
    /// declines as the boss is hit and jumps back up on a heal/phase reset (a
    /// Training Scarecrow floors at 1 then resets to full). Max HP is not in this
    /// record; it comes from the spawn packet or the observed peak (see
    /// `set_mob_current_hp`). The `02` discriminator keeps the player's own
    /// `01 01 01` record out of the mob HP store.
    fn scan_for_entity_hp(&self, data: &[u8]) {
        let mut i = 0;
        while i + 1 < data.len() {
            if data[i] != 0x8D {
                i += 1;
                continue;
            }
            let id_info = read_varint(data, i + 1);
            if id_info.length <= 0 || !(100..=9_999_999).contains(&id_info.value) {
                i += 1;
                continue;
            }
            let disc = i + 1 + id_info.length as usize;
            // Full record: `02 01 00 <u32 LE current HP> 00 00 00 00`. The 4 trailing
            // bytes (a second u32, always zero in this feed) are REQUIRED — without
            // them a look-alike sub-record `8D <id> 02 01 00 <other u32> <terminator>`
            // gets misread as a huge HP value and inflates the max (denominator),
            // which makes the boss-bar percentage read far too low.
            if disc + 11 > data.len() {
                i += 1;
                continue;
            }
            if data[disc] == 0x02
                && data[disc + 1] == 0x01
                && data[disc + 2] == 0x00
                && data[disc + 7] == 0x00
                && data[disc + 8] == 0x00
                && data[disc + 9] == 0x00
                && data[disc + 10] == 0x00
            {
                let h = disc + 3;
                let cur = u32::from_le_bytes([data[h], data[h + 1], data[h + 2], data[h + 3]]);
                // Sanity bound against misparses: 100 million, or the max HP
                // the spawn gave, whichever is higher. World bosses have more
                // (Watcher Kaira and Argo 810 million) and sent no live HP
                // until under 100 million, about 12% left (#70).
                let bound = self.data_storage.spawn_max_hp(id_info.value).unwrap_or(0).max(100_000_000);
                if cur as i64 <= bound {
                    self.data_storage.set_mob_current_hp(id_info.value, cur as i64);
                    // The same record carries players' HP, your own included
                    // (`1b 92` has only the party's): their deaths and revives.
                    self.data_storage.note_player_hp(id_info.value, cur as i32);
                }
                i = disc + 11;
                continue;
            }
            i += 1;
        }
    }

    fn scan_for_embedded_04_8d(&self, data: &[u8]) -> bool {
        let records = ownership_records(data);
        for r in &records {
            let (summon_id, owner_id, name) = (r.summon_id, r.owner_id, &r.name);
            // You, killed by the player it names: not a loot record.
            let me = self.data_storage.local_player_id();
            if me == Some(summon_id as i64) && me != Some(owner_id as i64) {
                self.data_storage.append_nickname(owner_id, name);
                self.data_storage.note_player_server(name, r.server_id);
                self.note_death(data, r);
                continue;
            }
            // Another player's death, for your kills and assists.
            let at = self.override_timestamp.unwrap_or_else(crate::clock::now_ms);
            self.data_storage.note_player_killed(summon_id, owner_id, r.server_id, at);
            if self.data_storage.is_confirmed_summon(summon_id) {
                self.data_storage.append_summon(owner_id, summon_id);
            }
            self.data_storage.append_nickname(owner_id, name);
            self.data_storage.note_player_server(name, r.server_id);
            // For a mob that was fought (it follows the mob's `35 38` despawn)
            // this is the loot owner, which so far has always been you.
            if !self.data_storage.is_confirmed_summon(summon_id)
                && self.data_storage.is_damage_target(summon_id)
                && self.data_storage.note_loot_owner(summon_id, owner_id, name)
            {
                tracing::info!("loot record: local player '{}' -> entity {}", name, owner_id);
            }
        }
        !records.is_empty()
    }

    /// A death recap, from the kill record that names you (`r`), the legion
    /// after its name: `<len u8> <utf8>`, none when 0.
    fn note_death(&self, data: &[u8], r: &Ownership) {
        let legion = data.get(r.field.end).and_then(|&len| {
            let field = data.get(r.field.end + 1..r.field.end + 1 + len as usize)?;
            let legion = std::str::from_utf8(field).ok()?;
            (!legion.is_empty() && legion.chars().count() <= 24 && !legion.chars().any(char::is_control))
                .then(|| legion.to_string())
        });
        let killer = Killer { id: r.owner_id, name: r.name.clone(), server_id: r.server_id, legion };
        let at = self.override_timestamp.unwrap_or_else(crate::clock::now_ms);
        let Some(mut recap) = self.data_storage.died(killer, at) else { return };
        for skill in &mut recap.skills {
            let name = self.skill_lookup.get_skill_name(self.normalize_skill_id(skill.id));
            skill.name = (!name.is_empty()).then_some(name);
        }
        tracing::info!("death recap: killed by {} after {} hits", recap.killer.name, recap.hits);
        self.data_storage.push_death_recap(recap);
    }

    // ===== EMBEDDED 40 36 SCAN =====

    fn scan_for_embedded_40_36(&mut self, data: &[u8]) {
        for (i, opcode, id) in embedded_spawns(data) {
            if opcode == 0x44 || opcode == 0x45 {
                // 44/45 36 = player spawn — extract name
                self.parse_player_spawn_name(data, i + 2);
            } else {
                // 40/41 36 = summon/mob spawn
                let mut real_id = id;
                if real_id > 1_000_000 {
                    real_id = (real_id & 0x3FFF) | 0x4000;
                }
                // Already read (this spawn's own frame), unless it names
                // another NPC: the game reuses entity ids, and Ritualist
                // Garshim (2100077) spawned as 29091, an id a mob (2920174)
                // had before, so the meter never knew him and showed none of
                // his fight (2026-10-27).
                let id_len = read_varint(data, i + 2).length.max(0) as usize;
                let named = spawn_mob_code(data, i + 2 + id_len).map(|(code, _)| code);
                if !self.data_storage.is_mob(real_id) || (named.is_some() && named != self.data_storage.mob_code(real_id)) {
                    self.parse_summon_spawn_at(data, i + 2);
                }
            }
        }
    }

    /// Bind the local player from the account character-select list.
    ///
    /// At login (and after a relog) the game broadcasts the account's character
    /// list as a run of entries `03 <entity_id u32 LE> <name_len u8> <utf8 name>`,
    /// one per character on the account — including alts that are not in the world.
    /// When you are already loaded into a zone there is no in-world `45 36` spawn
    /// for the character you are playing, so this list is the only place the local
    /// player's name↔id pairing appears (verified against two live captures where
    /// the self id, e.g. 4715/6289 across a relog, only surfaced here).
    ///
    /// We bind ONLY the entry whose name matches the user-configured character
    /// name — that drives the existing local-player auto-bind. Alts are
    /// deliberately skipped so we never create a phantom entity that never
    /// fights. The entity id is u32 little-endian here, unlike the varint used by
    /// the `36`-family spawn opcodes. The entry has no reliable leading tag (a
    /// `03` seen in one class's list was coincidental), so we scan for the
    /// `<id u32-LE> <name_len> <name>` shape directly and let the exact
    /// character-name match reject false positives.
    fn scan_char_list_self(&self, data: &[u8]) {
        // Once the game has sent its self record this list has nothing to add,
        // and its ids are the list's own, not in-world entities: at character
        // select after playing Spirtmasta (entity 10044) it listed her as 7796,
        // and binding that moved "you" onto an entity that never fights.
        if self.data_storage.local_identity_from_game() {
            return;
        }
        let local_name = match self.data_storage.local_character_name() {
            Some(n) => n.trim().to_string(),
            None => return,
        };
        if local_name.is_empty() {
            return;
        }
        let mut i = 0;
        while i + 5 < data.len() {
            let entity_id =
                u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
            if !(100..=9_999_999).contains(&entity_id) {
                i += 1;
                continue;
            }
            let name_len = data[i + 4] as usize;
            if !NAME_FIELD_BYTES.contains(&name_len) {
                i += 1;
                continue;
            }
            let name_start = i + 5;
            let name_end = name_start + name_len;
            if name_end > data.len() {
                i += 1;
                continue;
            }
            if let Some(name) = exact_name(&data[name_start..name_end]) {
                if name == local_name {
                    self.data_storage.append_nickname_authoritative(entity_id as i32, &name);
                    tracing::info!(
                        "char-list: bound local player '{}' -> entity {}",
                        name,
                        entity_id
                    );
                    return;
                }
            }
            i += 1;
        }
    }

    /// Bind entity ids to character names from the game's masked identity records.
    ///
    /// The self record (`33 36`) and the other-player record (`45 36`) share one
    /// layout:
    ///
    /// ```text
    /// <opcode 2B> <entity_id varint> <mask1 u32 LE> <mask2 u8> [mask2 & 0x01] <len u8><utf8 name>
    /// ```
    ///
    /// The name is present exactly when bit 0 of `mask2` is set; the remaining
    /// bits of `mask2` vary with whatever else the record carries. Earlier
    /// versions of this parser keyed off the literal bytes that happened to sit
    /// in that position — `0B 37` for the self record, a bare `07` for player
    /// spawns — but those are just two observed `mask2` values. A patch that set
    /// any other bit silently stopped resolving names: in the reference capture
    /// the self record carries `mask2 = 0x37` and player records `0x07`, so the
    /// `0B 37` matcher found nothing and every party member stayed as `#id`.
    /// Reading the mask bit is version-stable across that kind of change.
    ///
    /// `33 36` is the record for the character *you* are playing. It appears for
    /// exactly one entity, so it identifies the local player outright — no need
    /// for the user to have typed their character name into settings, and it
    /// works when you are already loaded into a zone (where there is no login
    /// char-list and you never see your own spawn).
    fn scan_masked_identity(&self, data: &[u8]) {
        for record in masked_records(data) {
            let id = record.id;
            let Some(sanitized) = record.name else {
                // A tutorial character's placeholder: still you, with no name,
                // and on no server the record states.
                self.data_storage.note_self_server(0);
                if self.data_storage.set_local_identity_from_game(id as i64, None) {
                    tracing::info!("self record: unnamed tutorial character -> entity {}", id);
                }
                continue;
            };
            let after = record.field.end;
            self.data_storage.note_low_id_entity(id);
            self.data_storage
                .append_nickname_authoritative(id, &sanitized);
            if let Some((server, job)) = record.profile {
                // The game's word on who you are replaces whatever name was
                // configured. That name comes from the window title or the last
                // session, and both go stale: the title does not change when a
                // new character is created, and switching character or server
                // leaves the previous name behind.
                if self
                    .data_storage
                    .set_local_identity_from_game(id as i64, Some(sanitized.clone()))
                {
                    tracing::info!("self record: local player '{}' -> entity {}", sanitized, id);
                }
                self.data_storage.note_self_record_server(&sanitized, server);
                self.data_storage.note_self_server(server);
                // A byte, then level (u32). Confirmed by a level-up, 28
                // then 29 (Naicha, 2026-10-04), and against the roster's
                // levels for three other players. Only in the layout whose
                // class reads as one.
                let level = job
                    .and(data.get(after + 7..after + 11))
                    .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .filter(|l| (1..=99).contains(l));
                self.data_storage.note_self_profile(&sanitized, job, level);
                // Then the gear score (equipment item level), twice: 383 for
                // Naicha (2026-10-04), 2040 for Nullception (2026-10-11, as the
                // character sheet showed). Taken only when both copies agree.
                let gear = |at: usize| {
                    data.get(after + at..after + at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                };
                if let (Some(_), Some(gs), Some(again)) = (level, gear(11), gear(15)) {
                    if gs == again && (1..=100_000).contains(&gs) {
                        self.data_storage.note_self_gear_score(&sanitized, gs as i32);
                    }
                }
                if let Some(cp) = self_combat_power(data.get(after..).unwrap_or_default()) {
                    self.data_storage.note_self_combat_power(&sanitized, cp);
                }
            } else {
                tracing::debug!("player record: '{}' -> entity {}", sanitized, id);
            }
        }
    }

    // ===== PARTY ROSTER (02 97) =====

    /// Read the party roster the server broadcasts on any party change.
    ///
    /// ```text
    /// 02 97
    /// party_key    u32
    /// party_name   str            (u8 len + utf8)
    /// party_size   u8             party max size
    /// dungeon_id   u32
    /// unnamed      u8, u8
    /// leader_dbid  u64
    /// unnamed      u8, u8, u8
    /// member_count varint
    /// member × member_count:
    ///   presence_mask u8
    ///   slot          u8          1-based party slot
    ///   dbid          u64         account-level id; high u16 is the world id
    ///   nickname      str
    ///   unnamed       u32
    ///   level         u32
    ///   gear_score    u32         equip item level
    ///   server        u16, u16
    ///   unnamed       u8
    ///   combat_power  u64
    ///   unnamed       u16, u8
    /// ```
    ///
    /// This is the only packet that states who is in your party outright, so it
    /// is the authoritative roster — and it is where combat power comes from.
    /// It joins to in-world entities by NAME: `dbid` is an account id, unrelated
    /// to the session-scoped entity ids everything else uses.
    ///
    /// Empty slots are encoded with a zero mask and an empty name, in a short
    /// record of varying width; the walk re-acquires the next member past them.
    fn scan_party_roster(&self, data: &[u8]) {
        for roster in rosters(data) {
            tracing::debug!(
                "Party roster: {} members (complete={}, dungeon={})",
                roster.members.len(),
                roster.complete,
                roster.dungeon_id
            );
            if self.data_storage.is_other_party(roster.party_key, &roster.members, roster.complete) {
                continue;
            }
            self.data_storage.set_current_dungeon(roster.dungeon_id);
            self.data_storage.set_party_roster_of(Some(roster.party_key), roster.members, roster.complete);
            self.data_storage.set_party_leader(roster.leader_dbid);
        }
    }

    /// Extract the player name from a `44/45 36` player spawn sub-packet.
    ///
    /// Uses the same mask-gated layout as `scan_masked_identity`
    /// (`<id varint> <mask1 u32> <mask2 u8> [mask2 & 0x01] <len><utf8>`) rather
    /// than hunting for the literal `0x07` that older builds happened to put in
    /// the `mask2` slot.
    fn parse_player_spawn_name(&self, data: &[u8], offset_after_opcode: usize) {
        let Some((actor_id, sanitized, field)) = player_spawn_at(data, offset_after_opcode) else {
            return;
        };
        let profile = death_recap::Profile { name: Some(sanitized.clone()), ..death_recap::profile(&data[field.end..]) };
        self.data_storage.note_player_profile(actor_id, profile);
        // 45/44 36 player spawn is an authoritative id↔name source.
        self.data_storage.note_low_id_entity(actor_id);
        self.data_storage.note_player_spawn(actor_id);
        self.data_storage
            .append_nickname_authoritative(actor_id, &sanitized);
    }

    // ===== SUMMON PACKET (40 36) =====

    fn parse_summon_packet(&mut self, packet: &[u8]) -> bool {
        let length_info = read_varint(packet, 0);
        if length_info.length < 0 {
            return false;
        }
        let offset = length_info.length as usize;
        if offset + 1 >= packet.len() {
            return false;
        }
        if packet[offset + 1] != 0x36 {
            return false;
        }
        // Player spawn: 0x3644 pre-2026-06, 0x3645 after the June 2026 +1 shift.
        if packet[offset] == 0x44 || packet[offset] == 0x45 {
            self.parse_player_spawn_name(packet, offset + 2);
            return false;
        }
        // Mob/summon spawn: 0x3640 pre-2026-06, 0x3641 after the shift.
        if packet[offset] != 0x40 && packet[offset] != 0x41 {
            return false;
        }
        if packet[offset] == 0x41
            && let Some((max, rest)) = spawn_stagger_gauge(packet)
        {
            let entity = read_varint(packet, offset + 2);
            if entity.length > 0 {
                self.data_storage.note_stagger_spawn(entity.value, max, rest);
            }
        }
        self.parse_summon_spawn_at(packet, offset + 2)
    }

    /// Parse a `41 36` spawn record (NPCs, summons/pets and transient
    /// skill-effect entities — never a real player, who gets a `45 36`/`33 36`
    /// record instead).
    ///
    /// ```text
    /// 41 36 <entity_id varint> <mask u32 LE> <subtree…> ×3 … [mask & 0x0010] <parent_key u32 LE>
    /// ```
    ///
    /// The low byte of `mask` doubles as the entity kind: `0x0C`/`0x0D` = NPC,
    /// `0x5F` = summon/pet, `0x1C` = a short-lived skill-effect entity parented
    /// to the skill's *target*. The first subtree opens with its own `mask2` byte
    /// whose bit 0 signals an inline name string (for a summon that name is the
    /// owner's), followed by the `u32` model / NPC-type id.
    ///
    /// `mask & 0x0010` declares a `parent_key`, and for a summon that is its
    /// owner's entity id — the one link that works even when nobody has been
    /// named yet. It sits past three variable-length subtrees, so instead of
    /// walking those we anchor on the owner block that directly follows it (see
    /// `find_spawn_parent_key`).
    fn parse_summon_spawn_at(&mut self, packet: &[u8], offset_after_opcode: usize) -> bool {
        let mut offset = offset_after_opcode;
        let target_info = read_varint(packet, offset);
        if target_info.length < 0 {
            return false;
        }
        offset += target_info.length as usize;

        let mut real_actor_id = target_info.value;
        if real_actor_id > 1_000_000 {
            real_actor_id = (real_actor_id & 0x3FFF) | 0x4000;
        }

        // This entity spawned via a mob/summon spawn (40/41 36), never a player
        // spawn. Record it so a summon / spell-effect that deals class-band damage
        // isn't mistaken for a player and can be attributed to its owner.
        self.data_storage.note_summon_spawn(real_actor_id);
        self.data_storage.note_low_id_entity(real_actor_id);

        if offset + 2 >= packet.len() {
            self.extract_and_register_mob_type(packet, offset, real_actor_id);
            return false;
        }
        // Read the mask as a u32 regardless of which width the server sent. The
        // two fields we test live in the low half either way — `kind` is the low
        // byte and `parent_key` is gated by bit 4 — so a wide read is correct for
        // both formats and only picks up bytes we never look at.
        let mask = u32::from_le_bytes([
            packet[offset],
            packet[offset + 1],
            *packet.get(offset + 2).unwrap_or(&0),
            *packet.get(offset + 3).unwrap_or(&0),
        ]);
        let kind = packet[offset];

        // The mask width changed from u16 to u32, which moves the subtree byte
        // that gates the inline name. Nothing else in this record is sensitive to
        // it: `find_spawn_parent_key` scans forward rather than indexing, and the
        // mob-type scan anchors on `offset`. So rather than version-sniffing the
        // stream, try both positions and keep whichever actually yields a name.
        //
        // Getting this wrong is not cosmetic. For a summon the inline name is the
        // *owner's* character name, and it is the fallback that attributes a pet's
        // damage to its player when no parent_key is present. A silently
        // mispositioned gate shows up as summons drifting back into their own rows.
        let (spawn_name, cursor) = match spawn_name_at(packet, offset) {
            Some((name, field)) => (Some(name), field.end),
            None => (None, offset + MASK_U32_SUBTREE + 1),
        };

        // Mob type / boss flag / HP still come from the existing scan, which
        // anchors on the model field this cursor now sits on.
        let code = self.extract_and_register_mob_type(packet, offset, real_actor_id);

        // A monster's summon names a player too, the one it targets: a Blazing
        // Totem linked to the player it burned, and its Burn ticks on them
        // counted as their healing (2026-10-05). The NPC table says whose it
        // can be. Only this record's code: an id keeps the code of the last
        // entity under it, and a spirit spawns with none.
        if code.is_some_and(|c| self.npc_lookup.is_no_players_summon(c)) {
            return false;
        }

        // A `0x1C` effect entity is parented to the skill's TARGET, not its
        // caster, so its parent_key must never be treated as an owner. Its name,
        // when present, IS the caster's — that is the usable link for those.
        let is_summon = kind == 0x5F;

        if is_summon
            && mask & 0x0010 != 0
            && let Some(owner_id) = self.find_spawn_parent_key(packet, cursor, real_actor_id)
        {
            self.data_storage.note_low_id_entity(owner_id);
            self.data_storage
                .register_confirmed_summon_by_id(real_actor_id, owner_id);
            tracing::debug!(
                "Summon {} linked to owner {} via parent_key",
                real_actor_id,
                owner_id
            );
            self.name_summon_owner(owner_id, spawn_name.as_deref());
            return true;
        }

        // Fall back to the name the spawn carries: summons and skill-effect
        // entities are both labelled with their caster's character name.
        if let Some(name) = &spawn_name
            && let Some(owner_id) = self.data_storage.find_id_by_nickname(name)
            && owner_id != real_actor_id
        {
            self.data_storage
                .register_confirmed_summon_by_id(real_actor_id, owner_id);
            tracing::trace!(
                "Summon {} linked to owner {} via spawn name '{}'",
                real_actor_id,
                owner_id,
                name
            );
            return true;
        }

        // Last resort for spirits: the caster recorded on the entity's own buff
        // block, which is its owner. It reads back as the spirit itself for
        // some skills, hence `!= self`. Other players' spirits (`0x1F`, `0x1D`,
        // `0x5D`) spawn with no parent_key and no name, so this is their link
        // at spawn. Checked against the spirit/owner link records in five
        // captures (2026-10-04): 1,292 of 1,295 spirit spawns named the right
        // owner, none a wrong one, the rest none; mobs and effect entities
        // read back as themselves.
        if matches!(kind, 0x5F | 0x1F | 0x1D | 0x5D) {
            let owner_id = self.extract_summon_owner_from_spawn(packet, offset);
            if owner_id > 0 && owner_id != real_actor_id {
                self.data_storage
                    .register_confirmed_summon_by_id(real_actor_id, owner_id);
                return true;
            }
        }

        // A Sorcerer's lingering ground spell (Cold Storm, Bittercold Wind) also
        // spawns as `0x1F` (some as `0x5F`), but its buff block names the spell
        // itself. Its caster follows the spawn position as `07 02 06` or
        // `07 02 01` and a `u32`. Over every 0x1F/0x5F spawn in the check kit's
        // captures that deals class damage, this matched the existing link 2,759
        // times, added 4 (each a same-class player) and was wrong 0 times.
        if matches!(kind, 0x1F | 0x5F)
            && let Some(caster) = self.find_effect_caster(packet, offset, real_actor_id)
        {
            self.data_storage.note_low_id_entity(caster);
            self.data_storage
                .register_confirmed_summon_by_id(real_actor_id, caster);
            if kind == 0x5F {
                self.name_summon_owner(caster, spawn_name.as_deref());
            }
            return true;
        }

        false
    }

    /// A summon's (`0x5F`) spawn states its owner twice, by name and by
    /// entity id, so it names a player whose own spawn the meter missed.
    ///
    /// A player is named by their spawn (`45 36`) when they come into view,
    /// and you by your self record on a zone load. A meter started, or a
    /// capture begun, inside an instance has missed both, and a party member
    /// stays `#id` until something re-sends them: replaying a 2026-10-09
    /// dungeon run from just before its last boss, a Ranger's pets named
    /// her (entity 15961) from the first second, and her spawn came two
    /// minutes into the fight. Over the check kit's captures and that run,
    /// 329 summon spawns read this way, and each named its owner as the
    /// game's own records for that id did.
    ///
    /// Only for a summon. A `0x1F` effect's caster field can be the boss
    /// its mechanic hangs on, while its name is the player it targets: a
    /// boss whose own spawn was missed would have taken each party
    /// member's name in turn. A name the game stated elsewhere is never
    /// replaced (`append_nickname`'s gate).
    fn name_summon_owner(&self, owner_id: i32, name: Option<&str>) {
        let Some(name) = name else { return };
        if self.data_storage.has_nickname(owner_id) || self.data_storage.is_mob(owner_id) {
            return;
        }
        tracing::info!("Summon spawn: owner {} is '{}'", owner_id, name);
        self.data_storage.append_nickname(owner_id, name);
    }

    /// The caster of a ground spell: the `u32` after the `07 02 06` or
    /// `07 02 01` that follows the spawn position. Never the spell itself or a
    /// known mob.
    fn find_effect_caster(&self, packet: &[u8], start_offset: usize, self_id: i32) -> Option<i32> {
        let end = packet.len().min(start_offset + 240);
        let at = packet
            .get(start_offset..end)?
            .windows(3)
            .position(|w| w[0] == 0x07 && w[1] == 0x02 && (w[2] == 0x06 || w[2] == 0x01))?;
        let i = start_offset + at + 3;
        let caster = i32::from_le_bytes(packet.get(i..i + 4)?.try_into().ok()?);
        ((100..=9_999_999).contains(&caster) && caster != self_id && !self.data_storage.is_mob(caster))
            .then_some(caster)
    }

    /// Find the `parent_key` a `41 36` spawn declares via `mask & 0x0010`.
    ///
    /// The field sits behind three variable-length subtrees that are impractical
    /// to walk, so we anchor on the owner block that immediately follows it:
    ///
    /// ```text
    /// <parent_key u32 LE> <legion_id u32> <u16 = 0> <u16 server_id> <len u8> <utf8 legion name>
    /// ```
    ///
    /// preceded by the record's `mask & 0x0004` byte (constant `0x06`). Six
    /// independent constraints have to line up at once, which is why this pinned
    /// the owner on 81 of 81 summons in the reference capture with no false
    /// positives — including a Spiritmaster's 54 pets whose owner had never been
    /// named at the time they spawned.
    fn find_spawn_parent_key(&self, packet: &[u8], search_from: usize, self_id: i32) -> Option<i32> {
        let mut i = search_from.max(1);
        while i + 13 <= packet.len() {
            if packet[i - 1] == 0x06
                && let Some(parent) = parse_spawn_owner_block(packet, i, self_id)
            {
                return Some(parent);
            }
            i += 1;
        }
        None
    }

    fn extract_summon_owner_from_spawn(&self, packet: &[u8], start_offset: usize) -> i32 {
        let anchor: [u8; 8] = [0x80, 0x75, 0xD5, 0x2A, 0xBB, 0x03, 0x00, 0x00];
        let max_search = std::cmp::min(packet.len().saturating_sub(anchor.len()), start_offset + 120);
        for i in start_offset..=max_search {
            if packet[i..].starts_with(&anchor) {
                let owner_info = read_varint(packet, i + anchor.len());
                // Low ids are real (see `is_plausible_entity_id`).
                if owner_info.length > 0 && (1..=9_999_999).contains(&owner_info.value) {
                    return owner_info.value;
                }
            }
        }
        -1
    }

    /// The NPC code this record names, if it names one.
    fn extract_and_register_mob_type(&self, packet: &[u8], start_offset: usize, real_actor_id: i32) -> Option<i32> {
        let (mob_type_id, scan_offset) = spawn_mob_code(packet, start_offset)?;
        self.data_storage.append_mob(real_actor_id, mob_type_id);

        // Register boss entities from NPC DB
        if self.npc_lookup.is_boss(mob_type_id) {
            self.data_storage.register_boss(real_actor_id);
        }
        if self.npc_lookup.is_training_dummy(mob_type_id) {
            self.data_storage.register_training_dummy(real_actor_id);
        }

        // Try to extract HP
        let mut hp_scan = scan_offset + 3;
        let hp_end = std::cmp::min(packet.len().saturating_sub(2), hp_scan + 64);
        while hp_scan < hp_end {
            if packet[hp_scan] == 0x01 {
                // 64-bit: KR/TW's party-scaled bosses passed 2^31 HP on
                // 2026-11-11 (Deltras and Triton for ten, 2.18 to 2.71 billion),
                // which a 32-bit read turned negative and skipped, leaving a
                // stale max HP and their logs refused as more damage than health.
                let current_hp = read_varint64(packet, hp_scan + 1);
                if current_hp.length > 0 && current_hp.value > 0 {
                    let max_hp = read_varint64(packet, hp_scan + 1 + current_hp.length as usize);
                    if max_hp.length > 0 && max_hp.value >= current_hp.value {
                        self.data_storage.append_mob_hp(real_actor_id, max_hp.value);
                        break;
                    }
                }
            }
            hp_scan += 1;
        }
        Some(mob_type_id)
    }

    // ===== ACTOR NAME BINDING =====

    fn parse_actor_name_binding_rules(&self, packet: &[u8]) -> bool {
        actor_name_fields(packet)
            .into_iter()
            .any(|(actor_id, name_start, name_length)| self.register_utf8_nickname(packet, actor_id, name_start, name_length))
    }

    fn register_utf8_nickname(&self, packet: &[u8], actor_id: i32, name_start: usize, name_length: usize) -> bool {
        if self.data_storage.has_nickname(actor_id) {
            return false;
        }
        if self.data_storage.is_summon(actor_id) {
            return false;
        }
        if name_length == 0 || name_length > 36 {
            return false;
        }
        let name_end = name_start + name_length;
        if name_end > packet.len() {
            return false;
        }
        let name_bytes = &packet[name_start..name_end];
        let name = match std::str::from_utf8(name_bytes) {
            Ok(s) => s,
            Err(_) => return false,
        };
        let sanitized = match sanitize_nickname(name) {
            Some(s) => s,
            None => return false,
        };
        self.data_storage.append_nickname(actor_id, &sanitized);
        true
    }

    // ===== LOOT ATTRIBUTION ACTOR NAME =====

    fn parse_loot_attribution_actor_name(&self, packet: &[u8]) -> bool {
        let mut candidates: std::collections::HashMap<i32, (String, Vec<u8>)> = std::collections::HashMap::new();
        for (actor_id, sanitized, field) in loot_actor_fields(packet) {
            let name_bytes = &packet[field];
            let existing = candidates.get(&actor_id);
            if existing.is_none() || name_bytes.len() > existing.unwrap().1.len() {
                candidates.insert(actor_id, (sanitized, name_bytes.to_vec()));
            }
        }

        if candidates.is_empty() {
            return false;
        }

        let mut found_any = false;
        let allow_prepopulate = candidates.len() > 1;

        for (actor_id, (name, _)) in &candidates {
            let existing = self.data_storage.get_nickname(*actor_id);
            let has_cjk = name.chars().any(|ch| {
                matches!(unicode_script(ch), UnicodeScript::Han | UnicodeScript::Hangul)
            });

            if !allow_prepopulate && !self.data_storage.actor_appears_in_combat(*actor_id) && !has_cjk {
                if existing.is_none() {
                    self.data_storage.cache_pending_nickname(*actor_id, name);
                }
                continue;
            }

            if existing.is_some() {
                continue;
            }

            self.data_storage.append_nickname(*actor_id, name);
            found_any = true;
        }

        found_any
    }

    // ===== NICKNAME PARSING =====

    fn parsing_nickname(&self, packet: &[u8]) -> bool {
        let fields = nickname_fields(packet);
        for (id, name, _) in &fields {
            self.data_storage.append_nickname(*id, name);
        }
        !fields.is_empty()
    }

    // ===== EMBEDDED DAMAGE PACKET =====

    fn try_parse_embedded_damage_packet(&mut self, packet: &[u8]) -> bool {
        if packet.len() < 6 {
            return false;
        }
        let mut parsed_any = false;
        let mut search_offset = 0;

        while search_offset + 1 < packet.len() {
            if packet[search_offset] != 0x04 || packet[search_offset + 1] != 0x38 {
                search_offset += 1;
                continue;
            }

            let _remaining_size = packet.len() - search_offset;
            let raw_key = to_hex_range(packet, search_offset, std::cmp::min(search_offset + 64, packet.len()));
            if self.seen_embedded_hexes.contains(&raw_key) {
                search_offset += 1;
                continue;
            }

            let mut headless = vec![0xFF, 0x01];
            headless.extend_from_slice(&packet[search_offset..]);

            if self.parsing_damage_inner(&headless, false, true) {
                self.seen_embedded_hexes.insert(raw_key);
                parsed_any = true;
                search_offset += 2;
            } else {
                search_offset += 1;
            }
        }
        parsed_any
    }

    // ===== DAMAGE PARSING =====

    fn parsing_damage(&mut self, packet: &[u8], allow_embedded_scan: bool, require_trusted: bool) -> bool {
        self.parsing_damage_inner(packet, allow_embedded_scan, require_trusted)
    }

    fn parsing_damage_inner(&mut self, packet: &[u8], allow_embedded_scan: bool, require_trusted: bool) -> bool {
        let length_info = read_varint(packet, 0);
        if length_info.length < 0 {
            return false;
        }
        let mut offset = length_info.length as usize;

        if offset >= packet.len() || offset + 1 >= packet.len() {
            return false;
        }

        // STRICT GATEKEEPER: 04 38
        if packet[offset] != 0x04 || packet[offset + 1] != 0x38 {
            if allow_embedded_scan {
                return self.try_parse_embedded_damage_packet(packet);
            }
            return false;
        }
        offset += 2;

        let mut parsed_any = false;
        let mask = 0x0F;

        while offset < packet.len() {
            let _checkpoint = offset;

            // Chained hit marker
            let mut is_chained = false;
            if offset + 1 < packet.len() && packet[offset] == 0x01 && packet[offset + 1] == 0x00 {
                offset += 2;
                is_chained = true;
            }

            if parsed_any && !is_chained {
                break;
            }

            // Target. `>= 100` is a resync gate for the varint walk, not a real
            // protocol bound — the game does hand out sub-100 entity ids, and a
            // player who draws one had every hit they took (and dealt, below)
            // silently dropped. Ids a spawn or identity record has confirmed are
            // let through; unconfirmed small values still bail out, so the gate
            // keeps doing its job.
            let target_value = match try_read_varint(packet, &mut offset) {
                Some(v) if self.data_storage.is_plausible_entity_id(v) => v,
                _ => { break; }
            };

            // Switch value
            let switch_value = match try_read_varint(packet, &mut offset) {
                Some(v) => v,
                None => break,
            };
            let and_result = switch_value & mask;
            // Switch bit 0x04: the record has a value. Without it, the hit
            // type says why: a miss or a resist, read below and counted.
            let no_value = matches!(and_result, 0 | 2);

            if !(4..=7).contains(&and_result) && !no_value {
                break;
            }

            // Unused flag
            if try_read_varint(packet, &mut offset).is_none() { break; }

            // Actor (same gate as the target above).
            let actor_value = match try_read_varint(packet, &mut offset) {
                Some(v) if self.data_storage.is_plausible_entity_id(v) => v,
                _ => { break; }
            };

            // Exact 4-byte skill ID
            if offset + 4 > packet.len() {
                break;
            }
            let mut exact_skill_code = i64::from(packet[offset] as u32)
                | (i64::from(packet[offset + 1] as u32) << 8)
                | (i64::from(packet[offset + 2] as u32) << 16)
                | (i64::from(packet[offset + 3] as u32) << 24);
            offset += 4;

            // Theostone raw item IDs
            if (3_000_000..=3_099_999).contains(&exact_skill_code) {
                exact_skill_code = exact_skill_code * 10 + 1;
            }

            if !(1..=299_999_999).contains(&exact_skill_code) {
                break;
            }
            exact_skill_code = i64::from(hit_skill_id(exact_skill_code as i32));

            // A 7-digit skill is an NPC's: a monster hitting a player. Its
            // damage is what the player took (DataStorage::append_damage); it
            // used to be dropped here, so Damage Taken stayed 0 (Gatekeeper
            // Pinopi, 2026-10-15).
            let npc_skill = (1_000_000..=9_999_999).contains(&exact_skill_code);
            // Only a known monster's hit on a known player; any other NPC
            // skill is still dropped, as it always was.
            if npc_skill && !(self.data_storage.is_mob(actor_value) && self.data_storage.is_known_player(target_value)) {
                break;
            }

            // Skip 1-byte UID field
            if offset < packet.len() {
                offset += 1;
            }

            let dummy_type = match try_read_varint(packet, &mut offset) {
                Some(v) => v,
                None => break,
            };
            let damage_type = dummy_type as u8;

            // Hit type 1 (Miss) and 6 (Resist) carry no damage: count them on
            // the skill and stop here, as the parser always did on these.
            if no_value {
                // An entry of a hit with no value at all (switch 0) marks the
                // hit before it as one that took stagger (`combat::stagger`).
                if switch_value == 0 && !npc_skill {
                    self.data_storage.note_stagger_hit_entry(target_value, actor_value, exact_skill_code as i32);
                }
                if !require_trusted && actor_value != target_value && !npc_skill {
                    if let Some(kind) = NoDamageHit::from_hit_type(dummy_type) {
                        let skill = self.normalize_skill_id(exact_skill_code as i32);
                        self.data_storage.append_no_damage_hit(target_value, actor_value, skill, kind);
                    }
                }
                break;
            }

            let temp_v: usize = match and_result {
                5 => 12,
                6 => 10,
                7 => 14,
                _ => 8,
            };

            // Switch bit 0x02: the game's damage plotter follows the hit type,
            // `<flags byte> <restoration HP varint> <angle byte>`. The HP is
            // two bytes from 128 up; `temp_v` counts it as one.
            let mut specials = Vec::new();
            let mut plotter_extra = 0;
            if and_result & 0x02 != 0 {
                let Some(plotter) = read_plotter(packet, offset) else { break };
                // Flags byte, bit for bit the game's plotter fields. Verified
                // per skill against the game's Damage Analyzer: Perfect 0x04,
                // Double 0x08 (the game's HardHit, 강타). From the 2026-10-04
                // captures (hit sizes, issue #5): Shield Block 0x01, Parry 0x02,
                // Iron Wall 0x10, Regeneration 0x20, Perfect Block 0x40. 0x80
                // is not a plotter field: it mirrors switch bit 0x10 and is
                // fixed per skill.
                specials = special_damage::from_hit_flags(plotter.flags);
                // Angle byte. Verified against the combat log and the game's
                // Damage Analyzer (BackAttackCount, FrontAttackCount per skill):
                // 0x00 = no positional tag, 0x01 = Back, 0x02 = Front.
                match plotter.angle {
                    Some(0x01) => specials.push(SpecialDamage::Back),
                    Some(0x02) => specials.push(SpecialDamage::Frontal),
                    _ => {}
                }
                plotter_extra = plotter.hp_len - 1;
            }
            if damage_type == 3 {
                specials.push(SpecialDamage::Critical);
            }

            offset += temp_v + plotter_extra;
            if offset >= packet.len() {
                break;
            }

            // Struct data extraction
            let mut first_value = match try_read_varint(packet, &mut offset) {
                Some(v) => v,
                None => break,
            };
            let mut second_value = match try_read_varint(packet, &mut offset) {
                Some(v) => v,
                None => break,
            };

            // Post-2026-06 layout shift: these records now carry a leading zero
            // pad plus a POWER SCALAR ahead of the real value, so the damage lands
            // one varint later than the parser historically expected. A
            // `first_value` of 0 is that pad — realign by one varint (first <- the
            // scalar, second <- the real value). Verified live: a Power Burst crit
            // read the scalar instead of its true 60876, which sits in this next
            // varint.
            //
            // The scalar is not a constant marker (as this once assumed): it is
            // the actor's damage multiplier in hundredths of a percent — mobs read
            // 10000 (= 100.00%), geared players 16000-22000 — and it shifts with
            // buffs. Crucially a summon inherits its OWNER's value, which is what
            // `note_power_scalar` records it for; see
            // `DpsCalculator::infer_summon_owners`.
            if first_value == 0 {
                if let Some(third) = try_read_varint(packet, &mut offset) {
                    first_value = second_value;
                    second_value = third;
                }
            }

            // The damage is always the second value, crits included: the first
            // is the actor's power scalar (see above). A crit was once read
            // value-first when the first number looked like damage and the
            // second was small, but that was the scalar every time a small hit
            // (a DoT tick) crit: 2,182 of 2,206 such reads across 20 captures
            // were the attacker's own scalar (issue #58).
            //
            // Recorded per actor so a summon whose spawn packet never arrived
            // can still be tied to its owner.
            if (1_000..=200_000).contains(&first_value) && !npc_skill {
                self.data_storage.note_power_scalar(actor_value, first_value);
            }

            let mut final_damage = second_value;

            // The tail after the value, checked against the game's own Damage
            // Analyzer record of the same fight (2026-10-04): layout 4 carries
            // one varint, then switch bit 0x20 marks a hit that triggered
            // additional hits, as a count and that many damage values which the
            // value above already includes. Records that do not end cleanly
            // this way keep the older reading below.
            let strict_tail = if [4, 6].contains(&and_result) && exact_skill_code != 99_745_942 {
                parse_hit_tail(packet, offset, and_result, switch_value, final_damage)
            } else {
                None
            };

            // Multi-hit extra field
            if strict_tail.is_none() && (switch_value & 0x30) == 0x30 && offset < packet.len() {
                try_read_varint(packet, &mut offset);
            }

            let mut hit_count = 0;
            let pre_hit_offset = offset;

            if strict_tail.is_none() && offset < packet.len() {
                let is_marker_next = offset + 1 < packet.len()
                    && packet[offset + 1] == 0x00
                    && (1..=7).contains(&(packet[offset] as i32));

                if !is_marker_next {
                    if let Some(peek_val) = try_read_varint(packet, &mut offset) {
                        if (0..=25).contains(&peek_val) {
                            hit_count = peek_val;
                        } else {
                            let is_marker_after = offset + 1 < packet.len()
                                && packet[offset + 1] == 0x00
                                && (1..=7).contains(&(packet[offset] as i32));
                            if !is_marker_after {
                                if let Some(actual) = try_read_varint(packet, &mut offset) {
                                    if (0..=25).contains(&actual) {
                                        hit_count = actual;
                                    } else {
                                        offset = pre_hit_offset;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if final_damage < 0 || final_damage > 99_999_999 {
                break;
            }

            // Extract multi-hits
            let mut multi_hit_count = 0;
            let mut multi_hit_damage = 0;
            let mut first_multi_hit_value: Option<i32> = None;
            let mut all_multi_hits_match = true;

            if strict_tail.is_none() && hit_count > 0 && offset < packet.len() {
                let safe_max = std::cmp::min(hit_count, 25);
                let multi_hit_cap = std::cmp::max(final_damage, 500_000);
                let mut hits_read = 0;

                while hits_read < safe_max && offset < packet.len() {
                    let is_marker_next = offset + 1 < packet.len()
                        && packet[offset + 1] == 0x00
                        && (1..=7).contains(&(packet[offset] as i32));
                    let is_next_packet = offset + 1 < packet.len()
                        && packet[offset] == 0x04
                        && packet[offset + 1] == 0x38;

                    if is_marker_next || is_next_packet {
                        break;
                    }

                    let hit_value = match try_read_varint(packet, &mut offset) {
                        Some(v) => v,
                        None => break,
                    };

                    if hit_value > multi_hit_cap || hit_value < 50 {
                        multi_hit_damage = 0;
                        first_multi_hit_value = None;
                        all_multi_hits_match = true;
                        break;
                    }

                    match first_multi_hit_value {
                        None => first_multi_hit_value = Some(hit_value),
                        Some(fv) if fv != hit_value => all_multi_hits_match = false,
                        _ => {}
                    }

                    multi_hit_damage += hit_value;
                    hits_read += 1;
                }
                multi_hit_count = hits_read;
            }

            if strict_tail.is_none() && switch_value == 54 && hit_count > multi_hit_count && multi_hit_count == 1 {
                if let Some(fv) = first_multi_hit_value {
                    if all_multi_hits_match {
                        multi_hit_count = hit_count;
                        multi_hit_damage = fv * hit_count;
                    }
                }
            }

            if strict_tail.is_none() && should_use_repeated_hit_damage(switch_value, second_value, multi_hit_count, first_multi_hit_value, all_multi_hits_match) {
                final_damage = first_multi_hit_value.unwrap();
            }

            if let Some((end, field, count, damage)) = strict_tail {
                offset = end;
                hit_count = field;
                multi_hit_count = count;
                multi_hit_damage = damage;
            }

            if multi_hit_count > 0 && multi_hit_damage > 0 && final_damage > multi_hit_damage {
                final_damage -= multi_hit_damage;
            }

            // Compact skill context handling
            let pending = self.pending_compact_skill_context.clone();
            let aggregated_compact = pending.as_ref().is_some_and(|ctx| {
                exact_skill_code as i32 == 99_745_942
                    && actor_value == ctx.actor_id
                    && hit_count > 1
                    && multi_hit_damage > 0
                    && second_value > multi_hit_damage
            });

            let raw_for_spec = if aggregated_compact {
                pending.as_ref().unwrap().skill_raw
            } else {
                exact_skill_code as i32
            };
            let spec_flags = decode_spec_flags(raw_for_spec);
            let resolved_skill_code = if aggregated_compact {
                pending.as_ref().unwrap().skill_raw
            } else {
                self.normalize_skill_id(exact_skill_code as i32)
            };

            if aggregated_compact {
                final_damage = second_value - multi_hit_damage;
                self.pending_compact_skill_context = None;
            }

            // Heal/life-steal suffix: [0x03, 0x00] marker + HealAmount VarInt
            let mut heal_amount = 0;
            if offset + 1 < packet.len()
                && packet[offset] == 0x03
                && packet[offset + 1] == 0x00
            {
                offset += 2;
                if let Some(heal_val) = try_read_varint(packet, &mut offset) {
                    if heal_val > 0 && heal_val < 10_000_000 {
                        heal_amount = heal_val;
                    }
                }
            }

            if require_trusted && !self.is_trusted_recovered_damage_shape(actor_value, target_value, dummy_type as u8, final_damage, resolved_skill_code) {
                break;
            }

            if crate::entity::skill_group::restores_resource(exact_skill_code as i32) {
                // MP (or another resource) restored, not HP: neither damage
                // nor healing. A Water Spirit's attack sends one of these to
                // its Spiritmaster (16990002, 20 MP), filed under 100011.
            } else if actor_value != target_value {
                // A hit with a value joins the target's batch for its next
                // stagger gauge update (`combat::stagger`). The skill as the
                // record has it, e.g. 12090243 for Punishment.
                if !npc_skill {
                    self.data_storage.note_stagger_hit(target_value, actor_value, exact_skill_code as i32, false);
                }
                let mut pdp = ParsedDamagePacket::new();
                if let Some(ts) = self.override_timestamp {
                    pdp.set_timestamp(ts);
                }
                pdp.set_target_id(target_value);
                pdp.set_actor_id(actor_value);
                pdp.set_skill_code(resolved_skill_code);
                pdp.set_spec_flags(spec_flags);
                pdp.set_type(dummy_type);
                pdp.set_specials(specials);
                pdp.set_multi_hit_count(multi_hit_count);
                pdp.set_multi_hit_damage(multi_hit_damage);
                pdp.set_heal_amount(heal_amount);
                pdp.set_damage(final_damage);
                pdp.set_hex_payload(to_hex(packet));

                self.data_storage.append_damage(pdp);
            } else if final_damage > 1 && self.data_storage.is_known_player(actor_value) {
                // Self-cast `04 38` record from a known player: an instant SELF-HEAL
                // (Radiant Recovery / Absolution / Healing Light etc.). The general
                // parser drops actor==target as self-damage, but for these records the
                // `E6 6F` field is read as first_value and the real heal lands in
                // second_value, so `final_damage` is the correct heal amount. Recording
                // it as healing makes the HEAL view capture instant self-heals, not just
                // HoTs. (The cast-marker variant breaks out earlier on its and_result.)
                self.data_storage.append_heal(
                    actor_value,
                    resolved_skill_code,
                    final_damage as i64,
                    false,
                    self.override_timestamp.unwrap_or_else(crate::clock::now_ms),
                );
            }

            parsed_any = true;
        }

        parsed_any
    }

    fn extract_pending_compact_skill_context(&self, packet: &[u8]) -> Option<PendingCompactSkillContext> {
        let length_info = read_varint(packet, 0);
        if length_info.length <= 0 || length_info.length as usize >= packet.len() {
            return None;
        }
        let body = &packet[length_info.length as usize..];

        // Find marker: 08 3B/3D 38 00 00
        let mut marker_index: Option<usize> = None;
        for idx in 0..body.len().saturating_sub(4) {
            if body[idx] == 0x08
                && (body[idx + 1] == 0x3B || body[idx + 1] == 0x3D)
                && body[idx + 2] == 0x38
                && body[idx + 3] == 0x00
                && body[idx + 4] == 0x00
            {
                marker_index = Some(idx);
                break;
            }
        }
        let marker_index = marker_index?;

        // Find compact opcode 38
        let mut compact_opcode: Option<usize> = None;
        for idx in (marker_index + 5)..body.len() {
            if body[idx] == 0x38 {
                compact_opcode = Some(idx);
                break;
            }
        }
        let compact_opcode = compact_opcode?;
        if compact_opcode + 2 >= body.len() {
            return None;
        }

        let actor_info = read_varint(body, compact_opcode + 1);
        if actor_info.length <= 0 || actor_info.value < 100 {
            return None;
        }

        let uid_offset = compact_opcode + 1 + actor_info.length as usize;
        if uid_offset >= body.len() {
            return None;
        }
        let skill_offset = uid_offset + 1;
        if skill_offset + 3 > body.len() {
            return None;
        }

        let mut candidates = Vec::new();
        if skill_offset + 4 <= body.len() {
            let full_skill = parse_u32_le(body, skill_offset) as i32;
            candidates.push(full_skill);
        }
        let compact_skill = (body[skill_offset] as i32)
            | ((body[skill_offset + 1] as i32) << 8)
            | ((body[skill_offset + 2] as i32) << 16);
        candidates.push(compact_skill);

        for candidate in candidates {
            if self.is_known_skill_code(candidate) {
                return Some(PendingCompactSkillContext {
                    actor_id: actor_info.value,
                    skill_raw: self.normalize_skill_id(hit_skill_id(candidate)),
                });
            }
        }
        None
    }

    // ===== HELPERS =====

    fn normalize_skill_id(&self, raw: i32) -> i32 {
        normalize_skill_id(&self.skill_lookup, raw)
    }

    fn is_known_skill_code(&self, skill_code: i32) -> bool {
        if !is_valid_skill_code(skill_code) {
            return false;
        }
        let normalized = self.normalize_skill_id(skill_code);
        if !is_valid_skill_code(normalized) {
            return false;
        }
        if (30_000_000..=30_999_999).contains(&normalized) {
            return true;
        }
        !self.skill_lookup.get_skill_name(normalized).is_empty()
            || !self.skill_lookup.get_skill_name(skill_code).is_empty()
    }

    fn is_trusted_recovered_damage_shape(&self, actor_id: i32, target_id: i32, damage_type: u8, damage: i32, skill_code: i32) -> bool {
        if actor_id == target_id || !(1..=3).contains(&(damage_type as i32)) || damage <= 0 {
            return false;
        }
        self.is_known_skill_code(skill_code)
    }
}

// ===== FREE FUNCTIONS =====

/// Hit records filed under one skill's id that another skill dealt. A
/// Cleric's Judgment Thunder at level 16 has the Specialty "Activates Divine
/// Punishment 1 extra time": that extra Divine Punishment comes as a
/// Judgment Thunder record ending in 7 (17040257 with Specialties 2 and 5),
/// about 50 ms after the first Divine Punishment (17050250), while
/// Judgment Thunder's own hits end in 0 (17040250). On a Training Scarecrow
/// the game's Combat Analysis shows 33 Judgment Thunder hits for 214,718 and
/// 66 Divine Punishment hits for 474,534; the records carry 66 under
/// 1704xxxx (33 ending in 0, 33 in 7) and 33 under 1705xxxx for 237,200, and
/// 237,200 + the 7s = 474,534. At level 15 there are no 7s and the two
/// match the game as they are (#175).
const EXTRA_HITS: [ExtraHit; 1] = [ExtraHit {
    family: JUDGMENT_THUNDER,
    last_digit: 7,
    dealt_by: DIVINE_PUNISHMENT,
}];

const JUDGMENT_THUNDER: i32 = 17_040_000;
const DIVINE_PUNISHMENT: i32 = 17_050_000;

/// A record of `family` ending in `last_digit` is a hit of `dealt_by`.
struct ExtraHit {
    family: i32,
    last_digit: i32,
    dealt_by: i32,
}

/// A skill id in a hit record is the skill's family (17040000, Judgment
/// Thunder) plus four digits: the Specialties picked, then one digit for
/// which of the skill's records it is (17040250: Specialties 2 and 5, the
/// skill's own hit). `SKILL_FAMILY` steps from one family to the next,
/// `RECORD_DIGIT` is the last digit's place.
const SKILL_FAMILY: i32 = 10_000;
const RECORD_DIGIT: i32 = 10;

/// A hit record's skill id as the skill that dealt it: the record's own,
/// except for an `EXTRA_HITS` record, which takes its skill's family with
/// the record's Specialty digits (17040257 is 17050250).
fn hit_skill_id(raw: i32) -> i32 {
    let family = raw - raw % SKILL_FAMILY;
    let last_digit = raw % RECORD_DIGIT;
    EXTRA_HITS
        .iter()
        .find(|extra| extra.family == family && extra.last_digit == last_digit)
        .map_or(raw, |extra| extra.dealt_by + raw % SKILL_FAMILY - last_digit)
}

/// The skill code a hit record's code is shown under: its family's
/// (12090243, Punishment, is 12090000) unless the table names it apart.
pub fn normalize_skill_id(skill_lookup: &SkillLookup, raw: i32) -> i32 {
    if (30_000_000..=30_999_999).contains(&raw) {
        return raw;
    }
    let base = raw - (raw % 10000);
    let base_name = skill_lookup.get_skill_name(base);
    if base_name.is_empty() {
        return raw;
    }
    let raw_name = skill_lookup.get_skill_name(raw);
    if raw_name.is_empty() {
        return base;
    }
    if raw_name != base_name {
        return raw;
    }
    base
}

/// A stagger gauge record (`05 E0`, see
/// `StreamProcessor::parse_stagger_gauge_packet`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaggerRecord {
    Gauge { entity: i32, max: u32, rest: u32, status: u8 },
    Break { entity: i32 },
}

/// The `05 E0` record a framed packet is, if it is one, read to its last
/// byte.
pub fn stagger_gauge_record(packet: &[u8]) -> Option<StaggerRecord> {
    let length_info = read_varint(packet, 0);
    if length_info.length <= 0 {
        return None;
    }
    let offset = length_info.length as usize;
    if packet.get(offset..offset + 2)? != [0x05, 0xE0] {
        return None;
    }
    let entity = read_varint(packet, offset + 2);
    if entity.length <= 0 {
        return None;
    }
    let body = packet.get(offset + 2 + entity.length as usize..)?;
    match body {
        [0x00, 0x03, 0x02] => Some(StaggerRecord::Break { entity: entity.value }),
        [0x03, 0x01, rest @ ..] if rest.len() == 9 => Some(StaggerRecord::Gauge {
            entity: entity.value,
            max: parse_u32_le(rest, 0),
            rest: parse_u32_le(rest, 4),
            status: rest[8],
        }),
        _ => None,
    }
}

/// The stagger gauge a monster's spawn (`41 36`) carries, (max, rest), in
/// the same form as its `05 E0` updates, as the frame's last 15 bytes:
///
/// ```text
/// ... 01 00 2d 00 00 00 | 03 01 <max u32> <rest u32> <4 bytes> 00
/// ```
///
/// The 4 bytes differ per monster (`0e7253c5`, `b67153be`, `437253c9`) and
/// are not decoded. Anchored on the frame's end, not on the end of the
/// spawn's abnormal list: `capture::abnormal` finds that end only where
/// `07 02` (`AFTER_SPAWN_LIST`) follows it, and no boss spawn has one (4 of
/// the 129 spawns in the 2026-10-22 capture do, no boss among them); these
/// have `01 00 2d 00 00 00` there.
///
/// Over those 129 spawns exactly three end this way, Bakarma (40/40) and the
/// two minibosses (150/150), and each got `05 E0` updates later: no false
/// match. A spawn that does not end this way has no gauge.
pub fn spawn_stagger_gauge(packet: &[u8]) -> Option<(u32, u32)> {
    let tail = packet.get(packet.len().checked_sub(15)?..)?;
    if tail[0] != 0x03 || tail[1] != 0x01 || tail[14] != 0x00 {
        return None;
    }
    let (max, rest) = (parse_u32_le(tail, 2), parse_u32_le(tail, 6));
    // Generous bounds (the largest seen is 1200, Enhanced Harcon): only to
    // turn away bytes that merely look like the ending.
    (rest > 0 && rest <= max && max <= 100_000).then_some((max, rest))
}

/// The varint that ends just before `end`, starting no earlier than
/// `min_start` and at most three bytes back, whose value is in `range`.
///
/// The last byte of a multi-byte varint has its high bit clear, so it is also
/// a valid one-byte varint on its own: entity 13978 is `9A 6D`, and `6D`
/// alone is 109. Read shortest first, every id from 12,800 up came out as
/// `id >> 7`, which still passes a range check, so names and loot went to the
/// wrong entity (issue #10). A varint cannot start right after a byte with its
/// high bit set, since that byte would continue into it, so the candidate not
/// preceded by one wins; the shortest valid one is only the fallback.
/// The server the game moves you to, and its port.
///
/// ```text
/// <len> 16 36 <u16> <n u8> <IP, n ASCII bytes> <port u16> <8 bytes>
/// ```
///
/// Sent as you enter and leave the Shugo Festival (2026-11-12, Global):
/// `16 36 ef10 0e "193.202.112.81" 1034 304c45effdbb1850`, the game's
/// connection closing right after. The u16 after the address was 13328 each
/// time, yet the new connection was on port 54141 as before: what it is, is
/// not known.
#[cfg(any(feature = "desktop", test))]
fn server_move(packet: &[u8]) -> Option<(String, u16)> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != [0x16, 0x36] {
        return None;
    }
    let n = *packet.get(at + 4)? as usize;
    let ip = packet.get(at + 5..at + 5 + n)?;
    if !(7..=15).contains(&n) || !ip.iter().all(|b| b.is_ascii_digit() || *b == b'.') || ip.iter().filter(|b| **b == b'.').count() != 3 {
        return None;
    }
    let p = packet.get(at + 5 + n..at + 7 + n)?;
    let port = u16::from_le_bytes([p[0], p[1]]);
    (port != 0).then(|| (String::from_utf8_lossy(ip).into_owned(), port))
}

/// The game's word on a dungeon run (or another timed content):
///
/// ```text
/// <len> 00 61 <content id u32> <state u8> <time u64 ms> <deadline u64 ms>
/// ```
///
/// From captures (2026-10-02 to -11-12, Global): state 1 entered (time =
/// entry, no deadline); 2 running (time = the run's start, deadline = start +
/// its limit: 60 min in 600002, 600011 and 600071, 15 in 400002; repeated
/// mid-run unchanged); 3 cleared (time = the clear, deadline = the exit
/// window's end, 10 min on); 4 the exit countdown, after field contents'
/// state 3. Entering again starts with state 1. Same layout in 2.0.11 TW's
/// Shugo Festival (500043: 1, 2, 3).
fn dungeon_state(packet: &[u8]) -> Option<crate::combat::data_storage::DungeonRun> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != [0x00, 0x61] {
        return None;
    }
    let b = packet.get(at + 2..at + 23)?;
    let content = u32::from_le_bytes(b[0..4].try_into().ok()?);
    let state = b[4];
    // Unix ms as the game sends them; in a slice, ms from the fight's start
    // (evidence_slice `run_times_relative`).
    let time = i64::from_le_bytes(b[5..13].try_into().ok()?);
    let deadline = i64::from_le_bytes(b[13..21].try_into().ok()?);
    (content > 0 && (1..=9).contains(&state) && time != 0)
        .then_some(crate::combat::data_storage::DungeonRun { content, state, time, deadline })
}

/// The game's timed-event schedule, as a log line:
///
/// ```text
/// <len> 01 60 <kind u8> <event varint> <state u8> <start u64 ms> [<from u64 ms> <until u64 ms>]
/// ```
///
/// Seen 2026-11-13 (Global, Elyos): kind 3 state 1 as entry opens (from and
/// until the 3-minute entry window), state 2 as it runs (its length); kind 0
/// with one time, after the run. Event ids: first digit the side (1 Elyos,
/// 2 Asmodian), second the event (1 the Shugo Festival at :00, its nine
/// venues 01-09; 2 the Dimensional Invasion at :30), then which. Neither runs
/// every hour (invasions at 19:30, 20:30 and 23:30 that evening, not 17:30,
/// 18:30, 21:30 or 22:30), so each is logged to learn when they do.
fn timed_event(packet: &[u8]) -> Option<String> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != [0x01, 0x60] {
        return None;
    }
    let kind = *packet.get(at + 2)?;
    let event = read_varint(packet, at + 3);
    let after = at + 3 + usize::try_from(event.length).ok().filter(|&n| n > 0)?;
    let state = *packet.get(after)?;
    let times: Vec<i64> = (0..3)
        .filter_map(|i| packet.get(after + 1 + i * 8..after + 9 + i * 8))
        .map(|b| i64::from_le_bytes(b.try_into().unwrap()))
        .collect();
    let name = match (event.value / 10_000) % 10 {
        1 => "Shugo Festival",
        2 => "Dimensional Invasion",
        _ => "event",
    };
    let side = if event.value / 100_000 == 2 { "Asmodian" } else { "Elyos" };
    let utc = |ms: i64| {
        chrono::DateTime::from_timestamp_millis(ms).map_or_else(|| ms.to_string(), |t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
    };
    let times: Vec<String> = times.into_iter().map(utc).collect();
    Some(format!("{name} ({side}) {} kind {kind} state {state}: {}", event.value, times.join(" / ")))
}

/// The entity a login record names as you.
///
/// `53 20` (`20 36` before the November 2026 patches; Global has it) is sent
/// once as you enter the world, just before the map load:
///
/// ```text
/// <len> 53 20 <dbid i64> <server start i64> <result u16>
///       <option data: varint length, bytes>
///       <skill customizing: varint count, { u32 u32 u8 }*>
///       <char key varint> <customizing data: varint length, bytes>
///       <entity varint> ...
/// ```
///
/// The one seen (2026-11-12, Global, 1,730 bytes) ended 4 bytes after the
/// entity, which the self record 8 s later named as you. A result other than
/// 0, or a layout that does not end within 8 bytes of the record, names no one.
/// A login's start: `63 E2` and 5 bytes, `0B 63 E2 03 3F 00 53 00` here and
/// `... 03 3C 00 50 00` in #213 (the same at every login of each), so only
/// the opcode and length are read.
fn login_start(packet: &[u8]) -> bool {
    packet.len() == 8 && packet.get(1..3) == Some(&[0x63, 0xE2])
}

/// The login record since the game's December 2026 build: `17 D2`, sent at
/// the same moment (55 ms after the login's start, 2026-12-19, Global).
///
/// ```text
/// <len> 17 D2 <6 bytes> <dbid i64> <372 bytes not read>
///       <option data: varint length, <size u32> 78 9C ...> <entity varint>
/// ```
///
/// The skill and customizing fields that followed the option data are gone:
/// the entity (8008, the one the self record named 8 s later) ends the
/// packet. The bytes before it are compressed, so the entity is not read
/// back from the end: the option data is found by its zlib header, and must
/// run up to a varint that ends the packet exactly.
fn login_record_december(packet: &[u8], body: usize) -> Option<(u64, i32)> {
    let dbid = u64::from_le_bytes(packet.get(body + 6..body + 14)?.try_into().ok()?);
    let first = body + 14;
    let mut from = first;
    while let Some(i) = packet.get(from..)?.windows(2).position(|w| w == [0x78, 0x9C]) {
        let zlib = from + i;
        from = zlib + 1;
        let Some(options) = zlib.checked_sub(4) else { continue };
        for v_len in 1..=3usize {
            let Some(v_at) = options.checked_sub(v_len).filter(|&v| v >= first) else { break };
            let v = read_varint(packet, v_at);
            if v.length != v_len as i32 || v.value < 0 {
                continue;
            }
            let entity_at = options + v.value as usize;
            if entity_at >= packet.len() {
                continue;
            }
            let id = read_varint(packet, entity_at);
            if id.length > 0 && entity_at + id.length as usize == packet.len() && (100..=9_999_999).contains(&id.value) {
                return Some((dbid, id.value));
            }
        }
    }
    None
}

/// The login record since late December 2026 (`BE 8A` on 2026-12-28 and
/// -29, Global, Windows and Linux), 6 to 110 ms after the login's start: the
/// option data now leads, and your character's id comes twice at the end,
/// the second time just before the entity.
///
/// ```text
/// <len> BE 8A <option data: varint length, <size u32> 78 9C ...>
///       <...> <dbid i64> <8 bytes> <u32> 01 <dbid i64> <entity varint>
/// ```
///
/// Six seen, of two players (1,921 to 2,230 bytes, 388 after the option
/// data): each entity was the one the self record named 7 s later, and the
/// id the one that player's pickups (`1F 56`) gained items as (30 of 31; no
/// other id's did). Unread, the meter learnt no id and counted no drop as
/// yours, so Shugo's Ledger listed none (a player's report, 2026-12-29). The
/// opcode moved twice in December (`53 20`, `17 D2`, `BE 8A`), so this is
/// found by its shape, whatever the opcode: the zlib header at the front, and
/// the id twice, 21 bytes apart, with a server id (1000 to 2999) in its top
/// bits.
fn login_record_by_shape(packet: &[u8], body: usize) -> Option<(u64, i32)> {
    let b = packet.get(body..)?;
    let options = read_varint(b, 0);
    let o_at = usize::try_from(options.length).ok().filter(|&n| n > 0)?;
    let after = o_at.checked_add(usize::try_from(options.value).ok()?)?;
    let size = u32::from_le_bytes(b.get(o_at..o_at + 4)?.try_into().ok()?);
    if b.get(o_at + 4..o_at + 6)? != [0x78, 0x9C] || !(1..=1_000_000).contains(&size) {
        return None;
    }
    for v_len in 1..=3usize {
        let Some(entity_at) = b.len().checked_sub(v_len) else { break };
        let id = read_varint(b, entity_at);
        if id.length != v_len as i32 || !(100..=9_999_999).contains(&id.value) {
            continue;
        }
        let Some(first) = entity_at.checked_sub(29).filter(|&f| f >= after) else { continue };
        let dbid = u64::from_le_bytes(b.get(entity_at - 8..entity_at)?.try_into().ok()?);
        let again = u64::from_le_bytes(b.get(first..first + 8)?.try_into().ok()?);
        if b[entity_at - 9] == 0x01 && dbid == again && (1000..=2999).contains(&(dbid >> 48)) {
            return Some((dbid, id.value));
        }
    }
    None
}

/// The login record since the game's 30 December 2026 patch (`65 43`,
/// Global), 127 ms after the login's start: your character's id now leads,
/// and the option data comes at the end.
///
/// ```text
/// <len> 65 43 <dbid i64> 01 <entity varint> <10 × 00> <dbid i64> 00 00 00 00
///       <...> <option data: ... 78 9C ...>
/// ```
///
/// Three seen at one player's logins (1,919 to 1,921 bytes): each entity the
/// one the self record named 7 s later, the id the one their pickups
/// (`1F 56`) gained items as. Read on every packet, so held to all of it: a
/// server id (1000 to 2999) in the id's top bits, the ten zero bytes, the id
/// again, and a packet long enough to carry the zlib option data after them.
fn login_record_id_first(packet: &[u8], body: usize) -> Option<(u64, i32)> {
    let b = packet.get(body..)?;
    let dbid = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?);
    if !(1000..=2999).contains(&(dbid >> 48)) || *b.get(8)? != 0x01 {
        return None;
    }
    let id = read_varint(b, 9);
    if !(1..=4).contains(&id.length) || !(100..=9_999_999).contains(&id.value) {
        return None;
    }
    let zeros = 9 + id.length as usize;
    let again = zeros + 10;
    if b.get(zeros..again)?.iter().any(|&x| x != 0) || b.get(again..again + 8)? != dbid.to_le_bytes() {
        return None;
    }
    let rest = b.get(again + 8..)?;
    (rest.len() >= 300 && rest.windows(2).any(|w| w == [0x78, 0x9C])).then_some((dbid, id.value))
}

fn login_record(packet: &[u8]) -> Option<(u64, i32)> {
    let len = read_varint(packet, 0);
    if len.length <= 0 {
        return None;
    }
    let mut at = len.length as usize;
    if packet.get(at..at + 2)? == [0x17, 0xD2] {
        return login_record_december(packet, at + 2);
    }
    if let Some(found) = login_record_id_first(packet, at + 2) {
        return Some(found);
    }
    if let Some(found) = login_record_by_shape(packet, at + 2) {
        return Some(found);
    }
    if packet.get(at..at + 2)? != [0x53, 0x20] {
        return None;
    }
    at += 2 + 16;
    if packet.get(at..at + 2)? != [0, 0] {
        return None;
    }
    at += 2;
    let next = |at: &mut usize| {
        let v = read_varint(packet, *at);
        (v.length > 0 && v.value >= 0).then(|| {
            *at += v.length as usize;
            v.value as usize
        })
    };
    let options = next(&mut at)?;
    at += options;
    let skills = next(&mut at)?;
    at = at.checked_add(skills.checked_mul(9)?)?;
    next(&mut at)?; // char key
    let customizing = next(&mut at)?;
    at += customizing;
    if at > packet.len() {
        return None;
    }
    let id = read_varint(packet, at);
    let end = at + id.length.max(0) as usize;
    let dbid = u64::from_le_bytes(packet.get(len.length as usize + 2..len.length as usize + 10)?.try_into().ok()?);
    (id.length > 0 && end <= packet.len() && packet.len() - end <= 8).then_some((dbid, id.value))
}

pub fn varint_ending_at(
    data: &[u8],
    end: usize,
    min_start: usize,
    range: std::ops::RangeInclusive<i32>,
) -> Option<i32> {
    let mut fallback = None;
    for v_len in 1..=3usize {
        let Some(v_start) = end.checked_sub(v_len) else { break };
        if v_start < min_start || !can_read_varint(data, v_start) {
            continue;
        }
        let v = read_varint(data, v_start);
        if v.length != v_len as i32 || !range.contains(&v.value) {
            continue;
        }
        let continued = v_start > 0 && data[v_start - 1] & 0x80 != 0;
        if !continued {
            return Some(v.value);
        }
        fallback.get_or_insert(v.value);
    }
    fallback
}

/// A varint of up to 64 bits (`value`, and its `length` in bytes; 0 when
/// it can't be read), for values past `read_varint`'s 32: boss HP.
pub struct VarInt64 {
    pub value: i64,
    pub length: i32,
}

pub fn read_varint64(bytes: &[u8], offset: usize) -> VarInt64 {
    let mut value: u64 = 0;
    let mut shift = 0;
    let mut count = 0;
    loop {
        let Some(&byte) = bytes.get(offset + count) else { return VarInt64 { value: 0, length: 0 } };
        count += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return match i64::try_from(value) {
                Ok(value) => VarInt64 { value, length: count as i32 },
                Err(_) => VarInt64 { value: 0, length: 0 },
            };
        }
        shift += 7;
        if shift >= 64 {
            return VarInt64 { value: 0, length: 0 };
        }
    }
}

pub fn read_varint(bytes: &[u8], offset: usize) -> VarIntResult {
    let mut value: i32 = 0;
    let mut shift = 0;
    let mut count = 0;

    loop {
        if offset + count >= bytes.len() {
            return VarIntResult::invalid();
        }

        let byte_val = bytes[offset + count] as u32;
        count += 1;

        value |= ((byte_val & 0x7F) as i32) << shift;

        if byte_val & 0x80 == 0 {
            return VarIntResult { value, length: count as i32 };
        }

        shift += 7;
        if shift >= 32 {
            return VarIntResult::invalid();
        }
    }
}

/// Odyle energy's entry id (`01 87 93 03`), in every list and update seen,
/// from several players.
const ODYLE_ID: u32 = 60_000_001;

/// Odyle energy as `(basic, charged)`, when among the entries.
///
/// The kind is which of basic and charged are sent, a zero being left out:
/// `0c` both, `04` basic only (`04 01 87 93 03 c8 06`, 840 and 0, at a login
/// on 2026-10-16), `08` charged only (`08 01 87 93 03 ab 0e`, 0 and 1835, in
/// a player's log of 2026-10-15). Only the entry with the energy's id:
/// another (`0c 61 00 0c 01 00 00 00 04 01 03`, id 1) was once read as 0
/// basic, 0 charged.
fn odyle_energy_in(entries: &[ContentEntry]) -> Option<(u32, u32)> {
    // Generous bounds (the game's are 840, or 560 without a membership, and
    // 2000): only to turn away bytes that merely look like the entry.
    let ok = |n: u32| n <= 100_000;
    let (_, v) = entries.iter().find(|(id, _)| *id == ODYLE_ID)?;
    (ok(v[0]) && ok(v[1])).then_some((v[0], v[1]))
}

/// Odyle energy in a `0b 61` whose list doesn't read whole: its entry found
/// by the id.
fn odyle_energy_in_list(body: &[u8]) -> Option<(u32, u32)> {
    let id = ODYLE_ID.to_le_bytes();
    (0..body.len())
        .filter(|&i| matches!(body[i], 0x04 | 0x08 | 0x0C) && body.get(i + 1..i + 5) == Some(&id[..]))
        .find_map(|i| match content_entry_at(body, i)?.0 {
            Entry::Count(entry) => odyle_energy_in(&[entry]),
            Entry::Time(..) => None,
        })
}

/// The Subscribe table's memberships: those with the Odyle energy benefits.
const MEMBERSHIPS: [u32; 6] = [1, 3, 4, 5, 6, 7];

/// The latest end (unix ms) of a membership in a `3b e3` subscription list,
/// 0 when it holds none; None for any other packet, or one that doesn't read
/// whole.
fn membership_ends_in(packet: &[u8]) -> Option<i64> {
    let length = read_varint(packet, 0);
    if length.length <= 0 {
        return None;
    }
    let at = length.length as usize;
    if packet.get(at..at + 2)? != [0x3B, 0xE3] {
        return None;
    }
    let count = read_varint(packet, at + 2);
    if count.length <= 0 || count.value < 0 {
        return None;
    }
    let records = &packet[at + 2 + count.length as usize..];
    const RECORD: usize = 21;
    if records.len() != count.value as usize * RECORD {
        return None;
    }
    let u64_at = |r: &[u8], i: usize| u64::from_le_bytes(r[i..i + 8].try_into().unwrap());
    Some(
        records
            .chunks_exact(RECORD)
            .filter(|r| MEMBERSHIPS.contains(&u32::from_le_bytes(r[1..5].try_into().unwrap())))
            .map(|r| u64_at(r, 13).min(i64::MAX as u64) as i64)
            .max()
            .unwrap_or(0),
    )
}

/// One entry count: its id and `[first, second]` value.
pub type ContentEntry = (u32, [u32; 2]);
/// The game's entry counts, by entry id.
pub type ContentCounts = Vec<ContentEntry>;

/// The entries holding a time instead of a count (kind `01`), by entry id:
/// the Abyss passages' usage time left (ms), others' times.
pub type ContentTimes = Vec<(u32, u64)>;

/// The entries of a list or an update, counts and times apart.
#[derive(Debug, Default)]
pub struct ContentEntries {
    pub counts: ContentCounts,
    pub times: ContentTimes,
    /// A time entry's added time (ms), by id: what items put in, apart from
    /// the basic time (`times`). 0 for one sent without it.
    pub added: Vec<(u32, u64)>,
}

/// One entry: a count, or a time (id, basic u64, added u64).
enum Entry {
    Count(ContentEntry),
    Time(u32, u64, u64),
}

/// One entry of the entry counts read as the game lays it out, `<kind> <id
/// u32 LE> <values>`: kind `00` no value (both 0), `01` a u64 (a time, not a
/// count), `02` the second u64, `03` both, `04` the first value, `08` the
/// second, `0c` both (varints). A time's two are as the game's usage window
/// shows them (2026-11-29, Lower Abyss: "Basic Usage Time 04:53:12/07:00:00",
/// "Added Usage Time 00:00:00/07:00:00"): the basic time, and the time items
/// such as a Rift Stone added (ms). Odyle
/// energy is id 60000001 (`01 87 93 03`), Shugo Festival keys id 1. Returns
/// the entry and where the next begins. Ids seen run from 1 to 90000006 and
/// counts stay in the thousands, so an id of 0 or past 99999999, or a count
/// past a million, is not an entry.
fn content_entry_at(body: &[u8], at: usize) -> Option<(Entry, usize)> {
    let kind = *body.get(at)?;
    let id = u32::from_le_bytes(body.get(at + 1..at + 5)?.try_into().ok()?);
    if id == 0 || id > 99_999_999 {
        return None;
    }
    let mut o = at + 5;
    let mut v = [0u32; 2];
    let value = |o: &mut usize| try_read_varint(body, o).filter(|&n| n <= 1_000_000).map(|n| n as u32);
    match kind {
        0x00 => {}
        0x01 | 0x02 => {
            let time = u64::from_le_bytes(body.get(o..o + 8)?.try_into().ok()?);
            let (basic, added) = if kind == 0x01 { (time, 0) } else { (0, time) };
            return Some((Entry::Time(id, basic, added), o + 8));
        }
        // Id 3 came as two u64 on 2026-10-29 (23768000, 3600000): its basic
        // time, and an hour a Rift Stone added.
        0x03 => {
            let time = u64::from_le_bytes(body.get(o..o + 8)?.try_into().ok()?);
            let added = u64::from_le_bytes(body.get(o + 8..o + 16)?.try_into().ok()?);
            return Some((Entry::Time(id, time, added), o + 16));
        }
        0x04 => v[0] = value(&mut o)?,
        0x08 => v[1] = value(&mut o)?,
        0x0C => {
            v[0] = value(&mut o)?;
            v[1] = value(&mut o)?;
        }
        _ => return None,
    }
    Some((Entry::Count((id, v)), o))
}

impl ContentEntries {
    fn push(&mut self, entry: Entry) {
        match entry {
            Entry::Count(count) => self.counts.push(count),
            Entry::Time(id, time, added) => {
                self.times.push((id, time));
                self.added.push((id, added));
            }
        }
    }
}

/// `count` entries from `at`, and where they end.
fn content_entries(body: &[u8], mut at: usize, count: usize) -> Option<(ContentEntries, usize)> {
    let mut out = ContentEntries::default();
    for _ in 0..count {
        let (entry, next) = content_entry_at(body, at)?;
        out.push(entry);
        at = next;
    }
    Some((out, at))
}

/// The whole list in a `0b 61`: `<count varint> <entries>`, the list being
/// the rest of the record. Where other things come first, the list is found
/// as the place from which a count of entries ends right at the end.
fn content_counts_in_list(body: &[u8]) -> Option<ContentEntries> {
    (0..body.len()).find_map(|start| {
        let mut o = start;
        let count = try_read_varint(body, &mut o)? as usize;
        if count == 0 || count > 1000 {
            return None;
        }
        let (entries, end) = content_entries(body, o, count)?;
        (end == body.len() && entries.counts.iter().any(|(id, _)| *id == ODYLE_ID)).then_some(entries)
    })
}

/// The entries that changed, in a `0c 61`: `<count u8> <entries> <tail>`.
/// The first byte is not quite a count: updates with `00` there carry an
/// entry too (`0c 61 00 08 01 87 93 03 ab 0e 03`, 2026-10-15). The tail
/// seen is one byte after a `00` count and five (`01 <u32>`) after `01`, so
/// entries that don't all read, or leave more than five bytes, are not an
/// update.
fn content_counts_in_update(body: &[u8]) -> Option<ContentEntries> {
    let count = (*body.first()?).max(1) as usize;
    let (out, end) = content_entries(body, 1, count)?;
    ((!out.counts.is_empty() || !out.times.is_empty()) && body.len() - end <= 5).then_some(out)
}

/// The Daily Duty board in a `1c 8d` (see
/// `StreamProcessor::parse_daily_duty_packet`): its offers and the next reset
/// (unix ms). The whole record must read as a board, its reset ending it.
fn daily_duty_board(body: &[u8]) -> Option<(Vec<DutyOffer>, i64)> {
    let u32_at = |o: usize| body.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let mut o = 8;
    let count = try_read_varint(body, &mut o)? as usize;
    if count == 0 || count > 100 {
        return None;
    }
    let mut offers = Vec::with_capacity(count);
    for _ in 0..count {
        let offer = u32_at(o)?;
        let quest = u32_at(o + 4)?;
        let number = u32_at(o + 8)?;
        let state = *body.get(o + 16)?;
        let rewards = *body.get(o + 17)? as usize;
        o += 18;
        for _ in 0..rewards {
            o += 4;
            try_read_varint(body, &mut o)?;
            o += 9;
        }
        offers.push(DutyOffer { offer, quest, number, state });
    }
    let reset = i64::from_le_bytes(body.get(o..o + 8)?.try_into().ok()?);
    // A reset a year either side of 2026 at most: anything else wasn't a board.
    (body.len() == o + 17 && (1_750_000_000_000..1_850_000_000_000).contains(&reset)).then_some((offers, reset))
}

/// One shop limit at `at` (see `StreamProcessor::parse_shop_and_craft_packet`):
/// `(item id, bought, next reset ms)`.
fn shop_limit_at(body: &[u8], at: usize) -> Option<(u32, u32, i64)> {
    let b = body.get(at..at + 16)?;
    let id = u32::from_le_bytes(b[0..4].try_into().ok()?);
    let bought = u32::from_le_bytes(b[4..8].try_into().ok()?);
    let reset = i64::from_le_bytes(b[8..16].try_into().ok()?);
    // Never resetting is year 2100 (item 1254); anything else wasn't one.
    (1_750_000_000_000..=4_200_000_000_000).contains(&reset).then_some((id, bought, reset))
}

/// The shop's limits in an `8e 56`: the whole record must read as them.
fn shop_limits(body: &[u8]) -> Option<Vec<(u32, u32, i64)>> {
    let count = *body.get(2)? as usize;
    if count == 0 || body[..2] != [0, 0] || body.len() != 3 + 16 * count {
        return None;
    }
    (0..count).map(|k| shop_limit_at(body, 3 + 16 * k)).collect()
}

/// Whether `(recipe, crafted)` reads as a craft count: recipe ids seen run
/// from 31036002 to 72046054, counts are a week's (16 at most).
fn plausible_craft((recipe, crafted): (u32, u32)) -> bool {
    (1..=99_999_999).contains(&recipe) && crafted <= 10_000
}

/// The crafting window's recipes in an `8f 8d`: `(recipe, crafted)`, the
/// whole record read as sections of them, none empty, each count plausible
/// (`plausible_craft`): a whole list replaces every count.
fn craft_list(body: &[u8]) -> Option<Vec<(u32, u32)>> {
    if body.get(..4)? != [0, 0, 0, 0] {
        return None;
    }
    let mut out = Vec::new();
    let mut o = 4;
    while o < body.len() {
        let count = body[o] as usize;
        if count == 0 {
            return None;
        }
        o += 1;
        for _ in 0..count {
            let entry = body.get(o..o + 8)?;
            let craft = (u32::from_le_bytes(entry[..4].try_into().ok()?), u32::from_le_bytes(entry[4..].try_into().ok()?));
            if !plausible_craft(craft) {
                return None;
            }
            out.push(craft);
            o += 8;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A craft done in an `8b 8d`: `(recipe, crafted)`, the server's count or
/// the character's (one of them is 0).
fn craft_done(body: &[u8]) -> Option<(u32, u32)> {
    let u32_at = |o: usize| body.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    if body.len() != 41 || body[..3] != [0, 0, 1] || u32_at(3)? != u32_at(9)? {
        return None;
    }
    Some((u32_at(3)?, u32_at(33)?.saturating_add(u32_at(37)?))).filter(|&c| plausible_craft(c))
}

fn try_read_varint(bytes: &[u8], offset: &mut usize) -> Option<i32> {
    let result = read_varint(bytes, *offset);
    if result.length <= 0 {
        return None;
    }
    *offset += result.length as usize;
    if result.value < 0 { None } else { Some(result.value) }
}

fn can_read_varint(bytes: &[u8], offset: usize) -> bool {
    if offset >= bytes.len() {
        return false;
    }
    let mut idx = offset;
    let mut count = 0;
    while idx < bytes.len() && count < 5 {
        let byte_val = bytes[idx] as u32;
        if byte_val & 0x80 == 0 {
            return true;
        }
        idx += 1;
        count += 1;
    }
    false
}

fn parse_u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset], data[offset + 1], data[offset + 2], data[offset + 3],
    ])
}

fn is_valid_skill_code(skill_code: i32) -> bool {
    (1..=299_999_999).contains(&skill_code)
}

fn decode_spec_flags(raw: i32) -> [bool; 5] {
    let mut result = [false; 5];
    if (30_000_000..=30_999_999).contains(&raw) {
        return result;
    }
    let mut suffix = (raw % 10000) / 10;
    if suffix <= 0 {
        return result;
    }
    while suffix > 0 {
        let slot = suffix % 10;
        if slot < 1 || slot > 5 {
            return [false; 5];
        }
        result[(slot - 1) as usize] = true;
        suffix /= 10;
    }
    result
}

/// The tail of a damage record after its value, when it has the shape the
/// game's own record confirms: `(end offset, layout-4 field, additional hits,
/// their damage)`. `None` when the bytes do not end cleanly at the next record.
///
/// A spirit's layout-4 record has no layout-4 field: the additional hits follow
/// the value directly (2026-10-04, the game's AdditionalHitCount per spirit
/// skill matches only when read this way). A player's record has the field.
fn parse_hit_tail(packet: &[u8], offset: usize, layout: i32, switch_value: i32, value: i32) -> Option<(usize, i32, i32, i32)> {
    parse_hit_tail_as(packet, offset, layout, switch_value, value)
        .or_else(|| (layout == 4).then(|| parse_hit_tail_as(packet, offset, 6, switch_value, value)).flatten())
}

fn parse_hit_tail_as(packet: &[u8], mut offset: usize, layout: i32, switch_value: i32, value: i32) -> Option<(usize, i32, i32, i32)> {
    let mut field = 0;
    if layout == 4 {
        field = try_read_varint(packet, &mut offset)?;
        if !(1..=25).contains(&field) {
            return None;
        }
    }
    let (mut count, mut damage) = (0, 0i64);
    if switch_value & 0x20 != 0 {
        count = try_read_varint(packet, &mut offset)?;
        if !(1..=25).contains(&count) {
            return None;
        }
        for _ in 0..count {
            let hit = try_read_varint(packet, &mut offset)?;
            if hit < 0 {
                return None;
            }
            damage += i64::from(hit);
        }
        if damage >= i64::from(value) {
            return None;
        }
    }
    // A hit into a shield: the effects that absorbed part of it, a count and
    // that many u32 ids. The value before them is what got through (#94).
    if switch_value & 0x40 != 0 {
        let absorbed = try_read_varint(packet, &mut offset)?;
        if !(1..=8).contains(&absorbed) {
            return None;
        }
        offset = offset.checked_add(4 * absorbed as usize)?;
        if offset > packet.len() {
            return None;
        }
    }
    let rest = &packet[offset.min(packet.len())..];
    let clean_end = rest.is_empty()
        || (rest.len() >= 2 && rest[1] == 0x00 && (1..=7).contains(&rest[0]))
        || rest.starts_with(&[0x04, 0x38]);
    clean_end.then_some((offset, field, count, damage as i32))
}

/// The damage plotter after a record's hit type: the flags byte, the HP a
/// Regeneration hit restored, and the angle byte (absent at the very end).
struct Plotter {
    flags: u8,
    // Only its length is used for now; the value is checked by the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    hp: i32,
    hp_len: usize,
    angle: Option<u8>,
}

fn read_plotter(packet: &[u8], offset: usize) -> Option<Plotter> {
    let flags = *packet.get(offset)?;
    let mut at = offset + 1;
    let hp = try_read_varint(packet, &mut at)?;
    Some(Plotter { flags, hp, hp_len: at - offset - 1, angle: packet.get(at).copied() })
}

fn should_use_repeated_hit_damage(switch_value: i32, encoded_damage: i32, multi_hit_count: i32, first_multi_hit_value: Option<i32>, all_match: bool) -> bool {
    let repeated = match first_multi_hit_value {
        Some(v) => v,
        None => return false,
    };
    if switch_value != 54 { return false; }
    if multi_hit_count <= 0 || !all_match { return false; }
    let main_component = encoded_damage - multi_hit_count * repeated;
    if main_component > repeated { return false; }
    encoded_damage / 10 == repeated
}

/// Decode the body of a `02 97` party roster packet. `at` is the first byte
/// after the opcode. Returns the members that parsed cleanly, or `None` if the
/// header does not look like a roster (the opcode is scanned for in raw byte
/// streams, so the header checks double as the false-positive filter).
/// See `StreamProcessor::scan_party_roster` for the layout.
fn parse_party_roster_at(data: &[u8], at: usize) -> Option<Roster> {
    let party_key = parse_u32_le(data.get(at..at + 4)?, 0);
    let mut o = at.checked_add(4)?; // party_key u32
    let name_len = *data.get(o)? as usize;
    o += 1;
    // The party's title, UTF-8: 40 bytes was 13 Chinese characters, and a
    // party titled in 43 bytes went unread, its members never shown, its
    // Ready marks never counted (2026-12-12). The checks below still tell a
    // roster from anything else.
    if !(1..=120).contains(&name_len) {
        return None;
    }
    std::str::from_utf8(data.get(o..o + name_len)?).ok()?;
    o += name_len;

    let party_size = *data.get(o)? as usize;
    o += 1;
    if !(1..=12).contains(&party_size) {
        return None;
    }
    // The instance the party is queued for / inside. Identifies both the dungeon
    // and its difficulty tier: Ferocious Horn Den is 600091/600092/600093 for
    // Exploration / Conquest [Normal] / Conquest [Hard].
    let dungeon_id = parse_u32_le(data.get(o..o + 4)?, 0) as i32;
    let leader_dbid = u64::from_le_bytes(data.get(o + 6..o + 14)?.try_into().ok()?);
    o += 4 + 2 + 8 + 3; // dungeon_id, 2 pad, leader_dbid, 3 pad
    let count_info = read_varint(data, o);
    if count_info.length <= 0 || !(1..=12).contains(&count_info.value) {
        return None;
    }
    o += count_info.length as usize;

    let count = count_info.value;
    let mut members = Vec::new();
    let mut name_fields = Vec::new();
    let mut complete = false;
    for _ in 0..count {
        if o + 20 > data.len() {
            break;
        }
        let mask = data[o];
        let slot = data[o + 1];
        o += 2; // presence_mask, slot
        let dbid = u64::from_le_bytes(data.get(o..o + 8)?.try_into().ok()?);
        o += 8;
        let nick_len = *data.get(o)? as usize;
        o += 1;
        // An empty name is a vacant slot. Vacant slots can sit between members
        // (slots 1 and 5 filled, 2-4 empty), so look past them for a later one;
        // when there is none, the roster ends here.
        if nick_len == 0 {
            match find_later_member(data, o, slot, count) {
                Some(next) => {
                    o = next;
                    continue;
                }
                None => {
                    complete = true;
                    break;
                }
            }
        }
        let Some((nickname, mut member, name_field, next)) = roster_member_at(data, o, nick_len, slot, dbid) else {
            break;
        };
        member.ready = mask & READY_BIT != 0;
        o = next;
        name_fields.push(name_field);
        members.push((nickname, member));

        if i32::from(slot) >= count {
            complete = true;
            break;
        }
        // The record tail is likewise variable, so re-acquire the next member by
        // its header: the following slot number, a world id in the top of its
        // dbid, and a decodable name right behind it. The next slot may be
        // vacant instead; the walk then reads it as one.
        match find_next_member(data, o, slot.wrapping_add(1))
            .or_else(|| find_vacant_slot(data, o, slot.wrapping_add(1)))
        {
            Some(next) => o = next,
            None => break,
        }
    }
    if members.is_empty() {
        return None;
    }
    Some(Roster { party_key, leader_dbid, members, complete, dungeon_id, name_fields })
}

/// The member a `0B 97` join notice names, if `packet` is one.
fn party_join(packet: &[u8]) -> Option<(String, crate::combat::data_storage::PartyMember)> {
    let length_info = read_varint(packet, 0);
    let at = usize::try_from(length_info.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != [0x0B, 0x97] {
        return None;
    }
    let o = at + 2;
    let slot = *packet.get(o + 1)?;
    if !(1..=12).contains(&slot) {
        return None;
    }
    let dbid = u64::from_le_bytes(packet.get(o + 2..o + 10)?.try_into().ok()?);
    if !(1000..=2999).contains(&(dbid >> 48)) {
        return None;
    }
    let nick_len = *packet.get(o + 10)? as usize;
    if nick_len == 0 {
        return None;
    }
    let (name, mut member, _, _) = roster_member_at(packet, o + 11, nick_len, slot, dbid)?;
    member.ready = packet[o] & READY_BIT != 0;
    Some((name, member))
}

/// A member marked Ready: bit 0x02 of the mask byte before the slot in a
/// roster's or a join notice's member record (0x0e ready, 0x0c not; the
/// leader 0x0c, having no Ready of their own). Seen 2026-12-12 in a party
/// formed for a dungeon: three members Ready when the player joined, and
/// the player's own record turning 0x0e after they marked Ready.
const READY_BIT: u8 = 0x02;

/// A Ready mark as it changes: `<len> 16 97 <dbid u64> <0|1>` another
/// member's, `<len> 15 97 00 00 <0|1>` your own (2026-12-12: five of yours
/// in 16 s, 1 and 0 in turn, as the player clicked Ready and undid it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadyMark {
    Member(u64, bool),
    Own(bool),
}

fn ready_mark(packet: &[u8]) -> Option<ReadyMark> {
    let length = read_varint(packet, 0);
    let at = usize::try_from(length.length).ok().filter(|&n| n > 0)?;
    let body = packet.get(at..)?;
    let flag = |b: u8| match b {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    match body {
        [0x16, 0x97, rest @ ..] if rest.len() == 9 => {
            let dbid = u64::from_le_bytes(rest[..8].try_into().ok()?);
            (1000..=2999).contains(&(dbid >> 48)).then_some(())?;
            Some(ReadyMark::Member(dbid, flag(rest[8])?))
        }
        [0x15, 0x97, 0x00, 0x00, f] => Some(ReadyMark::Own(flag(*f)?)),
        _ => None,
    }
}

/// One member record of a `02 97` roster or a `0B 97` join notice, from its
/// name on (`o` is the first byte of the name, `nick_len` long): the member,
/// its name field, and where the record's combat power ends.
fn roster_member_at(
    data: &[u8],
    mut o: usize,
    nick_len: usize,
    slot: u8,
    dbid: u64,
) -> Option<(String, crate::combat::data_storage::PartyMember, std::ops::Range<usize>, usize)> {
    let server_id = (dbid >> 48) as u16;
    if nick_len > 40 || o + nick_len > data.len() {
        return None;
    }
    // Letters and digits only, as every other name the parser keeps:
    // the roster's field was taken as it came (security audit M8).
    let nickname: String = match std::str::from_utf8(&data[o..o + nick_len]) {
        Ok(s) => s.chars().filter(|c| c.is_alphanumeric()).collect(),
        Err(_) => return None,
    };
    if nickname.is_empty() {
        return None;
    }
    let name_field = o..o + nick_len;
    o += nick_len;
    if o + 12 > data.len() {
        return None;
    }
    let job = crate::entity::job_class::JobClass::from_roster_class(parse_u32_le(data, o));
    o += 4;
    let level = parse_u32_le(data, o) as i32;
    o += 4;
    if !(1..=200).contains(&level) {
        return None;
    }
    let gear_score = parse_u32_le(data, o) as i32;
    o += 4;
    if !(0..=1_000_000).contains(&gear_score) {
        return None;
    }

    // The stretch between the gear score and combat power is not fixed
    // width — the same roster can carry an extra byte for one member and not
    // another, and a party-state change widens every record's tail. Anchor
    // on the member's world id instead: it is repeated here as a u16 and we
    // already know its value from the top half of `dbid`. Combat power then
    // sits a fixed distance past it.
    // A member on another world than their own has that world here
    // instead, a byte further on: Aylinn, of 2308, as `07 fe 08` (2302)
    // where the others had `00 09` (2026-10-17). Not finding it lost her
    // and every member after her. Any world then, with a combat power
    // where it would be, and the tag byte before it: always 1-4 (71 448
    // members of one player's saved rosters, 2026-10-23). Without the tag,
    // a world whose low byte is small read one byte early, the byte before
    // it as its low byte: Ardilcan of Beritra on such a world showed
    // 23 371 012 (his 91 293, shifted a byte, and the tag 4). Read there, the
    // tag is the second u16's high byte, `10` or the world's own.
    let Some(anchor) = find_u16(data, o, o + 10, server_id).or_else(|| {
        (o..o + 10).find(|&i| {
            let world = data.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
            let tag = data.get(i + 4);
            let power = data.get(i + 5..i + 13).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
            world.is_some_and(|w| (1000..=2999).contains(&w))
                && tag.is_some_and(|t| (1..=4).contains(t))
                && power.is_some_and(|p| (1..=100_000_000).contains(&p))
        })
    }) else {
        return None;
    };
    o = anchor + 2 + 2 + 1; // world id, a second u16, one tag byte
    let combat_power = u64::from_le_bytes(data.get(o..o + 8)?.try_into().ok()?);
    o += 8;
    if combat_power > 100_000_000 {
        return None;
    }
    Some((
        nickname,
        crate::combat::data_storage::PartyMember {
            slot,
            level,
            gear_score,
            combat_power: combat_power as i64,
            server_id,
            dbid,
            job,
            // Set from the record's mask byte by the caller.
            ready: false,
        },
        name_field,
        o,
    ))
}

/// Find a little-endian `u16` equal to `wanted` in `data[from..to]`.
fn find_u16(data: &[u8], from: usize, to: usize, wanted: u16) -> Option<usize> {
    let end = to.min(data.len().saturating_sub(2));
    (from..=end).find(|&i| u16::from_le_bytes([data[i], data[i + 1]]) == wanted)
}

/// Re-acquire the start of the next party member record by its header shape:
/// `<mask u8> <slot u8> <dbid u64> <name_len u8> <utf8 name>`, where the slot is
/// known and the top `u16` of the dbid is a plausible world id.
fn find_next_member(data: &[u8], from: usize, expected_slot: u8) -> Option<usize> {
    find_member_within(data, from, 32, expected_slot)
}

/// A named member in a slot after `slot`, past the vacant records between.
/// A vacant record is about 35-37 bytes, of varying width like a member's.
fn find_later_member(data: &[u8], from: usize, slot: u8, count: i32) -> Option<usize> {
    let last = u8::try_from(count).ok()?;
    (slot.checked_add(1)?..=last)
        .find_map(|next| find_member_within(data, from, 48 * usize::from(next - slot), next))
}

/// A vacant record for `expected_slot` near `from`: a zero mask, the slot, a
/// zero dbid and an empty name.
fn find_vacant_slot(data: &[u8], from: usize, expected_slot: u8) -> Option<usize> {
    let end = (from + 32).min(data.len().saturating_sub(11));
    (from..=end).find(|&i| data[i] == 0 && data[i + 1] == expected_slot && data[i + 2..i + 11].iter().all(|&b| b == 0))
}

fn find_member_within(data: &[u8], from: usize, span: usize, expected_slot: u8) -> Option<usize> {
    let end = (from + span).min(data.len().saturating_sub(12));
    for i in from..=end {
        if data[i + 1] != expected_slot {
            continue;
        }
        let server_id = u16::from_le_bytes([data[i + 8], data[i + 9]]);
        if server_id == 0 || server_id > 9_999 {
            continue;
        }
        let name_len = data[i + 10] as usize;
        if name_len == 0 || name_len > 40 || i + 11 + name_len > data.len() {
            continue;
        }
        if std::str::from_utf8(&data[i + 11..i + 11 + name_len]).is_err() {
            continue;
        }
        return Some(i);
    }
    None
}

/// Validate the owner block that follows a spawn's `parent_key` and return the
/// parent id. See `StreamProcessor::find_spawn_parent_key`.
///
/// ```text
/// <parent_key u32 LE> <legion_id u32> <u16 = 0> <u16 server_id> <len u8> <utf8 legion name>
/// ```
fn parse_spawn_owner_block(packet: &[u8], at: usize, self_id: i32) -> Option<i32> {
    if at + 13 > packet.len() {
        return None;
    }
    let parent = parse_u32_le(packet, at);
    if parent == 0 || parent > 9_999_999 || parent as i32 == self_id {
        return None;
    }
    // Two-byte pad that is always zero, then a plausible world id.
    if u16::from_le_bytes([packet[at + 8], packet[at + 9]]) != 0 {
        return None;
    }
    let server_id = u16::from_le_bytes([packet[at + 10], packet[at + 11]]);
    if server_id == 0 || server_id > 9_999 {
        return None;
    }
    let name_len = packet[at + 12] as usize;
    if name_len > 40 || at + 13 + name_len > packet.len() {
        return None;
    }
    // A legion-less owner has an empty name here; anything else must decode.
    std::str::from_utf8(&packet[at + 13..at + 13 + name_len]).ok()?;
    Some(parent as i32)
}

fn find_pattern(data: &[u8], start: usize, pattern: &[u8]) -> Option<usize> {
    if data.len() < pattern.len() + start {
        return None;
    }
    for i in start..=data.len() - pattern.len() {
        if data[i..i + pattern.len()] == *pattern {
            return Some(i);
        }
    }
    None
}

fn to_hex_range(bytes: &[u8], start: usize, end: usize) -> String {
    let s = start.min(bytes.len());
    let e = end.min(bytes.len());
    bytes[s..e].iter().map(|b| format!("{:02X}", b)).collect::<Vec<_>>().join(" ")
}

fn to_hex(bytes: &[u8]) -> String {
    to_hex_range(bytes, 0, bytes.len())
}

/// The name the game gives a character that has not been named yet: `$` then
/// letters and digits.
fn is_placeholder_name(raw: &str) -> bool {
    raw.strip_prefix('$')
        .is_some_and(|rest| rest.len() >= 4 && rest.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Byte lengths a length-prefixed name field can have: 1 to 12 characters of
/// up to 4 UTF-8 bytes each.
const NAME_FIELD_BYTES: std::ops::RangeInclusive<usize> = 1..=48;

/// A character name read from a field whose length the packet states.
///
/// Names are 1 to 12 characters: letters in any script (Latin with accents,
/// Japanese, Hangul, Han…) and digits, with at least one letter. The whole
/// field must be the name; anything else means we are not on a name field.
/// Unlike `sanitize_nickname`, a one-character name is fine here: the stated
/// length is what guards against picking up junk.
fn exact_name(field: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(field).ok()?;
    let chars = name.chars().count();
    let valid = (1..=12).contains(&chars)
        && name.chars().all(char::is_alphanumeric)
        && name.chars().any(char::is_alphabetic);
    valid.then(|| name.to_string())
}

fn sanitize_nickname(nickname: &str) -> Option<String> {
    let trimmed = nickname.split('\0').next().unwrap_or("").trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut result = String::new();
    let mut only_numbers = true;
    let mut has_cjk = false;

    for ch in trimmed.chars() {
        if !ch.is_alphanumeric() {
            if result.is_empty() {
                return None;
            }
            break;
        }
        if ch == '\u{FFFD}' {
            if result.is_empty() {
                return None;
            }
            break;
        }
        if ch.is_control() {
            if result.is_empty() {
                return None;
            }
            break;
        }
        result.push(ch);
        if ch.is_alphabetic() {
            only_numbers = false;
        }
        if is_cjk_char(ch) {
            has_cjk = true;
        }
    }

    if result.is_empty() || only_numbers {
        return None;
    }

    if result.chars().count() < 2 && !has_cjk {
        return None;
    }

    Some(result)
}

fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    // CJK Unified Ideographs
    (0x4E00..=0x9FFF).contains(&cp)
    // Hangul Syllables
    || (0xAC00..=0xD7AF).contains(&cp)
    // CJK Extension A/B
    || (0x3400..=0x4DBF).contains(&cp)
    || (0x20000..=0x2A6DF).contains(&cp)
    // Hangul Jamo
    || (0x1100..=0x11FF).contains(&cp)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum UnicodeScript {
    Han,
    Hangul,
    Other,
}

/// Your server (u16) and class (u32, the roster's encoding), which follow the
/// name in a self record. The server must read as one; the class need not,
/// as Amber1's record on Nezekan (2026-10-01) has other bytes there.
fn self_profile(data: &[u8], after: usize) -> Option<(u16, Option<JobClass>)> {
    let rest = data.get(after..after + 2)?;
    let server = u16::from_le_bytes([rest[0], rest[1]]);
    let job = data
        .get(after + 2..after + 6)
        .and_then(|b| JobClass::from_roster_class(u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
    (1000..3000).contains(&server).then_some((server, job))
}

fn unicode_script(ch: char) -> UnicodeScript {
    let cp = ch as u32;
    if (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp) || (0x20000..=0x2A6DF).contains(&cp) {
        UnicodeScript::Han
    } else if (0xAC00..=0xD7AF).contains(&cp) || (0x1100..=0x11FF).contains(&cp) {
        UnicodeScript::Hangul
    } else {
        UnicodeScript::Other
    }
}

// ===== WHERE RECORDS HOLD NAMES =====
//
// The parser's name readers, as functions of the bytes alone: what each reads
// and where in the packet the name sits. The parser reads names through them,
// and the Evidence Slice blinds names where they say a name is (`name_fields`),
// so the two can never disagree about where a name is.

/// The `04 8D` record at the front of a packet, as
/// `StreamProcessor::parse_summon_ownership_packet` reads it: the summon, its
/// owner, and the owner's name field (start, length) if one follows.
fn ownership_at_front(packet: &[u8]) -> Option<(i32, i32, Option<(usize, usize)>)> {
    let length_info = read_varint(packet, 0);
    if length_info.length < 0 {
        return None;
    }
    let offset = length_info.length as usize;
    if offset + 1 >= packet.len() {
        return None;
    }
    if packet[offset] != 0x04 || packet[offset + 1] != 0x8D {
        return None;
    }

    let mut pos = offset + 2;
    let summon_info = read_varint(packet, pos);
    // Any id but 0: players under 100 too (#210).
    if summon_info.length <= 0 || summon_info.value < 1 {
        return None;
    }
    let summon_id = summon_info.value;
    pos += summon_info.length as usize;

    // Skip 4-byte fixed field
    if pos + 4 > packet.len() {
        return None;
    }
    pos += 4;

    let owner_info = read_varint(packet, pos);
    if owner_info.length <= 0 || owner_info.value < 1 {
        return None;
    }
    let owner_id = owner_info.value;
    pos += owner_info.length as usize;

    if owner_id == summon_id {
        return None;
    }

    // Name field after owner ID
    let mut name = None;
    let meta_info = read_varint(packet, pos);
    if meta_info.length > 0 {
        pos += meta_info.length as usize;
        if pos < packet.len() {
            let name_len = packet[pos] as usize;
            if (1..=36).contains(&name_len) && pos + 1 + name_len <= packet.len() {
                name = Some((pos + 1, name_len));
            }
        }
    }
    Some((summon_id, owner_id, name))
}

/// A `04 8D` ownership or loot record found anywhere in `data`.
struct Ownership {
    summon_id: i32,
    owner_id: i32,
    server_id: u16,
    name: String,
    field: std::ops::Range<usize>,
}

/// The `04 8D` record's owner where it sits in every record seen so far,
/// right after the fixed field: `<owner varint> <server id u16 LE>
/// <len><name>`, any id but 0 and the victim's own.
fn owner_after_fixed(data: &[u8], after_fixed: usize, summon_id: i32) -> Option<Ownership> {
    let owner = read_varint(data, after_fixed);
    if owner.length <= 0 || !(1..=99_999).contains(&owner.value) || owner.value == summon_id {
        return None;
    }
    let server_idx = after_fixed + owner.length as usize;
    let server_id = u16::from_le_bytes([*data.get(server_idx)?, *data.get(server_idx + 1)?]);
    if !(1000..=2999).contains(&server_id) {
        return None;
    }
    let name_len_idx = server_idx + 2;
    let name_len = *data.get(name_len_idx)? as usize;
    let name_end = name_len_idx + 1 + name_len;
    if !NAME_FIELD_BYTES.contains(&name_len) || name_end > data.len() {
        return None;
    }
    let name = exact_name(&data[name_len_idx + 1..name_end])?;
    Some(Ownership { summon_id, owner_id: owner.value, server_id, name, field: name_len_idx + 1..name_end })
}

/// Every `04 8D` record in `data` that names its owner, as
/// `StreamProcessor::scan_for_embedded_04_8d` reads them.
fn ownership_records(data: &[u8]) -> Vec<Ownership> {
    let mut out = Vec::new();
    let mut search_offset = 0;
    let pattern: [u8; 2] = [0x04, 0x8D];

    while search_offset + 1 < data.len() {
        let idx = find_pattern(data, search_offset, &pattern);
        if idx.is_none() {
            break;
        }
        let idx = idx.unwrap();

        search_offset = idx + 2;
        if search_offset >= data.len() {
            break;
        }

        // Ids under 100 are players too: a character was entity 45 for a
        // whole Abyss fight, and its 5 kills and the assists on another
        // player's (entity 12) were lost (#210). Such records are read only
        // where the owner sits right after the fixed field, below.
        let summon_info = read_varint(data, search_offset);
        if summon_info.length <= 0 || !(1..=9_999_999).contains(&summon_info.value) {
            continue;
        }
        let summon_id = summon_info.value;

        let fixed_field_start = search_offset + summon_info.length as usize;
        if fixed_field_start + 4 > data.len() {
            continue;
        }

        // The owner follows: `<owner varint> <server id u16 LE> <len><name>`.
        // The server id was once matched as the literal bytes `E0 07` /
        // `E2 07` (servers 2016 and 2018), which skipped every other server:
        // a Sorcerer on Ventus (1305, bytes `19 05`) never got a name. Any id
        // in the servers' 1000–2999 range is accepted now, and a candidate
        // only counts when the owner id sits wholly after the fixed field and
        // the whole name field is a name.
        let after_fixed = fixed_field_start + 4;
        // A zero there is no owner: the record a summon gets as it
        // despawns, all zeros. The scan below then ran on into whatever
        // followed, and found an "owner" in the next damage records: a
        // Cleric's Divine Aura went to entity 10210, named "M", and showed
        // as its own row (2026-10-04, Divine Auldor).
        if data.get(after_fixed).is_none_or(|&b| b == 0) {
            continue;
        }
        // The owner sits right there in every record seen: over 5,400 in 11
        // captures, the scan found none elsewhere that read as a record, and
        // that read found 56 more, all owners under 100 (a player was entity
        // 35 for a whole capture). It is read there first, any id; the scan
        // stays for anything else, with the 100 floor that keeps its loose
        // matches out.
        let direct = owner_after_fixed(data, after_fixed, summon_id);
        let scan_end = if direct.is_some() || summon_id < 100 {
            after_fixed
        } else {
            std::cmp::min(data.len().saturating_sub(2), after_fixed + 128)
        };
        let mut found = None;
        for server_idx in after_fixed + 1..scan_end {
            let server_id = u16::from_le_bytes([data[server_idx], data[server_idx + 1]]);
            if !(1000..=2999).contains(&server_id) {
                continue;
            }
            // The owner `ed 74` (14957) ends in a byte that alone reads as
            // an id too (`74`, 116); see `varint_ending_at`.
            let owner_id = varint_ending_at(data, server_idx, after_fixed, 100..=99_999);
            let Some(owner_id) = owner_id.filter(|&id| id != summon_id) else {
                continue;
            };
            let name_len_idx = server_idx + 2;
            let name_len = data[name_len_idx] as usize;
            let name_end = name_len_idx + 1 + name_len;
            if !NAME_FIELD_BYTES.contains(&name_len) || name_end > data.len() {
                continue;
            }
            if let Some(name) = exact_name(&data[name_len_idx + 1..name_end]) {
                found = Some(Ownership { summon_id, owner_id, server_id, name, field: name_len_idx + 1..name_end });
                break;
            }
        }
        let Some(record) = direct.or(found) else {
            continue;
        };
        search_offset = record.field.end;
        out.push(record);
    }
    out
}

/// Every spawn opcode (40/41/44/45 36) in `data` that
/// `StreamProcessor::scan_for_embedded_40_36` reads: (where, the opcode's
/// first byte, entity id).
/// The NPC code a `40/41 36` spawn names, and where its `00 (40|00) 02`
/// anchor sits: the three bytes before that anchor, within 60 bytes of
/// `start_offset` (just past the entity id).
fn spawn_mob_code(packet: &[u8], start_offset: usize) -> Option<(i32, usize)> {
    let max_scan = std::cmp::min(packet.len().saturating_sub(2), start_offset + 60);
    let mut scan_offset = start_offset;
    while scan_offset < max_scan {
        if packet[scan_offset] == 0x00
            && (packet[scan_offset + 1] == 0x40 || packet[scan_offset + 1] == 0x00)
            && packet[scan_offset + 2] == 0x02
        {
            if scan_offset < start_offset + 3 {
                return None;
            }
            let code = packet[scan_offset - 3] as i32 | (packet[scan_offset - 2] as i32) << 8 | (packet[scan_offset - 1] as i32) << 16;
            return Some((code, scan_offset));
        }
        scan_offset += 1;
    }
    None
}

fn embedded_spawns(data: &[u8]) -> Vec<(usize, u8, i32)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 5 < data.len() {
        // Spawn family shifted +1 in June 2026: mob/summon 0x40->0x41,
        // player 0x44->0x45. Accept both old and new leading bytes.
        if data[i + 1] == 0x36 && matches!(data[i], 0x40 | 0x41 | 0x44 | 0x45) {
            if i > 0 && data[i - 1] == 0x00 {
                i += 2;
                continue;
            }
            let target_info = read_varint(data, i + 2);
            if target_info.length > 0 && (100..=9_999_999).contains(&target_info.value) {
                out.push((i, data[i], target_info.value));
            }
            i += 2 + target_info.length.max(0) as usize;
        } else {
            i += 1;
        }
    }
    out
}

/// Where a spawn's mask sits relative to `offset` (just past its entity id),
/// in the u16 and u32 formats: the subtree byte that gates the inline name.
const MASK_U16_SUBTREE: usize = 2;
const MASK_U32_SUBTREE: usize = 4;

/// The inline name of a `40/41 36` spawn (its owner's or caster's), and the
/// name field's bytes. `offset` is just past the entity id.
///
/// The mask width changed from u16 to u32, which moves the subtree byte that
/// gates the inline name. Nothing else in this record is sensitive to it, so
/// rather than version-sniffing the stream, both positions are tried, the
/// current format first so a live stream never depends on the fallback.
///
/// Getting this wrong is not cosmetic. For a summon the inline name is the
/// *owner's* character name, and it is the fallback that attributes a pet's
/// damage to its player when no parent_key is present. A silently
/// mispositioned gate shows up as summons drifting back into their own rows.
fn spawn_name_at(packet: &[u8], offset: usize) -> Option<(String, std::ops::Range<usize>)> {
    let read_name_at = |sub_offset: usize| -> Option<(String, std::ops::Range<usize>)> {
        let gate = *packet.get(offset + sub_offset)?;
        if gate & 0x01 == 0 {
            return None;
        }
        let cursor = offset + sub_offset + 1;
        let name_len = *packet.get(cursor)? as usize;
        if !NAME_FIELD_BYTES.contains(&name_len) || cursor + 1 + name_len > packet.len() {
            return None;
        }
        // The whole field must be a name. This check is what makes trying
        // two positions safe: a wrong guess almost never decodes cleanly.
        let name = exact_name(&packet[cursor + 1..cursor + 1 + name_len])?;
        Some((name, cursor + 1..cursor + 1 + name_len))
    };
    read_name_at(MASK_U32_SUBTREE).or_else(|| read_name_at(MASK_U16_SUBTREE))
}

/// A skill going off (`02 38`): its caster and skill, `<caster varint> <1
/// byte> <skill u32>`, the layout Boss Callouts' decoder reads. The parser
/// learned a class only from damage, so a player whose name the meter had
/// missed (in view before it started) passed for a monster until they hit
/// something: about 1,000 casts a second of 580 such players reached Boss
/// Callouts through an Abyss Nahma fight (2026-12-14).
fn skill_use(packet: &[u8]) -> Option<(i32, i32)> {
    let at = read_varint(packet, 0).length;
    if at <= 0 {
        return None;
    }
    let at = at as usize;
    if packet.get(at..at + 2)? != [0x02, 0x38] {
        return None;
    }
    let caster = read_varint(packet, at + 2);
    if caster.length <= 0 || caster.value <= 0 {
        return None;
    }
    let skill_at = at + 2 + caster.length as usize + 1;
    let skill = i32::from_le_bytes(packet.get(skill_at..skill_at + 4)?.try_into().ok()?);
    Some((caster.value, skill))
}

/// A self record (`33 36`) or another player's record (`44 36`, `45 36`), as
/// `StreamProcessor::scan_masked_identity` reads it.
struct MaskedRecord {
    id: i32,
    /// The name field's bytes.
    field: std::ops::Range<usize>,
    /// `None` for a tutorial character's placeholder in your self record.
    name: Option<String>,
    /// Your server and class, in a self record.
    profile: Option<(u16, Option<JobClass>)>,
}

/// Every masked identity record in `data`:
/// `<opcode 2B> <entity_id varint> <mask1 u32 LE> <mask2 u8> [mask2 & 0x01] <len u8><utf8 name>`.
/// Your combat power, from the self record's end: two u64 (the first is the
/// character sheet's: 109,396 for Nullception on 2026-10-16, and 27,564 for
/// Nully) right before a count of 5 and the entries keyed 01 to 05 (a u16
/// each). What comes before them varies (a legion name, buffs), so they are
/// found by what follows. The second u64 is a little higher, or the same.
fn self_combat_power(rest: &[u8]) -> Option<i64> {
    let u64_at = |at: usize| rest.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    (0..rest.len().saturating_sub(32)).find_map(|p| {
        let tail = &rest[p + 16..p + 32];
        if tail[0] != 5 || (0..5).any(|k| tail[1 + 3 * k] != k as u8 + 1) {
            return None;
        }
        let (cp, other) = (u64_at(p)?, u64_at(p + 8)?);
        ((1..100_000_000).contains(&cp) && (1..100_000_000).contains(&other)).then_some(cp as i64)
    })
}

/// `<len> 56 36 <u64 combat power> <u64 highest combat power>`: yours, each
/// time the game works it out again: at login as it builds up (90,039, then
/// 96,147, then 111,741), and on every change (2026-11-28: a soulbind +28;
/// a line taken off -11 and the skill put on +100, 68 ms apart). The second
/// only goes up.
fn combat_power_update(packet: &[u8]) -> Option<i64> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != [0x56, 0x36] || packet.len() != at + 18 {
        return None;
    }
    let u64_at = |o: usize| u64::from_le_bytes(packet[o..o + 8].try_into().unwrap());
    let (cp, highest) = (u64_at(at + 2), u64_at(at + 10));
    ((1..100_000_000).contains(&cp) && highest >= cp && highest < 100_000_000).then_some(cp as i64)
}

/// `<len> 1d 56 <u32 gear score> <u32 highest gear score>`: yours, at login
/// and on each change (as combat power's `56 36`): +1 for each enhance from
/// +4 to +11 on 2026-11-28 (1,693 to 1,700, each a new highest); 1,656 of
/// 1,702 with a piece off.
fn gear_score_update(packet: &[u8]) -> Option<i32> {
    let len = read_varint(packet, 0);
    let at = usize::try_from(len.length).ok().filter(|&n| n > 0)?;
    if packet.get(at..at + 2)? != [0x1D, 0x56] || packet.len() != at + 10 {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes(packet[o..o + 4].try_into().unwrap());
    let (gs, highest) = (u32_at(at + 2), u32_at(at + 6));
    ((1..=100_000).contains(&gs) && (gs..=100_000).contains(&highest)).then_some(gs as i32)
}

fn masked_records(data: &[u8]) -> Vec<MaskedRecord> {
    let mut out = Vec::new();
    if data.len() < 9 {
        return out;
    }
    let mut i = 0;
    while i + 8 < data.len() {
        if data[i + 1] != 0x36 {
            i += 1;
            continue;
        }
        // 0x33 = self, 0x45/0x44 = another player (pre/post the June 2026 shift).
        let is_self = data[i] == 0x33;
        if !is_self && data[i] != 0x45 && data[i] != 0x44 {
            i += 1;
            continue;
        }
        let id = read_varint(data, i + 2);
        if id.length <= 0 || !(1..=9_999_999).contains(&id.value) {
            i += 1;
            continue;
        }
        // mask1 is 4 bytes; mask2 is the byte after it and gates the name.
        let mask2_idx = i + 2 + id.length as usize + 4;
        if mask2_idx + 1 >= data.len() || data[mask2_idx] & 0x01 == 0 {
            i += 1;
            continue;
        }
        let name_len = data[mask2_idx + 1] as usize;
        if !NAME_FIELD_BYTES.contains(&name_len) || mask2_idx + 2 + name_len > data.len() {
            i += 1;
            continue;
        }
        let field = mask2_idx + 2..mask2_idx + 2 + name_len;
        let Ok(raw) = std::str::from_utf8(&data[field.clone()]) else {
            i += 1;
            continue;
        };
        // A new character plays the tutorial before it has a name; until
        // then the game calls it `$` plus random letters and digits (seen:
        // `$Kc03nyeQHr4`, entity 3877, on 2026-10-01). It is still you, so
        // bind the entity, but with no name: a placeholder would be noise,
        // and keeping the previous character's name would be wrong.
        if is_self && is_placeholder_name(raw) {
            i = field.end;
            out.push(MaskedRecord { id: id.value, field, name: None, profile: None });
            continue;
        }
        // The whole field must be one clean name; otherwise we landed
        // mid-record rather than on a real name string.
        let Some(sanitized) = exact_name(&data[field.clone()]) else {
            i += 1;
            continue;
        };
        // A self record without your server and class after the name is
        // not one. The last `33 36` of a `1d 37` record ending `33 36 33 36`
        // read with the next record's bytes as entity 16 and a two-letter
        // name (2026-10-05 17:42:14), and the meter took that for you.
        // Entity ids under 100 are real players, so the id cannot tell.
        let profile = if is_self {
            let Some(profile) = self_profile(data, field.end) else {
                i += 1;
                continue;
            };
            Some(profile)
        } else {
            None
        };
        i = field.end;
        out.push(MaskedRecord { id: id.value, field, name: Some(sanitized), profile });
    }
    out
}

/// A named player spawn's (`44 36`, `45 36`) id, name and name field, as
/// `StreamProcessor::parse_player_spawn_name` reads them. Uses the same
/// mask-gated layout as `masked_records`
/// (`<id varint> <mask1 u32> <mask2 u8> [mask2 & 0x01] <len><utf8>`) rather
/// than hunting for the literal `0x07` that older builds happened to put in
/// the `mask2` slot.
fn player_spawn_at(data: &[u8], offset_after_opcode: usize) -> Option<(i32, String, std::ops::Range<usize>)> {
    let actor_info = read_varint(data, offset_after_opcode);
    // Raid/invasion player ids run well past 99,999, so accept the full entity-id
    // range (matching the embedded-scan gate) or those spawns are silently dropped.
    if actor_info.length <= 0 || !(1..=9_999_999).contains(&actor_info.value) {
        return None;
    }
    let actor_id = actor_info.value;
    let mask2_idx = offset_after_opcode + actor_info.length as usize + 4;
    if mask2_idx + 1 >= data.len() || data[mask2_idx] & 0x01 == 0 {
        return None;
    }
    let name_len = data[mask2_idx + 1] as usize;
    if !NAME_FIELD_BYTES.contains(&name_len) || mask2_idx + 2 + name_len > data.len() {
        return None;
    }
    let field = mask2_idx + 2..mask2_idx + 2 + name_len;
    let name = exact_name(&data[field.clone()])?;
    Some((actor_id, name, field))
}

/// A party roster as `StreamProcessor::scan_party_roster` reads it.
struct Roster {
    party_key: u32,
    /// The party leader's `dbid` (0 when the header has none).
    leader_dbid: u64,
    members: Vec<(String, crate::combat::data_storage::PartyMember)>,
    complete: bool,
    dungeon_id: i32,
    /// Each member's name field, in member order.
    name_fields: Vec<std::ops::Range<usize>>,
}

/// Every party roster in `data`.
fn rosters(data: &[u8]) -> Vec<Roster> {
    let mut out = Vec::new();
    if data.len() < 32 {
        return out;
    }
    let mut i = 0;
    while i + 24 < data.len() {
        if data[i] != 0x02 || data[i + 1] != 0x97 {
            i += 1;
            continue;
        }
        match parse_party_roster_at(data, i + 2) {
            Some(roster) => {
                out.push(roster);
                i += 2;
            }
            None => i += 1,
        }
    }
    out
}

/// Where `parse_actor_name_binding_rules` reads a name: `07 <len> <name>` up to
/// 64 bytes after an anchor `36 <actor varint>`. (actor, name start, length)
fn actor_name_fields(packet: &[u8]) -> Vec<(i32, usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut last_anchor: Option<(i32, usize, usize)> = None; // (actor_id, start, end)

    while i < packet.len() {
        if packet[i] == 0x36 {
            // Skip spawn opcodes (40/41 36 mob, 44/45 36 player) — the
            // 0x36 family shifted +1 in June 2026.
            if i > 0 && matches!(packet[i - 1], 0x40 | 0x41 | 0x44 | 0x45) {
                i += 1;
                continue;
            }
            if i + 1 >= packet.len() {
                i += 1;
                continue;
            }
            let actor_info = read_varint(packet, i + 1);
            last_anchor = if actor_info.length > 0 && actor_info.value >= 100 {
                Some((actor_info.value, i, i + 1 + actor_info.length as usize))
            } else {
                None
            };
            i += 1;
            continue;
        }

        if packet[i] == 0x07
            && let Some((name_start, name_length)) = read_utf8_name(packet, i)
            && let Some((actor_id, _, end_idx)) = last_anchor
        {
            let distance = i as isize - end_idx as isize;
            if (0..=64).contains(&distance) {
                out.push((actor_id, name_start, name_length));
            }
        }
        i += 1;
    }
    out
}

fn read_utf8_name(packet: &[u8], anchor_index: usize) -> Option<(usize, usize)> {
    let length_index = anchor_index + 1;
    if length_index >= packet.len() {
        return None;
    }
    let name_length = packet[length_index] as usize;
    if !(1..=36).contains(&name_length) {
        return None;
    }
    let name_start = length_index + 1;
    let name_end = name_start + name_length;
    if name_end > packet.len() {
        return None;
    }
    let name_bytes = &packet[name_start..name_end];
    let name = std::str::from_utf8(name_bytes).ok()?;
    let sanitized = sanitize_nickname(name)?;
    if sanitized.is_empty() {
        return None;
    }
    Some((name_start, name_length))
}

/// Where `parse_loot_attribution_actor_name` reads a name:
/// `<actor varint> <F0..FF> <03|A3> <len> <name>`. (actor, name, whole field)
fn loot_actor_fields(packet: &[u8]) -> Vec<(i32, String, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let mut idx = 0;

    while idx + 2 < packet.len() {
        let marker = packet[idx] as u32;
        let marker_next = packet[idx + 1] as u32;
        let is_marker = (0xF0..=0xFF).contains(&marker) && (marker_next == 0x03 || marker_next == 0xA3);

        if is_marker {
            // Scan backward for actor ID
            let mut actor_info: Option<VarIntResult> = None;
            let min_offset = idx.saturating_sub(8);
            for actor_offset in min_offset..idx {
                if !can_read_varint(packet, actor_offset) {
                    continue;
                }
                let candidate = read_varint(packet, actor_offset);
                if candidate.length <= 0 || actor_offset + candidate.length as usize != idx {
                    continue;
                }
                if !(100..=99999).contains(&candidate.value) {
                    continue;
                }
                actor_info = Some(candidate);
                break;
            }

            let actor_info = match actor_info {
                Some(a) => a,
                None => { idx += 1; continue; }
            };

            let length_idx = idx + 2;
            if length_idx >= packet.len() {
                idx += 1;
                continue;
            }
            let name_length = packet[length_idx] as usize;
            if !(1..=36).contains(&name_length) {
                idx += 1;
                continue;
            }
            let name_start = length_idx + 1;
            let name_end = name_start + name_length;
            if name_end > packet.len() {
                idx += 1;
                continue;
            }
            let name = match std::str::from_utf8(&packet[name_start..name_end]) {
                Ok(s) => s,
                Err(_) => { idx = name_end; continue; }
            };
            let sanitized = match sanitize_nickname(name) {
                Some(s) => s,
                None => { idx = name_end; continue; }
            };
            out.push((actor_info.value, sanitized, name_start..name_end));
            idx = name_end;
            continue;
        }
        idx += 1;
    }
    out
}

/// Where `parsing_nickname` reads a name, by its three patterns. (id, name,
/// the name's bytes)
fn nickname_fields(packet: &[u8]) -> Vec<(i32, String, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let mut search_offset = 0;

    while search_offset + 2 < packet.len() {
        // PATTERN A: E2/E0 07 anchor
        if (packet[search_offset] == 0xE2 || packet[search_offset] == 0xE0)
            && packet[search_offset + 1] == 0x07
        {
            let len_idx = search_offset + 2;
            if len_idx < packet.len() {
                let name_len = packet[len_idx] as usize;
                if (2..=36).contains(&name_len) && len_idx + 1 + name_len <= packet.len() {
                    let np = &packet[len_idx + 1..len_idx + 1 + name_len];
                    if let Ok(possible_name) = std::str::from_utf8(np) {
                        if !possible_name.is_empty() && possible_name.chars().next().unwrap().is_alphanumeric() {
                            if let Some((sanitized, range)) = sanitized_at(packet, len_idx + 1, name_len) {
                                if sanitized.len() >= 2
                                    && let Some(id) = varint_ending_at(packet, search_offset, 0, 100..=9_999_999)
                                {
                                    out.push((id, sanitized, range));
                                    search_offset = len_idx + 1 + name_len;
                                    // Skip guild name
                                    search_offset = skip_guild_name(packet, search_offset);
                                }
                            }
                        }
                    }
                }
            }
        }

        // PATTERN B: 0F 1D 37 block anchor
        if search_offset + 2 < packet.len()
            && packet[search_offset] == 0x0F
            && packet[search_offset + 1] == 0x1D
            && packet[search_offset + 2] == 0x37
        {
            let id_offset = search_offset + 3;
            if can_read_varint(packet, id_offset) {
                let block_actor = read_varint(packet, id_offset);
                if (100..=9_999_999).contains(&block_actor.value) {
                    let mut block_scan = id_offset + block_actor.length as usize;
                    let block_end = std::cmp::min(packet.len(), block_scan + 500);

                    while block_scan + 3 < block_end {
                        // Stop at terminator. The leading byte changed
                        // 0x06 -> 0x0E in the June 2026 update; accept both.
                        if (packet[block_scan] == 0x06 || packet[block_scan] == 0x0E) && packet[block_scan + 1] == 0x00 && packet[block_scan + 2] == 0x36 {
                            break;
                        }
                        // Name must be preceded by 00 00
                        if packet[block_scan] == 0x00 && packet[block_scan + 1] == 0x00 {
                            let len_idx = block_scan + 2;
                            if len_idx < packet.len() {
                                let name_len = packet[len_idx] as usize;
                                if (2..=36).contains(&name_len) && len_idx + 1 + name_len <= packet.len() {
                                    let np = &packet[len_idx + 1..len_idx + 1 + name_len];
                                    if let Ok(possible_name) = std::str::from_utf8(np) {
                                        if !possible_name.is_empty() && possible_name.chars().next().unwrap().is_alphanumeric() {
                                            if let Some((sanitized, range)) = sanitized_at(packet, len_idx + 1, name_len) {
                                                if sanitized.len() >= 2 {
                                                    out.push((block_actor.value, sanitized, range));
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        block_scan += 1;
                    }
                }
            }
        }

        // PATTERN D: Terminator anchor (04/00 4C)
        if search_offset + 1 < packet.len() {
            let b0 = packet[search_offset] as u32;
            let b1 = packet[search_offset + 1] as u32;

            if (b0 == 0x04 || b0 == 0x00) && b1 == 0x4C {
                let id_idx = search_offset + 2;
                if can_read_varint(packet, id_idx) {
                    let player_info = read_varint(packet, id_idx);
                    if player_info.length > 0 && (100..=9_999_999).contains(&player_info.value) {
                        let stop_at = std::cmp::min(packet.len().saturating_sub(2), id_idx + 128);
                        let mut scan_idx = id_idx + player_info.length as usize;

                        while scan_idx < stop_at {
                            // Terminator: leading byte changed 0x06 -> 0x0E
                            // in the June 2026 update; accept both.
                            if (packet[scan_idx] == 0x06 || packet[scan_idx] == 0x0E)
                                && packet[scan_idx + 1] == 0x00
                                && packet[scan_idx + 2] == 0x36
                            {
                                // Look backwards for name
                                for test_len in 2..=36usize {
                                    if scan_idx < test_len + 1 + id_idx {
                                        continue;
                                    }
                                    let len_byte_idx = scan_idx - test_len - 1;
                                    if len_byte_idx <= id_idx {
                                        continue;
                                    }
                                    let possible_len = packet[len_byte_idx] as usize;
                                    if possible_len == test_len {
                                        let np = &packet[len_byte_idx + 1..len_byte_idx + 1 + test_len];
                                        if let Ok(possible_name) = std::str::from_utf8(np) {
                                            if !possible_name.is_empty() && possible_name.chars().next().unwrap().is_alphanumeric() {
                                                if let Some(found) = sanitized_at(packet, len_byte_idx + 1, test_len) {
                                                    if found.0.len() >= 2 {
                                                        // Try to find earlier name (player name vs guild)
                                                        let before_name = find_name_before(
                                                            packet, len_byte_idx,
                                                            id_idx + player_info.length as usize,
                                                        );
                                                        let (final_name, range) = before_name.unwrap_or(found);
                                                        out.push((player_info.value, final_name, range));
                                                        search_offset = scan_idx;
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                break;
                            }
                            scan_idx += 1;
                        }
                    }
                }
            }
        }

        search_offset += 1;
    }
    out
}

fn find_name_before(packet: &[u8], before_idx: usize, min_idx: usize) -> Option<(String, std::ops::Range<usize>)> {
    for test_len in 2..=36usize {
        for gap in 0..=1usize {
            if before_idx < gap + test_len + 1 {
                continue;
            }
            let name_len_idx = before_idx - gap - test_len - 1;
            if name_len_idx < min_idx {
                continue;
            }
            let possible_len = packet[name_len_idx] as usize;
            if possible_len != test_len {
                continue;
            }
            let np = &packet[name_len_idx + 1..name_len_idx + 1 + test_len];
            if let Ok(possible_name) = std::str::from_utf8(np) {
                if possible_name.is_empty() || !possible_name.chars().next().unwrap().is_alphanumeric() {
                    continue;
                }
                if let Some(found) = sanitized_at(packet, name_len_idx + 1, test_len) {
                    if found.0.len() >= 2 {
                        return Some(found);
                    }
                }
            }
        }
    }
    None
}

fn skip_guild_name(packet: &[u8], start_index: usize) -> usize {
    if start_index >= packet.len() {
        return start_index;
    }
    let mut offset = start_index;
    if packet[offset] == 0x00 {
        offset += 1;
        if offset >= packet.len() {
            return offset;
        }
    }
    let length = packet[offset] as usize;
    if !(1..=36).contains(&length) {
        return offset;
    }
    let name_start = offset + 1;
    let name_end = name_start + length;
    if name_end > packet.len() {
        return offset;
    }
    if std::str::from_utf8(&packet[name_start..name_end]).is_err() {
        return offset;
    }
    name_end
}

/// The name `sanitize_nickname` reads from `packet[start..start + len]`, and
/// where its bytes sit: the field's first run of letters and digits.
fn sanitized_at(packet: &[u8], start: usize, len: usize) -> Option<(String, std::ops::Range<usize>)> {
    let field = std::str::from_utf8(packet.get(start..start.checked_add(len)?)?).ok()?;
    let name = sanitize_nickname(field)?;
    let head = field.split('\0').next().unwrap_or("");
    let at = start + head.len() - head.trim_start().len();
    let end = at + name.len();
    (packet.get(at..end)? == name.as_bytes()).then_some((name, at..end))
}

/// A place where a packet holds a character name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameField {
    pub range: std::ops::Range<usize>,
}

/// Where one framed packet holds character names, as a replay reads that
/// packet: the readers `parse_perfect_packet` runs on it, and the record scans
/// over it (`scan_records`). Sorted by where they start; two readers that find
/// the same field give it once. Found whether or not the parser would take the
/// name (it may already know the entity): a name is a name either way.
///
/// The Evidence Slice blinds names here, at any length. That is the only way
/// to find a one-letter name, which the game allows: searched for, its one
/// byte turns up all through the packets.
pub fn name_fields(packet: &[u8]) -> Vec<NameField> {
    let mut out = Vec::new();
    let mut push = |range: std::ops::Range<usize>| out.push(NameField { range });
    // At the front: `parse_summon_ownership_packet` and `parse_summon_packet`.
    let length = read_varint(packet, 0);
    if length.length >= 0 {
        let offset = length.length as usize;
        if offset + 1 < packet.len() && packet[offset + 1] == 0x36 {
            if matches!(packet[offset], 0x44 | 0x45) {
                if let Some((_, _, range)) = player_spawn_at(packet, offset + 2) {
                    push(range);
                }
            } else if matches!(packet[offset], 0x40 | 0x41)
                && let Some(range) = spawn_owner(packet, offset + 2)
            {
                push(range);
            }
        }
    }
    if let Some((_, _, Some((start, len)))) = ownership_at_front(packet)
        && let Some((_, range)) = sanitized_at(packet, start, len)
    {
        push(range);
    }
    for (_, start, len) in actor_name_fields(packet) {
        if let Some((_, range)) = sanitized_at(packet, start, len) {
            push(range);
        }
    }
    for (_, _, range) in loot_actor_fields(packet) {
        if let Some((_, range)) = sanitized_at(packet, range.start, range.len()) {
            push(range);
        }
    }
    for (_, _, range) in nickname_fields(packet) {
        push(range);
    }
    scanned_name_fields(packet, &mut out);
    out.sort_by_key(|f| (f.range.start, f.range.end));
    out.dedup_by(|a, b| a.range == b.range);
    out
}

/// The name a `40/41 36` spawn carries, as `parse_summon_spawn_at` reads it.
fn spawn_owner(packet: &[u8], offset_after_opcode: usize) -> Option<std::ops::Range<usize>> {
    let id = read_varint(packet, offset_after_opcode);
    if id.length < 0 {
        return None;
    }
    let offset = offset_after_opcode + id.length as usize;
    if offset + 2 >= packet.len() {
        return None;
    }
    spawn_name_at(packet, offset).map(|(_, range)| range)
}

/// The records the scans read anywhere in a packet (see `scan_records`). The
/// character-select list (`scan_char_list_self`) is left out: it names only
/// the character the meter was told to look for.
fn scanned_name_fields(data: &[u8], out: &mut Vec<NameField>) {
    for record in ownership_records(data) {
        out.push(NameField { range: record.field });
    }
    for (i, opcode, _) in embedded_spawns(data) {
        if opcode == 0x44 || opcode == 0x45 {
            if let Some((_, _, range)) = player_spawn_at(data, i + 2) {
                out.push(NameField { range });
            }
        } else if let Some(range) = spawn_owner(data, i + 2) {
            // Read whether or not the parser already knows the id as a mob.
            out.push(NameField { range });
        }
    }
    for record in masked_records(data) {
        if record.name.is_some() {
            out.push(NameField { range: record.field });
        }
    }
    for roster in rosters(data) {
        for range in roster.name_fields {
            out.push(NameField { range });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combat::data_storage::SkillCombatData;
    use crate::combat::stagger::{End, Outcome, StaggerWindow};

    /// `02 38`: caster 3359 (`9f 1a`), a byte, then the skill. A Gladiator's
    /// skill classes the caster before the plugin decoders see the frame; a
    /// monster's skill (no class) or Predation (every class's) doesn't.
    #[test]
    fn a_skill_going_off_names_the_casters_class() {
        let frame = |skill: u32| {
            let mut f = vec![0x00, 0x02, 0x38, 0x9f, 0x1a, 0x01];
            f.extend(skill.to_le_bytes());
            f[0] = f.len() as u8 + 3; // a frame's length counts 3 more
            f
        };
        assert_eq!(skill_use(&frame(11_010_000)), Some((3359, 11_010_000)));
        assert_eq!(skill_use(&[0x05, 0x01, 0x38, 0x9f, 0x1a]), None);
        // A whole cast (the tail after the skill) is kept with every field.
        {
            let storage = Arc::new(DataStorage::new());
            let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
            let mut f = frame(11_010_000);
            f.extend([0x07, 0x00, 0x9f, 0x1a, 0xe0, 0x3e, 0xaa, 0x43, 0x90, 0x4e, 0x01, 0x00]);
            f[0] = f.len() as u8 + 3;
            p.set_override_timestamp(Some(1_000));
            p.consume_stream(&f);
            let kept = storage.recent_casts();
            assert_eq!(kept.len(), 1);
            assert_eq!(kept[0].0, 1_000);
            assert_eq!((kept[0].1.caster, kept[0].1.skill, kept[0].1.seq, kept[0].1.speed), (3359, 11_010_000, 7, 10_000));
            // The class still comes from the cast.
            assert!(!storage.is_monster(3359));
        }
        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        storage.append_mob_hp(3359, 40_000);
        p.consume_stream(&frame(2_400_100));
        p.consume_stream(&frame(11_340_028));
        assert!(storage.is_monster(3359));
        p.consume_stream(&frame(11_010_000));
        assert!(!storage.is_monster(3359));
    }

    /// Ready marks (2026-12-12): another member's by their dbid, your own.
    #[test]
    fn ready_marks_are_read_and_nothing_else_is() {
        let dbid: u64 = (1318u64 << 48) | 0x0004_40DD;
        let mut member = vec![0x0F, 0x16, 0x97];
        member.extend_from_slice(&dbid.to_le_bytes());
        member.push(0x01);
        assert_eq!(ready_mark(&member), Some(ReadyMark::Member(dbid, true)));
        *member.last_mut().unwrap() = 0x00;
        assert_eq!(ready_mark(&member), Some(ReadyMark::Member(dbid, false)));
        *member.last_mut().unwrap() = 0x02;
        assert_eq!(ready_mark(&member), None, "only 0 and 1");
        assert_eq!(ready_mark(&[0x09, 0x15, 0x97, 0x00, 0x00, 0x01]), Some(ReadyMark::Own(true)));
        assert_eq!(ready_mark(&[0x09, 0x15, 0x97, 0x00, 0x00, 0x00]), Some(ReadyMark::Own(false)));
        assert_eq!(ready_mark(&[0x09, 0x15, 0x97, 0x00, 0x00, 0x00, 0x00]), None, "its length exactly");
        let mut stray = vec![0x0F, 0x16, 0x97];
        stray.extend_from_slice(&5u64.to_le_bytes());
        stray.push(0x01);
        assert_eq!(ready_mark(&stray), None, "no server id in the dbid");
    }

    /// The roster's mask byte says who is Ready (0x0e) and who not (0x0c),
    /// and its header who leads.
    #[test]
    fn roster_reads_each_members_ready_mark_and_the_leader() {
        let roster = [
            "02 97 a5 f9 08 00 0b 38 35 30 4b 20 e8 bf 9e e5 88 b7 05 63 28 09 00 00 03 85 4b 01 00 00 00 f6 03 1f 02 00 05",
            "0c 01 85 4b 01 00 00 00 f6 03 0f e4 b9 9d e5 b7 9e e4 be 9d e7 84 b6 e5 9c a8 06 00 00 00 32 00 00 00 07 17 00 00 f6 03 f6 03 04 38 39 0d 00 00 00 00 00 00 01 01",
            "00 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00",
            "00 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00",
            "00 04 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00",
            "0e 05 62 64 01 00 00 00 f6 03 02 4d 37 0e 00 00 00 32 00 00 00 5e 16 00 00 f6 03 f6 03 04 6a 03 0d 00 00 00 00 00 00 01 01",
            "02 0e 00 36",
        ]
        .join(" ");
        let data: Vec<u8> = roster.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        let Roster { members, leader_dbid, .. } = parse_party_roster_at(&data, 2).expect("a roster");
        let ready: Vec<(u8, bool)> = members.iter().map(|(_, m)| (m.slot, m.ready)).collect();
        assert_eq!(ready, vec![(1, false), (5, true)]);
        assert_eq!(leader_dbid, members[0].1.dbid, "slot 1 leads");
    }

    /// A roster with slots 1 and 5 filled and 2-4 vacant (bytes from a
    /// 2026-08-15 capture, rearranged). The walk used to stop at slot 2.
    #[test]
    fn roster_reads_members_past_vacant_slots() {
        let roster = [
            "02 97 a5 f9 08 00 0b 38 35 30 4b 20 e8 bf 9e e5 88 b7 05 63 28 09 00 00 03 85 4b 01 00 00 00 f6 03 1f 02 00 05",
            "0c 01 85 4b 01 00 00 00 f6 03 0f e4 b9 9d e5 b7 9e e4 be 9d e7 84 b6 e5 9c a8 06 00 00 00 32 00 00 00 07 17 00 00 f6 03 f6 03 04 38 39 0d 00 00 00 00 00 00 01 01",
            "00 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00",
            "00 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00",
            "00 04 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00",
            "0e 05 62 64 01 00 00 00 f6 03 02 4d 37 0e 00 00 00 32 00 00 00 5e 16 00 00 f6 03 f6 03 04 6a 03 0d 00 00 00 00 00 00 01 01",
            "02 0e 00 36",
        ]
        .join(" ");
        let data: Vec<u8> = roster.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        let Roster { members, complete, .. } = parse_party_roster_at(&data, 2).expect("a roster");
        let slots: Vec<(String, u8)> = members.iter().map(|(n, m)| (n.clone(), m.slot)).collect();
        assert_eq!(slots, vec![("九州依然在".to_string(), 1), ("M7".to_string(), 5)]);
        assert!(complete);

        // Members in slots 1-2 and the rest vacant: complete, as before.
        let roster = ["02 97 a5 f9 08 00 0b 38 35 30 4b 20 e8 bf 9e e5 88 b7 05 63 28 09 00 00 03 85 4b 01 00 00 00 f6 03 1f 02 00 05", "0c 01 85 4b 01 00 00 00 f6 03 0f e4 b9 9d e5 b7 9e e4 be 9d e7 84 b6 e5 9c a8 06 00 00 00 32 00 00 00 07 17 00 00 f6 03 f6 03 04 38 39 0d 00 00 00 00 00 00 01 01", "0e 02 62 64 01 00 00 00 f6 03 02 4d 37 0e 00 00 00 32 00 00 00 5e 16 00 00 f6 03 f6 03 04 6a 03 0d 00 00 00 00 00 00 01 01", "00 03 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00", "00 04 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00", "00 05 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00"].join(" ");
        let data: Vec<u8> = roster.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect();
        let Roster { members, complete, .. } = parse_party_roster_at(&data, 2).expect("a roster");
        assert_eq!(members.len(), 2);
        assert!(complete, "vacant slots after the last member end the roster");
    }

    /// A member on another world than their own: Aylinn (slot 4) is of 2308
    /// but on 2302 (2026-10-17 19:45). The walk stopped at her, losing her
    /// and RoyBatty, and the meter kept three of five.
    #[test]
    fn roster_reads_a_member_on_another_world() {
        let hex = "029771931a001d416c6c20626f7373657320616c742072756e204c46206368616e74657205cc2709000003f0b3030000000009ff0202051e01f0b303000000000906416c66697261200000002d000000db0500000009cd1004be1201000000000000300000000000000001051e02e9b70200000002090553656c75650c0000002d000000f30600000209cd1004f85201000000000000790000000000000001051e03e212040000000009064e79786572611c0000002d000000cc0500000009cd1004210001000000000000250000000000000001051e04efd10200000004090641796c696e6e1c0000002d0000001d08000007fe08cd1004e85201000000000000750000000000000001051e05b28602000000240508526f794261747479210000002d000000990600002405cd1003234301000000000000b20000000000000001050009";
        let data: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        let Roster { members, complete, .. } = parse_party_roster_at(&data, 2).expect("a roster");
        let got: Vec<(String, i64, u16)> = members.iter().map(|(n, m)| (n.clone(), m.combat_power, m.server_id)).collect();
        assert_eq!(
            got,
            vec![
                ("Alfira".to_string(), 70334, 2304),
                ("Selue".to_string(), 86776, 2306),
                ("Nyxera".to_string(), 65569, 2304),
                ("Aylinn".to_string(), 86760, 2308),
                ("RoyBatty".to_string(), 82723, 1316),
            ]
        );
        assert!(complete);
    }

    /// The same member on a world whose low byte is small: Aylinn's record
    /// with her party on 2313 (`09 09`) instead of 2302. The byte before the
    /// world (`07`) and its low byte read as world 2311, so the search took the
    /// spot one byte early and read her combat power shifted by a byte: her
    /// 86 760 as 22 210 564 (86 760 × 256 + the tag byte). Ardilcan of Beritra
    /// showed 23 371 012 for his 91 293 this way (2026-10-23).
    #[test]
    fn roster_reads_a_visitors_combat_power_on_any_world() {
        let hex = "029771931a001d416c6c20626f7373657320616c742072756e204c46206368616e74657205cc2709000003f0b3030000000009ff0202051e01f0b303000000000906416c66697261200000002d000000db0500000009cd1004be1201000000000000300000000000000001051e02e9b70200000002090553656c75650c0000002d000000f30600000209cd1004f85201000000000000790000000000000001051e03e212040000000009064e79786572611c0000002d000000cc0500000009cd1004210001000000000000250000000000000001051e04efd10200000004090641796c696e6e1c0000002d0000001d080000070909cd1004e85201000000000000750000000000000001051e05b28602000000240508526f794261747479210000002d000000990600002405cd1003234301000000000000b20000000000000001050009";
        let data: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        let Roster { members, .. } = parse_party_roster_at(&data, 2).expect("a roster");
        let got: Vec<(String, i64)> = members.iter().map(|(n, m)| (n.clone(), m.combat_power)).collect();
        assert_eq!(got[3], ("Aylinn".to_string(), 86760));
        assert_eq!(got[4], ("RoyBatty".to_string(), 82723));
    }

    /// A Spiritmaster's spirits send `04 38` records to their owner on each
    /// landed attack (2026-10-05 15:37). The Wind Spirit's (16990003) restores
    /// 1.5 % HP: 103 of 6871. The Water Spirit's (16990002) restores 20 MP
    /// (SkillEffect MpHeal 20), same layout; the game files it under 100011,
    /// so it showed as "Fire Spirit: Basic Attack" healing. A self-cast MP
    /// restore (15760007, 30 MP, 15:17:41) went in as a self-heal.
    #[test]
    fn mp_restores_are_not_healing() {
        let (storage, mut p) = processor();
        let mut hit = crate::entity::damage_packet::ParsedDamagePacket::new();
        hit.set_timestamp(1_000);
        hit.set_target_id(16720);
        hit.set_actor_id(10137);
        hit.set_skill_code(16040000);
        hit.set_type(2);
        hit.set_damage(500);
        storage.append_damage(hit.clone());
        hit.set_actor_id(2787);
        storage.append_damage(hit);
        storage.register_confirmed_summon_by_id(61001, 10137);
        storage.register_confirmed_summon_by_id(49482, 10137);

        assert!(feed(&mut p, "994f0400c9dc03333f03010602f7af446501000000ac52670100"));
        assert!(feed(&mut p, "994f0400ca8203323f0301060293af446501000000ac52140100"));
        assert!(feed(&mut p, "e3150400e315877af0005302c7dcef5d01000000865d1e0100"));

        // This meter does not yet record a spirit's HP restore on its owner
        // (the Wind Spirit's 103), so no heal is left at all: the self-cast
        // 30 MP is gone, and nothing went in as damage either.
        let heals = storage.get_heal_snapshot();
        let healed: Vec<_> = heals.iter().flat_map(|(a, s)| s.iter().map(move |(k, v)| (*a, k.0, v.total_heal))).collect();
        assert_eq!(healed, vec![]);
        let snapshot = storage.get_combat_snapshot();
        assert!(!snapshot.contains_key(&10137) && !snapshot.contains_key(&2787));
    }

    /// A heal tick from a capture (2026-10-05 17:31:46): target 5041, heal,
    /// actor 5041, effect 190000131, 7351. The effect is abnormal 19000013,
    /// Restore HP, which no skill owns: a full heal (5041's max HP was 6683
    /// and went to full). Its code, 1900001, is no skill but has a name.
    #[test]
    fn a_heal_from_no_skill_has_a_name() {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data");
        let skills = Arc::new(SkillLookup::new());
        let npcs = Arc::new(NpcLookup::new());
        crate::i18n::lookup::load_language(&skills, &npcs, &data, "en");
        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), skills.clone(), npcs);
        p.set_override_timestamp(Some(1_000));
        p.parse_dot_packet(&hex("130538b12701b127b601032c530bb739"));
        let heal = &storage.get_heal_snapshot()[&5041][&(1_900_001, false)];
        assert_eq!((heal.total_heal, heal.tick_count), (7351, 1));
        assert_eq!(skills.lookup_skill_name(1_900_001), "Restore HP");
        for lang in ["de", "es", "fr", "ja", "ko", "pt", "ru"] {
            let skills = SkillLookup::new();
            crate::i18n::lookup::load_language(&skills, &NpcLookup::new(), &data, lang);
            assert!(!skills.lookup_skill_name(1_900_001).is_empty(), "{lang}");
        }
    }

    /// A damage tick from a capture (2026-10-05 16:35:12): target 5377 (a
    /// player), actor 26813 (never seen spawning), effect 120001211, 51. The
    /// effect is abnormal 12000121, a Burn many monster skills share and no
    /// skill owns. Its code, 1200012, is no skill but has a name.
    #[test]
    fn a_damage_tick_from_no_skill_has_a_name() {
        let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/data");
        let skills = Arc::new(SkillLookup::new());
        let npcs = Arc::new(NpcLookup::new());
        crate::i18n::lookup::load_language(&skills, &npcs, &data, "en");
        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), skills.clone(), npcs);
        p.set_dot_skill_ids(HashSet::from([1_200_012]));
        p.set_override_timestamp(Some(1_000));
        p.parse_dot_packet(&hex("170538812a0abdd1019002bb1227073332931200"));
        let tick = &storage.get_combat_snapshot()[&5377].actors[&26813].skills[&(1_200_012, true)];
        assert_eq!((tick.total_damage, tick.hit_count), (51, 1));
        assert_eq!(skills.lookup_skill_name(1_200_012), "Burn");
        // Poison, Bleed and Burn, magic, physical and the rest.
        for code in [1_200_010, 1_200_011, 1_200_014, 1_200_015, 1_200_016, 1_200_018] {
            assert!(["Poison", "Bleed", "Burn"].contains(&skills.lookup_skill_name(code).as_str()), "{code}");
        }
        for lang in ["de", "es", "fr", "ja", "ko", "pt", "ru"] {
            let skills = SkillLookup::new();
            crate::i18n::lookup::load_language(&skills, &NpcLookup::new(), &data, lang);
            assert!(!skills.lookup_skill_name(1_200_015).is_empty(), "{lang}");
        }
    }

    /// Damage records from a live capture (2026-10-04, target 30001, actor
    /// 1395), each checked against the game's own Damage Analyzer record of
    /// the same fight: switch bit 0x20 marks a hit with additional hits.
    #[test]
    fn additional_hits_are_read_from_the_record_tail() {
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let parse = |record: &str| {
            let storage = Arc::new(DataStorage::new());
            let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
            p.set_override_timestamp(Some(1_000));
            let mut packet = vec![0x00, 0x04, 0x38];
            packet.extend(hex(record));
            packet[0] = packet.len() as u8;
            assert!(p.parsing_damage(&packet, false, false), "{record}");
            let combat = storage.get_combat_snapshot();
            let target = combat.values().next().unwrap();
            let skill = target.actors.values().next().unwrap().skills.values().next().unwrap().clone();
            (skill.total_damage, skill.hit_count, skill.multi_hit_count, skill.multi_hit_hits, skill.multi_hit_damage)
        };
        // Layout 6, switch 0x36: 1700 with two additional hits of 24.
        assert_eq!(parse("b1ea013600f30a40c0f4007a038000010b199b5f01000000ac52a40d021818"), (1700, 1, 1, 2, 48));
        // Layout 4, switch 0x34: the layout-4 field, then one additional hit of 89.
        assert_eq!(parse("b1ea013400f30ae0b7f800cd028bd3276101000000ac52d330010159"), (6227, 1, 1, 1, 89));
        // A spirit's layout-4 records (Summon: Wind Spirit, a Wind Spirit basic
        // attack): no layout-4 field, the additional hits right after the value.
        assert_eq!(parse("fe9e0224009e9b01c3f8f5000302792b156002000000ac52e10301060200"), (481, 1, 1, 1, 6));
        assert_eq!(parse("fe9e0224009e9b01c18601001702a7a2980001000000ac52e401030303030100"), (228, 1, 1, 3, 9));
        assert_eq!(parse("fe9e0204009e9b01c3f8f5000302792b156003000000ac52b7030300"), (439, 1, 0, 0, 0));
        // Layout 6, switch 0x16: no additional hits.
        assert_eq!(parse("b1ea011600f30a40c0f40063028000010b199b5f01000000ac52d007"), (976, 1, 0, 0, 0));
    }

    /// A damage record four bundles deep is read; five deep, it is not, the
    /// same depth the slice builder stops at.
    #[test]
    fn bundles_nest_four_deep_at_most() {
        let frame = |body: &[u8]| {
            let mut v = crate::capture::framing::length_value(body.len());
            let mut out = Vec::new();
            loop {
                let b = (v & 0x7F) as u8;
                v >>= 7;
                if v == 0 {
                    out.push(b);
                    break;
                }
                out.push(b | 0x80);
            }
            out.extend_from_slice(body);
            out
        };
        let bundle = |inner: &[u8]| {
            let mut body = vec![0xFF, 0xFF];
            body.extend_from_slice(&(inner.len() as u32).to_le_bytes());
            body.extend_from_slice(&lz4_flex::compress(inner));
            frame(&body)
        };
        let record = [&[0x04, 0x38][..], &hex("b1ea011600f30a40c0f40063028000010b199b5f01000000ac52d007")].concat();
        for (depth, read) in [(1, true), (4, true), (5, false), (40, false)] {
            let mut stream = frame(&record);
            for _ in 0..depth {
                stream = bundle(&stream);
            }
            let (storage, mut p) = processor();
            p.consume_stream(&stream);
            assert_eq!(!storage.get_combat_snapshot().is_empty(), read, "depth {depth}");
        }
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// Hand one `04 38` record (the bytes after the opcode) to the parser.
    fn feed(p: &mut StreamProcessor, record: &str) -> bool {
        let mut packet = vec![0x00, 0x04, 0x38];
        packet.extend(hex(record));
        packet[0] = packet.len() as u8;
        p.parsing_damage(&packet, false, false)
    }

    /// Gatekeeper Pinopi (2026-10-15, entity 47573) hitting a player (9681)
    /// for 1,258 with a 7-digit NPC skill (1607550). The parser used to drop
    /// every NPC skill, so Damage Taken stayed 0; the hit now counts, on the
    /// fight with the monster that dealt it.
    #[test]
    fn a_monsters_hit_on_a_player_counts_as_damage_taken() {
        let (storage, mut p) = processor();
        storage.append_mob(47573, 2_980_040);
        // The player hits it first (a player skill), so 9681 is known to be one.
        let mut first = crate::entity::damage_packet::ParsedDamagePacket::new();
        first.set_timestamp(500);
        first.set_actor_id(9681);
        first.set_target_id(47573);
        first.set_skill_code(16_190_020);
        first.set_damage(100);
        storage.append_damage(first);

        assert!(feed(&mut p, "D14B0600D5F3027E871800020202000243ED940901000000904EEA090100"));
        let taken = storage.get_combat_snapshot_light()[&47573].actors[&9681].damage_received;
        assert_eq!(taken, 1_258);
        // Nothing of it is taken for the monster's own damage.
        assert!(!storage.get_combat_snapshot_light()[&47573].actors.contains_key(&47573));
    }

    /// Ritualist Garshim (2100077) spawned, inside a bundle of other records,
    /// as entity 29091, which an ordinary mob (2920174) had had before. The
    /// embedded-spawn scan passed over ids already known as mobs, so the meter
    /// kept the old code and never showed his fight (2026-10-27).
    #[test]
    fn a_spawn_reusing_a_mobs_id_names_the_new_npc() {
        let (storage, mut p) = processor();
        storage.append_mob(29091, 2_920_174);
        // His spawn as the bundle carried it, after another record's bytes.
        let data = hex("111D37860C2F03E5D502ED90F3910A4736FC2E01000A473690750100BF014136A3E3010420006D0B20000002C5ACD1C6D4E19B460064904649E7034273170180D0A54C80D0A54C640000006400000200025F");
        p.scan_for_embedded_40_36(&data);
        assert_eq!(storage.mob_code(29091), Some(2_100_077));
        // The same spawn read again (its own frame, then the scan) changes nothing.
        p.scan_for_embedded_40_36(&data);
        assert_eq!(storage.mob_code(29091), Some(2_100_077));
    }

    /// A Training Scarecrow's live HP (2026-10-07, entity 25839, whose spawn
    /// came before the meter started): hit down to 1, it stops there and
    /// comes back to full. That is how the meter knows it is a dummy without
    /// the NPC code.
    #[test]
    fn a_dummy_whose_spawn_was_missed_is_known_by_its_hp() {
        let (storage, mut p) = processor();
        let hp = |p: &mut StreamProcessor, hp: &str| {
            p.consume_stream(&hex(&format!("1400 8DEFC901 020100 {hp} 00000000").replace(' ', "")))
        };
        for reading in ["55E50000", "DF120000"] {
            assert_eq!(hp(&mut p, reading), 17);
        }
        assert_eq!(storage.get_mob_current_hp(25839), Some(0x12DF));
        assert!(!storage.is_hp_reset_dummy(25839), "hit, not yet at the floor");
        hp(&mut p, "01000000");
        assert!(!storage.is_hp_reset_dummy(25839), "at the floor: a mob about to die looks the same");
        hp(&mut p, "8F380100");
        assert!(storage.is_hp_reset_dummy(25839), "back up from 1 without dying");
    }

    /// A world boss has more HP than the 100 million bound against misparses
    /// (Watcher Kaira and Argo: 810 million). Its live HP is read up to the
    /// max HP its spawn gave; without a spawn, the bound stays (#70).
    #[test]
    fn a_world_bosss_hp_over_100_million_is_read_up_to_its_spawn_max() {
        let (storage, mut p) = processor();
        let hp = |p: &mut StreamProcessor, hp: &str| {
            p.consume_stream(&hex(&format!("1400 8DEFC901 020100 {hp} 00000000").replace(' ', "")))
        };
        // 800,000,000 with no spawn known: refused.
        hp(&mut p, "0008AF2F");
        assert_eq!(storage.get_mob_current_hp(25839), None);
        storage.append_mob_hp(25839, 810_000_000);
        hp(&mut p, "0008AF2F");
        assert_eq!(storage.get_mob_current_hp(25839), Some(800_000_000));
        hp(&mut p, "00E1F505"); // 100,000,000
        // Over the spawn's max: a misread, refused.
        assert_eq!(storage.get_mob_current_hp(25839), Some(100_000_000));
        hp(&mut p, "00E9A435"); // 900,000,000, over the spawn's 810 million
        assert_eq!(storage.get_mob_current_hp(25839), Some(100_000_000));
    }

    /// Hits into a shield (Global EU, 2026-10-06, effect 122307011 `c3 41 4a
    /// 07`; from #94): switch bit 0x40 puts the absorbing effects after the
    /// value, a count and that many u32 ids. Read as extra hits they added the
    /// shield's id, 8,387, to each: 581 counted as 8,968, 317 as 8,704.
    #[test]
    fn a_hit_into_a_shield_is_its_value() {
        for (record, value) in [
            ("F3B7024600A17B680BC8001502000002D545244E02000000F462C50401C3414A070200", 581),
            ("F3B7024400A17B181DD2001A026B5D135201000000F462BD0201C3414A070100", 317),
        ] {
            let (storage, mut p) = processor();
            assert!(feed(&mut p, record));
            let total: i64 = storage.get_combat_snapshot().values()
                .flat_map(|t| t.actors.values()).map(|a| a.total_damage).sum();
            assert_eq!(total, value, "{record}");
        }
    }

    /// A DoT tick into the same shield: effect type 0x0E (0x0A with 0x04),
    /// the absorbing effects after the amount. It was dropped; it is 77.
    #[test]
    fn a_dot_tick_into_a_shield_counts() {
        let (storage, mut p) = processor();
        p.set_dot_skill_ids(HashSet::from([13_730_007]));
        p.parse_dot_packet(&hex("1B0538F3B7020EA17B020854D6514D01C3414A07D780D100"));
        let total: i64 = storage.get_combat_snapshot().values()
            .flat_map(|t| t.actors.values()).map(|a| a.total_damage).sum();
        assert_eq!(total, 77);
    }

    /// A Wind Spirit's Malicious Whirlwind ticks on after the spirit is
    /// unsummoned (2026-10-06 21:16, spirit 25676 of player 15740 on target
    /// 48776). The game's Damage Analyzer counted the two ticks before the
    /// spirit's `42 36` flag 7 and neither after it; so does the meter.
    #[test]
    fn a_spirit_s_ticks_stop_counting_when_it_leaves() {
        let (storage, mut p) = processor();
        p.set_dot_skill_ids(HashSet::from([16_001_109]));
        let tick = hex("19053888fd020accc801881241c15f5ff7025828f400");
        // The owner's link record to the spirit (16770001).
        let link = "ccc8010400fc7ad1e3ff000102affdf46301000000e65bf4010100";
        feed(&mut p, link);
        assert_eq!(storage.get_summon_data().get(&25676), Some(&15740));
        p.parse_dot_packet(&tick);
        p.parse_dot_packet(&tick);
        p.parse_death_packet(&hex("0b4236ccc8010007"));
        p.parse_dot_packet(&tick);
        p.parse_dot_packet(&tick);
        let ticks = &storage.get_combat_snapshot()[&48776].actors[&25676].skills[&(16_001_109, true)];
        assert_eq!((ticks.hit_count, ticks.total_damage), (2, 750));

        // A spirit back under the same id (its link records resume) counts again.
        feed(&mut p, link);
        p.parse_dot_packet(&tick);
        let ticks = &storage.get_combat_snapshot()[&48776].actors[&25676].skills[&(16_001_109, true)];
        assert_eq!(ticks.hit_count, 3);
    }

    /// From a meter opened mid-session at the training dummies (2026-10-07,
    /// EU): a hit by the local player, entity 2737 (`b1 15`), on dummy 25839,
    /// and one of the `06 38` records the server sends about them several
    /// times a second. No self record came for 18 minutes.
    #[test]
    fn a_meter_opened_mid_session_finds_you_in_party_scope_records() {
        let (storage, mut p) = processor();
        let scope = hex("0e0638b115171dd200f700");
        let mut stream = hex("240438efc9010600b115c859d100fc0300000001c711c75101000000904eca050100");
        for _ in 0..23 {
            stream.extend(&scope);
        }
        assert_eq!(p.consume_stream(&stream), stream.len());
        assert_eq!(storage.local_player_id(), None);
        p.consume_stream(&scope);
        assert_eq!(storage.local_player_id(), Some(2737));
        assert!(storage.local_id_from_scope());
    }

    /// Odyle energy (2026-10-14): the login list at 21:16:50 (30 basic, 840
    /// charged, as the game's tooltip said), then a recharge item's update at
    /// 21:24:45 (charged 880). A `0c 61` without the energy entry changes
    /// nothing.
    #[test]
    fn odyle_energy_from_the_login_list_and_its_updates() {
        let (storage, mut p) = processor();
        assert_eq!(storage.odyle_energy(), None);
        let list = [
            "f1030b61490c010000000a010103000000a0c01b01000000000004000000000600000004070000002004080000000501",
            "090000008085800100000000040a0000000e040b00000002040c0000000e010d0000008085800100000000040e000000",
            "0e040f0000000e04650000000e04660000000704670000000701c9000000808580010000000001ca0000008085800100",
            "00000001cb000000808580010000000001cc000000808580010000000001cd000000808580010000000001ce00000080",
            "858001000000000081969800008296980000839698000084969800008596980000869698000087969800008896980000",
            "89969800008a969800008b969800008c9698000c018793031ec80604028793030e04038793030e04048793030e040587",
            "93030e04068793031504078793032304088793031c040987930309040a8793030704658793030e04c987930307044d8b",
            "93030704b18b93030e04358f93030704998f93030e041d9393030704819393030e04059793030704699793030704b59b",
            "930304049d9f93030404bda29303070421a393030e048daa93030704f1aa93030e0445b693030704a9b6930307042dba",
            "9303070415be93030704fdc193030704811d2c04030401b4c4040304814a5d050404824a5d050104834a5d050404844a",
            "5d050204854a5d050404864a5d0502",
        ]
        .concat();
        p.parse_perfect_packet(&hex(&list));
        assert_eq!(storage.odyle_energy(), Some((30, 840)));

        p.parse_perfect_packet(&hex("140c61010c018793031ef0060128000000"));
        assert_eq!(storage.odyle_energy(), Some((30, 880)));

        // The `0c 61` that followed the list at 03:18:42.
        p.parse_perfect_packet(&hex("0d0c6100000987930303"));
        assert_eq!(storage.odyle_energy(), Some((30, 880)));
    }

    /// The Daily Duty board at a transfer (2026-10-24 17:34:16, the game
    /// said 3/5), then an offer taken and given up (Weaken Blades Defenses,
    /// 17:31:28 and 17:31:31, replayed on the board).
    #[test]
    fn daily_duty_from_the_board_and_its_changes() {
        let (storage, mut p) = processor();
        p.set_override_timestamp(Some(1_792_900_000_000));
        let board = [
            "870b1c8d00000000000000000f1f0000003a2023000000000000000000010537337037f4030000e1f505000000006526",
            "b41fc8010080f0fa020000000037337037e80700408af701000000002133703780fa010040787d01000000006826b41f",
            "c80100809698000000000020000000a52023000000000000000000010537337037ac020000e1f5050000000037337037",
            "f4030080f0fa020000000021337037b0ea0100408af701000000006426b41fc8010040787d0100000000c2ee65240100",
            "809698000000000021000000c420230000000000000000000105e4f59306010000e1f5050000000037337037e8070080",
            "f0fa020000000043da051e0100408af7010000000037337037f4030040787d010000000021337037a08d060080969800",
            "00000000220000003b2023000000000000000000010521337037d00f0000e1f505000000006626b41fc8010080f0fa02",
            "0000000023c59a250100408af7010000000037337037f4030040787d01000000000189890c0100809698000000000023",
            "000000b52023000000000000000000010537337037640000e1f505000000006726b41fc8010080f0fa02000000003733",
            "7037e80700408af70100000000bdee6524010040787d01000000006426b41fc80100809698000000000024000000d820",
            "23000000000000000000010537337037ac020000e1f505000000006426b41fc8010080f0fa020000000023c59a250100",
            "408af701000000006726b41fc8010040787d010000000037337037b81700809698000000000025000000bf2023000701",
            "000000000000020543da051e010000e1f505000000006526b41fc8010080f0fa020000000040da051e0100408af70100",
            "00000037337037f4030040787d01000000002133703780f10400809698000000000026000000a7202300090100000000",
            "0000020541da051e010000e1f5050000000040da051e010080f0fa020000000040da051e0100408af701000000006626",
            "b41fc8010040787d010000000040da051e0100809698000000000027000000c320230000000000000000000105213370",
            "37a01f0000e1f5050000000037337037f4030080f0fa020000000041da051e0100408af701000000006626b41fc80100",
            "40787d010000000021337037e0d40300809698000000000028000000b12023000000000000000000010521337037d00f",
            "0000e1f5050000000037337037e8070080f0fa020000000021337037a09c0100408af701000000006526b41fc8010040",
            "787d010000000021337037e0d40300809698000000000029000000dc2023000000000000000000010537337037900300",
            "00e1f5050000000037337037f4030080f0fa020000000037337037f40300408af701000000006426b41fc8010040787d",
            "01000000006426b41fc8010080969800000000002a000000a9202300080100000000000002056426b41fc8010000e1f5",
            "050000000042da051e010080f0fa0200000000bcee65240100408af7010000000037337037d00f0040787d0100000000",
            "37337037a01f0080969800000000002b000000d720230000000000000000000105dc156624010000e1f5050000000037",
            "337037f4030080f0fa020000000037337037dc0b00408af7010000000021337037d089020040787d0100000000373370",
            "37a01f0080969800000000002c000000d12023000000000000000000010521337037a01f0000e1f50500000000373370",
            "37e8070080f0fa02000000006826b41fc80100408af7010000000023c59a25010040787d010000000037337037882700",
            "80969800000000002d000000ad20230000000000000000000105c4899806010000e1f5050000000037337037e8070080",
            "f0fa020000000085ca8f0c0100408af7010000000021337037b0ea010040787d01000000003733703788270080969800",
            "0000000080e9db71a10100000080e9db71a1010000",
        ]
        .concat();
        let (offers, reset) = daily_duty_board(&hex(&board)[4..]).unwrap();
        assert_eq!(offers.len(), 15);
        assert_eq!(reset, 1_792_911_600_000);
        let taken: Vec<_> = offers.iter().filter(|o| o.state == 2).map(|o| (o.offer, o.quest, o.number)).collect();
        assert_eq!(taken, vec![(37, 2_302_143, 263), (38, 2_302_119, 265), (42, 2_302_121, 264)]);
        p.parse_perfect_packet(&hex(&board));
        // Before the board's reset (2026-10-25 07:00 UTC), and after it.
        let duty = |s: &DataStorage| s.daily_duty_at(1_792_900_000_000).map(|(_, taken)| taken);
        // Three taken, none completed.
        assert_eq!(storage.daily_duty_at(1_792_900_000_000), Some((0, 3)));
        assert_eq!(storage.daily_duty_at(1_792_911_600_000), Some((0, 0)));
        p.parse_perfect_packet(&hex("15208d0100002d000000ad2023000a010000"));
        assert_eq!(duty(&storage), Some(4));
        p.parse_perfect_packet(&hex("0c0d8d00000a010000"));
        assert_eq!(duty(&storage), Some(3));
        // Another quest given up (not the board's) changes nothing.
        p.parse_perfect_packet(&hex("0c0d8d0000ff010000"));
        assert_eq!(duty(&storage), Some(3));
        // A quest taken that isn't one of the board's offers doesn't count,
        // even one like them: the board names all of the day's.
        p.parse_perfect_packet(&hex("15208d01000060000000b02023000b010000"));
        p.parse_perfect_packet(&hex("15208d0100002d00000041420f000b010000"));
        assert_eq!(duty(&storage), Some(3));

        // The board the turn-in sent: one completed of five taken.
        let after = [
            "d90e1c8d02000000010000001425000000bf2023000701000000000000020543da051e010000e1f505000000006526b4",
            "1fc8010080f0fa020000000040da051e0100408af7010000000037337037f4030040787d01000000002133703780f104",
            "00809698000000000026000000a72023000901000000000000020541da051e010000e1f5050000000040da051e010080",
            "f0fa020000000040da051e0100408af701000000006626b41fc8010040787d010000000040da051e0100809698000000",
            "00002a000000a9202300080100000000000002056426b41fc8010000e1f5050000000042da051e010080f0fa02000000",
            "00bcee65240100408af7010000000037337037d00f0040787d010000000037337037a01f008096980000000000310000",
            "00ae202300000000000000000001056426b41fc8010000e1f505000000006426b41fc8010080f0fa02000000006426b4",
            "1fc80100408af701000000006826b41fc8010040787d01000000002133703780f10400809698000000000035000000af",
            "2023000b01000000000000020540da051e010000e1f5050000000037337037e8070080f0fa02000000006726b41fc801",
            "00408af7010000000037337037e8070040787d01000000006426b41fc8010080969800000000003d0000003a20230000",
            "0000000000000001053733703790030000e1f50500000000f33c6624010080f0fa020000000037337037f40300408af7",
            "010000000005b0890c010040787d01000000002133703780f1040080969800000000003e000000482023000000000000",
            "000000010521337037a01f0000e1f505000000006626b41fc8010080f0fa02000000006426b41fc80100408af7010000",
            "000037337037f4030040787d01000000006526b41fc8010080969800000000003f000000b02023000000000000000000",
            "010526e48c0c010000e1f5050000000021337037b06d0080f0fa02000000006826b41fc80100408af701000000006826",
            "b41fc8010040787d010000000037337037a01f00809698000000000040000000d6202300000000000000000001056626",
            "b41fc8010000e1f5050000000021337037d08c010080f0fa020000000037337037f40300408af7010000000021337037",
            "80fa010040787d01000000002133703780f10400809698000000000041000000ca2023000c01000000000000040544da",
            "051e010000e1f50500000000c4899806010080f0fa02000000002133703790cb0100408af701000000006726b41fc801",
            "0040787d010000000021337037a08d06008096980000000000420000009e2023000000000000000000010537337037f4",
            "030000e1f505000000006426b41fc8010080f0fa020000000021337037e0da0100408af7010000000023c59a25010040",
            "787d0100000000c07b860c0100809698000000000043000000cb2023000000000000000000010521337037d00f0000e1",
            "f505000000006d526524010080f0fa020000000040da051e0100408af7010000000037337037dc0b0040787d01000000",
            "0037337037a01f00809698000000000044000000ce2023000000000000000000010521337037904e0000e1f505000000",
            "0021337037807d0080f0fa020000000021337037f0ab0100408af7010000000037337037e8070040787d0100000000a2",
            "0f8b0c0100809698000000000045000000c52023000000000000000000010521337037904e0000e1f505000000003733",
            "7037e8070080f0fa02000000006426b41fc80100408af701000000006626b41fc8010040787d01000000006626b41fc8",
            "0100809698000000000046000000b2202300000000000000000001053733703790030000e1f505000000006426b41fc8",
            "010080f0fa020000000037337037e80700408af701000000006626b41fc8010040787d01000000006426b41fc8010080",
            "9698000000000047000000c82023000000000000000000010521337037f02e0000e1f5050000000037337037f4030080",
            "f0fa02000000006526b41fc80100408af70100000000c1ee6524010040787d01000000006626b41fc801008096980000",
            "00000048000000a82023000000000000000000010521337037d00f0000e1f5050000000037337037f4030080f0fa0200",
            "0000006726b41fc80100408af701000000006426b41fc8010040787d010000000080a38f0c0100809698000000000049",
            "000000bd2023000000000000000000010537337037c8010000e1f5050000000005b0890c010080f0fa020000000040da",
            "051e0100408af7010000000037337037d00f0040787d010000000021337037e0d4030080969800000000004a000000d2",
            "2023000000000000000000010540da051e010000e1f5050000000037337037f4030080f0fa020000000021337037b0ea",
            "0100408af7010000000040da051e010040787d010000000021337037e0d4030080969800000000004b000000d3202300",
            "00000000000000000105f33c6624010000e1f5050000000021337037e05d0080f0fa02000000006826b41fc80100408a",
            "f7010000000021337037b0ea010040787d010000000021337037a08d0600809698000000000080e9db71a10100000080",
            "e9db71a1010000",
        ]
        .concat();
        p.parse_perfect_packet(&hex(&after));
        assert_eq!(storage.daily_duty_at(1_792_900_000_000), Some((1, 5)));

        // Played through the reset (2026-10-25 07:00 UTC): the day starts
        // with none, and an offer taken counts until the next board.
        let next_day = 1_792_911_600_000 + 60_000;
        assert_eq!(storage.daily_duty_at(next_day), Some((0, 0)));
        p.set_override_timestamp(Some(next_day));
        p.parse_perfect_packet(&hex("15208d0100002d000000ad2023000a010000"));
        assert_eq!(storage.daily_duty_at(next_day), Some((0, 1)));
        p.parse_perfect_packet(&hex("0c0d8d00000a010000"));
        assert_eq!(storage.daily_duty_at(next_day), Some((0, 0)));
        // Until the new board comes: a quest unlike the board's doesn't
        // count, a second like them does.
        p.parse_perfect_packet(&hex("15208d0100002d000000ad2023000a010000"));
        p.parse_perfect_packet(&hex("15208d0100006100000041420f000c010000"));
        assert_eq!(storage.daily_duty_at(next_day), Some((0, 1)));
        p.parse_perfect_packet(&hex("15208d01000060000000b02023000b010000"));
        assert_eq!(storage.daily_duty_at(next_day), Some((0, 2)));
        // 2301990 is in the board's hex block (`23 20 xx`) but not its
        // thousand: not counted.
        p.parse_perfect_packet(&hex("15208d01000062000000262023000d010000"));
        assert_eq!(storage.daily_duty_at(next_day), Some((0, 2)));
        // Records that only start the same, without the `00 00`: nothing.
        p.parse_perfect_packet(&hex("15208d01ffff63000000b12023000e010000"));
        p.parse_perfect_packet(&hex("0c0d8dffff0b010000"));
        assert_eq!(storage.daily_duty_at(next_day), Some((0, 2)));

        // Another character's login (its list): that board isn't theirs.
        storage.set_content_counts(vec![(1, [12, 9])], true);
        assert_eq!(storage.daily_duty_at(1_792_900_000_000), None);
    }

    /// The shop's limits and the crafts (2026-10-25, Nulli): the shop opened
    /// (12:12:29, Buy Odyle Energy 100134 at 20, Buy Rift Stones 100135 at 1
    /// after one bought at 12:04:05), the crafting window (12:12:04, the
    /// server's Odyle Energy craft 32070001 at 3) and a craft of the
    /// character's, 32070002, 0 to 1 (12:12:36).
    #[test]
    fn shop_limits_and_crafts() {
        let (storage, mut p) = processor();
        let shop = [
            "798e56000007910400000000000080fd4e81a1010000e6040000000000008075d52abb030000ee04000000000000806d",
            "e895a1010000048701001e00000000ec8581a1010000268701001400000000ec8581a1010000278701000100000080fd",
            "4e81a10100002d8701000000000080fd4e81a1010000",
        ]
        .concat();
        p.parse_perfect_packet(&hex(&shop));
        let now = 1_792_930_000_000;
        let limits = storage.shop_limits_at(now);
        assert_eq!(limits.len(), 7);
        assert_eq!(limits[&100_134], (20, Some(1_793_174_400_000)));
        assert_eq!(limits[&100_135], (1, Some(1_793_170_800_000)));
        // Past its reset (Wednesday 07:00 UTC), nothing bought yet.
        assert_eq!(storage.shop_limits_at(1_793_170_800_000)[&100_135], (0, None));
        // One bought: the entry alone, then a list of one.
        p.parse_perfect_packet(&hex("168f56278701000200000080fd4e81a1010000"));
        assert_eq!(storage.shop_limits_at(now)[&100_135].0, 2);
        p.parse_perfect_packet(&hex("198e56000001278701000100000080fd4e81a1010000"));
        assert_eq!(storage.shop_limits_at(now)[&100_135].0, 1);

        let window = [
            "dc068f8d00000000103117da01000000003317da01000000003417da0100000000e4cada01000000007159e901030000",
            "007359e901000000007459e90100000000240dea010000000081133c0400000000c1554b0400000000e0554b04000000",
            "00e1554b0400000000e2554b0400000000e4554b0401000000e5554b0401000000e6554b04010000005a6292d9010000",
            "00001cc9d901000000001dc9d901000000001ec9d901000000001fc9d9010000000020c9d9010000000021c9d9010000",
            "00003217da0100000000b155da0100000000b455da010000000039e6da01000000003ae6da01000000003ce6da010000",
            "000021eada010000000022eada010000000023eada010000000025eada010000000009eeda01000000000aeeda010000",
            "00000beeda01000000000deeda0100000000f1f1da0100000000a2d4e801000000005c0be901000000005d0be9010000",
            "00005e0be901000000005f0be90100000000600be90100000000610be901000000007259e90100000000f197e9010000",
            "0000f497e901000000007928ea01000000007a28ea01000000007c28ea0100000000612cea0100000000622cea010000",
            "0000632cea0100000000652cea01000000004930ea01000000004a30ea01000000004b30ea01000000004d30ea010000",
            "00003134ea010000000009cf7102000000000acf710200000000f1d2710200000000f2d271020000000019f671020000",
            "000001fa71020000000049118102010000004a1181020000000031158102010000003215810200000000593881020000",
            "0000413c810201000000596d0a030000000099af190301000000f1ffa20300000000f2ffa203000000003142b2030000",
            "00003242b2030000000071133c040000000072133c040000000073133c040000000076133c040000000077133c040000",
            "000078133c04000000007a133c04000000007b133c04000000007c133c04000000007d133c04000000007e133c040000",
            "00007f133c040000000080133c040000000082133c0400000000b1554b0400000000b2554b0400000000b3554b040000",
            "0000b6554b0400000000b7554b0400000000b8554b0400000000ba554b0400000000bb554b0400000000bc554b040000",
            "0000bd554b0400000000be554b0400000000bf554b0400000000c0554b0400000000c2554b0400000000",
        ]
        .concat();
        p.parse_perfect_packet(&hex(&window));
        let crafts = storage.craft_counts();
        assert_eq!(crafts.len(), 106);
        assert_eq!(crafts[&32_070_001], 3);
        assert_eq!(crafts[&32_070_002], 0);
        // The window's other record (`8f 8d 00 00 01 00 00 00`) is no list.
        p.parse_perfect_packet(&hex("0c8f8d000001000000"));
        assert_eq!(storage.craft_counts().len(), 106);
        p.parse_perfect_packet(&hex("2f8b8d0000017259e90150057259e90101000000010000000000000000000000000000000000000001000000"));
        assert_eq!(storage.craft_counts()[&32_070_002], 1);
        p.parse_perfect_packet(&hex("2f8b8d0000017159e90150057159e90101000000010000000000000000000000000000000300000000000000"));
        assert_eq!(storage.craft_counts()[&32_070_001], 3);
        // Both counts garbage: no overflow, and not taken.
        p.parse_perfect_packet(&hex("2f8b8d0000017159e90150057159e9010100000001000000000000000000000000000000ffffffffffffffff"));
        assert_eq!(storage.craft_counts()[&32_070_001], 3);
        // Records that would read as a list but for an empty section or an
        // implausible count replace nothing.
        p.parse_perfect_packet(&hex("148f8d00000000017159e9010300000000"));
        p.parse_perfect_packet(&hex("138f8d00000000017159e90100000100"));
        assert_eq!(storage.craft_counts().len(), 106);

        // The shop's whole list replaces the limits: an item gone from it
        // goes. A list of one (a purchase) is merged.
        p.parse_perfect_packet(&hex("298e56000002268701001400000000ec8581a1010000278701000100000080fd4e81a1010000"));
        assert_eq!(storage.shop_limits_at(now).keys().copied().collect::<Vec<_>>(), vec![100_134, 100_135]);
        p.parse_perfect_packet(&hex("198e560000012d8701000000000080fd4e81a1010000"));
        assert_eq!(storage.shop_limits_at(now).len(), 3);

        // The character event reads them with the owner, at one moment.
        let list = storage.entry_list();
        assert_eq!(list.crafts, storage.craft_counts());
        assert_eq!(list.shop_limits.len(), 3);

        // Another character's login: neither is theirs.
        storage.set_content_counts(vec![(1, [12, 9])], true);
        assert!(storage.shop_limits_at(now).is_empty());
        assert!(storage.craft_counts().is_empty());
        let list = storage.entry_list();
        assert!(list.shop_limits.is_empty() && list.crafts.is_empty());
    }

    /// The Abyss Points as the game sends them since 2026-10-29: `ab`, at a
    /// login and with each gain (2026-11-02, Nullception: 132456, then
    /// 133369 for the 913 the game said).
    #[test]
    fn abyss_points_from_the_ab_record() {
        let (storage, mut p) = processor();
        let now = 1_793_000_000_000;
        p.set_override_timestamp(Some(now));
        storage.set_local_identity_from_game(1030, Some("Main".into()));
        p.parse_perfect_packet(&hex("13abff6805020000000000a025260000000000"));
        storage.set_local_identity_from_game(1030, Some("Main".into()));
        assert_eq!(storage.abyss_points_at(now), Some((132_456, 2_500_000)));
        // A gain: no self record follows, so it counts after the hold.
        p.set_override_timestamp(Some(now + 5_000));
        p.parse_perfect_packet(&hex("13abfff908020000000000a025260000000000"));
        assert_eq!(storage.abyss_points_at(now + 5_000), Some((132_456, 2_500_000)));
        assert_eq!(storage.abyss_points_at(now + 8_000), Some((133_369, 2_500_000)));
        // The next gain's hold keeps the last gain, not the login's points: the
        // dip back to them after each kill counted the zone's AP again in
        // Shugo's Ledger, each time (1.16M "gained" in 40 min, HappyDon).
        p.set_override_timestamp(Some(now + 10_000));
        p.parse_perfect_packet(&hex("13abff700b020000000000a025260000000000"));
        assert_eq!(storage.abyss_points_at(now + 11_000), Some((133_369, 2_500_000)));
        assert_eq!(storage.abyss_points_at(now + 13_000), Some((134_000, 2_500_000)));
    }

    /// The Abyss Points as the game sent them on 2026-11-02 (132,456, then
    /// 133,369 after a kill whose chat line said 913), and the Abyss map
    /// loaded just before.
    #[test]
    fn abyss_points_gained_and_the_abyss_entered() {
        let (storage, mut p) = processor();
        let load = hex("3421360100000014000000b3071a0000000000ebc8504754ba50c700629f460000074300000000000000000000004f0000");
        p.parse_perfect_packet(&load);
        p.parse_perfect_packet(&hex("13abff6805020000000000a025260000000000"));
        p.parse_perfect_packet(&hex("13abff6805020000000000a025260000000000"));
        p.parse_perfect_packet(&hex("13abfff908020000000000a025260000000000"));
        let (_, events) = storage.kda_since(0).unwrap();
        let told: Vec<_> = events.iter().map(|e| (e.amount, e.abyss, e.week)).collect();
        assert_eq!(told, vec![(None, Some(true), None), (None, None, Some(132_456)), (Some(913), None, Some(133_369))]);
    }

    /// Kinah gained today at a login, then a pickup; the week's Abyss Points
    /// and limit (2026-10-25, Nullception). A login's wait for the self
    /// record; a reset since gives 0.
    #[test]
    fn kinah_today_and_abyss_points() {
        let (storage, mut p) = processor();
        // 2026-10-25 12:00 UTC, a Sunday.
        let now = 1_792_929_600_000;
        p.set_override_timestamp(Some(now));
        storage.set_local_identity_from_game(1030, Some("Main".into()));
        storage.set_kinah_today(400, now, false);
        storage.set_abyss_points(7, 2_000_000, now);
        storage.set_local_identity_from_game(1030, Some("Main".into()));
        // Alt's login: its Abyss Points before the list, its Kinah after.
        p.parse_perfect_packet(&hex("13a9ffe3c500000000000080841e0000000000"));
        p.parse_perfect_packet(&hex("13a5ff00000000000000000983c072a1010000"));
        assert_eq!(storage.kinah_today_at(now), Some(400), "Main's until the self record");
        assert_eq!(storage.abyss_points_at(now), Some((7, 2_000_000)));
        storage.set_local_identity_from_game(4294, Some("Alt".into()));
        assert_eq!(storage.kinah_today_at(now), Some(0));
        assert_eq!(storage.abyss_points_at(now), Some((50_659, 2_000_000)));
        p.parse_perfect_packet(&hex("13a6fffe050000000000006b32e172a1010000"));
        assert_eq!(storage.kinah_today_at(now), Some(1534));
        // Points over the limit aren't the points; nor Kinah past the daily
        // cap or with a time that isn't one.
        p.parse_perfect_packet(&hex("13a9ff05000000000000000100000000000000"));
        p.parse_perfect_packet(&hex("13a6ff41420f00000000006b32e172a1010000"));
        p.parse_perfect_packet(&hex("13a6ff06060000000000000500000000000000"));
        storage.set_local_identity_from_game(4294, Some("Alt".into()));
        assert_eq!(storage.kinah_today_at(now), Some(1534));
        assert_eq!(storage.abyss_points_at(now), Some((50_659, 2_000_000)));
        // The daily reset (2026-10-26 07:00 UTC) and the weekly (Wednesday
        // 2026-10-28 07:00 UTC).
        let monday = 1_792_998_000_000;
        assert_eq!(storage.kinah_today_at(monday - 1), Some(1534));
        assert_eq!(storage.kinah_today_at(monday), Some(0));
        assert_eq!(storage.abyss_points_at(monday), Some((50_659, 2_000_000)));
        let wednesday = monday + 2 * 24 * 60 * 60 * 1000;
        assert_eq!(storage.abyss_points_at(wednesday - 1), Some((50_659, 2_000_000)));
        assert_eq!(storage.abyss_points_at(wednesday), Some((0, 2_000_000)));

        // A login whose list brings no Kinah or Abyss Points: the last
        // character's go with the list.
        storage.set_content_counts(vec![(1, [12, 9])], true);
        storage.set_local_identity_from_game(5100, Some("Third".into()));
        assert_eq!(storage.kinah_today_at(now), None);
        assert_eq!(storage.abyss_points_at(now), None);
        // A pickup between the list and the self record is newer than the
        // login's Kinah held for it.
        storage.set_content_counts(vec![(1, [12, 9])], true);
        p.parse_perfect_packet(&hex("13a5ff00000000000000000983c072a1010000"));
        p.parse_perfect_packet(&hex("13a6fffe050000000000006b32e172a1010000"));
        storage.set_local_identity_from_game(4294, Some("Alt".into()));
        assert_eq!(storage.kinah_today_at(now), Some(1534));
        let list = storage.entry_list();
        assert_eq!((list.owner.as_deref(), list.kinah_today), (Some("Alt"), Some(1534)));
    }

    /// The December 2026 build's Kinah gains (`a7`) and Abyss Points (`ac`),
    /// as captured on 2026-12-19.
    #[test]
    fn kinah_and_abyss_points_after_the_december_build() {
        let (storage, mut p) = processor();
        let now = 1_797_651_000_000; // 2026-12-19 03:30 UTC
        p.set_override_timestamp(Some(now));
        storage.set_local_identity_from_game(1030, Some("Main".into()));
        p.parse_perfect_packet(&hex("13a7ff2901000000000000c33db98ba2010000"));
        assert_eq!(storage.kinah_today_at(now), Some(297));
        p.parse_perfect_packet(&hex("13a7ff4702000000000000d18eb98ba2010000"));
        assert_eq!(storage.kinah_today_at(now), Some(583));
        p.parse_perfect_packet(&hex("13acff851b010000000000808d5b0000000000"));
        storage.set_local_identity_from_game(1030, Some("Main".into()));
        assert_eq!(storage.abyss_points_at(now), Some((72_581, 6_000_000)));
    }

    /// The login list after the game's 2026-10-29 change: id 3 comes as two
    /// u64 (kind `03`), which the reader refused, dropping the whole list
    /// (Nullception's login, 23:20 CET).
    #[test]
    fn the_login_list_with_a_two_u64_entry_reads() {
        let (storage, mut p) = processor();
        p.parse_perfect_packet(&hex("fc030b61490c01000000150c0303000000c0ab6a010000000080ee3600000000000c04000000060a000600000004070000002004080000000601090000008085800100000000040a0000000e040b00000002040c0000000e010d0000008085800100000000040e0000000e040f0000000e08650000000504660000000704670000000701c9000000808580010000000001ca000000808580010000000001cb000000808580010000000001cc000000808580010000000001cd000000808580010000000001ce0000008085800100000000008196980000829698000083969800008496980000859698000086969800008796980000889698000089969800008a969800008b969800008c9698000c0187930378ea0804028793030e04038793030e04048793030e04058793030e04068793031504078793032304088793031c04098793030a040a8793030704658793030e04c987930307044d8b93030704b18b93030e04358f93030704998f93030e041d9393030704819393030e04059793030704699793030704b59b930304049d9f93030404bda29303070421a393030e048daa93030704f1aa93030e0445b693030704a9b6930307042dba9303070415be93030704fdc193030704811d2c04030c01b4c404020104814a5d050404824a5d050104834a5d050404844a5d050204854a5d050404864a5d0502"));
        let counts = storage.content_counts();
        assert_eq!(counts.get(&1), Some(&[21, 12]));
        assert_eq!(counts.get(&4), Some(&[6, 10]));
        assert_eq!(counts.get(&80_000_001), Some(&[2, 1]));
        assert_eq!(counts.get(&3), None);
        assert_eq!(storage.odyle_energy(), Some((120, 1130)));
    }

    /// The whole entry-count list, by id, and its updates (Nullception's
    /// login, 2026-10-22 00:59:21; updates from 2026-10-17 and -19).
    #[test]
    fn content_counts_from_the_login_list_and_its_updates() {
        let (storage, mut p) = processor();
        let list = "fa030b61490c0100000006090103000000f89b7901000000000004000000000600000004070000002004080000000701090000008085800100000000040a0000000e040b00000002040c0000000e010d0000008085800100000000040e0000000e040f0000000e04650000000e04660000000704670000000701c9000000808580010000000001ca000000808580010000000001cb000000808580010000000001cc000000808580010000000001cd000000808580010000000001ce00000080858001000000000181969800d0fb01000000000000829698000083969800008496980000859698000086969800008796980000889698000089969800008a969800008b969800008c9698000c018793039601ff0b04028793030e04038793030e04048793030e04058793030e04068793031504078793032304088793031c04098793030a040a8793030704658793030e04c987930307044d8b93030704b18b93030e04358f93030704998f93030e041d9393030704819393030e04059793030704699793030704b59b930304049d9f93030404bda29303070421a393030e048daa93030704f1aa93030e0445b693030704a9b6930307042dba9303070415be93030704fdc193030704811d2c04030401b4c4040304814a5d050404824a5d050104834a5d050404844a5d050204854a5d050404864a5d0502";
        p.parse_perfect_packet(&hex(list));
        let counts = storage.content_counts();
        assert_eq!(counts.get(&1), Some(&[6, 9]));
        assert_eq!(counts.get(&60_000_001), Some(&[150, 1535]));
        assert_eq!(counts.get(&4), Some(&[0, 0]));
        assert_eq!(counts.get(&70_000_001), Some(&[3, 0]));
        assert_eq!(counts.get(&90_000_006), Some(&[2, 0]));
        // u64 entries (times) are not counts.
        assert_eq!(counts.get(&3), None);
        assert_eq!(storage.odyle_energy(), Some((150, 1535)));

        p.parse_perfect_packet(&hex("0f0c61000c010000000b0103"));
        assert_eq!(storage.content_counts().get(&1), Some(&[11, 1]));
        p.parse_perfect_packet(&hex("0e0c6100040c0000000e02"));
        assert_eq!(storage.content_counts().get(&12), Some(&[14, 0]));
        // An update with Odyle energy only: the rest are kept.
        p.parse_perfect_packet(&hex("140c61010c018793031ef0060128000000"));
        assert_eq!(storage.content_counts().get(&60_000_001), Some(&[30, 880]));
        assert_eq!(storage.content_counts().get(&1), Some(&[11, 1]));

        // The Abyss passages (2026-10-25, Nullception): one entered with its
        // 2:10, used up 130 s later; a count again then.
        p.set_override_timestamp(Some(1_792_930_000_000));
        p.parse_perfect_packet(&hex("120c61000182969800d0fb01000000000003"));
        assert_eq!(storage.content_times().get(&10_000_002), Some(&(130_000, 1_792_930_000_000)));
        // Sent again unchanged: still seen at the first time.
        p.set_override_timestamp(Some(1_792_930_005_000));
        p.parse_perfect_packet(&hex("120c61000182969800d0fb01000000000003"));
        assert_eq!(storage.content_times().get(&10_000_002), Some(&(130_000, 1_792_930_000_000)));
        // The counts and times are read together.
        let list = storage.entry_list();
        assert_eq!(list.times.get(&10_000_002), Some(&(130_000, 1_792_930_000_000)));
        assert_eq!(list.counts.get(&10_000_002), None);
        p.parse_perfect_packet(&hex("0d0c6100008296980003"));
        assert_eq!(storage.content_times().get(&10_000_002), None);
        assert_eq!(storage.content_counts().get(&10_000_002), Some(&[0, 0]));
        p.set_override_timestamp(None);
        // A login's list that doesn't read: the counts before it aren't the
        // new character's, so they go, and the owner waits for the self record.
        storage.set_local_identity_from_game(1030, Some("Nullception".into()));
        p.parse_perfect_packet(&hex("0a0b61ffeeddccbb"));
        assert!(storage.content_counts().is_empty());
        assert_eq!(storage.odyle_owner(), None);
        // Its energy goes with them: the next self record must not take the
        // last character's 30/880 as its own.
        assert_eq!(storage.odyle_energy(), None);
        storage.set_local_identity_from_game(4294, Some("Alt".into()));
        assert_eq!(storage.odyle_energy(), None);
        assert_eq!(storage.odyle_owner(), None);
    }

    /// Updates that don't read whole are turned away: trailing bytes that
    /// would make up entries, an id of 0, a count past a million.
    #[test]
    fn content_count_updates_that_dont_read_whole_change_nothing() {
        let (storage, mut p) = processor();
        p.parse_perfect_packet(&hex("0f0c61000c010000000b0103"));
        assert_eq!(storage.content_counts().get(&1), Some(&[11, 1]));
        // Two entries claimed, one there.
        p.parse_perfect_packet(&hex("0f0c61020c010000000c0103"));
        // One entry, then more than a tail.
        p.parse_perfect_packet(&hex("150c61000c010000000c0103aabbccddeeff"));
        // Id 0.
        p.parse_perfect_packet(&hex("0e0c610004000000000e02"));
        // A count of 2^28.
        p.parse_perfect_packet(&hex("120c6100040c00000080808080010203"));
        let counts = storage.content_counts();
        assert_eq!(counts.get(&1), Some(&[11, 1]));
        assert_eq!(counts.len(), 1, "{counts:?}");
    }

    /// With no charged energy the entry has one value (`04`, the zero
    /// dropped): the list at a login on 2026-10-16 (its energy entry and the
    /// one after it, as the game sent them) is 840 basic, 0 charged. The
    /// meter only read the two-value form and showed nothing.
    /// A player's log (2026-10-15): basic energy 0, so the login list and
    /// the updates carry charged energy alone (`08`), and many updates start
    /// `00`. The meter read none of them and only refreshed when a two-value
    /// entry came.
    #[test]
    fn odyle_energy_with_charged_energy_only_and_its_updates() {
        let (storage, mut p) = processor();
        let mut list = hex("0b61490801879303ab0e04028793030e04038793030e");
        list.insert(0, (list.len() + 1) as u8);
        p.parse_perfect_packet(&list);
        assert_eq!(storage.odyle_energy(), Some((0, 1835)));
        p.parse_perfect_packet(&hex("0f0c61000801879303db0d03"));
        assert_eq!(storage.odyle_energy(), Some((0, 1755)));
        p.parse_perfect_packet(&hex("130c61010801879303cb0f01f0000000"));
        assert_eq!(storage.odyle_energy(), Some((0, 1995)));
        // Updates without the energy change nothing, nor another entry in
        // slot 1 (2026-10-17 15:06:54, logged as 0 basic, 0 charged).
        p.parse_perfect_packet(&hex("0e0c6100040c0000000e02"));
        p.parse_perfect_packet(&hex("0d0c6100000987930303"));
        p.parse_perfect_packet(&hex("0f0c61000c01000000040103"));
        assert_eq!(storage.odyle_energy(), Some((0, 1995)));
    }

    /// A member's login (2026-12-01 14:30 UTC): eight benefits of the
    /// membership (id 4) from 2026-10-03 to 2026-12-03 03:34:33 UTC, and
    /// auto-loot (id 8), whose end isn't the membership's.
    const SUBSCRIPTIONS: &str = "c4013be309220400000057e9d3ffa001000057d5f739a2010000230400000057e9d3ffa001000057d5f739a2010000250400000057e9d3ffa001000057d5f739a2010000260400000057e9d3ffa001000057d5f739a2010000270400000057e9d3ffa001000057d5f739a2010000280400000057e9d3ffa001000057d5f739a2010000290400000057e9d3ffa001000057d5f739a20100002a0400000057e9d3ffa001000057d5f739a20100002c08000000c7915402a1010000334b9c3ea2010000";

    #[test]
    fn membership_end_from_the_subscription_list() {
        let (storage, mut p) = processor();
        assert_eq!(storage.membership_ends(), None);
        p.parse_perfect_packet(&hex(SUBSCRIPTIONS));
        // 2026-12-03 03:34:33 UTC.
        assert_eq!(storage.membership_ends(), Some(1_796_268_873_047));
        // Only auto-loot: no membership.
        let only_loot = hex("193be3012c08000000c7915402a1010000334b9c3ea2010000");
        assert_eq!(membership_ends_in(&only_loot), Some(0));
        p.parse_perfect_packet(&only_loot);
        assert_eq!(storage.membership_ends(), Some(0));
        // A list cut short reads as nothing.
        let mut cut = hex(SUBSCRIPTIONS);
        cut.pop();
        assert_eq!(membership_ends_in(&cut), None);
    }

    #[test]
    fn odyle_energy_without_charged_energy_is_read() {
        let (storage, mut p) = processor();
        let body = "0b61490401879303c80604028793030e04038793030e";
        let mut list = hex(body);
        list.insert(0, (list.len() + 1) as u8);
        p.parse_perfect_packet(&list);
        assert_eq!(storage.odyle_energy(), Some((840, 0)));
    }

    /// Whose the energy is, for the window to remember it by: a login's list
    /// (21:16:50) came 7 s before the self record (21:16:57), so after a
    /// character switch the name still known is the previous character's.
    /// The list waits for the self record; an update in a session the game
    /// has named takes that name.
    #[test]
    fn odyle_energy_belongs_to_the_character_the_next_self_record_names() {
        let storage = DataStorage::new();
        storage.set_local_identity_from_game(15997, Some("Nullception".into()));
        storage.set_odyle_energy(30, 840, true);
        assert_eq!(storage.odyle_owner(), None);
        storage.set_odyle_energy(30, 880, false);
        assert_eq!(storage.odyle_owner(), None, "still waiting for the self record");
        storage.set_local_identity_from_game(4294, Some("Alt".into()));
        assert_eq!(storage.odyle_owner().as_deref(), Some("Alt"));
        storage.set_local_identity_from_game(15784, Some("Alt".into()));
        storage.set_odyle_energy(20, 880, false);
        assert_eq!(storage.odyle_owner().as_deref(), Some("Alt"));

        // A meter started mid-session: named first, then an update.
        let storage = DataStorage::new();
        storage.set_local_identity_from_game(1030, Some("Nullception".into()));
        storage.set_odyle_energy(25, 840, false);
        assert_eq!(storage.odyle_owner().as_deref(), Some("Nullception"));

        // An update before anyone is named has no owner yet; the next self
        // record gives it one.
        let storage = DataStorage::new();
        storage.set_odyle_energy(25, 840, false);
        assert_eq!(storage.odyle_owner(), None);
        storage.set_local_identity_from_game(1030, Some("Nullception".into()));
        assert_eq!(storage.odyle_owner().as_deref(), Some("Nullception"));

        // Content counts and the Daily Duty board the same way, with no
        // energy yet: a meter started mid-session, then a transfer's board.
        let storage = DataStorage::new();
        storage.set_local_identity_from_game(1030, Some("Nullception".into()));
        storage.set_daily_duty_board(vec![DutyOffer { offer: 37, quest: 2_302_143, number: 263, state: 2 }], i64::MAX);
        assert_eq!(storage.odyle_owner().as_deref(), Some("Nullception"));
        let storage = DataStorage::new();
        storage.set_local_identity_from_game(1030, Some("Nullception".into()));
        storage.set_content_counts(vec![(4, [5, 2])], false);
        assert_eq!(storage.odyle_owner().as_deref(), Some("Nullception"));
        // A whole list without the energy waits for the self record too.
        storage.set_content_counts(vec![(4, [5, 2])], true);
        assert_eq!(storage.odyle_owner(), None);
        storage.set_local_identity_from_game(4294, Some("Alt".into()));
        assert_eq!(storage.odyle_owner().as_deref(), Some("Alt"));
    }

    /// Leaving an open-world party (2026-10-13, 23:43:42): `1f 92 03`, then
    /// `13 92 00 00`. The party's rows go and the meter is asked to reset;
    /// a record that only starts the same is not taken for it.
    #[test]
    fn leaving_a_party_clears_it() {
        use crate::combat::data_storage::PartyMember;
        let (storage, mut p) = processor();
        let member = |slot| PartyMember { slot, ..Default::default() };
        storage.set_party_roster(vec![("Nullception".into(), member(1)), ("JinSoul".into(), member(2))], true);
        let generation = storage.party_generation();
        p.parse_perfect_packet(&[0x08, 0x13, 0x92, 0x00, 0x00, 0x01]);
        assert_eq!(storage.get_party_members().len(), 2);
        assert!(!storage.take_combat_reset_requested());

        p.parse_perfect_packet(&[0x07, 0x1f, 0x92, 0x03]);
        p.parse_perfect_packet(&[0x08, 0x13, 0x92, 0x00, 0x00]);
        assert!(storage.get_party_members().is_empty());
        assert!(storage.party_generation() > generation);
        assert!(storage.take_combat_reset_requested());

        // The same party's `1d 97` a moment later doesn't end it again.
        let generation = storage.party_generation();
        p.set_override_timestamp(Some(4_000));
        p.parse_perfect_packet(&[0x08, 0x1d, 0x97, 0x00, 0x00]);
        assert_eq!(storage.party_generation(), generation);
        assert!(!storage.take_combat_reset_requested());
    }

    /// A lobby party, 2026-11-27: EOxx kicked from slot 5, then BeeG and
    /// Luxvile joined into it (`0b 97`) while every roster after kept slot 5
    /// empty. Each shows from their join notice, the next joiner into the
    /// slot replaces them, and a roster that changes drops them.
    #[test]
    fn a_member_the_roster_leaves_out_shows_from_their_join() {
        use crate::combat::data_storage::PartyMember;
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let luxvile = hex("350B970C05472C040000002105074C757876696C65210000002D0000008F0600000121052105038056010000000000000102");
        let (name, member) = party_join(&luxvile).expect("a join notice");
        assert_eq!(name, "Luxvile");
        assert_eq!((member.slot, member.server_id, member.level, member.gear_score, member.combat_power), (5, 1313, 45, 1679, 87_680));

        let (storage, mut p) = processor();
        storage.set_local_character_name(Some("Naicha".into()));
        let m = |slot| PartyMember { slot, ..Default::default() };
        let roster = || vec![("SYBS".into(), m(1)), ("Naicha".into(), m(2)), ("Candy0".into(), m(3)), ("Schrank".into(), m(4))];
        storage.set_party_roster(roster(), true);
        storage.note_party_join("BeeG".into(), m(5));
        // The roster after it, slot 5 empty: BeeG stays.
        storage.set_party_roster(roster(), true);
        assert!(storage.get_party_members().contains_key("BeeG"));
        // Luxvile into slot 5: BeeG has gone.
        p.parse_perfect_packet(&luxvile);
        let names = storage.get_party_members();
        assert!(names.contains_key("Luxvile") && !names.contains_key("BeeG"));
        storage.set_party_roster(roster(), true);
        assert!(storage.get_party_members().contains_key("Luxvile"));
        // Schrank leaves: the roster changed, and Luxvile, never in one, goes.
        storage.set_party_roster(roster().into_iter().take(3).collect(), true);
        assert_eq!(storage.get_party_members().len(), 3);
        // A roster naming a joiner keeps them as any other member.
        storage.note_party_join("Pluffy".into(), m(4));
        let mut with_pluffy = roster().into_iter().take(3).collect::<Vec<_>>();
        with_pluffy.push(("Pluffy".into(), m(4)));
        storage.set_party_roster(with_pluffy, true);
        storage.set_party_roster(roster().into_iter().take(2).chain([("Pluffy".into(), m(4))]).collect(), true);
        assert!(storage.get_party_members().contains_key("Pluffy"));
    }

    /// A join notice while not in a party is not taken.
    #[test]
    fn a_join_notice_outside_a_party_is_left_alone() {
        use crate::combat::data_storage::PartyMember;
        let (storage, _) = processor();
        storage.note_party_join("Stranger".into(), PartyMember { slot: 2, ..Default::default() });
        assert!(storage.get_party_members().is_empty());
    }

    /// Leaving a raid others are still in (2026-10-14, 03:18:39): the roster
    /// went from four to three, then `1d 97 00 00` and `1b 97` with the
    /// party's key, and no roster with you on your own.
    #[test]
    fn leaving_a_raid_clears_it() {
        use crate::combat::data_storage::PartyMember;
        let (storage, mut p) = processor();
        let member = |slot| PartyMember { slot, ..Default::default() };
        let names = ["Casamonstros", "Flechitas", "Nullception"];
        storage.set_party_roster(names.iter().zip(1..).map(|(n, s)| (n.to_string(), member(s))).collect(), true);
        let generation = storage.party_generation();
        p.parse_perfect_packet(&[0x08, 0x1d, 0x97, 0x00, 0x00]);
        assert!(storage.get_party_members().is_empty());
        assert!(storage.party_generation() > generation);
        assert!(storage.take_combat_reset_requested());
    }

    #[test]
    #[cfg(feature = "desktop")]
    fn party_requests_accepts_a_live_packet_pinned_to_a_fast_pc_clock() {
        use crate::capture::party_requests::{Pending, parse, tests::APPLICATION};

        let (_, mut processor) = processor();
        let deadline = 1_798_569_540_000;
        // The application has 24.32 s left, but this PC is 60 s fast.
        let captured_at = deadline - 24_320 + 60_000;
        processor.set_live_capture_timestamp(Some(captured_at));
        let raw = crate::clock::now_ms();
        let adjusted = crate::clock::now_ms_with_offset(-60_000);
        processor.set_override_timestamp(Some(captured_at));
        let replay = crate::clock::now_ms_with_offset(-60_000);
        processor.set_override_timestamp(None);

        assert_eq!(raw, captured_at);
        assert_eq!(adjusted, deadline - 24_320);
        assert_eq!(replay, captured_at);
        let mut pending = Pending::default();
        pending.apply(parse(APPLICATION).unwrap(), adjusted as u64);
        assert_eq!(pending.snapshot(adjusted as u64).len(), 1);
    }

    #[test]
    fn party_requests_join_and_session_reset_flow_through_packet_dispatch() {
        use crate::capture::party_requests::tests::APPLICATION;

        let (storage, mut processor) = processor();
        let now = crate::clock::now_ms();
        processor.set_override_timestamp(Some(now));
        let id = (1313_u64 << 48) | 42;
        let mut application = vec![(APPLICATION.len() + 1) as u8];
        application.extend_from_slice(APPLICATION);
        application[7..15].copy_from_slice(&id.to_le_bytes());
        let deadline_offset = application.len() - 8;
        application[deadline_offset..].copy_from_slice(&((now as u64) + 60_000).to_le_bytes());

        processor.parse_perfect_packet(&application);
        assert_eq!(storage.party_requests()[0].character_id, id);

        // A synthetic join record shaped like a roster member. Use a valid
        // world in the ID because the existing member parser checks it.
        let mut join = vec![0x35, 0x0b, 0x97, 0x0c, 5];
        join.extend((id + 1).to_le_bytes());
        join.extend([7, b'T', b'e', b's', b't', b'M', b'o', b'b']);
        join.extend([
            0x21, 0, 0, 0, 45, 0, 0, 0, 0x8f, 6, 0, 0, 1, 0x21, 5, 0x21, 5, 3,
            0x80, 0x56, 1, 0, 0, 0, 0, 0, 0, 1, 2,
        ]);
        assert!(party_join(&join).is_some());
        processor.parse_perfect_packet(&join);
        assert_eq!(storage.party_requests()[0].character_id, id);
        join[5..13].copy_from_slice(&id.to_le_bytes());
        processor.parse_perfect_packet(&join);
        assert!(storage.party_requests().is_empty());

        processor.parse_perfect_packet(&application);
        assert_eq!(storage.party_requests().len(), 1);
        processor.parse_perfect_packet(&[0x0b, 0x63, 0xe2, 3, 0x3f, 0, 0x53, 0]);
        assert!(storage.party_requests().is_empty());

        processor.parse_perfect_packet(&application);
        assert_eq!(storage.party_requests().len(), 1);
        processor.parse_perfect_packet(&[8, 0x1d, 0x97, 0, 0]);
        assert!(storage.party_requests().is_empty());

        processor.parse_perfect_packet(&application);
        assert_eq!(storage.party_requests().len(), 1);
        storage.clear_party_requests();
        assert!(storage.party_requests().is_empty());
    }

    fn processor() -> (Arc<DataStorage>, StreamProcessor) {
        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        p.set_override_timestamp(Some(1_000));
        (storage, p)
    }

    /// Judgment Thunder's extra Divine Punishment (a record ending in 7)
    /// goes to Divine Punishment, Specialty digits kept; Judgment Thunder's
    /// own hits, Divine Punishment's and every other skill keep their ids
    /// (#175).
    #[test]
    fn judgment_thunders_extra_divine_punishment_is_divine_punishment() {
        assert_eq!(hit_skill_id(17_040_257), 17_050_250);
        assert_eq!(hit_skill_id(17_040_007), 17_050_000);
        assert_eq!(hit_skill_id(17_040_250), 17_040_250, "Judgment Thunder");
        assert_eq!(hit_skill_id(17_050_250), 17_050_250, "Divine Punishment");
        assert_eq!(hit_skill_id(17_350_247), 17_350_247, "Condemnation");
        assert_eq!(hit_skill_id(12_090_243), 12_090_243, "Punishment");
        assert_eq!(hit_skill_id(30_000_007), 30_000_007);
    }

    fn skill_of(storage: &DataStorage, target: i32, actor: i32, skill: i32) -> SkillCombatData {
        storage.get_combat_snapshot()[&target].actors[&actor].skills[&(skill, false)].clone()
    }

    /// Player hits from the captures of 2026-10-04, one per flag the player
    /// side shows: the flags byte after the hit type, then the angle.
    #[test]
    fn hit_flags_are_read_from_player_records() {
        let parse = |record: &str, target: i32, actor: i32, skill: i32| {
            let (storage, mut p) = processor();
            assert!(feed(&mut p, record), "{record}");
            let s = skill_of(&storage, target, actor, skill);
            (s.total_damage, s.crit_count, s.parry_count, s.perfect_count, s.double_count, s.frontal_count)
        };
        // Flags 0x02, the target parried: 106 damage, front.
        assert_eq!(parse("e9de020600c80b9147ff003f02020002aff4b76301000000e4506a0100", 44905, 1480, 16730001), (106, 0, 1, 0, 0, 1));
        // A critical hit the target parried.
        assert_eq!(parse("fcc2010600bf6bc759d1003203020002c711c75101000000904e660100", 24956, 13759, 13720007), (102, 1, 1, 0, 0, 1));
        // Flags 0x04, Perfect, no angle.
        assert_eq!(parse("cac20406009e389147ff00e102040000aff4b76301000000a4587f0100", 74058, 7198, 16730001), (127, 0, 0, 1, 0, 0));
        // Flags 0x08, Double.
        assert_eq!(parse("bfe6020600d23310ffd6006f0208000055a2fb5302000000aa56d20e0200", 45887, 6610, 14090000), (1874, 0, 0, 0, 1, 0));
    }

    /// The flags only monsters' hits on players show in the captures of
    /// 2026-10-04 (`<target> 06 00 <actor> <skill> <uid> <hit type>`, then the
    /// plotter). The parser leaves these records out; the plotter is read
    /// the same way.
    #[test]
    fn hit_flags_of_received_hits() {
        let plotter = |record: &str, at: usize| {
            let p = read_plotter(&hex(record), at).unwrap();
            (special_damage::from_hit_flags(p.flags), p.hp, p.angle)
        };
        use SpecialDamage::*;
        // 0x01 Shield Block: 74 damage.
        assert_eq!(plotter("ca6f0600ca9804b8c112000102010002ebab530701000000904e4a0100", 13), (vec![ShieldBlock], 0, Some(2)));
        // 0x10 Iron Wall.
        assert_eq!(plotter("fe2a0600c68d03b8c112000102100002ebab530701000000904e740100", 13), (vec![IronWall], 0, Some(2)));
        // 0x20 Regeneration, 13 HP back from a hit of 68.
        assert_eq!(plotter("df7e0600a3b103b0b512000302200d02cbf84e0701000000904e440100", 13), (vec![Regeneration], 13, Some(2)));
        // 0x40 Perfect Block, with Shield Block or Parry; the hit does 1.
        assert_eq!(plotter("e9230600ee9e03e4cc120001024100021b09580701000000904e010100", 13), (vec![ShieldBlock, PerfectBlock], 0, Some(2)));
        assert_eq!(plotter("e06d0600aeb1024cba12000202420002bbc5500701000000904e010100", 13), (vec![Parry, PerfectBlock], 0, Some(2)));
    }

    /// Restoration HP is a varint: 177 takes two bytes (`b1 01`). Read as one
    /// byte, as the fixed skip did, the angle came out as Back (the `01`) and
    /// the value one varint early: the actor's scalar 10000 instead of 889.
    #[test]
    fn restoration_hp_is_a_varint() {
        let record = hex("ed080600f0ef04bab51200010220b10102b3fc4e0701000000904ef9060100");
        let p = read_plotter(&record, 13).unwrap();
        assert_eq!((p.flags, p.hp, p.hp_len, p.angle), (0x20, 177, 2, Some(2)));
        // Then 8 bytes, the scalar and the value: 177 HP is 20 % of 889, as on
        // every Regeneration hit with HP in the captures.
        let mut at = 13 + 1 + p.hp_len + 1 + 8;
        assert_eq!(try_read_varint(&record, &mut at), Some(10_000));
        assert_eq!(try_read_varint(&record, &mut at), Some(889));
        // The second two-byte record: 204 HP of 1020.
        let record = hex("ee0d0600849d03bab51200010220cc0101b3fc4e0701000000904efc070100");
        let p = read_plotter(&record, 13).unwrap();
        assert_eq!((p.hp, p.angle), (204, Some(1)));
        let mut at = 13 + 1 + p.hp_len + 1 + 8 + 2;
        assert_eq!(try_read_varint(&record, &mut at), Some(1020));
    }

    /// Hit type 1 (Miss) and 6 (Resist) records have no value. They count on
    /// the skill and leave damage, hits and targets as they were.
    #[test]
    fn misses_and_resists_count_without_damage() {
        // A Resist of Divine Punishment, the same cast (uid 5d) as a hit of
        // 1976 on the same target (2026-10-04 00:44:09).
        let (storage, mut p) = processor();
        assert!(feed(&mut p, "a8a3041400be77802a04015d02109aa06501000000dc51b80f010100"));
        assert!(!feed(&mut p, "a8a3040001be77802a04015d06139aa06501000000dc5101c9e1f5050100"));
        let s = skill_of(&storage, 70056, 15294, 17050240);
        assert_eq!((s.total_damage, s.hit_count, s.resist_count, s.miss_count), (1976, 1, 1, 0));
        assert_eq!(storage.get_combat_snapshot()[&70056].total_damage, 1976);

        // A Miss of Dimensional Control (2026-10-04 03:56:02), a skill that
        // never deals damage, after another hit of the same player.
        let miss = "e981020000899803172df9000101079d556101000000904e0100";
        let (storage, mut p) = processor();
        assert!(!feed(&mut p, miss));
        assert!(storage.get_combat_snapshot().is_empty(), "no target from a miss alone");
        let mut hit = ParsedDamagePacket::new();
        hit.set_timestamp(1_000);
        hit.set_target_id(33001);
        hit.set_actor_id(52233);
        hit.set_skill_code(16000000);
        hit.set_type(2);
        hit.set_damage(500);
        storage.append_damage(hit);
        assert!(!feed(&mut p, miss));
        let s = skill_of(&storage, 33001, 52233, 16330007);
        assert_eq!((s.total_damage, s.hit_count, s.miss_count, s.resist_count), (0, 0, 1, 0));
        assert_eq!(storage.get_combat_snapshot()[&33001].total_damage, 500);
    }

    /// A login record shaped like the one of 2026-11-12 (Global): 1,347 bytes
    /// of option data, no skill customizing, char key 4385, 350 bytes of
    /// customizing data, then entity 15532 (`ac 79`) and 4 bytes more.
    fn login_bytes(result: [u8; 2], skills: u8, tail: usize) -> Vec<u8> {
        let mut body = vec![0x53, 0x20];
        body.extend(367043369630931093i64.to_le_bytes());
        body.extend([0; 8]);
        body.extend(result);
        body.extend([0xc3, 0x0a]);
        body.extend(vec![0x11; 1347]);
        body.push(skills);
        body.extend(vec![0x22; 9 * skills as usize]);
        body.extend([0xa1, 0x22]);
        body.extend([0xde, 0x02]);
        body.extend(vec![0x33; 350]);
        body.extend([0xac, 0x79]);
        body.extend(vec![0; tail]);
        let len = body.len() as u32 + 2;
        let mut packet = vec![(len as u8) | 0x80, (len >> 7) as u8];
        packet.extend(body);
        packet
    }

    /// A login record shaped like the one of 2026-12-19 (`17 D2`): the
    /// option data's 1,495 bytes (a size, then zlib) run up to entity 8008
    /// (`c8 3e`), which ends the packet after a byte with its high bit set.
    fn december_login_bytes(cut: usize) -> Vec<u8> {
        let mut body = vec![0x17, 0xD2, 0xf0, 0x06, 0, 0, 0, 0];
        body.extend(0x0518_0000_0003_9895u64.to_le_bytes());
        body.extend([0x00, 0x01, 0xde, 0x02]);
        body.extend(vec![0x64; 368]);
        body.extend([0xd7, 0x0b, 0x4a, 0x1e, 0x00, 0x00, 0x78, 0x9c]);
        body.extend(vec![0x55; 1495 - 7]);
        body.push(0xb6);
        body.extend([0xc8, 0x3e]);
        body.truncate(body.len() - cut);
        let len = body.len() as u32 + 2;
        let mut packet = vec![(len as u8) | 0x80, (len >> 7) as u8];
        packet.extend(body);
        packet
    }

    #[test]
    fn the_december_login_record_names_you() {
        let p = december_login_bytes(0);
        assert_eq!(p.len(), 1889, "as long as the one captured");
        assert_eq!(login_record(&p), Some((0x0518_0000_0003_9895, 8008)));
        assert_eq!(login_record(&december_login_bytes(1)), None, "cut short");
        let mut other = p.clone();
        other[3] = 0xD3;
        assert_eq!(login_record(&other), None, "another opcode");
    }

    /// A login record shaped like those of 2026-12-28 and -29 (`BE 8A`): the
    /// option data's 1,527 bytes (a size, then zlib) first, then 388 bytes
    /// ending with the id twice and entity 8970 (`8a 46`).
    fn late_december_login_bytes(op: [u8; 2]) -> Vec<u8> {
        let dbid = 0x0518_0000_0003_9895u64.to_le_bytes();
        let mut body = op.to_vec();
        body.extend([0xf7, 0x0b, 0x4a, 0x1e, 0x00, 0x00, 0x78, 0x9c]);
        body.extend(vec![0x55; 1527 - 6]);
        body.extend([0x00, 0x01, 0xde, 0x02]);
        body.extend(vec![0x64; 388 - 4 - 31]);
        body.extend(dbid);
        body.extend([0; 8]);
        body.extend([0xbf, 0x20, 0x00, 0x00, 0x01]);
        body.extend(dbid);
        body.extend([0x8a, 0x46]);
        let len = body.len() as u32 + 4;
        let mut packet = vec![(len as u8) | 0x80, (len >> 7) as u8];
        packet.extend(body);
        packet
    }

    #[test]
    fn the_moved_login_record_names_you() {
        let p = late_december_login_bytes([0xBE, 0x8A]);
        assert_eq!(p.len(), 1921, "as long as the one captured");
        assert_eq!(login_record(&p), Some((0x0518_0000_0003_9895, 8970)));
        // Found by its shape: the opcode may move again.
        assert_eq!(login_record(&late_december_login_bytes([0x41, 0x97])), Some((0x0518_0000_0003_9895, 8970)));

        assert_eq!(login_record(&p[..p.len() - 1]), None, "cut short");
        let mut once = p.clone();
        once[p.len() - 30] ^= 1;
        assert_eq!(login_record(&once), None, "the two ids differ");
        let mut unzipped = p.clone();
        unzipped[10] = 0x79;
        assert_eq!(login_record(&unzipped), None, "no zlib header up front");
        let mut no_mark = p.clone();
        no_mark[p.len() - 11] = 0;
        assert_eq!(login_record(&no_mark), None, "no 01 before the id");
    }

    /// A login record shaped like the 30 December patch's (`65 43`): the id,
    /// 01, entity 2340 (`a4 12`), ten zero bytes, the id again, then the rest
    /// with the zlib option data at byte 395, 1,919 bytes in all.
    fn id_first_login_bytes(op: [u8; 2]) -> Vec<u8> {
        let dbid = 0x0518_0000_0003_9895u64.to_le_bytes();
        let mut body = op.to_vec();
        body.extend(dbid);
        body.extend([0x01, 0xa4, 0x12]);
        body.extend([0; 10]);
        body.extend(dbid);
        body.extend([0x00, 0x00, 0x00, 0x00, 0xde, 0x02, 0x0c, 0x64, 0x64]);
        body.extend(vec![0x64; 347]);
        body.extend([0xf7, 0x0b, 0x4a, 0x1e, 0x00, 0x00, 0x78, 0x9c]);
        body.extend(vec![0x55; 1522]);
        let len = body.len() as u32 + 4;
        let mut packet = vec![(len as u8) | 0x80, (len >> 7) as u8];
        packet.extend(body);
        packet
    }

    #[test]
    fn the_login_record_of_the_30_december_patch_names_you() {
        let p = id_first_login_bytes([0x65, 0x43]);
        assert_eq!(p.len(), 1919, "as long as the one captured");
        assert_eq!(login_record(&p), Some((0x0518_0000_0003_9895, 2340)));
        // Found by its shape: the opcode may move again.
        assert_eq!(login_record(&id_first_login_bytes([0x41, 0x97])), Some((0x0518_0000_0003_9895, 2340)));

        let mut other = p.clone();
        other[25] ^= 1;
        assert_eq!(login_record(&other), None, "the two ids differ");
        let mut gap = p.clone();
        gap[17] = 7;
        assert_eq!(login_record(&gap), None, "not ten zero bytes between them");
        let mut no_mark = p.clone();
        no_mark[12] = 0x02;
        assert_eq!(login_record(&no_mark), None, "no 01 after the id");
        let mut no_server = p.clone();
        no_server[10] = 0;
        no_server[11] = 0;
        assert_eq!(login_record(&no_server), None, "no server id in the id's top bits");
        assert_eq!(login_record(&p[..60]), None, "no option data after them");
        let mut unzipped = p.clone();
        let z = p.windows(2).position(|w| w == [0x78, 0x9c]).unwrap();
        assert_eq!(z, 395);
        unzipped[z] = 0x79;
        assert_eq!(login_record(&unzipped), None, "no zlib header after them");
    }

    /// A Dimensional Invasion opening (2026-11-13 20:30 UTC+8): its 3-minute
    /// entry window.
    #[test]
    fn a_timed_event_reads_as_a_log_line() {
        let line = timed_event(&hex("20016003a5aa070131e2e2d4a101000031e2e2d4a101000051a1e5d4a1010000")).unwrap();
        assert!(line.starts_with("Dimensional Invasion (Elyos) 120101 kind 3 state 1:"), "{line}");
        assert!(line.contains("2026-11-13 12:30:01 UTC") && line.ends_with("2026-11-13 12:33:01 UTC"), "{line}");
        assert_eq!(timed_event(&hex("0d0160003d9f06008004d8d4a1010000")).map(|l| l.starts_with("Shugo Festival (Elyos) 110013")), Some(false));
    }

    /// Dungeon states of a 600071 run (2026-10-09) and the Shugo Festival's
    /// (2026-11-12): entered, running with its 60-minute limit, cleared.
    #[test]
    fn dungeon_states_read_as_the_game_sends_them() {
        let run = |s: &str| dungeon_state(&hex(s)).map(|r| (r.content, r.state, r.time, r.deadline));
        assert_eq!(run("1700610728090001e1afea21a10100000000000000000000"), Some((600_071, 1, 1_791_570_391_009, 0)));
        let (_, state, start, deadline) = run("1700610728090002d105eb21a101000051f42122a1010000").unwrap();
        assert_eq!((state, deadline - start), (2, 60 * 60 * 1000), "a 60-minute run");
        let (_, state, cleared, _) = run("1700610728090003a0e3f121a1010000600bfb21a1010000").unwrap();
        assert_eq!((state, cleared - start), (3, 449_999), "cleared in 7.5 minutes");
        assert_eq!(run("170061c32a02000246c2f41ea10100000000000000000000"), Some((142_019, 2, 1_791_520_719_430, 0)));
        assert_eq!(run("1700614ba10700037acd12d0a1010000a26d13d0a1010000").map(|r| (r.0, r.1)), Some((500_043, 3)));
        assert_eq!(run("1700614ba1070003"), None, "cut short");
        assert_eq!(run("170062c32a02000246c2f41ea10100000000000000000000"), None, "another opcode");
    }

    /// The move to the Shugo Festival's server (2026-11-12, Global).
    #[test]
    fn a_server_move_names_the_new_server() {
        let packet = hex("1d1636ef100e3139332e3230322e3131322e38311034304c45effdbb1850");
        assert_eq!(server_move(&packet), Some(("193.202.112.81".into(), 13328)));
        assert_eq!(server_move(&hex("1d1636ef100e3139332e3230322e3131322e3831")), None, "cut short");
        assert_eq!(server_move(&hex("0d1636ef1003616263100000")), None, "not an address");
    }

    #[test]
    fn a_login_start_is_63_e2_and_five_bytes() {
        assert!(login_start(&[0x0B, 0x63, 0xE2, 0x03, 0x3F, 0x00, 0x53, 0x00]));
        assert!(login_start(&[0x0B, 0x63, 0xE2, 0x03, 0x3C, 0x00, 0x50, 0x00]), "#213's");
        assert!(!login_start(&[0x0C, 0x63, 0xE2, 0x03, 0x3F, 0x00, 0x53, 0x00, 0x00]));
        assert!(!login_start(&[0x0B, 0x62, 0xE2, 0x03, 0x3F, 0x00, 0x53, 0x00]));
    }

    #[test]
    fn a_login_record_names_you() {
        let id = |p: &[u8]| login_record(p).map(|(_, id)| id);
        assert_eq!(login_record(&login_bytes([0, 0], 0, 4)), Some((367_043_369_630_931_093, 15532)));
        assert_eq!(id(&login_bytes([0, 0], 2, 0)), Some(15532), "skill entries are skipped");
        assert_eq!(id(&login_bytes([1, 0], 0, 4)), None, "a failed login");
        assert_eq!(id(&login_bytes([0, 0], 0, 40)), None, "not the layout");
        let mut cut = login_bytes([0, 0], 0, 4);
        cut.truncate(400);
        assert_eq!(login_record(&cut), None);

        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        storage.set_local_identity_from_game(4451, Some("Naicha".into()));
        p.parse_perfect_packet(&login_bytes([0, 0], 0, 4));
        assert_eq!(storage.local_player_id(), Some(15532));
        assert_eq!(storage.local_character_name(), None, "the self record names this one");
    }

    /// Map loads from a live capture (2026-10-04): into Fire Temple, a
    /// teleport inside it, then out to World_L_A.
    #[test]
    fn only_a_map_load_into_the_open_world_ends_the_dungeon() {
        let storage = Arc::new(DataStorage::new());
        let p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let load = |s: &str| p.parse_map_load_packet(&hex(s));
        storage.set_current_dungeon(600021);
        load("34213601000000d52709003b1a350000000000f7e646460d7fb0c60080b045409da54200000000000000000000004f0000");
        load("34213602000000d5270900d74c390000000000a8f805c610861245008036453ccd24c204000000000000000000004f0000");
        assert_eq!(storage.current_dungeon_id(), 600021);
        load("34213601000000f2030000dd7f3c00000000006868d047d0c62c470098da46fa63284300000000000000000000004f0000");
        assert_eq!(storage.current_dungeon_id(), 0);
        // The party stays together and its roster is sent again, still naming
        // the dungeon it was for: the player is still in the open world.
        storage.set_current_dungeon(600021);
        assert_eq!(storage.current_dungeon_id(), 0, "a roster after leaving does not bring the dungeon back");
        // Back in: the load names the instance.
        load("34213601000000d52709003b1a350000000000f7e646460d7fb0c60080b045409da54200000000000000000000004f0000");
        assert_eq!(storage.current_dungeon_id(), 600021);
    }

    #[test]
    fn world_layers_are_open_world_and_seals_are_not() {
        use crate::combat::data_storage::is_open_world_map;
        assert!(is_open_world_map(1010), "World_L_A");
        assert!(is_open_world_map(101021), "a layer of World_L_A");
        assert!(!is_open_world_map(310051), "Seal_Verteron_051");
        assert!(!is_open_world_map(600021), "Fire_Temple_Easy");
        assert!(!is_open_world_map(999_999_999), "unknown map");
    }

    #[test]
    fn another_players_spirit_is_linked_at_spawn_by_its_caster() {
        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        // `41 36 <47324> <mask, kind 0x1F> … <caster anchor> <6332>`, no parent_key, no name.
        let mut spirit = vec![0x41, 0x36, 0xdc, 0xf1, 0x02, 0x1f, 0x10, 0x00, 0xc6];
        spirit.extend([0x22; 24]);
        spirit.extend([0x80, 0x75, 0xd5, 0x2a, 0xbb, 0x03, 0x00, 0x00, 0xbc, 0x31, 0x0c, 0x02]);
        assert!(p.parse_summon_spawn_at(&spirit, 2));
        assert_eq!(storage.get_summon_data().get(&47324), Some(&6332));

        // A mob's caster field is no owner.
        let mut mob = spirit.clone();
        mob[2] = 0xdd;
        mob[5] = 0x0c;
        assert!(!p.parse_summon_spawn_at(&mob, 2));
        assert!(!storage.is_summon(47325));
    }

    #[test]
    fn a_monsters_summon_is_not_the_player_its_spawn_names() {
        let storage = Arc::new(DataStorage::new());
        let npcs = NpcLookup::new();
        npcs.load_from_json(r#"{"2920063":{"name":"Blazing Totem","isBoss":false},"2920149":{"name":"Wind Spirit","isBoss":false}}"#);
        let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(npcs));
        // A player, the one the totem burns.
        storage.append_nickname_authoritative(3640, "Abcd");
        let mut hit = ParsedDamagePacket::new();
        hit.set_actor_id(3640);
        hit.set_target_id(900);
        hit.set_skill_code(11_010_000);
        hit.set_damage(100);
        storage.append_damage(hit);
        // Blazing Totem 51395 (2920063) from the scarecrow capture of
        // 2026-10-05, the name it carries made up: kind 0x1C, the u16 mask's
        // name field naming the player, then the NPC code.
        let spawn = |id: &str, code: &str| {
            let mut b = hex("4136");
            b.extend(hex(id));
            b.extend(hex("1c00010441626364"));
            b.extend(hex(code));
            b.extend(hex("0000020e6ccdc607af014800089b46a0411d43d46f0103030000000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000006011101819698"));
            b.extend(hex("00ffffffffffffffff8075d52abb030000c3910301020e6ccdc607af014800089b460676700000001e00000000"));
            b
        };
        assert!(!p.parse_summon_spawn_at(&spawn("c39103", "7f8e2c"), 2));
        assert!(!storage.is_summon(51395));
        let mut burn = ParsedDamagePacket::new();
        burn.set_actor_id(51395);
        burn.set_target_id(3640);
        burn.set_skill_code(1_200_012);
        burn.set_damage(1);
        burn.set_dot(true);
        burn.set_timestamp(2_000);
        storage.append_damage(burn);
        assert!(storage.get_heal_snapshot().is_empty(), "its Burn on the player is no healing");

        // A spirit's spawn naming its player still links.
        assert!(p.parse_summon_spawn_at(&spawn("c49103", "d58e2c"), 2));
        assert_eq!(storage.get_summon_data().get(&51396), Some(&3640));
    }

    #[test]
    fn a_sorcerers_ground_spell_is_linked_to_its_caster() {
        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        let varint = |mut v: u32| {
            let mut out = Vec::new();
            loop {
                let byte = (v & 0x7F) as u8;
                v >>= 7;
                if v == 0 {
                    out.push(byte);
                    return out;
                }
                out.push(byte | 0x80);
            }
        };
        // A Bittercold Wind spawn built from its fields: kind 0x1F, a buff
        // block cast by the spell itself, and its caster after `07 02 06`.
        let storm = |id: u32, caster: u32| {
            let mut b = vec![0x41, 0x36];
            b.extend(varint(id));
            b.extend([0x1F, 0x00, 0x00]); // kind, no inline name
            b.extend(&2_920_011u32.to_le_bytes()[..3]); // NPC code
            b.extend([0x00, 0x40, 0x02]);
            for v in [1500.0f32, -2500.0, 120.0] {
                b.extend(v.to_le_bytes()); // position
            }
            b.push(0x01);
            b.extend(varint(4777)); // HP
            b.extend(varint(4777)); // max HP
            b.extend([0u8; 40]);
            b.extend([0x06, 0x01]); // one abnormal
            b.push(0x11);
            b.extend(varint(1));
            b.extend(10_000_001u32.to_le_bytes());
            b.extend((-1i64).to_le_bytes());
            b.extend(4_102_412_400_000i64.to_le_bytes());
            b.extend(varint(id)); // cast by the spell itself
            b.extend([0x01, 0x02]);
            for v in [100.0f32, 200.0, 300.0] {
                b.extend(v.to_le_bytes());
            }
            b.extend([0x07, 0x02, 0x06]);
            b.extend(caster.to_le_bytes());
            b.extend([0x02, 0xCD, 0x00, 0x28, 0x00]);
            b
        };
        assert!(p.parse_summon_spawn_at(&storm(21_001, 2_600), 2));
        assert_eq!(storage.get_summon_data().get(&21_001), Some(&2_600));

        // A marker naming the spell itself, or a mob, links nothing.
        assert!(!p.parse_summon_spawn_at(&storm(21_002, 21_002), 2));
        storage.append_mob(30000, 1);
        assert!(!p.parse_summon_spawn_at(&storm(21_003, 30_000), 2));
        assert!(!storage.is_summon(21_002) && !storage.is_summon(21_003));

        // Some spawns carry `07 02 01` instead of `07 02 06`.
        let mut other = storm(21_004, 191);
        let m = other.windows(3).position(|w| w == [0x07, 0x02, 0x06]).unwrap();
        other[m + 2] = 0x01;
        assert!(p.parse_summon_spawn_at(&other, 2));
        assert_eq!(storage.get_summon_data().get(&21_004), Some(&191));
    }

    /// A party member whose spawn the meter missed is named by their pet's
    /// spawn, which carries the owner's name and id together. From a
    /// dungeon run (2026-10-09) replayed from just before the last boss: a
    /// Ranger's pet (`0x5F`) named her a second in, two minutes before her
    /// own spawn. Names, legion and ids are stand-ins; entity 1480 has been
    /// fighting entity 22567, the boss, whose spawn was missed too.
    #[test]
    fn a_pets_spawn_names_its_owner() {
        let (storage, mut p) = processor();
        assert!(feed(&mut p, "a7b0010600c80b9147ff003f02020002aff4b76301000000e4506a0100"));
        assert!(storage.get_nickname(1480).is_none());

        // The boss's mechanic (`0x1F`), named after the player it targets,
        // with the boss in its caster field: no name for the boss.
        let mechanic = hex(concat!(
            "4136a582011f000108",
            "4861776b65796531", // "Hawkeye1"
            "968f2c0040024fbd66c6c86b804600a05345600d7d43f3b301c0ee6dc0ee6d640000006400000000",
            "00000000000000000000000000000090650000000000000100000000000000000000000000000000",
            "000000010602110181969800ffffffffffffffff8075d52abb030000a5820101044fbd66c6c86b80",
            "4600a05345110284969800ffffffffffffffff8075d52abb030000a58201014fbd66c6c86b804600",
            "a05345070206",
            "27580000", // caster field: 22567
            "002500000000",
        ));
        p.parse_summon_spawn_at(&mechanic, 2);
        assert!(storage.get_nickname(22567).is_none());
        assert!(storage.get_nickname(1480).is_none());

        // The pet: owner 1480 as its parent_key and in its caster field.
        let pet = |id: &str, owner_name: &str| {
            let mut b = hex(&format!("4136{id}5f000108"));
            b.extend(owner_name.as_bytes());
            b.extend(hex(concat!(
                "ac902c00000200c46ac600043f460030524524e90b437e6301f73ef73efc090000fc090000000000",
                "00000000000000000018f0010064000000f04902000100000000000000a08601000000000000e204",
                "000101110181969800ffffffffffffffff8075d52abb030000b4c601010200c46ac600043f460030",
                "5245070206",
                "c8050000", // owner: 1480, the caster field and the parent_key
                "ad01000000000f0905",
                "4775696c64", // legion "Guild"
                "02000000000000000000000000000000000002cd0096000000d000340100002600000000",
            )));
            b
        };
        assert!(p.parse_summon_spawn_at(&pet("b4c601", "Hawkeye1"), 2));
        assert_eq!(storage.get_summon_data().get(&25396), Some(&1480));
        assert_eq!(storage.get_nickname(1480).as_deref(), Some("Hawkeye1"));

        // A name the game stated is kept.
        storage.append_nickname_authoritative(1480, "Bowmaster");
        assert!(p.parse_summon_spawn_at(&pet("b5c601", "Hawkeye1"), 2));
        assert_eq!(storage.get_nickname(1480).as_deref(), Some("Bowmaster"));
    }

    #[test]
    fn names_are_one_to_twelve_letters_or_digits_in_any_script() {
        for name in ["A", "é", "あ", "ApexZ", "Amber1", "Zoë", "Ñandú", "さくら", "桜子", "전사", "Abcdefghijkl"] {
            assert_eq!(exact_name(name.as_bytes()).as_deref(), Some(name), "{name}");
        }
        for field in [
            &b"Abcdefghijklm"[..], // 13 characters
            b"12345",              // no letter
            b"Apex Z",
            b"ApexZ\x06",
            b"\x05ApexZ",
            b"",
            &[0xC3][..], // cut-off UTF-8
        ] {
            assert_eq!(exact_name(field), None, "{field:?}");
        }
    }

    #[test]
    fn an_id_is_read_whole_not_from_its_last_byte() {
        // 13978 = 9A 6D; the 6D alone is 109 and must not win (issue #10).
        assert_eq!(varint_ending_at(&[0x01, 0x9A, 0x6D, 0xE2, 0x07], 3, 0, 100..=99_999), Some(13978));
        // 14957 = ED 74, a loot owner (2026-10-04).
        assert_eq!(varint_ending_at(&[0x01, 0xED, 0x74, 0x18, 0x05], 3, 0, 100..=99_999), Some(14957));
        // A small id is still one byte.
        assert_eq!(varint_ending_at(&[0x01, 0x6D, 0xE2, 0x07], 2, 0, 100..=99_999), Some(109));
        // 8765 = BD 44: 44 alone is 68, below range.
        assert_eq!(varint_ending_at(&[0x01, 0xBD, 0x44, 0xE2, 0x07], 3, 0, 100..=99_999), Some(8765));
    }

    /// The start of a self record from a live capture (2026-10-04): Naicha,
    /// entity 14957 (`ed 74`), server 1304 (`18 05`), class 30 = Cleric, a
    /// byte, level 28. The rest of the record is not needed and not kept.
    #[test]
    fn the_self_record_says_your_server_class_and_level() {
        let storage = Arc::new(DataStorage::new());
        let processor = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        let hex = "3336ed745e91c12837064e616963686118051e000000011c0000007f0100007f0100001c000000d002040000000000";
        let record: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        processor.scan_masked_identity(&record);
        let me = storage.local_profile();
        assert_eq!(me.name.as_deref(), Some("Naicha"));
        assert_eq!(storage.local_player_id(), Some(14957));
        assert_eq!((me.server_id, me.class, me.level), (1304, Some(crate::entity::job_class::JobClass::Cleric), Some(28)));
        assert_eq!(me.gear_score, Some(383));
    }

    /// The start of another self record (2026-10-11): Nullception, server
    /// 2312, level 45, gear score 2040 as the character sheet showed it.
    #[test]
    fn the_self_record_says_your_gear_score() {
        let storage = Arc::new(DataStorage::new());
        let processor = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        let record = hex("3336ef295fa1c128370b4e756c6c63657074696f6e080924000000022d000000f8070000f80700002d000000");
        processor.scan_masked_identity(&record);
        let me = storage.local_profile();
        assert_eq!(me.name.as_deref(), Some("Nullception"));
        assert_eq!((me.server_id, me.level, me.gear_score), (2312, Some(45), Some(2040)));
    }

    /// Nully's self record (2026-10-16 21:56): its start, then its end, where
    /// the combat power is (27,564, as the character sheet showed it).
    #[test]
    fn the_self_record_says_your_combat_power() {
        let storage = Arc::new(DataStorage::new());
        let processor = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        let record = hex(concat!(
            "3336a91d5f81c12837054e756c6c790809200000000223000000aa010000aa01000023000000",
            "047c45a1010000000000aaa024000220050000000000000000000000000000000000000000000000000000000000000000",
            "ac6b000000000000ac6b0000000000000501790002000003000004000005000005011900020000030000040000050000",
            "010300000001000000",
        ));
        processor.scan_masked_identity(&record);
        let me = storage.local_profile();
        assert_eq!(me.name.as_deref(), Some("Nully"));
        assert_eq!((me.level, me.gear_score, me.combat_power), (Some(35), Some(426), Some(27_564)));
    }

    #[test]
    fn a_boss_hp_past_two_to_the_31_is_read_and_kept() {
        // Triton for ten on KR/TW since 2026-11-11: 2,714,400,000 HP. Read in
        // 32 bits it came out negative and was dropped.
        let bytes = hex("80eaa98e0a");
        let v = read_varint64(&bytes, 0);
        assert_eq!((v.value, v.length), (2_714_400_000, 5));
        assert_eq!(read_varint64(&bytes[..4], 0).length, 0);
        let storage = Arc::new(DataStorage::new());
        storage.append_mob_hp(25_839, 2_714_400_000);
        storage.set_mob_current_hp(25_839, 2_500_000_000);
        assert_eq!(storage.get_mob_hp(25_839), Some(2_714_400_000));
        assert_eq!(storage.get_mob_current_hp(25_839), Some(2_500_000_000));
    }

    #[test]
    fn the_gear_score_update_is_read() {
        // 2026-11-28 12:23:06: 1,656 with a piece off, the highest 1,702.
        let packet = hex("0e1d5678060000a6060000");
        assert_eq!(gear_score_update(&packet), Some(1656));
        let mut above = packet.clone();
        above[3] = 0xa7; // 1,703: above the highest
        assert_eq!(gear_score_update(&above), None);
        assert_eq!(gear_score_update(&packet[..10]), None);
    }

    #[test]
    fn the_combat_power_update_is_read() {
        // 2026-11-28: 111,758 after a soulbind line came off, highest 111,769.
        let packet = hex("1656368eb401000000000099b4010000000000");
        assert_eq!(combat_power_update(&packet), Some(111_758));
        assert_eq!(combat_power_update(&packet[..18]), None);
        let mut other = packet.clone();
        other[2] = 0x37;
        assert_eq!(combat_power_update(&other), None);
    }

    /// The end of Nullception's self record while in a legion (2026-10-14):
    /// its name sits before the combat power (100,387; the next u64 is
    /// 100,687), and the entries after it also match once more further on,
    /// with numbers too large to be one.
    #[test]
    fn the_combat_power_is_found_by_what_follows_it() {
        let tail = hex(concat!(
            "0000000321f4cb1fae9901000000000090010000ffbedf3fa1010000b959c03ba10100002005055241594f550000000001",
            "2005000000000000000000000000000000000000000004000000000000000000000023880100000000004f890100000000",
            "0005019a01020000032400040000050000050112010200000327000400000500000501000000300000000200000002000000",
            "030000000400000004000000020000000500000002000000",
        ));
        assert_eq!(self_combat_power(&tail), Some(100_387));
        assert_eq!(self_combat_power(&tail[..40]), None);
    }

    /// Two frames from a capture (2026-10-06 18:12:55): a `2a 37` record that
    /// ends `44 36 33 7c 42 17 40`, then a mob spawn whose length is `8f 01`.
    /// Read on across the frame end, that is a player record for entity 51
    /// (`33`) with mask2 `8f` and the one-byte name `01 41`, "A".
    fn record_cut_by_its_frame() -> Vec<u8> {
        hex(concat!(
            "1b2a37e880011d034a065afad1bff9d53a4436337c421740",
            "8f014136efb4031c000064902c0000026b519247339aa5c700540a4600d78b3fc7000107076400000064",
            "000000000000000000000000000000000000006400000064000000010000000000000000000000000000",
            "00000000000601110181969800ffffffffffffffff8075d52abb030000efb40301026b519247339aa5c7",
            "00540a46063ed40000002900000000",
        ))
    }

    #[test]
    fn a_record_ends_with_its_frame() {
        let stream = record_cut_by_its_frame();
        let mut bundle = vec![0xFF, 0xFF];
        bundle.extend_from_slice(&(stream.len() as u32).to_le_bytes());
        bundle.extend_from_slice(&lz4_flex::compress(&stream));
        let len = crate::capture::framing::length_value(bundle.len());
        let mut bundled = vec![(len as u8) | 0x80, (len >> 7) as u8];
        bundled.extend_from_slice(&bundle);
        for (how, bytes) in [("in the stream", stream), ("in a bundle", bundled)] {
            let (storage, mut p) = processor();
            p.consume_stream(&bytes);
            assert_eq!(storage.get_nickname(51), None, "{how}");
            // The spawn after it is still read: a mob, code 2920548.
            assert_eq!(storage.mob_code(55919), Some(2_920_548), "{how}");
        }
    }

    /// Four `1d 37` records from a capture (2026-10-05 17:42:14). The second
    /// ends `33 36 33 36`; its last `33 36`, then the third record's length
    /// byte and bytes, read as a self record for entity 16 with a two-letter
    /// name, and the meter took entity 16 for you.
    #[test]
    fn a_self_record_needs_your_server_and_class() {
        let (storage, mut p) = processor();
        p.consume_stream(&hex(
            "101d37f5282703ab13e776e776111d37fc792f031557ff33363336101d37a3132703c6b679be97bc111d37ab262f032250d8722f722f",
        ));
        assert_eq!(storage.local_player_id(), None);
        assert_eq!(storage.get_nickname(16), None);
    }

    /// `4A 36` records, sent about your own stats and no one else's, move the
    /// local player onto the entity they name when the self record that
    /// should have done it was missed. The packet's shape is from a player's
    /// log (2026-10-09), its entity id replaced.
    #[test]
    fn own_stats_records_name_the_local_entity() {
        let storage = Arc::new(DataStorage::new());
        let mut p = StreamProcessor::new(storage.clone(), Arc::new(SkillLookup::new()), Arc::new(NpcLookup::new()));
        storage.set_local_identity_from_game(5100, Some("Mine".into()));
        let record = hex("114A36B8300A0000020050165636"); // entity 6200
        p.consume_stream(&[record.clone(), record.clone()].concat());
        assert_eq!(storage.local_player_id(), Some(5100), "two records are not enough");
        p.consume_stream(&record);
        assert_eq!(storage.local_player_id(), Some(6200));
        assert!(storage.local_id_from_scope());
        assert_eq!(storage.get_nickname(6200), None);
    }

    /// A Sorcerer on Ventus (server 1305) killing a mob, from a player's log
    /// (2026-10-01): `04 8d <mob> <4 bytes> <owner 1454> <server 1305> <name>
    /// <server name>`. The server id used to be matched only as `E0 07` /
    /// `E2 07`, so this owner never got a name. (Whether the name is then bound
    /// depends on 1454 having been seen in combat; `identity_replay` covers that.)
    #[test]
    fn kill_record_names_its_owner_on_any_server() {
        let processor = StreamProcessor::new(
            Arc::new(DataStorage::new()),
            Arc::new(SkillLookup::new()),
            Arc::new(NpcLookup::new()),
        );
        let record = [
            &[0x04, 0x8d, 0xec, 0xde, 0x02, 0x72, 0x28, 0xe9, 0x00, 0xae, 0x0b, 0x19, 0x05, 0x05][..],
            b"ApexZ",
            &[0x06],
            b"Ventus",
            &[0x01, 0x00, 0x00, 0x00],
        ]
        .concat();
        assert!(processor.scan_for_embedded_04_8d(&record));

        // The same record with a name that runs into the next field is not one.
        let mut garbled = record.clone();
        garbled[13] = 0x07;
        assert!(!processor.scan_for_embedded_04_8d(&garbled));
    }

    /// Players under entity 100 (#210): a killer that was entity 45 for an
    /// Abyss fight (server 1506), and a victim that was entity 54. Both
    /// records were skipped, and the kills and assists on them lost.
    #[test]
    fn kill_records_with_ids_under_100() {
        let kill = |victim: &[u8], owner: &[u8]| {
            [&[0x04, 0x8d][..], victim, &[0x57, 0x5f, 0xe1, 0x00], owner, &[0xe2, 0x05, 0x06], b"Killer", &[0x08], b"MyLegion", &[0x01, 0x00]]
                .concat()
        };
        let by_45 = ownership_records(&kill(&[0xec, 0x08], &[0x2d]));
        assert_eq!(by_45.len(), 1);
        assert_eq!((by_45[0].summon_id, by_45[0].owner_id, by_45[0].server_id), (1132, 45, 1506));
        assert_eq!(by_45[0].name, "Killer");

        let of_54 = ownership_records(&kill(&[0x36], &[0xbe, 0x7c]));
        assert_eq!(of_54.len(), 1);
        assert_eq!((of_54[0].summon_id, of_54[0].owner_id), (54, 15934));

        // Still nothing when the name doesn't fit, small ids or not.
        let mut garbled = kill(&[0x36], &[0x0c]);
        garbled[10] = 0x30;
        assert!(ownership_records(&garbled).is_empty());
    }

    // ===== Stagger gauge (05 E0), from the solo capture of 2026-10-22 =====
    //
    // Frames as the server sent them, with their length; `d8 29` is the
    // player (Templar, entity 5336), `fb aa 03` Transcendent Bakarma (54651),
    // `b3 c0 01` the first miniboss (24627).

    const BAKARMA: i32 = 54651;
    const MINIBOSS: i32 = 24627;
    const PLAYER: i32 = 5336;
    const BAKARMA_SPAWN: &str = "8f024136fbaa030c220047412300000200d89f47001ca2c6004c38460000874300c001c0cf24c0cf24640000006400000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000604110181969800ffffffffffffffff8075d52abb030000fbaa03013000d89f47001ca2c6004c3846110284969800ffffffffffffffff8075d52abb030000fbaa030100d89f47001ca2c6004c38461103bc060000ffffffffffffffff8075d52abb030000fbaa030100d89f47001ca2c6004c38461106d6010000ffffffffffffffff8075d52abb030000fbaa030100d89f47001ca2c6004c384601002d00000003012800000028000000437253c900";
    const MINIBOSS_SPAWN: &str = "e9014136b3c0010c22000341230000028b6cccc64de0044600c8d7c50098b24300fe01e0a712e0a712640000006400000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000603110181969800ffffffffffffffff8075d52abb030000b3c00101288b6cccc64de0044600c8d7c5110284969800ffffffffffffffff8075d52abb030000b3c001018b6cccc64de0044600c8d7c51103bc060000ffffffffffffffff8075d52abb030000b3c001018b6cccc64de0044600c8d7c501002d000000030196000000960000000e7253c500";
    /// Shield Smite on the miniboss: its hit and the two entries of the same
    /// hit with no value.
    const SHIELD_SMITE: [&str; 3] = [
        "270438b3c0012600d829f4a2b8006a02000002432e1f48020000009e55e3290196040200",
        "1f0438b3c0010000d829f4a2b8006a02462e1f48020000009e550200",
        "1f0438b3c0010000d829f4a2b8006a02472e1f48020000009e550200",
    ];

    /// Each frame its own `consume_stream`, 10 ms apart from `from_ms`.
    fn stream(p: &mut StreamProcessor, from_ms: i64, frames: &[&str]) {
        stream_frames(p, from_ms, &frames.iter().map(|f| hex(f)).collect::<Vec<_>>());
    }

    fn stream_frames(p: &mut StreamProcessor, from_ms: i64, frames: &[Vec<u8>]) {
        for (i, f) in frames.iter().enumerate() {
            p.set_override_timestamp(Some(from_ms + 10 * i as i64));
            assert_eq!(p.consume_stream(f), f.len(), "{f:02x?}");
        }
    }

    /// `frame` with its actor (the player, `d8 29` at `at`) made 5352.
    fn by_5352(frame: &str, at: usize) -> Vec<u8> {
        let mut f = hex(frame);
        assert_eq!(f[at], 0xd8);
        f[at] = 0xe8;
        f
    }

    /// Every stagger window with a deduction, times as captured.
    fn stagger(storage: &DataStorage) -> Vec<StaggerWindow> {
        storage.fight_stagger(0, i64::MAX)
    }

    fn hits(w: &StaggerWindow) -> Vec<(i32, i32, u32)> {
        w.hits.iter().map(|h| (h.actor, h.skill, h.value)).collect()
    }

    #[test]
    fn a_stagger_gauge_record_is_read_to_its_last_byte() {
        assert_eq!(
            stagger_gauge_record(&hex("1405e0fbaa030301280000000500000002")),
            Some(StaggerRecord::Gauge { entity: BAKARMA, max: 40, rest: 5, status: 2 })
        );
        assert_eq!(stagger_gauge_record(&hex("0c05e0b3c001000302")), Some(StaggerRecord::Break { entity: MINIBOSS }));
        assert_eq!(stagger_gauge_record(&hex("1405e0fbaa0303012800000005000000")), None, "cut short");
        assert_eq!(stagger_gauge_record(&hex("1505e0fbaa03030128000000050000000200")), None, "a byte too many");
        assert_eq!(stagger_gauge_record(&hex("0c05e0b3c001000303")), None);
    }

    /// Bakarma's gauge coming on at its phase (status `03`, then `02`), a
    /// Vicious Strike that takes nothing, Punishment taking 35, then the wipe:
    /// back to full with no break, 5 short.
    #[test]
    fn bakarma_wipe_punishment_takes_35_and_the_window_misses_by_5() {
        let (storage, mut p) = processor();
        stream(&mut p, 10_000, &[
            "1405e0fbaa030301280000002800000003",
            "1405e0fbaa030301280000002800000002",
            "270438fbaa032600d8296443b70006020000011b539647010000009e55c21001d3010100",
            "250438fbaa030600d829837bb800090200000147e90f48020000009e55d487020200",
            "1f0438fbaa030000d829837bb800090248e90f48020000009e550200",
            "1f0438fbaa030000d829837bb800090249e90f48020000009e550200",
            "1405e0fbaa030301280000000500000002",
            "1405e0fbaa030301280000002800000000",
            "1405e0fbaa030301280000002800000001",
        ]);
        let windows = stagger(&storage);
        assert_eq!(windows.len(), 1);
        let w = &windows[0];
        assert_eq!((w.entity, w.max), (BAKARMA, 40));
        assert_eq!(hits(w), vec![(PLAYER, 12090243, 35)], "Vicious Strike took nothing");
        assert_eq!(w.result, Outcome::Missed);
        assert_eq!(w.missing, 5);
        assert!(!w.incomplete);
        assert_eq!(w.start, 10_000, "the window opened with the first record (status 03)");
        assert_eq!(w.end, 10_070, "the reset");
        assert_eq!(w.hits[0].t, 10_030, "when Punishment hit");
        assert_eq!(storage.stagger_gauge(BAKARMA), Some((40, 40)));
    }

    /// The four groups on the first miniboss, each after the update before it
    /// in the capture (which sets the gauge's value), each its own test.
    #[test]
    fn miniboss_shield_smite_takes_10() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &["1405e0b3c0010301960000005500000002"]);
        stream(&mut p, 100, &SHIELD_SMITE);
        stream(&mut p, 200, &["1405e0b3c0010301960000004b00000002"]);
        assert_eq!(hits(&stagger(&storage)[0]), vec![(PLAYER, 12100340, 10)]);
    }

    #[test]
    fn miniboss_pummel_takes_3() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[
            "1405e0b3c0010301960000002d00000002",
            "240438b3c0010600d829ccb7b7007a03040002aba4c347010000009e55f30f0100",
            "1f0438b3c0010000d829ccb7b7007a02ada4c347010000009e550100",
            "1405e0b3c0010301960000002a00000002",
        ]);
        assert_eq!(hits(&stagger(&storage)[0]), vec![(PLAYER, 12040140, 3)]);
    }

    #[test]
    fn miniboss_punishing_strike_takes_5() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[
            "1405e0b3c0010301960000000e00000002",
            "240438b3c0010600d829ec05b80086030000022b29e247010000009e55d0300100",
            "1f0438b3c0010000d829ec05b80086022d29e247010000009e550100",
            "1405e0b3c0010301960000000900000002",
        ]);
        assert_eq!(hits(&stagger(&storage)[0]), vec![(PLAYER, 12060140, 5)]);
    }

    #[test]
    fn miniboss_annihilate_breaks_it_at_9_and_the_refill_takes_nothing() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[
            "1405e0b3c0010301960000000900000002",
            "280438b3c0012600d82934b0bb008802000002445b5049010000009e55dfb30101fc110100",
            "1f0438b3c0010000d82934b0bb008802465b5049010000009e550100",
            "1f0438b3c0010000d82934b0bb008802475b5049010000009e550100",
            "0c05e0b3c001000302",
            "1405e0b3c0010301960000009600000002",
        ]);
        let windows = stagger(&storage);
        assert_eq!(windows.len(), 1);
        assert_eq!(hits(&windows[0]), vec![(PLAYER, 12300340, 9)]);
        assert_eq!(windows[0].result, Outcome::Break);
        assert_eq!(windows[0].missing, 0);
        assert_eq!(storage.stagger_gauge(MINIBOSS), Some((150, 150)));
        assert!(storage.stagger_open_window(MINIBOSS).is_none(), "refilled, no window yet");
    }

    #[test]
    fn a_bosss_spawn_carries_its_gauge_in_its_last_15_bytes() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[BAKARMA_SPAWN, MINIBOSS_SPAWN]);
        assert_eq!(storage.stagger_gauge(BAKARMA), Some((40, 40)));
        assert_eq!(storage.stagger_gauge(MINIBOSS), Some((150, 150)));
        assert!(storage.stagger_open_window(BAKARMA).is_none(), "a spawn opens no window");

        // The same spawn without that ending has no gauge.
        let mut cut = hex(BAKARMA_SPAWN);
        cut.truncate(cut.len() - 15);
        assert_eq!(spawn_stagger_gauge(&cut), None);
        assert_eq!(spawn_stagger_gauge(&hex(SHIELD_SMITE[0])), None);
        assert_eq!(spawn_stagger_gauge(&hex(MINIBOSS_SPAWN)), Some((150, 150)));
    }

    /// The miniboss's first stagger hit comes before its first update (Taunt
    /// took 150 to 130): only its spawn says it started at 150.
    #[test]
    fn the_first_deduction_counts_from_the_spawns_value() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[MINIBOSS_SPAWN]);
        stream(&mut p, 100, &SHIELD_SMITE);
        stream(&mut p, 200, &["1405e0b3c0010301960000008c00000002"]);
        let windows = stagger(&storage);
        assert_eq!(hits(&windows[0]), vec![(PLAYER, 12100340, 10)]);
        assert!(!windows[0].incomplete);
        assert_eq!(windows[0].start, 200, "opened by its first deduction");
    }

    /// Without the spawn the first update only sets the gauge's value: what
    /// was taken before it is lost, and the window says so.
    #[test]
    fn without_the_spawn_the_first_update_sets_the_value_and_the_window_is_incomplete() {
        let (storage, mut p) = processor();
        stream(&mut p, 100, &SHIELD_SMITE);
        stream(&mut p, 200, &["1405e0b3c0010301960000008c00000002"]);
        assert!(stagger(&storage).is_empty(), "no deduction");
        let open = storage.stagger_open_window(MINIBOSS).expect("open");
        assert!(open.incomplete && open.hits.is_empty());
        // What follows counts, in that incomplete window.
        stream(&mut p, 300, &SHIELD_SMITE);
        stream(&mut p, 400, &["1405e0b3c0010301960000008200000002"]);
        let windows = stagger(&storage);
        assert_eq!(hits(&windows[0]), vec![(PLAYER, 12100340, 10)]);
        assert!(windows[0].incomplete);
    }

    /// A Punishment DoT tick (`05 38`) on Bakarma, 3519 from the player.
    const PUNISHMENT_TICK: &str = "130538fbaa0302d8290040e00f48bf1b";

    #[test]
    fn a_dot_tick_does_not_take_a_hits_deduction_but_takes_one_with_none() {
        let (storage, mut p) = processor();
        p.set_dot_skill_ids(HashSet::from([12_090_000]));
        let other = by_5352(PUNISHMENT_TICK, 7);
        stream(&mut p, 0, &[BAKARMA_SPAWN, "1405e0fbaa030301280000002800000002"]);
        stream_frames(&mut p, 100, &[
            hex("250438fbaa030600d829837bb800090200000147e90f48020000009e55d487020200"),
            other.clone(),
            hex("1405e0fbaa030301280000000500000002"),
        ]);
        stream_frames(&mut p, 200, &[other, hex("1405e0fbaa030301280000000400000002")]);
        let windows = stagger(&storage);
        assert_eq!(hits(&windows[0]), vec![(PLAYER, 12090243, 35), (5352, 12090000, 1)]);
        assert!(windows[0].hits.iter().all(|h| !h.ambiguous));
    }

    #[test]
    fn another_actors_hit_since_the_last_update_makes_it_ambiguous() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[MINIBOSS_SPAWN]);
        stream_frames(&mut p, 100, &[
            by_5352(SHIELD_SMITE[0], 8),
            hex(SHIELD_SMITE[0]),
            hex("1405e0b3c0010301960000008c00000002"),
        ]);
        let windows = stagger(&storage);
        assert_eq!(hits(&windows[0]), vec![(PLAYER, 12100340, 10)]);
        assert!(windows[0].hits[0].ambiguous);
    }

    #[test]
    fn a_summons_stagger_is_its_owners() {
        let (storage, mut p) = processor();
        storage.register_confirmed_summon_by_id(5352, PLAYER);
        stream(&mut p, 0, &[MINIBOSS_SPAWN]);
        stream_frames(&mut p, 100, &[by_5352(SHIELD_SMITE[0], 8), hex("1405e0b3c0010301960000008c00000002")]);
        assert_eq!(hits(&stagger(&storage)[0]), vec![(PLAYER, 12100340, 10)]);
    }

    #[test]
    fn a_deduction_with_no_hit_is_unknowns() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[MINIBOSS_SPAWN, "1405e0b3c0010301960000008c00000002"]);
        assert_eq!(hits(&stagger(&storage)[0]), vec![(0, 0, 10)]);
    }

    /// Shaman Kumbahum (entity 51518, `be 92 03`), 2026-10-22: in one bundle
    /// Poach (player 12205, `ad 5f`) with three entries of its own and no
    /// value, then a Punishing Benediction proc, then the gauge 104 to 94.
    /// The 10 are Poach's: the proc has no entries of its own.
    #[test]
    fn a_proc_between_the_hit_and_the_update_does_not_take_its_stagger() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[
            "1405e0be92030301960000006800000002",
            "260438be92032600ad5f5d17b90021020000024be94c48010000009e55c810012f0100",
            "1f0438be92030000ad5f5d17b90021024ce94c48010000009e550100",
            "1f0438be92030000ad5f5d17b90021024ee94c48010000009e550100",
            "1f0438be92030000ad5f5d17b90021024fe94c48010000009e550100",
            "240438be92030600ad5f913ec2002202000002af70e04b010000009e55aa070100",
            "1405e0be92030301960000005e00000002",
        ]);
        assert_eq!(hits(&stagger(&storage)[0]), vec![(12205, 12130141, 10)]);
    }

    /// Enhanced Harcon (entity 65183, `9f fd 03`), 2026-10-22, a party of
    /// five: a Punishing Benediction proc, Judgment (Templar 9348, `84 49`)
    /// with an entry of its own, a Chanter's hit (10868, `f4 54`) with one,
    /// then the gauge 947 to 942 and 940. In turn: Judgment 5, as solo, and
    /// the Chanter 2.
    #[test]
    fn a_partys_hits_take_the_updates_after_them_in_turn() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[
            "1405e09ffd030301b0040000b303000002",
            "2404389ffd0306008449913ec2001d02000002af70e04b01000000ee64990a0100",
            "2404389ffd0306008449d4c5ba001c03040002db46f54801000000ee6494640100",
            "1f04389ffd0300008449d4c5ba001c02dc46f54801000000ee640100",
            "2c04389ffd032600f454b66c13012a020800020629966b01000000ee64ad990103aa0faa0faa0f0100",
            "1f04389ffd030000f454b66c13012a020729966b01000000ee640100",
            "1405e09ffd030301b0040000ae03000002",
            "1405e09ffd030301b0040000ac03000002",
        ]);
        let w = &stagger(&storage)[0];
        assert_eq!(hits(w), vec![(9348, 12240340, 5), (10868, 18050230, 2)]);
        assert!(w.hits.iter().all(|h| !h.ambiguous));
    }

    /// TCP does not respect the server's blocks: the hit and the update can
    /// come in two reads.
    #[test]
    fn a_hit_and_its_update_in_two_reads() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[MINIBOSS_SPAWN]);
        let block: Vec<u8> = SHIELD_SMITE.iter().flat_map(|f| hex(f)).collect();
        assert_eq!(p.consume_stream(&block), block.len());
        let update = hex("1405e0b3c0010301960000008c00000002");
        assert_eq!(p.consume_stream(&update[..5]), 0, "a frame still arriving");
        assert_eq!(p.consume_stream(&update), update.len());
        assert_eq!(hits(&stagger(&storage)[0]), vec![(PLAYER, 12100340, 10)]);
    }

    #[test]
    fn a_bosss_death_misses_its_open_window() {
        let (storage, mut p) = processor();
        stream(&mut p, 0, &[MINIBOSS_SPAWN]);
        stream(&mut p, 100, &SHIELD_SMITE);
        stream(&mut p, 200, &["1405e0b3c0010301960000008c00000002"]);
        p.set_override_timestamp(Some(5_000));
        storage.mark_entity_dead(MINIBOSS);
        let w = &stagger(&storage)[0];
        assert_eq!((w.result, w.missing, w.end), (Outcome::Missed, 140, 5_000));
        assert_eq!(w.ended, End::Death);
        assert_eq!(storage.stagger_gauge(MINIBOSS), None);
    }
}
