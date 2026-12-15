#!/bin/sh
# Exports conformance tests as plain JavaScript. Test262 uses the revision
# pinned in crates/sandbolt-test262/test262.conf. V8's mjsunit, Mozilla, and
# WebKit suites use the revision pinned in
# crates/sandbolt/tests/v8_conformance/v8-revision.txt.
#
#   suites.sh OUT
#
# OUT/test262, OUT/mjsunit, OUT/mozilla, and OUT/webkit contain one file per
# test. Each includes the same harness as the conformance runner so
# coverage.sh can run it on its own. The script skips Test262 module tests
# and the Mozilla and WebKit files skipped by the V8 runner.
#
# OUT/js_text contains seeds for the js_text target. Each test's text
# follows a short substitute for the Test262 and mjsunit harnesses so the
# seed stays small enough for libFuzzer to mutate.
#
# Set TEST262 and V8 to use existing checkouts. Otherwise the repository's
# fetch scripts use ~/.cache/sandbolt (or $XDG_CACHE_HOME/sandbolt). Both
# checkouts must be at the pinned revisions with no changed or untracked
# files. OUT must be new, empty, or from an earlier run. The script empties
# it before writing.
set -eu

if [ "$#" -ne 1 ]; then
    echo 'usage: suites.sh OUT' >&2
    exit 64
fi
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
repo=$(CDPATH='' cd -- "$here/../../.." && pwd -P)
cache=${XDG_CACHE_HOME:-$HOME/.cache}/sandbolt
out=$(realpath -m -- "$1")
test262=$(realpath -m -- "${TEST262:-$cache/test262}")
v8=$(realpath -m -- "${V8:-$cache/v8}")
marker=.sandbolt-suites

# OUT must neither contain nor sit inside the Test262 checkout, the V8
# checkout, or the repository. Use a new directory, an empty one, or a
# previous output directory because the script replaces its contents.
for other in "$test262" "$v8" "$repo"; do
    case "$out/" in "$other/"*) echo "suites.sh: $out is inside $other" >&2; exit 1 ;; esac
    case "$other/" in "$out/"*) echo "suites.sh: $out holds $other" >&2; exit 1 ;; esac
done
if [ -e "$out" ] && [ ! -e "$out/$marker" ] && [ -n "$(ls -A -- "$out")" ]; then
    echo "suites.sh: $out holds files suites.sh didn't write" >&2
    exit 1
fi

"$repo/crates/sandbolt-test262/fetch-test262.sh" "$test262" >&2
"$repo/crates/sandbolt/tests/v8_conformance/fetch-v8.sh" "$v8" >&2
# Require the pinned revisions with no edits or extra files.
require_clean() {
    dir=$1
    shift
    if ! changes=$(git -C "$dir" status --porcelain --untracked-files=all -- "$@"); then
        echo "suites.sh: can't read the state of $dir" >&2
        exit 1
    fi
    if [ -n "$changes" ]; then
        echo "suites.sh: $dir has changed or untracked files under $*" >&2
        exit 1
    fi
}
require_clean "$test262" test harness
require_clean "$v8" test/mjsunit test/mozilla test/webkit
# V8 ignores test/mozilla/data because it has its own checkout.
require_clean "$v8/test/mozilla/data" .

shim="$here/seeds/harness-shim.js"
mkdir -p -- "$out"
touch -- "$out/$marker"
rm -rf -- "$out/test262" "$out/mjsunit" "$out/mozilla" "$out/webkit" "$out/js_text"
mkdir -p -- "$out/test262" "$out/mjsunit" "$out/mozilla" "$out/webkit" "$out/js_text"

