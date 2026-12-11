//! Evaluation terminates within its step and memory budgets and returns
//! errors instead of panicking (docs/FEATURES.md, fuzzing gate).
//! No-op until the `eval` feature is wired to `cuecue-eval` (see Cargo.toml).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(_src) = std::str::from_utf8(data) else {
        return;
    };
    #[cfg(feature = "eval")]
    {
        // Evaluate `_src` with a small step and memory budget; any result but
        // a panic or a budget overrun is fine.
    }
});
