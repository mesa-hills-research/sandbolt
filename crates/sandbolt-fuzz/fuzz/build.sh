#!/bin/sh
# Builds the fuzz targets on stable Rust with libFuzzer coverage
# instrumentation and no sanitizer. The build uses the committed lock file
# unchanged and writes binaries to target/<host triple>/fuzz/. Extra
# arguments such as `--bin js_ast` go to cargo.
#
# Pass --gc-stress first to collect garbage at every allocation point and
# report any use of a value freed by collection. These binaries go in
# target/<host triple>/fuzz-gc/ instead.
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
