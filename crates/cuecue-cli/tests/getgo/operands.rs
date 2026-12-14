// Compare each operand in the expression contexts that go/types prints differently.
pub(super) fn check_operand_diagnostics(
    check: impl Fn(&str, bool) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for x in [
        "[]int{1,2}",
        "[2]int{1,2}",
        "map[string]int{\"x\":1}",
        "struct{N int `json:\"x\"`}{1}",
        "(struct{N int; M bool}{1,true})",
        "(func(x int,y ...string)(a int,b string){return})",
        "&struct{A int;B int}{}",
        "([]int{1,2}[1:2:2])",
        "([]int{1,2}[1])",
        "(&[1]int{1})[0]",
        "(func(x int,y int)int{return x})(0,1)",
        "(func()int{return 2})()",
        "(1+2*3)",
        "len([]int{1,2})",
        "(interface{F(a int,b int) string})(nil)",
        "[]int{1 /* a */ ,2}",
    ] {
        for decl in [
            format!("var V={x}.bad"),
            format!("var V bool={x}"),
            format!("var V=make([]int,1,2,{x})"),
            format!("var V=1,{x}"),
        ] {
            check(&decl, false)?;
        }
        for stmt in [
            format!("_={x}.bad"),
            format!("var b bool={x};_=b"),
            format!("_=make([]int,1,2,{x})"),
        ] {
            check(&format!("var V=[...]any{{func(){{{stmt}}}}}"), false)?;
        }
    }

    for x in [
        "1<<512",
        "1<<999",
        "1.0<<999",
        "(1+0i)<<999",
        "(1<<999)+1",
        "1<<999+\"x\"",
        "uint8(255)+1",
        "1/0",
        "1.0<<2",
    ] {
        let valid = x == "1.0<<2";
        for decl in [
            format!("const V={x}"),
            format!("var V={x}"),
            format!("type A [{x}]int"),
        ] {
            check(&decl, valid)?;
        }
        for decl in [
            format!("var V bool={x}"),
            format!("var V=new({x})"),
            format!("var V=len({x})"),
            format!("const n={x};var V=len(n)"),
        ] {
            check(&decl, false)?;
        }
    }
    // A failed initializer can leave an explicitly typed constant in scope.
    for x in [
        "1/0",
        "uint8(255)+1",
        "1<<999+\"x\"",
        "missing",
        "len(1)",
        "[]int{}",
        "1<<999",
        "int(1<<90)",
    ] {
        for typ in ["", " int"] {
            for usage in ["=len(n)", "=n.bad", " bool=n", "=new(n)"] {
                check(&format!("const n{typ}={x};var V{usage}"), false)?;
            }
        }
    }
    check_literal_limits(check)
}

fn check_literal_limits(check: impl Fn(&str, bool) -> std::io::Result<()>) -> std::io::Result<()> {
    for len in [154, 155, 156, 10_000, 10_001] {
        check(
            &format!("var V=[...]any{{func(){{_={}}}}}", "9".repeat(len)),
            false,
        )?;
    }
    for suffix in ["", ".0", "i"] {
        check(
            &format!(
                "var V=[...]any{{func(){{_={}{suffix}}}}}",
                "1".repeat(10_001)
            ),
            false,
        )?;
    }
    check(&format!("var V error=0x{}", "f".repeat(129)), false)?;
    for expr in [
        "1<<(512-iota)",
        "1<<(511+iota)",
        "1/(1-iota)",
        "1/iota",
        "uint8(iota-1)",
        "uint8(255+iota)",
    ] {
        for name in ["a", "b", "c"] {
            check(&format!("const(a={expr};b;c);var V=len({name})"), false)?;
        }
    }
    for decl in [
        "var V=1e9999999999999999999999",
        "const(a=0x1p9999999999999999999999;b);var V=len(b)",
        "var V=[...]any{func(){_=1e9999999999999999999999i}}",
        "const a=1<<512;var V=[...]any{func(){_=a;_=len(a)}}",
        "const(a=0;b=1/(1-iota));var V=[...]any{func(){_=b}}",
        "const(a=1/(1-iota);b);var V=[...]any{func(){_=len(b)}}",
    ] {
        check(decl, false)?;
    }
    for (literal, valid) in [
        ("0e2147483648", true),
        ("1e2147483647", false),
        ("1e-2147483649", true),
        ("1e-2147483650", false),
        ("1e999999999", false),
        ("0x1p2147483647", false),
        ("0x1p-2147483649", false),
        ("0x1p-2147483650", false),
        ("0e9999999999999999999999", false),
        ("0x0p9223372036854775807", true),
        ("1e-999999999", true),
        ("1e646456993", false),
        ("1e646456992", false),
        ("1e-500", true),
        ("1e-9999", true),
        ("0x1p-2000", true),
        ("0x1p-2147483648", true),
        ("0x1p-2147483647", true),
        ("1e-646456993", true),
        ("1e-646456994", true),
        ("1e-646456995", true),
    ] {
        check(&format!("var V={literal}"), valid)?;
    }
    for digits in [127, 128] {
        check(
            &format!("var V=[...]any{{func(){{_=0x1{}}}}}", "0".repeat(digits)),
            false,
        )?;
    }
    Ok(())
}

