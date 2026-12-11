//! For input that exports, `export(compile(export(x))) == export(x)`: the
//! exported JSON, read back as CUE, exports to itself.
//! No-op until the `export` feature is wired to the `cuecue` facade.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(_src) = std::str::from_utf8(data) else {
        return;
    };
    #[cfg(feature = "export")]
    {
        // let first = export(_src)?; assert_eq!(export(&first), Ok(first));
    }
});
