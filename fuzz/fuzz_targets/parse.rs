//! The parser never panics, and every diagnostic points inside the input.
#![no_main]

use cuecue_syntax::{FileId, parse_file};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };
    let result = parse_file(src, FileId(0));
    for d in &result.diagnostics {
        assert!(
            d.span.start <= d.span.end && d.span.end as usize <= src.len(),
            "diagnostic span {:?} outside 0..{}: {}",
            d.span,
            src.len(),
            d.message
        );
    }
});
