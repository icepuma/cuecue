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
