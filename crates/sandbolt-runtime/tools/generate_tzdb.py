#!/usr/bin/env python3
"""Build the Windows zoneinfo archive from the IANA source release."""

import argparse
import hashlib
from pathlib import Path
import subprocess
import tarfile
import tempfile

RELEASE = "2026f"
SHA256 = {
    "tzcode": "5a18da01393679ef2559214dc687563f7f3d05691f6f58b7fbc0166f3e796cd6",
    "tzdata": "01b4a91cec5167ed48c11e8ab78f2048cead78ce94b0cafcad0ae8c5a3044d3d",
}
SOURCES = "africa antarctica asia australasia europe northamerica southamerica etcetera backward".split()
OUTPUT = Path(__file__).resolve().parents[1] / "src/builtins/num_date/date/zone/tzdb"

# Svalbard and Jan Mayen share the primary zone for SJ in zone.tab.
TERRITORY_LINKS = {"Atlantic/Jan_Mayen": "Arctic/Longyearbyen"}


def generate(archives: Path, scratch: Path) -> None:
    source = scratch / "source"
    source.mkdir()
    for name, expected in SHA256.items():
        archive = archives / f"{name}{RELEASE}.tar.gz"
        if hashlib.sha256(archive.read_bytes()).hexdigest() != expected:
            raise SystemExit(f"Wrong SHA-256 for {archive.name}")
        with tarfile.open(archive) as tar:
            tar.extractall(source, filter="data")

    subprocess.run(["make", "zic"], cwd=source, check=True)
    zones = scratch / "zones"
    subprocess.run([source / "zic", "-b", "slim", "-d", zones, *SOURCES], cwd=source, check=True)
    geographic = {line.split()[2] for line in (source / "zone.tab").read_text().splitlines()
                  if line and not line.startswith("#")}
    links = {}
    geographic_links = dict(TERRITORY_LINKS)
    for file in SOURCES:
        for line in (source / file).read_text().splitlines():
            fields = line.split()
            if fields and fields[0] == "Link":
                links[fields[2]] = fields[1]
                if len(fields) >= 5 and fields[3] == "#=" and fields[4] in geographic:
                    geographic_links[fields[2]] = fields[4]
    for line in (source / "backzone").read_text().splitlines():
        fields = line.split()
        if fields and fields[0] == "Link" and fields[1] in geographic:
            geographic_links[fields[2]] = fields[1]

    def target(name):
        while name in links:
            name = links[name]
        return name

    def primary(name):
        return name if name in geographic else geographic_links.get(name, target(name))

    names = sorted((p.relative_to(zones).as_posix() for p in zones.rglob("*") if p.is_file()), key=str.lower)
    offsets = {}
    data = bytearray()
    rows = []
    for name in names:
        tzif = (zones / name).read_bytes()
        if tzif not in offsets:
            offsets[tzif] = len(data)
            data.extend(tzif)
        fields = (f'"{name}"', f'"{primary(name)}"', f'"{target(name)}"', str(offsets[tzif]), str(len(tzif)))
        row = f"    ({', '.join(fields)}),\n"
        if len(row) > 101:
            row = "    (\n" + "".join(f"        {field},\n" for field in fields) + "    ),\n"
        rows.append(row)

    OUTPUT.mkdir(parents=True, exist_ok=True)
    (OUTPUT / "zones.bin").write_bytes(data)
    (OUTPUT / "index.rs").write_text(
        f"// Generated from IANA tzdb {RELEASE} by tools/generate_tzdb.py.\n"
        "pub(super) type Entry = (&'static str, &'static str, &'static str, usize, usize);\n"
        "#[rustfmt::skip]\npub(super) static INDEX: &[Entry] = &[\n"
        + "".join(rows) + "];\n"
    )
    (OUTPUT / "LICENSE").write_bytes((source / "LICENSE").read_bytes())
    (OUTPUT / "SOURCE").write_text(
        f"IANA time zone database {RELEASE}\n\n"
        + "\n\n".join(f"https://data.iana.org/time-zones/releases/{name}{RELEASE}.tar.gz\n{digest}"
                      for name, digest in SHA256.items()) + "\n"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archives", type=Path, help="Directory containing both release archives")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as scratch:
        generate(args.archives.resolve(), Path(scratch))


if __name__ == "__main__":
    main()
