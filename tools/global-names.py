"""Take a Global patch's own changes to the NPC, skill and buff names the meter lists.

    python tools/global-names.py <previous Global Table folder> <new Global Table folder>

table-merge.py adds what is new in the Taiwan client and leaves listed ids
alone, so a Global patch's fixes and new translations of names already
listed never reached them (2026-12-30: Decaying Durvati in Russian, Muspel
Guardian Statue in Portuguese). This takes them: for each listed NPC, skill
and buff, in each language the Global client has (de, en, es, fr, ja, pt,
ru), when the meter's name is the previous client's text for it and the new
client's text differs, the new one. A name the meter has from elsewhere (our
English from the Taiwan client, a hand fix) isn't the previous client's
text and stays. Korean and Chinese come from the Taiwan client: untouched.
"""

import json
import pathlib
import re
import sys

sys.stdout.reconfigure(encoding="utf-8", errors="replace")
ROOT = pathlib.Path(__file__).resolve().parents[1]
I18N = ROOT / "src" / "data" / "i18n"
OLD, NEW = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
LANGS = {"de": "de-DE", "en": "en-US", "es": "es-ES", "fr": "fr-FR", "ja": "ja-JP", "pt": "pt-BR", "ru": "ru-RU"}


def table(folder, name):
    d = json.loads((folder / f"{name}.json").read_text(encoding="utf-8"))["Properties"]["Data"]
    return d if isinstance(d, list) else list(d.values())


def value(x):
    return x["Value"] if isinstance(x, dict) else x


def l10n(folder, lang):
    return json.loads((folder / "L10N" / LANGS[lang] / "L10NString.json").read_text(encoding="utf-8"))["Entries"]


def usable(s):
    return isinstance(s, str) and s.strip() and not re.fullmatch(r"\?+|None|\[DNT\].*", s.strip())


# Each id's text key, as table-merge.py names them.
KEYS = {
    "npcs": ("NpcData", lambda r: "String_" + r["Desc"]["Key"] + "_body"
             if (r.get("Desc") or {}).get("Key") not in (None, "None") else None),
    "skills": ("Skill", lambda r: "SkillString_" + str(r["SkillString_Key"]) + "_skill_name"),
    "abnormals": ("SkillAbnormal", lambda r: "SkillAbnormalString_" + str(r.get("SkillAbnormalString_Key") or "") + "_desc_name"),
}


def keys(folder, kind):
    name, key_of = KEYS[kind]
    return {str(value(r["ID"])): key_of(r) for r in table(folder, name)}


def load(path):
    raw = path.read_text(encoding="utf-8")
    return json.loads(raw), ("\r\n" if "\r\n" in raw else "\n"), raw.endswith("\n")


def save(path, data, nl, trailing):
    text = json.dumps(data, ensure_ascii=False, indent=2).replace("\n", nl)
    path.write_text(text + (nl if trailing else ""), encoding="utf-8", newline="")


old_text = {lang: l10n(OLD, lang) for lang in LANGS}
new_text = {lang: l10n(NEW, lang) for lang in LANGS}
for kind in KEYS:
    old_keys, new_keys = keys(OLD, kind), keys(NEW, kind)
    for lang in LANGS:
        path = I18N / kind / f"{lang}.json"
        names, nl, trailing = load(path)
        taken = []
        for rid, entry in names.items():
            key = new_keys.get(rid)
            if not key or key != old_keys.get(rid):
                continue
            before, after = (old_text[lang].get(key) or "").strip(), (new_text[lang].get(key) or "").strip()
            current = entry["name"] if isinstance(entry, dict) else entry
            if before == after or not usable(after) or current != before:
                continue
            if isinstance(entry, dict):
                entry["name"] = after
            else:
                names[rid] = after
            taken.append(f"{rid} {before} -> {after}")
        if taken:
            save(path, names, nl, trailing)
            print(f"{kind}/{lang}: {len(taken)}")
            for line in taken:
                print("   ", line)
