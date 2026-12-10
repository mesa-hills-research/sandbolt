//! The input picks a sequence of embedding API calls, from `src/api.rs`,
//! made on the script thread. An engine that panics, ignores a stop from
//! another thread, or lets the host hold far more memory than its heap caps
//! fails the input.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sandbolt_fuzz_targets::{alloc, api, failures, thread};

fuzz_target!(|data: &[u8]| {
    failures::begin("api_calls", data);
    let data = data.to_vec();
    thread::run(move || {
        alloc::begin(api::MEMORY_LIMIT);
        api::run(&data);
        alloc::end();
    });
});
