"""Build Ferrum's read-only locale index using the Python standard library.

    python tools/cldr_tables.py path/to/cldr-common-49.zip

The checked-in table is used directly by the Rust runtime. Locale records
only contain overrides. A sorted key dictionary and deduplicated UTF-8 pool
keep searches and parent fallback allocation-free.
"""
import hashlib
import struct
import sys
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

URL = "https://unicode.org/Public/cldr/49/cldr-common-49.zip"
SHA256 = "78403d8d6fb1fed6e208bf9001bf5be00bb5abfd9f8110dae062bf49309d6a89"
OUT = Path(__file__).resolve().parents[1] / "crates/ferrum_js/src/intl"


def tag(name):
    return name.replace("_", "-")


def put(row, name, value):
    if value and value not in {"↑↑↑", "∅∅∅"}:
        row[name] = value


def numbers(row, doc):
    num = doc.find("numbers")
    if num is None:
        return
    for key in ("defaultNumberingSystem", "minimumGroupingDigits"):
        put(row, key, num.findtext(key))
    for system in num.findall("otherNumberingSystems/*"):
        put(row, "other/" + system.tag, system.text)
    for symbols in num.findall("symbols"):
        system = symbols.get("numberSystem")
        for item in symbols:
            if item.tag != "alias" and not item.get("alt"):
                put(row, f"sym/{system}/{item.tag}", item.text)
    for form in ("decimal", "percent", "currency", "scientific"):
        for group in num.findall(form + "Formats"):
            system = group.get("numberSystem", "latn")
            for length in group.findall(form + "FormatLength"):
                size = length.get("type", "normal")
                for fmt in length.findall(form + "Format"):
                    kind = fmt.get("type", "standard")
                    for item in fmt.findall("pattern"):
                        alt = item.get("alt", "")
                        if alt not in ("", "alphaNextToNumber"):
                            continue
                        if size == "normal":
                            name = f"pat/{system}/{form}/{kind}/{alt}"
                        else:
                            power = len(item.get("type", "1")) - 1
                            count = item.get("count", "other")
                            name = f"cmp/{system}/{form}/{size}/{power}/{count}/{alt}"
                        put(row, name, item.text)
            for item in group.findall("unitPattern"):
                put(row, f"currencyName/{item.get('count')}", item.text)
    for currency in num.findall("currencies/currency"):
        code = currency.get("type")
        for item in currency:
            if item.tag == "displayName" and not item.get("alt"):
                put(row, f"currency/{code}/name/{item.get('count', '')}", item.text)
            elif item.tag == "symbol" and item.get("alt", "") in ("", "narrow"):
                put(row, f"currency/{code}/symbol/{item.get('alt', '')}", item.text)
    for item in num.findall("miscPatterns/pattern"):
        if item.get("type") in ("range", "approximately"):
            put(row, "misc/" + item.get("type"), item.text)


def lists_and_relative(row, doc):
    for group in doc.findall("listPatterns/listPattern"):
        kind = group.get("type", "standard")
        for item in group.findall("listPatternPart"):
            put(row, f"list/{kind}/{item.get('type')}", item.text)
    for field in doc.findall("dates/fields/field"):
        kind = field.get("type")
        if kind.split("-")[0] not in ("year", "quarter", "month", "week", "day", "hour", "minute", "second"):
            continue
        for rel in field.findall("relative"):
            if not rel.get("alt"):
                put(row, f"rel/{kind}/{rel.get('type')}", rel.text)
        for table in field.findall("relativeTime"):
            for rel in table.findall("relativeTimePattern"):
                if not rel.get("alt") and not rel.get("case"):
                    put(row, f"rel/{kind}/{table.get('type')}/{rel.get('count')}", rel.text)


SIMPLE = set("""
acre bit byte celsius centimeter day degree fahrenheit fluid-ounce foot gallon gigabit
gigabyte gram hectare hour inch kilobit kilobyte kilogram kilometer liter megabit
megabyte meter microsecond mile mile-scandinavian milliliter millimeter millisecond
minute month nanosecond ounce percent petabyte pound second stone terabit terabyte
week yard year
""".split())


def units(row, doc):
    put(row, "duration/hms", doc.findtext("units/durationUnit[@type='hms']/durationUnitPattern"))
    for width in doc.findall("units/unitLength"):
        name = width.get("type")
        for definition in width.findall("unit"):
            kind = definition.get("type").partition("-")[2]
            if not all(k in SIMPLE for k in kind.split("-per-")):
                continue
            for pattern in definition.findall("unitPattern"):
                if not pattern.get("alt") and not pattern.get("case"):
                    put(row, f"unit/{name}/{kind}/{pattern.get('count')}", pattern.text)
            put(row, f"unit/{name}/{kind}/per", definition.findtext("perUnitPattern"))
        put(row, f"unit/{name}/per", width.findtext("compoundUnit[@type='per']/compoundUnitPattern"))


