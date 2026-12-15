"""Build the ECMAScript Unicode character sets and simple fold cycles.

Pass a flat directory containing these files from
https://www.unicode.org/Public/18.0.0/ucd/. This maintenance tool is offline.
The distributed tables retain the Unicode license (see the data directory).
"""
from collections import defaultdict
from hashlib import sha256
from pathlib import Path
from struct import pack
import sys

SOURCE = Path(sys.argv[1])
OUTPUT = Path(__file__).resolve().parents[1] / "crates/ferrum_js/src/regexp/data"
FILES = {
    "CaseFolding.txt": "a004797658a457bec4dc11683e39f69249ea3b595b752dbea6721c4c9f587b0d",
    "DerivedCoreProperties.txt": "09c928886a178fcafd93c29e4bd59073a058e5a100b716d425cb563ab50f68c9",
    "DerivedNormalizationProps.txt": "98ac7f67d985fe781e317f6182e885e94cabb0c314769e6dd73e48b226931ccd",
    "PropList.txt": "f438f532e8737bb8a2702126cdf9c4af5e357c58c7acf9d9eb2fc7c1a1d955d6",
    "PropertyAliases.txt": "83b8df695f9da543dba02b0be2b8bd72f0b52836ad264be113c6d285021ef025",
    "PropertyValueAliases.txt": "06c4c8eaf7b0bf34abe73b113da1215bd784ac254d4c223600b90267caa4bbbd",
    "ScriptExtensions.txt": "5c9d34a922f687726f2a8bcf57d49f905987e51f1b21b58c95a00fbe255cec23",
    "Scripts.txt": "0071fd81b6aeae25f6e8bce8efec3066a6476a91b49bdb2f52dc76e817862a6a",
    "UnicodeData.txt": "0736451de439ae7baf1425136617da495e09ee5afbe6e394374db7009ea08950",
    "emoji/emoji-data.txt": "80d00f8e616a0ef27fd6b8de3b758c06383b5d917e2977709578e68baf733bf1",
    "extracted/DerivedBinaryProperties.txt": "f4336d325727d94c31f06b660488f5213a5b6f6cf8bb55b090f87bac704805a5",
    "extracted/DerivedGeneralCategory.txt": "d6b151d2d40ee9b1876d26f417980f45ffae47b6055ccf7203cb31f07a030f94",
}
# ECMA-262, UnicodeMatchProperty, binary properties of code points.
BINARY = set("""
ASCII_Hex_Digit Alphabetic Bidi_Control Bidi_Mirrored Cased Case_Ignorable
Changes_When_Casefolded Changes_When_Casemapped Changes_When_NFKC_Casefolded
Changes_When_Lowercased Changes_When_Titlecased Changes_When_Uppercased
Dash Deprecated Default_Ignorable_Code_Point Diacritic Emoji_Modifier_Base
Emoji_Component Emoji_Modifier Emoji Emoji_Presentation Extender
Extended_Pictographic Grapheme_Base Grapheme_Extend Hex_Digit ID_Continue
Ideographic ID_Start IDS_Binary_Operator IDS_Trinary_Operator Join_Control
Logical_Order_Exception Lowercase Math Noncharacter_Code_Point Pattern_Syntax
Pattern_White_Space Quotation_Mark Radical Regional_Indicator Soft_Dotted
Sentence_Terminal Terminal_Punctuation Unified_Ideograph Uppercase
Variation_Selector White_Space XID_Continue XID_Start
""".split())


def rows(path):
    content = (SOURCE / Path(path).name).read_bytes()
    if sha256(content).hexdigest() != FILES[path]:
        raise ValueError(f"Expected an unmodified Unicode 18.0.0 file for {path}")
    for line in content.decode().splitlines():
        s = line.split("#", 1)[0].strip()
        if s:
            yield [p.strip() for p in s.split(";")]


def bounds(field):
    s = field.split("..")
    return int(s[0], 16), int(s[-1], 16)


def merge(ranges):
    result = []
    for lo, hi in sorted(ranges):
        if result and result[-1][1] + 1 >= lo:
            result[-1] = (result[-1][0], max(hi, result[-1][1]))
        else:
            result.append((lo, hi))
    return result


def minus(ranges, mask):
    rest = []
    i = 0
    for lo, hi in merge(ranges):
        while i < len(mask) and mask[i][1] < lo:
            i += 1
        j = i
        while j < len(mask) and mask[j][0] <= hi:
            a, b = mask[j]
            if a > lo:
                rest.append((lo, a - 1))
            lo = max(b + 1, lo)
            j += 1
        if lo <= hi:
            rest.append((lo, hi))
    return rest


