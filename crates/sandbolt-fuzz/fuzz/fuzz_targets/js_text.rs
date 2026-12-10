//! The input is the source text of a script, read as UTF-8 with invalid
//! bytes replaced. Run it with the token dictionary in `dict/js.dict`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sandbolt_fuzz_targets::{check_script, script_limits};

fuzz_target!(|data: &[u8]| {
    let source = String::from_utf8_lossy(data);
    check_script(&source, script_limits());
});
