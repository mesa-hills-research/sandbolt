#!/usr/bin/env python3
"""Pack relative time patterns from CLDR."""

import argparse
import hashlib
from pathlib import Path
import sys
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from generate import Cldr, PackedStrings, SHA256
from generate_numbers import COUNTS, NumberData, VALUE

UNITS = ("second", "minute", "hour", "day", "week", "month", "quarter", "year")
WIDTHS = ("", "-short", "-narrow")


def generate(cldr):
    data = NumberData(cldr, sections=("dates/fields",))
    records = PackedStrings()
    indexes = PackedStrings()
    intern = {}
    for _, (name, locale) in sorted(data.locale_names().items(), key=lambda p: p[1][0]):
        if locale == "root":
            continue
        variants = []
        for unit in UNITS:
            for width in WIDTHS:
                field = f"dates/fields/field[@type='{unit}{width}']"
                for i in range(-2, 3):
                    variants.append(data.value(locale, f"{field}/relative[@type='{i}']") or "")
                for direction in ("past", "future"):
                    for count in COUNTS:
                        value = data.value(locale, f"{field}/relativeTime[@type='{direction}']/relativeTimePattern[@count='{count}']")
                        variants.append(value.replace("{0}", VALUE) if value else "")
        row = tuple(variants)
        if row not in intern:
            intern[row] = len(intern)
            records.add(*row)
        indexes.add(name)
        indexes.rows.extend(intern[row].to_bytes(2, "little"))
    return {"relative_time_locales.bin": indexes.finish(), "relative_time_patterns.bin": records.finish()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    with args.archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != SHA256:
            parser.error("CLDR SHA-256 mismatch")
    with ZipFile(args.archive) as archive:
        content = generate(Cldr(archive))
    root = Path(__file__).resolve().parent.parent / "data"
    for path, data in content.items():
        output = root / path
        if args.check:
            if output.read_bytes() != data:
                parser.error(f"{path} differs from the generated tables")
        else:
            output.write_bytes(data)


if __name__ == "__main__":
    main()
