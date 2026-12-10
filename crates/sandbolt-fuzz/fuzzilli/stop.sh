#!/usr/bin/env bash
# Stops a campaign that run.sh --detach started, and the shims it ran.
#
#   stop.sh CAMPAIGN
#
# It signals the one process fuzzilli.pid names (see pidfile.sh) and the
# processes running the campaign's own copy of the shim, and nothing else.
set -euo pipefail

if [ $# -ne 1 ] || [ ! -d "$1" ]; then
    echo "usage: stop.sh CAMPAIGN" >&2
    exit 64
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=pidfile.sh
. "$here/pidfile.sh"
campaign=$(cd "$1" && pwd)
shim=$campaign/sandbolt-reprl

stopped=0
if pid=$(running_fuzzilli "$campaign"); then
    # Fuzzilli shuts down on SIGINT and kills its shims.
    kill -INT "$pid" 2>/dev/null || true
    for _ in $(seq 60); do
        running_fuzzilli "$campaign" >/dev/null || break
        sleep 1
    done
    if running_fuzzilli "$campaign" >/dev/null; then
        kill -KILL "$pid" 2>/dev/null || true
    fi
    echo "stop.sh: stopped Fuzzilli (process $pid)"
    stopped=1
else
    echo "stop.sh: Fuzzilli for $campaign isn't running"
fi
shims=0
for dir in /proc/[0-9]*; do
    if [ "$(readlink "$dir/exe" 2>/dev/null)" = "$shim" ]; then
        kill -KILL "${dir#/proc/}" 2>/dev/null && shims=$((shims + 1))
    fi
done
[ "$shims" -eq 0 ] || echo "stop.sh: killed $shims leftover shims"
rm -f "$campaign/fuzzilli.pid"
[ "$stopped" -eq 1 ] || [ "$shims" -gt 0 ] || exit 1
