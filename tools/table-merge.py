"""Add what a new game client has to the meter's NPC, skill, buff and dungeon data.

    python tools/table-merge.py <TW Table folder> [<Global Table folder>]

Reads the extracted client tables (NpcData, Skill, SkillAbnormal, Dungeon and
L10N; Aion2DataExtractor). Only adds: ids already in src/data keep their names
and flags, so the hand-made overrides stay (isBoss flips, our English).
Verified final-boss overrides are reapplied after every NPC import.

- NPCs: every named NPC not yet listed, a boss when its NpcSubType is
  HeroMonster or RvRHeroMonster (what 1,376 of our 1,395 boss flags say).
  New dungeon bosses are linked by the patterns the listed ones follow:
  NightMare_<Boss>_<NN> is Nightmare (200003) Level NN; *_G_<n> dungeons are
  Transcendence Stage n; a boss named after a dungeon's map
  (M_PD_<Map>_..., difficulty by suffix) is that dungeon's.
- Skills and buffs: the name of every id not yet listed.
- Dungeons: names of new party dungeons and raids; tiers and final bosses in
  dungeon_bosses.json as its note describes.
Korean, English and Traditional Chinese come from the TW client; Simplified
is converted from Traditional; de/es/fr/ja/pt/ru from the Global client's
text where it has the key, else English.
"""

import json
import pathlib
import re
import sys

import opencc

ROOT = pathlib.Path(__file__).resolve().parents[1]
DATA = ROOT / "src" / "data"
I18N = DATA / "i18n"
TW = pathlib.Path(sys.argv[1])
GLOBAL = pathlib.Path(sys.argv[2]) if len(sys.argv) > 2 else None
LANGS = ["de", "en", "es", "fr", "ja", "ko", "pt", "ru", "zh-Hans", "zh-Hant"]
GLOBAL_DIRS = {"de": "de-DE", "es": "es-ES", "fr": "fr-FR", "ja": "ja-JP", "pt": "pt-BR", "ru": "ru-RU"}
t2s = opencc.OpenCC("t2s")


def table(name):
    return json.loads((TW / f"{name}.json").read_text(encoding="utf-8"))["Properties"]["Data"]


def global_table(name):
    path = GLOBAL / f"{name}.json" if GLOBAL else None
    return json.loads(path.read_text(encoding="utf-8"))["Properties"]["Data"] if path and path.is_file() else []


def l10n(folder, lang):
    path = folder / "L10N" / lang / "L10NString.json"
    return json.loads(path.read_text(encoding="utf-8"))["Entries"] if path.is_file() else {}


TEXT = {"en": l10n(TW, "en-US"), "ko": l10n(TW, "ko-KR"), "zh-Hant": l10n(TW, "zh-TW")}
for lang, d in GLOBAL_DIRS.items():
    TEXT[lang] = l10n(GLOBAL, d) if GLOBAL else {}


def usable(s):
    return isinstance(s, str) and s.strip() and not re.fullmatch(r"\?+|None|\[DNT\].*", s.strip())


def texts(key):
    """The text of an L10N key in every language, or None without English."""
    en = TEXT["en"].get(key)
    if not usable(en):
        return None
    out = {"en": en.strip()}
    for lang in ("ko", "zh-Hant", *GLOBAL_DIRS):
        v = TEXT[lang].get(key)
        out[lang] = v.strip() if usable(v) else out["en"]
    out["zh-Hans"] = t2s.convert(out["zh-Hant"])
    return out


def load(path):
    raw = path.read_text(encoding="utf-8")
    return json.loads(raw), ("\r\n" if "\r\n" in raw else "\n"), raw.endswith("\n")


def save(path, data, nl, trailing, indent=2):
    text = json.dumps(data, ensure_ascii=False, indent=indent).replace("\n", nl)
    path.write_text(text + (nl if trailing else ""), encoding="utf-8", newline="")


def by_id(d):
    return dict(sorted(d.items(), key=lambda kv: int(kv[0])))


# --- dungeons ---------------------------------------------------------------
dungeons = table("Dungeon")
dungeon_by_name = {r["Name"]: r for r in dungeons}
DIFFICULTY = {"EDungeonDifficulty::Easy": "exploration", "EDungeonDifficulty::Normal": "normal",
              "EDungeonDifficulty::Advanced": "hard", "EDungeonDifficulty::Hard": "hard"}
