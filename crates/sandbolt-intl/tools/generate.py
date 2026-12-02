#!/usr/bin/env python3
"""Generate Intl tables from the pinned CLDR common archive."""

import argparse
from collections import defaultdict
from functools import cache
import hashlib
import json
from pathlib import Path
import re
import struct
import unicodedata
import xml.etree.ElementTree as ET
from zipfile import ZipFile

VERSION = "49"
SHA256 = "78403d8d6fb1fed6e208bf9001bf5be00bb5abfd9f8110dae062bf49309d6a89"
LIST_TYPES = ("standard", "standard-short", "standard-narrow", "or", "or-short",
              "or-narrow", "unit", "unit-short", "unit-narrow")
LIST_SLOTS = ("2", "start", "middle", "end")
DAYS = ("mon", "tue", "wed", "thu", "fri", "sat", "sun")


def tag(value):
    return value.lower().replace("_", "-")


def literal(value):
    return "".join(f"\\u{{{ord(c):x}}}" if unicodedata.category(c) == "Cf" else c
                   for c in json.dumps(value, ensure_ascii=False))


def rows(name, row_type, values):
    return (f"#[rustfmt::skip]\npub(crate) static {name}: &[{row_type}] = &[\n"
            + "".join(f"    {value},\n" for value in values) + "];\n")


def strings(values):
    return "&[" + ", ".join(map(literal, values)) + "]"


def pairs(name, values):
    return rows(name, "(&str, &str)", (f"({literal(k)}, {literal(v)})"
                                      for k, v in sorted(values.items())))


class PackedStrings:
    """Little-endian row length, fixed-width rows, then interned UTF-8 bytes."""

    def __init__(self):
        self.index = {}
        self.pool = bytearray()
        self.rows = bytearray()

    def reference(self, text):
        if text not in self.index:
            encoded = text.encode()
            assert len(encoded) < 256 and len(self.pool) < 1 << 24
            self.index[text] = len(self.pool) | len(encoded) << 24
            self.pool.extend(encoded)
        return self.index[text]

    def add(self, *strings):
        for text in strings:
            self.rows.extend(struct.pack("<I", self.reference(text)))

    def finish(self):
        return struct.pack("<I", len(self.rows)) + self.rows + self.pool


