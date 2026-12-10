#!/usr/bin/env bash
# Builds sandbolt-reprl with coverage and runs a Fuzzilli campaign against it.
#
#   run.sh [options] CAMPAIGN
#
#   --time T        stop after T, such as 30s, 15m or 6h (default: run until stopped)
#   --jobs N        Fuzzilli jobs (default: 6)
#   --setup DIR     the directory setup.sh filled (default: ~/.cache/sandbolt-fuzzilli)
#   --shim PATH     run this sandbolt-reprl instead of building one
#   --gc-stress     build the engine with its gc_stress feature
#   --resume        go on from CAMPAIGN's corpus
#   --stats-every M export Fuzzilli's statistics every M minutes (default: 1)
#   --detach        start in the background and return, for stop.sh to end
#   -- ARGS         pass the rest to Fuzzilli
#
# CAMPAIGN gets the shim (sandbolt-reprl), Fuzzilli's storage (fuzzilli/,
# with crashes/, corpus/ and stats/), its log (fuzzilli.log), the shim's
# per-status counts (reprl-stats) and, with --detach, fuzzilli.pid.
# SANDBOLT_REPRL_* variables set here reach the shim.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
time= jobs=6 setup=$HOME/.cache/sandbolt-fuzzilli shim= gc_stress= resume= stats_every=1 detach=
extra=()
usage() {
    sed -n '2,19p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
    exit 64
}
while [ $# -gt 0 ]; do
    case $1 in
    --time) time=$2; shift 2 ;;
    --jobs) jobs=$2; shift 2 ;;
    --setup) setup=$2; shift 2 ;;
    --shim) shim=$2; shift 2 ;;
    --gc-stress) gc_stress=1; shift ;;
    --resume) resume=1; shift ;;
    --stats-every) stats_every=$2; shift 2 ;;
    --detach) detach=1; shift ;;
    --) shift; extra=("$@"); break ;;
    -*) usage ;;
    *) [ -z "${campaign:-}" ] || usage; campaign=$1; shift ;;
    esac
done
[ -n "${campaign:-}" ] || usage
mkdir -p "$campaign"
campaign=$(cd "$campaign" && pwd)
cli=$setup/fuzzilli/.build/release/FuzzilliCli
if [ ! -x "$cli" ]; then
    echo "run.sh: no FuzzilliCli in $setup. Run setup.sh $setup first." >&2
    exit 1
fi
if [ -d "$campaign/fuzzilli" ] && [ -z "$resume" ]; then
    echo "run.sh: $campaign already holds a campaign. Pass --resume to go on with it." >&2
    exit 1
fi
pid=$(cat "$campaign/fuzzilli.pid" 2>/dev/null || true)
if [ -n "$pid" ] && tr '\0' '\n' 2>/dev/null <"/proc/$pid/cmdline" |
    grep -qxF -- "--storagePath=$campaign/fuzzilli"; then
    echo "run.sh: $campaign is running as process $pid" >&2
    exit 1
fi

# The shim is copied into the campaign, so a cleaned target folder can't
# take it away while Fuzzilli still starts new copies of it.
if [ -z "$shim" ]; then
    features=()
    [ -z "$gc_stress" ] || features=(--features gc_stress)
    (cd "$repo" && nice cargo build -p sandbolt-fuzz --bin sandbolt-reprl "${features[@]}" \
        --profile fuzzilli \
        --config 'profile.fuzzilli.inherits="release"' \
        --config 'profile.fuzzilli.debug-assertions=true' \
        --config 'profile.fuzzilli.overflow-checks=true' \
        --config 'profile.fuzzilli.debug="line-tables-only"' \
        --config 'build.rustflags=["-Cpasses=sancov-module","-Cllvm-args=-sanitizer-coverage-level=3","-Cllvm-args=-sanitizer-coverage-trace-pc-guard"]')
    target=$(cd "$repo" && cargo metadata --format-version 1 --no-deps |
        python3 -I -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
    shim=$target/fuzzilli/sandbolt-reprl
fi
install -m 755 "$shim" "$campaign/sandbolt-reprl.new"
mv "$campaign/sandbolt-reprl.new" "$campaign/sandbolt-reprl"
sha256sum "$campaign/sandbolt-reprl" | tee "$campaign/sandbolt-reprl.sha256"

export SANDBOLT_REPRL_STATS=$campaign/reprl-stats
args=(--profile=sandbolt --jobs="$jobs" --storagePath="$campaign/fuzzilli"
    --exportStatistics --statisticsExportInterval="$stats_every")
[ -z "$time" ] || args+=(--maxRuntime="$time")
[ -z "$resume" ] || args+=(--resume)
command=(nice -n 10 "$cli" "${args[@]}" "${extra[@]}" "$campaign/sandbolt-reprl")
echo "${command[*]}" >"$campaign/command"
if [ -n "$detach" ]; then
    # A session of its own outlives the shell that started it.
    setsid nohup "${command[@]}" >>"$campaign/fuzzilli.log" 2>&1 </dev/null &
    echo $! >"$campaign/fuzzilli.pid"
    echo "run.sh: Fuzzilli runs as process $! and logs to $campaign/fuzzilli.log"
else
    "${command[@]}" 2>&1 | tee -a "$campaign/fuzzilli.log"
fi
