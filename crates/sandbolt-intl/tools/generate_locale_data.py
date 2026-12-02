#!/usr/bin/env python3
"""Pack Intl locale data, optionally for the locales in a JSON manifest."""

import argparse
import hashlib
import json
from pathlib import Path
import sys
from zipfile import ZipFile

sys.dont_write_bytecode = True
TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
import generate as common
import generate_display_names as display
import generate_duration as duration
import generate_relative_time as relative_time
from generate_collation import Collations, UCD_SHA256, UnicodeData
from generate_datetime import Dates, ZoneLocations
from generate_numbers import NumberData


def generate(cldr, ucd):
    dates = Dates(cldr)
    return {
        **cldr.generate(),
        **NumberData(cldr).generate(),
        **display.generate(cldr, vars(common)),
        **Collations(cldr, ucd).generate(),
        "data/datetime.bin": dates.generate(),
        "data/zone-locations.bin": ZoneLocations(dates).generate(),
        "data/duration_clocks.bin": duration.generate(cldr),
        **{f"data/{name}": data for name, data in relative_time.generate(cldr).items()},
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("unicode_data", type=Path)
    parser.add_argument("--manifest", type=Path, help="JSON array of CLDR locale tags")
    parser.add_argument("--out", type=Path, default=TOOLS.parent, help="Output crate directory")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()

    with args.archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != common.SHA256:
            parser.error(f"CLDR {common.VERSION} SHA-256 mismatch")
    ucd = args.unicode_data.read_bytes()
    if hashlib.sha256(ucd).hexdigest() != UCD_SHA256:
        parser.error("Unicode 18.0.0 UnicodeData.txt SHA-256 mismatch")
    with ZipFile(args.archive) as archive:
        cldr = common.Cldr(archive)
        if args.manifest is not None:
            try:
                cldr.subset(json.loads(args.manifest.read_text(encoding="utf-8")))
            except (OSError, ValueError) as error:
                parser.error(f"{args.manifest}: {error}")
        files = generate(cldr, UnicodeData(ucd.decode()))
    for name, data in files.items():
        path = args.out / name
        if args.check:
            if not path.is_file() or path.read_bytes() != data:
                parser.error(f"{name} differs from the generated table")
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)


if __name__ == "__main__":
    main()