# Raids (Abyssal Forge: Ludra) name their modes Easy/Normal/Hard/Challenge, not
# Exploration/Conquest: the UI's dungeon.difficulty.raid* labels.
RAID_DIFFICULTY = {"EDungeonDifficulty::Easy": "raidEasy", "EDungeonDifficulty::Normal": "raidNormal",
                   "EDungeonDifficulty::Advanced": "raidHard", "EDungeonDifficulty::Hard": "raidHard"}
dungeon_files = {lang: load(I18N / "dungeons" / f"{lang}.json") for lang in ("en", "ko", "zh-Hans", "zh-Hant")}
added_dungeons = []
for r in dungeons:
    raid = r["DungeonType"] == "EDungeonType::Raid"
    if r["DungeonType"] != "EDungeonType::Party" and not raid:
        continue
    did = str(r["ID"]["Value"])
    if did in dungeon_files["en"][0]:
        continue
    names = texts("String_" + r["Title"]["Key"] + "_body")
    if not names:
        continue
    for lang, (d, _, _) in dungeon_files.items():
        entry = {"name": names[lang]}
        if raid:
            if r["DungeonDifficulty"] in RAID_DIFFICULTY:
                entry["difficulty"] = RAID_DIFFICULTY[r["DungeonDifficulty"]]
        elif r["DungeonDifficulty"] in DIFFICULTY and not re.search(r"_G_\d+$", r["Name"]):
            entry["difficulty"] = DIFFICULTY[r["DungeonDifficulty"]]
        d[did] = entry
    added_dungeons.append(did)
for lang, (d, nl, tr) in dungeon_files.items():
    save(I18N / "dungeons" / f"{lang}.json", by_id(d), nl, tr)

