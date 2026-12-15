"""Generate the shared UAX #29 text break table (Unicode 18.0.0).

python tools/segment_tables.py DIRECTORY
Place auxiliary/*BreakProperty.txt, emoji/emoji-data.txt and
DerivedCoreProperties.txt from https://unicode.org/Public/18.0.0/ucd/ in
this flat directory. The Unicode license accompanies the checked-in data.
"""
from hashlib import sha256
from pathlib import Path
import struct
import sys

SOURCE = Path(sys.argv[1])
OUT = Path(__file__).resolve().parents[1] / "crates/ferrum_net/src/unicode/data"
FILES = {
    "GraphemeBreakProperty.txt": "0839dcb79e4ac639ecd538b1abf7c9d22e3f9dd265b7e182d33627aa4d75b45a",
    "WordBreakProperty.txt": "8dbfa17063e11084201f33c3e76d485d3b9166930c71db8e39ed1c9234171aec",
    "SentenceBreakProperty.txt": "0ac10c9d6dca3b33ac695ff0968f26356465a51626950c463b3dce8fa07e61cc",
    "DerivedCoreProperties.txt": "09c928886a178fcafd93c29e4bd59073a058e5a100b716d425cb563ab50f68c9",
    "emoji-data.txt": "80d00f8e616a0ef27fd6b8de3b758c06383b5d917e2977709578e68baf733bf1",
}
TYPES = [
    ("CR LF Control Extend ZWJ Regional_Indicator Prepend SpacingMark L V T LV LVT", 0),
    ("CR LF Newline Extend ZWJ Format Regional_Indicator Katakana Hebrew_Letter ALetter "
     "Single_Quote Double_Quote MidNumLet MidLetter MidNum Numeric ExtendNumLet WSegSpace", 4),
    ("CR LF Sep Extend Format Sp Lower Upper OLetter Numeric ATerm STerm Close SContinue", 9),
    ("Linker Extend Consonant", 13),
    ("Extended_Pictographic", 15),
]
packed = [0] * 0x110000
for i, (name, digest) in enumerate(FILES.items()):
    contents = (SOURCE / name).read_bytes()
    if sha256(contents).hexdigest() != digest:
        sys.exit("Expected Unicode 18.0.0: " + name)
    types, shift = TYPES[i]
    values = {key: j << shift for j, key in enumerate(types.split(), 1)}
    for line in contents.decode().splitlines():
        data = line.partition("#")[0].strip()
        if not data:
            continue
        points, prop, *extra = map(str.strip, data.split(";"))
        if i == 3:
            if prop != "InCB":
                continue
            prop = extra[0]
        if prop not in values and i >= 3:
            continue
        start, _, last = points.partition("..")
        code = values[prop]
        for point in range(int(start, 16), int(last or start, 16) + 1):
            packed[point] |= code
result = bytearray()
prev = -1
for cp, data in enumerate(packed):
    if data != prev:
        result.extend(struct.pack("<II", cp, data))
        prev = data
(OUT / "breaks.bin").write_bytes(result)
print(len(result) // 8, "ranges,", len(result), "bytes,", sha256(result).hexdigest())
