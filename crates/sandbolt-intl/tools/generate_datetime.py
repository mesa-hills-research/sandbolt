#!/usr/bin/env python3
"""Generate DateTimeFormat's tables from the pinned CLDR common archive."""

import argparse
from collections import defaultdict
from datetime import datetime, timezone
from functools import cache
import hashlib
from pathlib import Path
import re
import struct
import sys
from zipfile import ZipFile

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from generate import Cldr, PackedStrings, SHA256, VERSION, tag

STYLES = ("full", "long", "medium", "short")
CALENDARS = {
    "buddhist": ("buddhist", {0: "be"}),
    "chinese": ("chinese", {}),
    "coptic": ("coptic", {1: "am"}),
    "dangi": ("dangi", {}),
    "ethioaa": ("ethiopic-amete-alem", {0: "aa"}),
    "ethiopic": ("ethiopic", {0: "aa", 1: "am"}),
    "hebrew": ("hebrew", {0: "am"}),
    "indian": ("indian", {0: "shaka"}),
    "islamic": ("islamic", {0: "ah", 1: "bh"}),
    "iso8601": ("iso8601", {}),
    "japanese": ("japanese", {232: "meiji", 233: "taisho", 234: "showa", 235: "heisei", 236: "reiwa"}),
    "persian": ("persian", {0: "ap"}),
    "roc": ("roc", {0: "broc", 1: "roc"}),
}
NAME_WIDTHS = (("abbreviated", 3), ("wide", 4), ("narrow", 5))
FIELD = re.compile(r"[a-zA-Z]")
PATH_STEP = re.compile(r"([\w-]+)(?:\[@(\w+)='([^']+)'\])?")


def compile_pattern(pattern, japanese_year=False, lunar_day=False):
    """Encode a field as NUL, field letter and width. Other bytes are literal."""
    # Japanese year notation uses jpanyear only in a textual era date.
    japanese_year = japanese_year and "年" in pattern
    output = []
    i, quoted = 0, False
    while i < len(pattern):
        c = pattern[i]
        i += 1
        if c == "'":
            if pattern[i:i + 1] == "'":
                i += 1
                output.append(c)
            else:
                quoted = not quoted
        elif not quoted and c == "{" and pattern[i:i + 2] in ("0}", "1}"):
            output.append("\0" + pattern[i] + "!")
            i += 2
        elif not quoted and FIELD.fullmatch(c):
            start = i
            while i < len(pattern) and pattern[i] == c:
                i += 1
            if c == "y" and japanese_year:
                c = "f"
            if c == "d" and lunar_day:
                c = "n"
            output.append("\0" + c + chr(33 + i - start))
        else:
            output.append(c)
    if quoted:
        raise ValueError(f"unclosed date pattern quote: {pattern!r}")
    return "".join(output)


def step(name, **attributes):
    return (name, tuple(sorted(attributes.items())))


def path(text):
    return tuple(step(m[1], **({m[2]: m[3]} if m[2] else {}))
                 for p in text.split("/") if (m := PATH_STEP.fullmatch(p)))


def flatten(node, key, values, aliases):
    if node.tag == "alias":
        if node.get("source") != "locale":
            raise ValueError(node.attrib)
        parts = node.get("path").split("/")
        back = parts.count("..")
        aliases[key] = (key[:-back] if back else key) + path("/".join(parts[back:]))
    elif node.get("alt") in (None, "ascii") and node.get("draft") not in ("unconfirmed", "provisional"):
        key += (step(node.tag, **{k: v for k, v in node.attrib.items() if k != "draft"}),)
        if len(node):
            for child in node:
                flatten(child, key, values, aliases)
        elif node.text == "∅∅∅" and len(key) == 4 and key[0][0] == "timeZoneNames":
            # A suppressed zone name stops inheritance. A missing row does
            # not.
            values[key] = ""
        elif node.text not in (None, "↑↑↑", "∅∅∅"):
            values[key] = node.text


