#!/bin/sh
# Measures the engine's line and region coverage over directories of plain
# JavaScript files. Inputs can include a corpus exported as JavaScript or
# the suites produced by suites.sh.
#
#   coverage.sh [-j JOBS] [-o OUT] [-r SANDBOLT-RUN-OPTIONS] DIR...
#   coverage.sh report OUT
#   coverage.sh diff OUT_A OUT_B
#
# The first form builds sandbolt-run with -C instrument-coverage and runs
# each .js file under every DIR in a new engine. Up to JOBS batches run in
# parallel. If a signal or timeout stops a batch, the script retries each
# file separately so only the file that stopped it goes unmeasured.
# The report shows coverage by crate and for the 25 largest source files.
# OUT defaults to coverage/<first DIR's name>. It holds the merged profile,
# an lcov export, a per-file summary (files.tsv), each file's outcome
# (outcomes.log), and the report.
#
# The second form regenerates the report from the profile in OUT. The third
# compares two output directories. For each crate it lists lines covered by
# only one run and the files where each run leads by the most.
#
# Install llvm-tools for the build toolchain with rustup component add
# llvm-tools. Set CARGO to build through a wrapper and JOBS to control
# parallelism. Options after -r (for example '--heap 16777216') apply to
# every file. The script uses sandbolt-run's default limits except for a
# 1000 ms deadline to allow for slower instrumented builds.
set -eu

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
repo=$(CDPATH='' cd -- "$here/../../.." && pwd -P)

lcov_lines() {
    # Print crates/<path><TAB>line for every line run according to lcov.
    # Strip the checkout path so results from two checkouts can be compared.
    awk -F'[:,]' '
        /^SF:/ { file = substr($0, 4); sub(/.*\/crates\//, "crates/", file) }
        /^DA:/ && $3 > 0 { print file "\t" $2 }' "$1"
}

crate_of() {
    sed -E 's|^crates/([^/]+)/.*|\1|'
}

# Writes OUT's lcov export, per-file summary, and report from its profile.
report() {
    out=$1
    run=$(cat "$out/binary")
    ignore='/\.cargo/|/rustc/|/library/|crates/sandbolt-fuzz/|crates/sandbolt-test262/|/tests?/|/benches/|/examples/|tests\.rs$'
    "$tools/llvm-cov" export --format=lcov "$run" --instr-profile="$out/coverage.profdata" \
        --ignore-filename-regex="$ignore" > "$out/coverage.lcov"
    "$tools/llvm-cov" export --format=text --summary-only "$run" \
        --instr-profile="$out/coverage.profdata" --ignore-filename-regex="$ignore" > "$out/summary.json"
    # Strip the totals at the end and print one row per file with its name,
    # line count, covered line count, region count, and covered region
    # count.
    sed 's/,"totals":.*//; s/{"filename":/\n/g' "$out/summary.json" | sed -n -E \
        's|^"[^"]*/(crates/[^"]*)".*"lines":\{"count":([0-9]+),"covered":([0-9]+).*"regions":\{"count":([0-9]+),"covered":([0-9]+).*|\1\t\2\t\3\t\4\t\5|p' \
        > "$out/files.tsv"
    if [ ! -s "$out/files.tsv" ]; then
        echo "coverage.sh: no engine source files in the coverage summary" >&2
        exit 1
    fi
    {
        cat "$out/counts"
        printf '\n%-22s %9s %9s %7s %9s %9s %7s\n' crate lines covered '%' regions covered '%'
        awk -F'\t' '
            function row(name, l, lc, r, rc) {
                return sprintf("%-22s %9d %9d %6.1f%% %9d %9d %6.1f%%", name, l, lc,
                    100 * lc / (l ? l : 1), r, rc, 100 * rc / (r ? r : 1))
            }
            {
                crate = $1; sub(/^crates\//, "", crate); sub(/\/.*/, "", crate)
                l[crate] += $2; lc[crate] += $3; r[crate] += $4; rc[crate] += $5
                tl += $2; tlc += $3; tr += $4; trc += $5
            }
            END {
                for (c in l) print row(c, l[c], lc[c], r[c], rc[c]) | "LC_ALL=C sort"
                close("LC_ALL=C sort")
                print row("total", tl, tlc, tr, trc)
            }' "$out/files.tsv"
        printf '\nThe 25 largest files:\n'
        printf '%-64s %7s %7s %7s\n' file lines 'lines %' 'regions %'
        sort -t "$(printf '\t')" -k2,2nr "$out/files.tsv" | head -25 | awk -F'\t' '{
            printf "%-64s %7d %6.1f%% %6.1f%%\n", $1, $2, 100 * $3 / ($2 ? $2 : 1), 100 * $5 / ($4 ? $4 : 1)
        }'
    } | tee "$out/report.txt"
}


if [ "${1:-}" = diff ]; then
    [ "$#" -eq 3 ] || { echo 'usage: coverage.sh diff OUT_A OUT_B' >&2; exit 64; }
    a=$2 b=$3
    for side in "$a" "$b"; do
        if [ ! -s "$side/coverage.lcov" ]; then
            echo "coverage.sh: $side/coverage.lcov is missing or empty" >&2
            exit 1
        fi
    done
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    lcov_lines "$a/coverage.lcov" | LC_ALL=C sort -u > "$tmp/a"
    lcov_lines "$b/coverage.lcov" | LC_ALL=C sort -u > "$tmp/b"
    LC_ALL=C comm -23 "$tmp/a" "$tmp/b" > "$tmp/only-a"
    LC_ALL=C comm -13 "$tmp/a" "$tmp/b" > "$tmp/only-b"
    LC_ALL=C comm -12 "$tmp/a" "$tmp/b" > "$tmp/both"
    printf 'A = %s\nB = %s\n\n' "$a" "$b"
    printf '%-22s %10s %10s %10s\n' crate 'only A' 'only B' both
    for set in only-a only-b both; do
        cut -f1 "$tmp/$set" | crate_of | LC_ALL=C sort | uniq -c |
            awk -v set="$set" '{ print $2 "\t" set "\t" $1 }'
    done | awk -F'\t' '
        { count[$1, $2] = $3; crates[$1] = 1 }
        END {
            for (c in crates) printf "%-22s %10d %10d %10d\n", c, count[c, "only-a"], count[c, "only-b"], count[c, "both"]
        }' | LC_ALL=C sort
    for side in a b; do
        printf '\nFiles with the most lines only %s covers:\n' "$(echo "$side" | tr ab AB)"
        cut -f1 "$tmp/only-$side" | LC_ALL=C sort | uniq -c | sort -rn | head -15 |
            awk '{ printf "%8d  %s\n", $1, $2 }'
    done
    exit 0
fi

host=$(rustc -vV | sed -n 's/^host: //p')
tools="$(rustc --print sysroot)/lib/rustlib/$host/bin"
if [ ! -x "$tools/llvm-profdata" ]; then
    echo "coverage.sh: no llvm-profdata in $tools; run rustup component add llvm-tools" >&2
    exit 1
fi

if [ "${1:-}" = report ]; then
    [ "$#" -eq 2 ] || { echo 'usage: coverage.sh report OUT' >&2; exit 64; }
    report "$2"
    exit 0
fi

jobs=${JOBS:-$(nproc)}
out=
options=
while [ "$#" -gt 0 ]; do
    case $1 in
        -j) jobs=$2; shift 2 ;;
        -o) out=$2; shift 2 ;;
        -r) options=$2; shift 2 ;;
        --) shift; break ;;
        -*) echo "coverage.sh: unknown option $1" >&2; exit 64 ;;
        *) break ;;
    esac
