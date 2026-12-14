//! End-to-end evaluation of single-file programs.
#![allow(clippy::panic, clippy::unwrap_used)]

use cuecue_eval::builtin::Registry;
use cuecue_eval::{Runtime, SourceFile};
use cuecue_syntax::{FileId, parse_file};

fn compile(src: &str) -> Result<(Runtime, cuecue_eval::VertexId), String> {
    let mut rt = Runtime::new(Registry::with_core());
    let root = compile_generation(&mut rt, src, 0)?;
    Ok((rt, root))
}

fn compile_generation(
    rt: &mut Runtime,
    src: &str,
    file: u32,
) -> Result<cuecue_eval::VertexId, String> {
    let p = parse_file(src, FileId(file));
    if !p.diagnostics.is_empty() {
        return Err(format!("parse: {:?}", p.diagnostics));
    }
    let id = rt.new_package("main");
    let files = [SourceFile {
        file,
        ast: &p.ast,
        src,
    }];
    let errs = rt.compile_package(id, "main", &files, &|_| None);
    if let Some(e) = errs.first() {
        return Err(format!("{}: {}", e.path, e.msg));
    }
    Ok(rt.root(id))
}

fn export(src: &str) -> Result<String, String> {
    let (mut rt, root) = compile(src)?;
    rt.export_json(root).map_err(|es| {
        es.iter()
            .map(|e| {
                let path = e.err.path.as_deref().unwrap_or(&e.path);
                format!("{}: {}", rt.path_string(path), e.err.msg)
            })
            .collect::<Vec<_>>()
            .join("\n")
    })
}

#[track_caller]
fn ok(src: &str, want: &str) {
    match export(src) {
        Ok(got) => assert_eq!(got, want, "\nsource:\n{src}"),
        Err(e) => panic!("unexpected error for\n{src}\n{e}"),
    }
}

#[track_caller]
fn fails(src: &str, want: &str) {
    match export(src) {
        Ok(got) => panic!("expected error for\n{src}\ngot {got}"),
        Err(e) => assert!(e.contains(want), "error {e:?} does not contain {want:?}"),
    }
}

#[test]
fn mutually_waiting_comprehensions_are_a_cycle() {
    // Go's unblockTasks: the first one tried meets a field the other may still add.
    let src = "t: {\n\tif t.b == _|_ {a: 1}\n\tif t.a == _|_ {b: 1}\n}\n";
    fails(src, "t: cyclic reference to field b");
}

