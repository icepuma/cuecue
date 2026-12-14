"""Inputs for the differential tests; see generate.py."""

STRS = ["", "a", "abc", "a,b,c", ",a,,b,", "héllo wörld", "日本語", "  lead and trail  ",
        "\t\n\v\f\r x \u0085 y z　", "aaa", "ǆemal ǳ", "ß straße", "İstanbul",
        "ﬃ ᾳ ŉ", "ⅷ ⓐ", "x́y", "abcabcabc", "a b", "Ab Cd\tEf\nGh", "ΣΑΣ σας"]
SEPS = ["", ",", "a", "abc", "é", "日", "xyz", " "]
NS = [-2, -1, 0, 1, 2, 3, 100]

strings = []
for s in STRS:
    for f in ["Runes", "ToTitle", "ToCamel", "Fields", "ToUpper", "ToLower", "TrimSpace"]:
        strings.append((f, s))
    for n in [-1, 0, 3, 5, 100]:
        strings.append(("MinRunes", s, n))
        strings.append(("MaxRunes", s, n))
    for sep in SEPS:
        for f in ["Count", "Contains", "ContainsAny", "Index", "LastIndex", "IndexAny",
                  "LastIndexAny", "Split", "SplitAfter", "HasPrefix", "HasSuffix", "Trim",
                  "TrimLeft", "TrimRight", "TrimPrefix", "TrimSuffix", "Compare"]:
            strings.append((f, s, sep))
    for sep in ["", ",", "a", "é"]:
        for n in NS:
            strings.append(("SplitN", s, sep, n))
            strings.append(("SplitAfterN", s, sep, n))
            strings.append(("Replace", s, sep, "<>", n))
    strings.append(("Replace", s, "a", "a", -1))
    for a, b in [(0, 0), (0, 1), (1, 3), (2, 2), (-1, 1), (3, 2), (0, 100), (0, 3), (1, 5)]:
        strings.append(("SliceRunes", s, a, b))
        strings.append(("ByteSlice", s, a, b))
        strings.append(("ByteSlice", {"$bytes": "hello"}, a, b))
    for i in [-1, 0, 1, 2, 4, 100]:
        strings.append(("ByteAt", s, i))
        strings.append(("ByteAt", {"$bytes": "hey"}, i))
for s, n in [("ab", 3), ("", 5), ("x", 0), ("x", -1), ("é", 2), ("a", 1000001), ("", 1000001)]:
    strings.append(("Repeat", s, n))
for elems, sep in [([], ","), (["a"], ","), (["a", "b", "c"], ", "), (["", ""], ""), (["Hello", "World!"], " "), (["é", "日"], "本")]:
    strings.append(("Join", elems, sep))
for a, b in [("Cherry", "cherry"), ("a", "ab"), ("ab", "a"), ("é", "z")]:
    strings.append(("Compare", a, b))

html = []
for s in ["", "plain", "<a href=\"x\">'&'</a>", "&amp;&lt;&gt;&quot;&#39;&apos;", "&aacute;&#225;&#xE1;&#XE1;",
          "&notit; &notin; &not", "&#x80;&#x9F;&#0;&#xD800;&#x110000;&#99999999999;&#;&#x;&", "&&&;&",
          "&ampx &amp &AMP; &Amp;", "&NotNestedGreaterGreater; &nGt; &bne;", "&#65&#66;&#x43", "a & b",
          "&lt", "&lt;3", "&LT", "&#12345678;", "&#x10FFFF;", "&#4294967361;", "&acE; &fjlig;"]:
    html.append(("Escape", s))
    html.append(("Unescape", s))

CASES = {"strings": strings, "html": html}

# path: argument tuples harvested from Go's path_test.go/match_test.go (as vendored in cue).
import json as _json
import os as _os

_tuples = _json.load(open(_os.path.join(_os.path.dirname(__file__), "path_inputs.json")))
_singles = sorted({x for t in _tuples for x in t} | {"", "c:", "C:\\", "\\\\?\\c:\\x", "a/../c:", "a//../c:/x", "\\??\\x", "a\\..\\??\\b", "//host/share/x/..", "#a/b"})
OSES = ["unix", "windows", "plan9"]

path = []
for p in _singles:
    for os in OSES:
        for f in ["Clean", "ToSlash", "FromSlash", "SplitList", "Split", "Ext", "Base", "Dir", "IsAbs", "VolumeName"]:
            path.append((f, p, os))
for t in _tuples:
    if len(t) < 2:
        continue
    a, b = t[0], t[1]
    for os in OSES:
        path.append(("Rel", a, b, os))
        path.append(("Resolve", a, b, os))
        path.append(("Join", t[:-1] if len(t) > 2 else [a, b], os))
        path.append(("Match", a, b, os))
