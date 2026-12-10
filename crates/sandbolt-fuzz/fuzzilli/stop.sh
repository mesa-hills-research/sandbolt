#!/usr/bin/env bash
# Stops a campaign that run.sh --detach started, and the shims it ran.
#
#   stop.sh CAMPAIGN
#
# It signals only processes whose command line names CAMPAIGN: its Fuzzilli
# (by --storagePath) and its copies of the shim. A process that took over an
# old process number is left alone.
set -euo pipefail

if [ $# -ne 1 ] || [ ! -d "$1" ]; then
    echo "usage: stop.sh CAMPAIGN" >&2
    exit 64
fi
campaign=$(cd "$1" && pwd)
pidfile=$campaign/fuzzilli.pid
fuzzilli_arg=--storagePath=$campaign/fuzzilli
shim=$campaign/sandbolt-reprl

# Prints the process's arguments, one per line, or nothing once it's gone.
arguments() {
    tr '\0' '\n' 2>/dev/null <"/proc/$1/cmdline" || true
}
is_fuzzilli() {
    arguments "$1" | grep -qxF -- "$fuzzilli_arg"
}
is_shim() {
    [ "$(arguments "$1" | head -n 1)" = "$shim" ]
}

stopped=0
pid=$(cat "$pidfile" 2>/dev/null || true)
if [ -n "$pid" ] && is_fuzzilli "$pid"; then
    # Fuzzilli shuts down on SIGINT and kills its shims.
    kill -INT "$pid" 2>/dev/null || true
    for _ in $(seq 60); do
        is_fuzzilli "$pid" || break
        sleep 1
    done
    if is_fuzzilli "$pid"; then
        kill -KILL "$pid" 2>/dev/null || true
    fi
    echo "stop.sh: stopped Fuzzilli (process $pid)"
    stopped=1
else
    echo "stop.sh: Fuzzilli for $campaign isn't running"
fi
shims=0
for dir in /proc/[0-9]*; do
    process=${dir#/proc/}
    if is_shim "$process"; then
        kill -KILL "$process" 2>/dev/null && shims=$((shims + 1))
    fi
done
[ "$shims" -eq 0 ] || echo "stop.sh: killed $shims leftover shims"
rm -f "$pidfile"
[ "$stopped" -eq 1 ] || [ "$shims" -gt 0 ] || exit 1
