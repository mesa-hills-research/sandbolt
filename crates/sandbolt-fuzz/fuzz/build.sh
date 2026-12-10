#!/bin/sh
# Builds the fuzz targets with libFuzzer's coverage instrumentation, on
# stable Rust and without a sanitizer. The targets land in
# target/<host triple>/fuzz/. Extra arguments go to cargo, such as
# `--bin js_ast`. The build uses the committed lock file as it is.
#
# With --gc-stress first, the engine collects garbage at every allocation
# point and reports a value used after a collection freed it. That build
# lands in target/<host triple>/fuzz-gc/ instead.
#
# Set CARGO to run cargo through a wrapper. The host triple is passed
# explicitly so the flags reach only the targets, not build scripts or
# proc macros.
set -eu
cd -- "$(dirname -- "$0")"
profile=fuzz
if [ "${1:-}" = --gc-stress ]; then
    shift
    set -- --features gc_stress "$@"
    profile=fuzz-gc
fi
triple=$(rustc -vV | sed -n 's/^host: //p')
flags='"-Cpasses=sancov-module",
 "-Cllvm-args=-sanitizer-coverage-level=4",
 "-Cllvm-args=-sanitizer-coverage-inline-8bit-counters",
 "-Cllvm-args=-sanitizer-coverage-pc-table",
 "-Cllvm-args=-sanitizer-coverage-trace-compares",
 "-Cllvm-args=-sanitizer-coverage-stack-depth",
 "--cfg=fuzzing"'
if [ -n "${SANDBOLT_FUZZ_PLANTED:-}" ]; then
    flags="$flags, \"--cfg=sandbolt_fuzz_planted\""
fi
exec ${CARGO:-cargo} build --locked --profile "$profile" --target "$triple" \
    --config "build.rustflags=[$(echo "$flags" | tr -d '\n')]" "$@"
