//! Formatted CUE must parse and format to the same bytes.
#![no_main]

use cuecue_format::{FormatOptions, format_source};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };
    let opts = FormatOptions::default();
    if let Ok(first) = format_source(src, &opts) {
        assert_eq!(
            format_source(&first, &opts).expect("parse formatted CUE"),
            first
        );
    }
});