done
if [ "$#" -eq 0 ]; then
    echo 'usage: coverage.sh [-j JOBS] [-o OUT] [-r SANDBOLT-RUN-OPTIONS] DIR...' >&2
    exit 64
fi
for dir in "$@"; do
    [ -d "$dir" ] || { echo "coverage.sh: $dir isn't a directory" >&2; exit 64; }
done
out=${out:-$here/coverage/$(basename -- "$1")}
mkdir -p -- "$out"
out=$(CDPATH='' cd -- "$out" && pwd -P)

target="$repo/target/coverage"
(cd "$repo" && ${CARGO:-cargo} build --locked --release -p sandbolt-fuzz --bin sandbolt-run \
    --target "$host" --target-dir "$target" \
    --config 'build.rustflags=["-Cinstrument-coverage"]' \
    --config profile.release.debug-assertions=true \
    --config profile.release.overflow-checks=true) >&2
run="$target/$host/release/sandbolt-run"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/profiles"
# File names travel NUL-separated, so any name works.
find "$@" -type f -name '*.js' -print0 > "$work/files"
total=$(tr -cd '\0' < "$work/files" | wc -c)
echo "coverage.sh: $total files, $jobs at a time" >&2

# One process per batch of files keeps the profiles few. A batch that a
# signal or the timeout ended wrote no profile, so its files run again one
# by one, and only a file that kills its own run goes unmeasured.
cat > "$work/batch.sh" <<'EOF'
#!/bin/sh
batch=$(mktemp -u "$WORK/profiles/XXXXXXXX")
# sandbolt-run exits 0, 2, or 101 for how the scripts ended, and anything
# below 124 means it couldn't run them.
LLVM_PROFILE_FILE="$batch-%p.profraw" timeout 900 "$RUN" --quiet --deadline-ms 1000 $OPTIONS "$@" \
    >/dev/null 2>>"$batch.log"
status=$?
case $status in
    0 | 2 | 101) ;;
    12[4-9] | 1[3-9][0-9] | 2[0-9][0-9])
        for file in "$@"; do
            LLVM_PROFILE_FILE="$batch-%p.profraw" timeout 60 "$RUN" --quiet --deadline-ms 1000 \
                $OPTIONS "$file" >/dev/null 2>>"$batch.log"
            single=$?
            case $single in
                0 | 2 | 101) ;;
                12[4-9] | 1[3-9][0-9] | 2[0-9][0-9]) printf '%s\0' "$file" >> "$batch.lost" ;;
                *) echo "sandbolt-run exited $single" >> "$batch.error" ;;
            esac
        done
        ;;
    *) echo "sandbolt-run exited $status" >> "$batch.error" ;;
esac
exit 0
EOF
chmod +x "$work/batch.sh"
WORK=$work RUN=$run OPTIONS=$options xargs -0 -P "$jobs" -n 50 "$work/batch.sh" < "$work/files"
if cat "$work"/profiles/*.error > "$work/errors" 2>/dev/null; then
    echo "coverage.sh: sandbolt-run couldn't run some files:" >&2
    sort "$work/errors" | uniq -c >&2
    cat "$work"/profiles/*.log >&2
    exit 1
fi
cat "$work"/profiles/*.lost 2>/dev/null | tr '\0' '\n' > "$out/unmeasured.txt" || true
lost=$(cat "$work"/profiles/*.lost 2>/dev/null | tr -cd '\0' | wc -c)
cat "$work"/profiles/*.log > "$out/outcomes.log" 2>/dev/null || true

"$tools/llvm-profdata" merge -sparse "$work"/profiles/*.profraw -o "$out/coverage.profdata"
printf '%s\n' "$run" > "$out/binary"
printf '%s files, %s unmeasured (the run died before its profile was written)\n' \
    "$total" "$lost" > "$out/counts"
report "$out"

