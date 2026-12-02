#!/bin/sh
set -eu

if [ "$#" -gt 1 ]; then
    echo 'Usage: fetch-v8.sh [external-checkout-directory]' >&2
    exit 2
fi

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
repo=$(CDPATH='' cd -- "$here/../../../.." && pwd -P)
dir=${1:-${SANDBOLT_V8:-${XDG_CACHE_HOME:-$HOME/.cache}/sandbolt/v8}}
mkdir -p -- "$dir"
dir=$(CDPATH='' cd -- "$dir" && pwd -P)
case "$dir/" in
    "$repo/"*) echo 'Put the V8 checkout outside the Sandbolt repository.' >&2; exit 1 ;;
esac

checkout() (
    tree=$1
    remote=$2
    revision=$3
    shift 3
    case "$revision" in
        *[!0-9a-f]*) echo "Invalid commit pin for $remote." >&2; exit 1 ;;
    esac
    if [ "${#revision}" -ne 40 ]; then
        echo "Invalid commit pin for $remote." >&2
        exit 1
    fi
    if [ -L "$tree" ]; then
        echo "$tree is a symbolic link. Choose a different checkout." >&2
        exit 1
    fi
    mkdir -p -- "$tree"
    if [ ! -e "$tree/.git" ]; then
        if [ -n "$(ls -A -- "$tree")" ]; then
            echo "$tree holds files and is not a Git checkout." >&2
            exit 1
        fi
        git -C "$tree" init --quiet
    fi
    head=$(git -C "$tree" rev-parse --verify --quiet HEAD || true)
    if [ -z "$head" ]; then
        git -C "$tree" config remote.origin.url "$remote"
        if [ "$#" -gt 0 ]; then
            git -C "$tree" sparse-checkout set --no-cone "$@"
            git -C "$tree" fetch --quiet --depth 1 --filter=blob:none origin "$revision"
        else
            git -C "$tree" fetch --quiet --depth 1 origin "$revision"
        fi
        git -C "$tree" -c core.autocrlf=false checkout --quiet --detach "$revision"
        head=$(git -C "$tree" rev-parse --verify HEAD)
    fi
    if [ "$head" != "$revision" ]; then
        echo "$tree is at $head, not $revision. Choose a different checkout." >&2
        exit 1
    fi
    if [ -n "$(git -C "$tree" status --porcelain --untracked-files=no)" ]; then
        echo "$tree has changes to tracked files. Choose a clean checkout." >&2
        exit 1
    fi
)

# The paths and Mozilla DEPS lookup follow Ekuma's V8 checkout (0BSD).
revision=$(cat "$here/v8-revision.txt")
checkout "$dir" https://github.com/v8/v8.git "$revision" \
    /DEPS /test/intl/ /test/mjsunit/ /test/mozilla/ /test/test262/local-tests/test/ \
    /test/webkit/ '/tools/**/*.mjs' /tools/clusterfuzz/js_fuzzer/resources/differential_fuzz_library.js
mozilla=$(awk -F"'" '/\/mozilla-tests[.]git/ { print $(NF-1) }' "$dir/DEPS")
checkout "$dir/test/mozilla/data" https://chromium.googlesource.com/v8/deps/third_party/mozilla-tests.git "$mozilla"
printf 'V8 %s is in %s (Mozilla data %s)\n' "$revision" "$dir" "$mozilla"
