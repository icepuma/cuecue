//! Parser unit tests. ASTs are compared as compact S-expressions.

use crate::ast::*;
use crate::{FileId, ParseOptions, parse_expr, parse_file, parse_file_with};
use std::fmt::Write;

#[test]
fn expression_uses_the_same_default_experiments_as_a_file() {
    let src = "  a.b[0]\n";
    let parsed = parse_expr(src, FileId(3));
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics);
    let ast = parsed.ast;
    assert_eq!(ast.file_start(), 2);
    assert_eq!(
        ast.experiments(),
        parse_file(src, FileId(3)).ast.experiments()
    );
    assert!(ast.alias_v2());
    assert!(matches!(
        ast[ast.file.decls],
        [Decl::Embed(expr)] if ast[expr].span.text(src) == "a.b[0]"
    ));
}

#[test]
fn expression_rejects_trailing_tokens() {
    for (src, message) in [
        ("a,", "expected 'EOF', found ','"),
        ("a: 1", "expected 'EOF', found ':'"),
        ("a.b\nc", "expected 'EOF', found 'IDENT' c"),
    ] {
        let parsed = parse_expr(src, FileId(3));
        assert_eq!(parsed.diagnostics.len(), 1, "{src}");
        assert_eq!(parsed.diagnostics[0].file, FileId(3));
        assert_eq!(parsed.diagnostics[0].message, message, "{src}");
    }
}

#[test]
fn diagnostic_origins_preserve_scanner_and_parser_positions() {
    use super::DiagnosticOrigin::{Experiments, InsertedComma, Scanner, Token};

    for (src, origin) in [
        ("x: %", Scanner),
        ("package", InsertedComma),
        ("x: [1", Token { has_comma: false }),
        ("x: [1, // comment\n", Token { has_comma: true }),
        (
            "@experiment(unknown)\nx: 1",
            Experiments("unknown experiment \"unknown\"".into()),
        ),
    ] {
        let parsed = parse_file(src, FileId(0));
        assert_eq!(parsed.diagnostics.len(), 1, "{src}");
        assert_eq!(parsed.diagnostic_origins, [origin], "{src}");
    }

    let parsed = parse_file("x: ,\ny: %", FileId(0));
    assert_eq!(
        parsed.diagnostic_origins,
        [Token { has_comma: false }, Scanner]
    );
}

struct Dump<'a> {
    ast: &'a Ast,
    src: &'a str,
    out: String,
}

