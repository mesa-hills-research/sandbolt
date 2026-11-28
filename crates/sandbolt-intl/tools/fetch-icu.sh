#!/bin/sh
set -eu

if [ "$#" -gt 1 ]; then
    echo 'Usage: fetch-icu.sh [external-cache-directory]' >&2
    exit 2
fi

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
repo=$(CDPATH='' cd -- "$here/../../.." && pwd -P)
cache=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/sandbolt/icu}
mkdir -p -- "$cache"
cache=$(CDPATH='' cd -- "$cache" && pwd -P)
case "$cache/" in
    "$repo/"*) echo 'Put the ICU cache outside the Sandbolt checkout.' >&2; exit 1 ;;
esac

while read -r release revision; do
    case "$revision" in
        *[!0-9a-f]*) echo "Invalid ICU pin for $release." >&2; exit 1 ;;
    esac
    if [ "${#revision}" -ne 40 ]; then
        echo "Invalid ICU pin for $release." >&2
        exit 1
    fi
    dir=$cache/$release
    if [ -L "$dir" ]; then
        echo "$dir is a symbolic link. Choose a different cache." >&2
        exit 1
    fi
    mkdir -p -- "$dir"
    if [ ! -e "$dir/.git" ]; then
        if [ -n "$(ls -A -- "$dir")" ]; then
            echo "$dir holds files and is not an ICU checkout." >&2
            exit 1
        fi
        git -C "$dir" init --quiet
    fi
    head=$(git -C "$dir" rev-parse --verify --quiet HEAD || true)
    if [ -z "$head" ]; then
        git -C "$dir" fetch --quiet --depth 1 https://github.com/unicode-org/icu.git "$revision"
        git -C "$dir" checkout --quiet --detach "$revision"
        head=$(git -C "$dir" rev-parse --verify HEAD)
    fi
    if [ "$head" != "$revision" ]; then
        echo "$dir is at $head, not $revision. Choose a different cache." >&2
        exit 1
    fi
    if [ -n "$(git -C "$dir" status --porcelain --untracked-files=no)" ]; then
        echo "$dir has changes to tracked files. Choose a clean cache." >&2
        exit 1
    fi
    printf 'ICU %s (%s) is in %s\n' "$release" "$revision" "$dir"
done < "$here/icu-revisions.txt"