bosses_path = DATA / "dungeon_bosses.json"
bosses, b_nl, b_tr = load(bosses_path)
# Verified last encounters by instance. Named Grade 2 NPCs can be earlier
# encounters, so these instances use exact NPC IDs, including phase variants.
FINAL_BOSS_OVERRIDES = {
    600081: (2301038,),  # Abyssal Forge Easy
    600082: (2301014,),  # Abyssal Forge Normal
    600083: (2300290,),  # Abyssal Forge Hard
    # The MapEvent's last objective is Afflicted Bakarma's (KillSpawner
    # CradleNihility_Single_Boss_1 = 2301301), after Multiverse Veltiras and
    # Solemn Valkan; uploaded runs end there too (340 of 344 in 600121).
    600121: (2301301,),  # Cradle of Nihility Exploration: Afflicted Bakarma
    600122: (2311301,),  # Cradle of Nihility Conquest [Normal]
    600123: (2321301,),  # Cradle of Nihility Conquest [Hard]
    600084: (2301079,),  # Abyssal Forge Challenge (KR/TW)
    620011: (2301208,),  # Corroded Decontamination Facility Normal
    620021: (2301060, 2301061),  # Chalice of Muspel Hard
    620022: (2301090, 2301091),  # Chalice of Muspel Normal
    620023: (2301180, 2301181),  # Chalice of Muspel Easy
    # TW client 2026-12-26: the last "Defeat" of each map's MapEvent list
    # (L10N String_STR_MapEvent_<Map>_<n>), as it is Kaldrix's for Muspel.
    600182: (2300369,),  # Void Arkanis Normal: Unleashed Armonix
    600183: (2300472,),  # Void Arkanis Hard
    610090: (2300710,),  # Frostwind Canyon Stage 1: Khirka the Glacier
    610091: (2300724,),  # Frostwind Canyon Stage 2
    610092: (2300738,),  # Frostwind Canyon Stage 3
    620025: (2301113, 2301115),  # Snowfield of Sorrow Advanced: Deltras
    620026: (2301143, 2301145),  # Snowfield of Sorrow Normal
    620027: (2301163, 2301165),  # Snowfield of Sorrow Easy
    # The last required kill objective of each instance's MapEvent (TW client
    # 2026-12-26: Data/MapEvent, a KillSpawner's NPCs from the map's MapData),
    # where the named Grade 2 fallback marked other bosses or none. Uploaded
    # runs end on the same boss wherever there are any (a2tools.app,
    # 2026-12-27). Ascension Trial: Dodori and Duduri take turns by week.
    600002: (2310171, 2310172, 2310173, 2310174,),  # Krao Cave exploration: Ultimate Berk
    600003: (2300172, 2300173, 2300174, 2330171,),  # Krao Cave: Ultimate Berk
    600004: (2320171, 2320172, 2320173, 2320174,),  # Krao Cave hard: Ultimate Berk
    600011: (2310218,),  # Urugugu Canyon: Divine Auldor
    600013: (2320218,),  # Urugugu Canyon: Divine Auldor
    600021: (2310371,),  # Fire Temple: Kromede's Desire
    600023: (2320371,),  # Fire Temple: Kromede's Desire
    600025: (2350315,),  # Fire Temple normal: Kromede's Desire
    600031: (2310471,),  # Draupnir: Transcendent Bakarma
    600033: (2320471,),  # Draupnir: Transcendent Bakarma
    600041: (2300509,),  # Dying Dramata's Nest: Decaying Durvati
    600042: (2310509,),  # Dying Dramata's Nest: Decaying Durvati
    600051: (2300601,),  # Deus Research Base: Atiel
    600071: (2310812,),  # Vakron Sky Island: Vakron
    600073: (2320812,),  # Vakron Sky Island: Vakron
    600074: (2300582,),  # Vakron Sky Island normal: Vakron
    600084: (2301079,),  # Sanctuary: Eternal Ludra
    600091: (2310910,),  # Ferocious Horn Den exploration: Ferocious Horn Nuakum
    600093: (2320910,),  # Ferocious Horn Den hard: Ferocious Horn Nuakum
    600131: (2301403,),  # Hall of Illusion exploration: Nathara
    600132: (2311403,),  # Hall of Illusion normal: Nathara
    600133: (2321403,),  # Hall of Illusion hard: Nathara
    600141: (2300188,),  # Azure Breath Island exploration: Awakened Alturadon
    600142: (2300200,),  # Azure Breath Island normal: Awakened Alturadon
    600143: (2300243,),  # Azure Breath Island hard: Awakened Alturadon
    600144: (2301603,),  # Dungeon Exploration: Basilus the False
    600145: (2301703,),  # Dungeon Conquest [Normal]: Basilus the False
    600146: (2301723,),  # Dungeon Conquest [Hard]: Basilus the False
    600161: (2300407,),  # Consumed Deus Research Base exploration: Prideful Atiel
    600162: (2301748,),  # Consumed Deus Research Base normal: Prideful Atiel
    600163: (2300481,),  # Consumed Deus Research Base hard: Prideful Atiel
    600192: (2300948,),  # Fanatical Urugugu Canyon normal: Resurrected Auldor
    600193: (2300970,),  # Fanatical Urugugu Canyon hard: Resurrected Auldor
    610010: (2301501,),  # Submerged Life Temple: Submerged Emon
    610011: (2300000,),  # Submerged Life Temple: Submerged Emon
    610012: (2300015,),  # Submerged Life Temple: Submerged Emon
    610013: (2300030,),  # Submerged Life Temple: Submerged Emon
    610014: (2300045,),  # Submerged Life Temple: Submerged Emon
    610015: (2300060,),  # Submerged Life Temple: Submerged Emon
    610016: (2300075,),  # Submerged Life Temple: Submerged Emon
    610017: (2300090,),  # Submerged Life Temple: Submerged Emon
    610018: (2300116,),  # Submerged Life Temple: Submerged Emon
    610019: (2300131,),  # Submerged Life Temple: Submerged Emon
    610020: (2300261,),  # Mirror of Scarlet Desire: Kromede's Desolation
    610021: (2300317,),  # Mirror of Scarlet Desire: Kromede's Desolation
    610022: (2300336,),  # Mirror of Scarlet Desire: Kromede's Desolation
    610023: (2300355,),  # Mirror of Scarlet Desire: Kromede's Desolation
    610030: (2300436,),  # Noiran's Hidden Legacy: Askran
    610031: (2300439,),  # Noiran's Hidden Legacy: Askran
    610032: (2300442,),  # Noiran's Hidden Legacy: Askran
    610033: (2300445,),  # Noiran's Hidden Legacy: Askran
    610044: (2300155,),  # Dying Dramata's Nest hard: Decaying Durvati
    610070: (2300475,),  # Abyssal Horn Den: Gargaum
    610071: (2300493,),  # Abyssal Horn Den: Gargaum
    610072: (2300529,),  # Abyssal Horn Den: Gargaum
    610073: (2300546,),  # Abyssal Horn Den: Gargaum
    610110: (2300792,),  # Eracus Ruins: Tyrant Ulmar
    610111: (2300890,),  # Eracus Ruins: Tyrant Ulmar
    610112: (2300924,),  # Eracus Ruins: Tyrant Ulmar
    910031: (2701853, 2701854),  # Ascension Trial Easy: Featherstorm Duduri / Watchful Raptor Dodori
    910032: (2701841, 2701842),  # Ascension Trial Normal: Featherstorm Duduri / Watchful Raptor Dodori
    910033: (2701829, 2701830),  # Ascension Trial Hard: Featherstorm Duduri / Watchful Raptor Dodori
    910034: (2701774, 2701788),  # Ascension Trial Extreme: Featherstorm Duduri / Watchful Raptor Dodori
}
# Bosses listed before their dungeon was (named, never linked): link them
# when it comes. Chalice of Muspel Easy (MusphelHolyGrail_03, TW client
# 2026-12-26) has the next numbers of the other modes' bosses: statues
# _05/_06, Iscariel _03, Kaldrix _05/_06 (Hard 620021 _01/_02, Normal 620022
# _03/_04).
LATE_LINKS = {
    620023: ("Sanctuary", "Easy", (2301175, 2301179, 2301180, 2301181, 2301187)),
}
for r in dungeons:
    m = re.search(r"PartyDungeon_(\d+)Tier", r.get("PartDungeonTier") or "")
    if m and str(r["ID"]["Value"]) not in bosses["tiers"]:
        bosses["tiers"][str(r["ID"]["Value"])] = int(m.group(1))
