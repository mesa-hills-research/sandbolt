#!/usr/bin/env python3
"""Pack number patterns, names and plural rules from CLDR."""

import argparse
from collections import defaultdict
from functools import cache
import hashlib
from pathlib import Path
import re
import struct
import sys
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from generate import Cldr, PackedStrings, SHA256, literal, rows, strings, tag

# ECMA-402's sanctioned simple units. CLDR adds a quantity prefix to each id.
UNITS = set("acre bit byte celsius centimeter day degree fahrenheit fluid-ounce foot gallon "
            "gigabit gigabyte gram hectare hour inch kilobit kilobyte kilogram kilometer liter "
            "megabit megabyte meter microsecond mile mile-scandinavian milliliter millimeter "
            "millisecond minute month nanosecond ounce percent petabyte pound second stone "
            "terabit terabyte week yard year".split())
COUNTS = ("zero", "one", "two", "few", "many", "other")
VALUE = "\x01"
PLUS = "\x02"
MINUS = "\x03"
PERCENT = "\x04"
CURRENCY = "\x05"
ANNOTATION = "\x06"
LITERAL = "\x07"
SECOND = "\x08"
CURRENCY_POOL_REF = 1 << 23


def step(segment):
    m = re.fullmatch(r"([\w-]+)((?:\[@[\w-]+='[^']*'\])*)", segment)
    assert m, segment
    return m[1], tuple(sorted(re.findall(r"\[@([\w-]+)='([^']*)'\]", m[2])))


def path(xpath):
    return tuple(map(step, xpath.split("/")))


def currency_field(key):
    if len(key) != 4 or key[:2] != path("numbers/currencies") or key[2][0] != "currency":
        return None
    code = dict(key[2][1])["type"]
    field, attrs = key[3][0], dict(key[3][1])
    alt = attrs.get("alt", "")
    if field == "symbol" and alt in ("", "narrow"):
        return code, "n" if alt else "s"
    if field == "displayName" and not alt:
        return code, attrs.get("count", "name")
    if field in ("decimal", "group") and not alt:
        return code, field
    return None


