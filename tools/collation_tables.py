"""Build Ferrum's Unicode 18 collation elements and CLDR tailoring index.

python tools/collation_tables.py cldr-common-49.zip DIRECTORY
DIRECTORY contains UnicodeData.txt from https://unicode.org/Public/18.0.0/ucd/.
Inputs are checked against the same digests as the CLDR and regexp generators.
Unicode License v3, see crates/ferrum_js/src/intl/LICENSE-CLDR.txt.
"""
from hashlib import sha256
from pathlib import Path
import re
from struct import pack
import sys
import unicodedata
import xml.etree.ElementTree as ET
import zipfile

OUT = Path(__file__).resolve().parents[1] / "crates/ferrum_js/src/intl/collation"
SOURCE = "78403d8d6fb1fed6e208bf9001bf5be00bb5abfd9f8110dae062bf49309d6a89"
UCD = "0736451de439ae7baf1425136617da495e09ee5afbe6e394374db7009ea08950"
PRIMARY = 32768
SECONDARY = 128
TERTIARY = 256
VARIABLE = 1 << 31
NORMAL = (0x20 * SECONDARY, 2 * TERTIARY)
ELEMENT = re.compile(r"\[([*.])([0-9A-F]+)\.([0-9A-F]+)\.([0-9A-F]+)\]")


def root_table(z):
    table = {}
    for row in z.read("common/uca/allkeys_CLDR.txt").decode().splitlines():
        if not re.match("^[0-9A-F]+[ ;]", row):
            continue
        left, right = row.partition("#")[0].split(";")
        text = "".join(chr(int(cp, 16)) for cp in left.split())
        elements = []
        for flag, first, second, third in ELEMENT.findall(right):
            primary = int(first, 16) * PRIMARY | (VARIABLE if flag == "*" else 0)
            elements.append((primary, int(second, 16) * SECONDARY, int(third, 16) * TERTIARY))
        assert elements
        table[text] = tuple(elements)
    return table


def expand_set(text):
    # Starred relations can contain compact sequential code point ranges.
    i = 0
    while i < len(text):
        if i + 2 < len(text) and text[i + 1] == "-" and text[i] < text[i + 2]:
            a, b = ord(text[i]), ord(text[i + 2])
            if b - a < 65536:
                for value in range(a, b + 1):
                    yield chr(value)
            i += 3
        else:
            yield text[i]
            i += 1


def tidy(raw):
    s = re.sub(r"\\u([0-9A-Fa-f]{4})", lambda m: chr(int(m[1], 16)), raw)
    s = re.sub(r"\\U([0-9A-Fa-f]{8})", lambda m: chr(int(m[1], 16)), s)
    s = re.sub(r"[\r\n\t ]+", "", s)
    return unicodedata.normalize("NFD", s.replace("''", "\0").replace("'", "").replace("\0", "'"))