#[test]
fn scalars_and_structs() {
    ok(
        "a: 1\nb: \"x\"\nc: true\nd: null",
        r#"{"a":1,"b":"x","c":true,"d":null}"#,
    );
    ok("a: int & 1\nb: a + 1", r#"{"a":1,"b":2}"#);
    ok("x: {a: 1, b: a}", r#"{"x":{"a":1,"b":1}}"#);
    ok("a: b: c: 1\na: b: d: 2", r#"{"a":{"b":{"c":1,"d":2}}}"#);
    fails("a: 1 & 2", "conflicting values 2 and 1");
    fails("a: int", "incomplete value int");
    ok(
        "a: 10 / 4\nb: 7 / 7\nc: 1.5 * 2",
        r#"{"a":2.5,"b":1,"c":3.0}"#,
    );
}

#[test]
fn references_rebind() {
    ok(
        "#D: {x: int, y: x + 1}\na: #D & {x: 2}",
        r#"{"a":{"x":2,"y":3}}"#,
    );
    ok("a: b\nb: {c: 1}", r#"{"a":{"c":1},"b":{"c":1}}"#);
}

#[test]
fn closedness() {
    fails("#A: {a: int}\nx: #A & {b: 1}", "field not allowed");
    fails(
        "#A: {a: int}\nB: {#A, a: 2}\nx: B & {c: 1}",
        "field not allowed",
    );
    ok(
        "#A: {a: int, ...}\nx: #A & {a: 1, b: 1}",
        r#"{"x":{"a":1,"b":1}}"#,
    );
    ok(
        "#A: {a: int}\nx: #A & {a: 1, _h: 1, #d: 2}",
        r#"{"x":{"a":1}}"#,
    );
    fails(
        "#A: {a: {b: int}}\nx: #A & {a: {b: 1, c: 2}}",
        "field not allowed",
    );
    fails("a: close({a: 1})\nb: a & {b: 1}", "field not allowed");
    ok(
        "#A: {a: int}\n#B: {#A..., b: int}\nx: #B & {a: 1, b: 2}",
        r#"{"x":{"a":1,"b":2}}"#,
    );
}

#[test]
fn disjunctions_and_defaults() {
    ok("a: *1 | 2", r#"{"a":1}"#);
    ok("a: (*1 | 2) & 2", r#"{"a":2}"#);
    ok("a: (1 | 2) & 2", r#"{"a":2}"#);
    fails("a: 1 | 2", "incomplete value");
    ok("a: *\"tcp\" | \"udp\"\nb: a", r#"{"a":"tcp","b":"tcp"}"#);
    ok(
        "#A: {k: \"a\", x: int} | {k: \"b\", y: int}\nv: #A & {k: \"b\", y: 1}",
        r#"{"v":{"k":"b","y":1}}"#,
    );
    ok("a: (*1 | 2) + 1", r#"{"a":2}"#);
}

#[test]
fn lists_patterns_comprehensions() {
    ok(
        "a: [1, 2, 3]\nb: a[1]\nc: len(a)",
        r#"{"a":[1,2,3],"b":2,"c":3}"#,
    );
    ok("a: [...int] & [1, 2]", r#"{"a":[1,2]}"#);
    fails("a: [1, 2] & [1]", "incompatible list lengths");
    ok("m: [string]: {n: 1}\nm: x: {}", r#"{"m":{"x":{"n":1}}}"#);
    ok("a: [for x in [1, 2] {x * 2}]", r#"{"a":[2,4]}"#);
    ok(
        "s: {a: 1, b: 2}\nt: {for k, v in s {\"\\(k)x\": v}}",
        r#"{"s":{"a":1,"b":2},"t":{"ax":1,"bx":2}}"#,
    );
    ok("a: {if true {b: 1}}", r#"{"a":{"b":1}}"#);
    ok("let x = 3\na: x", r#"{"a":3}"#);
    ok("a: \"v\\(1+1)\"", r#"{"a":"v2"}"#);
    ok(
        "[string]~(X, _): {name: X}\nfoo: {}",
        r#"{"foo":{"name":"foo"}}"#,
    );
}

#[test]
fn schema_validators_reject_direct_calls() {
    fails(
        "a: matchN(1, 1, [int])",
        "error in call to matchN: matchN is a validator and should not be used as a function",
    );
    fails(
        "b: matchIf(1, int, int, string)",
        "error in call to matchIf: matchIf is a validator and should not be used as a function",
    );
}

#[test]
fn builtins() {
    ok(
        "a: div(7, 2)\nb: mod(-7, 2)\nc: quo(-7, 2)\nd: rem(-7, 2)",
        r#"{"a":3,"b":1,"c":-3,"d":-1}"#,
    );
    ok("a: and([int, 1])\nb: or([1]) ", r#"{"a":1,"b":1}"#);
    fails("a: error(\"boom\")", "boom");
    ok(
        "a: {a: 1} & matchN(1, [{a!: int}, {b!: int}])\nb: 3 & matchIf(>2, <5, <0)",
        r#"{"a":{"a":1},"b":3}"#,
    );
    fails(
        "a: {a: 1, b: 2} & matchN(1, [{a!: int}, {b!: int}])",
        "invalid value {a:1,b:2} (does not satisfy matchN): 2 matched, expected 1",
    );
    fails(
        "b: 3 & matchIf(>2, >5, <0)",
        "invalid value 3 (does not satisfy matchIf)",
    );
    ok("x: {a: 1, b: self.a + 1}", r#"{"x":{"a":1,"b":2}}"#);
    ok("x: {\"a\\u0000b\": 1}", r#"{"x":{"a\u0000b":1}}"#);
}

#[test]
fn ellipsis_opens_enclosing_definition() {
    ok(
        "#B: {...}\n#A: {c: #B}\nx: #A & {c: b: 1}",
        r#"{"x":{"c":{"b":1}}}"#,
    );
    fails(
        "#B: {a: 1}\n#A: {c: #B & {...}}\nx: #A & {c: b: 1}",
        "field not allowed",
    );
}

#[test]
fn field_of_enclosing_definition_adds_no_requirement() {
    ok(
        "#W: x: 1\nV: {}\n#F: {k: V, a: #W & k}\nf: #F",
        r#"{"V":{},"f":{"k":{},"a":{"x":1}}}"#,
    );
    fails(
        "#W: x: 1\n#F: {k: close({}), a: #W & k}\nf: #F",
        "field not allowed",
    );
}

#[test]
fn selecting_into_unshared_value_drops_inherited_closedness() {
    let defs = "#P: {c: _, d: {b: {x: 1}}}\np: #P\n";
    ok(
        &format!("{defs}p: {{c: 1}}\ns: p.d.b & {{y: 2}}"),
        r#"{"p":{"c":1,"d":{"b":{"x":1}}},"s":{"x":1,"y":2}}"#,
    );
    fails(
        &format!("{defs}p: c: 1\nr: #P.d.b & {{y: 2}}"),
        "field not allowed",
    );
    fails("#A: b: {a: 1}\na: #A\nr: a.b & {z: 1}", "field not allowed");
}

#[test]
fn inline_value_below_its_own_reference() {
    ok(
        "w: {\n\tregions: ({_i: w, o: _i.app}).o\n\tapp: region: \"west\"\n}",
        r#"{"w":{"regions":{"region":"west"},"app":{"region":"west"}}}"#,
    );
    fails("g: a: out: (g & {}).a.out", "structural cycle");
}

#[test]
fn lookup_counts_as_structure_for_the_vertex_shared() {
    ok(
        "#P: {v: 1, a: q.x}\np: #P\nq: {m: p, if m.v == 1 {x: 1}}",
        r#"{"p":{"v":1,"a":1},"q":{"m":{"v":1,"a":1},"x":1}}"#,
    );
    fails("a: {X: a, if X {}}", "structural cycle");
}

#[test]
fn field_of_vertex_in_cycle_yields_to_concrete_value() {
    ok(
        "Y: host: \"m\"\nY: host: Z.host\nX: Y.host\nZ: {host: X}",
        r#"{"Y":{"host":"m"},"X":"m","Z":{"host":"m"}}"#,
    );
}

#[test]
fn interpolation_formats_like_go() {
    ok(r#"n: "\(1e2) \(2.00)""#, r#"{"n":"1E+2 2.00"}"#);
}

#[test]
fn interpolation_type_error_points_to_each_declaration() {
    let source = "x: {a:1}\nx: {b:2}\ny: \"\\(x)\"";
    let (mut rt, root) = compile(source).unwrap();
    let errors = rt.export_json(root).unwrap_err();
    let offsets: Vec<_> = errors[0].err.pos.iter().map(|p| p.offset).collect();
    assert_eq!(offsets, [21, 3, 12]);
}

#[test]
fn comprehension_waits_for_fields_another_one_yields() {
    let a = "a: {flag: bool | *false, items: [string]: string, results: [string]: int}\na: flag: true\n";
    let want = r#"{"a":{"flag":true,"items":{"i":"d"},"results":{"i":2}}}"#;
    let f = "for k, v in a.items {a: results: (k): 2}\n";
    let i = "if a.flag == true {a: items: i: \"d\"}\n";
    ok(&format!("{a}{f}{i}"), want);
    ok(&format!("{a}{i}{f}"), want);
}

#[test]
fn embedded_scalar_sees_all_conjuncts() {
    ok(
        "#F: {\n\t#p: string\n\t*#p | \"bug\"\n}\nb: #F & {#p: \"hi\", _}",
        r#"{"b":"hi"}"#,
    );
}

#[test]
fn ranging_over_struct_whose_patterns_are_pending() {
    ok(
        "c: {[or(t)]: y: 1}\nt: [...or([for k, _ in c {k}])]\nt: [\"a\"]\nc: close({a: _})",
        r#"{"c":{"a":{"y":1}},"t":["a"]}"#,
    );
}

#[test]
fn let_bound_to_self() {
    ok(
        "#t: {let S = self\nfoo: 1, k: foo: S.foo}\ny: #t",
        r#"{"y":{"foo":1,"k":{"foo":1}}}"#,
    );
}

#[test]
fn references_into_own_disjunct() {
    ok(
        "A: b: (A.c & {}).x\nA: null | {c: x: 1}",
        r#"{"A":{"b":1,"c":{"x":1}}}"#,
    );
    fails("c: c & {y: 3} | {z: 3}", "incomplete value {y:3} | {z:3}");
}

#[test]
fn recursive_disjunction_through_conjunctions_and_embeddings() {
    // Issue 4373. Distinct recursive references re-enter the same disjunction.
    let branch = "{a: [_], out: (t & {a: a[0]}).out}";
    let choices = format!("{{a: 0, out: 1}} | {branch} | {branch}");
    for expr in [
        format!("({choices}) & _"),
        format!("_ & ({choices})"),
        format!("{{{choices}}}"),
    ] {
        ok(
            &format!("t: {expr}\nout: (t & {{a: 0}}).out"),
            r#"{"t":{"a":0,"out":1},"out":1}"#,
        );
    }
}

#[test]
fn invalid_pattern_regexp() {
    fails(
        "x: {[=~\"BAD)\" & =~\"x\"]: string, y: 123}",
        "invalid regexp: error parsing regexp: unexpected ): `BAD)`",
    );
}

#[test]
fn conflicts_name_literals() {
    fails(
        "x: {a: 1} & number",
        "conflicting values {a:1} and number (mismatched types struct and number)",
    );
}

#[test]
fn len_of_list_being_evaluated() {
    ok(
        "q: [{p: 0}, {p: 1}]\na: [string]~(k,_): q[0:len(a[k])]\na: x: [{}]",
        r#"{"q":[{"p":0},{"p":1}],"a":{"x":[{"p":0}]}}"#,
    );
}

#[test]
fn selecting_into_error_fails() {
    // As cue, the error keeps the path of `b`, where it arose.
    fails("a: {}\nb: a.c & {o: 1}\nn: b.o", "b: undefined field: c");
}

#[test]
fn comprehension_only_literal_is_what_it_yields() {
    ok("x: {if true {=~\"^10\"}}\nx: \"10.1\"", r#"{"x":"10.1"}"#);
    ok("x: {if false {a: 1}}", r#"{"x":{}}"#);
}

#[test]
fn undefined_field_of_closed_struct_is_an_error() {
    fails(
        "#T: {arg: x: string, vy: arg.y}",
        "#T.vy: undefined field: y",
    );
    ok(
        "#W: {#J: or([for k, _ in j {k}]), j: {}}\nx: #W",
        r#"{"x":{"j":{}}}"#,
    );
}

#[test]
fn scalar_reads_resume_delayed_constraints() {
    for b in ["b: a+110, b: 200", "b: 200, b: a+110"] {
        for src in [format!("a: b-100, {b}"), format!("{b}, a: b-100")] {
            fails(&src, "b: conflicting values 210 and 200");
        }
    }
    fails(
        "a:b-100, b:c+1, b:200, c:a+110",
        "b: conflicting values 211 and 200",
    );
    ok(
        "a:b-100, b:200, b:a+100, c:b+1",
        r#"{"a":100,"b":200,"c":201}"#,
    );
}

#[test]
fn shared_target_inherits_the_first_resolvers_cycle() {
    let schema = "#T: {d?: [...#T]}\nt: [string]: #T\n";
    for (fields, expected) in [
        (
            "a:d:[a,b], b:d:[{},{}]",
            "t.a.d.0.d.0: structural cycle\nt.b.d.0: structural cycle\nt.b.d.1: structural cycle",
        ),
        ("b:d:[{},{}], a:d:[a,b]", "t.a.d.0.d.0: structural cycle"),
        ("a:d:[b,a], b:d:[{},{}]", "t.a.d.1.d.1: structural cycle"),
    ] {
        let errors = export(&format!("{schema}t: {{{fields}}}")).unwrap_err();
        assert_eq!(errors, expected, "{fields}");
    }

    // b is shared first and c is first read through a cycle. Both see
    // a's first failure. Only c also gets a cycle error of its own.
    let fields = "a:d:[b,c], a:d:[g,g], b:d:[a], c:d:[a], g:{}";
    let (mut rt, root) = compile(&format!("{schema}t: {{{fields}}}")).unwrap();
    let errors = rt.export_json(root).unwrap_err();
    let paths = errors
        .iter()
        .map(|e| rt.path_string(&e.path))
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            "t.a.d.0.d.0.d.0",
            "t.a.d.0.d.0.d.1.d.0",
            "t.a.d.1.d.0.d.0.d.0",
            "t.a.d.1.d.0.d.1",
            "t.c.d.0",
        ]
    );
    let last = &errors[4].err;
    assert_eq!(last.children.len(), 1);
    assert_eq!(
        rt.path_string(last.children[0].path.as_ref().unwrap()),
        "t.c.d.0"
    );
    assert_eq!(last.children[0].msg, "structural cycle");
}

#[test]
fn shared_cycle_does_not_repeat_a_failed_choice() {
    let src = r#"#T: {({c:"x"}|{c:_|_}),d?:[...#T]}
t:[string]:#T
t: {a:{c:"x",d:[a]}, b:{c:"x",d:[a]}}"#;
    for src in [src.to_owned(), src.replace("d?:", "c?:string,d?:")] {
        let errors = export(&src).unwrap_err();
        assert_eq!(
            errors, "t.a: 2 errors in empty disjunction:\nt.b: 3 errors in empty disjunction:",
            "{src}"
        );
    }
}

#[test]
fn optional_cycle_faults_only_the_member_that_closes_it() {
    fails("D: a?: T, T: b: D", "T.b: structural cycle");
    ok("T: b: D, D: a?: T", r#"{"T":{"b":{}},"D":{}}"#);
}

#[test]
fn nested_definitions_keep_their_inherited_requirements() {
    for declarations in ["a: #D, a: #foo: b: int", "a: #foo: b: int, a: #D"] {
        let src = format!("#D: #foo: a: int, {declarations}");
        assert_eq!(export(&src).unwrap_err(), "a.#foo.b: field not allowed");
    }
    ok("#D: {}, a: #D, a: #foo: b: int", r#"{"a":{}}"#);
    ok(
        "#D: #foo: {a: int, ...}, a: #D, a: #foo: b: int",
        r#"{"a":{}}"#,
    );
}

#[test]
fn compact_disjunctions_preserve_composite_paths() {
    for term in ["{b:4}", "[4]", "{}"] {
        fails(
            &format!("x: {{a:{term}|{term}}} | {{c:1}}"),
            "x: incomplete value {a:value at path 'x.a'} | {c:1}",
        );
    }
    fails("x: {a:4|4} | {c:1}", "x: incomplete value {a:4} | {c:1}");
}

#[test]
fn concrete_operands_cannot_select_each_others_disjuncts() {
    for a in ["0 | 1", "*0 | 1", "0 | *1"] {
        for b in ["0 | 1", "*0 | 1", "0 | *1"] {
            let src = format!("a: {a}\na: 1-b\nb: {b}\nb: 1-a");
            fails(&src, "a: 2 errors in empty disjunction");
            ok(&format!("{src}\nb: 0"), r#"{"a":1,"b":0}"#);
            ok(&format!("{src}\na: 1"), r#"{"a":1,"b":0}"#);
        }
    }
    ok("a: 1-b\nb: *0|1\nb: 1-a", r#"{"a":1,"b":0}"#);
    fails("a: 0|*1\na: 1-b\nb: 1-a", "a: cycle with field: b");
}

#[test]
fn cycles() {
    fails("a: {b: a}", "structural cycle");
    fails("a: b\nb: a", "incomplete");
    ok("a: b\nb: a & {x: 1}", r#"{"a":{"x":1},"b":{"x":1}}"#);
}

#[test]
fn host_dyn_builtin() {
    use cuecue_eval::Kind;
    use cuecue_eval::builtin::{Mode, Package, Val};
    use std::sync::Arc;
    let greeting = String::from("hi ");
    let pkg = Package::new("host.example/greet").dyn_func(
        "Hello",
        &[Kind::STRING],
        Kind::STRING,
        Mode::Concrete,
        Arc::new(move |c| Ok(Val::string(format!("{greeting}{}", c.string(0)?)))),
    );
    let mut reg = Registry::with_core();
    reg.register(pkg);
    let src = "import \"host.example/greet\"\na: greet.Hello(\"bob\")";
    let p = parse_file(src, FileId(0));
    let mut rt = Runtime::new(reg);
    let id = rt.declare_package("main");
    let g = rt.builtin_package("host.example/greet");
    let files = [SourceFile {
        file: 0,
        ast: &p.ast,
        src,
    }];
    let errs = rt.compile_package(id, "main", &files, &|p| {
        (p == "host.example/greet").then_some(g).flatten()
    });
    assert_eq!(errs.len(), 0);
    let root = rt.root(id);
    assert_eq!(rt.export_json(root).unwrap(), r#"{"a":"hi bob"}"#);
}

#[test]
fn builtin_api_extras() {
    use cuecue_eval::Kind;
    use cuecue_eval::builtin::{Const, Package, Val};
    fn min_items(
        c: &mut cuecue_eval::builtin::Call<'_>,
    ) -> Result<Val, cuecue_eval::builtin::CallError> {
        let n = c.list(0)?.len();
        let min = c.int(1)?;
        Ok(Val::bool(i64::try_from(n).unwrap_or(i64::MAX) >= min))
    }
    fn base(
        c: &mut cuecue_eval::builtin::Call<'_>,
    ) -> Result<Val, cuecue_eval::builtin::CallError> {
        let p = c.string(0)?;
        let os = c.string(1)?;
        Ok(Val::string(format!("{p}/{os}")))
    }
    fn is_a(
        c: &mut cuecue_eval::builtin::Call<'_>,
    ) -> Result<Val, cuecue_eval::builtin::CallError> {
        Ok(Val::bool(c.string(0)? == "a"))
    }
    let pkg = Package::new("my/list")
        .validator("MinItems", &[Kind::LIST, Kind::INT], min_items)
        .func("Base", &[Kind::STRING, Kind::STRING], Kind::STRING, base)
        .defaults(&[Const::Str("unix")])
        .validator("IsA", &[Kind::STRING], is_a);
    let mut reg = Registry::with_core();
    reg.register(pkg);
    let run = |src: &str| {
        let p = parse_file(src, FileId(0));
        let mut rt = Runtime::new(reg.clone());
        let id = rt.declare_package("main");
        let g = rt.builtin_package("my/list");
        let files = [SourceFile {
            file: 0,
            ast: &p.ast,
            src,
        }];
        let errs = rt.compile_package(id, "main", &files, &|p| {
            (p == "my/list").then_some(g).flatten()
        });
        assert_eq!(errs.len(), 0);
        let root = rt.root(id);
        rt.export_json(root).map_err(|es| {
            es.iter()
                .map(|e| e.err.msg.clone())
                .collect::<Vec<_>>()
                .join("\n")
        })
    };
    let imp = "import \"my/list\"\n";
    assert_eq!(
        run(&format!("{imp}a: list.Base(\"x\")")).unwrap(),
        r#"{"a":"x/unix"}"#
    );
    assert_eq!(
        run(&format!("{imp}a: list.IsA(\"b\")")).unwrap(),
        r#"{"a":false}"#
    );
    let e = run(&format!("{imp}a: [] & list.MinItems(1)")).unwrap_err();
    assert!(e.contains("does not satisfy my/list.MinItems(1)"), "{e}");
    assert_eq!(
        run(&format!("{imp}a: [1] & list.MinItems(1)")).unwrap(),
        r#"{"a":[1]}"#
    );
    // A package reached through a let is a struct like the import itself.
    assert_eq!(
        run(&format!(
            "{imp}let L = list\na: L.Base(\"x\")\nb: \"a\" & L.IsA"
        ))
        .unwrap(),
        r#"{"a":"x/unix","b":"a"}"#
    );
}

#[test]
fn arg_prechecks() {
    fails("x: string | \"n\"\na: len(x)", "");
    fails("x: {a!: string}\nb: x.a", "required field missing: a");
}

#[test]
fn sibling_disjunctions_drop_defaults_none_of_which_survive() {
    ok(
        "#D: {\n\t_in: string\n\tr: string | *null\n\tr: string | *_in\n}\nout: #D & {_in: \"p\"}",
        r#"{"out":{"r":"p"}}"#,
    );
    ok(
        "c: *\"a\" | \"b\" | \"c\"\nc: \"b\" | *\"c\" | \"d\"",
        r#"{"c":"c"}"#,
    );
}

#[test]
fn calling_a_value_that_may_become_a_function_is_incomplete() {
    ok(
        "#X: {\n\t_f: _\n\ta: string\n\tb: _f(a)\n}\nx: #X & {_f: len, a: \"foo\"}",
        r#"{"x":{"a":"foo","b":3}}"#,
    );
    fails("f: 1\nb: f(2)", "cannot call non-function f (type int)");
}

#[test]
fn comprehension_beside_embedded_disjunction_sees_the_term() {
    ok(
        "type: _\n{type: \"foo\"} | *{type: \"bar\"}\nif type == \"bar\" {\n\tbar: true\n}",
        r#"{"type":"bar","bar":true}"#,
    );
}

#[test]
fn embedded_own_field_sees_later_conjuncts() {
    ok(
        "t: {#a: _, _}\nt: {#a, #a: _}\nt: {_, #a: \"s\"}",
        r#"{"t":"s"}"#,
    );
    ok(
        "t: {#a: _, _}\nt: {[#a][0], #a: _}\nt: {#a: \"s\", _}",
        r#"{"t":"s"}"#,
    );
}

#[test]
fn fields_declared_by_sibling_disjunction_terms_are_allowed() {
    ok(
        "#Out: {\n\t{a: int} | {b: int}\n\t*{n: null} | {m: null}\n}\n#o: #Out & {a: 1}\no: #o",
        r#"{"o":{"a":1,"n":null}}"#,
    );
}

/// Fails the test if `src` takes long to export: these used to unroll cycles thousands of
/// levels deep (or overflow the stack) before stopping.
#[track_caller]
fn fails_fast(src: &str, want: &str) {
    let start = std::time::Instant::now();
    fails(src, want);
    let t = start.elapsed();
    assert!(t < std::time::Duration::from_secs(2), "took {t:?}:\n{src}");
}

#[test]
fn structural_cycles_stop_at_the_first_repeat() {
    // A pattern applying the definition to its own fields.
    fails_fast(
        "a: #T\n#T: {\n\t[string]: #T\n\tb: {}\n}",
        "structural cycle",
    );
    // Self-application through an inline value.
    fails_fast(
        "g: {\n\tx: _\n\tlet X = x\n\tout: {n: 1, out: (X & {x: X}).out}\n}\nout: (g & {x: g}).out",
        "structural cycle",
    );
    // A field whose value ranges over the struct holding it (as in Go, `and` stops early).
    let start = std::time::Instant::now();
    ok(
        "f: {\n\ta: true\n\ttotal: and([for _, v in f {v}])\n}",
        r#"{"f":{"a":true,"total":true}}"#,
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn recursive_list_with_data_ends_at_default() {
    let start = std::time::Instant::now();
    ok(
        "#l: {\n\tv~(V): int\n\tt~(T): #l | *null\n\tif T != null {s: V + T.s}\n\tif T == null {s: V}\n}\nx: #l & {v: 1, t: {v: 2}}",
        r#"{"x":{"s":3,"v":1,"t":{"v":2,"t":null,"s":2}}}"#,
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn index_patterns_beside_an_embedded_list() {
    ok(
        "x: {[...], [int]: int}\ny: x & [1, 2]",
        r#"{"x":[],"y":[1,2]}"#,
    );
    fails(
        "x: {[...], [0]: string}\ny: x & [1, 2]",
        "conflicting values 1 and string",
    );
}

#[test]
fn schema_validator_embedded_in_the_value_it_validates() {
    ok(
        "#S: {\n\tmatchN(1, [#x])\n\t#x: t?: \"all\"\n}\ndata: t: \"all\"\ndata: #S",
        r#"{"data":{"t":"all"}}"#,
    );
    fails(
        "#S: {\n\tmatchN(1, [#x])\n\t#x: t?: \"all\"\n}\ndata: t: \"none\"\ndata: #S",
        "0 matched, expected 1",
    );
}

#[test]
fn embedded_own_field_embeds_what_the_embedding_adds() {
    ok(
        "t: {\n\tc\n\tc: c: g: 1\n}",
        r#"{"t":{"c":{"g":1,"c":{"g":1}},"g":1}}"#,
    );
    ok(
        "t: {\n\tc.d\n\te: f: 1\n\tc: d: c: d: e: g: 1\n}",
        r#"{"t":{"e":{"g":1,"f":1},"c":{"d":{"e":{"g":1},"c":{"d":{"e":{"g":1}}}}}}}"#,
    );
}

/// Go's `selectErrors`: disjuncts failing alike are reported once, as the error of the field
/// that failed rather than as "N errors in empty disjunction".
#[test]
fn disjuncts_failing_alike_report_one_error() {
    let e = export("x: {t: \"a\"} | {t: \"a\", u: 1} | {t: \"a\", v: 1}\nx: t: \"b\"").unwrap_err();
    assert!(
        !e.contains('\n') && e.starts_with("x.t: conflicting values"),
        "{e}"
    );
}

/// A comprehension that yields nothing in one iteration does not make the literal a struct
/// when another iteration yields a scalar (Go's validateValue marks it at the end).
#[test]
fn empty_comprehension_yields_leave_the_kind_open() {
    ok("e: {for k in [1, 2] {if k == 2 {k}}}", r#"{"e":2}"#);
    ok("a: {if false {1}}", r#"{"a":{}}"#);
}

/// A reference to an ancestor beside a conjunct with a value of its own is unified (Go's
/// hasNonCycle), so it conflicts; alone, or beside cyclic conjuncts only, it is a structural
/// cycle.
#[test]
fn ancestor_references_with_a_value_are_unified() {
    let e = export("a: b: {v: a.b & 1}").unwrap_err();
    assert!(e.starts_with("a.b.v: conflicting values 1 and {v:"), "{e}");
    fails("a: b: {v: a.b}", "a.b.v: structural cycle");
    fails("a: b: {v: a.b & {}}", "a.b.v.v: structural cycle");
}

/// The label alias of a dynamic field is the label within the field; outside it, Go's
/// `LabelReference` finds no label and reads `string`.
#[test]
fn dynamic_label_alias_outside_its_field_is_string() {
    let e = export("t: {k: \"c\", (k)~(K,V): {v: 2, w: V.v, n: K}, z: K}").unwrap_err();
    assert!(e.starts_with("t.z: incomplete value string"), "{e}");
    ok(
        "t: {k: \"c\", (k)~(K,V): {v: 2, w: V.v, n: K}}",
        r#"{"t":{"k":"c","c":{"v":2,"w":2,"n":"c"}}}"#,
    );
}

#[test]
fn repeat_counts_are_bounded_like_go() {
    fails(
        "a: \"ab\" * 1000001",
        "string multiplication count 1000001 exceeds limit of 1000000",
    );
    fails("a: \"ab\" * -1", "cannot convert negative number to uint64");
    ok("a: 'ab' * 2", r#"{"a":"YWJhYg=="}"#);
    fails("a: [1] * 2", "superseded by list.Repeat");
}

#[test]
fn long_reference_chains_do_not_overflow() {
    use std::fmt::Write as _;
    let mut src = String::from("a0: 1\n");
    for i in (1..=20_000).rev() {
        let _ = writeln!(src, "a{i}: a{} + 1", i - 1);
    }
    src.push_str("out: a20000\n");
    let mut want = String::from("{\"a0\":1");
    for i in (1..=20_000).rev() {
        let _ = write!(want, ",\"a{i}\":{}", i + 1);
    }
    want.push_str(",\"out\":20001}");
    ok(&src, &want);
}

#[test]
fn structural_equality_of_validators_and_disjuncts() {
    ok("a: {b: 1, c: 2} | {c: 2, b: 1}", r#"{"a":{"b":1,"c":2}}"#);
    fails("a: or([{2, #x: 1}, {2, #x: 2}])", "incomplete value 2 | 2");
    fails(
        "a: {[string]:int} | {[string]:string}",
        "incomplete value {} | {}",
    );
    fails(
        "a: [1,...int] | [1,...string]",
        "incomplete value [1] | [1]",
    );
    fails(
        "a: [1,...int] | ([...int] & [1,...])",
        "incomplete value [1] | [1]",
    );
    ok("a: [1,...int] | [1,...int]", r#"{"a":[1]}"#);
    ok("a: [1] | ([1] & [...int])", r#"{"a":[1]}"#);
    assert_eq!(
        export("a: matchN(1, [{a: int, b: string}]) & matchN(1, [{b: string,a: int}])"),
        Err("a: incomplete value matchN(1, [{b:string,a:int}])".into())
    );
    fails(
        "a: matchN(1, [{[string]:int}]) & matchN(1, [{[string]:string}])",
        "matchN(1, [{}]) & matchN(1, [{}])",
    );
}

#[test]
fn disjunctions_fold_left_and_dedup_each_step() {
    // 40 copies of the same disjunction stay at two results (2^40 without dedup).
    let mut src = String::from("x: string\n");
    for _ in 0..40 {
        src.push_str("x: *\"d\" | string\n");
    }
    ok(&src, r#"{"x":"d"}"#);
    fails("a: *1 | 2\na: 1 | *2", "incomplete value 1 | 2");
    ok("r: string | *null\nr: string | *\"x\"", r#"{"r":"x"}"#);
}

#[test]
fn dynamic_field_aliases_evaluate_the_label_in_the_field_scope() {
    // `k` in the label is the outer `k`, also where `X` is used below a shadowing `k`.
    ok(
        "k: \"a\"\n(k)~X: {v: 1}\ns: {\n\tk: \"b\"\n\ty: X.v\n}\n\"\\(k)x\"~(K,V): K\nm: V\n",
        r#"{"k":"a","a":{"v":1},"s":{"k":"b","y":1},"ax":"ax","m":"ax"}"#,
    );
}

#[test]
fn a_label_alias_of_a_pattern_names_the_field_it_applies_to() {
    // `X=[x]: y`, accepted before v0.18.0: Go's `DynamicReference` to the matched field.
    ok(
        "@version(v0.17.0)\nZ=[string]: {x: string, y: Z.x}\nq: {x: \"a\"}\n",
        r#"{"q":{"x":"a","y":"a"}}"#,
    );
}

#[test]
fn shared_resolvers_do_not_commit_a_speculative_cycle() {
    // A reference back to the choice rejects only the branch that needs it.
    for src in [
        "x:1|{b:y}, y:x & 1",
        "x:1|*{b:y}, y:x & 1",
        "x:*{b:y}|1, y:1 & x",
    ] {
        ok(src, r#"{"x":1,"y":1}"#);
    }
    for selector in ["a.x", r#"a["x"]"#] {
        ok(
            &format!("a:x:1|*{{b:y}}, y:{selector} & 1"),
            r#"{"a":{"x":1},"y":1}"#,
        );
    }
    ok("a:[1|*{b:y}], y:a[0] & 1", r#"{"a":[1],"y":1}"#);
    fails(
        "x:1|*{b:y}, y:x+0",
        "x: ambiguous default elimination by referencing y",
    );
    fails(
        "x:1|*{b:y.a}, y:x+0",
        "x: ambiguous default elimination by referencing y",
    );
    fails("x:{}|{}, x:b:y, y:x", "y: structural cycle");
    fails("x:{b:y}|{b:y}, y:x", "x.b: structural cycle");
    ok("x:*1|{b:y}, y:len(x)", r#"{"x":1,"y":1}"#);
    // An earlier resolver or one behind a separate alias can supply a scalar.
    ok("y:x & 1, x:1|*{b:y}", r#"{"y":1,"x":{"b":1}}"#);
    ok("x:1|*{b:y}, y:z, z:x & 1", r#"{"x":{"b":1},"y":1,"z":1}"#);
}

#[test]
fn a_failing_field_fails_the_disjunct_before_the_others_are_evaluated() {
    // cue/eval/issue4512: each level would otherwise finalize every candidate's `deps`.
    let mut src = String::from(
        "#Task: {\n\ttype?: _|_\n\tcmd?: string\n\tscript?: string\n\
         \t({cmd!: string, script?: _|_} | {script!: string, cmd?: _|_})\n\tdeps?: [...#Node]\n}\n\
         #Group: {\n\ttype: \"group\"\n\tdeps?: [...#Node]\n\t[!~\"^(type|deps)$\"]: #Task | #Group\n}\n\
         #Node: #Task | #Group | [...#Node]\n\
         tasks: [string]: ((#Task | #Group) & {_kind: \"task\"}) | [...#Node]\n\
         tasks: n0: cmd: \"x\"\n",
    );
    for i in 1..25 {
        let p = i - 1;
        src += &[
            "tasks: n",
            &i.to_string(),
            ": {cmd: \"x\", deps: [tasks.n",
            &p.to_string(),
            "]}\n",
        ]
        .concat();
    }
    let out = export(&src).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        out.contains(r#""n24":{"cmd":"x","deps":[{"cmd":"x","deps""#),
        "{out}"
    );
}

#[test]
fn close_all_and_reclose_close_like_go() {
    fails(
        "a: __closeAll({x: {y: 1}})\nb: a & {x: {z: 1}}",
        "field not allowed",
    );
    fails(
        "r: close({rr: 3})\ns: __reclose({r..., y: 2})\nt: s & {z: 1}",
        "field not allowed",
    );
    ok(
        "q: {n: {}}\ns: __reclose({q..., w: 1})\nt: s & {z: 1}",
        r#"{"q":{"n":{}},"s":{"n":{},"w":1},"t":{"n":{},"w":1,"z":1}}"#,
    );
    fails(
        "#A: a: int\ng: __closeAll(#A)",
        "argument must be a struct or list literal",
    );
    // A comprehension in the closed literal reads the fields unified with the call.
    fails(
        "#D: {k: int, y?: int}\ns: close({#D, k: _, if k == 1 {y: 1}})\nd: s & {k: 1, z: 2}",
        "field not allowed",
    );
}

#[test]
fn ambiguous_nested_disjuncts_collapse_like_go() {
    // Go's equalPartialNode compares fields by label: `script?` and `script!` are equal so
    // far, so the nested disjunction comes down to its first term.
    ok(
        "#T: {cmd?: string, script?: string, ({cmd!: string} | {script!: string})}\n\
         _n0: (#T | [...]) & {cmd: \"x\"}\ne: [#T] & [_n0]",
        r#"{"e":[{"cmd":"x"}]}"#,
    );
}

/// Expressions as deep as Go's parser accepts compile and evaluate on a 2 MiB thread:
/// 99,990 chained operators (Go's `maxChainLevel` is 100,000) and 9,990 nested lists.
#[test]
fn deep_expressions_compile() {
    let h = std::thread::spawn(|| {
        let sum = format!("x: {}1\n", "1+".repeat(99_990));
        assert_eq!(export(&sum).unwrap(), r#"{"x":99991}"#);
        let or = format!("x: {}1\n", "1|".repeat(99_990));
        assert_eq!(export(&or).unwrap(), r#"{"x":1}"#);
        let n = 9_990;
        let list = format!("x: {}1{}\n", "[".repeat(n), "]".repeat(n));
        assert!(export(&list).is_ok());
        // A 99,990-field chain exports, writes JSON and drops without recursing per level.
        let chain = format!("x: {}1\n", "a: ".repeat(99_990));
        let json = export(&chain).unwrap();
        assert!(json.ends_with(&format!("\"a\":1{}", "}".repeat(99_991))));
    });
    assert!(h.join().is_ok());
}

#[test]
fn a_failed_field_stops_the_disjunctions_like_go_init_arcs() {
    // Go's initArcs: the field conflict is the error, not an empty disjunction of the
    // element.
    let e = export(
        "#Value: {type: \"int\"} | {type: \"float\"} | {type: \"string\"}\n\
         foo: [{type: \"float\"}] & [...#Value]\nfoo: [{type: \"string\"}] & [...#Value]",
    )
    .unwrap_err();
    assert!(e.contains("conflicting values"), "{e}");
    assert!(!e.contains("empty disjunction"), "{e}");
}

/// Go's `completeAllArcs`: a field's fatal error is its parent's value too (`AddChildError`),
/// an optional field's is not.
#[test]
fn failing_field_fails_its_parent() {
    let src = "x: {\n\ta: 1\n\tb: c: int & >=100\n\tb: c: 0\n\td?: 1 & 2\n}\ny: z?: 1 & 2\n";
    let p = parse_file(src, FileId(0));
    let mut rt = Runtime::new(Registry::with_core());
    let id = rt.declare_package("main");
    let files = [SourceFile {
        file: 0,
        ast: &p.ast,
        src,
    }];
    assert_eq!(rt.compile_package(id, "main", &files, &|_| None).len(), 0);
    let root = rt.root(id);
    let x = rt.lookup_path(root, &["x"]).unwrap();
    let e = rt.bottom(x).unwrap();
    assert_eq!(e.msg, "invalid value 0 (out of bound >=100)");
    let (at, _) = rt.child_error(root).unwrap();
    let path = rt.path_labels(at);
    assert_eq!(rt.path_string(&path), "x.b.c");
    let y = rt.lookup_path(root, &["y"]).unwrap();
    assert!(rt.bottom(y).is_none());
}

#[test]
fn a_disjunct_does_not_share_past_a_disjunction() {
    // Go decides sharing where the disjunction is scheduled, before its disjuncts exist: the
    // element's disjunct must not take `tasks.n0`'s finished disjuncts, or the nested
    // ambiguity is not collapsed.
    ok(
        "#T: {cmd?: string, script?: string, ({cmd!: string} | {script!: string}), deps?: [...#N]}\n\
         #N: #T | [...#N]\n\
         _tasks: [string]: (#T & {_kind: \"task\"}) | [...#N]\n\
         _tasks: n0: cmd: \"x\"\n\
         out: [...#N] & [_tasks.n0]",
        r#"{"out":[{"cmd":"x"}]}"#,
    );
}

#[test]
fn reference_path_follows_index_expressions() {
    // Go's `Value.ReferencePath`: an index with a concrete string or integer is a selector.
    let src = "m: {r: {a: 1}, l: [{b: 2}]}\nk: \"r\"\nx: m[k]\ny: m.l[0]\nz: m[q]\nq: string\n";
    let p = parse_file(src, FileId(0));
    let mut rt = Runtime::new(Registry::with_core());
    let id = rt.declare_package("main");
    let files = [SourceFile {
        file: 0,
        ast: &p.ast,
        src,
    }];
    let errs = rt.compile_package(id, "main", &files, &|_| None);
    if let Some(e) = errs.first() {
        panic!("{}", e.msg);
    }
    let root = rt.root(id);
    let mut path = |name: &str| {
        let v = rt.lookup_path(root, &[name]).unwrap();
        rt.reference(v).map(|r| r.path.join("."))
    };
    assert_eq!(path("x").as_deref(), Some("m.r"));
    assert_eq!(path("y").as_deref(), Some("m.l.0"));
    assert_eq!(path("z"), None);
}

#[test]
fn fallback_runs_once_in_the_outer_scope() {
    ok(
        "@experiment(try)
x: 4
a: { if false { n: 1 } else { n: x } }
b: [for x in [1,2] if x>2 {x} fallback {x}]
c: [for x in [1,2] if x>1 {x} fallback {x}]
d: [if false {1} else {2}]
",
        r#"{"x":4,"a":{"n":4},"b":[4],"c":[2],"d":[2]}"#,
    );
}

#[test]
fn guard_reading_its_own_output_is_a_cycle() {
    for body in ["{ n: true }", "{} else { n: true }"] {
        fails(
            &format!("@experiment(try)\nx: {{ if x.n {body} }}"),
            "cyclic reference to field n",
        );
    }
}

#[test]
fn try_yields_fresh_bindings_and_only_discards_the_owning_body() {
    ok(
        r#"@experiment(try)
a?: int
b: 4
try { omit: a? }
try { keep: b? + 1 }
try v = { x: a? + 1 } if v.x > 0 { w: v.x } fallback { absent: true }
try x = b? if x > 2 { found: x }
list: [try {a?} else {-1}]
nested: {try { try {z: a?} else {n: 2} } else {no: true}}
s: {x: a: 3, try {x: b: x["a"]?} else {missing: true}}
"#,
        r#"{"keep":5,"absent":true,"found":4,"b":4,"list":[-1],"nested":{"n":2},"s":{"x":{"a":3,"b":3}}}"#,
    );
}

#[test]
fn try_keeps_required_fields_and_hard_errors() {
    fails(
        "@experiment(try)\na!: int\ntry {x: a?} else {fallback: true}",
        "required field missing: a",
    );
    fails(
        "@experiment(try)\na: [1]\ntry {x: a[1]?} else {fallback: true}",
        "index out of range",
    );
    fails(
        "@experiment(try)\na: int\ntry {x: a?} else {fallback: true}",
        "incomplete value int",
    );
    fails(
        "@experiment(try)\na?: int\ntry x = 1 {y: a?}",
        "optional marker (?) is only valid within a try clause",
    );
}

#[test]
fn repeated_reads_wait_until_a_conjunct_supplies_the_value() {
    let source = "x: y + 1\n".repeat(16) + "x: z + 1\ny: x - 1\nz: 3\n";
    ok(&source, r#"{"x":4,"y":3,"z":3}"#);
}

#[test]
fn infer_builtins_only_for_unresolved_identifiers() {
    use cuecue_eval::builtin::{Const, Package};
    let mut registry = Registry::with_core();
    for path in ["host/tools/numbers", "one/ambiguous", "two/ambiguous"] {
        registry.register(Package::new(path).constant("N", Const::Int(7)));
    }
    let mut rt = Runtime::new(registry);
    let id = rt.declare_package("main");
    let src = "a: 1";
    let p = parse_file(src, FileId(0));
    let files = [SourceFile {
        file: 0,
        ast: &p.ast,
        src,
    }];
    let errors = rt.compile_package(id, "main", &files, &|_| None);
    assert!(errors.is_empty(), "{errors:?}");
    let root = rt.root(id);
    for (expr, want) in [
        ("numbers [\"N\"]", "7"),
        ("numbers .N", "7"),
        ("{numbers: {N: 2}, x: numbers.N}.x", "2"),
        (r#""numbers.N""#, r#""numbers.N""#),
        (r#""\(numbers.N)""#, r#""7""#),
    ] {
        let (_, v) = rt.compile_expr(root, 1, expr);
        assert_eq!(rt.export_json(v.unwrap()).unwrap(), want, "{expr}");
    }
    let (_, bad) = rt.compile_expr(root, 1, "ambiguous.N");
    assert_eq!(
        bad.unwrap_err()[0].msg,
        r#"reference "ambiguous" not found"#
    );
}

#[test]
fn numeric_ranges_are_not_concrete_operands() {
    for (src, operand, op) in [
        ("x: int8+1", "int8", "+"),
        ("x: 1==(float32)", "(float32)", "=="),
        (r#"x: error("\(__uint64*2)")"#, "__uint64", "*"),
        ("x: rune+1", "rune", "+"),
        ("x: 1 == uint128", "uint128", "=="),
    ] {
        assert_eq!(
            compile(src).unwrap_err(),
            format!("x: invalid operand {operand} ('{op}' requires concrete value)")
        );
    }
    ok("int8: 3\nx: int8 + 1", r#"{"int8":3,"x":4}"#);
    ok("x: (int8 & 3) + 1", r#"{"x":4}"#);
}

#[test]
fn diagnostic_source_expressions() {
    fails(
        "x: [for v in int8 {v}]",
        "cannot range over __int & >=-128 & <=127 (found int, want list or struct)",
    );
    fails(
        "x: (>= (1 + 2)) + 1",
        "invalid operand (>=(1+2)) ('+' requires concrete value)",
    );
    fails(
        "@experiment(functions)\na: func(x: int8 | *2) -> int: x",
        "write x: __int&>=-128&<=127 = 2 instead",
    );
    fails(
        "a: [for x in (1+2*3) {x}]",
        "cannot range over 1 + 2*3 (found int, want list or struct)",
    );
    fails(
        "b: [for x in (4+5)*6 {x}]",
        "cannot range over (4 + 5) * 6 (found int, want list or struct)",
    );
    fails(
        "@experiment(functions)\na: func(x: int & > 0 | *( 1 +  2 )) -> int: x",
        "write x: int&>0 = 1+2 instead",
    );
    fails(
        "@experiment(functions)\nb: func(x: { a  :int,b?:string } | *{a: 1}) -> int: 1",
        "write x: {a: int, b?: string} = {a: 1} instead",
    );
}

#[test]
fn slice_checks_only_the_selected_range_before_returning() {
    ok("x: [1/0,2,1/0][1:2]", r#"{"x":[2]}"#);
    for (expr, index) in [
        ("[1,1/0][:][0]", 1),
        ("len([1,1/0][:])", 1),
        ("[1,1/0][1:][:0]", 0),
    ] {
        fails(
            &format!("x: {expr}"),
            &format!("{index}: failed arithmetic: division by zero"),
        );
    }
    ok(
        "x:[{a:1}],y:close(x[:]) & [{b:2}]",
        r#"{"x":[{"a":1}],"y":[{"a":1,"b":2}]}"#,
    );
    fails(
        "x:[close({a:1})],y:close(x[:]) & [{b:2}]",
        "y.0.b: field not allowed",
    );
    fails(
        "@experiment(openlists)\nx:[1],y:close(x[:0]) & [1]",
        "y.0: field not allowed",
    );
}

#[test]
fn slice_indexes_use_unsigned_bounds_and_keep_both_errors() {
    for subject in ["[1,2]", "'ab'"] {
        fails(
            &format!("x:{subject}[9223372036854775808:]"),
            "invalid slice index: 9223372036854775808 > 2",
        );
        fails(
            &format!("x:{subject}[:0xffffffffffffffff]"),
            "index 18446744073709551615 out of range",
        );
        fails(
            &format!("x:{subject}[:18446744073709551616]"),
            "cannot convert number 18446744073709551616 to uint64",
        );
        let (mut rt, root) = compile(&format!("x:{subject}[1:1.0]")).unwrap();
        let errors = rt.export_json(root).unwrap_err();
        let err = &errors[0].err;
        assert_eq!(
            err.msg,
            "cannot use 1.0 (type float) as type int in slice index"
        );
        assert_eq!(err.children[0].msg, "invalid slice index: 1 > 0");
    }
}

#[test]
fn slices_inherit_open_lists_from_the_slice_expression() {
    ok(
        "@experiment(openlists)\na: #[1,2][:1] & [_,3]\nb: [1,2][:1]\nc: b & [_,4]",
        r#"{"a":[1,3],"b":[1],"c":[1,4]}"#,
    );
    fails("a: [1,2][:1] & [_,3]", "incompatible list lengths");
}

#[test]
fn open_lists_and_structs_keep_the_open_alternative() {
    ok(
        "@experiment(openlists)\na: close({x:1}) | {x:1}\nb: a & {y:2}",
        r#"{"a":{"x":1},"b":{"x":1,"y":2}}"#,
    );
    ok(
        "@experiment(openlists)\na: close([1]) | [1]\nb: a & [1,2]",
        r#"{"a":[1],"b":[1,2]}"#,
    );
    fails(
        "@experiment(openlists)\n#S: #{a:{b:int}}\nbad: #S & {a:{b:1,c:2}}",
        "bad.a.c: field not allowed",
    );
    for expr in ["[1,2] & #[1]", "#[1] & [1,2]"] {
        fails(
            &format!("@experiment(openlists)\na: {expr}"),
            "incompatible list lengths (1 and 2)",
        );
    }
}

#[test]
fn selection_scope_survives_let_and_sharing() {
    for value in ["u: outside.s & {b:2}", "let S = outside.s, u:S & {b:2}"] {
        fails(
            &format!("outside:#Out\nlet Out = {{s:{{a:1}}, {value}}}\n#Out:Out\nviaOutside:#Out.u"),
            "field not allowed",
        );
    }
    ok(
        "#D: {a:{},b:a & {c:1}}\nd:#D",
        r#"{"d":{"a":{},"b":{"c":1}}}"#,
    );
}

#[test]
fn partial_disjunctions_preserve_field_evidence_and_patterns() {
    ok(
        "#D: {*{}|{a:int}, *{}|{c:string}, *{}|{e:string}}\nx: #D & {a:1}",
        r#"{"x":{"a":1}}"#,
    );
    for source in [
        r#"x: ({[string]:int}|{[string]:string}) & ({a:"ok"}|{b:true})"#,
        r#"x: ({[=~"a"]:int}|{[=~"b"]:int}) & ({a:"ok"}|{a:"ok"})"#,
    ] {
        ok(source, r#"{"x":{"a":"ok"}}"#);
    }
    ok(
        r#"x: ([...int]|[...string]) & (["ok"]|[false])"#,
        r#"{"x":["ok"]}"#,
    );
}

#[test]
fn legacy_embedding_evidence_stays_in_its_scope() {
    let definitions = "@version(v0.17.0)\n#Step:{(#A | #B),#Common}\n#Common:{Name:string}\n#A:{#Common,Something:int}\n#B:{#Common,Else:int}";
    for expr in ["#Step & #A", "#A & #Step"] {
        ok(
            &format!("{definitions}\nx: {expr} & {{Name:\"a\",Something:4}}"),
            r#"{"x":{"Name":"a","Something":4}}"#,
        );
    }
    ok(
        &format!("{definitions}\nx: #Step & #B & {{Name:\"a\",Else:4}}"),
        r#"{"x":{"Name":"a","Else":4}}"#,
    );
    let defs = "@version(v0.17.0)\n#A:{a:1}\n#B:{b:1}";
    ok(&format!("{defs}\nx:{{#A,#B}}"), r#"{"x":{"a":1,"b":1}}"#);
    fails(&format!("{defs}\nx:{{#A & #B}}"), "field not allowed");
}

#[test]
fn nested_embeddings_do_not_supply_evidence_inside_their_conjunction() {
    for def in ["{{a:1}}", "{if true {a:1}}"] {
        let src = format!("@version(v0.17.0)\n#F:{def}");
        for sibling in ["{b:2}", "{{b:2}}"] {
            fails(
                &format!("{src}\nx:{{#F & {sibling}}}"),
                "x.b: field not allowed",
            );
        }
        ok(&format!("{src}\nx:{{#F, b:2}}"), r#"{"x":{"a":1,"b":2}}"#);
    }
}

#[test]
fn legacy_embedding_keeps_child_requirements_at_their_declared_scope() {
    for def in ["{...}", "{a:{...}}", "{a?:#B}"] {
        let src = format!("@version(v0.17.0)\n#B:c?:string\n#A:{def}\nx:{{#A,a:b:1}}");
        ok(&src, r#"{"x":{"a":{"b":1}}}"#);
    }
    let src = "@version(v0.17.0)\n#A:{a:{b:1},...}\nx:{#A,a:b:1}\nx:a:c:2";
    fails(src, "x.a.c: field not allowed");
}

#[test]
fn nested_fields_keep_the_scope_of_the_embedded_conjunction() {
    let src = "@version(v0.17.0)\n#D:a:d:2\n#A:{{a:{b:1}}}";
    for expr in ["#A & #D", "#A & {#D}"] {
        fails(&format!("{src}\nx:{{{expr}}}"), "x.a.d: field not allowed");
    }
    ok(
        &format!("{src}\nx:{{#A,#D}}"),
        r#"{"x":{"a":{"b":1,"d":2}}}"#,
    );
}

#[test]
fn selected_disjunct_retains_a_field_permission_error() {
    fails(
        "c:a:\"bar\"\nc:#B & {a:string | *\"foo\"}\n#B:b?:string",
        "c.a: field not allowed",
    );
}

#[test]
fn cyclic_definitions_share_declarations_and_reject_extra_fields() {
    let source = "#A:{#B, fieldA:string}\n#B:{#A}\n#C:#A & {}\nx:#C & #B & {fieldA:\"valid\"}";
    ok(source, r#"{"x":{"fieldA":"valid"}}"#);
    fails(
        &format!("{source}\nx: extra:true"),
        "x.extra: field not allowed",
    );
}

#[test]
fn later_selections_keep_all_nested_field_errors() {
    let source = "#D: {port?: int}\nx: #D & {z: {a:1, b: E:2}, port: z.b.E}";
    let (mut rt, root) = compile(source).unwrap();
    let errors = rt.export_json(root).unwrap_err();
    let paths = errors
        .iter()
        .flat_map(|e| std::iter::once(&e.err).chain(&e.err.children))
        .map(|b| {
            assert_eq!(b.msg, "field not allowed");
            rt.path_string(b.path.as_ref().unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(paths, ["x.z", "x.z.a", "x.z.b"]);
    let earlier = "#D: {port?: int}\nx: #D & {port: z.b.E, z: {a:1, b: E:2}}";
    assert_eq!(export(earlier).unwrap_err(), "x.z: field not allowed");
}

#[test]
fn inline_conjunction_completion_depends_on_the_reader() {
    fails(
        "x: {a:int}.a == _|_",
        "circular dependency in evaluation of conditionals: {a:int}.a changed after evaluation",
    );
    fails(
        "x: [1+2][0] != _|_",
        "circular dependency in evaluation of conditionals",
    );
    ok("x: {a:1}.a == _|_", r#"{"x":false}"#);
    ok("a: (({x:1,y:1/0}&{}).x == _|_)", r#"{"a":true}"#);
    ok("a: ((({x:1,y:1&2}&{}).x + 2) != _|_)", r#"{"a":false}"#);
    ok("a: ({x:1,y:1/0}.x == _|_)", r#"{"a":false}"#);
    ok(
        "a: {for v in ({x:[1],y:1/0}&{}).x {out:v}}.out",
        r#"{"a":1}"#,
    );
}

#[test]
fn inline_fields_publish_task_errors_on_shallow_completion() {
    ok("x: {a:1, b:1/0}.a, y: [2, 1/0][0]", r#"{"x":1,"y":2}"#);
    // A selector on a non-rooted field completes it shallowly. The
    // dynamic root only publishes its task error after visiting all fields.
    for fields in ["z: self.x, y: 1 & 2", "y: 1 & 2, z: self.x"] {
        let value = format!(r#"{{x: 1, {fields}, error("bad")}}"#);
        let root = format!("a: {{out: ({value} & {{}}).x}}.out");
        let nested = format!("a: {{out: ({{m:{value}}} & {{}}).m.x}}.out");
        let (mut rt, v) = compile(&root).unwrap();
        let errors = rt.export_json(v).unwrap_err();
        let err = &errors[0].err;
        assert_eq!(err.msg, "conflicting values 2 and 1");
        assert_eq!(err.children.len(), 1);
        assert_eq!(err.children[0].msg, "bad");
        let (mut rt, v) = compile(&nested).unwrap();
        let errors = rt.export_json(v).unwrap_err();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].err.msg, "bad");
        assert_eq!(errors[0].err.children.len(), 0);
    }
}

#[test]
fn inline_selection_can_follow_distinct_bindings() {
    for operand in ["({} & input)", "{input}", "(input & {})"] {
        ok(
            &"_lib: {input: result: _,result: OPERAND.result}
        _a: _lib & {input: _b}
        _b: _lib & {input: _c}
        _c: _lib & {input: _d}
        _d: _lib & {input: {result:42}}
        answer: _a.result"
                .replace("OPERAND", operand),
            r#"{"answer":42}"#,
        );
    }
    fails_fast(
        "f: {objects: ({} & IMPORT).objects, IMPORT: f & {}}",
        "structural cycle",
    );
    fails_fast("f: out: (f & {}).out", "structural cycle");
}

#[test]
fn equal_pattern_filters_combine_their_constraints() {
    fails(
        "a: {[string]:int} | ({[string]:number} & {[string]:int}) | 4",
        "incomplete value {} | 4",
    );
    fails(
        "a: {[string]:int} | ({[string]:string} & {[string]:int}) | 4",
        "incomplete value {} | {} | 4",
    );
}

#[test]
fn comprehensions_require_a_single_default_at_each_clause() {
    for (source, clause, value) in [
        (
            "x: [for i in ([1]|[2]) {i}]",
            "for",
            "[1] | [2] (type list)",
        ),
        ("x: {for i in (1|2) {y:i}}", "for", "1 | 2 (type int)"),
        ("x: [if (true|false) {1}]", "if", "true | false (type bool)"),
        (
            "x: [for i in [1] if (*1|*2|3) {i}]",
            "if",
            "*1 | *2 | 3 (type int)",
        ),
    ] {
        let (mut rt, root) = compile(source).unwrap();
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(errors.len(), 1, "{source}");
        let err = &errors[0].err;
        assert!(err.is_incomplete(), "{source}");
        assert_eq!(err.msg, format!("unresolved disjunction {value}"));
        assert_eq!(err.pos.len(), 1);
        assert_eq!(err.pos[0].offset as usize, source.find(clause).unwrap());
    }
    ok(
        "x: [for i in (*[1]|[2]) if (*true|false) {i}]",
        r#"{"x":[1]}"#,
    );
}

#[test]
fn guard_type_error_points_to_the_failing_if_and_value() {
    let source = "n: 2\na: {if true if n {b:1}}";
    let (mut rt, root) = compile(source).unwrap();
    let errors = rt.export_json(root).unwrap_err();
    let positions = &errors[0].err.pos;
    assert_eq!(positions.len(), 2);
    assert_eq!(&source[positions[0].offset as usize..], "if n {b:1}}");
    assert_eq!(positions[1].offset, 3);
}

#[test]
fn guard_errors_preserve_the_selected_value_positions() {
    for (source, expected) in [
        ("x: [if ([1][0]) {1}]", &[4, 9][..]),
        ("x: [if (*1|2) {1}]", &[4, 9]),
        ("x: [if (*bool|1) {1}]", &[9]),
        ("x: [if (*[1]|[2]) {1}]", &[4]),
        ("a: {}\nx: [if a {1}]", &[10, 3]),
        ("a: [1]\na: [int]\nx: [if a {1}]", &[20, 3, 10]),
        ("a: int & >0\nx: [if a {1}]", &[16]),
    ] {
        let (mut rt, root) = compile(source).unwrap();
        let errors = rt.export_json(root).unwrap_err();
        let err = &errors.last().unwrap().err;
        let offsets: Vec<_> = err.pos.iter().map(|pos| pos.offset).collect();
        assert_eq!(offsets, expected, "{source}");
    }
}

#[test]
fn lookup_keeps_the_source_of_the_reference() {
    for operand in ["root.foo", r#"root["foo"]"#] {
        let source = format!("x~root: {{\nfoo: foo: 25 | 44\nfoo\nfoo: {operand}\n}}");
        let (mut rt, root) = compile(&source).unwrap();
        let errors = rt.export_json(root).unwrap_err();
        assert_eq!(
            errors[0].err.pos[0].offset as usize,
            source.rfind(operand).unwrap(),
            "{operand}"
        );
    }
}

#[test]
fn lookup_can_start_many_sibling_tasks() {
    let source = format!("_v: 1\n{}", "_v\n".repeat(512));
    ok(&source, "1");
}

#[test]
fn disjunction_reports_last_failure_for_each_right_term() {
    let (mut rt, root) = compile("x: (1 | 2) & (3 | 4)").unwrap();
    let errors = rt.export_json(root).unwrap_err();
    let err = &errors[0].err;
    assert_eq!(err.msg, "2 errors in empty disjunction:");
    assert_eq!(err.children.len(), 2);
    assert_eq!(err.children[0].msg, "conflicting values 3 and 2");
    assert_eq!(err.children[1].msg, "conflicting values 4 and 2");
    fails("x: (1 | 2) & (3 | _|_)", "2 errors in empty disjunction");
    fails(r#"x: (1 | error("prior")) & (3 | 4)"#, "prior");
    fails(r#"x: ((1 | error("inner")) & 3) | error("outer")"#, "outer");
    fails(
        "x: ((1 | 2) & 3) | (4 & 5)",
        "4 errors in empty disjunction",
    );
    fails(
        "x: ((1 | 2) & 3) | (4 & 5) | (6 & 7)",
        "2 errors in empty disjunction",
    );
}

#[test]
fn sanitize_keeps_go_input_positions_when_nested_errors_tie() {
    let source = r#"#A: {k:"a"|"b"|"c"|"d"|"e"}
#B: {k:"a"} | {k:"b"} | {k:"c"} | {k:"d"}
x: #A & {k:"f"}
x: string | #B"#;
    let (mut rt, root) = compile(source).unwrap();
    let errors = rt.export_json(root).unwrap_err();
    let children = &errors[0].err.children;
    let conflict = children
        .iter()
        .find(|e| e.msg == r#"conflicting values "c" and "f""#)
        .unwrap();
    let offset = source.find(r#"{k:"c"}"#).unwrap() + 3;
    assert!(
        conflict.pos.iter().any(|p| p.offset as usize == offset),
        "{conflict:?}"
    );
}

#[test]
fn conjunction_keeps_both_fatal_error_kinds() {
    let (mut rt, root) = compile(r#"x: error("custom") & _|_"#).unwrap();
    let errors = rt.export_json(root).unwrap_err();
    let err = &errors[0].err;
    assert_eq!(err.msg, "custom");
    assert_eq!(err.children.len(), 1);
    assert_eq!(
        err.children[0].msg,
        "explicit error (_|_ literal) in source"
    );
}

#[test]
fn field_reads_follow_forced_tasks_and_nested_operands() {
    // The first field forces the other tasks before their normal turn.
    let src = "result: nested.n * 2\nnested: n: base+1\nbase: 10\nother: 3";
    let (mut rt, root) = compile(src).unwrap();
    let mut plain = rt.clone();
    assert!(plain.finish_field_tracking().is_none());
    rt.begin_field_tracking(root);
    assert_eq!(
        rt.export_json(root).unwrap(),
        plain.export_json(root).unwrap()
    );
    assert_eq!(rt.stats(), plain.stats());
    let reads = rt.finish_field_tracking().unwrap();
    assert!(rt.finish_field_tracking().is_none());
    let [base, nested, result, other] =
        ["base", "nested", "result", "other"].map(|s| rt.string_label(s));
    assert!(reads.inputs(Some(nested)).any(|l| l == Some(base)));
    assert!(reads.inputs(Some(result)).any(|l| l == Some(nested)));
    assert_eq!(reads.affected([base]), Some([base, nested, result].into()));
    assert_eq!(reads.affected([other]), Some([other].into()));
}

#[test]
fn field_reads_include_absent_labels() {
    let (mut rt, root) = compile("result: self.missing").unwrap();
    rt.begin_field_tracking(root);
    assert!(rt.export_json(root).is_err());
    let reads = rt.finish_field_tracking().unwrap();
    let missing = rt.string_label("missing");
    let result = rt.string_label("result");
    assert!(reads.inputs(Some(result)).any(|l| l == Some(missing)));
    assert_eq!(reads.affected([missing]), Some([missing, result].into()));
}

#[test]
fn field_reads_follow_iteration_and_package_guards() {
    let src = "items: {}\nkeys: [for k, _ in items {k}]\nflag: false\nif flag {created: 1}";
    let (mut rt, root) = compile(src).unwrap();
    rt.begin_field_tracking(root);
    rt.export_json(root).unwrap();
    let reads = rt.finish_field_tracking().unwrap();
    let [items, keys, flag] = ["items", "keys", "flag"].map(|s| rt.string_label(s));
    assert_eq!(reads.affected([items]), Some([items, keys].into()));
    assert!(reads.inputs(None).any(|l| l == Some(flag)));
    assert_eq!(reads.affected([flag]), None);
}

#[test]
fn field_reads_of_the_root_include_new_labels() {
    let (mut rt, root) = compile("count: len(self)").unwrap();
    rt.begin_field_tracking(root);
    rt.eval(root);
    let reads = rt.finish_field_tracking().unwrap();
    let new = rt.string_label("newField");
    let count = rt.string_label("count");
    assert!(reads.inputs(Some(count)).any(|l| l.is_none()));
    assert_eq!(reads.affected([]), Some([].into()));
    assert_eq!(reads.affected([new]), Some([count, new].into()));
}

#[test]
fn field_reads_follow_let_bindings_and_cycles() {
    let (mut rt, root) = compile("let next = base + 1\nbase: 1\na: next\nb: next").unwrap();
    rt.begin_field_tracking(root);
    rt.export_json(root).unwrap();
    let reads = rt.finish_field_tracking().unwrap();
    let [base, next, a, b] = ["base", "next", "a", "b"].map(|s| rt.string_label(s));
    assert_eq!(reads.affected([base]), Some([base, next, a, b].into()));
    assert_eq!(reads.affected([next]), Some([next, a, b].into()));

    let (mut rt, root) = compile("a: b\nb: a\nc: 1").unwrap();
    rt.begin_field_tracking(root);
    rt.eval(root);
    let reads = rt.finish_field_tracking().unwrap();
    let [a, b] = ["a", "b"].map(|s| rt.string_label(s));
    assert_eq!(reads.affected([a]), Some([a, b].into()));
    assert_eq!(reads.affected([b]), Some([a, b].into()));
}

#[test]
fn field_reads_reuse_scalar_results_across_edits() {
    let src = "edit: 0\nbase: 10\nresult: base * 2\nchanged: edit + 1";
    let (mut rt, first) = compile(src).unwrap();
    let [edit, base, result] = ["edit", "base", "result"].map(|s| rt.string_label(s));
    rt.begin_field_tracking(first);
    let initial = rt.export_json(first).unwrap();
    let reads = rt.finish_field_tracking().unwrap();
    let second_src = src.replace("edit: 0", "edit: 10000");
    let second = compile_generation(&mut rt, &second_src, 1).unwrap();
    let mut cold = rt.clone();
    rt.begin_field_tracking(second);
    assert_eq!(
        rt.reuse_fields(first, second, &reads, [edit]),
        [base, result].into()
    );
    let second_json = rt.export_json(second).unwrap();
    assert_eq!(second_json, cold.export_json(second).unwrap());
    assert!(rt.stats().unifications < cold.stats().unifications);
    let reads = rt.finish_field_tracking().unwrap();
    let field = rt.lookup_path(second, &["result"]).unwrap();
    let cold_field = cold.lookup_path(second, &["result"]).unwrap();
    assert_eq!(rt.value_positions(field), cold.value_positions(cold_field));
    assert_eq!(rt.position(field).unwrap().file, 1);
    assert!(reads.inputs(Some(result)).any(|l| l == Some(base)));

    let third_src = second_src.replace("base: 10", "base: 20");
    let third = compile_generation(&mut rt, &third_src, 2).unwrap();
    rt.begin_field_tracking(third);
    let reused = rt.reuse_fields(second, third, &reads, [base]);
    assert!(reused.contains(&edit));
    assert!(!reused.contains(&result));
    assert_eq!(rt.export_json(third).unwrap(), export(&third_src).unwrap());
    assert_eq!(rt.export_json(first).unwrap(), initial);
    assert_eq!(rt.export_json(second).unwrap(), second_json);
}

#[test]
fn field_reads_do_not_reuse_partial_recordings_or_dynamic_roots() {
    let src = "a: 1\nb: a+1";
    let (mut rt, first) = compile(src).unwrap();
    rt.begin_field_tracking(first);
    let partial = rt.finish_field_tracking().unwrap();
    rt.export_json(first).unwrap();
    let second = compile_generation(&mut rt, src, 1).unwrap();
    rt.begin_field_tracking(second);
    assert!(rt.reuse_fields(first, second, &partial, []).is_empty());
    rt.export_json(second).unwrap();
    let reads = rt.finish_field_tracking().unwrap();
    let added = "a: 1\nb: a+1\nif true {b: 3}";
    let third = compile_generation(&mut rt, added, 2).unwrap();
    rt.begin_field_tracking(third);
    assert!(rt.reuse_fields(second, third, &reads, []).is_empty());
    assert!(rt.export_json(third).is_err());
}

#[test]
fn field_reads_rebase_positions_in_failed_consumers() {
    let (mut rt, first) = compile("input: 2\nbase: 1\nlimit: base+1\nv: limit & input").unwrap();
    rt.begin_field_tracking(first);
    rt.finalize(first);
    let reads = rt.finish_field_tracking().unwrap();
    let src = "input: 30000\nbase: 1\nlimit: base+1\nv: limit & input";
    let next = compile_generation(&mut rt, src, 1).unwrap();
    let mut cold = rt.clone();
    rt.begin_field_tracking(next);
    let [input, limit] = ["input", "limit"].map(|s| rt.string_label(s));
    assert!(
        rt.reuse_fields(first, next, &reads, [input])
            .contains(&limit)
    );
    let expected = cold.export_json(next).unwrap_err();
    let actual = rt.export_json(next).unwrap_err();
    assert_eq!(actual.len(), expected.len());
    assert_eq!(actual[0].err.msg, expected[0].err.msg);
    assert_eq!(actual[0].err.pos, expected[0].err.pos);
    assert!(actual[0].err.pos.iter().all(|p| p.file == 1));
}

#[test]
fn field_reads_track_the_limits_used_during_evaluation() {
    for max_list_len in [1, 3] {
        let limits = cuecue_eval::SizeLimits {
            max_list_len,
            ..Default::default()
        };
        let (mut rt, first) = compile("n: len([1, 2, 3])\npad: 0").unwrap();
        rt.set_size_limits(limits);
        rt.begin_field_tracking(first);
        rt.set_size_limits(cuecue_eval::SizeLimits {
            max_list_len: 3,
            ..Default::default()
        });
        assert_eq!(rt.export_json(first).unwrap(), r#"{"n":3,"pad":0}"#);
        let reads = rt.finish_field_tracking().unwrap();

        rt.set_size_limits(limits);
        let next = compile_generation(&mut rt, "n: len([1, 2, 3])\npad: 1", 1).unwrap();
        let [n, pad] = ["n", "pad"].map(|s| rt.string_label(s));
        rt.begin_field_tracking(next);
        let reused = rt.reuse_fields(first, next, &reads, [pad]);
        if max_list_len == 3 {
            assert!(reused.contains(&n));
            assert_eq!(rt.export_json(next).unwrap(), r#"{"n":3,"pad":1}"#);
        } else {
            assert!(!reused.contains(&n));
            assert!(rt.export_json(next).is_err());
            assert_eq!(rt.stop_reason(), Some("list length limit exceeded"));
        }
    }
}

#[test]
fn partial_field_lookup_keeps_the_error_origin_after_import() {
    for (input, visible) in [
        ("a: {v:1} & z.missing, z: {}", true),
        ("a: {v:1} & {}.missing", false),
    ] {
        let (mut src, root) = compile(input).unwrap();
        let a = src.lookup_path(root, &["a"]).unwrap();
        let a = src.resolved(a);
        // Place unrelated nodes at the original IDs in the destination.
        let (mut dst, other) = compile("unrelated: [1,2,3,4,5]").unwrap();
        dst.finalize(other);
        let copied = dst.import_values(&src, &[a], 1).roots[0];
        for (rt, value) in [(&mut src, a), (&mut dst, copied)] {
            let field = rt.lookup_path(value, &["v"]);
            assert_eq!(field.is_some(), visible, "{input}");
            if let Some(v) = field {
                assert_eq!(rt.export_json(v).unwrap(), "1");
            }
        }
    }
}