class NumberData:
    def __init__(self, cldr, sections=("numbers", "units")):
        self.cldr = cldr
        self.sections = sections
        self.systems = {e.get("id"): e.get("digits") for e in
                        cldr.xml("supplemental/numberingSystems.xml").iter("numberingSystem")
                        if e.get("type") == "numeric"}
        self.ids = {name: i for i, name in enumerate(sorted(self.systems))}
        parents = cldr.supplemental.findall("parentLocales[@component='numbers']/parentLocale")
        self.parents = {locale: e.get("parent") for e in parents for locale in e.get("locales").split()}

    def parent(self, locale):
        return self.parents.get(locale, self.cldr.parent(locale))

    @cache
    def local(self, locale):
        data, aliases = {}, {}

        def visit(e, prefix):
            attrs = tuple(sorted((k, v) for k, v in e.attrib.items() if k not in ("draft", "references")))
            here = (*prefix, (e.tag, attrs))
            if e.tag == "alias":
                assert e.get("source") == "locale", e.attrib
                target = list(prefix)
                for segment in e.get("path").split("/"):
                    if segment == "..":
                        target.pop()
                    else:
                        target.append(step(segment))
                aliases[prefix] = tuple(target)
            elif len(e):
                for child in e:
                    visit(child, here)
            elif e.text not in (None, "↑↑↑"):
                data[here] = e.text if e.text != "∅∅∅" else None

        if locale in self.cldr.main:
            root = self.cldr.xml(f"main/{locale}.xml")
            for section in self.sections:
                if (node := root.find(section)) is not None:
                    visit(node, path(section)[:-1])
        return data, aliases

    @cache
    def resolve(self, original, locale, key):
        data, aliases = self.local(locale)
        if key in data:
            return data[key]
        for end in range(len(key), 0, -1):
            if key[:end] in aliases:
                return self.resolve(original, original, (*aliases[key[:end]], *key[end:]))
        if locale != "root":
            return self.resolve(original, self.parent(locale), key)
        return None

    def value(self, locale, xpath):
        return self.resolve(locale, locale, path(xpath))

    def layout(self, locale, system):
        symbols = f"numbers/symbols[@numberSystem='{system}']"
        get_symbol = lambda name: self.value(locale, f"{symbols}/{name}")
        output = [get_symbol(name) or "" for name in (
            "decimal", "group", "currencyDecimal", "currencyGroup", "nan", "infinity",
            "exponential", "timeSeparator")]
        output.extend(compile_symbol(get_symbol(name) or "", default, operation)
                      for name, default, operation in (("plusSign", "+", PLUS),
                          ("minusSign", "-", MINUS), ("percentSign", "%", PERCENT),
                          ("approximatelySign", "~", ANNOTATION)))
        for style, xpath in (
            ("decimal", "decimalFormats/decimalFormatLength/decimalFormat/pattern"),
            ("percent", "percentFormats/percentFormatLength/percentFormat/pattern"),
            ("currency", "currencyFormats/currencyFormatLength/currencyFormat[@type='standard']/pattern"),
            ("accounting", "currencyFormats/currencyFormatLength/currencyFormat[@type='accounting']/pattern"),
            ("currency_alpha", "currencyFormats/currencyFormatLength/currencyFormat[@type='standard']/pattern[@alt='alphaNextToNumber']"),
            ("accounting_alpha", "currencyFormats/currencyFormatLength/currencyFormat[@type='accounting']/pattern[@alt='alphaNextToNumber']"),
        ):
            first, rest = xpath.split("/", 1)
            spec = f"numbers/{first}[@numberSystem='{system}']/{rest}"
            pattern = self.value(locale, spec)
            if pattern is None and system != "latn":
                pattern = self.value(locale, spec.replace(f"'{system}'", "'latn'"))
            if pattern is None:
                assert style.endswith("alpha"), (locale, spec)
                output.extend(("", ""))
                continue
            positive, sep, negative = pattern.partition(";")
            pos, primary, secondary = compile_number(positive)
            neg = compile_number(negative)[0] if sep else MINUS + pos
            output.extend((pos, neg))
            if style == "decimal":
                grouping = [primary, secondary,
                            int(self.value(locale, "numbers/minimumGroupingDigits") or "1")]
            elif style == "currency":
                grouping.extend((primary, secondary))
        misc = f"numbers/miscPatterns[@numberSystem='{system}']/pattern[@type='range']"
        output.append(compile_pair(self.value(locale, misc) or "{0}–{1}"))
        return (*output, *grouping)

    def locale_names(self):
        if self.cldr.exposed is not None:
            return {tag(name): (name.replace("_", "-"), locale)
                    for name, locale in self.cldr.exposed_locales()}
        names = {tag(locale): (locale.replace("_", "-"), locale) for locale in self.cldr.locales}
        for locale in sorted(self.cldr.locales):
            match = re.fullmatch(r"(\w+)_([A-Z][a-z]{3})_([A-Z]{2}|\d{3})", locale)
            if match:
                language, script, region = match.groups()
                short = f"{language}-{region}"
                maximized = self.cldr.likely.get(short.lower())
                if maximized == f"{language}-{script}-{region}":
                    names.setdefault(short.lower(), (short, locale))
        names["root"] = ("root", "root")
        return names

    def data_locales(self, names):
        locales = {data for _, data in names.values()}
        if self.cldr.exposed is not None:
            locales.update(self.cldr.locales)
        for locale in tuple(locales):
            while locale != "root":
                locale = self.parent(locale)
                locales.add(locale)
        return locales

    def currency_pool(self, locales):
        """Currency strings in locale and code order, shared by both name tables."""
        packed = PackedStrings()
        records = {}
        for locale in sorted(locales, key=tag):
            packed.reference(tag(locale))
            local, _ = self.local(locale)
            names = {}
            for key, value in local.items():
                if value is not None and (currency := currency_field(key)) is not None:
                    code, field = currency
                    if field == "name":
                        names[code] = value
            records[locale] = names
            for _, text in sorted(names.items()):
                packed.reference(text)
        assert len(packed.pool) <= CURRENCY_POOL_REF
        return packed, records

    def generate_layouts(self, names):
        records = {}
        overrides = defaultdict(list)
        layouts = PackedStrings()
        all_locales = set(data for _, data in names.values())
        for locale in sorted(all_locales):
            # Root aliases for a numbering system reuse local Latin patterns.
            latin = index(records, self.layout(locale, "latn"))
            for system, sd in sorted(self.ids.items()):
                i = index(records, self.layout(locale, system))
                if i != latin or system == "latn":
                    overrides[locale].append((sd, i))
        for record in records:
            layouts.add(*record[:-5])
            layouts.rows.extend(record[-5:])
        return layouts.finish(), overrides

    def generate_names(self, locales):
        records = {}
        for locale in locales:
            values, aliases = self.local(locale)
            for key, value in values.items():
                if value is None:
                    continue
                if (currency := currency_field(key)) is not None:
                    code, field = currency
                    if field != "name":
                        records[f"{tag(locale)}|{code}|{field}"] = value
                if len(key) == 4 and key[:1] == path("units"):
                    width = dict(key[1][1]).get("type")
                    unit = dict(key[2][1]).get("type", "").partition("-")[2]
                    field, attrs = key[3][0], dict(key[3][1])
                    # A stand-alone number or duration does not select a grammatical case.
                    if attrs.get("alt") or "case" in attrs or not width:
                        continue
                    if key[2][0] == "compoundUnit" and dict(key[2][1]).get("type") == "per" and field == "compoundUnitPattern":
                        records[f"{tag(locale)}|{width[0]}|per"] = compile_pair(value)
                    if all(part in UNITS for part in unit.split("-per-")) and key[2][0] == "unit":
                        suffix = {"unitPattern": attrs.get("count"), "perUnitPattern": "per", "displayName": "name"}.get(field)
                        if suffix:
                            records[f"{tag(locale)}|{width[0]}|{unit}|{suffix}"] = compile_name(value, ANNOTATION)
            for key, target in aliases.items():
                if key[:1] == path("units") and len(key) == 2:
                    width = dict(key[1][1])["type"][0]
                    other = dict(target[1][1])["type"][0]
                    records[f"{tag(locale)}|{width}|"] = other
        currencies, _ = self.currency_pool(locales)
        packed = PackedStrings()
        keys = PackedStrings()
        ids = {key: i for i, key in enumerate(sorted({key.split('|', 1)[1] for key in records}))}
        for key in ids:
            keys.add(key)
        locale_ids = {locale: i for i, locale in enumerate(sorted(map(tag, locales)))}
        for key, text in sorted(records.items(), key=lambda row: tuple(row[0].split('|', 1))):
            locale, key = key.split('|', 1)
            packed.rows.extend(struct.pack('<HH', locale_ids[locale], ids[key]))
            if text in currencies.index:
                packed.rows.extend(struct.pack('<I', currencies.index[text] | CURRENCY_POOL_REF))
            else:
                packed.add(text)
        assert len(packed.pool) <= CURRENCY_POOL_REF
        return packed.finish(), keys.finish()

    def compact(self, locale, size, system, power, count):
        key = (f"numbers/decimalFormats[@numberSystem='{system}']/decimalFormatLength[@type='{size}']/"
               f"decimalFormat/pattern[@type='{10 ** power}'][@count='{count}']")
        return self.value(locale, key)

    def generate_compact(self, locales):
        records = {}
        for locale in locales:
            local, _ = self.local(locale)
            for keys, val in local.items():
                if val is None or len(keys) != 5 or keys[0][0] != "numbers" or keys[1][0] != "decimalFormats":
                    continue
                system = dict(keys[1][1]).get("numberSystem")
                kind = dict(keys[2][1]).get("type")
                attrs = dict(keys[4][1])
                count, mag = attrs.get("count"), attrs.get("type")
                if kind not in ("long", "short") or count not in (*COUNTS, "1") or not mag or attrs.get("alt"):
                    continue
                power = len(mag) - 1
                if val == "0":
                    exp, compiled = 0, VALUE
                else:
                    m = re.search(r"0+", val)
                    assert m or count != "other", (locale, keys, val)
                    exp = power - len(m[0]) + 1 if m else power
                    compiled = compile_name(val[:m.start()] + "{0}" + val[m.end():] if m else val, ANNOTATION, unquote=True)
                records[f"{tag(locale)}|{system}|{kind[0]}|{power:02}|{count}"] = (exp, compiled)
        packed = PackedStrings()
        for key, (exp, compiled) in sorted(records.items()):
            packed.add(key, compiled)
            packed.rows.append(exp)
        return packed.finish()

    def plural_locales(self):
        if self.cldr.exposed is None:
            return None
        names = set()
        for locale in self.cldr.locales:
            while locale:
                names.add(tag(locale))
                locale = locale.rpartition("_")[0]
        return names

    def generate_plural(self):
        packed = PackedStrings()
        included = self.plural_locales()
        for filename, prefix in (("plurals", "c"), ("ordinals", "o")):
            rules = {}
            for group in self.cldr.xml(f"supplemental/{filename}.xml").iter("pluralRules"):
                rule = [compile_plural(e.text.split('@', 1)[0].strip()) if e.get("count") != "other" else "" for e in group]
                labels = "".join(str(COUNTS.index(e.get("count"))) for e in group)
                for locale in group.get("locales").split():
                    rules[tag(locale)] = (labels, rule)
            for key, (labels, rule) in sorted(rules.items()):
                if included is None or key in included:
                    packed.add(prefix + key, labels, *rule, *([""] * (6 - len(rule))))
        return packed.finish()

    def generate_plural_ranges(self):
        packed = PackedStrings()
        locales = {}
        for group in self.cldr.xml("supplemental/pluralRanges.xml").iter("pluralRanges"):
            if "locales" not in group.attrib:
                continue
            table = ["5"] * 36
            for rule in group:
                start, end, result = map(COUNTS.index, (rule.get("start"), rule.get("end"), rule.get("result")))
                table[start * 6 + end] = str(result)
            for locale in group.get("locales").split():
                locales[tag(locale)] = "".join(table)
        included = self.plural_locales()
        for name, record in sorted(locales.items()):
            if included is None or name in included:
                packed.add(name, record)
        return packed.finish()

    def generate(self):
        names = self.locale_names()
        all_locales = self.data_locales(names)
        layouts, overrides = self.generate_layouts(names)
        fractions = {e.get("iso4217"): int(e.get("digits")) for e in
                     self.cldr.supplemental.iter("info") if e.get("iso4217") and e.get("digits") != "2"}
        currencies = {e.get("type") for e in self.cldr.xml("main/en.xml").findall("numbers/currencies/currency")
                      if self.value("en", f"numbers/currencies/currency[@type='{e.get('type')}']/displayName")
                      and re.fullmatch(r"[A-Z]{3}", e.get("type"))}
        generated = ["//! Number data from CLDR 49. See `LICENSE-UNICODE`.\n"]
        for name, items in (("SUPPORTED_CURRENCIES", currencies), ("SUPPORTED_NUMBERING_SYSTEMS", self.systems), ("SUPPORTED_UNITS", UNITS)):
            generated.append(rows(name, "&str", map(literal, sorted(items))).replace("pub(crate)", "pub"))
        generated.append(rows("CURRENCY_FRACTIONS", "(&str, u8)",
                              (f"({literal(code)}, {n})" for code, n in sorted(fractions.items()))))
        generated.append(rows("SYSTEMS", "(&str, [char; 10])", (
            f"({literal(name)}, [{', '.join(rust_char(c) for c in digits)}])" for name, digits in sorted(self.systems.items()))))
        chains = {}
        for locale in sorted(all_locales):
            chain = []
            while True:
                chain.append(tag(locale))
                if locale == "root":
                    break
                locale = self.parent(locale)
            chains[chain[0]] = chain
        generated.append(rows("NUMBER_LOCALES", "super::LocaleRow", (
            f"({literal(key)}, {literal(name)}, {self.ids[self.value(locale, 'numbers/defaultNumberingSystem')]}, "
            f"{strings(chains[tag(locale)])}, &{overrides[locale]})"
            for key, (name, locale) in sorted(names.items()))))
        generated.append(rows("NAME_LOCALES", "&str", map(literal, sorted(map(tag, all_locales)))))
        values, keys = self.generate_names(sorted(all_locales))
        return {"src/number/generated.rs": "\n".join(generated).encode(),
                "data/number_layouts.bin": layouts,
                "data/number_names.bin": values,
                "data/number_name_keys.bin": keys,
                "data/number_compact.bin": self.generate_compact(sorted(all_locales)),
                "data/plural_rules.bin": self.generate_plural(),
                "data/plural_ranges.bin": self.generate_plural_ranges()}