bosses["tiers"] = by_id(bosses["tiers"])
# Raids: every Dungeon row of DungeonType Raid (Ludra's Easy came 2026-11-18).
for r in dungeons:
    if r["DungeonType"] == "EDungeonType::Raid" and r["ID"]["Value"] not in bosses["raids"]:
        bosses["raids"].append(r["ID"]["Value"])
bosses["raids"].sort()

# --- NPCs -------------------------------------------------------------------
npc_files = {lang: load(I18N / "npcs" / f"{lang}.json") for lang in LANGS}
listed = npc_files["en"][0]
# Localised category and tier words, as the listed entries have them.
words = {}
for nid, e in listed.items():
    for field in ("category", "tier"):
        if e.get(field):
            for lang in LANGS:
                other = npc_files[lang][0].get(nid, {}).get(field)
                if other:
                    words.setdefault((field, e[field]), {}).setdefault(lang, other)


# Transcendence stages as the game numbers them: PartyDungeonLevel's
# DungeonLevel per instance (a group's Stage 1-4, DeusCenter_G_01/03/06/09 in
# Korea and Taiwan), not the _G_ suffix. The TW client's first: Korea's and
# Taiwan's stages, which Global's were too before its Season 2 patch
# (2026-12-16; the frontend's STAGE_RENUMBERING has Global's from then). Then
# Global's for instances only it lists. Test_01 holds unused rows, and an
# instance listed at several levels (KraoCave_G_01 as 1-20) has no one stage.
def stage_levels():
    levels = {}
    for rows, dungeon_rows in ((table("PartyDungeonLevel"), dungeons), (global_table("PartyDungeonLevel"), global_table("Dungeon"))):
        ids = {r["Name"]: r["ID"]["Value"] for r in dungeon_rows}
        seen = {}
        for r in rows:
            if r["Group"] != "Test_01" and r["DungeonName"] in ids:
                seen.setdefault(ids[r["DungeonName"]], set()).add(r["DungeonLevel"])
        for did, found in seen.items():
            if len(found) == 1 and did not in levels:
                levels[did] = found.pop()
    return levels


STAGE_LEVELS = stage_levels()
# Transcendence instances by name: the TW client's, then those only Global
# lists in a stage group (DeadDramataNest_G_01-10, Global's ten-stage Dying
# Dramata's Nest, 600043-600049 and 610041-610043).
stage_dungeon_by_name = {r["Name"]: r for r in global_table("Dungeon") if r["ID"]["Value"] in STAGE_LEVELS} | dungeon_by_name
# Maps an internal name shortens: M_PD_DDN_Durbati_01_Grade1 is DeadDramataNest_G_01's.
MAP_ALIASES = {"DDN": "DeadDramataNest"}