for os in ["linux", "darwin"]:
    path.append(("Join", ["a", "b"], os))
path.append(("Join", ["a", "b"]))
path.append(("Base", "a/b"))
path.append(("VolumeName", "c:/x"))
path.append(("Match", "a*", "abc"))
CASES["path"] = path

# strconv
strconv = []
for s in ["1", "t", "T", "TRUE", "true", "True", "0", "f", "F", "FALSE", "false", "False", "", "yes", "tRUE", " true"]:
    strconv.append(("ParseBool", s))
strconv += [("FormatBool", True), ("FormatBool", False)]
FLOATS = ["0", "-0", "1", "+1", "1.5", ".5", "5.", "1e3", "1E-3", "1e+3", "1e400", "-1e400", "1e-400", "4.9e-324",
          "2.5e-324", "1.7976931348623157e308", "1.7976931348623159e308", "3.4028235e38", "3.4028236e38",
          "0.1", "123456789012345678901234567890", "0.000000000000000000000000000001", "1_000.5", "1__0", "_1",
          "1_", "0x1p-2", "0x1.8p1", "0X1P+2", "0x1", "0x", "0x.8p0", "0x1p-1074", "0x1p-1075", "0x1.fffffffffffff8p1023",
          "0x1.ffffffp127", "0x_1p0", "inf", "+Inf", "-infinity", "INFINITY", "infin", "nan", "NaN", "+nan", "1e",
          "1e+", "e1", ".", "", "-", "1.2.3", "0.1e-1_0", "1e1_0", "00012", "1.0000000000000002", "9007199254740993",
          "2.2250738585072011e-308", "1.401298464324817e-45", "1e-46", " 1", "1 ", "0x1.0000000000001p0", "0x1.00000000000008p0",
          "100000000000000016777215", "100000000000000016777216", "1e23", "8.589973e9", "0.000001", "1e-7"]
for s in FLOATS:
    for b in [64, 32, 16]:
        strconv.append(("ParseFloat", s, b))
NUMS = ["0", "-0", "1", "-5", "+5", "1.50", "100.0", "1e3", "1.0e2", "1e-3", "1e-7", "1.5e-10", "0.00000012", "1e100",
        "1.5Ki", "1.5K", "1Mi", "1.0001K", "2Gi", "1Ti", "1P", "1Pi", "1E", "1Ki5", "0x1F", "0X1f", "-0x10", "0b101",
        "0B1", "0o17", "0O17", "017", "00", "0.", ".5", "-.5", "1_000", "1__0", "1_", "0x_1", "x", " 5", "5 ", "", "-",
        "+", ".", "1e", "1e+", "1.5e+3", "0x1.5", "1.5.5", "08", "0e5", "0.0e5", "123.456789012345678901234567890",
        "1e100000", "1e100001", "0e999999", "1Ki", "1.5Mi", "0K", "0.5K", "0.0005K", "-1.5Ki", "1k", "\u0000",
        "12e-1", "120e-1", "1.23456789e8", "1e-6", "1.5e-6", "0.000001", "0.0000001"]
for s in NUMS:
    strconv.append(("ParseNumber", s))
INTS = ["0", "1", "-1", "+1", "127", "128", "-128", "-129", "255", "256", "FF", "ff", "zz", "ZZ", "Zz", "0x1F", "0X1f",
        "0b101", "0o17", "017", "08", "0", "00", "0x", "0_1", "0x_1F", "1_000", "_1", "1_", "1__0", "", "-", "+", " 1",
        "9223372036854775807", "9223372036854775808", "-9223372036854775808", "-9223372036854775809",
        "18446744073709551615", "18446744073709551616", "170141183460469231731687303715884105728",
        "999999999999999999999999999999", "-0", "1a", "abc", "0b", "0o", "0B1"]
for s in INTS:
    for base in [0, 2, 8, 10, 16, 36, 62, 1, 63, -1]:
        for bits in [0, 8, 64]:
            if base not in (0, 10, 16) and bits != 0:
                continue
            strconv.append(("ParseInt", s, base, bits))
            strconv.append(("ParseUint", s, base, bits))
    strconv.append(("Atoi", s))
for s, base, bits in [("127", 10, 8), ("7", 10, 3), ("4", 10, 3), ("-4", 10, 3), ("-5", 10, 3), ("1", 10, 1),
                      ("0", 10, 1), ("-1", 10, 1), ("123", 10, -1), ("1", 10, 1000), ("511", 10, 9), ("512", 10, 9)]:
    strconv.append(("ParseInt", s, base, bits))
    strconv.append(("ParseUint", s, base, bits))
