#!/bin/sh
# Builds the fuzz targets with libFuzzer's coverage instrumentation, on
# stable Rust and without a sanitizer. The targets land in
# target/<host triple>/fuzz/. Extra arguments go to cargo, such as
# `--bin js_ast`. The build uses the committed lock file as it is.
#
# Set CARGO to run cargo through a wrapper. The host triple is passed
# explicitly so the flags reach only the targets, not build scripts or
# proc macros.
set -eu
cd -- "$(dirname -- "$0")"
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
exec ${CARGO:-cargo} build --locked --profile fuzz --target "$triple" \
    --config "build.rustflags=[$(echo "$flags" | tr -d '\n')]" "$@"