def rust_char(char):
    return "'\\u{" + f"{ord(char):x}" + "}'"


def index(records, record):
    return records.setdefault(record, len(records))


def tokenize(pattern):
    quoted = False
    i = 0
    while i < len(pattern):
        c = pattern[i]
        i += 1
        if c == "'":
            if i < len(pattern) and pattern[i] == "'":
                yield "'", True
                i += 1
            else:
                quoted = not quoted
        else:
            yield c, quoted
    assert not quoted, pattern


def compile_number(pattern):
    output = []
    numeric = []
    for c, quoted in tokenize(pattern):
        if not quoted and c in "#0,.@":
            if not numeric:
                output.append(VALUE)
            numeric.append(c)
        else:
            output.append(c if quoted else {"+": PLUS, "-": MINUS, "%": PERCENT, "¤": CURRENCY}.get(c, c))
    groups = "".join(numeric).split(".")[0].split(",")
    primary = len(groups[-1]) if len(groups) > 1 else 0
    secondary = len(groups[-2]) if len(groups) > 2 else primary
    assert numeric, pattern
    return "".join(output), primary, secondary


def compile_symbol(value, default, operation):
    # Direction marks stay literal, even when a sign needs shaping.
    import unicodedata
    return "".join(c if unicodedata.category(c) == "Cf" else operation + c
                   for c in (value or default))


