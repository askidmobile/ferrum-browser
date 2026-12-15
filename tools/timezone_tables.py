"""Build the checked-in time zone table. Python standard library only.

Usage: python tools/timezone_tables.py tzdata2026f.tar.gz tzdata-2026.6-py2.py3-none-any.whl
  https://data.iana.org/time-zones/releases/tzdata2026f.tar.gz
  https://pypi.org/project/tzdata/2026.6/#files

The second archive provides public-domain IANA zoneinfo in TZif format.
Only data is read. No code is installed or imported from either archive.
"""
import hashlib
from pathlib import Path
import re
import struct
import sys
import tarfile
import zipfile

OUT = Path(__file__).resolve().parents[1] / "crates/ferrum_js/src/intl"
SOURCE = "01b4a91cec5167ed48c11e8ab78f2048cead78ce94b0cafcad0ae8c5a3044d3d"
DATA = "0a10eec6e13ef16b627fabed9a5f2ba61a62b1c67f327305f4e7e412a70b4aec"
CLOCK = r"[+-]?\d+(?::\d+(?::\d+)?)?"
LABEL = r"(?:[A-Za-z]+|<[-+0-9A-Za-z]+>)"


def seconds(clock):
    values = map(int, clock.lstrip("+-").split(":"))
    total = sum(a * b for a, b in zip(values, (3600, 60, 1)))
    return -total if clock[0] == "-" else total


def change(rule):
    date, _, clock = rule.partition("/")
    assert date.startswith("M"), rule
    numbers = map(int, date[1:].split("."))
    return struct.pack("<BBBi", *numbers, seconds(clock or "2"))


def future(tail):
    # All recurrent rules in this release use month.week.weekday.
    clock, *dates = tail.strip().decode("ascii").split(",")
    m = re.fullmatch(f"{LABEL}({CLOCK})(?:{LABEL}({CLOCK})?)?", clock)
    assert m, clock
    std = -seconds(m[1])
    if not dates:
        return struct.pack("<ii14x", std, std)
    dst = -seconds(m[2]) if m[2] else std + 3600
    enter, leave = dates
    return struct.pack("<ii", std, dst) + change(enter) + change(leave)


def transitions(data):
    """Read RFC 9636 TZif 64-bit block and future POSIX rule."""
    def header(start):
        assert data[start:start + 5] in (b"TZif2", b"TZif3", b"TZif4")
        return struct.unpack_from(">6I", data, start + 20)

    ut, std, leap, count, types, names = header(0)
    pos = 44 + ut + std + 8 * leap + 5 * count + 6 * types + names
    ut, std, leap, count, types, names = header(pos)
    pos += 44
    assert leap == 0 and types > 0
    times = struct.unpack_from(f">{count}q", data, pos)
    pos += 8 * count
    ids = data[pos:pos + count]
    pos += count
    values = []
    for _ in range(types):
        offset, daylight, _ = struct.unpack_from(">iBB", data, pos)
        values.append(struct.pack("<iB", offset, daylight))
        pos += 6
    tail = future(data[pos + names + std + ut:])
    entries = b"".join(struct.pack("<q", t) + values[i] for t, i in zip(times, ids))
    return struct.pack("<H", count) + values[0] + tail + entries


def generate(source, wheel):
    def src(file):
        return source.extractfile(file).read()

    def tz(file):
        return wheel.read("tzdata/zoneinfo/" + file)

    assert tz("zone.tab") == src("zone.tab")
    assert tz("tzdata.zi").startswith(b"# version 2026f\n")
    countries = {}
    for line in src("zone.tab").decode().splitlines():
        if line and not line.startswith("#"):
            code, _, zone, *_ = line.split()
            countries[zone] = code
    zones, aliases = set(), {}
    for line in tz("tzdata.zi").decode().splitlines():
        if line.startswith("Z "):
            zones.add(line.split()[1])
        if line.startswith("L "):
            _, target, key = line.split()
            aliases[key] = target
    # Links can share clock data across countries. Keep the identifier
    # for the link's own territory as specified by ECMA-402.
    local = {}
    for line in src("backzone").decode().splitlines():
        line = line.removeprefix("#PACKRATLIST zone.tab ")
        if line.startswith("Link"):
            _, target, key, *_ = line.split()
            if target in countries:
                local[key] = target
    for line in src("backward").decode().splitlines():
        if line.startswith("Link") and "#=" in line:
            key, target = line.split()[2], line.split("#=")[1].split()[0]
            if target in countries:
                local[key] = target
    # ECMA-402, AvailableNamedTimeZoneIdentifiers. This is the
    # cross-territory backzone link in this tzdb release. The sole
    # primary zone in SJ takes precedence over the link to NO.
    (local["Atlantic/Jan_Mayen"],) = (k for k, v in countries.items() if v == "SJ")
    identifiers = sorted(zones.union(aliases), key=str.lower)
    ids = {name: i for i, name in enumerate(identifiers)}
    assert len(set(x.lower() for x in identifiers)) == len(identifiers)
    contents = bytearray()
    addresses = {}

    def add(value):
        if value not in addresses:
            addresses[value] = len(contents)
            contents.extend(value)
        return addresses[value]

    index = bytearray()
    tables = {name: transitions(tz(name)) for name in sorted(zones)}
    for name in identifiers:
        target = aliases.get(name, name)
        primary = name if name in countries else local.get(name, target)
        if primary in ("Etc/UTC", "Etc/GMT", "GMT"):
            primary = "UTC"
        country = countries.get(name, "--").encode()
        index.extend(struct.pack("<IH2sI", add(name.encode() + b"\0"), ids[primary],
                                 country, add(tables[target])))
    data = struct.pack("<4sI", b"FTZ1", len(identifiers)) + index + contents
    (OUT / "zones.bin").write_bytes(data)
    notice = b"Ferrum time zone tables. IANA tzdb 2026f, converted to a compact transition index.\n\n"
    notice += src("LICENSE") + b"\nData archive: tzdata 2026.6 (only zoneinfo used).\n\n"
    paths = sorted(n for n in wheel.namelist() if ".dist-info/licenses/" in n)
    notice += b"\n".join(wheel.read(n) for n in paths)
    (OUT / "LICENSE-ZONES.txt").write_bytes(notice)
    print(len(identifiers), "names,", len(zones), "zones,", len(data), "bytes,",
          hashlib.sha256(data).hexdigest())


if __name__ == "__main__":
    first, second = map(Path, sys.argv[1:])
    for path, digest in ((first, SOURCE), (second, DATA)):
        if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
            sys.exit(f"Unexpected SHA256 for {path}")
    with tarfile.open(first) as source, zipfile.ZipFile(second) as wheel:
        generate(source, wheel)
