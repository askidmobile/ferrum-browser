"""Check the checked-in ranges independently from tools/regexp_tables.py.

One byte per code point, with no interval merging or difference functions.
Read the same flat Unicode 18.0 input directory as the generator. The
category oracle uses UnicodeData, not extracted/DerivedGeneralCategory.
"""
from collections import defaultdict
from pathlib import Path
from struct import iter_unpack
import sys

directory = Path(sys.argv[1])
tables = Path(__file__).resolve().parents[1] / "crates/ferrum_js/src/regexp/data"
size = 0x110000
ranges = (tables / "ranges.bin").read_bytes()
index = {}
for line in (tables / "names.tsv").read_text(encoding="ascii").splitlines():
    name, start, n = line.split("\t")
    index[name] = int(start), int(n)
checked = set()
aliases = set()


def lines(name):
    for raw in (directory / (name + ".txt")).read_text(encoding="utf-8").splitlines():
        data = raw.partition("#")[0].strip()
        if data:
            yield [field.strip() for field in data.split(";")]


def span(field):
    pair = field.split("..")
    return int(pair[0], 16), int(pair[-1], 16)


def paint(bitmap, lo, hi, value=1):
    bitmap[lo:hi + 1] = bytes([value]) * (hi + 1 - lo)


def verify(keys, bitmap):
    actual = bytearray(size)
    start, n = index[keys[0]]
    for lo, hi in iter_unpack("<II", ranges[start:start + 8*n]):
        paint(actual, lo, hi)
    if actual != bitmap:
        bad = next(i for i in range(size) if actual[i] != bitmap[i])
        raise ValueError(f"{keys[0]} mismatch U+{bad:04X}")
    for key in keys:
        if index[key] != (start, n):
            raise ValueError(f"{key} alias mismatch")
    checked.add(keys[0])
    aliases.update(keys)


groups = defaultdict(list)
for code, name, category, *_ in lines("UnicodeData"):
    cp = int(code, 16)
    if name.endswith(", First>"):
        first = cp
        continue
    lo = first if name.endswith(", Last>") else cp
    for group in (category, category[0], "Assigned"):
        groups[group].append((lo, cp))
    if category in ("Lu", "Ll", "Lt"):
        groups["LC"].append((lo, cp))

ascii_set = bytearray(size)
paint(ascii_set, 0, 127)
verify(["ASCII"], ascii_set)
verify(["Any"], bytearray([1]) * size)
assigned = bytearray(size)
for lo, hi in groups["Assigned"]:
    paint(assigned, lo, hi)
verify(["Assigned"], assigned)
unassigned = assigned.translate(bytes.maketrans(b"\x01\x00", b"\x00\x01"))

scripts = defaultdict(list)
for field, name in lines("Scripts"):
    scripts[name].append(span(field))
unspecified = bytearray([1]) * size
for values in scripts.values():
    for lo, hi in values:
        paint(unspecified, lo, hi, 0)
overrides = [(span(field), names.split()) for field, names in lines("ScriptExtensions")]
for namespace, *names in lines("PropertyValueAliases"):
    short = names[0]
    if namespace == "gc":
        bmp = bytearray(unassigned) if short in ("C", "Cn") else bytearray(size)
        for lo, hi in groups[short]:
            paint(bmp, lo, hi)
        verify(names + ["gc=" + a for a in names], bmp)
    if namespace == "sc":
        bmp = bytearray(unspecified) if short == "Zzzz" else bytearray(size)
        for lo, hi in scripts[names[1]]:
            paint(bmp, lo, hi)
        verify(["sc=" + a for a in names], bmp)
        for (lo, hi), members in overrides:
            paint(bmp, lo, hi, int(short in members))
        verify(["scx=" + a for a in names], bmp)

binary = defaultdict(list)
for path in ("PropList", "DerivedCoreProperties", "DerivedNormalizationProps",
             "DerivedBinaryProperties", "emoji-data"):
    for field, key, *_ in lines(path):
        if key in index:
            binary[key].append(span(field))
for names in lines("PropertyAliases"):
    long_name = names[1]
    if long_name in binary:
        bmp = bytearray(size)
        for lo, hi in binary[long_name]:
            paint(bmp, lo, hi)
        verify(names, bmp)
if aliases != set(index):
    raise ValueError("missing properties: " + str(set(index) - aliases))
print(f"{len(checked)} properties, {len(aliases)} aliases, {len(checked)*size} code point comparisons")
