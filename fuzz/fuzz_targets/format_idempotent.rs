//! For input that parses, `format(format(x)) == format(x)`, and the formatted
//! text parses to the same tree.
//! No-op until the `format` feature is wired to `cuecue-format`.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(_src) = std::str::from_utf8(data) else {
        return;
    };
    #[cfg(feature = "format")]
    {
        // let once = format(_src)?; assert_eq!(format(&once), Ok(once));
    }
});
