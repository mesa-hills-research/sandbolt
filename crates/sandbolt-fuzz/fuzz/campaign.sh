#!/usr/bin/env bash
# Runs the three fuzz targets for a while and keeps what they find.
#
#   campaign.sh start DIR [--time SECONDS] [--workers N] [--seeds DIR]
#                         [--timeout SECONDS] [--gc-stress]
#   campaign.sh status DIR
#   campaign.sh stop DIR
#
# start builds the targets, copies them into DIR and runs each in the
# background with N workers (2 unless given) for SECONDS (3600 unless
# given), from this folder's seeds and, for js_text, from --seeds too.
# --timeout is libFuzzer's limit per input (10 seconds unless given), and
# --gc-stress builds the engine to collect at every allocation. The script
# targets read their limits from SANDBOLT_FUZZ_HEAP, SANDBOLT_FUZZ_STACK,
# SANDBOLT_FUZZ_DEADLINE_MS, SANDBOLT_FUZZ_GRACE_MS and
# SANDBOLT_FUZZ_THREAD_STACK when set, as src/lib.rs says. DIR
# gets a folder per target with corpus/, artifacts/ (the inputs that
# failed), failures (a line per failure with its reason, see
# src/failures.rs), log and pid. A campaign that is started again in the
# same DIR goes on from its corpus. status prints each target's last
# progress line and its failures, counted by class and message. stop ends
# the targets.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
targets=(js_ast js_text api_calls)
usage() {
    awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}" >&2
    exit 64
}
[ $# -ge 2 ] || usage
action=$1 dir=$2
shift 2
# Absolute and with symlinks resolved, as /proc/PID/exe names the target,
# so that `running` recognizes it whichever way DIR was given.
if [ -d "$dir" ]; then
    dir=$(cd "$dir" && pwd -P)
fi

# Whether the process in DIR/TARGET/pid is still that target.
running() {
    local pid
    pid=$(cat "$1/pid" 2>/dev/null) || return 1
    [ "$(readlink "/proc/$pid/exe" 2>/dev/null)" = "$1/target" ]
}

case $action in
start)
    time=3600 workers=2 seeds= timeout=10 gc_stress= profile=fuzz
    while [ $# -gt 0 ]; do
        case $1 in
        --time) time=$2; shift 2 ;;
        --workers) workers=$2; shift 2 ;;
        --seeds) seeds=$2; shift 2 ;;
        --timeout) timeout=$2; shift 2 ;;
        --gc-stress) gc_stress=--gc-stress profile=fuzz-gc; shift ;;
        *) usage ;;
        esac
    done
    mkdir -p "$dir"
    dir=$(cd "$dir" && pwd -P)
    for target in "${targets[@]}"; do
        if running "$dir/$target"; then
            echo "campaign.sh: $target already runs in $dir" >&2
            exit 1
        fi
    done
    "$here/build.sh" $gc_stress
    built=$(cd "$here" && ${CARGO:-cargo} metadata --locked --format-version 1 --no-deps |
        python3 -I -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
    built=$built/$(rustc -vV | sed -n 's/^host: //p')/$profile
    for target in "${targets[@]}"; do
        run=$dir/$target
        mkdir -p "$run/corpus" "$run/artifacts"
        install -m 755 "$built/$target" "$run/target.new"
        mv "$run/target.new" "$run/target"
        flags=(-fork="$workers" -ignore_crashes=1 -ignore_timeouts=1 -ignore_ooms=1
            -max_total_time="$time" -timeout="$timeout" -rss_limit_mb=2048
            -artifact_prefix="$run/artifacts/")
        inputs=("$run/corpus" "$here/seeds/$target")
        case $target in
        js_ast) flags+=(-max_len=1024) ;;
        js_text)
            flags+=(-max_len=4096 -dict="$here/dict/js.dict")
            [ -z "$seeds" ] || inputs+=("$seeds")
            ;;
        api_calls) flags+=(-max_len=512) ;;
        esac
        # A session of its own outlives the shell that started it. The
        # subshell becomes the target, so its pid is the target's.
        (cd "$run" && export SANDBOLT_FUZZ_FAILURES="$run/failures" &&
            exec setsid nohup nice -n 10 ./target "${flags[@]}" "${inputs[@]}" \
            >>log 2>&1 </dev/null) &
        echo $! >"$run/pid"
        echo "campaign.sh: $target runs as process $(cat "$run/pid")"
    done
    ;;
status)
    for target in "${targets[@]}"; do
        run=$dir/$target
        state=stopped
        running "$run" && state=running
        echo "$target ($state): $(grep -E '^#[0-9]+: cov' "$run/log" 2>/dev/null | tail -1 | cut -c1-120)"
        echo "  corpus $(find "$run/corpus" -type f 2>/dev/null | wc -l) files," \
            "failures $(find "$run/artifacts" -type f 2>/dev/null | wc -l)"
        find "$run/artifacts" -type f -printf '  %f\n' 2>/dev/null | sed 's/-[0-9a-f]\{40\}$//' |
            sort | uniq -c
        # Each line: target, input SHA-1, length, class, wall time, detail,
        # message. A panic's detail is its location, which tells panics apart.
        if [ -s "$run/failures" ]; then
            echo "  reasons ($run/failures):"
            awk '{
                key = $4; if ($4 == "panic") key = key " " $6
                $1 = $2 = $3 = $4 = $5 = $6 = ""; sub(/^ +/, "")
                print key ": " $0
            }' "$run/failures" | sort | uniq -c | sort -rn | sed 's/^/  /'
        fi
    done
    ;;
stop)
    for target in "${targets[@]}"; do
        run=$dir/$target
        if running "$run"; then
            # Fork mode starts its workers through a shell, so they aren't
            # the target's children, but they share its process group.
            kill -TERM -- "-$(cat "$run/pid")" || true
            echo "campaign.sh: stopped $target"
        fi
    done
    ;;
*) usage ;;
esac
