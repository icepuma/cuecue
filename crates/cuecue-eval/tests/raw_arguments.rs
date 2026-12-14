//! Builtin arguments can contain both pending and evaluated list elements.
use cuecue_eval::{Runtime, SourceFile, builtin::Registry};
use cuecue_syntax::{FileId, parse_file};

#[track_caller]
fn compile(src: &str) -> (Runtime, cuecue_eval::VertexId) {
    let parsed = parse_file(src, FileId(0));
    assert!(parsed.is_ok(), "{src}");
    let mut rt = Runtime::new(Registry::with_core());
    let id = rt.declare_package("main");
    let file = SourceFile {
        file: 0,
        ast: &parsed.ast,
        src,
    };
    let errors = rt.compile_package(id, "main", &[file], &|_| None);
    assert!(errors.is_empty(), "{errors:?}");
    let root = rt.root(id);
    (rt, root)
}

#[track_caller]
fn export(src: &str) -> Result<String, Vec<cuecue_eval::ExportError>> {
    let (mut rt, root) = compile(src);
    rt.export_json(root)
}

#[track_caller]
fn diagnostic(src: &str) -> std::sync::Arc<cuecue_eval::Bottom> {
    let errors = export(src).expect_err("builtin diagnostic");
    assert_eq!(errors.len(), 1, "{src}");
    errors[0].err.clone()
}

#[track_caller]
fn unresolved(src: &str, terms: &str, kind: &str) {
    let err = diagnostic(src);
    assert_eq!(
        err.msg,
        format!("unresolved disjunction {terms} (type {kind})"),
        "{src}"
    );
    assert_eq!(err.pos.len(), 1);
    assert_eq!(
        err.pos[0].offset as usize,
        src.find("a: ").expect("call field") + 3
    );
}

#[test]
fn finalized_disjunctions_contribute_all_alternative_kinds() {
    for func in ["len", "and"] {
        for (input, terms, kind) in [
            ("1|2,2", "1 | 2 | 2", "int"),
            ("1|*2,2", "*2 | 1 | 2", "int"),
            ("1|2.0,2", "1 | 2.0 | 2", "number"),
            (r#"1|"x",2"#, r#"1 | "x" | 2"#, "(int|string)"),
        ] {
            unresolved(&format!("_l: [{input}]\na: {func}(or(_l))"), terms, kind);
        }
    }
}

#[test]
fn inline_disjunction_elements_remain_pending() {
    unresolved("a: len(or([1|2,2]))", "(1|2) | 2", "_");
}

#[test]
fn raw_or_reports_each_declaration_of_top() {
    for (src, offsets) in [
        ("_l: _\na: or(_l)", vec![4]),
        ("_l: _\n_l: _\na: or(_l)", vec![4, 10]),
        ("_l: [_]\na: or(or(_l))", vec![5]),
        ("_l: _\na: or(close(_l))", vec![]),
        ("a: or(close(_))", vec![12]),
    ] {
        let err = diagnostic(src);
        assert_eq!(
            err.msg, "error in call to or: empty list in call to or",
            "{src}"
        );
        assert_eq!(err.children.len(), 1, "{src}");
        let list = &err.children[0];
        assert_eq!(list.msg, "incomplete list: _", "{src}");
        assert_eq!(
            list.pos.iter().map(|p| p.offset).collect::<Vec<_>>(),
            offsets,
            "{src}"
        );
    }
}

#[test]
fn closing_a_selected_scalar_keeps_the_element_position() {
    for src in [
        "_l: [int]\na: close(or(_l))",
        "_l: [int]\na: close(close(or(_l)))",
        "_x: int\n_l: [_x]\na: close(or(_l))",
        "_c: close\n_o: or\n_l: [int]\na: _c(_o(_l))",
    ] {
        let err = diagnostic(src);
        assert_eq!(err.msg, "incomplete value int", "{src}");
        let mut offsets: Vec<_> = err.pos.iter().map(|p| p.offset as usize).collect();
        offsets.sort_unstable();
        assert_eq!(
            offsets,
            [
                src.find("int").expect("element"),
                src.find("a: ").expect("call") + 3
            ],
            "{src}"
        );
    }
}

#[test]
fn close_checks_the_kind_of_a_finalized_conjunction() {
    for src in [
        "_l: [int,string]\na: close(and(_l))",
        "_l: [int,string]\na: close(and(_l)) & {x: 1}",
        "_l: [int,string]\n_c: close\n_a: and\na: _c(_a(_l))",
    ] {
        let err = diagnostic(src);
        assert_eq!(
            err.msg, "cannot use int & string (type _|_) as _ in argument 1 to close",
            "{src}"
        );
        assert!(err.pos.is_empty(), "{src}");
    }
    for (src, expected) in [
        ("_l: [int,string]\na: close(and(_l)) | 3", r#"{"a":3}"#),
        ("_l: [int,1]\na: close(and(_l))", r#"{"a":1}"#),
    ] {
        assert_eq!(export(src).expect("valid alternative"), expected, "{src}");
    }
}

#[test]
fn incomplete_defaults_report_the_selected_expression() {
    for (src, expected) in [
        ("_l: [int]\na: *and(_l) | 2", &[14][..]),
        ("a: *int | 2", &[4]),
        ("a: *(int & >0) | 2", &[5]),
        ("a: 2 | *int", &[8]),
        ("a: *and([int]) | 2", &[4, 9]),
        ("a: *int | int", &[3, 4]),
    ] {
        let (mut rt, root) = compile(src);
        for errors in [
            rt.validate(root, true),
            export(src).expect_err("incomplete default"),
        ] {
            assert_eq!(errors.len(), 1, "{src}");
            let mut offsets: Vec<_> = errors[0].err.pos.iter().map(|p| p.offset).collect();
            offsets.sort_unstable();
            assert_eq!(offsets, expected, "{src}");
        }
    }
}

#[test]
fn closing_a_computed_disjunction_preserves_each_alternative() {
    for (src, expected) in [
        ("close(or([1,2])) & 2", "2"),
        ("{close(or([1,2]))} & 1", "1"),
        ("{if true {close(or([1,2]))}} & 2", "2"),
        ("{for i in [1] {close(or([i,2]))}} & 1", "1"),
        ("close(or([{a:1},{b:2}])) & {b:2}", r#"{"b":2}"#),
        ("close(or([[1],[2]])) & [2]", "[2]"),
    ] {
        let (mut rt, root) = compile(src);
        rt.set_limits(cuecue_eval::Limits {
            max_vertices: 1024,
            ..Default::default()
        });
        assert_eq!(
            rt.export_json(root).expect("selected alternative"),
            expected,
            "{src}"
        );
        assert_eq!(rt.stop_reason(), None);
    }
    let err = diagnostic("close(or([{a:1},{b:2}])) & {c:2}");
    assert_eq!(err.msg, "field not allowed");
}
