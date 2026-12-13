//! Evaluate valid inputs and exercise error reporting on invalid inputs.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };
    let mut ctx = cuecue_fuzz::context();
    if let Ok(value) = ctx.compile_str("in.cue", src) {
        let _ = ctx.validate(value, true);
    }
});
