#!/usr/bin/env python3
"""Pack ICU 79.1 word dictionaries for Intl.Segmenter."""

import argparse
import hashlib
from pathlib import Path
import struct


LICENSE_HASH = "e09827667e0bb3c808b2a463548ba814a5e6249b67353234d70c8dfc2bcc417d"
DICTIONARIES = {
    "cj": "e73fd72048981d0cc13e9dc436a7eaba07ffb6eff58c8a59dc75c1df746663a0",
    "thai": "3166abde40c0f44ab91c28f5ce96d7d1472cb7882e1c0bda0a72f8f69dba4274",
    "khmer": "87bee2d17cd5148aa36957eb05409eefc124de8ad519b81b789298ef3e60b5d9",
    "burmese": "61d8abc3d9102b2f9bf0c9f44db0d7ab89b18172d8cd26832e4c83174bd8673b",
}


def pack(source, weighted):
    words = {}
    for line in source.decode("utf-8-sig").splitlines():
        fields = line.partition("#")[0].split()
        if fields:
            word = tuple(map(ord, fields[0]))
            cost = int(fields[1]) if weighted else 1
            assert 0 < cost < 256 and len(word) <= (20 if weighted else 33)
            words[word] = cost
    words = sorted(words.items())
    alphabet = [] if weighted else sorted({cp for word, _ in words for cp in word})
    assert len(alphabet) < 256
    labels = {cp: i for i, cp in enumerate(alphabet)}
    out = bytearray(struct.pack(f"<H{len(alphabet)}H", len(alphabet), *alphabet))
    states = {}
    inline = 256 if weighted else 2

    def node(lo, hi, depth):
        cost = 0
        if len(words[lo][0]) == depth:
            cost = words[lo][1]
            lo += 1
        if lo == hi:
            return -cost
        edges = []
        while lo < hi:
            cp = words[lo][0][depth]
            end = lo + 1
            while end < hi and words[end][0][depth] == cp:
                end += 1
            edges.append((cp if weighted else labels[cp], node(lo, end, depth + 1)))
            lo = end
        key = cost, tuple(edges)
        if key in states:
            return states[key]

        # Merge identical suffixes and write each shared state before its parents.
        # A target either holds a leaf's cost or points back to an earlier state.
        offset = len(out)
        states[key] = offset
        targets = [-target if target < 0 else inline + offset - target for _, target in edges]
        width = (max(targets).bit_length() + 7) // 8
        assert 1 <= width <= 3
        count = len(edges)
        out.append(min(count, 31) << 3 | (width - 1) << 1 | bool(cost))
        if count >= 31:
            out.extend(struct.pack("<H", count))
        if weighted and cost:
            out.append(cost)
        for (label, _), target in zip(edges, targets):
            out.extend(label.to_bytes(2 if weighted else 1, "little"))
            out.extend(target.to_bytes(width, "little"))
        return offset

    out.extend(struct.pack("<I", node(0, len(words), 0)))
    return out


def notice(name, source):
    header = []
    for line in source.decode("utf-8-sig").splitlines():
        line = line.strip()
        if not line.startswith("#"):
            break
        header.append(line[1:].strip())
    return f"ICU4C 79.1 {name}dict.txt\n\n" + "\n".join(header).strip() + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("icu", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    directory = args.icu / "icu4c/source/data/brkitr/dictionaries"
    def pinned(path, digest):
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() != digest:
            parser.error(f"SHA-256 mismatch for {path}")
        return data

    def write(path, data):
        if args.check:
            if path.read_bytes() != data:
                parser.error(f"{path.name} differs from generated data")
        else:
            path.write_bytes(data)

    license_text = pinned(args.icu / "LICENSE", LICENSE_HASH).decode().split("\n----------------------------------------------------------------------", 1)[0]
    notices = [license_text.strip() + "\n"]
    for name, digest in DICTIONARIES.items():
        data = pinned(directory / f"{name}dict.txt", digest)
        write(root / "data" / f"segment-dict-{name}.bin", pack(data, weighted=name == "cj"))
        notices.append(notice(name, data))
    write(root / "LICENSE-ICU-DICTIONARIES", "\n".join(notices).encode())


if __name__ == "__main__":
    main()
