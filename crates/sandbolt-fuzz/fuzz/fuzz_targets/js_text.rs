//! The input is the source text of a script, read as UTF-8 with invalid
//! bytes replaced. Run it with the token dictionary in `dict/js.dict`. An
//! input of odd length runs with catchable out-of-memory errors, as
//! `sandbolt-run --catchable-oom` does.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sandbolt_fuzz_targets::{catchable_out_of_memory, check_script, failures, script_limits};

fuzz_target!(|data: &[u8]| {
    failures::begin("js_text", data);
    let source = String::from_utf8_lossy(data);
    check_script(&source, script_limits(catchable_out_of_memory(data)));
});