BIGS = [0, 1, -1, 61, 62, 255, -255, 2**63, -2**63, 2**127, -(2**200) + 7, 170141183460469231731687303715884105728]
for i in BIGS:
    for base in [2, 8, 10, 16, 36, 37, 62, 1, 63, 0]:
        strconv.append(("FormatInt", i, base))
        strconv.append(("FormatUint", i, base))
FVALS = [0.0, 1.0, -1.0, 0.1, -0.1, 1.5, 2.5, 3.5, 0.125, 0.375, 123456.0, 1234567.0, 1e21, 1e20, 1e-4, 1e-5,
         123.456, 3.14159, 1e100, 1.7976931348623157e308, 5e-324, 2.2250738585072014e-308, 1/3, 2/3, 100.0, 0.5,
         9.5, 0.95, 1e15, 123456789012345680.0, 16777217.0, 3.4028235e38, 1e-45, 0.000012345, 999999.5, 9999995.0]
for v in FVALS:
    for fmt in ["e", "E", "f", "g", "G", "b", "x", "X", "z"]:
        for prec in [-1, 0, 1, 3, 6, 17, 25]:
            for bits in [64, 32]:
                if fmt in "bz" and prec > 0:
                    continue
                strconv.append(("FormatFloat", v, fmt, prec, bits))
for fmtv in [103, 102, 300, -1, 0, 101, "ff", "", {"$cue": "true"}, {"$cue": "1.0"}]:
    strconv.append(("FormatFloat", 3.02, fmtv, 4, 64))
strconv += [("FormatFloat", 1.5, "f", -1, 16), ("FormatFloat", 1.5, "z", 2, 16), ("FormatFloat", 1, "f", 2, 64),
            ("FormatFloat", {"$cue": "1e400"}, "g", -1, 64), ("FormatFloat", 1e300 * 10, "g", -1, 32)]
QS = ["", "abc", "a\"b", "a'b", "\\", "\n\t\r\a\b\f\v", "\x00\x01\x1f\x7f", "é", "日本", "  　",
      "​﻿", "\U0001F600", "̀", "\x80\x9f", "�", "\U000e0001", "\U0010ffff", "a\u0085b"]
for s in QS:
    for f in ["Quote", "QuoteToASCII", "QuoteToGraphic"]:
        strconv.append((f, s))
for r in [0, 7, 10, 39, 34, 92, 65, 0x7f, 0xa0, 0xe9, 0x2028, 0x3000, 0x200b, 0xd800, 0xfffd, 0x1f600, 0x10ffff,
          0x110000, -1, 0xe0001, 2**31, 0x85, 0xad, 0x1680]:
    for f in ["QuoteRune", "QuoteRuneToASCII", "QuoteRuneToGraphic", "IsPrint", "IsGraphic"]:
        strconv.append((f, r))
for s in ['"abc"', "'abc'", '"a\\nb"', '"\\u00e9"', '"\\U0001F600"', '"\\x41"', '"\\101"', '#"a\\nb"#', '#"a\\#nb"#',
          '"""\n\tabc\n\t"""', "'''\n  x\n  '''", '"unterminated', 'abc', '"', '""', "''", '"\\q"', '"\\ud800"',
          '"\\(x)"', '"a\nb"', '"""abc"""', "'\\xff'", '"\\xff"', '`abc`', '"\\\'"', "'\\\"'", '##"x"##', '#"x"',
          '"\\uD83D\\uDE00"', '"""\n  a\n b\n  """', '"\\/"']:
    strconv.append(("Unquote", s))
CASES["strconv"] = strconv