def link(name):
    """(dungeon id, category, tier) for a new boss, from its internal name."""
    m = re.match(r"NightMare_.+_(\d{3})$", name)
    if m and 1 <= int(m.group(1)) <= 10:
        return 200003, "Nightmare", f"Level {int(m.group(1))}"
    m = re.match(r"M_PD_([A-Za-z]+)_.*?_Grade(\d+)$", name)
    if m:
        prefix = MAP_ALIASES.get(m.group(1), m.group(1))
        for dname, r in stage_dungeon_by_name.items():
            if dname.startswith(prefix) and dname.endswith(f"_G_{int(m.group(2)):02d}"):
                return r["ID"]["Value"], "Transcendence", f"Stage {int(m.group(2))}"
    # A mode named after the dungeon (M_PD_ReforgedAbyss_Easy_...: Ludra's
    # Easy, 2026-11-18); a raid's bosses are Sanctuary bosses, as the listed are.
    m = re.match(r"M_PD_([A-Za-z]+)_(Easy|Normal|Hard|Chal)_", name)
    if m and f"{m.group(1)}_{m.group(2)}" in dungeon_by_name:
        r = dungeon_by_name[f"{m.group(1)}_{m.group(2)}"]
        return r["ID"]["Value"], "Sanctuary" if r["DungeonType"] == "EDungeonType::Raid" else "Dungeon", None
    m = re.match(r"M_PD_([A-Za-z]+)_.*?(_Hard|_hard|_T_01)?$", name)
    if m:
        suffix = {"_Hard": "Hard", "_hard": "Hard", "_T_01": "T_01"}.get(m.group(2) or "", "Normal")
        prefix = m.group(1)
        for key in (f"{prefix}_{suffix}", f"{prefix}_{suffix}".replace("Fire_T_01", "Fire_Temple_T_01")):
            if key in dungeon_by_name:
                r = dungeon_by_name[key]
                return r["ID"]["Value"], "Sanctuary" if r["DungeonType"] == "EDungeonType::Raid" else "Dungeon", None
        if prefix == "Fire" and suffix == "T_01" and "Fire_Temple_T_01" in dungeon_by_name:
            return dungeon_by_name["Fire_Temple_T_01"]["ID"]["Value"], "Dungeon", None
    return None


added_npcs = linked = 0
for r in table("NpcData"):
    nid = str(r["ID"]["Value"])
    if nid in listed:
        continue
    names = texts("String_" + r["Desc"]["Key"] + "_body")
    if not names:
        continue
    boss = r.get("NpcSubType") in ("ENpcSubType::HeroMonster", "ENpcSubType::RvRHeroMonster")
    where = link(r["Name"]) if boss else None
    for lang in LANGS:
        entry = {"name": names[lang], "isBoss": boss}
        if where:
            did, category, tier = where
            entry["category"] = words.get(("category", category), {}).get(lang, category)
            if tier:
                entry["tier"] = words.get(("tier", tier), {}).get(lang, tier)
            entry["dungeonId"] = did
        npc_files[lang][0][nid] = entry
    added_npcs += 1
    if where:
        linked += 1
        if r.get("Grade") == 2 and r.get("bNamed") and where[1] in ("Dungeon", "Sanctuary") and r["ID"]["Value"] not in bosses["finalBosses"]:
            bosses["finalBosses"].append(r["ID"]["Value"])
for did, (category, tier, ids) in LATE_LINKS.items():
    for nid in map(str, ids):
        for lang in LANGS:
            entry = npc_files[lang][0].get(nid)
            if entry is None or entry.get("dungeonId"):
                continue
            entry["category"] = words.get(("category", category), {}).get(lang, category)
            entry["tier"] = words.get(("tier", tier), {}).get(lang, tier)
            entry["dungeonId"] = did
