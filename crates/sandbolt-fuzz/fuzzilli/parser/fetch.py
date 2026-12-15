"""Installs the packages a package-lock.json pins, as `npm ci --ignore-scripts`
would for packages that need no build step, without npm.

usage: python3 -I fetch.py LOCKFILE DEST

Each package comes from the lock file's `resolved` URL, must match its
`integrity` hash, and is unpacked into DEST/node_modules/... at the lock
file's path for it. DEST/node_modules must not exist yet.
"""

import base64
import hashlib
import io
import json
import os
import sys
import tarfile
import urllib.request


def fetch(url):
    request = urllib.request.Request(url, headers={"User-Agent": "dependency-fetch"})
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def check(data, integrity, name):
    algorithm, _, expected = integrity.partition("-")
    if algorithm not in ("sha512", "sha384", "sha256"):
        sys.exit(f"fetch.py: {name} has an integrity hash of unknown kind {algorithm}")
    actual = base64.b64encode(hashlib.new(algorithm, data).digest()).decode()
    if actual != expected:
        sys.exit(f"fetch.py: {name} doesn't match its {algorithm} hash")


def unpack(data, dest):
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        members = []
        for member in archive.getmembers():
            # npm packs every file under one top folder, usually package/.
            parts = member.name.split("/", 1)
            if len(parts) < 2 or not parts[1]:
                continue
            member.name = parts[1]
            members.append(member)
        # The data filter refuses absolute paths, links out of dest, and
        # device files.
        archive.extractall(dest, members=members, filter="data")


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: python3 -I fetch.py LOCKFILE DEST")
    with open(sys.argv[1], encoding="utf-8") as f:
        lock = json.load(f)
    dest = os.path.abspath(sys.argv[2])
    if os.path.exists(os.path.join(dest, "node_modules")):
        sys.exit(f"fetch.py: {dest}/node_modules exists already")
    for path, entry in sorted(lock["packages"].items()):
        if not path:
            continue
        if not path.startswith("node_modules/") or ".." in path.split("/"):
            sys.exit(f"fetch.py: unexpected package path {path}")
        data = fetch(entry["resolved"])
        check(data, entry["integrity"], path)
        target = os.path.join(dest, path)
        os.makedirs(target)
        unpack(data, target)
        print(f"{path} {entry['version']}")


main()