impl Dump<'_> {
    fn ident(&mut self, i: Ident) {
        self.out.push_str(self.ast.name(i.name));
    }

    fn label(&mut self, l: Label) {
        match l {
            Label::Ident(i) => self.ident(i),
            Label::String(e) => self.expr(e),
            Label::Dynamic(e) => {
                self.out.push('(');
                self.expr(e);
                self.out.push(')');
            }
            Label::Pattern(e) => {
                self.out.push('[');
                self.expr(e);
                self.out.push(']');
            }
            _ => self.out.push_str("BADLABEL"),
        }
    }

    fn decls(&mut self, s: Slice<Decl>) {
        for (i, d) in self.ast[s].iter().enumerate() {
            if i > 0 {
                self.out.push(' ');
            }
            self.decl(*d);
        }
    }

    fn decl(&mut self, d: Decl) {
        match d {
            Decl::Field(f) => {
                if let Some(a) = f.alias {
                    self.ident(a);
                    self.out.push('=');
                }
                self.label(f.label);
                if let Some(a) = f.postfix_alias {
                    self.out.push('~');
                    if let Some(l) = a.label {
                        self.ident(l);
                        self.out.push(',');
                    }
                    self.ident(a.field);
                }
                self.out.push_str(match f.constraint {
                    Constraint::Regular => "",
                    Constraint::Optional => "?",
                    Constraint::Required => "!",
                });
                self.out.push_str(": ");
                self.expr(f.value);
                for a in &self.ast[f.attrs] {
                    let _ = write!(self.out, " {}", a.span.text(self.src));
                }
            }
            Decl::Embed(e) => {
                self.out.push_str("(embed ");
                self.expr(e);
                self.out.push(')');
            }
            Decl::Let { ident, expr, .. } => {
                self.out.push_str("(let ");
                self.ident(ident);
                self.out.push(' ');
                self.expr(expr);
                self.out.push(')');
            }
            Decl::Comprehension(e) => self.expr(e),
            Decl::Ellipsis(_) => self.out.push_str("..."),
            Decl::Attribute(a) => self.out.push_str(a.span.text(self.src)),
            _ => self.out.push_str("BADDECL"),
        }
    }

    fn list(&mut self, head: &str, ids: &[ExprId]) {
        let _ = write!(self.out, "({head}");
        for &e in ids {
            self.out.push(' ');
            self.expr(e);
        }
        self.out.push(')');
    }

    #[allow(clippy::too_many_lines)]
    fn expr(&mut self, id: ExprId) {
        let e = self.ast[id];
        match e.kind {
            ExprKind::Bad => self.out.push_str("BAD"),
            ExprKind::Bottom
            | ExprKind::Null
            | ExprKind::Bool(_)
            | ExprKind::Int
            | ExprKind::Float
            | ExprKind::String => self.out.push_str(e.span.text(self.src)),
            ExprKind::Ident(s) => self.out.push_str(self.ast.name(s)),
            ExprKind::Interpolation { exprs, .. } => self.list("interp", &self.ast[exprs]),
            ExprKind::Struct { decls, closed } => {
                self.out.push_str(if closed { "#{" } else { "{" });
                self.decls(decls);
                self.out.push('}');
            }
            ExprKind::List { elems, closed } => {
                self.list(if closed { "#list" } else { "list" }, &self.ast[elems]);
            }
            ExprKind::Comprehension(c) => {
                self.out.push_str("(comp");
                for cl in &self.ast[c.clauses] {
                    self.out.push(' ');
                    match *cl {
                        Clause::For {
                            key, value, source, ..
                        } => {
                            self.out.push_str("(for ");
                            if let Some(k) = key {
                                self.ident(k);
                                self.out.push(',');
                            }
                            self.ident(value);
                            self.out.push(' ');
                            self.expr(source);
                            self.out.push(')');
                        }
                        Clause::If { condition, .. } => {
                            self.out.push_str("(if ");
                            self.expr(condition);
                            self.out.push(')');
                        }
                        Clause::Let { ident, expr, .. } => {
                            self.out.push_str("(let ");
                            self.ident(ident);
                            self.out.push(' ');
                            self.expr(expr);
                            self.out.push(')');
                        }
                        Clause::Try { binding, .. } => {
                            self.out.push_str("(try");
                            if let Some((i, e)) = binding {
                                self.out.push(' ');
                                self.ident(i);
                                self.out.push(' ');
                                self.expr(e);
                            }
                            self.out.push(')');
                        }
                    }
                }
                self.out.push(' ');
                self.expr(c.value);
                if let Some(f) = c.fallback {
                    self.out.push_str(" else ");
                    self.expr(f);
                }
                self.out.push(')');
            }
            ExprKind::Ellipsis(t) => {
                self.out.push_str("...");
                if let Some(t) = t {
                    self.expr(t);
                }
            }
            ExprKind::Paren(x) => self.list("paren", &[x]),
            ExprKind::Selector { x, sel, .. } => {
                self.out.push_str("(sel ");
                self.expr(x);
                self.out.push(' ');
                self.ident(sel);
                self.out.push(')');
            }
            ExprKind::Index { x, index } => self.list("index", &[x, index]),
            ExprKind::Slice { x, lo, hi } => {
                let v: Vec<_> = [Some(x), lo, hi].into_iter().flatten().collect();
                self.list("slice", &v);
            }
            ExprKind::Call {
                func,
                args,
                partial,
            } => {
                self.out.push_str("(call ");
                self.expr(func);
                for a in &self.ast[args] {
                    self.out.push(' ');
                    if let Some(l) = a.label {
                        self.ident(l);
                        self.out.push(':');
                    }
                    self.expr(a.value);
                }
                if partial {
                    self.out.push_str(" ...");
                }
                self.out.push(')');
            }
            ExprKind::Unary { op, x } => self.list(&format!("{op:?}"), &[x]),
            ExprKind::Binary { op, x, y } => self.list(&format!("{op:?}"), &[x, y]),
            ExprKind::Optional(x) => self.list("?", &[x]),
            ExprKind::Open(x) => self.list("open", &[x]),
            ExprKind::Alias { ident, expr } => {
                self.ident(ident);
                self.out.push('=');
                self.expr(expr);
            }
            ExprKind::Func(f) => {
                self.out.push_str("(func");
                for p in &self.ast[f.params] {
                    self.out.push(' ');
                    if let Some(l) = p.label {
                        self.ident(l);
                        self.out.push(':');
                    }
                    self.expr(p.value);
                }
                if let Some(r) = f.ret {
                    self.out.push_str(" -> ");
                    self.expr(r);
                }
                if let Some(b) = f.body {
                    self.out.push_str(" : ");
                    self.expr(b);
                }
                self.out.push(')');
            }
        }
    }
}