class Cldr:
    def __init__(self, archive):
        self.archive = archive
        self.metadata = self.xml("supplemental/supplementalMetadata.xml")
        self.supplemental = self.xml("supplemental/supplementalData.xml")
        self.likely = {tag(e.attrib["from"]): e.attrib["to"].replace("_", "-") for e in
                       self.xml("supplemental/likelySubtags.xml").iter("likelySubtag")}
        self.parents = {}
        for group in self.supplemental.findall("parentLocales"):
            if "component" not in group.attrib:
                for e in group:
                    self.parents.update(dict.fromkeys(e.attrib["locales"].split(), e.attrib["parent"]))
        self.main = {Path(p).stem for p in archive.namelist()
                     if p.startswith("common/main/") and p.endswith(".xml")}
        modern = {fields[0] for fields in self.properties("coverageLevels.txt")
                  if fields[1] == "modern"}
        self.locales = {locale for locale in self.main if any(
            locale == base or locale.startswith(base + "_") for base in modern)}
        self.defaults = self.metadata.find("metadata/defaultContent").attrib["locales"].split()
        self.locales.update(locale for locale in self.defaults if any(
            locale == base or locale.startswith(base + "_") for base in modern))
        self.locales.update({"nb", "nb_NO"})  # CLDR puts Norwegian Bokmål under modern `no`.
        self.coverage = self.locales.copy()
        self.exposed = None

    def regional_aliases(self):
        aliases = {}
        for locale in sorted(self.coverage):
            match = re.fullmatch(r"(\w+)_([A-Z][a-z]{3})_([A-Z]{2}|\d{3})", locale)
            if match:
                short = f"{match[1]}_{match[3]}"
                if short not in self.coverage and self.likely.get(tag(short)) == locale.replace("_", "-"):
                    aliases[short] = locale
        return aliases

    def subset(self, requested):
        if not isinstance(requested, list) or any(not isinstance(locale, str) for locale in requested):
            raise ValueError("Expected a JSON array of locale tags")
        known = {tag(locale): (locale, locale) for locale in self.coverage}
        known.update((tag(alias), (alias, source)) for alias, source in self.regional_aliases().items())
        self.exposed = {"en_US": "en_US"}
        for locale in requested:
            if locale.lower() not in known:
                raise ValueError(f"Unsupported locale {locale!r}")
            name, source = known[locale.lower()]
            self.exposed[name] = source

        defaults = defaultdict(list)
        for locale in self.defaults:
            if locale in self.coverage:
                defaults[self.parent(locale)].append(locale)
        pending = list(self.exposed.values())
        self.locales = set()
        while pending:
            locale = pending.pop()
            if locale in self.locales:
                continue
            self.locales.add(locale)
            if locale != "root":
                pending.extend((self.parent(locale), *defaults[locale]))

    def exposed_locales(self):
        if self.exposed is not None:
            return sorted(self.exposed.items())
        return [(locale, locale) for locale in sorted(self.locales)]

    @cache
    def xml(self, path):
        return ET.fromstring(self.archive.read("common/" + path))

    def properties(self, path):
        for line in self.archive.read("common/properties/" + path).decode().splitlines():
            fields = line.split("#", 1)[0].strip()
            if fields:
                yield [field.strip() for field in fields.split(";")]

    def parent(self, locale):
        return self.parents.get(locale, locale.rpartition("_")[0] or "root")

    @cache
    def main_value(self, locale, path):
        if locale in self.main:
            e = self.xml(f"main/{locale}.xml").find(path)
            if e is not None and e.text not in (None, "↑↑↑"):
                return e.text
        if locale != "root":
            return self.main_value(self.parent(locale), path)
        raise ValueError((locale, path))

    @cache
    def list_pattern(self, locale, kind, part, original):
        if locale in self.main:
            patterns = self.xml(f"main/{locale}.xml").findall("listPatterns/listPattern")
            pattern = next((e for e in patterns if e.get("type", "standard") == kind), None)
            if pattern is not None:
                e = pattern.find(f"listPatternPart[@type='{part}']")
                if e is not None and e.text not in (None, "↑↑↑"):
                    return e.text
                alias = pattern.find("alias")
                if alias is not None:
                    assert alias.attrib["source"] == "locale"
                    m = re.fullmatch(r"\.\./listPattern(?:\[@type='([^']+)'\])?", alias.attrib["path"])
                    assert m, alias.attrib
                    return self.list_pattern(original, m[1] or "standard", part, original)
        if locale == "root":
            raise ValueError((locale, kind, part))
        return self.list_pattern(self.parent(locale), kind, part, original)

    def types(self, path):
        for key in self.xml(path).iter("key"):
            for t in key:
                yield key.attrib["name"], t.attrib

    def generate(self):
        output = [f"//! Tables from CLDR {VERSION}. See `LICENSE-UNICODE`.\n"
                  "//! Generated by `tools/generate.py`.\n"]
        language = {}
        rules = []
        legacy_variants = {}
        for e in self.metadata.iter("languageAlias"):
            key, replacement = tag(e.attrib["type"]), tag(e.attrib["replacement"])
            match = re.fullmatch(r"([a-z]{2,3}|[a-z]{5,8})(?:-([a-z]{4}))?"
                                 r"(?:-([a-z]{2}|[0-9]{3}))?"
                                 r"((?:-(?:[a-z0-9]{5,8}|[0-9][a-z0-9]{3}))*)", key)
            if match is None:
                continue
            lang, script, region, variants = match.groups()
            variants = sorted(variants[1:].split("-")) if variants else []
            if script is None and region is None and not variants:
                language[lang] = replacement
            elif lang == "und" and script is None and region is None and len(variants) == 1:
                legacy_variants[variants[0]] = replacement
            else:
                fields = (literal(lang), literal(script or ""), literal(region or ""),
                          strings(variants), literal(replacement))
                present = (lang != "und", script is not None, region is not None, bool(variants))
                count = sum(present[:3]) + len(variants)
                order = (-count, tuple(not p for p in present), lang, script or "",
                         region or "", variants)
                rules.append((order, "(" + ", ".join(fields) + ")"))
        output.append(pairs("LANGUAGE_ALIASES", language))
        output.append(rows("LANGUAGE_RULES", "crate::locale::LanguageRule", (value for _, value in sorted(rules))))
        output.append(pairs("LEGACY_VARIANT_ALIASES", legacy_variants))
        for item in ("script", "territory", "variant", "subdivision"):
            output.append(pairs(item.upper() + "_ALIASES", {
                tag(e.attrib["type"]): " ".join(map(tag, e.attrib["replacement"].split()))
                for e in self.metadata.iter(item + "Alias")}))
        likely = PackedStrings()
        for row in sorted(self.likely.items()):
            likely.add(*row)
        type_aliases = {}
        for name in sorted(self.archive.namelist()):
            if name.startswith("common/bcp47/") and name.endswith(".xml"):
                for key, t in self.types(name.removeprefix("common/")):
                    preferred = t.get("preferred", t["name"])
                    if preferred != t["name"]:
                        type_aliases[f"{key}-{t['name']}"] = preferred
                    for alias in t.get("alias", "").lower().split():
                        if re.fullmatch(r"[a-z0-9]{3,8}(?:-[a-z0-9]{3,8})*", alias) and alias != preferred:
                            type_aliases[f"{key}-{alias}"] = preferred
        output.append(pairs("TYPE_ALIASES", type_aliases))
        combinations = {}
        index = {}
        for name, locale in self.exposed_locales():
            data = tuple(self.list_pattern(locale, kind, part, locale)
                         for kind in LIST_TYPES for part in LIST_SLOTS)
            index[tag(name)] = combinations.setdefault(data, len(combinations))
        aliases = self.regional_aliases() if self.exposed is None else {}
        for alias, source in aliases.items():
            index[tag(alias)] = index[tag(source)]
        output.append(rows("LIST_LOCALES", "(&str, u16)", (
            f"({literal(k)}, {v})" for k, v in sorted(index.items()))))
        subset = "None" if self.exposed is None else "Some(&[\n" + "".join(
            f"    ({literal(tag(name))}, {literal(name.replace('_', '-'))}),\n"
            for name in sorted(self.exposed, key=tag)) + "])"
        output.append('#[cfg(any(feature = "intl-number", feature = "intl-segmenter"))]\n'
                      '#[rustfmt::skip]\n'
                      f'pub(crate) const SUBSET_LOCALES: Option<&[(&str, &str)]> = {subset};\n')
        output.append('#[cfg(feature = "intl-segmenter")]\n' + pairs("SEGMENTER_REGION_ALIASES", {
            tag(name): name.replace("_", "-") for name in aliases}))
        lists = PackedStrings()
        for record in combinations:
            for pattern in record:
                first, second, third, reversed_order = self.compile_list(pattern)
                lists.add(first, second, third)
                lists.rows.append(reversed_order)
        output.append(pairs("NUMBERING", {tag(locale): self.main_value(locale, "numbers/defaultNumberingSystem")
                                          for locale in self.locales}))
        calendars = {}
        for e in self.supplemental.iter("calendarPreference"):
            values = ["gregory" if v == "gregorian" else v for v in e.attrib["ordering"].split()]
            calendars.update(dict.fromkeys(e.attrib["territories"].split(), values))
        output.append(self.regional_arrays("CALENDARS", calendars))
        hours = {}
        cycles = {"H": "h23", "h": "h12", "K": "h11", "k": "h24"}
        for e in self.supplemental.iter("hours"):
            preferred = cycles[e.attrib["preferred"][0]]
            allowed = [cycles[v[0]] for v in e.attrib["allowed"].split()]
            hours.update(dict.fromkeys(map(tag, e.attrib["regions"].split()),
                                       list(dict.fromkeys([preferred, *allowed]))))
        output.append(self.regional_arrays("HOURS", hours))
        for item in ("firstDay", "weekendStart", "weekendEnd"):
            regions = {region: DAYS.index(e.attrib["day"]) + 1
                       for e in self.supplemental.findall(f"weekData/{item}") if "alt" not in e.attrib
                       for region in e.attrib["territories"].split()}
            output.append(rows(item.upper(), "(&str, u8)", (
                f"({literal(tag(k))}, {v})" for k, v in sorted(regions.items()))))
        minimum_days = {tag(region): int(e.attrib["count"])
                        for e in self.supplemental.findall("weekData/minDays")
                        for region in e.attrib["territories"].split()}
        output.append('#[cfg(feature = "intl-datetime")]\n' + rows("MINDAYS", "(&str, u8)", (
            f"({literal(region)}, {value})" for region, value in sorted(minimum_days.items()))))
        output.append(pairs("SCRIPT_DIRECTIONS", {k.lower(): v.lower()
                      for k, _, _, _, _, _, v, *_ in self.properties("scriptMetadata.txt") if v in ("YES", "NO")}))
        zones = defaultdict(set)
        for _, zone in self.types("bcp47/timezone.xml"):
            if zone.get("deprecated") == "true" or not zone.get("alias"):
                continue
            region = zone.get("region")
            if region is None and len(zone["name"]) == 5:
                region = zone["name"][:2]
            if region is not None:
                primary = zone.get("iana", zone["alias"].split()[0])
                zones[region.lower()].add(primary)
        output.append(self.regional_arrays("ZONES", {k: sorted(v) for k, v in zones.items()}))
        return {"src/tables.rs": "\n".join(output).encode(),
                "data/likely.bin": likely.finish(), "data/lists.bin": lists.finish()}

    @staticmethod
    def regional_arrays(name, data):
        return rows(name, "(&str, &[&str])", (f"({literal(tag(k))}, {strings(v)})"
                    for k, v in sorted(data.items(), key=lambda item: tag(item[0]))))

    @staticmethod
    def compile_list(pattern):
        parts = re.split(r"\{([01])\}", pattern)
        if len(parts) != 5 or parts[1] == parts[3] or re.search(r"[{}]", "".join(parts[::2])):
            raise ValueError(f"invalid list pattern {pattern!r}")
        return parts[0], parts[2], parts[4], parts[1] == "1"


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
        content = Cldr(archive).generate()
    root = Path(__file__).resolve().parent.parent
    for path, data in content.items():
        output = root / path
        if args.check:
            if output.read_bytes() != data:
                parser.error(f"{path} differs from the generated tables")
        else:
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(data)


if __name__ == "__main__":
    main()