def compile_name(value, operation, unquote=False):
    def affix(text):
        if unquote:
            text = "".join(c for c, _ in tokenize(text))
        # Direction marks and spacing at the edge are literal parts.
        marks = "\u061c\u200e\u200f"
        a = next((i for i, c in enumerate(text) if not c.isspace() and c not in marks), None)
        if a is None:
            return text
        suffix = next(i for i, c in enumerate(reversed(text)) if not c.isspace() and c not in marks)
        b = len(text) - suffix
        return text[:a] + operation + text[a:b] + LITERAL + text[b:]
    return VALUE.join(map(affix, value.split("{0}")))


def compile_pair(text):
    return text.replace("{0}", VALUE).replace("{1}", SECOND)


def compile_plural(rule):
    # Each relation encodes operand, modulus, negation, and inclusive ranges.
    output = []
    for group in rule.split(" or "):
        clauses = []
        for clause in group.split(" and "):
            m = re.fullmatch(r"([nivwftce])(?: % (\d+))? (!?=) ([\d.,]+)", clause)
            assert m, rule
            operand, modulo, operator, ranges = m.groups()
            assert not modulo or re.fullmatch(r"10+", modulo), rule
            clauses.append(operand + (modulo or "") + operator + ranges)
        output.append("&".join(clauses))
    return "|".join(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    with args.archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if digest != SHA256:
        parser.error(f"CLDR SHA-256 mismatch: {digest}")
    with ZipFile(args.archive) as archive:
        content = NumberData(Cldr(archive)).generate()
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
