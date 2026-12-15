"""Regenerate Ferrum's Unicode 18 tables from a local copy of the UCD.

Download the four versioned files below from https://www.unicode.org/Public/18.0.0/
into a flat directory. Invoke python tools/unicode_tables.py DIRECTORY.
No build script, network access or Python installation is required to build Rust.
Unicode License v3 is in crates/ferrum_net/src/unicode/data/LICENSE.txt.
"""
from hashlib import sha256
from pathlib import Path
from struct import pack
import sys

SOURCE = Path(sys.argv[1])
OUT = Path(__file__).resolve().parents[1] / "crates/ferrum_net/src/unicode/data"
HASHES = {
    "idna/IdnaMappingTable.txt": "a03b1eb38032268c696406a83f0972d6a815acd2c8d4151d42ec0fda70ffced1",
    "ucd/UnicodeData.txt": "0736451de439ae7baf1425136617da495e09ee5afbe6e394374db7009ea08950",
    "ucd/DerivedNormalizationProps.txt": "98ac7f67d985fe781e317f6182e885e94cabb0c314769e6dd73e48b226931ccd",
    "ucd/extracted/DerivedJoiningType.txt": "e2408ff2c92b175b0f7bf62c989bbb54c7b077528fe31f8d69b96fa09e7d61ed",
}


def rows(filename):
    data = (SOURCE / filename).read_bytes()
    path = next(p for p in HASHES if Path(p).name == filename)
    if sha256(data).hexdigest() != HASHES[path]:
        raise ValueError(f"Expected unmodified 18.0.0 file {path}")
    for line in data.decode().splitlines():
        text = line.split("#", 1)[0].strip()
        if text:
            yield [s.strip() for s in text.split(";")]


def bounds(field):
    parts = field.split("..")
    return range(int(parts[0], 16), int(parts[-1], 16) + 1)


def emit(name, records):
    data = b"".join(pack("<" + "I" * len(row), *row) for row in records)
    (OUT / (name + ".bin")).write_bytes(data)
    print(name, len(data))


# Map scalar sequences to a packed (compatibility, length, start offset) reference.
scalars = []
offsets = {}


def sequence(key):
    codes = tuple(int(n, 16) for n in key.split())
    if codes not in offsets:
        offsets[codes] = len(scalars)
        scalars.extend(codes)
    assert 0 < len(codes) < 128 and len(scalars) < 1 << 24
    return (len(codes) << 24) | offsets[codes]


excluded = set()
for r in rows("DerivedNormalizationProps.txt"):
    if r[1] == "Full_Composition_Exclusion":
        excluded.update(bounds(r[0]))

bidi = "L R AL EN AN ES CS ET ON BN NSM".split()
joining = "UDRLCT"
props = [0] * 0x110000
decomp = []
compose = []
for r in rows("UnicodeData.txt"):
    cp = int(r[0], 16)
    value = int(r[3]) | ((bidi.index(r[4]) if r[4] in bidi else 15) << 8)
    value |= int(r[2].startswith("M")) << 12
    if r[1].endswith(", First>"):
        first = cp
    if r[1].endswith(", Last>"):
        props[first:cp + 1] = [value] * (cp - first + 1)
    else:
        props[cp] = value
    if r[5]:
        compat = r[5].startswith("<")
        seq = r[5].split(">")[-1].strip()
        decomp.append((cp, sequence(seq) | (int(compat) << 31)))
        parts = seq.split()
        if not compat and cp not in excluded and len(parts) == 2:
            compose.append((int(parts[0], 16), int(parts[1], 16), cp))

for r in rows("DerivedJoiningType.txt"):
    for cp in bounds(r[0]):
        props[cp] |= joining.index(r[1]) << 13

mapping = []
for r in rows("IdnaMappingTable.txt"):
    if r[1] == "mapped":
        target = sequence(r[2])
    else:
        target = {"valid": 0, "deviation": 0, "disallowed": 1, "ignored": 2}[r[1]]
    if not mapping or target != mapping[-1][1]:
        mapping.append((bounds(r[0]).start, target))

emit("properties", ((i, v) for i, v in enumerate(props) if i == 0 or v != props[i - 1]))
emit("decomposition", decomp)
emit("composition", sorted(compose))
emit("mapping", mapping)
emit("sequences", ((v,) for v in scalars))
