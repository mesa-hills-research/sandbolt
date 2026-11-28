#!/usr/bin/env python3
"""Pack the astronomical calendar tables from a pinned ICU4X source tree."""

import argparse
import hashlib
import re
import struct
from datetime import date
from pathlib import Path


REVISION = "031d9e89f6a3fd26a14491e090729d46094328fd"
SOURCE = "components/calendar/src/cal"
EAST_ASIAN = "east_asian_traditional"
DIGESTS = {
    f"{EAST_ASIAN}/china_data.rs": "46e9ad101ef4501765524d5f5ea65ec1c87a1c9f1bec00cb66e7b57ad49ef9a5",
    f"{EAST_ASIAN}/korea_data.rs": "109acbffe1cf64ce20bf483752f5c1d2f6b8cae07b6a75e17e79e0f2a20eb69f",
    f"{EAST_ASIAN}/qing_data.rs": "e8097d4ba4651863644ef2ed7247d57640e949eb2c2ef207a2d8ebf9b5c4f69e",
    "hijri/ummalqura_data.rs": "15118990b415f15ebf5d63502bebc0d6a99a5e021e14d87da4beb6fb136fdfa0",
}


def read_years(root, name):
    source = (root / SOURCE / name).read_bytes()
    if hashlib.sha256(source).hexdigest() != DIGESTS[name]:
        raise ValueError(f"{name} differs from ICU4X {REVISION}")
    rows = re.findall(
        r"(?:new|try_new)\((\d+), \[([ls, ]+)\], "
        r"(?:(None|Some\(\d+\)), )?gregorian\((\d+), (\d+), (\d+)\)\)",
        source.decode(),
    )
    for year, months, leap, iso_year, iso_month, iso_day in rows:
        leap = int(leap[5:-1]) if leap.startswith("Some(") else 0
        if leap and not 2 <= leap <= 13:
            raise ValueError(f"Invalid leap ordinal {leap} in {year}")
        lengths = [30 if code == "l" else 29 for code in months.split(", ")][:12 + bool(leap)]
        start = date(int(iso_year), int(iso_month), int(iso_day))
        yield int(year), lengths, leap, (start - date(1970, 1, 1)).days


def pack(rows, first, last):
    if [row[0] for row in rows] != list(range(first, last + 1)):
        raise ValueError(f"Expected one row for each year from {first} to {last}")
    payload = bytearray()
    for index, (year, lengths, leap, start) in enumerate(rows):
        if index + 1 < len(rows) and start + sum(lengths) != rows[index + 1][3]:
            raise ValueError(f"Years {year} and {year + 1} are not consecutive")
        flags = sum((days - 29) << i for i, days in enumerate(lengths)) | (leap << 13)
        payload.extend(struct.pack("<i", start))
        payload.extend(flags.to_bytes(3, "little"))
    return payload


def write(path, data, check):
    if check:
        if path.read_bytes() != data:
            raise ValueError(f"{path} differs from the generated table")
    else:
        path.write_bytes(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("icu4x", type=Path, help=f"ICU4X source at {REVISION}")
    parser.add_argument("--out", type=Path, default=Path(__file__).resolve().parents[1] / "data")
    parser.add_argument("--only", choices=["east-asian", "ummalqura"])
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.only in (None, "east-asian"):
        qing = list(read_years(args.icu4x, f"{EAST_ASIAN}/qing_data.rs"))
        for name, source in (("chinese", "china"), ("dangi", "korea")):
            rows = qing + list(read_years(args.icu4x, f"{EAST_ASIAN}/{source}_data.rs"))
            write(args.out / f"calendar-{name}.bin", pack(rows, 1900, 2102), args.check)
    if args.only in (None, "ummalqura"):
        rows = list(read_years(args.icu4x, "hijri/ummalqura_data.rs"))
        write(args.out / "calendar-ummalqura.bin", pack(rows, 1300, 1600), args.check)


if __name__ == "__main__":
    main()