def display_names(row, doc):
    names = doc.find("localeDisplayNames")
    if names is not None:
        for key in ("localePattern", "localeSeparator"):
            put(row, f"display/{key}", names.findtext("localeDisplayPattern/" + key))
        for group, kind in (("languages", "language"), ("territories", "region"),
                            ("scripts", "script"), ("variants", "variant"), ("types", "calendar")):
            for item in names.findall(f"{group}/*"):
                if kind == "calendar" and (item.get("key") != "calendar" or item.get("scope")):
                    continue
                if item.get("alt", "") not in ("", "short") or not item.get("type"):
                    continue
                code = tag(item.get("type"))
                if kind == "variant":
                    code = code.lower()
                if kind == "calendar":
                    code = {"gregorian": "gregory", "ethiopic-amete-alem": "ethioaa"}.get(code, code)
                alt = item.get("alt", "")
                put(row, f"display/{kind}/{code}/{alt}", item.text)
    for field in doc.findall("dates/fields/field"):
        key, _, style = field.get("type").partition("-")
        key = {"zone": "timeZoneName", "week": "weekOfYear", "dayperiod": "dayPeriod"}.get(key, key)
        for name in field.findall("displayName"):
            if not name.get("alt"):
                put(row, f"display/dateTimeField/{key}/{style}", name.text)


def dates(row, doc):
    """Date and time fields, CLDR skeletons, and interval patterns."""
    for cal in doc.findall("dates/calendars/calendar"):
        name = cal.get("type")
        name = {"gregorian": "gregory", "ethiopic-amete-alem": "ethioaa"}.get(name, name)
        for what in ("month", "day", "dayPeriod"):
            if what != "month" and name != "gregory":
                continue
            for context in cal.findall(f"{what}s/{what}Context"):
                kind = "s" if context.get("type") == "stand-alone" else "f"
                for width in context.findall(what + "Width"):
                    width_name = width.get("type")
                    if width_name not in ("wide", "narrow", "abbreviated"):
                        continue
                    for item in width.findall(what):
                        if not item.get("alt"):
                            leap = "-leap" if item.get("yeartype") == "leap" else ""
                            key = f"{name}/{what}/{kind}/{width_name}/{item.get('type')}{leap}"
                            put(row, key, item.text)
        if name in ("chinese", "dangi"):
            for item in cal.findall("cyclicNameSets/cyclicNameSet[@type='years']//cyclicNameWidth[@type='abbreviated']/cyclicName"):
                put(row, f"{name}/yearName/{item.get('type')}", item.text)
            for ctx in cal.findall("monthPatterns/monthPatternContext"):
                for width in ctx.findall("monthPatternWidth"):
                    key = f"{name}/leap/{ctx.get('type')}/{width.get('type')}"
                    put(row, key, width.findtext("monthPattern[@type='leap']"))
        for eras in cal.findall("eras/*"):
            for item in eras.findall("era"):
                if not item.get("alt"):
                    put(row, f"{name}/{eras.tag}/{item.get('type')}", item.text)
        if name not in ("gregory", "generic", "chinese", "dangi", "japanese", "buddhist", "persian", "iso8601"):
            continue
        for kind in ("date", "time", "dateTime"):
            for length in cal.findall(f"{kind}Formats/{kind}FormatLength"):
                for pattern in length.findall(kind + "Format"):
                    sub = pattern.get("type", "")
                    if sub in ("", "atTime"):
                        put(row, f"{name}/{kind}/{length.get('type')}/{sub}", pattern.findtext("pattern"))
        for f in cal.findall("dateTimeFormats/availableFormats/dateFormatItem"):
            if not f.get("alt") and f.get("count", "other") == "other":
                put(row, f"{name}/pattern/{f.get('id')}", f.text)
        if name != "gregory":
            continue
        for f in cal.findall("dateTimeFormats/intervalFormats"):
            put(row, "interval", f.findtext("intervalFormatFallback"))
            for item in f.findall("intervalFormatItem"):
                for diff in item.findall("greatestDifference"):
                    if not diff.get("alt"):
                        put(row, f"interval/{item.get('id')}/{diff.get('id')}", diff.text)
    for item in doc.findall("dates/timeZoneNames/*"):
        if item.tag in ("hourFormat", "gmtFormat", "gmtZeroFormat", "regionFormat") and not item.get("type"):
            put(row, item.tag, item.text)
        if item.tag not in ("zone", "metazone"):
            continue
        key = "tz/" + item.get("type")
        put(row, key + "/city", item.findtext("exemplarCity"))
        for size in ("long", "short"):
            for form in item.findall(size + "/*"):
                if not form.get("alt"):
                    put(row, f"{key}/{size}/{form.tag}", form.text)


