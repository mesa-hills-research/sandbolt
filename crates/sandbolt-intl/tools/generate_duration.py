#!/usr/bin/env python3
"""Pack the clock fields used by duration formatting."""

import argparse
import hashlib
from pathlib import Path
import re
import sys
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from generate import Cldr, PackedStrings, SHA256
from generate_numbers import NumberData


def generate(cldr):
    data = NumberData(cldr, sections=("units",))
    packed = PackedStrings()
    for _, (name, locale) in sorted(data.locale_names().items(), key=lambda p: p[1][0]):
        if locale == "root":
            continue
        pattern = data.value(locale, "units/durationUnit[@type='hms']/durationUnitPattern")
        match = re.fullmatch(r"(h{1,2})(.+?)mm(.+?)ss", pattern)
        assert match, (name, pattern)
        packed.add(name, match[2], match[3])
        packed.rows.append(len(match[1]))
    return packed.finish()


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
    output = root / "duration_clocks.bin"
    if args.check:
        if output.read_bytes() != content:
            parser.error("duration_clocks.bin differs from the generated table")
    else:
        output.write_bytes(content)


if __name__ == "__main__":
    main()
