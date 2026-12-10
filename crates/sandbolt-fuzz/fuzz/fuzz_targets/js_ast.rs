//! The input picks a program from the grammar in `src/ast.rs`. With
//! `SANDBOLT_FUZZ_EXPORT=DIR` each input's program is written to `DIR`
//! instead of run, and with `SANDBOLT_FUZZ_VERBOSE` set it goes to stderr
//! before it runs.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sandbolt_fuzz_targets::{ast, check_script, export, script_limits, verbose};

fuzz_target!(|data: &[u8]| {
    let source = ast::program(data);
    if export(data, &source) {
        return;
    }
    if verbose() {
        eprintln!("{source}");
    }
    check_script(&source, script_limits());
});