fn dump_with(src: &str, opts: &ParseOptions) -> String {
    let r = parse_file_with(src, FileId(0), opts);
    assert!(r.diagnostics.is_empty(), "{src:?}: {:?}", r.diagnostics);
    let mut d = Dump {
        ast: &r.ast,
        src,
        out: String::new(),
    };
    d.decls(r.ast.file.decls);
    d.out
}

fn dump(src: &str) -> String {
    dump_with(src, &ParseOptions::default())
}

fn errors(src: &str) -> Vec<String> {
    parse_file(src, FileId(0))
        .diagnostics
        .into_iter()
        .map(|d| d.message)
        .collect()
}

#[test]
fn operator_precedence() {
    assert_eq!(
        dump("a: 1 + 2 * 3 | *4 & 5"),
        "a: (Or (Add 1 (Mul 2 3)) (And (Default 4) 5))"
    );
    assert_eq!(
        dump("a: x || y && !z == w"),
        "a: (LOr x (LAnd y (Eql (Not z) w)))"
    );
    assert_eq!(
        dump("a: >=0 & <10 & !=5 & =~\"x\" & !~\"y\" & -1 & +2"),
        "a: (And (And (And (And (And (And (Geq 0) (Lss 10)) (Neq 5)) (Mat \"x\")) (NMat \"y\")) (Neg 1)) (Pos 2))"
    );
    assert_eq!(
        dump("a: (1 + 2) / 3 - 4"),
        "a: (Sub (Quo (paren (Add 1 2)) 3) 4)"
    );
    assert_eq!(dump("a: ==[1]"), "a: (Eql (list 1))");
}

#[test]
fn labels() {
    assert_eq!(
        dump("a: 1, \"b-c\": 2, (x): 3, [string]: 4, d?: 5, e!: 6, #D: 7, _h: 8, _#hd: 9"),
        "a: 1 \"b-c\": 2 (x): 3 [string]: 4 d?: 5 e!: 6 #D: 7 _h: 8 _#hd: 9"
    );
    assert_eq!(
        dump("if: 1, for: 2, let: 3, null: 4, true: 5, in: 6, func: 7, \"\\(x)\": 8"),
        "if: 1 for: 2 let: 3 null: 4 true: 5 in: 6 func: 7 (interp x): 8"
    );
    assert_eq!(dump("a: b: c?: 1 @x(y)"), "a: {b: {c?: 1 @x(y)}}");
    assert_eq!(
        dump("a~X: 1, b~(K,V): 2, [x]~Y: 3"),
        "a~X: 1 b~K,V: 2 [x]~Y: 3"
    );
    assert_eq!(dump("$x: 1, a: $x"), "$x: 1 a: $x");
}