def make_properties():
    sets = defaultdict(list)
    names = {}
    scripts = {}
    for group, short, long, *others in rows("PropertyValueAliases.txt"):
        if group == "sc":
            for name in [short, long, *others]:
                scripts[name] = short
                for prefix in ("sc", "scx"):
                    names[f"{prefix}={name}"] = f"{prefix}={short}"
        if group == "gc":
            for name in [short, long, *others]:
                names[name] = short
                names[f"gc={name}"] = short
    for short, long, *others in rows("PropertyAliases.txt"):
        if long in BINARY:
            for name in [short, long, *others]:
                names[name] = long
    for path in ("PropList.txt", "DerivedCoreProperties.txt", "DerivedNormalizationProps.txt",
                 "emoji/emoji-data.txt", "extracted/DerivedBinaryProperties.txt"):
        for field, prop, *_ in rows(path):
            if prop in BINARY:
                sets[prop].append(bounds(field))
    for field, kind in rows("extracted/DerivedGeneralCategory.txt"):
        r = bounds(field)
        sets[kind].append(r)
        sets[kind[0]].append(r)
        if kind in ("Ll", "Lu", "Lt"):
            sets["LC"].append(r)
    sets["ASCII"] = [(0, 127)]
    sets["Any"] = [(0, 0x10FFFF)]
    sets["Assigned"] = minus(sets["Any"], merge(sets["Cn"]))
    for name in ("ASCII", "Any", "Assigned"):
        names[name] = name

    occupied = []
    for field, script in rows("Scripts.txt"):
        r = bounds(field)
        sets["sc=" + scripts[script]].append(r)
        occupied.append(r)
    sets["sc=Zzzz"] = minus(sets["Any"], merge(occupied))
    # The default for Script_Extensions is {Script}, replaced (not
    # extended) on every range listed in ScriptExtensions.txt.
    exceptions = []
    for field, extensions in rows("ScriptExtensions.txt"):
        r = bounds(field)
        exceptions.append(r)
        for script in extensions.split():
            sets["scx=" + scripts[script]].append(r)
    exceptions = merge(exceptions)
    for short in set(scripts.values()):
        sets["scx=" + short].extend(minus(sets["sc=" + short], exceptions))
    assert all(sets[k] for k in BINARY)
    assert all(k in sets for k in names.values())
    assert len(set(names.values())) == len(sets)
    table = bytearray()
    index = {}
    shared = {}
    for key in sorted(sets):
        records = tuple(merge(sets[key]))
        if records not in shared:
            shared[records] = len(table), len(records)
            for start, end in records:
                table.extend(pack("<II", start, end))
        index[key] = shared[records]
    (OUTPUT / "ranges.bin").write_bytes(table)
    aliases = "".join(f"{n}\t{index[k][0]}\t{index[k][1]}\n" for n, k in sorted(names.items()))
    (OUTPUT / "names.tsv").write_text(aliases, encoding="ascii", newline="\n")
    print("properties", len(sets), "aliases", len(names), "ranges", len(table)//8)


def cycles(path, pairs):
    groups = defaultdict(set)
    for source, target in pairs:
        groups[target].update([source, target])
    data = {}
    for values in groups.values():
        v = sorted(values)
        for key, following in zip(v, v[1:] + v[:1]):
            assert key not in data
            data[key] = following
    (OUTPUT / path).write_bytes(b"".join(pack("<II", k, v) for k, v in sorted(data.items())))
    print(path, len(data))


OUTPUT.mkdir(exist_ok=True)
make_properties()
cycles("fold.bin", ((int(k, 16), int(target, 16))
                    for k, flag, target, *_ in rows("CaseFolding.txt") if flag in ("S", "C")))
cycles("legacy.bin", ((int(r[0], 16), int(r[12], 16)) for r in rows("UnicodeData.txt")
                      if r[12] and (int(r[0], 16) < 128 or int(r[12], 16) >= 128)
                      and max(int(r[0], 16), int(r[12], 16)) <= 0xFFFF))

# ECMAScript /v adds string properties. Emoji input files come from the
# sibling https://www.unicode.org/Public/18.0.0/emoji/ directory.
FILES.update({
    "emoji-sequences.txt": "1823dce71f3dd9cb0ad1976797baee4ffbdc1909756f43af8ce4c57f732843a4",
    "emoji-zwj-sequences.txt": "f61b5213bdf85a57741a9f903cb38d0f39a3d13be6ff4aca3b39857e859a9191",
    "emoji-test.txt": "8f3735cda1f92a779d78af67cf86066bb1f07143dc22f2ac29394d9bc57ab21a",
})


def emoji():
    groups = defaultdict(set)
    for fname in ("emoji-sequences.txt", "emoji-zwj-sequences.txt"):
        for field, prop, *_ in rows(fname):
            if ".." in field:
                lo, hi = bounds(field)
                groups[prop].update(chr(cp) for cp in range(lo, hi+1))
            else:
                groups[prop].add("".join(chr(int(n, 16)) for n in field.split()))
    expected = {"".join(chr(int(n, 16)) for n in field.split())
                for field, status in rows("emoji-test.txt")
                if status in ("fully-qualified", "component")}
    assert set.union(*groups.values()) == expected
    assert len(groups) == 6
    # The sequence data contain neither tabs nor line breaks.
    records = "".join(name + "\t" + "\t".join(sorted(values)) + "\n"
                      for name, values in sorted(groups.items()))
    (OUTPUT / "emoji.tsv").write_text(records, encoding="utf-8", newline="\n")
    print("RGI_Emoji sequences", len(expected))


emoji()
