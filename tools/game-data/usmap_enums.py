"""Enums from an Unreal .usmap (versions 0-4, uncompressed): name -> {value: entry}.

usage: python -I tools/game-data/usmap_enums.py <file.usmap> [EnumName ...]
"""
import json
import struct
import sys


def read_enums(path):
    d = open(path, "rb").read()
    o = 0

    def take(fmt):
        nonlocal o
        v = struct.unpack_from(fmt, d, o)
        o += struct.calcsize(fmt)
        return v[0] if len(v) == 1 else v

    if take("<H") != 0x30C4:
        raise ValueError("not a .usmap")
    version = take("<B")
    if version >= 1 and take("<i"):  # package versioning
        take("<ii")
        for _ in range(take("<I")):
            o += 20
        take("<I")
    if take("<B") != 0:
        raise ValueError("compressed .usmap: not handled")
    take("<II")
    names = []
    for _ in range(take("<I")):
        n = take("<H") if version >= 2 else take("<B")
        names.append(d[o:o + n].decode("utf-8", "replace"))
        o += n
    enums = {}
    for _ in range(take("<I")):
        name = names[take("<I")]
        count = take("<H") if version >= 3 else take("<B")
        entries = {}
        for i in range(count):
            value = take("<q") if version >= 4 else i
            entries[value] = names[take("<I")]
        enums[name] = entries
    return enums


if __name__ == "__main__":
    enums = read_enums(sys.argv[1])
    wanted = sys.argv[2:] or sorted(enums)
    json.dump({n: enums[n] for n in wanted if n in enums}, sys.stdout, indent=1)