class Dates:
    def __init__(self, cldr):
        self.cldr = cldr
        self.periods = {}
        for group in cldr.xml("supplemental/dayPeriods.xml").findall("dayPeriodRuleSet"):
            if "type" in group.attrib:
                continue
            for rules in group:
                data = []
                for rule in rules:
                    def minutes(text):
                        h, m = map(int, text.split(":"))
                        return str(h * 60 + m)
                    if "at" in rule.attrib:
                        start = end = minutes(rule.get("at"))
                    else:
                        start = minutes(rule.get("from") or rule.get("after"))
                        if "after" in rule.attrib:
                            start = str(int(start) + 1)
                        end = minutes(rule.get("before"))
                    data.append((rule.get("type"), start, end))
                for locale in rules.get("locales").split():
                    self.periods[locale] = " ".join("/".join(r) for r in data)

    @cache
    def local(self, locale):
        values, aliases = {}, {}
        if locale in self.cldr.main:
            main = self.cldr.xml(f"main/{locale}.xml")
            root = main.find("dates")
            if root is not None:
                for child in root:
                    if child.tag in ("calendars", "timeZoneNames"):
                        flatten(child, (), values, aliases)
        return values, aliases

    @cache
    def ancestors(self, locale):
        if locale == "root":
            return (locale,)
        return (locale, *self.ancestors(self.cldr.parent(locale)))

    def find(self, locale, key, prefer_ascii=False):
        return self.find_numbered(locale, key, prefer_ascii)[0]

    @cache
    def find_numbered(self, locale, key, prefer_ascii=False, numbers=None):
        name, attrs = key[-1]
        candidates = [(key, False)]
        if numbers is not None:
            candidates.insert(0, (key[:-1] + (step(name, **dict(attrs), numbers=numbers),), True))
        for ancestor in self.ancestors(locale):
            values, aliases = self.local(ancestor)
            for candidate, numbered in candidates:
                if prefer_ascii:
                    name, attrs = candidate[-1]
                    alternate = candidate[:-1] + (step(name, **dict(attrs), alt="ascii"),)
                    if alternate in values:
                        return values[alternate], numbered
                if candidate in values:
                    return values[candidate], numbered
            for i in range(len(key), 0, -1):
                if key[:i] in aliases:
                    return self.find_numbered(locale, aliases[key[:i]] + key[i:], prefer_ascii, numbers)
        return None, False

    def under(self, locale, prefix):
        return {key for parent in self.ancestors(locale) for key in self.local(parent)[0]
                if key[:len(prefix)] == prefix}

    def alias_keys(self, locale, prefix):
        keys = self.under(locale, prefix)
        for parent in self.ancestors(locale):
            aliases = self.local(parent)[1]
            for i in range(len(prefix), 0, -1):
                if prefix[:i] in aliases:
                    target = aliases[prefix[:i]] + prefix[i:]
                    keys.update(prefix + k[len(target):] for k in self.alias_keys(locale, target))
                    return keys
        return keys

    def calendar(self, locale, kind, eras):
        calendar = path(f"calendars/calendar[@type='{kind}']")
        time = calendar + path("dateTimeFormats")
        result = {}
        japanese_year = kind == "japanese" and locale.partition("_")[0] == "ja"
        for style in STYLES:
            stem = calendar + path(f"dateFormats/dateFormatLength[@type='{style}']/dateFormat")
            source = self.find(locale, stem + (step("pattern", numbers="y=jpanyear"),)) if japanese_year else None
            lunar_day = False
            if source is None:
                source, lunar_day = self.find_numbered(
                    locale, stem + path("pattern"), prefer_ascii=True,
                    numbers="d=hanidays" if kind in ("chinese", "dangi") else None)
            if source is not None:
                result[f"#date/{style}"] = compile_pattern(source, japanese_year, lunar_day)
        candidates = time + path("availableFormats")
        for key in self.alias_keys(locale, candidates):
            attrs = dict(key[-1][1])
            skeleton = attrs["id"]
            if "alt" not in attrs and all(c in "GyUrMLdEec" for c in skeleton):
                value = self.find(locale, key, prefer_ascii=True)
                if value is not None:
                    result[f"p/{skeleton}"] = compile_pattern(value, japanese_year)
        self.intervals(locale, time, result, self.alias_keys, japanese_year)
        for width, variant in NAME_WIDTHS:
            for context, local_kind in (("format", "M"), ("stand-alone", "L")):
                stem = calendar + path(f"months/monthContext[@type='{context}']/monthWidth[@type='{width}']")
                count = 13 if kind in ("hebrew", "coptic", "ethiopic", "ethiopic-amete-alem") else 12
                for month in range(1, count + 1):
                    name = self.find(locale, stem + path(f"month[@type='{month}']"))
                    result[f"n/{local_kind}/{variant}/{month}"] = name
                if kind == "hebrew":
                    result[f"n/{local_kind}/{variant}/7L"] = self.find(locale, stem + (step("month", type="7", yeartype="leap"),))
                if kind in ("chinese", "dangi"):
                    result[f"n/{local_kind}/{variant}/leap"] = self.find(locale, calendar + path(
                        f"monthPatterns/monthPatternContext[@type='{context}']/monthPatternWidth[@type='{width}']/monthPattern[@type='leap']"))
            section = {3: "eraAbbr", 4: "eraNames", 5: "eraNarrow"}[variant]
            for era_id, name in eras.items():
                value = self.find(locale, calendar + path(f"eras/{section}/era[@type='{era_id}']"))
                result[f"n/G/{variant}/{name}"] = value
        if kind in ("chinese", "dangi"):
            for context, letter in (("format", "M"), ("stand-alone", "L")):
                result[f"n/{letter}/1/leap"] = (self.find(locale, calendar + path(
                    f"monthPatterns/monthPatternContext[@type='{context}']/monthPatternWidth[@type='numeric']/monthPattern[@type='leap']")) or
                    result[f"n/{letter}/3/leap"])
            stem = calendar + path("cyclicNameSets/cyclicNameSet[@type='years']/cyclicNameContext[@type='format']/cyclicNameWidth[@type='abbreviated']")
            for year in range(1, 61):
                result[f"n/U/3/{year}"] = self.find(locale, stem + path(f"cyclicName[@type='{year}']"))
        return result

    def intervals(self, locale, time, output, keys, japanese_year=False):
        intervals = time + path("intervalFormats")
        fallback = self.find(locale, intervals + path("intervalFormatFallback"))
        if fallback is not None:
            output["#range"] = compile_pattern(fallback)
        for key in keys(locale, intervals):
            if key[-1][0] != "greatestDifference" or "alt" in dict(key[-1][1]):
                continue
            skeleton = dict(key[-2][1])["id"]
            difference = dict(key[-1][1])["id"]
            value = self.find(locale, key)
            if value is None:
                continue
            for prefix in ("latestFirst:", "earliestFirst:"):
                if value.startswith(prefix):
                    value = value[len(prefix):]
                    if prefix == "latestFirst:":
                        difference += "!"
                    break
            output[f"r/{skeleton}/{difference}"] = compile_pattern(value, japanese_year)

    def locale(self, locale):
        out = {}
        if locale == "ja":
            rules = self.cldr.xml("rbnf/ja.xml").findtext("rbnf/rulesetGrouping[@type='SpelloutRules']/rbnfRules")
            year = rules.split("%spellout-numbering-year-latn:\n", 1)[1].split("\n%", 1)[0]
            out["#first-year"] = re.search(r"^1: (.+);$", year, re.MULTILINE)[1]
        # Only the names use main locale inheritance. The supplemental
        # clock rules can carry across scripts without mixing their text.
        rules_locale = locale
        while rules_locale not in self.periods:
            rules_locale = rules_locale.rpartition("_")[0] or "root"
        out["#periods"] = self.periods[rules_locale]
        calendar = path("calendars/calendar[@type='gregorian']")
        date_time = calendar + path("dateTimeFormats")
        for style in STYLES:
            for what in ("date", "time"):
                value = self.find(locale, calendar + path(
                    f"{what}Formats/{what}FormatLength[@type='{style}']/{what}Format/pattern"),
                    prefer_ascii=True)
                out[f"#{what}/{style}"] = compile_pattern(value)
            stem = date_time + path(f"dateTimeFormatLength[@type='{style}']")
            default = (self.find(locale, stem + path("dateTimeFormat/pattern")) or
                       self.find(locale, stem + path("dateTimeFormat[@type='standard']/pattern")))
            at_time = self.find(locale, stem + path("dateTimeFormat[@type='atTime']/pattern"))
            out[f"#join/{style}"] = compile_pattern(at_time or default)
            if style == "medium":
                out["#join/interval"] = compile_pattern(default)
        for key in self.under(locale, date_time + path("availableFormats")):
            attrs = dict(key[-1][1])
            skeleton = attrs["id"]
            if "alt" not in attrs and all(c in "GyMLdEecabBhHKkmsSvzOVXx" for c in skeleton):
                out["p/" + skeleton] = compile_pattern(self.find(locale, key, prefer_ascii=True))
        self.intervals(locale, date_time, out, self.under)
        for width, kind in NAME_WIDTHS:
            for context, local_kind in (("format", "M"), ("stand-alone", "L")):
                for i in range(1, 13):
                    name = self.find(locale, calendar + path(
                        f"months/monthContext[@type='{context}']/monthWidth[@type='{width}']/month[@type='{i}']"))
                    out[f"n/{local_kind}/{kind}/{i}"] = name
                for idx, day in enumerate(("sun", "mon", "tue", "wed", "thu", "fri", "sat")):
                    name = self.find(locale, calendar + path(
                        f"days/dayContext[@type='{context}']/dayWidth[@type='{width}']/day[@type='{day}']"))
                    out[f"n/{'E' if local_kind == 'M' else 'c'}/{kind}/{idx}"] = name
            for period, _, _ in (part.split("/") for part in out["#periods"].split()):
                name = self.find(locale, calendar + path(
                    f"dayPeriods/dayPeriodContext[@type='format']/dayPeriodWidth[@type='{width}']/dayPeriod[@type='{period}']"))
                out[f"n/B/{kind}/{period}"] = name
            for period in ("am", "pm"):
                out[f"n/a/{kind}/{period}"] = self.find(locale, calendar + path(
                    f"dayPeriods/dayPeriodContext[@type='format']/dayPeriodWidth[@type='{width}']/dayPeriod[@type='{period}']"))
            for era, name in ((0, "bce"), (1, "ce")):
                section = {3: "eraAbbr", 4: "eraNames", 5: "eraNarrow"}[kind]
                out[f"n/G/{kind}/{name}"] = self.find(locale, calendar + path(f"eras/{section}/era[@type='{era}']"))
        for key, value in self.local(locale)[0].items():
            if key[0][0] == "timeZoneNames":
                if key[1][0] in ("hourFormat", "gmtFormat", "regionFormat"):
                    if not key[1][1]:
                        out[f"z/{key[1][0]}"] = value
                elif len(key) == 4 and key[1][0] in ("zone", "metazone"):
                    group = "m" if key[1][0] == "metazone" else "z"
                    name = dict(key[1][1])["type"]
                    out[f"{group}/{name}/{key[2][0]}/{key[3][0]}"] = value
        for name, (kind, eras) in CALENDARS.items():
            out.update((f"c/{name}/{key}", value) for key, value in self.calendar(locale, kind, eras).items())
        self.find_numbered.cache_clear()
        return {key: value for key, value in out.items() if value is not None}

    def zones(self):
        def timestamp(text):
            return int(datetime.fromisoformat(text).replace(tzinfo=timezone.utc).timestamp()) if text else ""
        def offset(text):
            sign = -1 if text[0] == "-" else 1
            seconds = 0
            for value, unit in zip(text[1:].split(":"), (3600, 60, 1)):
                seconds += int(value) * unit
            return sign * seconds

        def interval(entry):
            value = f"{timestamp(entry.get('from'))}/{timestamp(entry.get('to'))}/{entry.get('mzone')}"
            if "stdOffset" in entry.attrib:
                value += f"/{offset(entry.attrib['stdOffset'])}/{offset(entry.attrib['dstOffset'])}"
            return value

        zones = {}
        for zone in self.cldr.xml("supplemental/metaZones.xml").findall("metaZones/metazoneInfo/timezone"):
            zones[zone.get("type")] = [interval(entry) for entry in zone]
        for _, item in self.cldr.types("bcp47/timezone.xml"):
            aliases = item.get("alias", "").split()
            target = next((name for name in aliases if name in zones), None)
            if target:
                for name in aliases:
                    zones.setdefault(name, zones[target])
        return {f"{name}/{i}": interval for name, intervals in zones.items()
                for i, interval in enumerate(intervals)}

    def generate(self):
        return self.pack(self.locale, self.zones())

    def pack(self, locale_rows, zone_rows):
        local = set(self.cldr.locales)
        locales = {ancestor for locale in local for ancestor in self.ancestors(locale)}
        data = {locale: locale_rows(locale) for locale in locales}
        data["#zones"] = zone_rows
        # Lookup can match a region without a script when CLDR supplies the
        # likely script's patterns. The alias inherits the target's records.
        if self.cldr.exposed is None:
            aliases = {}
            for locale in sorted(local):
                match = re.fullmatch(r"(\w+)_([A-Z][a-z]{3})_([A-Z]{2}|\d{3})", locale)
                if match:
                    language, _, region = match.groups()
                    short = f"{language}_{region}"
                    if short not in data and self.cldr.likely.get(tag(short)) == locale.replace("_", "-"):
                        aliases[short] = locale
            exposed = local | aliases.keys()
        else:
            aliases = {name: source for name, source in self.cldr.exposed.items() if name != source}
            exposed = self.cldr.exposed
        for alias, target in aliases.items():
            data[alias] = data[target]
        ordered = sorted(data, key=tag)
        ids = {locale: i for i, locale in enumerate(ordered)}
        assert len(ids) <= 0x7fff
        packed = PackedStrings()
        string_ids = {}
        references = bytearray()

        def string_id(text):
            if text not in string_ids:
                string_ids[text] = len(string_ids)
                references.extend(struct.pack("<I", packed.reference(text)))
            return string_ids[text]

        index = bytearray()
        lists = {}
        lists_bytes = bytearray()
        for locale in ordered:
            name = tag(locale)
            parent = None if locale in ("#zones", "root") else aliases.get(locale, self.cldr.parent(locale))
            inherited = data[parent] if parent is not None else {}
            parent_only = locale not in exposed
            parent_id = 0x7fff if parent is None else ids[parent] | (0x8000 if parent_only else 0)
            entries = tuple(sorted((k, v) for k, v in data[locale].items() if inherited.get(k) != v))
            if entries not in lists:
                start = len(lists_bytes)
                for key, value in entries:
                    lists_bytes.extend(struct.pack("<HH", string_id(key), string_id(value)))
                lists[entries] = (start, len(lists_bytes))
            index.extend(struct.pack("<IIIH", packed.reference(name), *lists[entries], parent_id))
        header = struct.pack("<III", len(index), len(lists_bytes), len(references))
        return header + index + lists_bytes + references + packed.pool