#[test]
fn declarations() {
    assert_eq!(
        dump("x\n{a: 1}\nlet y = 2\n...\n@attr(z)\n\"s\""),
        "(embed x) (embed {a: 1}) (let y 2) ... @attr(z) (embed \"s\")"
    );
    assert_eq!(
        dump("for k, v in x if k != \"a\" let y = v { (k): y }"),
        "(comp (for k,v x) (if (Neq k \"a\")) (let y v) {(k): y})"
    );
    assert_eq!(dump("a: {...}"), "a: {...}");
}

#[test]
fn expressions() {
    assert_eq!(
        dump("a: [1, ...int], b: [for x in y {x}], c: [...], d: []"),
        "a: (list 1 ...int) b: (list (comp (for x y) {(embed x)})) c: (list ...) d: (list)"
    );
    assert_eq!(
        dump("a: x.y.\"z\".if, b: x[0], c: x[1:2], d: x[:], e: len(x, y), f: x?.y"),
        "a: (sel (sel (sel x y) \"z\") if) b: (index x 0) c: (slice x 1 2) d: (slice x) e: (call len x y) f: (sel (? x) y)"
    );
    assert_eq!(
        dump(
            "a: \"x\\(b + 1)y\\(c)\", b: _|_, c: null, d: true, e: 1.5e3, f: 0x1F, g: 1Ki, h: 'b'"
        ),
        "a: (interp (Add b 1) c) b: _|_ c: null d: true e: 1.5e3 f: 0x1F g: 1Ki h: 'b'"
    );
    assert_eq!(dump("a: x..."), "a: (open x)");
    assert_eq!(
        dump("a: #\"\\#(x)\"#, b: \"\"\"\n\t\\(y)\n\t\"\"\""),
        "a: (interp x) b: (interp y)"
    );
}

#[test]
fn file_preamble() {
    let src = "// doc\n@extern(go)\npackage foo\n\n@a()\nimport (\n\t\"strings\"\n\tx \"a.b/c:d\"\n)\nimport \"list\"\nz: 1\n";
    let r = parse_file(src, FileId(0));
    assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
    let ast = &r.ast;
    assert_eq!(ast.file_start(), 7);
    assert_eq!(ast.file.package.map(|p| ast.name(p.name)), Some("foo"));
    let attrs: Vec<_> = ast[ast.file.attrs].iter().map(|a| a.name(src)).collect();
    assert_eq!(attrs, ["extern", "a"]);
    let imports: Vec<_> = ast[ast.file.imports]
        .iter()
        .map(|i| (i.name.map(|n| ast.name(n.name)), i.path.text(src)))
        .collect();
    assert_eq!(
        imports,
        [
            (None, "\"strings\""),
            (Some("x"), "\"a.b/c:d\""),
            (None, "\"list\"")
        ]
    );
    assert_eq!(ast.file.decls.len, 1);
}

#[test]
fn language_versions() {
    // Old-style aliases: rejected as of v0.18.0, accepted before.
    assert_eq!(
        errors("X=a: 1"),
        [
            "old-style alias syntax (=) is not allowed as of language version v0.18.0; use postfix syntax (~X or ~(K,V))"
        ]
    );
    assert_eq!(
        dump("@version(v0.17.0)\nX=a: 1, b: Y=c, [Z=string]: 1"),
        "X=a: 1 b: Y=c [Z=string]: 1"
    );
    assert_eq!(
        dump_with("X=a: 1", &ParseOptions::default().with_version("v0.17.0")),
        "X=a: 1"
    );
    // v0.17.0 has neither postfix aliases nor postfix `...`.
    assert_eq!(
        errors("@version(v0.17.0)\na~X: 1"),
        ["postfix alias syntax requires language version v0.18.0 or @experiment(aliasv2)"]
    );
    assert_eq!(errors("@version(v0.19.0)\n").len(), 1);
    assert_eq!(
        errors("a: 1\n@version(v0.17.0)\n"),
        [
            "@version must be the first file attribute, before the package clause, any @experiment attribute, and any declaration"
        ]
    );
}

