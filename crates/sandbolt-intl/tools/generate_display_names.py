#!/usr/bin/env python3
"""Generate the CLDR display-name tables for Sandbolt."""

import argparse
import hashlib
from pathlib import Path
import runpy
import struct
import sys
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from generate import PackedStrings
from generate_numbers import NumberData, currency_field


FIELDS = ("era", "year", "quarter", "month", "week", "weekday", "day", "dayperiod",
          "hour", "minute", "second", "zone")


def local_names(xml, calendars, tag):
    kinds = (("languages/language", "l"), ("territories/territory", "r"),
             ("scripts/script", "s"), ("variants/variant", "v"),
             ("types/type[@key='calendar']", "a"))
    result = {}

    def add(key, entry):
        if entry is not None and entry.text not in (None, "↑↑↑"):
            assert entry.text != "∅∅∅", key
            result[key] = entry.text

    names = xml.find("localeDisplayNames")
    if names is not None:
        for path, kind in kinds:
            for entry in names.findall(path):
                if "scope" in entry.attrib:
                    continue
                width = {None: "0", "short": "1"}.get(entry.get("alt"))
                if width is None:
                    continue
                code = tag(entry.attrib["type"])
                add(kind + width + code, entry)
                if kind == "a" and code in calendars:
                    add(kind + width + calendars[code], entry)
        for key, path in (("p0locale", "localePattern"), ("p0separator", "localeSeparator")):
            add(key, names.find(f"localeDisplayPattern/{path}"))
            if key in result:
                assert result[key].count("{0}") == result[key].count("{1}") == 1
                assert result[key].startswith("{0}")
                if key == "p0separator":
                    assert result[key].endswith("{1}")
    for entry in xml.findall("dates/fields/field"):
        code, _, suffix = entry.attrib["type"].partition("-")
        if code not in FIELDS:
            continue
        width = {"": "0", "short": "1", "narrow": "2"}[suffix]
        alias = entry.find("alias")
        if alias is not None:
            prior = code + ("-short" if width == "2" else "")
            assert alias.attrib == {"source": "locale", "path": f"../field[@type='{prior}']"}
        add("d" + width + code, next((e for e in entry.findall("displayName") if not e.attrib), None))
    return result


def generate_currency_names(cldr, locales, index, tag):
    """An extra bit marks rows whose XML attributes exclude them from DisplayNames."""
    numbers = NumberData(cldr, sections=("numbers/currencies",))
    records = []
    keys = set()
    for locale in locales:
        assert numbers.parent(locale) == cldr.parent(locale), locale
        display = {}
        if locale in cldr.main:
            for entry in cldr.xml(f"main/{locale}.xml").findall("numbers/currencies/currency"):
                for name in entry.findall("displayName"):
                    if not name.attrib and name.text not in (None, "↑↑↑"):
                        display[entry.attrib["type"]] = name.text
        local, _ = numbers.local(locale)
        names = {}
        for key, value in local.items():
            if value is not None and (currency := currency_field(key)) is not None:
                code, field = currency
                if field == "name":
                    names[code] = value
        assert all(names.get(code) == value for code, value in display.items()), locale
        records.append((names, display))
        keys.update(names)

    keys = sorted(keys)
    assert len(keys) <= 0x8000
    assert all(len(code) == 3 and code.isascii() and code.isalpha() and code.isupper() for code in keys)
    ids = {code: i for i, code in enumerate(keys)}
    packed = PackedStrings()
    locale_rows = bytearray()
    for locale, (names, display) in zip(locales, records, strict=True):
        parent = 0xffff if locale == "root" else index[cldr.parent(locale)]
        locale_rows += struct.pack("<IIHH", packed.reference(tag(locale)),
                                   len(packed.rows) // 6, len(names), parent)
        for code, name in sorted(names.items()):
            packed.rows += struct.pack("<H", ids[code] | (0x8000 if code not in display else 0))
            packed.add(name)
    header = struct.pack("<III", len(keys), len(locales), len(packed.rows) // 6)
    return header + "".join(keys).encode() + locale_rows + packed.rows + packed.pool


def generate(cldr, common):
    tag = common["tag"]
    calendars = {t["alias"]: t["name"] for k, t in cldr.types("bcp47/calendar.xml")
                 if k == "ca" and "alias" in t and "preferred" not in t}
    locales = set(cldr.locales)
    for locale in cldr.locales:
        while locale != "root":
            locale = cldr.parent(locale)
            locales.add(locale)
    locales = sorted(locales, key=tag)
    index = {name: i for i, name in enumerate(locales)}
    assert len(index) <= 0xffff
    records = [local_names(cldr.xml(f"main/{name}.xml"), calendars, tag) if name in cldr.main else {}
               for name in locales]
    keys = sorted(set().union(*(record.keys() for record in records)))
    key_id = {key: i for i, key in enumerate(keys)}
    pool = bytearray()
    strings = {}

    def offset(text):
        if text not in strings:
            encoded = text.encode()
            assert len(encoded) < 1 << 9 and len(pool) < 1 << 23
            strings[text] = len(pool) | len(encoded) << 23
            pool.extend(encoded)
        return strings[text]

    key_rows = b"".join(struct.pack("<I", offset(key)) for key in keys)
    def inherited(locale, key):
        while locale != "root":
            locale = cldr.parent(locale)
            if key in records[index[locale]]:
                return records[index[locale]][key]
        return None

    name_rows = bytearray()
    locale_rows = bytearray()
    blocks = (len(keys) + 63) // 64
    for name, record in zip(locales, records, strict=True):
        parent = 0xffff if name == "root" else index[cldr.parent(name)]
        entries = [(key_id[key], offset(text)) for key, text in sorted(record.items())
                   if inherited(name, key) != text]
        count = len(entries)
        assert count < 0x8000
        dense = blocks * 10 < count * 2
        locale_rows += struct.pack("<IHH", len(name_rows), count | (0x8000 if dense else 0), parent)
        if dense:
            # Each mask covers 64 keys. Its rank counts entries in earlier masks.
            masks = [0] * blocks
            for key, _ in entries:
                masks[key // 64] |= 1 << (key % 64)
            rank = 0
            for mask in masks:
                name_rows += struct.pack("<HQ", rank, mask)
                rank += mask.bit_count()
            assert rank == count
            name_rows += b"".join(struct.pack("<I", ref) for _, ref in entries)
        else:
            name_rows += b"".join(struct.pack("<HI", key, ref) for key, ref in entries)
    header = struct.pack("<III", len(keys), len(locales), len(name_rows))
    code = common["rows"]("LOCALES", "(&str, &str, u16)", (
        f'("{tag(name)}", "{name.replace("_", "-")}", {index[name]})'
        for name in locales if name in cldr.locales))
    return {
        "data/currency-names.bin": generate_currency_names(cldr, locales, index, tag),
        "data/display-names.bin": header + key_rows + locale_rows + name_rows + pool,
        "src/display_names_locales.rs": ("//! CLDR display-name locale indexes.\n"
                                        "//! Generated by `tools/generate_display_names.py`.\n\n" + code).encode(),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    tools = Path(__file__).resolve().parent
    common = runpy.run_path(str(tools / "generate.py"))
    with args.archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if digest != common["SHA256"]:
        parser.error(f"CLDR SHA-256 mismatch: {digest}")
    with ZipFile(args.archive) as archive:
        files = generate(common["Cldr"](archive), common)
    for name, content in files.items():
        path = tools.parent / name
        if args.check:
            if path.read_bytes() != content:
                parser.error(f"{name} differs from generated data")
        else:
            path.write_bytes(content)


if __name__ == "__main__":
    main()