def tailor(root, rules):
    # Build a sparse layer over the root weights. Leave gaps between
    # levels for relative resets, contractions and explicit expansions.
    items = {}
    current = None

    def existing(text):
        if text in items:
            return items[text]
        if text in root:
            return root[text]
        result = []
        for c in text:
            if c in items:
                result.extend(items[c])
            elif c in root:
                result.extend(root[c])
            else:
                result.append((0x79000000 + ord(c), *NORMAL))
        return tuple(result)

    raw = "\n".join(line.split("#")[0] for line in rules.splitlines())
    raw = re.sub(r"\[(?:optimize|suppressContractions) \[.*?\]\]", "", raw, flags=re.S)
    raw = re.sub(r"\[(?:import|reorder|caseFirst|normalization|alternate|backwards|strength)[^\]]*\]", "", raw)
    for match in re.finditer(r"(&|<{1,4}|=)\s*(\*?)([^&<=]*)", raw):
        op, starred, text = match.groups()
        if op == "&":
            before = re.match(r"\[before ([123])\]", text)
            if before:
                text = text[before.end():]
            if text.startswith("[last regular]"):
                current = ((0x70000000, *NORMAL),)
            elif text.startswith("[last primary ignorable]"):
                current = ((0, 0x180 * SECONDARY, 2 * TERTIARY),)
            elif text.startswith("["):
                current = None
            else:
                key = tidy(text)
                if key.startswith("\ufdd1"):
                    key = key[1:]
                current = existing(key) if 0 < len(key) <= 32 else None
            if current and before:
                level = int(before.group(1)) - 1
                last = list(current[-1])
                last[level] = max(0, last[level] - [PRIMARY // 2, SECONDARY // 2, TERTIARY // 2][level])
                current = current[:-1] + (tuple(last),)
            continue
        if not current or "|" in text:
            continue
        raw_key, _, extra = text.partition("/")
        token = tidy(raw_key)
        if not token:
            continue
        for key in expand_set(token) if starred else [token]:
            if op != "=":
                level = min(len(op), 3)
                p, s, t = current[-1]
                if level == 1:
                    p += 1
                    s, t = NORMAL
                elif level == 2:
                    s += 1
                    t = NORMAL[1]
                else:
                    t += 1
                current = current[:-1] + ((p, s, t),)
            if ("\ufdd0" not in key and "\ufdd1" not in key and len(key) <= 32
                    and len(current) <= 32 and "[" not in key):
                items[key] = current + existing(tidy(extra))
    return items


def layers(z, root):
    yield "", root, 0
    tags = ET.fromstring(z.read("common/bcp47/collation.xml"))
    aliases = {i.get("alias", i.get("name")): i.get("name")
               for i in tags.findall(".//key[@name='co']/type")}
    for name in sorted(z.namelist()):
        if not name.startswith("common/collation/") or not name.endswith(".xml"):
            continue
        locale = Path(name).stem.replace("_", "-")
        for item in ET.fromstring(z.read(name)).findall("collations/collation"):
            key = item.get("type")
            if item.get("alt") or key.startswith("private-"):
                continue
            key = aliases.get(key, key)
            rules = item.findtext("cr") or ""
            flags = (int("[backwards 2]" in rules)
                     + 2 * int("[caseFirst upper]" in rules)
                     + 4 * int("[reorder Cyrl" in rules)
                     + 8 * int("[reorder Grek" in rules)
                     + 16 * int("[reorder Hani" in rules)
                     + 32 * int("[reorder Arab" in rules)
                     + 64 * int("[reorder Hebr" in rules))
            entries = tailor(root, rules)
            if entries or flags:
                yield locale + "/" + key, entries, flags


def encode(tables, zeros):
    # Sorted 8-byte index. Common entries store the primary directly.
    # Expansions, contractions and tertiary overrides refer to the pool.
    pool, index, records = bytearray(), bytearray(), bytearray()
    offsets = {}

    def put(blob):
        if blob not in offsets:
            offsets[blob] = len(pool)
            pool.extend(blob)
        return offsets[blob]

    for tag, data, flags in tables:
        start = len(records)
        for key, weights in sorted(data.items()):
            point = ord(key[0])
            if (len(key) == 1 and len(weights) == 1 and weights[0][1:] == NORMAL
                    and weights[0][0] < VARIABLE):
                code = weights[0][0]
            else:
                tail = b"".join(pack("<I", ord(c)) for c in key[1:])
                values = b"".join(pack("<IHH", *weight) for weight in weights)
                code = VARIABLE | put(bytes([len(key), len(weights)]) + tail + values)
            records.extend(pack("<II", point, code))
        index.extend(pack("<IIII", put(tag.encode() + b"\0"), start, len(data), flags))
    header = pack("<4sIII", b"FUC1", len(tables), len(records), len(zeros))
    return header + zeros + index + records + pool


if __name__ == "__main__":
    path = Path(sys.argv[1])
    ucd = Path(sys.argv[2]) / "UnicodeData.txt"
    if sha256(path.read_bytes()).hexdigest() != SOURCE or sha256(ucd.read_bytes()).hexdigest() != UCD:
        sys.exit("Expected CLDR 49 and Unicode 18")
    zeros = bytearray()
    for line in ucd.read_text(encoding="utf8").splitlines():
        row = line.split(";")
        if row[6] == "0":
            zeros.extend(pack("<I", int(row[0], 16)))
    with zipfile.ZipFile(path) as z:
        all_tables = sorted(layers(z, root_table(z)))
        data = encode(all_tables, zeros)
        OUT.mkdir(exist_ok=True)
        (OUT / "weights.bin").write_bytes(data)
        print(len(all_tables), "layers,", len(data), "bytes,", sha256(data).hexdigest())
