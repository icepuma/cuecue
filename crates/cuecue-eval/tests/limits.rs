//! Go's evaluator limits at their boundaries, and host budgets that are off unless set.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::fmt::Write as _;

use cuecue_eval::builtin::Registry;
use cuecue_eval::{Limits, Runtime, SourceFile};
use cuecue_syntax::{FileId, parse_file};

fn export_with(src: &str, limits: Option<Limits>) -> Result<String, String> {
    let p = parse_file(src, FileId(0));
    assert!(p.diagnostics.is_empty(), "parse: {:?}", p.diagnostics);
    let mut rt = Runtime::new(Registry::with_core());
    if let Some(l) = limits {
        rt.set_limits(l);
    }
    let id = rt.declare_package("main");
    let files = [SourceFile {
        file: 0,
        ast: &p.ast,
        src,
    }];
    let errs = rt.compile_package(id, "main", &files, &|_| None);
    if let Some(e) = errs.first() {
        return Err(format!("{}: {}", e.path, e.msg));
    }
    let root = rt.root(id);
    rt.export_json(root).map_err(|es| {
        es.iter()
            .map(|e| e.err.msg.clone())
            .collect::<Vec<_>>()
            .join("\n")
    })
}

fn export(src: &str) -> Result<String, String> {
    export_with(src, None)
}

#[test]
fn repeat_count_limit_is_go_max_repeat_count() {
    let s = export("a: \"x\" * 1000000").unwrap();
    assert_eq!(s.len(), r#"{"a":""}"#.len() + 1_000_000);
    let e = export("a: 'x' * 1000001").unwrap_err();
    assert!(
        e.contains("bytes multiplication count 1000001 exceeds limit of 1000000"),
        "{e}"
    );
}

/// `depth` function types nested in parameters, the innermost taking `t`.
fn nested_func_type(depth: usize, t: &str) -> String {
    let mut s = format!("func(x: {t}) -> int");
    for _ in 0..depth {
        s = format!("func(f: {s}) -> int");
    }
    s
}

#[test]
fn function_types_compare_to_go_max_func_type_depth() {
    // Go's maxFuncTypeDepth (8): a mismatch nested deeper is undecided, which admits.
    let src = |d| {
        format!(
            "@experiment(functions)\nx: ({}) & ({}: 1)\n",
            nested_func_type(d, "string"),
            nested_func_type(d, "int")
        )
    };
    let e = export(&src(8)).unwrap_err();
    assert!(e.contains("parameter f of function accepts"), "{e}");
    let e = export(&src(9)).unwrap_err();
    assert!(e.contains("cannot convert value"), "{e}");
}

#[test]
fn witnesses_are_bounded_by_go_max_witnesses() {
    // The refuting witness "k<n>" is candidate 2n+2; Go tries at most 48.
    let src = |n: usize| {
        let a: Vec<_> = (0..=n).map(|i| format!("!=\"k{i}\"")).collect();
        let b = &a[..n];
        format!(
            "@experiment(functions)\nx: (func(v: string & {}) -> int) & (func(v: string & {}) -> int: 1)\n",
            b.join(" & "),
            a.join(" & ")
        )
    };
    let e = export(&src(23)).unwrap_err();
    assert!(e.contains("parameter v of function accepts"), "{e}");
    let e = export(&src(24)).unwrap_err();
    assert!(e.contains("cannot convert value"), "{e}");
}

#[test]
fn budgets_are_off_unless_a_host_sets_them() {
    // Deeper than the former default depth budget (2,000).
    let n = 3000;
    let src = format!("x: {}1{}", "{a: ".repeat(n), "}".repeat(n));
    assert!(export(&src).is_ok());
    let depth = Limits {
        max_depth: 100,
        ..Limits::default()
    };
    let e = export_with(&src, Some(depth)).unwrap_err();
    assert!(e.contains("evaluation depth budget exhausted"), "{e}");
    let steps = Limits {
        max_steps: 100,
        ..Limits::default()
    };
    let e = export_with(&src, Some(steps)).unwrap_err();
    assert!(e.contains("evaluation step budget exhausted"), "{e}");
}

#[test]
fn long_reference_and_let_chains_have_no_limit() {
    // Go follows references and lets as far as they go.
    let n = 3000;
    let mut src = String::new();
    for i in 0..n {
        let _ = writeln!(src, "a{i}: a{}", i + 1);
    }
    let _ = writeln!(src, "a{n}: 1");
    let out = export(&src).unwrap();
    assert_eq!(out.matches(":1").count(), n + 1, "{out}");

    let n = 20_000;
    let mut src = String::new();
    for i in 0..n {
        let _ = writeln!(src, "let l{i} = l{} + 1", i + 1);
    }
    let _ = writeln!(src, "let l{n} = 0\nx: l0");
    assert_eq!(export(&src).unwrap(), format!(r#"{{"x":{n}}}"#));
}