#[test]
fn experiments() {
    assert_eq!(
        dump("@experiment(try)\na: {try x = y? {b: x}}, c: {if x {} else {}}"),
        "a: {(comp (try x (? y)) {b: x})} c: {(comp (if x) {} else {})}"
    );
    assert_eq!(
        dump("@experiment(functions)\nf: func(a: int, b: int) -> int: a + b, g: f(a: 1, ...)"),
        "f: (func a:int b:int -> int : (Add a b)) g: (call f a:1 ...)"
    );
    assert_eq!(
        dump("@experiment(openlists)\na: #[1], b: #{c: 1}"),
        "a: (#list 1) b: #{c: 1}"
    );
    assert_eq!(
        errors("a: #{}"),
        ["closed literals require @experiment(openlists)"]
    );
    assert_eq!(
        errors("a: {if x {} else {}}"),
        ["else requires @experiment(try)"]
    );
    assert_eq!(
        errors("f: func(a: int) -> int: a"),
        ["function syntax requires @experiment(functions)"]
    );
    assert_eq!(errors("@experiment(nope)\n").len(), 1);
}

#[test]
fn syntax_errors() {
    assert_eq!(
        errors("{ bad syntax\n"),
        ["expected label or ':', found 'IDENT' syntax"]
    );
    assert_eq!(errors("a: "), ["expected operand, found 'EOF'"]);
    assert_eq!(errors("a: (1"), ["expected ')', found newline"]);
    assert_eq!(errors("a: 1 b: 2"), ["missing ',' in struct literal"]);
    assert_eq!(
        errors("[string]?: 1"),
        ["pattern constraint cannot be marked optional"]
    );
    assert_eq!(
        errors("__x: 1"),
        ["identifiers starting with '__' are reserved"]
    );
    assert_eq!(errors("import \"a b\""), ["invalid import path: \"a b\""]);
    assert_eq!(
        errors("a: [1, 2]: 3"),
        ["square bracket must have exactly one element"]
    );
}

