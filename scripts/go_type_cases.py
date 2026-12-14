"""Go declarations for the G4 comparisons in parity_gaps.py."""

from itertools import product


def _assignments():
    """Compare embedded fields, method promotion and interface satisfaction."""
    for fields in ["E", "*E", "E; N int", "*E; N int", 'E `json:"e"`', "I", "F", "F;E"]:
        raw = f"struct{{{fields}}}"
        setup = (
            "type E struct{V int};type I interface{M()};type F=E;"
            f"type A {raw};type B {raw};type T=A;"
        )
        for src, dst in [("A", "B"), ("A", "T"), ("A", raw), (raw, "A"), ("T", "A")]:
            yield setup + f"var a {src};var X {dst}=a"

    # Embedding changes field identity. An alias can also change the field name.
    for left, right in [
        ("E", "E E"), ("E", "F"), ("F", "F E"), ("E", "*E"),
        ("E", 'E `json:"e"`'), ("E;N int", "N int;E"), ("E", "A"), ("E;F", "F;E"),
    ]:
        yield (
            "type E struct{A int};type F=E;type A E;"
            f"var a struct{{{left}}};var X struct{{{right}}}=a"
        )

    for receiver in ["E", "*E"]:
        setup = (
            f"type E struct{{}};func ({receiver}) M() int{{return 1}};"
            "type F=E;type A E;type V struct{E};type P struct{*E};"
            "type N struct{V};type J struct{E int};"
        )
        sources = ["E", "*E", "F", "*F", "A", "*A", "V", "*V", "P", "*P", "N", "*N", "J"]
        targets = ["interface{M()int}", "interface{M()string}", "interface{N()}"]
        for src, dst in product(sources, targets):
            yield setup + f"var a {src};var X {dst}=a"

    interfaces = (
        "type I interface{F(int)bool}; type J interface{I;G()};"
        "type K interface{F(x int)bool};type L interface{F(int)string};"
        "type M interface{};type S struct{I};"
    )
    for src, dst in product(["I", "J", "K", "L", "M", "S", "*I"], ["I", "J", "K", "L"]):
        yield interfaces + f"var a {src};var X {dst}=a"

    # Both embeddings supply M. Only a method declared on T can resolve the ambiguity.
    embedded = "type A int;func(A)M(){};type B int;func(B)M(){};type T struct{A;B};"
    for dst in ["interface{M()}", "interface{M(int)}", "interface{N()}", "interface{}"]:
        for method in ["", "func(T)M(){};", "func(*T)M(){};"]:
            yield embedded + method + f"var a T;var X {dst}=a"


# The host matrix uses 64-bit int, uint and uintptr.
_INTEGER_WIDTHS = {
    "int8": 8, "int16": 16, "int32": 32, "int64": 64, "int": 64,
    "uint8": 8, "uint16": 16, "uint32": 32, "uint64": 64, "uint": 64,
    "uintptr": 64, "byte": 8, "rune": 32,
}


def _integer_source(value):
    """Choose a source type wide enough to test the target conversion."""
    if -(1 << 63) <= value < 1 << 63:
        return "int64"
    if 0 <= value < 1 << 64:
        return "uint64"
    return "float64"


def _integer_conversions():
    for target, bits in _INTEGER_WIDTHS.items():
        signed = target.startswith("int") or target == "rune"
        low = -(1 << (bits - 1)) if signed else 0
        high = low + (1 << bits) - 1
        bounds = [low - 1, low, high, high + 1]
        values = [(_integer_source(n), str(n)) for n in bounds]
        values.extend([
            ("float64", "1.5"), ("float64", "-1.5"), ("float64", "1.0"),
            ("complex128", "1+0i"), ("complex128", "1+1i"),
        ])
        for source, value in values:
            yield f"const X={target}({value})"
            yield f"const n {source}={value};const X={target}(n)"

        for source, value in [
            ("float32", "1.25"), ("float64", "1.25"), ("int16", "-1"),
            ("uint16", "65535"), ("int32", "-1"), ("uint32", "65535"),
        ]:
            yield f"type T {target};const n {source}={value};const X=T(n)"

    # Direct conversions isolate the result from extraction of the source constant.
    for target in _INTEGER_WIDTHS:
        for arg in [
            "complex128(1+0i)", "complex64(-1+0i)", "complex64(3+1i)",
            "complex128(1.5+0i)", "float32(16777217)", "float64(9007199254740993)",
        ]:
            yield f"const X={target}({arg})"