pub(super) fn check_new_operands(
    minor: u32,
    check: impl Fn(&str, bool) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for x in [
        "1",
        "1.0",
        "true",
        "\"a\"",
        "'a'",
        "1i",
        "uint8(1)",
        "[]int{}",
        "map[int]int{}",
        "[2]int{}",
        "[...]int{2:1}",
        "struct{N int}{1}",
        "func()int{return 1}",
        "new(1)",
        "&[1]int{1}",
        "make(chan int)",
        "recover()",
        "1==1",
        "len(\"abc\")",
        "complex(1,2)",
        "max(1,2)",
        "1<<80",
        "nil",
    ] {
        for stmt in [format!("_=new({x}).bad"), format!("_=(*new({x})).bad")] {
            check(&format!("var V=[...]any{{func(){{{stmt}}}}}"), false)?;
        }
        check(
            &format!("var V=[...]any{{func(){{var v bool=*new({x});_=v}}}}"),
            minor >= 26 && matches!(x, "true" | "1==1"),
        )?;
    }
    for decl in [
        "type A[T any] [2]T;var a A[uint32];",
        "type A[T any] [2]T;type B[T any] A[T];var a B[uint32];",
        "type A[T any] [2]T;type B[U any] A[U];var a B[uint32];",
        "type A[T any] [2]T;var a A[A[uint16]];",
        "type A[T any] struct{V T};var a A[uint64];",
        "type A[T any] struct{V T};type B[T any] A[T];var a B[uint64];",
        "type A[T any] struct{V T};type B[T any] struct{A[T]};var a B[uint64];",
    ] {
        for x in [
            "a",
            "*new(a)",
            "*new(&a)",
            "**new(&a)",
            "*(&a)",
            "*new(*(&a))",
        ] {
            check(
                &format!(
                    "import \"unsafe\";var V=[...]any{{func(){{{decl}const n=unsafe.Sizeof({x});var b [n]int;_=b[8]}}}}"
                ),
                false,
            )?;
        }
    }
    for &(decl, since) in NEW_CASES {
        check(decl, since != 0 && minor >= since)?;
    }
    Ok(())
}