class ZoneLocations:
    def __init__(self, dates):
        self.dates = dates
        self.cldr = dates.cldr
        self.aliases = {}
        countries = defaultdict(list)
        self.zones = {}
        for _, item in self.cldr.types("bcp47/timezone.xml"):
            aliases = item.get("alias", "").split()
            if not aliases or item.get("deprecated") == "true":
                continue
            canonical = aliases[0]
            self.aliases.update(dict.fromkeys(aliases, canonical))
            region = item.get("region") or (item["name"][:2].upper() if len(item["name"]) == 5 else None)
            if region is not None:
                countries[region].append(canonical)
                self.zones[f"t/{canonical}"] = region
        self.countries = set(countries)
        meta = self.cldr.xml("supplemental/metaZones.xml")
        primary = {e.attrib["iso3166"]: self.aliases[e.text] for e in meta.findall("primaryZones/primaryZone")}
        for region, zones in countries.items():
            # A territory with only one zone needs no explicit primary mapping.
            zone = zones[0] if len(zones) == 1 else primary.get(region)
            if zone is not None:
                self.zones[f"p/{zone}"] = region
        for alias, canonical in self.aliases.items():
            if alias != canonical:
                self.zones[f"a/{alias}"] = canonical
        for entry in meta.findall("metaZones/mapTimezones/mapZone"):
            name, region, zone = (entry.attrib[key] for key in ("other", "territory", "type"))
            self.zones[f"m/{name}/{region}"] = self.aliases[zone]

    def locale(self, locale):
        result = {}
        for key, text in self.dates.local(locale)[0].items():
            if len(key) == 3 and key[0][0] == "timeZoneNames" and key[1][0] == "zone" and key[2][0] == "exemplarCity":
                name = dict(key[1][1])["type"]
                if name == self.aliases.get(name):
                    result[f"c/{name}"] = text
            elif key == path("timeZoneNames/fallbackFormat"):
                result["#fallback"] = text
        if locale in self.cldr.main:
            for name in self.cldr.xml(f"main/{locale}.xml").findall("localeDisplayNames/territories/territory"):
                region = name.attrib["type"]
                if (region in self.countries and "alt" not in name.attrib and
                        name.get("draft") not in ("unconfirmed", "provisional") and name.text not in (None, "↑↑↑", "∅∅∅")):
                    result[f"t/{region}"] = name.text
        return result

    def generate(self):
        return self.dates.pack(self.locale, self.zones)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    with args.archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if digest != SHA256:
        parser.error(f"CLDR {VERSION} SHA-256 mismatch: {digest}")
    with ZipFile(args.archive) as archive:
        dates = Dates(Cldr(archive))
        files = {"datetime.bin": dates.generate(), "zone-locations.bin": ZoneLocations(dates).generate()}
    for name, content in files.items():
        output = Path(__file__).resolve().parent.parent / "data" / name
        if args.check:
            if output.read_bytes() != content:
                parser.error(f"{output.name} differs from the generated table")
        else:
            output.write_bytes(content)


if __name__ == "__main__":
    main()