def _constant_builtins():
    """Exercise constant folding and the errors for invalid constant initializers."""
    for expr in [
        'len("x")', 'len("μ😀")', r'len("a\x00b")', "len([3]int{})", "cap([3]int{})",
        "len([...]int{1,2})", "cap([...]int{4:1})",
        "len((*[4]byte)(nil))", "cap((*[4]byte)(nil))",
        "len([]int{1,2})", "cap([]int{1,2})", "len(map[int]int{1:2})",
        "len(append([]int{},1))", "len(make([]int,3))", "len(new([5]int))", "cap(new([5]int))",
        "min(1,2,3)", "max(-1,-3,-5)", 'min("abc","ab")', 'max("a","b")',
        "min(1,2.5)", "max(1.0,2)", "min(int16(4),5)", "max(int8(2),300)",
        "max(uint32(4),-1)", "min(1.0,1.25,1.25000001)", "min(1+2i,3)", "max(false,true)",
        "min()", "max()", "complex(1,2)", "complex(1.5,-2.5)",
        "complex(float32(1),2)", "complex(1.0,float64(3))", "complex(int8(1),2)",
        "complex(1,2,3)", "real(2+3i)", "imag(1-2i)", "real(complex(3,4))",
        "imag(complex(float32(1.5),float32(2)))", "real(2)", "imag(3.14)",
        "imag(float64(1))", "real(int(1))", 'imag("abc")', "complex(1)", "complex(1i,2)",
        "len(1,2)", 'cap("s")', "len(nil)", "cap(nil)", "append([]int{1},2)",
        "copy([]int{},[]int{})", "make([]int,1)", "new(int)", "clear(nil)",
        'delete(nil,"x")', "close(nil)", 'panic("msg")', "print(1)", "println(1,2)", "recover()",
    ]:
        yield "const X=" + expr

    for arg in ["min(3,4)", "max(2,1)", "real(3+2i)", "imag(1+3i)", 'len("abc")', "cap([3]int{})"]:
        yield f"const X=1+{arg}"
        yield f"type X [{arg}]int"
        yield f"const X uint8=256-{arg}"
        yield f"const X=1/({arg}-3)"

    for arg in [
        "complex(1,2)", "complex(float32(1),2)", "complex(1,float64(3))", "complex(int8(1),2)",
        "complex(0,0)", "complex(0.1,0.2)", "complex(2.0,-0.5)", "complex(1.0/3.0,2.0/3.0)",
    ]:
        for fn in ["real", "imag"]:
            yield f"const X={fn}({arg})"

    for fn in ["min", "max"]:
        for args in [
            "1,2.1", "1234567890123456789,1234567890123456788", "1,byte(0)", "2,rune(5)",
            "float32(1.5),4.0", "float64(1),2.0", "float64(0),float32(1)", "int8(0),256",
            "int16(-2),0", "int32(2),int(1)", "0,1+0i", "1.0,2+2i", "0x1p0,0x1p1",
            '"A","B"', "int(0),uint(1)", '1,"x"',
        ]:
            yield f"const X={fn}({args})"

    for fn in ["len", "cap"]:
        for arg in [
            "[...]uint8{2:1,6:3}", "[...]int{1:2,3,4}", "[2][3]int{}", "new([3]byte)",
            "(*[4]byte)(nil)", '[len("abc")]int{}', "make(chan int, 3)", '[]byte("abc")',
            "map[byte]int{}", "4+5i", "struct{}{}", '"a"+"😀"',
        ]:
            yield f"const X=1+{fn}({arg})"


def go_type_cases():
    for t in ["struct{A int}", "struct{a int}", 'struct{A int `json:"a"`}',
              "struct{A,B int}", "[2]int", "[]int", "map[int]string", "chan int",
              "<-chan int", "*int", "interface{M()}", "func(int)bool"]:
        for src, dst in [("A", "B"), ("A", "T"), ("A", t), (t, "A"), ("T", "A")]:
            yield "G4a", f"type A {t};type B {t};type T=A;var a {src};var X {dst}=a"
    for fn in ["len", "cap", "append", "max", "min", "make", "new", "clear",
               "close", "real", "imag", "complex", "copy", "delete"]:
        for args in ["", "1", "nil", "1,2,3", "a", "a,1"]:
            yield "G4c", f"var a []int;var X={fn}({args})"
    for fields in ["A int8; B int64; C struct{}", "A byte; B [2]int16; C [0]int64",
                   "A,B [2]byte; C [2]uint64", "A [0]int; B [0]int; C [0]int",
                   "A unsafe.Pointer; B [2]uintptr; C struct{X byte;Y uint64}",
                   "A struct{}; B []byte; C [2]struct{}",
                   "A int8; B [2]struct{A int;B byte}; C bool"]:
        for call in ["Sizeof(v)", "Alignof(v)", "Offsetof(v.B)", "Offsetof(v.C)",
                     "Sizeof(v.C)", "Alignof(v.B)"]:
            yield "G4d", f'import "unsafe";type T struct{{{fields}}};var v T;const X = unsafe.{call}'
    for group, generate in [
        ("G4a", _assignments),
        ("G4b", _integer_conversions),
        ("G4c", _constant_builtins),
    ]:
        for source in generate():
            yield group, source