// The second field is the first tested Go version that accepts the
// declaration. Zero denotes a diagnostic in both versions.
const NEW_CASES: &[(&str, u32)] = &[
    (
        "import \"unsafe\";var V=[...]any{func(){type T int32;const size=unsafe.Sizeof(*new(*T));var a [8]byte=[size]byte{};_=a}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type T int32;const size=unsafe.Sizeof(**new(*T));var a [4]byte=[size]byte{};_=a}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [3]int;const n=unsafe.Sizeof(*new(*A));_=n}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [3]int;const n=unsafe.Sizeof(**new(*A));_=n}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A[T any] [3]T;const n=unsafe.Sizeof(*new(*A[int]));_=n}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [1<<62]int64;var a A;_=unsafe.Sizeof(a)}}",
        0,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){var a [1<<62]int64;const n=unsafe.Sizeof(a)}}",
        0,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [3]int; var a A;const n=unsafe.Sizeof(a);var x [n]int;_=x[24]}}",
        0,
    ),
    (
        "import \"unsafe\";type P int;var V=[...]any{func(){var P *int32;const size=unsafe.Sizeof(*new(*P));var a [4]byte=[size]byte{};_=a}}",
        26,
    ),
    (
        "var V=[...]any{func(){type A[T any] [2]T;var a A[int];_=new(a)[2]}}",
        0,
    ),
    (
        "var V=[...]any{func(){type A[T any] [2]T;_=(*new(A[int]{}))[2]}}",
        0,
    ),
    ("var V=[...]any{func(){var x uint;_=new(1.0<<x)}}", 0),
    ("var V=[...]any{func(){var x uint;_=new((1<<x)+1.5)}}", 0),
    ("var V=[...]any{func(){var p *[2]int;_=new(*p)[2]}}", 0),
    ("var V=[...]any{func(){type N int;var n N;_=new(n).bad}}", 0),
    (
        "var V=[...]any{func(){var x struct{A int};_=new(struct{A int}(x)).Bad}}",
        0,
    ),
    (
        "var V=[...]any{func(){var x struct{A int};var p *int=new(struct{A int}(x));_=p}}",
        0,
    ),
    ("var V=[...]any{func(){_=new((len))}}", 0),
    ("var V=[...]any{func(){type nil int;_=new(nil).bad}}", 0),
    ("var V=[...]any{func(){var nil int;_=new(nil).bad}}", 0),
    (
        "func F[T any](T)T{panic(0)};var V=[...]any{func(){_=(*new(F[int]))(\"x\")}}",
        0,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A[T any] [2]T;type B[T any] [unsafe.Sizeof(A[int]{})]T;var b B[byte];_=b[16]}}",
        0,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A[T any] [2]T;type B[U any] [unsafe.Sizeof(A[int]{})]U;var b B[byte];_=b[16]}}",
        0,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A[T any] struct{V T};type B[T any] [unsafe.Sizeof(A[int]{})]T}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A[T any] [2]T;type B[T any] [unsafe.Alignof(A[int]{})]T}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [3]int;type B[T any] [unsafe.Sizeof(A{})]T}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A[T any] [2]T;type B[T any] [unsafe.Sizeof(A[T]{})]T}}",
        0,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [3]int;const n=unsafe.Sizeof(*new((*A)));_=n}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [3]int;const n=unsafe.Sizeof(**new((*A)));_=n}}",
        25,
    ),
    (
        "import \"unsafe\";var V=[...]any{func(){type A [1<<62]int64;var a A;_=unsafe.Sizeof((a))}}",
        0,
    ),
    ("var V=[...]any{func(){var a *int;_=new(*a).bad}}", 0),
    ("var V=[...]any{func(){var a *int;_=new(&a).bad}}", 0),
    ("var V=[...]any{func(){var a *int;_=new(&*a).bad}}", 0),
    ("var V=[...]any{func(){var a [3]int;_=new(a)[3]}}", 0),
    ("var V=[...]any{func(){var a [3]int;_=new(a)[:4]}}", 0),
    ("var V=[...]any{func(){var a [3]int;_=new(a)[:1:4]}}", 0),
    ("var V=[...]any{func(){var a [3]int;_=new(a)[0:3:2]}}", 0),
    ("var V=[...]any{func(){var a [3]int;_=new(a)[-1]}}", 0),
    ("var V=[...]any{func(){var a [3]int;_=new(a)[:]}}", 26),
    ("var V=[...]any{func(){_=new(map[int]int{1:2})[0]}}", 0),
    (
        "var V=[...]any{func(){var x uint;var a *int8=new(1<<x);_=a}}",
        0,
    ),
    ("var V=[...]any{func(){_=new(1.0/0.0)}}", 0),
    ("var V=[...]any{func(){_=new(1/0)}}", 0),
    ("var V=[...]any{func(){_=new(1<<-1)}}", 0),
    ("var V=[...]any{func(){_=new(1<<999)}}", 0),
    ("var V=[...]any{func(){_=new(1<<1025)}}", 0),
    ("var V=[...]any{func(){_=new((func(){})())}}", 0),
    (
        "var V=[...]any{func(){_=new((func()(int,int){return 1,2})())}}",
        0,
    ),
    (
        "var V=[...]any{func(){_=new(func(a int,b int)int{return a}).bad}}",
        0,
    ),
    ("var V=[...]any{func(){_=new(1)(true)}}", 0),
    ("var V=[...]any{func(){_=new(1).(bool)}}", 0),
    ("var V=[...]any{func(){_=new(1)+2}}", 0),
    ("var V=[...]any{func(){_=*new(1)+\"x\"}}", 0),
    (
        "var V=[...]any{func(){var a interface{};_=new(a.(bool)).bad}}",
        0,
    ),
    (
        "var V=[...]any{func(){var m map[int]string;_=new(m[0]).bad}}",
        0,
    ),
    ("var V=[...]any{func(){var c chan int;_=new(<-c).bad}}", 0),
    ("var V=[...]any{func(){var z any;_=new(z).bad}}", 0),
    ("var V=[...]any{func(){_=new((struct{A int}{})).bad}}", 0),
    ("var V=[...]any{func(){_=new(unsafe.Sizeof(1))}}", 0),
    ("var V=[...]any{func(){_=new(print)}}", 0),
    ("var V=[...]any{func(){_=new((println))}}", 0),
    ("var V=[...]any{func(){_=new(1+2*3).bad}}", 0),
];