# Test262 uses the includes and flags in each test's front matter to select
# the harness.
(cd "$test262" && find test -name '*.js' ! -name '*_FIXTURE.js' | LC_ALL=C sort) |
while IFS= read -r file; do
    meta=$(awk '
        { sub(/\r$/, "") }
        /\/\*---/ { inside = 1; next }
        /---\*\// { exit }
        !inside { next }
        /^includes:/ {
            list = $0; sub(/^includes:[ \t]*/, "", list)
            if (list ~ /^\[/) { gsub(/[][,]/, " ", list); print "includes " list; key = "" }
            else key = "includes"
            next
        }
        /^flags:/ {
            list = $0; sub(/^flags:[ \t]*/, "", list)
            gsub(/[][,]/, " ", list); print "flags " list; key = ""
            next
        }
        /^[ \t]*- / && key == "includes" { item = $0; sub(/^[ \t]*- /, "", item); print "includes " item; next }
        /^[^ \t]/ { key = "" }
    ' "$test262/$file")
    flags=$(printf '%s\n' "$meta" | sed -n 's/^flags //p')
    case " $flags " in *" module "*) continue ;; esac
    name=$(printf '%s' "${file#test/}" | tr '/' '_')
    {
        case " $flags " in *" onlyStrict "*) printf '"use strict";\n' ;; esac
        case " $flags " in
            *" raw "*) ;;
            *)
                cat "$test262/harness/assert.js" "$test262/harness/sta.js"
                case " $flags " in *" async "*) cat "$test262/harness/doneprintHandle.js" ;; esac
                for include in $(printf '%s\n' "$meta" | sed -n 's/^includes //p'); do
                    cat "$test262/harness/$include"
                done
                ;;
        esac
        cat "$test262/$file"
    } > "$out/test262/$name"
    { cat "$shim"; cat "$test262/$file"; } > "$out/js_text/test262_$name"
done

# For mjsunit, prepend mjsunit.js and the files listed in `// Files:`.
(cd "$v8" && find test/mjsunit -name '*.js' ! -name mjsunit.js ! -name mjsunit_numfuzz.js |
    LC_ALL=C sort) |
while IFS= read -r file; do
    name=$(printf '%s' "${file#test/mjsunit/}" | tr '/' '_')
    {
        if ! grep -q '^// NO HARNESS' "$v8/$file"; then
            cat "$v8/test/mjsunit/mjsunit.js"
        fi
        for extra in $(sed -n 's|^// Files:||p' "$v8/$file"); do
            if [ -f "$v8/$extra" ]; then cat "$v8/$extra"; fi
        done
        cat "$v8/$file"
    } > "$out/mjsunit/$name"
    { cat "$shim"; cat "$v8/$file"; } > "$out/js_text/mjsunit_$name"
done

# Use the V8 runner's Mozilla suites under data/ and skip harness files.
# Prepend mozilla-shell-emulation.js and the shell.js file from each
# directory down to the one containing the test.
(cd "$v8" && find test/mozilla/data -name '*.js' \
    ! -name browser.js ! -name shell.js ! -name jsref.js ! -name template.js | LC_ALL=C sort) |
while IFS= read -r file; do
    rest=${file#test/mozilla/data/}
    case ${rest%%/*} in
        ecma | ecma_2 | ecma_3 | js1_1 | js1_2 | js1_3 | js1_4 | js1_5) ;;
        *) continue ;;
    esac
    case /$rest in */CVS/* | */.*) continue ;; esac
    name=$(printf '%s' "$rest" | tr '/' '_')
    {
        cat "$v8/test/mozilla/mozilla-shell-emulation.js"
        prefix=test/mozilla
        dirs=${file#test/mozilla/}
        dirs=${dirs%/*}
        for dir in $(printf '%s' "$dirs" | tr '/' ' '); do
            prefix=$prefix/$dir
            if [ -f "$v8/$prefix/shell.js" ]; then cat "$v8/$prefix/shell.js"; fi
        done
        cat "$v8/$file"
    } > "$out/mozilla/$name"
    { cat "$shim"; cat "$v8/$file"; } > "$out/js_text/mozilla_$name"
done

# Wrap each WebKit test outside resources/ between standalone-pre.js and
# standalone-post.js.
(cd "$v8" && find test/webkit -name '*.js' | LC_ALL=C sort) |
while IFS= read -r file; do
    case /${file#test/webkit/} in */resources/* | */.*) continue ;; esac
    name=$(printf '%s' "${file#test/webkit/}" | tr '/' '_')
    {
        cat "$v8/test/webkit/resources/standalone-pre.js"
        cat "$v8/$file"
        cat "$v8/test/webkit/resources/standalone-post.js"
    } > "$out/webkit/$name"
    { cat "$shim"; cat "$v8/$file"; } > "$out/js_text/webkit_$name"
done

for set in test262 mjsunit mozilla webkit js_text; do
    printf '%s: %s files, %s\n' "$set" "$(ls "$out/$set" | wc -l)" "$(du -sh "$out/$set" | cut -f1)"
done
