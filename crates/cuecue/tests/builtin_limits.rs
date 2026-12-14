//! Builtins must respect a host limit before creating a larger value.
use cuecue::{Context, Error, SizeLimits};

fn export(expr: &str, limits: SizeLimits) -> Result<String, Error> {
    let (pkg, _) = expr.split_once('.').expect("package-qualified call");
    let mut ctx = Context::new();
    ctx.set_size_limits(limits);
    let value = ctx.compile_str("input.cue", &format!("import \"{pkg}\"\na: {expr}"))?;
    ctx.export_json(value)
}

#[track_caller]
fn denied(expr: &str, limits: SizeLimits, reason: &str) {
    let err = export(expr, limits).expect_err("expected a size or argument error");
    assert!(err.to_string().contains(reason), "{expr}: {err}");
}

fn list(max_list_len: usize) -> SizeLimits {
    SizeLimits {
        max_list_len,
        ..SizeLimits::default()
    }
}

fn string(max_string_bytes: usize) -> SizeLimits {
    SizeLimits {
        max_string_bytes,
        ..SizeLimits::default()
    }
}

#[test]
fn list_results_stop_before_the_first_excess_element() -> Result<(), Error> {
    for (expr, len, want) in [
        ("list.Repeat([1,2],2)", 4, "[1,2,1,2]"),
        ("list.Range(0,2,0.5)", 4, "[0,0.5,1.0,1.5]"),
        ("list.Range(5,0,-2)", 3, "[5,3,1]"),
        ("list.Concat([[1,2],[3,4]])", 4, "[1,2,3,4]"),
        ("list.FlattenN([1,[2,[3,4]]],-1)", 4, "[1,2,3,4]"),
        (
            "list.FlattenN([1,[2,[3,4]]],-9223372036854775808)",
            4,
            "[1,2,3,4]",
        ),
        (r#"strings.Runes("é🌳")"#, 2, "[233,127795]"),
        (r#"strings.Fields("a b c")"#, 3, r#"["a","b","c"]"#),
        (r#"strings.Split("é🌳","")"#, 2, r#"["é","🌳"]"#),
        (r#"strings.SplitN("é🌳","",1)"#, 1, r#"["é🌳"]"#),
        (r#"strings.SplitAfter("a,b,",",")"#, 3, r#"["a,","b,",""]"#),
        (r#"strings.SplitAfterN("a,b,",",",2)"#, 2, r#"["a,","b,"]"#),
    ] {
        assert_eq!(
            export(expr, list(len))?,
            format!(r#"{{"a":{want}}}"#),
            "{expr}"
        );
        denied(expr, list(len - 1), "list length limit exceeded");
    }
    for expr in [
        "list.Range(2,2,1)",
        r#"strings.Split("", "")"#,
        r#"strings.SplitN("a,b",",",0)"#,
    ] {
        assert_eq!(export(expr, list(0))?, r#"{"a":[]}"#, "{expr}");
    }
    Ok(())
}

#[test]
fn string_results_count_utf8_bytes() -> Result<(), Error> {
    for (expr, want) in [
        (r#"strings.ToUpper("ȿ")"#, "Ȿ"),
        (r#"strings.ToLower("Ⱥ")"#, "ⱥ"),
        (r#"strings.Repeat("é", 2)"#, "éé"),
        (r#"strings.Join(["a","b","c"], "é")"#, "aébéc"),
        (r#"strings.Replace("é🌳", "", "-", -1)"#, "-é-🌳-"),
        (r#"strings.Replace("é🌳", "", "-", 2)"#, "-é-🌳"),
        (r#"strings.Replace("aba", "a", "🌳", 1)"#, "🌳ba"),
    ] {
        assert_eq!(
            export(expr, string(want.len()))?,
            format!(r#"{{"a":"{want}"}}"#),
            "{expr}"
        );
        denied(expr, string(want.len() - 1), "string byte limit exceeded");
    }
    assert_eq!(
        export(r#"strings.Repeat("", 1000000)"#, string(0))?,
        r#"{"a":""}"#
    );
    Ok(())
}

#[test]
fn invalid_counts_keep_the_builtin_error() {
    for (pkg, arg) in [("strings", r#""a""#), ("list", "[1]")] {
        for (n, reason) in [
            (-1, "negative count"),
            (1_000_001, "count 1000001 exceeds limit of 1000000"),
        ] {
            let limits = SizeLimits {
                max_list_len: 1,
                max_string_bytes: 1,
                ..SizeLimits::default()
            };
            denied(&format!("{pkg}.Repeat({arg},{n})"), limits, reason);
        }
    }
}

#[test]
fn range_checks_cancellation_before_allocating_elements() -> Result<(), Error> {
    use cuecue::{
        Kind,
        builtin::{Imp, Mode, Package},
    };
    let mut registry = cuecue::registry();
    let id = registry.lookup("list", "Range").expect("registered Range");
    let range = registry.func(id).expect("Range implementation").clone();
    // Cancel after dispatch, then inspect Range's own return value. A check
    // in the outer evaluator alone cannot satisfy this assertion.
    registry.register(Package::new("host").dyn_func(
        "Range",
        &range.params,
        Kind::LIST,
        Mode::Concrete,
        std::sync::Arc::new(move |call| {
            Context::in_call(call, |ctx, _| ctx.cancel_token().cancel());
            let result = match &range.imp {
                Imp::Static(f) => f(call),
                Imp::Dyn(f) => f(call),
            };
            let err = result.expect_err("Range must observe cancellation");
            assert_eq!(err.msg, "evaluation cancelled");
            Err(err)
        }),
    ));
    let mut ctx = Context::with_registry(registry);
    let value = ctx.compile_str("input.cue", "import \"host\"\na: host.Range(0, 3, 1)")?;
    let error = ctx
        .export_json(value)
        .expect_err("host requested cancellation");
    assert!(
        error.to_string().contains("evaluation cancelled"),
        "{error}"
    );
    Ok(())
}
