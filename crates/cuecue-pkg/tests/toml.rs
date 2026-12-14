//! `encoding/toml` rejects invalid datetimes the way `cue` does (`& time.Format(layout)`).

#[path = "common/eval.rs"]
mod common;

#[test]
fn invalid_datetimes() {
    for (src, layout) in [
        ("d = 1979-02-30", "\"2006-01-02\""),
        ("t = 25:00:00", "\"15:04:05\""),
        ("l = 1979-05-27T24:00:00", "\"2006-01-02T15:04:05\""),
        (
            "z = 1979-05-27T07:32:00+25:00",
            "\"2006-01-02T15:04:05Z07:00\"",
        ),
    ] {
        let cue = format!("import \"encoding/toml\"\nx: toml.Unmarshal({src:?})\n");
        let err = common::export(&cue).expect_err(src);
        assert!(
            err.contains(&format!("does not satisfy time.Format({layout})")),
            "{src}: {err}"
        );
    }
}
