#!/usr/bin/env bash
# Installs the pinned Swift toolchain and Fuzzilli checkout under DIR, adds
# the Sandbolt profile and builds Fuzzilli in release.
#
#   setup.sh [--compiler] DIR
#
# DIR gets downloads/, swift-6.4.3/ and fuzzilli/, whose FuzzilliCli is
# fuzzilli/.build/release/FuzzilliCli. --compiler also installs the
# JavaScript parser's packages that parser/package-lock.json pins, and
# builds fuzzilli/.build/release/FuzzILTool, which seeds.py needs and which
# runs node. Running it again checks every hash,
# resets the checkout to the pinned commit and rebuilds what changed. It
# leaves alone, and stops at, a swift-6.4.3/ or fuzzilli/ it didn't make.
# It needs Ubuntu 26.04 on x86_64, curl and git, and gpg to check the
# toolchain's signature too.
set -euo pipefail

compiler=
if [ "${1:-}" = --compiler ]; then
    compiler=1
    shift
fi
if [ $# -ne 1 ]; then
    echo "usage: setup.sh [--compiler] DIR" >&2
    exit 64
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
mkdir -p "$1"
dir=$(cd "$1" && pwd)

swift_version=6.4.3
swift_name=swift-$swift_version-RELEASE-ubuntu26.04
swift_url=https://download.swift.org/swift-$swift_version-release/ubuntu2604/swift-$swift_version-RELEASE/$swift_name.tar.gz
swift_sha256=0e408a922a6f00955cbc61ef7a1c40cee3bdbbecb7d50b98ad9aa3b943045613
# The Swift 6.x Release Signing Key, from https://www.swift.org/keys/all-keys.asc.
swift_key=52BB7E3DE28A71BE22EC05FFEF80A866B47A981F
fuzzilli_url=https://github.com/googleprojectzero/fuzzilli.git
fuzzilli_commit=f677082b132b545c4e2240a061271ba5de79ec5b

say() { echo "setup.sh: $*" >&2; }

# Temporary folders this script made, removed however it ends.
scratch=()
cleanup() {
    [ ${#scratch[@]} -eq 0 ] || rm -rf "${scratch[@]}"
}
trap cleanup EXIT

# The toolchain, checked by its SHA-256 and its signature.
mkdir -p "$dir/downloads"
tarball=$dir/downloads/$swift_name.tar.gz
matches() { echo "$swift_sha256  $tarball" | sha256sum --check --status; }
if ! { [ -f "$tarball" ] && matches; }; then
    say "downloading $swift_url"
    curl -fsSL --retry 3 -o "$tarball.part" "$swift_url"
    mv "$tarball.part" "$tarball"
    if ! matches; then
        say "$tarball doesn't match its pinned SHA-256"
        exit 1
    fi
fi
if command -v gpg >/dev/null; then
    curl -fsSL --retry 3 -o "$tarball.sig" "$swift_url.sig"
    # The server gzips the key file whether asked to or not.
    curl -fsSL --retry 3 --compressed -o "$dir/downloads/swift-keys.asc" https://www.swift.org/keys/all-keys.asc
    keyring=$(mktemp -d)
    scratch+=("$keyring")
    # gpg exits 2 when some old keys in the file don't import, and the
    # signature check below is what counts.
    gpg --homedir "$keyring" --batch --quiet --import "$dir/downloads/swift-keys.asc" 2>/dev/null || true
    # The check passes only when gpg accepts the signature and the key that
    # made it is the pinned one.
    verified=1
    report=$(gpg --homedir "$keyring" --batch --status-fd 1 --verify "$tarball.sig" "$tarball" 2>/dev/null) ||
        verified=0
    signer=$(awk '$2 == "VALIDSIG" { print $NF }' <<<"$report")
    if [ "$verified" -ne 1 ] || [ "$signer" != "$swift_key" ]; then
        say "$tarball has no good signature by $swift_key"
        exit 1
    fi
else
    say "gpg isn't installed, so the toolchain is checked by its SHA-256 alone"
fi

# A toolchain this script unpacked holds .sha256 with its tarball's hash.
toolchain=$dir/swift-$swift_version
if [ "$(cat "$toolchain/.sha256" 2>/dev/null)" != "$swift_sha256" ]; then
    if [ -e "$toolchain" ] && [ ! -f "$toolchain/.sha256" ]; then
        say "$toolchain exists and wasn't unpacked by setup.sh. Move it away first."
        exit 1
    fi
    say "unpacking the toolchain into $toolchain"
    unpacked=$(mktemp -d "$dir/.swift-unpack.XXXXXX")
    scratch+=("$unpacked")
    tar -xzf "$tarball" -C "$unpacked" --strip-components=1
    echo "$swift_sha256" >"$unpacked/.sha256"
    if [ -e "$toolchain" ]; then
        rm -rf "$toolchain"
    fi
    mv "$unpacked" "$toolchain"
fi
export PATH=$toolchain/usr/bin:$PATH
swift --version

# Fuzzilli at the pinned commit, with the profile and the pinned packages.
# A checkout this script made holds .git/sandbolt-setup, which git clean
# leaves alone, and only such a checkout gets reset and cleaned.
src=$dir/fuzzilli
if [ ! -e "$src" ]; then
    git init -q "$src"
    git -C "$src" remote add origin "$fuzzilli_url"
    touch "$src/.git/sandbolt-setup"
elif [ ! -f "$src/.git/sandbolt-setup" ]; then
    say "$src exists and wasn't made by setup.sh. Move it away first."
    exit 1
fi
if ! git -C "$src" cat-file -e "$fuzzilli_commit^{commit}" 2>/dev/null; then
    say "fetching Fuzzilli $fuzzilli_commit"
    git -C "$src" fetch -q --depth 1 origin "$fuzzilli_commit"
fi
git -C "$src" checkout -q --force --detach "$fuzzilli_commit"
git -C "$src" clean -q -f -d -x -e .build
git -C "$src" apply "$here/fuzzilli.patch"
cp "$here/SandboltProfile.swift" "$src/Sources/Fuzzilli/Profiles/SandboltProfile.swift"
cp "$here/Package.resolved" "$src/Package.resolved"

products=(FuzzilliCli)
if [ -n "$compiler" ]; then
    # The parser runs from Fuzzilli's resources, which the build copies.
    parser=$src/Sources/Fuzzilli/Compiler/Parser
    cp "$here/parser/package.json" "$here/parser/package-lock.json" "$parser/"
    python3 -I "$here/parser/fetch.py" "$here/parser/package-lock.json" "$parser" >/dev/null
    products+=(FuzzILTool)
fi
# Swift 6.4.3's default build system now and then fails while it plans the
# build, asking /usr/bin/ld for Apple's -version_details. The native one,
# deprecated but working, asks no such thing.
for product in "${products[@]}"; do
    say "building $product"
    (cd "$src" && nice swift build -c release --build-system native --force-resolved-versions \
        --product "$product")
    say "built $src/.build/release/$product"
done
