"""src/data/stat_names.json: each stat the game sends (its EStat id) with its
English name as the stat page shows it, whether it is a percentage, and how
many decimals its value carries (a shown value = value / 10^divide).

usage: python -I tools/game-data/stat_names.py <file.usmap> <StatCorrectionNumber.json> <en-US L10NString.json> [out]

EStat ids are the .usmap's enum values (the table's Order is not the wire id);
names are L10N String_<Desc.Key>_body.
"""
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from usmap_enums import read_enums  # noqa: E402


# Stats the records send in hundredths though the table gives them no
# decimals: the resource pools (stamina SP, Divine Power DP, diving gauge OP,
# flight power FP) with their regens, and Power Shard Damage Boost. Checked
# 2026-11-28 against a sheet the game showed (Flight Power 6231.23, Stamina
# 1457, Diving Gauge 1000, Power Shard Damage Boost 5%); the rest of each
# family by its likeness.
HUNDREDTHS = {
    "SPMax", "SPRegen", "RestSPRegen", "BattleSPRegen", "DPMax", "DPRegen", "OPMax", "OPRegen",
    "FPMax", "FPRegen", "BattleFPRegen", "RestFPRegen", "FPHealRegen", "FPPotionRegen", "SealStoneAmplifyDamage",
}


def main(usmap, table, l10n, out="src/data/stat_names.json"):
    ids = {name: value for value, name in read_enums(usmap)["EStat"].items()}
    rows = json.load(open(table, encoding="utf-8"))["Properties"]["Data"]
    strings = json.load(open(l10n, encoding="utf-8"))
    strings = strings.get("Entries") or strings.get("Properties") or strings
    if not isinstance(strings, dict) or len(strings) < 100:
        sys.exit("L10NString.json: no strings found")
    stats = {}
    for row in rows:
        key = row["StatName"].split("::", 1)[-1]
        if key not in ids:
            continue
        name = strings.get(f"String_{row['Desc']['Key']}_body")
        if not name:
            continue
        stats[ids[key]] = {
            "key": key,
            "name": name,
            "percent": row["IndicationStatWindow"].endswith("Percent"),
            "divide": 2 if key in HUNDREDTHS else int(row.get("FullDivideNumber") or 0),
        }
    with open(out, "w", encoding="utf-8", newline="\n") as f:
        json.dump({str(k): stats[k] for k in sorted(stats)}, f, ensure_ascii=False, indent=1)
        f.write("\n")
    print(f"{len(stats)} stats -> {out}")


if __name__ == "__main__":
    main(*sys.argv[1:])