# Transcendence bosses listed before their stage was (SunkenTemple_G_05-08,
# Korea's and Taiwan's second Submerged Life Temple, 610014-610017): linked
# once the stage is in PartyDungeonLevel; and a raid's bosses listed before
# their mode was (Ludra's Challenge, ReforgedAbyss_Chal 600084: its fights
# counted as open world, so History kept them only for a known you). The
# tier is set below.
late_stage_links = 0
for r in table("NpcData"):
    nid = str(r["ID"]["Value"])
    if nid not in listed or listed[nid].get("dungeonId"):
        continue
    if r.get("NpcSubType") not in ("ENpcSubType::HeroMonster", "ENpcSubType::RvRHeroMonster"):
        continue
    where = link(r["Name"])
    stage = bool(where) and where[1] == "Transcendence" and where[0] in STAGE_LEVELS
    raid = bool(where) and where[1] == "Sanctuary" and listed[nid].get("category") == "Sanctuary"
    if not stage and not raid:
        continue
    for lang in LANGS:
        entry = npc_files[lang][0].get(nid)
        if entry is not None:
            entry["category"] = words.get(("category", where[1]), {}).get(lang, where[1])
            entry["dungeonId"] = where[0]
    late_stage_links += 1
for lang, (d, nl, tr) in npc_files.items():
    save(I18N / "npcs" / f"{lang}.json", by_id(d), nl, tr)
# Apply the overrides to both existing entries and candidates added above.
finals = set(bosses["finalBosses"])
finals.difference_update(
    int(nid) for nid, entry in listed.items()
    if entry.get("dungeonId") in FINAL_BOSS_OVERRIDES
)
for ids in FINAL_BOSS_OVERRIDES.values():
    finals.update(ids)
bosses["finalBosses"] = sorted(finals)
save(bosses_path, bosses, b_nl, b_tr, indent=1)

# --- skills and buffs ---------------------------------------------------------
def merge_names(kind, rows, key_of, order):
    files = {lang: load(I18N / kind / f"{lang}.json") for lang in LANGS if (I18N / kind / f"{lang}.json").is_file()}
    added = 0
    for r in rows:
        rid = str(r["ID"]["Value"])
        if rid in files["en"][0]:
            continue
        names = texts(key_of(r))
        if not names:
            continue
        for lang, (d, _, _) in files.items():
            d[rid] = names[lang]
        added += 1
    for lang, (d, nl, tr) in files.items():
        save(I18N / kind / f"{lang}.json", order(d), nl, tr)
    return added


added_skills = merge_names("skills", table("Skill"),
                           lambda r: "SkillString_" + str(r["SkillString_Key"]) + "_skill_name",
                           lambda d: dict(sorted(d.items())))
added_buffs = merge_names("abnormals", table("SkillAbnormal"),
                          lambda r: "SkillAbnormalString_" + str(r.get("SkillAbnormalString_Key") or "") + "_desc_name",
                          lambda d: dict(sorted(d.items())))

print(f"dungeons +{len(added_dungeons)} {added_dungeons}")
print(f"npcs +{added_npcs} ({linked} linked to a dungeon), finalBosses {len(bosses['finalBosses'])}")
print(f"skills +{added_skills}, buffs +{added_buffs}")


# --- Transcendence and Sanctuary tiers ----------------------------------------
# One rule each, from the dungeon the boss is in: Transcendence is "Stage" with
# the stage the game gives the instance (STAGE_LEVELS: DeusCenter_G_06 is
# Stage 3), else its _G_ grade (Noiran's 610031, no longer listed: Stage 2
# until 2026-11-11, when _G_03 took its place), Sanctuary the dungeon's
# difficulty. A dungeon the client no longer lists
# keeps what it had (Abyssal Forge Hard, 600083).
STAGE = {"de": "Stufe {n}", "en": "Stage {n}", "es": "Fase {n}", "fr": "Niveau {n}", "ja": "{n}段階",
         "ko": "{n}단계", "pt": "Etapa {n}", "ru": "Этап {n}", "zh-Hans": "第{n}阶段", "zh-Hant": "第{n}階段"}
