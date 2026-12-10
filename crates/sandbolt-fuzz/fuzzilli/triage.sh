#!/usr/bin/env bash
# Runs each crash and timeout Fuzzilli kept again, and prints one line per
# distinct failure with the smallest file that shows it.
#
#   triage.sh [--shim PATH] [--run PATH] DIR...
#
# A DIR that run.sh made (it holds fuzzilli/crashes) stands for its crashes,
# their duplicates and its timeouts, and its own sandbolt-reprl. Any other
# DIR is a folder of .js files. Each file runs once in sandbolt-reprl, which
# names the failure's class and a panic's location, and the smallest file of
# each failure runs again in sandbolt-run, the plain reproducer, under the
# same limits. --run takes a sandbolt-run binary, and without it one is
# built. SANDBOLT_REPRL_* variables set here reach both.
#
# Each line reads: class, where (a panic's location, or the signal), how
# many files show it, the smallest one, and how sandbolt-run ended on it.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
shim= run=
dirs=()
while [ $# -gt 0 ]; do
    case $1 in
    --shim) shim=$2; shift 2 ;;
    --run) run=$2; shift 2 ;;
    -*) sed -n '2,16p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2; exit 64 ;;
    *) dirs+=("$1"); shift ;;
    esac
done
[ ${#dirs[@]} -gt 0 ] || { echo "usage: triage.sh [--shim PATH] [--run PATH] DIR..." >&2; exit 64; }

folders=()
for dir in "${dirs[@]}"; do
    if [ -d "$dir/fuzzilli/crashes" ]; then
        [ -n "$shim" ] || shim=$dir/sandbolt-reprl
        for sub in crashes crashes/duplicates timeouts; do
            [ ! -d "$dir/fuzzilli/$sub" ] || folders+=("$dir/fuzzilli/$sub")
        done
    else
        folders+=("$dir")
    fi
done
files=()
for folder in "${folders[@]}"; do
    for file in "$folder"/*.js; do
        [ ! -f "$file" ] || files+=("$file")
    done
done
if [ -z "$shim" ] || [ ! -x "$shim" ]; then
    echo "triage.sh: no sandbolt-reprl. Pass --shim or a campaign folder." >&2
    exit 64
fi
if [ ${#files[@]} -eq 0 ]; then
    echo "triage.sh: no .js files" >&2
    exit 0
fi

heap=${SANDBOLT_REPRL_HEAP:-33554432}
stack=${SANDBOLT_REPRL_STACK:-262144}
deadline=${SANDBOLT_REPRL_DEADLINE_MS:-500}
grace=${SANDBOLT_REPRL_GRACE_MS:-2000}
margin=${SANDBOLT_REPRL_MARGIN_MS:-1000}
thread=${SANDBOLT_REPRL_THREAD_STACK:-1048576}
settings=()
[ "${SANDBOLT_REPRL_CATCHABLE_OOM:-0}" = 0 ] || settings+=(--catchable-oom)
[ "${SANDBOLT_REPRL_QUIET_REJECTIONS:-0}" = 0 ] || settings+=(--quiet-rejections)
limit=$(((deadline + grace + margin) / 1000 + 10))

if [ -z "$run" ]; then
    (cd "$repo" && nice cargo build -q -p sandbolt-fuzz --bin sandbolt-run \
        --profile fuzzilli-triage \
        --config 'profile.fuzzilli-triage.inherits="release"' \
        --config 'profile.fuzzilli-triage.debug-assertions=true' \
        --config 'profile.fuzzilli-triage.overflow-checks=true' \
        --config 'profile.fuzzilli-triage.debug="line-tables-only"')
    target=$(cd "$repo" && cargo metadata --format-version 1 --no-deps |
        python3 -I -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
    run=$target/fuzzilli-triage/sandbolt-run
fi

# Prints "CLASS WHERE" for how a run ended, from its stderr and status.
verdict() {
    local status=$1 log=$2 line class place
    line=$(grep -m1 -E '^sandbolt-reprl: (PANIC|LATE|HANG|MEMORY) ' "$log" || true)
    if [ -n "$line" ]; then
        read -r _ class _ place _ <<<"$line"
        case $class in
        PANIC) echo "PANIC $place" ;;
        *) echo "$class -" ;;
        esac
    elif grep -q 'has overflowed its stack' "$log"; then
        echo "NATIVE-STACK-OVERFLOW -"
    elif [ "$status" -eq 124 ]; then
        echo "NO-RETURN timeout-${limit}s"
    elif [ "$status" -gt 128 ]; then
        echo "SIGNAL $(kill -l $((status - 128)) 2>/dev/null || echo $((status - 128)))"
    else
        echo "NO-FAILURE status-$status"
    fi
}

# Each crash aborts, and a core file per run would only take time and disk.
ulimit -c 0
declare -A count smallest size
log=$(mktemp)
trap 'rm -f "$log"' EXIT
for file in "${files[@]}"; do
    status=0
    # The subshell keeps bash's own note about each abort off the screen.
    (timeout "$limit" "$shim" "$file" >/dev/null 2>"$log" </dev/null; exit $?) 2>/dev/null || status=$?
    key=$(verdict "$status" "$log")
    bytes=$(wc -c <"$file")
    count[$key]=$((${count[$key]:-0} + 1))
    if [ -z "${size[$key]:-}" ] || [ "$bytes" -lt "${size[$key]}" ]; then
        size[$key]=$bytes
        smallest[$key]=$file
    fi
done

for key in "${!count[@]}"; do
    file=${smallest[$key]}
    status=0
    (timeout "$limit" "$run" --quiet --heap "$heap" --stack "$stack" --deadline-ms "$deadline" \
        --grace-ms "$grace" --thread-stack "$thread" "${settings[@]}" "$file" >/dev/null 2>"$log" </dev/null; exit $?) 2>/dev/null ||
        status=$?
    case $status in
    0) plain="no failure" ;;
    2) plain="late (exit 2)" ;;
    101) plain="panic (exit 101)" ;;
    124) plain="no return in ${limit}s" ;;
    *) plain="exit $status" ;;
    esac
    [ "$status" -le 128 ] || [ "$status" -eq 124 ] ||
        plain="signal $(kill -l $((status - 128)) 2>/dev/null || echo $((status - 128)))"
    read -r class place <<<"$key"
    printf '%s\t%s\t%s files\t%s (%s bytes)\tsandbolt-run: %s\n' \
        "$class" "$place" "${count[$key]}" "$file" "${size[$key]}" "$plain"
done | sort
