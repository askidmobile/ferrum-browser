"""Regenerate Ferrum's WHATWG Encoding Standard tables from a local copy.

Source: https://encoding.spec.whatwg.org/ (encodings.json, indexes.json)
License: CC0 1.0 Universal (Public Domain Dedication) — see
crates/ferrum_net/src/charset/data/LICENSE.txt.

Invoke:
    python -X utf8 tools/encoding_tables.py target/qa-ferrum/whatwg-encoding

No build script, network access, or Python installation is required to build Rust.
"""
from hashlib import sha256
import json
from pathlib import Path
from struct import pack
import sys

SOURCE = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("target/qa-ferrum/whatwg-encoding")
OUT = Path(__file__).resolve().parents[1] / "crates/ferrum_net/src/charset/data"

HASHES = {
    "encodings.json": "078212b3697f60b81225b6671bd9da2604497abff0aa8e96e4d46605c02ac9e7",
    "indexes.json": "b7c8961095f0b4cae8f4a16a5011e7c84047a60c1277e28ee8df9e56074ee509",
}

SINGLE_BYTE = [
    "ibm866",
    "iso-8859-2",
    "iso-8859-3",
    "iso-8859-4",
    "iso-8859-5",
    "iso-8859-6",
    "iso-8859-7",
    "iso-8859-8",
    "iso-8859-10",
    "iso-8859-13",
    "iso-8859-14",
    "iso-8859-15",
    "iso-8859-16",
    "koi8-r",
    "koi8-u",
    "macintosh",
    "windows-874",
    "windows-1250",
    "windows-1251",
    "windows-1252",
    "windows-1253",
    "windows-1254",
    "windows-1255",
    "windows-1256",
    "windows-1257",
    "windows-1258",
    "x-mac-cyrillic",
]


def load_verified(name):
    data = (SOURCE / name).read_bytes()
    actual = sha256(data).hexdigest()
    if actual != HASHES[name]:
        raise ValueError(f"Hash mismatch for {name}: expected {HASHES[name]}, got {actual}")
    return json.loads(data.decode("utf-8"))


def pack_u16(values):
    out = bytearray()
    for v in values:
        cp = 0 if v is None else int(v)
        if cp < 0 or cp > 0xFFFF:
            raise ValueError(f"Code point {cp:#x} does not fit in u16")
        out.extend(pack("<H", cp))
    return bytes(out)


def pack_u32(values):
    out = bytearray()
    for v in values:
        cp = 0 if v is None else int(v)
        out.extend(pack("<I", cp))
    return bytes(out)


def main():
    _encodings = load_verified("encodings.json")
    indexes = load_verified("indexes.json")
    OUT.mkdir(parents=True, exist_ok=True)

    # Single-byte high half (27 tables x 128 u16 entries = 6912 bytes)
    sb_bytes = bytearray()
    for name in SINGLE_BYTE:
        table = indexes[name]
        assert len(table) == 128, (name, len(table))
        sb_bytes.extend(pack_u16(table))
    (OUT / "single_byte.bin").write_bytes(bytes(sb_bytes))
    print("single_byte.bin", len(sb_bytes))

    for name, fname in [
        ("iso-2022-jp-katakana", "iso2022jp_katakana.bin"),
        ("jis0208", "jis0208.bin"),
        ("jis0212", "jis0212.bin"),
        ("euc-kr", "euc_kr.bin"),
        ("gb18030", "gb18030.bin"),
    ]:
        data = pack_u16(indexes[name])
        (OUT / fname).write_bytes(data)
        print(fname, len(data))

    big5 = pack_u32(indexes["big5"])
    (OUT / "big5.bin").write_bytes(big5)
    print("big5.bin", len(big5))

    ranges = bytearray()
    for ptr, cp in indexes["gb18030-ranges"]:
        ranges.extend(pack("<II", int(ptr), int(cp)))
    (OUT / "gb18030_ranges.bin").write_bytes(bytes(ranges))
    print("gb18030_ranges.bin", len(ranges))


if __name__ == "__main__":
    main()