# regexp
PATS = [r"f\w\w", r"f(\w)(\w)", r"f(?P<A>\w)(?P<B>\w)", r"f(?P<A>optional)?", r"a*", r"a+", r"a?", r"a*?", r"a+?",
        r"(a|ab)(c|bcd)(d*)", r"(a+)(b+)?", r"x*", r"", r"^", r"$", r"^$", r"(?m)^\w+$", r"(?m)$", r"(?s).+", r".+",
        r"\bfoo\b", r"\Bo\B", r"\d+", r"\D+", r"\s+", r"\S+", r"\w+", r"\W+", r"[[:alpha:]]+", r"[[:^alpha:]]+",
        r"[^a-c]+", r"[a-c-]+", r"[]a]", r"[^]a]+", r"\pL+", r"\p{Greek}+", r"\PL+", r"\p{^L}+", r"\p{Letter}+",
        r"\p{greek}", r"(?i)straße", r"(?i)k", r"(?i)[k]", r"(?i)\W", r"(?i)ǆ", r"(?U)a+", r"(?U)a+?", r"(a)|b",
        r"(?:a|b)+", r"(a)(?:b)(c)", r"(?P<x>a)(?P<x>b)", r"(?<n>\d)", r"\Qa.b\E+", r"\Qa.b", r"a{2}", r"a{2,}",
        r"a{2,3}", r"a{,3}", r"a{3,2}", r"a{1001}", r"(a{500}){3}", r"\x41\x{1F600}\101\0", r"\.\*\+", r"[\d\s]+",
        r"[\D]", r"\A\w", r"\w\z", r"é+", r"日本", r"(?i)É", r"[à-ä]+", r"(a*)+", r"(a*)*", r"(|a)+", r"(a|)+", r"a|",
        r"|", r"()", r"(?i)(?-i:a)A", r"(?i:a)a", r"\$\d", r"[\-]", r"[a\]]+", r"\p{Cs}", r"[\x{D800}-\x{E000}]",
        r"\x{D800}", r"\pN", r"\p{Nd}+", r"[\p{Lu}\d]+", r"(?i)\p{Lu}+", r"\p{Han}+", r"\p{Any}", r"\p{Assigned}+",
        r"\p{Ascii}+", r"[[:word:]]+", r"[[:space:]]+", r"[[:punct:]]+", r".", r"(?s:.)", r"\n", r"(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)",
        r"^*", r"\b*", r"(?i)*", r"(?i)a*", r"a(?i)*", r"a**", r"a*+", r"a*??", r"a??", r"*", r"+a", r"a|*", r"(*)",
        r"(", r")", r"a)", r"(a", r"[a", r"[a-", r"[z-a]", r"[a-\d]", r"\8", r"\1", r"\12", r"\C", r"\X", r"\p",
        r"\p{", r"\p{Foo}", r"\pX", r"(?x)", r"(?P<>a)", r"(?P<a-b>x)", r"(?P<1>x)", r"(?P=a)", r"(?<a", r"(?",
        r"(?i", r"(?-)", r"(?i-)", r"(?i-i)", r"(?)", r"(?:", r"[[:foo:]]", r"[[:alpha:]", r"[[:^^alpha:]]",
        r"\x", r"\x{", r"\x{}", r"\x{110000}", r"\xZ", r"\xZZ", r"\x4", "\\", r"a\\", r"x{2}{3}", r"x{2}*",
        r"{", r"a{", r"a{1", r"a{1,", r"a{01}", r"a{100000000}", r"\z+", r"(?m)^$", r"\pL\pN", r"[\pL&&\pN]",
        r"[a&&b]", r"[a--b]", r"[a~~b]", r"[[a]]", r"[#]", r"#", r" ", r"\ ", r"\#", r"\<", r"\e", r"\cA",
        r"(\w+)@(\w+)\.com", r"(?P<first>\w+)\s(?P<last>\w+)", r"(\d+)-(\d+)", r"(a)|(b)", r"x(y)?z"]
SUBJECTS = ["", "afoot afloat from", "baaac", "aaa", "abcd", "abc\ndef\n", "foo food barfoo foo", "STRASSE straße Straße",
            "KKk", "ǅǆǄ", "x1 y22 z333", "日本語 日本", "é É é", "a.b a.b", "AaAa", "ßẞ",
            "john@example.com jane@test.com", "John Smith, Jane Doe", "10-20 30-40", "xz xyz", "αβγ ΑΒΓ abc", "\U0001F600A\x00",
            "$1 $22", "  \t\n "]
regexp = []
for p in PATS:
    regexp.append(("Valid", p))
    regexp.append(("QuoteMeta", p))
    regexp.append(("FindSubmatch", p, "afoot afloat from"))
    regexp.append(("FindNamedSubmatch", p, "John Smith, Jane Doe"))
    for s in SUBJECTS:
        regexp.append(("Match", p, s))
        regexp.append(("FindAllSubmatch", p, s, -1))
        regexp.append(("ReplaceAll", p, s, "[$1|${2}|$A|${A}|$x|$$|$|${|$1a|${1}a|$01|$10]"))
    for s in SUBJECTS[:6]:
        regexp.append(("Find", p, s))
        regexp.append(("FindAllNamedSubmatch", p, s, -1))
        regexp.append(("ReplaceAllLiteral", p, s, "$1"))
        for n in [0, 1, 2]:
            regexp.append(("FindAll", p, s, n))
    regexp.append(("ReplaceAll", p, "John Smith, Jane Doe", "${last} ${first}"))
CASES["regexp"] = regexp
