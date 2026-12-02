#!/usr/bin/env python3
"""Pack ICU 79.1's Greek uppercase letter data."""

import argparse
import hashlib
from pathlib import Path
import re
import struct

SHA256 = "e5d6cae3829094a2bfb2e7a8ee294e97a369bc3f7397262eff0f99299cfb4d9c"
FLAGS = {
    "HAS_VOWEL": 0x1000,
    "HAS_YPOGEGRAMMENI": 0x2000,
    "HAS_ACCENT": 0x4000,
    "HAS_DIALYTIKA": 0x8000,
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("icu", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    source = (args.icu / "icu4c/source/common/ustrcase.cpp").read_bytes()
    if hashlib.sha256(source).hexdigest() != SHA256:
        parser.error("SHA-256 mismatch for ustrcase.cpp")
    text = re.sub(r"//[^\n]*", "", source.decode())
    data = bytearray()
    for block, count in [("0370", 0x90), ("1F00", 0x100)]:
        body = re.search(rf"uint16_t data{block}\[\] = \{{([^}}]+)\}};", text)[1]
        words = [t.strip() for t in body.split(",") if t.strip()]
        assert len(words) == count
        for word in words:
            cp, *flags = (t.strip() for t in word.split("|"))
            data += struct.pack("<H", int(cp, 0) | sum(FLAGS[flag] for flag in flags))
    target = Path(__file__).resolve().parents[1] / "data/greek-upper.bin"
    if args.check:
        if target.read_bytes() != data:
            parser.error(f"{target.name} differs from generated data")
    else:
        target.write_bytes(data)


if __name__ == "__main__":
    main()