LEVELS = {
    "Easy": {"de": "Leicht", "en": "Easy", "es": "Fácil", "fr": "Facile", "ja": "簡単", "ko": "쉬움", "pt": "Fácil",
             "ru": "Лёгкий", "zh-Hans": "简单", "zh-Hant": "簡單"},
    "Normal": {"de": "Mittel", "en": "Normal", "es": "Normal", "fr": "Normal", "ja": "普通", "ko": "보통", "pt": "Médio",
               "ru": "Средний", "zh-Hans": "普通", "zh-Hant": "普通"},
    "Hard": {"de": "Schwer", "en": "Hard", "es": "Difícil", "fr": "Difficile", "ja": "難しい", "ko": "어려움", "pt": "Difícil",
             "ru": "Сложный", "zh-Hans": "困难", "zh-Hant": "困難"},
    "Challenge": {"de": "Herausforderung", "en": "Challenge", "es": "Desafío", "fr": "Défi", "ja": "チャレンジ",
                  "ko": "챌린지", "pt": "Desafio", "ru": "Испытания", "zh-Hans": "挑战", "zh-Hant": "挑戰"},
}
# Ludra's Challenge (ReforgedAbyss_Chal, DungeonDifficulty None): the game's word.
LEVELS["Challenge"] = texts("String_UI_PARTYDUNGEON_RAID_DIFFICULTY_CHALLENGE_body") or {lang: "Challenge" for lang in LANGS}
LEVEL_OF = {"EDungeonDifficulty::Easy": "Easy", "EDungeonDifficulty::Normal": "Normal",
            "EDungeonDifficulty::Advanced": "Hard", "EDungeonDifficulty::Hard": "Hard"}
# Sanctuaries the TW client doesn't list: Abyssal Forge Hard (Ludra Hard, Global)
# and Challenge (2026-12-16 TW: its NPCs are there, its Dungeon row didn't extract).
KNOWN_LEVELS = {600083: "Hard", 600084: "Challenge"}
dungeon_by_id = {r["ID"]["Value"]: r for r in dungeons}
npc_rows = {r["ID"]["Value"]: r for r in table("NpcData")}
npc_files = {lang: load(I18N / "npcs" / f"{lang}.json") for lang in LANGS}
# Transcendence in each language as most of its bosses have it: some were
# listed with the English word where the Global client had no text for them
# (Noiran's Hidden Legacy, Korea and Taiwan only).
category_word = {}
for lang in LANGS:
    counts = {}
    for nid, e in npc_files["en"][0].items():
        word = (npc_files[lang][0].get(nid) or {}).get("category")
        if e.get("category") == "Transcendence" and word and (lang == "en" or word != "Transcendence"):
            counts[word] = counts.get(word, 0) + 1
    category_word[lang] = max(counts, key=counts.get) if counts else "Transcendence"
retiered = recategorised = 0
for nid, e in npc_files["en"][0].items():
    category, did = e.get("category"), e.get("dungeonId")
    if category not in ("Transcendence", "Sanctuary") or not did:
        continue
    row = dungeon_by_id.get(did)
    tier = None
    if category == "Transcendence" and did in STAGE_LEVELS:
        tier = ("stage", STAGE_LEVELS[did])
    elif category == "Transcendence":
        m = re.search(r"_G_(\d+)$", row["Name"]) if row else None
        m = m or re.search(r"_Grade(\d+)$", (npc_rows.get(int(nid)) or {}).get("Name", ""))
        if m:
            tier = ("stage", int(m.group(1)))
    elif row and row["Name"].endswith("_Chal"):
        tier = ("level", "Challenge")
    elif row and row.get("DungeonDifficulty") in LEVEL_OF:
        tier = ("level", LEVEL_OF[row["DungeonDifficulty"]])
    elif did in KNOWN_LEVELS:
        tier = ("level", KNOWN_LEVELS[did])
    elif e.get("tier") in LEVELS:
        tier = ("level", e["tier"])
    if not tier:
        continue
    for lang in LANGS:
        entry = npc_files[lang][0].get(nid)
        if entry is None:
            continue
        word = STAGE[lang].format(n=tier[1]) if tier[0] == "stage" else LEVELS[tier[1]][lang]
        if entry.get("tier") != word:
            entry["tier"] = word
            retiered += lang == "en"
        if category == "Transcendence" and entry.get("category") != category_word[lang]:
            entry["category"] = category_word[lang]
            recategorised += lang == "de"
for lang, (d, nl, tr) in npc_files.items():
    save(I18N / "npcs" / f"{lang}.json", d, nl, tr)
print(f"Transcendence and Sanctuary tiers set on {retiered} bosses ({late_stage_links} listed bosses linked to their stage,"
      f" {recategorised} given their category's word)")