def date_rules(root, load):
    from datetime import datetime

    def clock(value):
        h, m = map(int, value.split(":"))
        return 60 * h + m

    def instant(value):
        if not value:
            return ""
        date = datetime.fromisoformat(value)
        return str(int((date - datetime(1970, 1, 1)).total_seconds()))

    for group in load("dayPeriods").find("dayPeriodRuleSet"):
        rules = []
        for item in group:
            if item.get("at"):
                start = clock(item.get("at"))
                end = start
            else:
                start, end = clock(item.get("from")), clock(item.get("before"))
            rules.append(f"{start}/{end}/{item.get('type')}")
        for locale in group.get("locales").split():
            put(root, "period/" + tag(locale), " ".join(rules))
    for zone in load("metaZones").findall(".//metazoneInfo/timezone"):
        mappings = []
        for item in zone.findall("usesMetazone"):
            first, last = instant(item.get("from")), instant(item.get("to"))
            mappings.append(f"{first}/{last}/{item.get('mzone')}")
        put(root, "meta/" + zone.get("type"), " ".join(mappings))


def supplemental(z, rows):
    def load(name):
        return ET.fromstring(z.read(f"common/supplemental/{name}.xml"))

    root = rows["root"]
    data = load("supplementalData")
    date_rules(root, load)
    for unit in sorted(SIMPLE):
        put(root, "unit/" + unit, "1")
    parents = {}
    for group in data.findall("parentLocales"):
        if not group.get("component"):
            for item in group:
                for key in item.get("locales").split():
                    parents[tag(key)] = tag(item.get("parent"))
    for item in data.findall("currencyData/fractions/info"):
        put(root, "digits/" + item.get("iso4217"), item.get("digits"))
    for item in load("numberingSystems").findall(".//numberingSystem"):
        if item.get("type") == "numeric":
            put(root, "nu/" + item.get("id"), item.get("digits"))
    for source, key in (("plurals", "cardinal"), ("ordinals", "ordinal")):
        for group in load(source).findall(".//pluralRules"):
            rules = []
            for item in group:
                expr = item.text.split("@")[0].strip()
                if expr:
                    rules.append(item.get("count") + ":" + " ".join(expr.split()))
            for loc in group.get("locales").split():
                put(root, f"{key}/{tag(loc)}", "|".join(rules) or "-")
    for group in load("pluralRanges").findall(".//pluralRanges"):
        rules = []
        for item in group:
            rules.append(f"{item.get('start')}/{item.get('end')}={item.get('result')}")
        for loc in group.get("locales").split():
            put(root, "ranges/" + tag(loc), "|".join(rules))
    for line in z.read("common/properties/scriptMetadata.txt").decode().splitlines():
        if line and not line.startswith("#"):
            cells = [s.strip() for s in line.split(";")]
            if len(cells) > 6:
                put(root, "dir/" + cells[0], {"YES": "rtl", "NO": "ltr"}.get(cells[6]))
    for zone in load("windowsZones").findall(".//mapZone[@territory='001']"):
        put(root, "windows/" + zone.get("other"), zone.get("type").split()[0])
    for item in data.find("weekData"):
        if item.tag not in ("minDays", "firstDay", "weekendStart", "weekendEnd") or item.get("alt"):
            continue
        for region in item.get("territories").split():
            put(root, f"{item.tag}/{region}", item.get("day", item.get("count")))
    for item in data.findall("timeData/hours"):
        for region in item.get("regions").split():
            preferred = {"H": "h23", "h": "h12", "K": "h11", "k": "h24"}[item.get("preferred")]
            put(root, f"hours/{tag(region)}", preferred)
    for item in data.findall("calendarPreferenceData/calendarPreference"):
        for region in item.get("territories").split():
            put(root, f"calendars/{region}", item.get("ordering").replace("gregorian", "gregory"))
    for name in sorted(z.namelist()):
        if not name.startswith("common/bcp47/") or not name.endswith(".xml"):
            continue
        for key in ET.fromstring(z.read(name)).findall(".//key"):
            k = key.get("name")
            for item in key.findall("type"):
                code = item.get("name")
                preferred = item.get("preferred", code)
                if preferred != code:
                    put(root, f"alias/{k}/{code}", preferred)
                for alias in item.get("alias", "").lower().split():
                    if all(part.isalnum() and 3 <= len(part) <= 8 for part in alias.split("-")):
                        put(root, f"alias/{k}/{alias}", preferred)
    # Exclude private tailoring, standard/search, and obsolete names.
    collation = ET.fromstring(z.read("common/bcp47/collation.xml")).find(".//key[@name='co']")
    names = {e.get("alias", e.get("name")): e.get("name") for e in collation
             if e.get("deprecated") != "true" and e.get("name") not in ("search", "standard")}
    for name in sorted(z.namelist()):
        if not name.startswith("common/collation/") or not name.endswith(".xml"):
            continue
        locale = tag(Path(name).stem)
        doc = ET.fromstring(z.read(name))
        types = {e.get("type") for e in doc.findall("collations/collation")}
        values = sorted(names[t] for t in types if t in names)
        if values:
            put(root, "co/" + locale, " ".join(values))
    for item in load("supplementalMetadata").find("metadata/alias"):
        if item.tag in ("languageAlias", "scriptAlias", "territoryAlias", "variantAlias", "subdivisionAlias"):
            put(root, f"{item.tag}/{tag(item.get('type'))}", tag(item.get("replacement")))
    for item in load("likelySubtags").findall(".//likelySubtag"):
        put(root, "likely/" + tag(item.get("from")), tag(item.get("to")))
    # ECMA-402 AvailableCanonicalCurrencies includes known historical
    # currencies when they have names, regardless of current tender status.
    currencies = {key.split("/")[1] for key in rows["en"]
                  if key.startswith("currency/") and key.endswith("/name/")}
    put(root, "supported/currency", " ".join(sorted(currencies)))
    put(root, "supported/unit", " ".join(sorted(SIMPLE)))
    put(root, "supported/numberingSystem", " ".join(sorted(k[3:] for k in root if k.startswith("nu/"))))
    co = {v for k, value in root.items() if k.startswith("co/") for v in value.split()}
    put(root, "supported/collation", " ".join(sorted(co)))
    return parents


