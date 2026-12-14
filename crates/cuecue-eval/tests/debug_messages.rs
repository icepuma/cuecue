//! Check errorBuiltin messages and input positions against CUE v0.18.
#![allow(clippy::unwrap_used)]

use cuecue_eval::builtin::Registry;
use cuecue_eval::{Runtime, SourceFile};
use cuecue_syntax::{FileId, parse_file};

fn compile(src: &str) -> (Runtime, cuecue_eval::VertexId) {
    let parsed = parse_file(src, FileId(0));
    assert!(parsed.diagnostics.is_empty(), "{src}");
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
fn message(src: &str, want: &str, input: Option<&str>) {
    let (mut rt, root) = compile(src);
    let errors = rt.export_json(root).unwrap_err();
    assert_eq!(errors.len(), 1, "{src}");
    let err = &errors[0].err;
    assert_eq!(err.msg, want, "{src}");
    let positions: Vec<_> = err.pos.iter().map(|pos| pos.offset as usize).collect();
    let mut expected = vec![src.find("error(").unwrap()];
    if let Some(arg) = input {
        expected.push(src.find(arg).unwrap());
    }
    assert_eq!(positions, expected, "{src}");
}

#[test]
fn error_keeps_disjunctions_and_their_source() {
    for (arg, want) in [
        ("*1|2", "*1 | 2"),
        ("*int|string", "*int | string"),
        ("*[1]|[2]", "*[1] | [2]"),
        ("*{a:1}|{a:2}", "*{a:1} | {a:2}"),
        ("*null|bool", "*null | bool"),
    ] {
        message(&format!(r#"a: error("\({arg})")"#), want, Some(arg));
        message(&format!("_x: {arg}\na: error(\"\\(_x)\")"), want, Some(arg));
    }
    message(r#"a: error("\((*1|2)+1)")"#, "2", None);
}

#[test]
fn error_uses_the_source_of_the_returned_node() {
    for name in ["len", "close", "error", "or", "and", "div", "matchN"] {
        message(&format!(r#"a: error("\({name})")"#), name, None);
    }
    message(r#"a: error("\(close(close(int)))")"#, "int", Some("int"));
}

#[test]
fn close_shares_composites_in_messages() {
    for arg in ["{a:1}", "{}", "[]", "[1,...int]"] {
        message(
            &format!(r#"a: error("\(close({arg}))")"#),
            "value at path '_'",
            Some(arg),
        );
        message(
            &format!("x: {arg}\na: error(\"\\(close(x))\")"),
            if matches!(arg, "{}" | "[]") {
                "value at path 'x'"
            } else {
                "~(x)"
            },
            Some(arg),
        );
    }
    message(
        r#"a: error("\(close(*{a:1}|{a:2}))")"#,
        "*value at path '_' | value at path '_'",
        None,
    );
    message(r#"a: error("\(close(*1 | 2))")"#, "*1 | 2", None);
}

#[test]
fn debug_verbs_use_the_node_type_and_its_compact_text() {
    message(
        r#"a: error("%[1]T %[1]q %[1]x \({n:1})")"#,
        r#"adt.Formatter "{n:1}" 7b6e3a317d %!v(MISSING)"#,
        Some("{n:1}"),
    );
}

#[test]
fn nested_bytes_keep_invalid_octets() {
    message(
        r#"a: error("\(['\x01\x80\xfe😀'])")"#,
        r"['\x01\x80\xfe😀']",
        Some("["),
    );
}

#[test]
fn literal_byte_labels_are_static_fields() {
    let (mut rt, root) = compile(r#"a: {'a': 'b', 'x-y':3}, b: a.a, c: a["x-y"]"#);
    assert_eq!(
        rt.export_json(root).unwrap(),
        r#"{"a":{"a":"Yg==","x-y":3},"b":"Yg==","c":3}"#
    );
    let (mut rt, root) = compile(r"('a'): 1");
    let errors = rt.export_json(root).unwrap_err();
    assert_eq!(errors[0].err.msg, "invalid index 'a' (invalid type bytes)");
}

#[test]
fn malformed_byte_labels_keep_distinct_identities_across_arenas() {
    let (mut rt, root) =
        compile(r#"'\xff':1, '\xfe':2, "�":3, '\xe2\x82':4, "��":5, '\xff':int, 'a':6, "a":int"#);
    let want = r#"{"�":1,"�":2,"�":3,"��":4,"��":5,"a":6}"#;
    assert_eq!(rt.export_json(root).unwrap(), want);
    let mut dst = Runtime::new(Registry::with_core());
    let imported = dst.import_values(&rt, &[root], 0);
    assert_eq!(dst.export_json(imported.roots[0]).unwrap(), want);
    let (mut rt, root) = compile(r"'\xff':1, '\xff':2");
    let errors = rt.export_json(root).unwrap_err();
    assert_eq!(errors[0].err.msg, "conflicting values 2 and 1");
}

#[test]
fn literal_labels_and_quoted_selectors_use_nfc() {
    for (src, want) in [
        (
            r#"c: {"e\u0301":1, "é":int}, d:c."e\u0301""#,
            r#"{"c":{"é":1},"d":1}"#,
        ),
        (r"'é':1, 'e\u0301':int", r#"{"é":1}"#),
        (r#""\u1100\u1161\u11a8":1,"각":int"#, r#"{"각":1}"#),
        (r"'e\u0301\xffe\u0301':1,'é\xffé':int", r#"{"é�é":1}"#),
        (r#"("e\u0301"):1, "é":2"#, "{\"e\u{301}\":1,\"é\":2}"),
    ] {
        let (mut rt, root) = compile(src);
        assert_eq!(rt.export_json(root).unwrap(), want, "{src}");
    }
}

#[test]
fn stream_safe_labels_separate_long_combining_sequences() {
    let source = format!("\"q{}\":1", "\u{301}".repeat(31));
    let want = format!("{{\"q{}\u{34f}\u{301}\":1}}", "\u{301}".repeat(30));
    let (mut rt, root) = compile(&source);
    assert_eq!(rt.export_json(root).unwrap(), want);
}

#[test]
fn inline_selections_keep_the_selected_values_position() {
    for (expr, value) in [
        ("{a:int}.a", "int"),
        ("[int][0]", "int"),
        ("{a:null}.a", "null"),
        ("close({a:int}).a", "int"),
        ("close({a:_}).a", "_"),
        ("{a:_}.a", "_"),
        ("[_][0]", "_"),
    ] {
        message(&format!(r#"a: error("\({expr})")"#), value, Some(value));
    }
}

#[test]
fn error_keeps_and_or_terms_without_forcing_list_elements() {
    for (arg, want) in [
        ("and([])", "_"),
        ("and([int,>1])", "int & >1"),
        ("and([<=10,>1])", "<=10 & >1"),
        ("and([int8])", "int8"),
        ("and([int8|false,uint])", "(int8|false) & uint"),
        ("and([1/0])", "(1 / 0)"),
        ("and([for i in [1,2] {i+1}])", "{(i + 1)} & {(i + 1)}"),
        ("or([for i in [1,2] {i+1}])", "{(i + 1)} | {(i + 1)}"),
        ("and([int,int])", "int & int"),
        ("and([int,string])", "int & string"),
        ("and([1+2,1&1])", "(1 + 2) & (1 & 1)"),
        ("and([{a:1},{b:2}])", "{a:1} & {b:2}"),
        ("and([1|2,2|3])", "(1|2) & (2|3)"),
        ("or([1|2,2|3])", "(1|2) | (2|3)"),
        ("or([1+2,3*4])", "(1 + 2) | (3 * 4)"),
        ("or([int])", ""),
    ] {
        message(&format!(r#"a: error("\({arg})")"#), want, None);
    }
    message(
        r#"a: error("%[1]T %[1]q \(or([1]))")"#,
        r#"string "" %!v(MISSING)"#,
        None,
    );
    message(
        r#"a: error("%[1]T %[1]q \(and([1]))")"#,
        r#"adt.Formatter "1" %!v(MISSING)"#,
        None,
    );
}

#[test]
fn error_prints_live_terms_and_resolves_builtin_aliases() {
    for src in [
        "l:[1+2,3*4]\na:error(\"\\(and(l))\")",
        "a:error(\"\\(and(l))\")\nl:[1+2,3*4]",
    ] {
        message(src, "3 & 12", None);
    }
    message("_f: and\na:error(\"\\(_f([1,2]))\")", "1 & 2", None);
    message("_f: or\na:error(\"\\(_f([1]))\")", "", None);
}

#[test]
fn closing_scalar_constraints_keeps_the_value_and_its_position() {
    for (arg, want, source) in [
        ("int8", "int8", None),
        ("int & >0", ">0 & int", None),
        ("int8 & >=0", ">=0 & <=127 & int", None),
        (">0 & <10", ">0 & <10", None),
        (">0 & >=1", ">=1", Some(">=1")),
        ("number & >0", ">0", Some(">0")),
    ] {
        message(&format!(r#"a: error("\(close({arg}))")"#), want, source);
        message(
            &format!(r#"a: error("\(close(close({arg})))")"#),
            want,
            source,
        );
        message(
            &format!("_x: {arg}\na: error(\"\\(close(_x))\")"),
            want,
            source,
        );
    }
    message(
        r#"a: error("%12.6[1]v|%+[1]q|%04.2[1]x \(close(int & >0))")"#,
        r#"      >0 & i|">0 & int"|3e30 %!v(MISSING)"#,
        None,
    );
}

#[test]
fn pending_numeric_expressions_keep_each_minus_sign() {
    let source = r#"a: error("\([0,-0,-0.0,-0e2,-0x0,-(-1),-(-1.50),-0x11,-1.50])")"#;
    message(
        source,
        "[0,-0,-0.0,-0E+2,-0,--1,--1.50,-17,-1.50]",
        Some("["),
    );
    message(
        r#"a: error("\(and([-0.0,string]))")"#,
        "-0.0 & string",
        None,
    );
    message(r#"a: error("\(-0.0)")"#, "0.0", None);
}

#[test]
fn closing_nested_calls_keeps_their_live_terms() {
    for (arg, want) in [
        ("and([])", "_"),
        ("and([1])", "1"),
        ("and([1,2])", "1 & 2"),
        ("and([int,>0])", "int & >0"),
        ("and([{a:1},{b:2}])", "{a:1} & {b:2}"),
        ("or([1,2])", "_|_(cycle error) | _|_(cycle error)"),
        ("or([1,1])", "_|_(cycle error) | _|_(cycle error)"),
    ] {
        message(&format!(r#"a: error("\(close({arg}))")"#), want, None);
    }
    message(
        r#"a: error("\(close(or([1])))")"#,
        "close(or([1]))",
        Some("close("),
    );
    message(
        "_f: and\n_c: close\na: error(\"\\(_c(_f([1,2])))\")",
        "1 & 2",
        None,
    );
    for source in [
        "l:[{a:1},{b:2}]\na: error(\"\\(close(or(l)))\")",
        "a: error(\"\\(close(or(l)))\")\nl:[{a:1},{b:2}]",
    ] {
        message(source, "~(l.0) | ~(l.1)", None);
    }
    message(r#"a: error("\(close({x:int}.x))")"#, "int", Some("int"));
}

#[test]
fn close_distinguishes_a_raw_conjunction_from_a_struct() {
    for (src, want) in [
        ("a:close(and([{}])), a:{x:1}", r#"{"a":{"x":1}}"#),
        ("a:close(or([1])) | 2", r#"{"a":2}"#),
        ("l:[1]\na:close(or(l))", r#"{"l":[1],"a":1}"#),
    ] {
        let (mut rt, root) = compile(src);
        assert_eq!(rt.export_json(root).unwrap(), want, "{src}");
    }
    let (mut rt, root) = compile("a:close(or([1]))");
    let errors = rt.export_json(root).unwrap_err();
    assert_eq!(
        errors[0].err.msg,
        "argument 0 to function close is incomplete"
    );
    assert_eq!(errors[0].err.pos, []);
    let (mut rt, root) = compile("_a:and([{}])\na:close(_a), a:{x:1}");
    assert_eq!(
        rt.export_json(root).unwrap_err()[0].err.msg,
        "field not allowed"
    );
}

#[test]
fn missing_builtin_arguments_keep_the_callee_and_argument_index() {
    for (src, want, reference) in [
        ("_c:close\n_o:or\na:close(_c(_o([1])))", "_c(main)", "_c("),
        ("_m:{c:close}\na:_m.c(or([1]))", "_m(main).c", "_m.c("),
        ("_l:len\na:_l(or([\"a\"]))", "_l(main)", "_l("),
    ] {
        let (mut rt, root) = compile(src);
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].err.msg,
            format!("argument 0 to function {want} is incomplete")
        );
        assert_eq!(errors[0].err.pos.len(), 1);
        assert_eq!(
            errors[0].err.pos[0].offset as usize,
            src.find(reference).unwrap()
        );
    }
    let (mut rt, root) = compile("a:div(or([1]),or([2]))");
    let errors = rt.export_json(root).unwrap_err();
    assert_eq!(errors.len(), 1);
    let first = &errors[0].err;
    assert_eq!(first.msg, "argument 0 to function div is incomplete");
    assert_eq!(first.pos, []);
    assert_eq!(first.children.len(), 1);
    assert_eq!(
        first.children[0].msg,
        "argument 1 to function div is incomplete"
    );
    assert_eq!(first.children[0].pos, []);
    message(
        "_c:close\na:error(\"\\(_c(close(_c(int))))\")",
        "int",
        Some("int"),
    );
}

#[test]
fn raw_builtin_terms_keep_pending_elements_until_use() {
    for (src, expected, positions) in [
        ("a:error(or([42]))", "", vec![2]),
        ("a:and(and([]))", "incomplete list: _", vec![]),
        ("a:error(and([1,2]))", "", vec![2]),
        (
            "a:or(or([[1]]))",
            "cannot use [1] (type _) as type list",
            vec![2, 9],
        ),
        (
            "a:or(1)",
            "cannot use 1 (type int) as list in argument 1 to or",
            vec![5],
        ),
        ("a:and(and([1,2]))", "incomplete list: 1 & 2", vec![]),
        (
            "a:len(and([1,2]))",
            "error in call to len: incomplete argument 1 & 2 (type _)",
            vec![2],
        ),
        (
            "a:div(and([1,2]),2)",
            "incomplete number in argument to div builtin: 1 & 2",
            vec![],
        ),
        (
            "a:len(or([1+2,3*4]))",
            "unresolved disjunction (1 + 2) | (3 * 4) (type _)",
            vec![2],
        ),
        (
            "l:[1,2]\na:len(or(l))",
            "unresolved disjunction 1 | 2 (type int)",
            vec![10],
        ),
    ] {
        let (mut rt, root) = compile(src);
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1, "{src}");
        let err = &errors[0].err;
        assert_eq!(err.msg, expected, "{src}");
        assert_eq!(
            err.pos.iter().map(|pos| pos.offset).collect::<Vec<_>>(),
            positions,
            "{src}"
        );
    }
    let (mut rt, root) = compile("a:or(or([1,2]))");
    let errors = rt.export_json(root).unwrap_err();
    assert_eq!(errors.len(), 1);
    let err = &errors[0].err;
    assert_eq!(err.msg, "error in call to or: empty list in call to or");
    assert_eq!(err.children.len(), 1);
    let list = &err.children[0];
    assert_eq!(list.msg, "incomplete list: 1 | 2");
    assert_eq!(list.children.len(), 1);
    assert_eq!(
        list.children[0].msg,
        "unresolved disjunction 1 | 2 (type _)"
    );
}

#[test]
fn selected_comprehensions_keep_reserved_fields_in_messages() {
    for (body, text) in [
        ("{if true {a:1}}", "{a*:}"),
        ("{if false {a:1}}", "{a*:}"),
        ("{for i in [1,2] {a:i}}", "{a*:}"),
        ("{a:1,if true {a:1}}", "{a:1}"),
        ("{if true {a:1}, b:2+3}", "{a*:,b:(2 + 3)}"),
        ("{if true {if true {a:1}}}", "{a*:}"),
        ("{if true {{a:1}}}", "{a*:}"),
        ("{if true {b:2,{a:1}}}", "{b*:,a*:}"),
        ("{if true {a?:int,b!:int}}", "{a*:,b*:}"),
        (r#"{if true {("a"):1}}"#, "_"),
    ] {
        for arg in [format!("{{x:{body}}}.x"), format!("[{body}][0]")] {
            message(&format!(r#"a: error("\({arg})")"#), text, Some(body));
        }
    }
    message(r#"a: error("\({x:{if true {42}}}.x)")"#, "42", None);
    message(r#"a: error("\({x:{if true {a:1}}}.x.a)")"#, "1", None);
    message(r#"a: error("\({if false {a:1}})")"#, "{a-:_}", Some("{if"));
    message(
        "x:{if true {a:1}}\na:error(\"\\(x)\")",
        "{a:1}",
        Some("{if"),
    );
}

#[test]
fn conjunction_checks_the_known_element_kinds_before_scheduling_terms() {
    for values in ["int,string", "int,float", "1, \"x\"", "string,bytes"] {
        let src = format!("_l: [{values}]\na: and(_l) & 1");
        let (mut rt, root) = compile(&src);
        assert_eq!(rt.export_json(root).unwrap(), r#"{"a":1}"#, "{src}");
    }
    for (src, want) in [
        ("_l: [int,string]\na: and(_l)", "incomplete value _"),
        ("_l: [int,string]\na: and(_l) | 2", "incomplete value _ | 2"),
        ("_l: [int]\na: and(_l)", "incomplete value int"),
        ("_l: [int|string,int]\na: and(_l)", "incomplete value int"),
        (
            "_l: [int, >0]\na: and(_l) & \"x\"",
            "conflicting values \"x\" and int & >0 (mismatched types string and int)",
        ),
        ("_l: [1,2]\na: and(_l)", "conflicting values 2 and 1"),
        (
            "a: and([int,string]) & 1",
            "conflicting values 1 and string (mismatched types int and string)",
        ),
    ] {
        let (mut rt, root) = compile(src);
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors[0].err.msg, want, "{src}");
        if want.starts_with("incomplete") {
            assert_eq!(errors[0].err.pos.len(), 1, "{src}");
            assert_eq!(
                errors[0].err.pos[0].offset as usize,
                src.find("and").unwrap()
            );
        }
    }
}

#[test]
fn disjunction_checks_the_element_kinds_before_expanding_alternatives() {
    for (items, call) in [
        ("1,2", "or(_l)"),
        ("1,2", "close(or(_l))"),
        ("1,2", "close(close(or(_l)))"),
        ("1|2", "close(or(_l))"),
        ("1|2", "close(_l[0])"),
        ("1|2", "close(1|2)"),
    ] {
        let src = format!("_l: [{items}]\na: {call} & {{x: 1}}");
        let (mut rt, root) = compile(&src);
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].err.msg,
            "conflicting values {x:1} and 1 | 2 (mismatched types struct and int)",
            "{src}"
        );
        assert_eq!(errors[0].err.pos.len(), 1);
        assert_eq!(errors[0].err.pos[0].offset as usize, src.find('{').unwrap());
    }
}

#[test]
fn bottom_checks_read_raw_conjunctions_before_unification() {
    for (fields, expr, expected) in [
        ("_l:[int,1]", "and(_l) == _|_", true),
        ("_l:[int,1]", "close(and(_l)) == _|_", true),
        ("_l:[[1]]", "and(or(_l)) == _|_", true),
        ("_l:[1]", "_|_ != and(_l)", false),
        ("_l:[1,2]", "and(_l) == _|_", true),
        ("_l:[1]\n_f:and", "_|_ == _f(_l)", true),
        ("_l:[1]\n_a:and(_l)", "_a == _|_", false),
        ("", "or([int]) == _|_", false),
        ("_l:[int]", "or(_l) == _|_", true),
    ] {
        let src = format!("{fields}\na: {expr}");
        let (mut rt, root) = compile(&src);
        assert_eq!(
            rt.export_json(root).unwrap(),
            format!(r#"{{"a":{expected}}}"#),
            "{src}"
        );
    }
    for expr in ["and([1])", "and([])", "close(and([1]))", "close(_)"] {
        let src = format!("a: {expr} == _|_");
        let (mut rt, root) = compile(&src);
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1, "{src}");
        assert_eq!(errors[0].err.msg, "cycle error", "{src}");
        assert_eq!(errors[0].err.pos, [], "{src}");
    }
}

#[test]
fn raw_bottom_check_cycles_remain_alternatives() {
    for (src, expected) in [
        (
            "a: (and([1]) == _|_) | 1",
            "incomplete value _|_(cycle error) | 1",
        ),
        (
            "a: {b: close(_) != _|_} | 1",
            "incomplete value {b:_|_(cycle error)} | 1",
        ),
        ("a: (and([1]) == _|_) | _|_", "cycle error"),
        (
            "a: (a+1) | 3",
            "ambiguous default elimination by referencing a",
        ),
    ] {
        let (mut rt, root) = compile(src);
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1, "{src}");
        assert_eq!(errors[0].err.msg, expected, "{src}");
        assert_eq!(errors[0].err.children, [], "{src}");
    }
    for src in ["a: (and([1]) == _|_) | *3", "a: (1&2) | 3"] {
        let (mut rt, root) = compile(src);
        assert_eq!(rt.export_json(root).unwrap(), r#"{"a":3}"#, "{src}");
    }
}

#[test]
fn export_places_a_selected_cycle_at_the_disjunction() {
    for (src, path) in [
        ("a: *(and([1]) == _|_) | 1", "a"),
        ("a:b: *(close(_) == _|_) | 1", "a.b"),
        ("a: [*(and([1]) == _|_)|1]", "a.0"),
        ("_x: *(and([1]) == _|_) | 1\na: _x", "_x"),
    ] {
        let (mut rt, root) = compile(src);
        // Go vet -c accepts the selected default, export reports the cycle.
        assert_eq!(rt.validate(root, true).len(), 0, "{src}");
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1, "{src}");
        let err = &errors[0].err;
        assert_eq!(err.msg, "cycle error", "{src}");
        assert_eq!(rt.path_string(err.path.as_deref().unwrap()), path, "{src}");
    }
}

#[test]
fn inline_error_arguments_keep_the_type_and_conjunct_positions() {
    for (expr, label, positions) in [
        ("_ & int", "int", &[0, 4][..]),
        ("((string)) & _", "string", &[0, 2]),
        ("_ & (null)", "null", &[0, 5]),
        ("_ & _", "_", &[0]),
        ("_ & int8", "int8", &[0]),
        ("_ & 1", "1", &[]),
        ("1 & 2", "(1 & 2)", &[0]),
    ] {
        let src = format!(r#"a:error("\({expr})")"#);
        let (mut rt, root) = compile(&src);
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1, "{src}");
        let err = &errors[0].err;
        assert_eq!(err.msg, label, "{src}");
        let mut offsets: Vec<_> = err.pos.iter().map(|pos| pos.offset as usize).collect();
        offsets.sort_unstable();
        let start = src.find(expr).unwrap();
        let mut expected = vec![src.find("error(").unwrap()];
        expected.extend(positions.iter().map(|n| start + n));
        assert_eq!(offsets, expected, "{src}");
    }
}

#[test]
fn diagnostic_reads_keep_the_original_vertex_and_source() {
    for (decl, arg, want, pos) in [
        ("a: len", "a & _", "len", "a & _"),
        (
            "_a: {}.n",
            "close(_a)",
            "_|_(_a: undefined field: n)",
            "{}.n",
        ),
        ("a: [1]", "close(close(a))", "~(a)", "[1]"),
        ("a: {}", "close(close(a))", "value at path 'a'", "{}"),
        ("_a: {if bool {x:1}}", "_a", "{x-:_}", "{if bool"),
        ("_a: {if bool {x:1}}", "[_a][0]", "{x-:_}", "{if bool"),
        (
            "a: {if false {x:1}}",
            "close(a)",
            "value at path 'a'",
            "{if false",
        ),
    ] {
        let src = format!("out: error(\"\\({arg})\")\n{decl}");
        message(&src, want, Some(pos));
    }
}

#[test]
fn shared_inline_error_arguments_keep_the_reference() {
    for (value, want) in [
        ("{x:1}", "~(i)"),
        ("[1]", "~(i)"),
        ("[]", "value at path 'i'"),
        ("{}", "value at path 'i'"),
    ] {
        let src = format!(
            r#"i:{value}
j:i
a:error("\(j & _)")"#
        );
        message(&src, want, Some("j & _"));
    }
}

fn formatter_node(message: &str, kind: &str, runtime: usize) -> usize {
    let node = message
        .strip_prefix(&format!("adt.Formatter{{X:(*adt.{kind})(0x"))
        .and_then(|s| s.strip_suffix(&format!("), R:(*runtime.Runtime)({runtime:#x})}}")));
    assert!(node.is_some(), "expected {kind} in {message}");
    usize::from_str_radix(node.unwrap(), 16).unwrap()
}

#[test]
fn formatter_directives_use_the_same_live_references() {
    let (mut rt, root) =
        compile(r#"a: error("%#[1]v|%#[1]v|%[1]d|%[1]p|%[1]w|%[1]T|%[1]q|%+[1]v \({n:1})")"#);
    let runtime = std::ptr::from_ref(rt.engine()).addr();
    let errors = rt.export_json(root).unwrap_err();
    let msg = &errors[0].err.msg;
    let parts: Vec<_> = msg.split('|').collect();
    let node = formatter_node(parts[0], "Vertex", runtime);
    assert_ne!(node, 0);
    assert_eq!(parts[1], parts[0]);
    assert_eq!(parts[2], format!("{{{node} {runtime}}}"));
    for (part, verb) in [(parts[3], 'p'), (parts[4], 'w')] {
        assert_eq!(
            part,
            format!("%!{verb}(adt.Formatter={{{node:#x} {runtime:#x}}})")
        );
    }
    assert_eq!(
        parts[5..],
        ["adt.Formatter", r#""{n:1}""#, "{n:1} %!v(MISSING)"]
    );
}

#[test]
fn formatter_copies_vertices_and_preserves_shared_checks() {
    for (definition, term, kind, before, after) in [
        ("int", "_a", "Vertex", false, false),
        (">=2", "_a & _", "Vertex", false, false),
        ("int8", "int8", "Conjunction", true, true),
        ("int8", "close(close(_a))", "Conjunction", true, false),
        ("int|string", "close(_a)", "Disjunction", false, false),
        (">=2", "close(close(_a))", "BoundValue", true, true),
        ("int", "close(_a)", "BasicType", true, false),
    ] {
        let out = format!(r#"out:error("%#[1]v|%#[2]v|\({term})\({term})")"#);
        for (src, same) in [
            (format!("_a: {definition}\n{out}"), before),
            (format!("{out}\n_a: {definition}"), after),
        ] {
            let (mut rt, root) = compile(&src);
            let runtime = std::ptr::from_ref(rt.engine()).addr();
            let errors = rt.export_json(root).unwrap_err();
            let mut parts = errors[0].err.msg.split('|');
            let first = formatter_node(parts.next().unwrap(), kind, runtime);
            let second = formatter_node(parts.next().unwrap(), kind, runtime);
            assert_eq!(first == second, same, "{src}");
        }
    }
}

#[test]
fn typed_nodes_follow_the_destination_arena() {
    for (arg, kind) in [
        ("int", "BasicType"),
        ("null", "Null"),
        ("_", "Top"),
        (">=2", "BoundValue"),
        ("len", "Builtin"),
        ("1/0", "BinaryExpr"),
        ("int8", "Conjunction"),
        ("close(_)", "Top"),
        ("close(_ & _)", "BasicType"),
        ("close(int8)", "Conjunction"),
        ("close(int & >0)", "Conjunction"),
        ("close(close(int & >0))", "Conjunction"),
        ("close(number & >0)", "BoundValue"),
        ("close(matchN(1,[int]) & _)", "BuiltinValidator"),
        ("and([])", "Top"),
        ("and([int])", "Conjunction"),
        ("or([1,2])", "Disjunction"),
        ("close(*1 | 2)", "Disjunction"),
        ("matchN(1,[int])", "BuiltinValidator"),
        ("*1|2", "Vertex"),
    ] {
        let (mut rt, root) = compile(&format!(r#"a: error("%#[1]v|%#[2]v|\({arg})\([1])")"#));
        rt.finalize(root);
        let mut dst = Runtime::new(Registry::with_core());
        let local = dst.import_values(&rt, &[root], 0).roots[0];
        for (engine, value) in [(&mut rt, root), (&mut dst, local)] {
            let runtime = std::ptr::from_ref(engine.engine()).addr();
            let errors = engine.export_json(value).unwrap_err();
            let parts: Vec<_> = errors[0].err.msg.split('|').collect();
            let node = formatter_node(parts[0], kind, runtime);
            let list = formatter_node(parts[1], "Vertex", runtime);
            assert_ne!(node, list, "{arg}");
            assert_eq!(parts[2], "%!v(MISSING)%!v(MISSING)");
        }
    }
    message(r#"a: error("%#[1]v|\(1)")"#, r#""1"|%!v(MISSING)"#, None);
}

#[test]
fn closed_scalar_formats_the_original_value_for_each_index() {
    for (arg, kind, expected) in [
        ("int8", "Conjunction", "int8"),
        ("_", "BasicType", "_"),
        ("null", "Null", "null"),
        ("int", "BasicType", "int"),
        (">1", "BoundValue", ">1"),
        ("matchN(1,[1])", "BuiltinValidator", "matchN(1, [1])"),
    ] {
        let src = format!(
            r#"_x: {arg}
a: error("%#[1]v|%#[2]v|%[1]f|%[2]s|%[3]?|\(close(_x))\(close(_x))")"#
        );
        let (mut rt, root) = compile(&src);
        let runtime = std::ptr::from_ref(rt.engine()).addr();
        let errors = rt.export_json(root).unwrap_err();
        let msg = &errors[0].err.msg;
        let parts: Vec<_> = msg.split('|').collect();
        let node = formatter_node(parts[0], kind, runtime);
        assert_ne!(node, 0);
        assert_eq!(parts[0], parts[1], "{arg}");
        assert!(
            parts[2].starts_with(&format!("{{%!f(*adt.{kind}=")),
            "{msg}"
        );
        assert!(parts[2].contains(" %!f(*runtime.Runtime="), "{msg}");
        assert_eq!(parts[3], expected, "{msg}");
        assert_eq!(
            parts[4..],
            ["%!?(BADINDEX)", "%!v(MISSING)%!v(MISSING)"],
            "{msg}"
        );
    }
}

#[test]
fn incomplete_inline_values_keep_their_evaluated_errors() {
    for (arg, want) in [
        ("[if bool {1}]", "_|_(incomplete bool: bool)"),
        ("{if bool {x: 2}}", "_|_(incomplete bool: bool)"),
        (
            "[for i in _ {i}]",
            "_|_(cannot range over _ (incomplete type _))",
        ),
        ("({a:1}.b)&_", "_|_(undefined field: b)"),
        (
            "([1][int])&_",
            "_|_(invalid non-ground value int (must be concrete int))",
        ),
        (
            "({a:1}.b)|_|_",
            "_|_(2 errors in empty disjunction: (and 2 more errors))",
        ),
        ("([1][2])&_", "([1][2] & _)"),
        ("1/0 & _", "((1 / 0) & _)"),
    ] {
        message(&format!(r#"a:error("\({arg})")"#), want, Some(arg));
    }
    message(r#"a:error("\({a:1}.b)")"#, "{a:1}.b", Some("{a:1}.b"));
}

#[test]
fn invalid_pointer_verbs_expand_available_fields_at_depth_zero() {
    for (arg, kind, expected) in [
        ("int", "BasicType", "@ 4"),
        ("number", "BasicType", "@ 12"),
        ("string", "BasicType", "@ 16"),
        ("null", "Null", "@"),
        ("_", "Top", "@"),
        ("and([])", "Top", "<nil>"),
        (">=2", "BoundValue", "@ 15 @"),
        ("1/0", "BinaryExpr", "@ 21 @ @"),
        ("-true", "UnaryExpr", "@ 19 @"),
        ("close(1/0)", "CallExpr", "@ @ [@] [] false"),
        ("[1][2]", "IndexExpr", "@ @ @ false"),
        ("[1][2:]", "SliceExpr", "@ @ @ <nil> <nil>"),
        ("int8", "Conjunction", "@ [@ @ @]"),
        ("uint", "Conjunction", "@ [@ @]"),
        ("float32", "Conjunction", "@ [@ @]"),
        ("close(_a)", "Conjunction", "<nil> [@ @ @]"),
        ("close(int & >0)", "Conjunction", "<nil> [@ @]"),
        ("and([1,2])", "Conjunction", "<nil> [@ @]"),
        (
            "or([1,2])",
            "Disjunction",
            "<nil> [@ @] <nil> 0 false <nil>",
        ),
    ] {
        let src = format!(
            r#"_a: int8
a: error("%[1]f|%[1]t|%#[1]v|\({arg})")"#
        );
        let (mut rt, root) = compile(&src);
        let runtime = std::ptr::from_ref(rt.engine()).addr();
        let errors = rt.export_json(root).unwrap_err();
        let msg = &errors[0].err.msg;
        let parts: Vec<_> = msg.split('|').collect();
        assert_ne!(formatter_node(parts[2], kind, runtime), 0);
        let mut fields = parts[0]
            .strip_prefix(&format!("{{%!f(*adt.{kind}=&{{"))
            .and_then(|s| s.strip_suffix(&format!("}}) %!f(*runtime.Runtime={runtime:#x})}}")))
            .expect("invalid verb must expand the node fields");
        let mut chunks = expected.split('@');
        fields = fields.strip_prefix(chunks.next().unwrap()).unwrap();
        for chunk in chunks {
            let digits = fields.strip_prefix("0x").unwrap();
            let end = digits
                .find(|c: char| !c.is_ascii_hexdigit())
                .unwrap_or(digits.len());
            assert_ne!(usize::from_str_radix(&digits[..end], 16).unwrap(), 0);
            fields = digits[end..].strip_prefix(chunk).unwrap();
        }
        assert_eq!(fields, "", "{src}: {msg}");
        assert_eq!(parts[1], parts[0].replace("%!f(", "%!t("));
        assert_eq!(parts[3], "%!v(MISSING)");
    }
}

#[test]
fn invalid_pointer_verbs_apply_sign_flags_to_nested_values() {
    let (mut rt, root) = compile(r#"a: error("%+[1]f|%[1]f|\(int)")"#);
    let errors = rt.export_json(root).unwrap_err();
    let msg = &errors[0].err.msg;
    let parts: Vec<_> = msg.split('|').collect();
    assert!(parts[0].contains("*adt.BasicType=&{+0x"), "{msg}");
    assert!(parts[0].contains(" +4}"), "{msg}");
    assert_eq!(parts[0].replace('+', ""), parts[1]);
}
