//! Opt-in limits on individual values, including intermediate expression results.
use cuecue::{Context, Error, SizeLimits};

fn export(limits: SizeLimits, source: &str) -> Result<String, Error> {
    let mut ctx = Context::new();
    ctx.set_size_limits(limits);
    let value = ctx.compile_str("limits.cue", source)?;
    ctx.export_json(value)
}

fn rejects(limits: SizeLimits, source: &str, message: &str) {
    let err = export(limits, source).expect_err(source);
    assert!(err.to_string().contains(message), "{source}: {err}");
}

#[test]
fn string_and_bytes_limits_count_bytes() -> Result<(), Error> {
    let limits = SizeLimits {
        max_string_bytes: 4,
        ..SizeLimits::default()
    };
    assert_eq!(
        export(limits, r#"a:"éé", b:'x'*4, c:"ab"+"cd""#)?,
        r#"{"a":"éé","b":"eHh4eA==","c":"abcd"}"#
    );
    for src in [
        r#"a:"éé.""#,
        "a:'12345'",
        r#"a:"ab" + "cde""#,
        "a:'ab' + 'cde'",
        r#"a:"ab" * 3"#,
        "a:3 * 'ab'",
        r#"a:"a\(123)b""#,
        r"a:'a\(123)b'",
        r#"a:len("ab" * 3)"#,
        r#"a:("ab" * 3) == _|_"#,
    ] {
        rejects(limits, src, "string byte limit exceeded");
    }
    Ok(())
}

#[test]
fn list_limits_count_elements_after_filtering() -> Result<(), Error> {
    let limits = SizeLimits {
        max_list_len: 2,
        ..SizeLimits::default()
    };
    assert_eq!(
        export(
            limits,
            "a:[1,2],a:[1,...int],b:[for i in [1,2] for j in [1,2] if i==j {i+j}]"
        )?,
        r#"{"a":[1,2],"b":[2,4]}"#
    );
    for src in [
        "a:[1,2,3]",
        "a:[1, for x in [2,3] {x}]",
        "a:[for x in [1,2] for y in [1,2] {x+y}]",
        "a:len([1,2,3])",
    ] {
        rejects(limits, src, "list length limit exceeded");
    }
    Ok(())
}

#[test]
fn struct_limits_count_distinct_declarations_per_struct() -> Result<(), Error> {
    let limits = SizeLimits {
        max_struct_fields: 1,
        ..SizeLimits::default()
    };
    assert_eq!(
        export(limits, "a: {b:1}, a: {b:int}, if false {c:2}")?,
        r#"{"a":{"b":1}}"#
    );
    for src in [
        "a:1, b:2",
        r#"a:1, ("b"):2"#,
        "x:{a:1} & {b:2}",
        "x:{a:1, b?:int}",
        "x:{a:1, #B:2}",
        "x:{a:1, if true {b:2}}",
    ] {
        rejects(limits, src, "struct field limit exceeded");
    }
    Ok(())
}

#[test]
fn fresh_context_keeps_limits_and_clears_the_stop() -> Result<(), Error> {
    let mut ctx = Context::new();
    ctx.set_size_limits(SizeLimits {
        max_string_bytes: 0,
        max_list_len: 0,
        max_struct_fields: 0,
        ..SizeLimits::default()
    });
    let too_large = ctx.compile_str("a.cue", "[1]")?;
    assert!(ctx.export_json(too_large).is_err());
    let mut fresh = ctx.fresh();
    let empty = fresh.compile_str("b.cue", "[]")?;
    assert_eq!(fresh.export_json(empty)?, "[]");
    let field = fresh.compile_str("c.cue", "a: 1")?;
    let err = fresh.export_json(field).expect_err("field limit");
    assert!(
        err.to_string().contains("struct field limit exceeded"),
        "{err}"
    );
    Ok(())
}