#[test]
fn error_recovery() {
    let src = "a: 1\nb: ]\nc: {d: 1 x}\ne: 3\n";
    let r = parse_file(src, FileId(0));
    // Like Go, recovery from a bad operand skips to the end of the file (see `sync_expr`).
    assert_eq!(r.diagnostics.len(), 1, "{:?}", r.diagnostics);
    assert_eq!(r.diagnostics[0].span.start, 8);
    let names: Vec<_> = r.ast[r.ast.file.decls]
        .iter()
        .filter_map(|d| match d {
            Decl::Field(f) => match f.label {
                Label::Ident(i) => Some(r.ast.name(i.name)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(names, ["a", "b"]);
}

#[test]
fn deep_nesting_is_rejected_without_overflow() {
    // Run on a thread with the default 2 MiB test stack.
    let h = std::thread::spawn(|| {
        for open in [
            "[",
            "(",
            "{a:",
            "-",
            "x[",
            "for x in y {",
            "[if x {",
            "#{",
            "\"\\(",
        ] {
            let src = open.repeat(100_000);
            let r = parse_file(&src, FileId(0));
            assert_ne!(r.diagnostics, []);
        }
    });
    assert!(h.join().is_ok());
}

/// Go's `TestNestingDepthLimit` (`cue/parser/parser_test.go`).
#[test]
fn nesting_depth_limit_like_go() {
    let h = std::thread::spawn(|| {
        let (nest, chain) = (10_000, 100_000);
        for (open, close, depth, err) in [
            ("[", "]", nest + 1, true),
            ("{a:", "}", nest + 1, true),
            ("(", ")", nest + 1, true),
            ("!", "", nest + 1, true),
            ("len(", ")", nest + 1, true),
            ("len(", ")", nest - 100, false),
            ("(", ")", nest - 100, false),
            ("func(", ")", nest - 100, false),
            ("a: ", "", nest + 1, false),
            ("1+", "", nest + 1, false),
            ("", "[0]", nest + 1, false),
            ("a: ", "", chain + 1, true),
            ("1+", "", chain + 1, true),
            ("", "[0]", chain + 1, true),
        ] {
            let src = format!("{}1{}", open.repeat(depth), close.repeat(depth));
            let d = parse_file(&src, FileId(0)).diagnostics;
            assert_eq!(!d.is_empty(), err, "{open:?} x {depth}: {d:?}");
            if err {
                let limit = if depth > chain { chain } else { nest };
                let want = format!("nesting depth of {limit}");
                assert!(d[0].message.contains(&want), "{open:?}: {d:?}");
            }
        }
        // Comprehensions are not counted, like Go; they only need stack.
        let src = format!(
            "y: [1]\nx: {{{}a: 1{}}}\n",
            "for x in y {".repeat(30_000),
            "}".repeat(30_000)
        );
        assert_eq!(parse_file(&src, FileId(0)).diagnostics, []);
    });
    assert!(h.join().is_ok());
}

#[test]
fn imports_only() {
    let opts = ParseOptions::default().with_imports_only();
    // The body is not parsed: syntax the version rejects there is no error.
    let src = "package foo\n\nimport \"strings\"\n\nfoo: X={\n\ti: X.a\n}\n";
    let r = parse_file_with(src, FileId(0), &opts);
    assert_eq!(r.diagnostics, []);
    assert_eq!(r.ast.file.package.map(|p| r.ast.name(p.name)), Some("foo"));
    assert_eq!(r.ast.file.imports.len, 1);
    assert!(r.ast.file.decls.is_empty());
    assert!(!parse_file(src, FileId(0)).is_ok());
    // An error in the header still is one.
    assert!(!parse_file_with("package 1\n", FileId(0), &opts).is_ok());
}

#[test]
fn scope_errors() {
    // Go's `ParseFile` runs `astutil.Resolve`, whose errors are parse errors.
    assert_eq!(
        errors("let f = 1\nf: 2"),
        ["cannot have both alias and field with name \"f\" in same scope"]
    );
    assert_eq!(
        errors("a: {\n\tlet X = 1\n\tlet X = 2\n\tv: X\n}"),
        ["alias \"X\" redeclared in same scope"]
    );
    assert_eq!(errors("let f = 1\ng: f"), Vec::<String>::new());
}

#[test]
fn byte_input_preserves_utf8_and_bom_rules() {
    let parse =
        |src: &'static [u8]| super::parse_file_bytes_with(src, FileId(7), &ParseOptions::default());
    let (_, file) = parse("\u{feff}a: \"�\"".as_bytes()).expect("well-formed UTF-8");
    assert!(file.is_ok());
    assert_eq!(file.ast.file_start(), 3);
    let (_, misplaced) = parse("//\u{feff}".as_bytes()).expect("well-formed UTF-8");
    assert_eq!(misplaced.diagnostics[0].span.start, 2);
    assert_eq!(misplaced.diagnostics[0].message, "illegal byte order mark");
    for src in [b"\xff\xfea\0", b"\xfe\xff\0a"] {
        let errors = parse(src).expect_err("malformed UTF-8");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].span, crate::Span::default());
        assert_eq!(errors[0].message, "illegal UTF-8 encoding (got UTF-16)");
    }
}

#[test]
fn malformed_utf8_in_strings_and_comments_keeps_byte_offsets() {
    let src = b"a: \"\xc3\xa9\xff\"\nb: \"\x80\"\n// \xef\xbf\xbd\xf0\x90\x90\n// \xff";
    let errors = super::parse_file_bytes_with(src, FileId(7), &ParseOptions::default())
        .expect_err("malformed UTF-8");
    let map = crate::SourceMap::from_bytes(src);
    assert_eq!(errors.len(), 4);
    for (d, (line, col)) in errors.iter().zip([(1, 7), (2, 5), (3, 7), (4, 4)]) {
        assert_eq!(d.file, FileId(7));
        assert_eq!(d.message, "illegal UTF-8 encoding");
        assert_eq!(map.line_col(d.span.start), crate::LineCol { line, col });
    }
}
