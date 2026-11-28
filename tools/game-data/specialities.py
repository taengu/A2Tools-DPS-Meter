"""src/data/i18n/specialities/en.json: each skill speciality (its id, as
the game's 00 39 record sends it, e.g. 13010050) with its text as the skill
window shows it, placeholders filled from the skill tables.

usage: python -I tools/game-data/specialities.py <Table dir> [out dir]

Text: L10N SkillString_STR_SKILL_PC_<CLASS>_<id>_specialized_skill_desc.
Placeholders: {se:<SkillEffect id>:effect_valueNN[:fmt]} is EffectValueList
entry NN of that effect; {abe:<SkillAbnormalEffect id>:valueNN[:fmt]} is its
Values entry NN; a pair ("70, 70") gives its first. fmt: divideN = / N,
time = milliseconds as seconds, ...abs = without the sign. The values are the
table's (level 1); a placeholder that can't be filled is left as it is.
"""
import json
import os
import re
import sys

# The character code is in English; add a language here when something shows them.
LANGS = {"en-US": "en"}
KEY = re.compile(r"^SkillString_STR_SKILL_PC_[A-Z]+_(\d{8})_specialized_skill_desc$")
PLACE = re.compile(r"\{(se|abe):(\d+):(?:effect_)?value(\d+)(?::([A-Za-z0-9]+))?\}")


def rows(path):
    return json.load(open(path, encoding="utf-8"))["Properties"]["Data"]


def number(v):
    v = round(v, 2)
    return str(int(v)) if v == int(v) else f"{v:g}"


def fill(text, effects, abnormals):
    def one(m):
        kind, ref, n, fmt = m.group(1), int(m.group(2)), int(m.group(3)), m.group(4) or ""
        row = (effects if kind == "se" else abnormals).get(ref)
        values = row and (row.get("EffectValueList") if kind == "se" else row.get("Values"))
        try:
            v = float(str(values[n - 1]).split(",")[0])
        except (TypeError, IndexError, ValueError):
            return m.group(0)
        if fmt.endswith("abs"):
            v, fmt = abs(v), fmt[:-3]
        if fmt.startswith("divide"):
            return number(v / int(fmt[6:] or 1))
        if fmt == "time":
            return number(v / 1000) + "s"
        return number(v)

    return PLACE.sub(one, text)


def main(table, out="src/data/i18n/specialities"):
    effects = {r["ID"]["Value"]: r for r in rows(os.path.join(table, "SkillEffect.json"))}
    abnormals = {r["ID"]["Value"]: r for r in rows(os.path.join(table, "SkillAbnormalEffect.json"))}
    os.makedirs(out, exist_ok=True)
    for folder, lang in LANGS.items():
        path = os.path.join(table, "L10N", folder, "L10NString.json")
        if not os.path.exists(path):
            continue
        entries = json.load(open(path, encoding="utf-8"))["Entries"]
        texts = {}
        for key, text in entries.items():
            m = KEY.match(key)
            if m and text:
                texts[m.group(1)] = fill(text, effects, abnormals)
        texts = dict(sorted(texts.items(), key=lambda kv: int(kv[0])))
        with open(os.path.join(out, f"{lang}.json"), "w", encoding="utf-8", newline="\n") as f:
            json.dump(texts, f, ensure_ascii=False, indent=0)
            f.write("\n")
        left = sum("{" in t for t in texts.values())
        print(f"{lang}: {len(texts)} specialities, {left} with a placeholder left")


if __name__ == "__main__":
    main(*sys.argv[1:])
