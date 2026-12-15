#!/bin/sh
# Fetches Test262 into DIR at the revision pinned in test262.conf. By default it uses test262/
# beside this script as specified in test262.conf. Run again after the pin changes.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
revision=$(sed -n 's/^revision=\([0-9a-f]\{40\}\)$/\1/p' "$here/test262.conf")
if [ -z "$revision" ]; then
    echo "fetch-test262.sh: $here/test262.conf has no revision=<full commit hash>" >&2
    exit 1
fi
dir=${1:-$here/test262}

if [ -e "$dir" ] && [ ! -d "$dir/.git" ] && [ -n "$(ls -A "$dir")" ]; then
    echo "fetch-test262.sh: $dir holds files and isn't a Git checkout" >&2
    exit 1
fi
mkdir -p "$dir"
cd "$dir"
if [ ! -d .git ]; then
    git init -q
fi
if [ "$(git --git-dir=.git rev-parse --verify -q HEAD || true)" != "$revision" ]; then
    git --git-dir=.git fetch -q --depth 1 https://github.com/tc39/test262.git "$revision"
    git --git-dir=.git checkout -q --detach "$revision"
fi
head=$(git --git-dir=.git rev-parse --verify HEAD)
if [ "$head" != "$revision" ]; then
    echo "fetch-test262.sh: $dir is at $head, not $revision" >&2
    exit 1
fi
echo "Test262 $revision is in $dir"
