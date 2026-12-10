//! The input picks a program from the grammar in `src/ast.rs`. An input of
//! odd length runs with catchable out-of-memory errors, and its program
//! starts with a `// catchable-oom` line to say so. With
//! `SANDBOLT_FUZZ_EXPORT=DIR` each input's program is written to `DIR`
//! instead of run, and with `SANDBOLT_FUZZ_VERBOSE` set it goes to stderr
//! before it runs.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sandbolt_fuzz_targets::{
    ast, catchable_out_of_memory, check_script, export, failures, script_limits, verbose,
};

fuzz_target!(|data: &[u8]| {
    failures::begin("js_ast", data);
    let catchable = catchable_out_of_memory(data);
    let mut source = String::new();
    if catchable {
        source.push_str("// catchable-oom\n");
    }
    source.push_str(&ast::program(data));
    if export(data, &source) {
        return;
    }
    if verbose() {
        eprintln!("{source}");
    }
    check_script(&source, script_limits(catchable));
});
