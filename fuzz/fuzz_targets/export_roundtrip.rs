//! Exported JSON must survive a second compile and export.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };
    let mut ctx = cuecue_fuzz::context();
    let Ok(first) = ctx
        .compile_str("in.cue", src)
        .and_then(|v| ctx.export_json(v))
    else {
        return;
    };
    let mut reader = cuecue_fuzz::context();
    let value = reader
        .compile_str("out.json", &first)
        .expect("read exported JSON");
    assert_eq!(reader.export_json(value).expect("export JSON again"), first);
});