def encode(rows, parents):
    locales = sorted(rows)
    ids = {name: i for i, name in enumerate(locales)}
    keys = sorted(set().union(*(row.keys() for row in rows.values())))
    key_ids = {k: i for i, k in enumerate(keys)}
    assert max(len(keys), len(locales)) < 65536
    text = bytearray()
    offsets = {}

    def pool(s):
        if s not in offsets:
            assert "\0" not in s
            offsets[s] = len(text)
            text.extend(s.encode("utf-8"))
            text.append(0)
        return offsets[s]

    table = bytearray()
    index = bytearray()
    for name in locales:
        parent = parents.get(name, name.rpartition("-")[0] or "root")
        while parent not in rows:
            parent = parent.rpartition("-")[0] or "root"
        assert name == "root" or name != parent
        row = rows[name]
        index.extend(struct.pack("<IHHI", pool(name), ids[parent], len(row), len(table)))
        for k, v in sorted(row.items()):
            table.extend(struct.pack("<HI", key_ids[k], pool(v)))
    dictionary = b"".join(struct.pack("<I", pool(k)) for k in keys)
    header = struct.pack("<4sHHII", b"FCL1", len(locales), ids["root"], len(keys), len(table))
    return header + index + dictionary + table + text


def main(path):
    if hashlib.sha256(path.read_bytes()).hexdigest() != SHA256:
        sys.exit("Expected CLDR 49 from " + URL)
    rows = {}
    with zipfile.ZipFile(path) as z:
        for name in sorted(z.namelist()):
            if not name.startswith("common/main/") or not name.endswith(".xml"):
                continue
            locale = tag(Path(name).stem)
            doc = ET.fromstring(z.read(name))
            row = rows[locale] = {}
            dates(row, doc)
            display_names(row, doc)
            numbers(row, doc)
            lists_and_relative(row, doc)
            units(row, doc)
        parents = supplemental(z, rows)
        data = encode(rows, parents)
        OUT.mkdir(exist_ok=True)
        (OUT / "cldr.bin").write_bytes(data)
        (OUT / "LICENSE-CLDR.txt").write_bytes(z.read("LICENSE"))
        print(len(rows), "locales,", len(data), "bytes,", hashlib.sha256(data).hexdigest())


if __name__ == "__main__":
    main(Path(sys.argv[1]))
