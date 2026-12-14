"""Cases for gen.py: package -> function returning [(fn, args)]."""
import json, os

HERE = os.path.dirname(os.path.abspath(__file__))

LAYOUTS = [
    "Mon Jan _2 15:04:05 2006", "Mon Jan _2 15:04:05 MST 2006", "Mon Jan 02 15:04:05 -0700 2006",
    "02 Jan 06 15:04 MST", "02 Jan 06 15:04 -0700", "Monday, 02-Jan-06 15:04:05 MST",
    "Mon, 02 Jan 2006 15:04:05 MST", "Mon, 02 Jan 2006 15:04:05 -0700",
    "2006-01-02T15:04:05Z07:00", "2006-01-02T15:04:05.999999999Z07:00", "2006-01-02", "3:04PM", "15:04",
    "Jan _2 15:04:05", "Jan _2 15:04:05.000", "Jan _2 15:04:05.000000", "Jan _2 15:04:05.000000000",
    "2006-01-02 15:04:05", "01/02 03:04:05PM '06 -0700", "Monday January 2 2006", "Mon Jan 2 3:4:5 pm",
    "__2 002 _2", "2006-002", ".000 .999 ,000 ,999 .9 .0", "05.000000 05.999999", "15:04:05.00000000099",
    "Z0700 Z07:00 Z07 -07 -0700 -07:00 -07:00:00 -070000 Z070000 Z07:00:00", "MST", "06 2006 6", "1 01 Jan January",
    "2 02 _2", "3 03 15 PM pm", "4 04 5 05", "2006-01-02T15:04:05.000Z", "Mon", "Monday", "",
    "no layout", "2006年01月02日", "20060102150405", "2006-01-02T15:04:05.9Z", "2006-01-02T15:04:05,999Z07:00",
    "Jan Janu January Mon Mond Monday", "2006 2006 2006", "-0700-07:00", "Z", "15:04:05.", "1:2:3",
]

VALUES = [
    "2006-01-02T15:04:05Z", "2006-01-02T15:04:05.999999999Z", "2006-01-02T15:04:05.123+01:00",
    "2006-01-02T15:04:05-07:30", "0000-01-01T00:00:00Z", "9999-12-31T23:59:59.999999999Z",
    "2020-02-29T12:00:00Z", "2021-02-29T00:00:00Z", "2006-01-02T24:00:00Z", "2006-01-02T15:04:05",
    "2006-01-02 15:04:05Z", "2006-01-02T15:04:05.Z", "2006-01-02T15:04:05,5Z", "2006-01-02t15:04:05z",
    "2006-1-2T15:04:05Z", "", "x", "2006-01-02T15:04:05+24:00", "2006-01-02T15:04:05+23:59",
    "1970-01-01T00:00:00.000000001Z", "1969-12-31T23:59:59.5Z", "2006-01-02T15:04:05.1234567891Z",
    "2006-01-02T15:04:05+0100", "2006-01-02T15:04:60Z", "2006-01-02T15:60:05Z", "2006-00-02T15:04:05Z",
    "2006-01-32T15:04:05Z", "2006-04-31T15:04:05Z", "1937-01-01T12:00:27.87+00:20", "2017-07-14T02:40:00.000123456Z",
    "2019-01-02T15:04:05-08:00", "2019-01-02T15:04:61Z", "not a time", "1677-09-21T00:12:43.145224192Z",
    "2262-04-11T23:47:16.854775807Z", "2262-04-11T23:47:16.854775808Z", "0001-01-01T00:00:00Z",
    "2006-01-02T15:04:05.000Z", "2006-01-02T15:04:05.100000Z", "2006-01-02T15:04:05Z ", " 2006-01-02T15:04:05Z",
    "2006-01-02T15:04:05+01:00:00", "2006-01-02T15:04:05-00:00", "2006-01-02T15:04:05+1:00",
    "2006-01-02T15:04:05.\u00e9Z", "2006-01-02T15:04:05\xffZ", "2024-12-31T23:59:59.999999999-23:59",
    "1600-03-01T00:00:00Z", "2000-12-31T00:00:00Z", "2100-02-28T00:00:00Z", "1999-01-01T00:00:00+14:00",
]

SAMPLE_TIMES = [
    "2006-01-02T15:04:05Z", "2006-01-02T15:04:05.123456789-07:30", "0000-01-01T00:00:00Z",
    "9999-12-31T23:59:59.999999999Z", "2020-02-29T00:00:00.5+01:00", "1999-12-31T12:30:00.01Z",
    "2021-07-04T09:08:07.000600+05:45", "1970-01-01T00:00:00Z",
]

PARSE_EXTRA = [
    ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 CEST"), ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 CDST"),
    ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 PST"), ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 UTC"),
    ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 GMT+3"), ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 GMT-11"),
    ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 GMT+13"), ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 ChST"),
    ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 MSK"), ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 XY"),
    ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 +03"), ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 -0330"),
    ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 WITA"), ("02 Jan 06 15:04 MST", "01 Jul 21 17:54 ABCDEF"),
    ("2006-01-02", "2021-02-19"), ("01/02 03:04:05PM '06 -0700", "01/02 03:04:05PM '06 -0700"),
    ("2006-01-02", "2021-2-19"), ("2006-1-2", "2021-2-19"), ("2006-01-02", "21-02-19"),
    ("Jan _2 2006", "Feb  3 2001"), ("Jan _2 2006", "Feb 13 2001"), ("Jan _2 2006", "Feb 3 2001"),
    ("2006-002", "2020-366"), ("2006-002", "2021-366"), ("2006-002", "2021-000"), ("2006-002 Jan 02", "2021-032 Feb 01"),
    ("2006-002 Jan 02", "2021-032 Feb 02"), ("__2", "  1"), ("__2", "366"), ("2006 __2", "2006  60"),
    ("15:04:05.000", "12:00:00.123"), ("15:04:05.000", "12:00:00.12"), ("15:04:05.000", "12:00:00.1234"),
    ("15:04:05", "12:00:00.123456789"), ("15:04:05", "12:00:00.1234567890123"), ("15:04:05", "12:00:00,5"),
    ("15:04:05.999", "12:00:00"), ("15:04:05.999", "12:00:00.5"), ("15:04:05,999", "12:00:00,5"),
    ("3:04PM", "3:04PM"), ("3:04PM", "3:04pm"), ("3:04PM", "13:04PM"), ("3:04PM", "12:04AM"), ("3:04PM", "12:04PM"),
    ("3:04PM", "0:04AM"), ("3:04pm", "3:04XM"), ("15:04", "24:00"), ("15:04", "23:60"), ("15", "7"),
    ("Mon Jan 2", "Tue Jan 2"), ("Monday", "Funday"), ("January", "Janury"), ("Jan", "jan"), ("Monday", "monday"),
    ("2006-01-02T15:04:05Z07:00", "2006-01-02T15:04:05+25:00"), ("2006-01-02T15:04:05Z07:00", "2006-01-02T15:04:05+01:60"),
    ("2006-01-02T15:04:05Z07:00", "2006-01-02T15:04:05+0100"), ("-0700", "+1"), ("-0700", "+01"), ("-07", "+01"),
    ("-07:00:00", "+01:02:03"), ("Z07:00:00", "Z"), ("-070000", "+010203"), ("Z070000", "-010203"),
    ("2006-01-02T15:04:05Z07:00", "2006-01-02T15:04:05z"), ("06", "69"), ("06", "68"), ("06", "6"), ("2006", "-001"),
    ("2006", "+2006"), ("2006", "20066"), ("01", "13"), ("01", "00"), ("02", "00"), ("02", "32"), ("1", "1x"), ("x", "y"),
    ("2006-01-02", "2006-01-02extra"), ("2006-01-02 MST", "2006-01-02 "), ("Jan 2, 2006", "Feb 30, 2006"),
    ("2006-01-02 15:04:05 -0700 MST", "2006-01-02 15:04:05 +0100 CET"), ("2006-01-02 MST", "2006-01-02 GMT"),
    ("2006-01-02 MST", "2006-01-02 GMT+"), ("2006-01-02 MST", "2006-01-02 GMT+1x"), ("_2", "x"), ("05", "61"),
    ("2006-01-02T15:04:05.999999999Z07:00", "2006-01-02T15:04:05.999999999Z"), ("Z07", "+0"), ("Z07", "-14"),
    ("PM", "AM"), ("pm", "PM"), ("3PM", "12AM"), (".000", ".123"), ("05.000", "61.000"), ("002", "1"),
    ("\u00e9 2006", "\u00e9 2006"), ("2006 \u00e9", "2006 e"), ("2006", "\xff"), ("Jan", "J\xffn"),
    ("2006-01-02T15:04:05.999999999Z07:00", "2006-01-02T15:04:05.1234567891234Z"),
]

DURATIONS = [
    0, 1, -1, 999, 1000, 1001, 1500, 999999, 1000000, 1500000, 999999999, 1000000000, 1000000001,
    59999999999, 60000000000, 3723500000000, 10920000000000, 5000000000, 600000000, -3723500000000,
    9223372036854775807, -9223372036854775808, -9223372036854775807, 86400000000000, 123456789012345,
    100, 1100, 1100000, 3600000000000, 3599999999999, 7200000000001,
]

DURATION_STRINGS = [
    "1h2m3.5s", "-1.5h", "+5s", "1\u00b5s", "1\u03bcs", "1us", ".5s", "5.s", "1", "0", "", "1h1h", "-0",
    "+0", "9223372036854775807ns", "9223372036854775808ns", "-9223372036854775808ns", "2562047h47m16.854775807s",
    "2562047h47m16.854775808s", "-2562047h47m16.854775808s", "-2562047h47m16.854775809s", "1.0000000000000000000001s",
    "1e3s", "1x", "h", "1hh", "1.5.5s", ".s", "-.5h", "3000000h", "1ms1us1ns", "100.00100s", "0.3333333333333333333h",
    "1h-1m", "1 h", "1H", "1\xffs", "\u00e9", "9223372036854775807", "0.0000000001s", "5m0.000000001s",
    "1.00000000000000000000000000000000001ns", "2.5ns", "0.9ns", "15m", "1d", "1µ", "-", "+", ".", "-.s",
]

STRINGS = [
    "", "plain", "<a href=\"x\">'&'</a>", "\x00nul", "tab\there\nnl", "é ü 日本", "\u2028\u2029", "a=b&c",
    "\\back\\slash", "\x7f\x01\x1f", "\ufffd", "emoji \U0001F600", "\u00a0nbsp", "\u200b zero width", "</script>",
]


def time_cases():
    c = []
    for v in VALUES:
        c.append(("time.Time", [v]))
        c.append(("time.ToUnix", [v]))
        c.append(("time.ToUnixNano", [v]))
        c.append(("time.Split", [v]))
    for l in LAYOUTS:
        for v in SAMPLE_TIMES:
            c.append(("time.FormatString", [l, v]))
    for v in VALUES[:12]:
        c.append(("time.FormatString", ["2006-01-02T15:04:05.999999999Z07:00", v]))
    for l, v in PARSE_EXTRA:
        c.append(("time.Parse", [l, v]))
        c.append(("time.Format", [v, l]))
    for d in DURATIONS:
        c.append(("time.FormatDuration", [d]))
    for s in DURATION_STRINGS:
        c.append(("time.ParseDuration", [s]))
        c.append(("time.Duration", [s]))
    secs = [0, 1, -1, 1500000000, -62135596800, -62135596801, 253402300799, 253402300800, 9223372036854775807,
            -9223372036854775808, 67768036191676799, 67768036191676800, -62135596800 * 10]
    nsecs = [0, 123456, -1, 999999999, 1000000000, -9223372036854775808, 9223372036854775807]
    for s in secs:
        for n in nsecs:
            c.append(("time.Unix", [s, n]))
    return c


def time_parse_cases():
    """Round-trips: parse what FormatString produced."""
    c = []
    with open(os.path.join(HERE, "time.jsonl")) as f:
        for line in f:
            r = json.loads(line)
            if r["fn"] == "time.FormatString" and "ok" in r:
                c.append(("time.Parse", [r["args"][0], r["ok"]]))
                c.append(("time.Format", [r["ok"], r["args"][0]]))
    return c


T = []  # (template, data)


def t(templ, *datas):
    for d in datas or [None]:
        T.append((templ, d))


NESTED = {"a": 1, "b": "two", "c": [1, 2, 3], "d": {"e": True, "f": None}, "g": 1.5, "h": [], "i": {}, "j": ""}

# text and basic actions
t("", None, 1)
t("plain text", None)
t("{{.}}", None, True, False, 0, 1, -1, 1.5, 0.1, 1e21, 1e20, 1e-7, 123456789.0, -0.0, 3.0, 1e100, "s", "", [], {},
  [1, "a", None, True, 1.5], {"z": 1, "a": 2}, NESTED, {"$b": "00ff41"}, {"$b": ""}, {"$int": "123456789012345678901234567890"},
  {"$int": "-9223372036854775809"}, 9223372036854775807, -9223372036854775808, [[1, [2]], {"k": [3]}], [None])
t("{{.}}-{{.}}", "foo")
t("{{.a}} {{.b}} {{.c}} {{.d}} {{.d.e}} {{.d.f}} {{.g}} {{.h}} {{.i}} {{.j}}", NESTED)
t("{{.missing}}", NESTED, {})
t("{{.missing.deeper}}", NESTED)
t("{{.a.b}}", NESTED)
t("{{.d.f.x}}", NESTED)
t("{{.c.x}}", NESTED)
t("{{.x}}", None, 1, "s", [1], {"$b": "61"}, {"$int": "99999999999999999999"}, 1.5, True)
t("{{.x.y}}", {"x": None}, {"x": 1}, {"x": {"y": 2}}, {"x": [1]})
t("{{$}}", NESTED, 1)
t("{{$.a}}", NESTED)
t("{{ .a }}", NESTED)
t("{{- .a -}}", NESTED)
t("a  {{- .a -}}  b", NESTED)
t("a  {{- .a}}  b {{.a -}}\n\n c", NESTED)
t("a {{- /* comment */ -}} b", None)
t("a {{/* comment */}} b", None)
t("{{/* c */ -}} x", None)
t("{{-3}}", None)
t("{{- 3}}", None)
t("{{3 -}}", None)
t("{{3-}}", None)
t("{{ -3 }}", None)
t("{{\"\\t\"}}{{`raw\\n`}}{{'a'}}{{'\\n'}}{{'\\''}}", None)
t("{{1}} {{-1}} {{0x1F}} {{0o17}} {{017}} {{0b101}} {{1_000}} {{1.5}} {{1e3}} {{1E-2}} {{0x1p4}} {{.5}} {{1.}}", None)
t("{{1i}} {{1+2i}} {{2.5i}} {{0i}}", None)
t("{{9223372036854775807}} {{-9223372036854775808}}", None)
t("{{9223372036854775808}}", None)
t("{{18446744073709551615}}", None)
t("{{1e400}}", None)
t("{{0x}}", None)
t("{{1__0}}", None)
t("{{0x1.8p1}} {{0X10}} {{1e+3}}", None)
t("{{'ab'}}", None)
t("{{'\\u00e9'}} {{'\\x41'}} {{'\\101'}} {{'\\U0001F600'}}", None)
t("{{true}} {{false}} {{nil}}", None)
t("{{nil}}", None)
t("{{true 1}}", None)
t("{{.}} {{. 1}}", 1)
t("{{1 2}}", None)
t("{{\"a\" \"b\"}}", None)
t("{{print}}{{print 1 2}}{{print \"a\" \"b\"}}{{print 1 \"a\" 2}}{{print nil}}{{print .}}", None, 1, NESTED)
t("{{println}}{{println 1 2}}{{println \"a\" \"b\"}}{{println nil .}}", None, NESTED)
t("{{print .a .b .c .x}}", NESTED)
t("{{print 1.5 2.0 1e21 1e-5}} {{print true false}} {{print 'a'}} {{print 1i}}", None)
# printf
PRINTF = [
    "%d", "%5d", "%-5d|", "%05d", "%+d", "% d", "%x", "%X", "%#x", "%o", "%O", "%#o", "%b", "%c", "%q", "%U", "%#U",
    "%v", "%+v", "%#v", "%T", "%s", "%10s|", "%-10s|", "%.2s", "%q", "%#q", "%+q", "%x", "% x", "%#x", "%X", "%e", "%E",
    "%f", "%.2f", "%8.3f", "%-8.3f|", "%g", "%G", "%.3g", "%#g", "%b", "%t", "%p", "%%", "%!", "%z", "%", "%5", "%.",
    "%[1]d %[1]d", "%[2]d", "%[0]d", "%[x]d", "%*d", "%.*f", "%[3]*.[2]*[1]f", "%-*d|", "%d %d", "%w", "%#08x", "%08.3f",
    "%+.3e", "% x", "%x %X", "%6.2v", "%010s", "%-010d|", "%#b", "%#e", "%.0f", "%.0e", "%.10g", "%5t", "%5q", "%.1q",
]
PRINTF_ARGS = [0, 42, -42, 255, 1.5, -0.0, 1e21, 123456.789, 3.0, "hi", "héllo\n", "", True, None, [1, 2], ["a", "b"],
               {"k": 1, "a": "x"}, {"$b": "6869ff"}, {"$int": "123456789012345678901234567890"}, 9223372036854775807, 0.1, 1e-7, 1e100,
               {"$int": "-99999999999999999999"}, [1.5, None, True, [2]], {"x": {"y": [1]}}]
for f in PRINTF:
    T.append(("{{printf %s .}}" % json.dumps(f), None))
    for a in PRINTF_ARGS:
        T.append(("{{printf %s .}}" % json.dumps(f), a))
t("{{printf \"%d %s\" 1}}", None)
t("{{printf \"%d\" 1 2}}", None)
t("{{printf \"%d\" \"x\"}}", None)
t("{{printf \"%s %d %v\" .a .b .c}}", NESTED)
t("{{printf \"%d\" 1.5}}{{printf \"%x\" 1.5}}{{printf \"%x\" -1.5}}", None)
t("{{printf \"%v %d\" 1i 2i}}{{printf \"%.2f\" 1+2i}}{{printf \"%e\" 1i}}", None)
t("{{printf \"%c%c%c\" 72 105 0x1F600}} {{printf \"%c\" -1}} {{printf \"%U\" 0x110000}} {{printf \"%q\" 0x7f}} {{printf \"%q\" 'x'}}", None)
t("{{printf}}", None)
t("{{printf 1}}", None)
t("{{printf .}}", "a%db", 1)
t("{{printf \"%*d\" 3 4}}{{printf \"%*d\" -3 4}}|{{printf \"%.*d\" 3 4}}{{printf \"%*d\" 1e7 4}}{{printf \"%*d\" \"x\" 4}}", None)
t("{{printf \"%[2]*[1]d\" 12 5}}{{printf \"%[5]d\" 1}}{{printf \"%[1]\" 1}}{{printf \"%[1\" 1}}{{printf \"%[2]d %d\" 1 2 3}}", None)
t("{{printf \"%v\" nil}}{{printf \"%d\" nil}}{{printf \"%s\" nil}}", None)
t("{{printf \"%s\" .}}{{printf \"%d\" .}}{{printf \"%x\" .}}{{printf \"%v\" .}}{{printf \"%q\" .}}", [1, "a"], {"a": [1]}, {"$b": "6162"})
t("{{printf \"%6.2f|%-8.3e|%+g|%x\" 3.14159 1234.5678 1e6 255}}", None)
t("{{printf \"%08.3f|% .2f|%+.1e|%#.3x\" -3.14159 2.5 12345.678 1.0}}", None)
t("{{printf \"%.3v|%10.4v|%-10v|\" 3.14159 2.0 \"x\"}}", None)
t("{{printf \"%x|%X|% X|%#x|%# x\" \"héllo\" \"abc\" \"abc\" \"abc\" \"abc\"}}", None)
t("{{printf \"%q|%+q|%#q|%#+q\" \"a\\tb`c\" \"日本\" \"x\" \"日\"}}", None)
t("{{printf \"%5.1s|%-5.3q|%05d|%-05d|%x\" \"abc\" \"abcdef\" -12 -12 -255}}", None)
t("{{printf \"%v %v %v\" 1e6 1e-4 100000000.0}}{{printf \" %v %v\" 1e20 1e21}}", None)
t("{{printf \"%g %g %g %g\" 0.000012345 123456789.0 1e-320 1.7976931348623157e308}}", None)
t("{{printf \"%.3g|%.10g|%g|%.0g|%#.0g|%#g\" 1234567.0 1.0 0.1 5.5 5.5 1.0}}", None)
t("{{printf \"%b|%b|%o|%O|%x\" 5 -5 8 8 -1}}", None)
t("{{printf \"%t|%t|%5t|%d\" true false true true}}", None)
t("{{printf \"%v|%d|%x|%s\" . . . .}}", {"$int": "1234567890123456789012"}, {"$int": "-255"})
t("{{printf \"%08d|%+d|%x|%X|%#x|%o|%b|%-30d|\" . . . . . . . .}}", {"$int": "18446744073709551616"})
t("{{printf \"%v\" .}}", [None, None], {"a": None}, [[], {}], {"$b": "00"}, [{"$b": "6162"}])
t("{{printf \"%s|%v|%d|%x\" . . . .}}", [{"$b": "6162"}, "c", 1])
t("{{printf \"%T %T %T %T %T %T %T %T %T\" 1 1.5 \"s\" true nil 1i . .a .b}}", {"a": [1], "b": {"x": 1}})
t("{{printf \"%T\" .}}", None, 1, {"$b": "61"}, {"$int": "99999999999999999999"}, [1], {}, "s", True, 1.5)
# conditionals
t("{{if .}}yes{{end}}", None, True, False, 0, 1, "", "x", [], [0], {}, {"a": 1}, 0.0, 0.5, {"$b": ""}, {"$b": "00"},
  {"$int": "100000000000000000000"}, -0.0)
t("{{if .}}yes{{else}}no{{end}}", None, True, False, 0, "", [], {})
t("{{if .a}}A{{else if .b}}B{{else}}C{{end}}", {"a": 1}, {"b": 1}, {}, {"a": 0, "b": ""})
t("{{if .a}}A{{else if .b}}B{{end}}", {"b": 1}, {})
t("{{with .a}}{{.}}{{end}}", {"a": 1}, {"a": 0}, {}, {"a": {"b": 2}})
t("{{with .a}}{{.}}{{else}}none{{end}}", {"a": 0}, {"a": "x"})
t("{{with .a}}{{.}}{{else with .b}}{{.}}b{{else}}none{{end}}", {"a": 0, "b": 5}, {"a": 0}, {"a": 2})
t("{{with $x := .a}}{{$x}}{{.}}{{end}}", {"a": 3})
t("{{if $x := .a}}{{$x}}{{end}}{{$x}}", {"a": 3})
t("{{if 1}}{{else}}{{else}}{{end}}", None)
t("{{if}}{{end}}", None)
t("{{if 1}}", None)
t("{{else}}", None)
t("{{end}}", None)
t("{{if 1}}x{{end}}{{end}}", None)
t("{{if 1}}x{{else if}}{{end}}", None)
t("{{if .}}{{range .}}{{.}}{{end}}{{end}}", [1, 2], [])
# range
t("{{range .}}{{.}},{{end}}", None, [], [1, 2, 3], {"b": 1, "a": 2, "c": 3}, "abc", 3, 0, -2, {"$b": "6162"}, 1.5, True,
  {"$int": "100000000000000000000"}, {})
t("{{range .}}{{.}}{{else}}empty{{end}}", [], {}, None, 0, [1])
t("{{range $i, $e := .}}{{$i}}={{$e}};{{end}}", [5, 6], {"x": 1, "a": [2]}, {"$b": "4142"})
t("{{range $e := .}}{{$e}};{{end}}", [5, 6], {"x": 1})
t("{{range $i, $e := .}}{{$i}};{{end}}", 3)
t("{{range $i := .}}{{$i}};{{end}}", 3, "x")
t("{{range $i, $j, $k := .}}{{end}}", [1])
t("{{range .}}{{if eq . 2}}{{break}}{{end}}{{.}}{{end}}", [1, 2, 3])
t("{{range .}}{{if eq . 2}}{{continue}}{{end}}{{.}}{{end}}", [1, 2, 3])
t("{{break}}", None)
t("{{continue}}", None)
t("{{range .}}{{break 1}}{{end}}", [1])
t("{{range .}}{{with .}}{{break}}{{end}}x{{end}}", [1, 2])
t("{{range .}}{{range .}}{{.}}{{end}}|{{end}}", [[1, 2], [3], []])
t("{{range .a}}{{$.b}}{{.}}{{end}}", {"a": [1, 2], "b": "x"})
t("{{$x := 0}}{{range .}}{{$x = .}}{{end}}{{$x}}", [1, 2, 3])
t("{{range $i, $e := .}}{{$i = 9}}{{$e = 8}}{{$i}}{{$e}}{{end}}", [1])
t("{{range $x = .}}{{end}}", [1])
t("{{$i := 0}}{{range $i = .}}{{$i}}{{end}}{{$i}}", [4, 5])
t("{{$i := 0}}{{$e := 0}}{{range $i, $e = .}}{{$i}}{{$e}}{{end}}|{{$i}}{{$e}}", [4, 5])
t("{{range .}}{{.}}{{end}}", 2, {"$int": "3"})
t("{{range 3}}{{.}}{{end}} {{range -1}}x{{end}} {{range 0}}{{else}}none{{end}}", None)
t("{{range 1.5}}{{end}}", None)
t("{{range \"ab\"}}{{.}}{{end}}", None)
t("{{range $i, $c := \"héllo\"}}{{$i}}{{$c}} {{end}}", None)
t("{{range $i, $c := 3}}{{end}}", None)
t("{{range nil}}{{end}}", None)
t("{{range .x}}{{end}}", {})
t("{{range true}}{{end}}", None)
# variables
t("{{$x := 1}}{{$x}}", None)
t("{{$x := 1}}{{$x = 2}}{{$x}}", None)
t("{{$x}}", None)
t("{{$x = 1}}", None)
t("{{$x := .a}}{{$x.b}}", {"a": {"b": 7}})
t("{{$x := .}}{{$x.a.b}} {{$x.a.c}}", {"a": {"b": 7}})
t("{{$x := 1}}{{$x.y}}", None)
t("{{$x := 1}}{{$x 2}}", None)
t("{{$x, $y := 1}}", None)
t("{{$ := 1}}", None)
t("{{$x := 1}}{{if true}}{{$x := 2}}{{$x}}{{end}}{{$x}}", None)
t("{{$x := 1}}{{if true}}{{$x = 2}}{{end}}{{$x}}", None)
t("{{$.x}}", {"x": "root"})
t("{{with .a}}{{$.b}}{{end}}", {"a": 1, "b": 2})
t("{{$x := 1}}{{$x | print}}", None)
t("{{$}}", None)
t("{{ $x := \"a\" }}{{ $x }}{{ $y := print $x \"b\" }}{{ $y }}", None)
# pipelines
t("{{. | print}}", 1)
t("{{1 | print 2}}", None)
t("{{\"x\" | printf \"%s-%s\" \"y\"}}", None)
t("{{.a | len}}", {"a": [1, 2]})
t("{{1 | 2}}", None)
t("{{. | .}}", 1)
t("{{(1)}}{{(print 1 2)}}{{(.)}}", 3)
t("{{(.a).b}}", {"a": {"b": 1}})
t("{{(.a).b.c}}", {"a": {"b": {"c": 5}}})
t("{{(1).x}}", None)
t("{{(nil).x}}", None)
t("{{(index . 0).x}}", [{"x": 4}])
t("{{print (print 1) (print 2)}}", None)
t("{{print (1 | print)}}", None)
t("{{|print}}", None)
t("{{print |}}", None)
t("{{print | print}}", None)
t("{{(1 2)}}", None)
t("{{()}}", None)
t("{{(print 1}}", None)
t("{{print 1)}}", None)
t("{{.a .b}}", {"a": 1, "b": 2})
t("{{.a 1}}", {"a": 1})
t("{{1 | .a}}", {"a": 1})
t("{{.a | .b}}", {"a": 1, "b": 2})
t("{{print 1 | not}}", None)
t("{{3 | len}}", None)
# builtins
t("{{len .}}", "héllo", [1, 2], {"a": 1}, {"$b": "0102"}, "", [], 1, None, 1.5, True, {"$int": "100000000000000000000"})
t("{{len}}", None)
t("{{len 1 2}}", None)
t("{{len nil}}", None)
t("{{index . 1}}", [1, 2, 3], "abc", {"$b": "6162"}, {"1": "x"}, 1, None)
t("{{index . \"a\"}}", {"a": 1}, {"b": 1}, [1])
t("{{index . 5}}", [1], "ab")
t("{{index . -1}}", [1])
t("{{index . 1.5}}", [1])
t("{{index . nil}}", [1], {"a": 1})
t("{{index .}}", [1], 1, None)
t("{{index}}", None)
t("{{index nil 1}}", None)
t("{{index . 0 1}}", [[1, 2]], [{"a": 1}], ["ab"])
t("{{index . \"a\" \"b\"}}", {"a": {"b": "deep"}}, {"a": None}, {"a": 1})
t("{{index . 'a'}}", {"a": 1}, [1] * 100)
t("{{index . 1}}", [1, None])
t("{{index .a .b}}", {"a": [10, 20], "b": 1}, {"a": {"x": 1}, "b": "x"}, {"a": [10, 20], "b": "1"})
t("{{index . 9223372036854775807}}", [1])
t("{{index . 2}}", [1, 2])
t("{{slice .}}", "abc", [1, 2, 3], {"$b": "616263"}, 1, None, {"a": 1})
t("{{slice . 1}}", "abc", [1, 2, 3], {"$b": "616263"})
t("{{slice . 1 2}}", "abc", [1, 2, 3], {"$b": "616263"})
t("{{slice . 1 2 3}}", "abc", [1, 2, 3], {"$b": "616263"})
t("{{slice . 2 1}}", "abc", [1, 2, 3])
t("{{slice . 0 3}}", "abc", [1, 2, 3])
t("{{slice . 0 4}}", "abc", [1, 2, 3, 4, 5])
# Slicing up to the capacity `cue.Value.Decode` (appends) and `bytes.Clone` give the data.
t("{{slice . 0 4}}", [1, 2, 3], {"$b": "616263"})
t("{{slice . 0 5}}", [1, 2, 3])
t("{{slice . 0 8}}{{slice . 0 9}}", {"$b": "616263"}, [1, 2, 3, 4, 5])
t("{{slice (slice . 1 2) 0 3}}{{slice (slice . 0 1 2) 0 2}}{{slice (slice . 0 1 2) 0 3}}", [1, 2, 3], {"$b": "616263"})
t("{{len (slice . 0 71)}}{{len (slice . 0 72)}}", list(range(33)))
t("{{index (slice . 0 4) 3}}", [1, 2, 3])
t("{{slice . 1 2 1}}", [1, 2, 3])
t("{{slice . 1 2 3 4}}", [1, 2, 3])
t("{{slice . -1}}", "abc")
t("{{slice . \"1\"}}", "abc")
t("{{slice nil}}", None)
t("{{slice . 0 1}}", "héllo")
t("{{slice . 1 2}}", "héllo")
t("{{not .}}", True, False, 0, 1, "", "x", None, [], [1])
t("{{not}}", None)
t("{{not 1 2}}", None)
t("{{and}}", None)
t("{{and 1}}{{and 1 0}}{{and 1 2}}{{and 0 1}}{{and \"\" 1}}{{and 1 2 3}}{{and nil 1}}{{and 1 nil}}", None)
t("{{or}}", None)
t("{{or 1}}{{or 1 0}}{{or 0 2}}{{or 0 \"\"}}{{or 0 0 3}}{{or nil 0}}{{or 0 nil}}", None)
t("{{and .a .b}}|{{or .a .b}}|{{and .x .a}}|{{or .x .y}}", {"a": 1, "b": 0})
t("{{or 0 (index . 5)}}", [1])
t("{{and 0 (index . 5)}}", [1])
t("{{and 1 (index . 5)}}", [1])
t("{{1 | and 0}}{{0 | or 2}}{{2 | and 1}}{{0 | and 1}}", None)
t("{{if and .a (gt .a 1)}}big{{end}}", {"a": 2}, {}, {"a": 1})
t("{{call}}", None)
t("{{call .}}", None, 1, "x")
t("{{call .x 1}}", {"x": 1})
t("{{call nil}}", None)
t("{{call 1}}", None)
t("{{call .x}}", {})
t("{{html .}}", "<a href=\"x\">'&'</a>\x00", 1, None, [1, "<"], {"a": "&"})
t("{{html}}{{html 1 2}}{{html \"a\" \"<\"}}{{html .x}}", {})
t("{{js .}}", "<a href=\"x\">'&'</a>\x00", "\\ \n \t é \u2028 =", 1, None, [1, "<"])
t("{{js \"a\" 1}}{{js}}", None)
t("{{urlquery .}}", "a b&c=d/é?", 1, None, ["x y"])
t("{{urlquery \"a\" \"b c\"}}{{urlquery}}", None)
t("{{. | html}}{{. | js}}{{. | urlquery}}", "<'\">")
# comparisons
CMP = ["eq", "ne", "lt", "le", "gt", "ge"]
CMP_ARGS = ["1", "2", "1.5", "\"a\"", "\"b\"", "true", "false", "nil", "'a'", "1i", ".i", ".f", ".s", ".l", ".m", ".n",
            ".x", ".b", ".big", ".big2", ".by"]
CMP_DATA = {"i": 1, "f": 1.0, "s": "a", "l": [1], "m": {"a": 1}, "n": None, "b": True,
            "big": {"$int": "100000000000000000000"}, "big2": {"$int": "100000000000000000000"}, "by": {"$b": "61"}}
for op in CMP:
    for a in CMP_ARGS:
        for b in CMP_ARGS:
            T.append(("{{%s %s %s}}" % (op, a, b), CMP_DATA))
t("{{eq 1 2 3 1}}{{eq 1 2 3}}{{eq 1}}{{eq}}{{ne 1 2 3}}{{lt 1}}{{eq .i .f .i}}", CMP_DATA)
t("{{eq .big .big}}{{eq .big .big2}}{{eq (index .l 0) 1}}{{eq .l .l}}", CMP_DATA)
t("{{eq \"a\" (print \"a\")}} {{lt \"a\" \"ab\"}} {{lt \"é\" \"z\"}} {{lt -1 0}}", None)
t("{{eq 1 .missing}}{{eq .missing .missing}}{{eq .missing 1}}{{eq nil .missing}}", {})
t("{{ne nil nil}}", None)
t("{{lt 1 2 3}}", None)
t("{{eq 1 1 | not}}", None)
t("{{2 | eq 2}}{{2 | lt 1}}{{3 | eq 1 2 3}}", None)
t("{{eq (index . 0) (index . 1)}}", [1, 1], [1, "1"], [None, None], [[1], [1]], [{"$b": "61"}, {"$b": "61"}], [1.5, 1.5])
t("{{lt (index . 0) (index . 1)}}", [1, 2], [1.5, 1], ["a", "b"], [1, "1"], [True, False], [None, 1], [{"$int": "100000000000000000000"}, 1])
t("{{eq .}}", None)
t("{{eq 'a' 97}}{{eq 1 1.0}}{{lt 1 1.5}}", None)
# templates
t("{{define \"T\"}}T{{.}}{{end}}{{template \"T\" 1}}{{template \"T\"}}{{template \"T\" .}}", "d")
t("{{define \"T\"}}x{{end}}", None)
t("{{template \"T\"}}", None)
t("{{template \"\"}}", None)
t("{{template \"\" .}}", None)
t("{{template \"T\" 1 2}}", None)
t("{{template T}}", None)
t("{{template \"T\" 1 | print}}{{define \"T\"}}{{.}}{{end}}", None)
t("{{define \"T\"}}{{.}}{{end}}{{template `T` print 1 2}}", None)
t("{{block \"B\" .}}default {{.}}{{end}}", 5)
t("{{block \"B\" .}}default{{end}}{{define \"B\"}}override{{end}}", 5)
t("{{define \"B\"}}override{{end}}{{block \"B\" .}}default{{end}}", 5)
t("{{define \"T\"}}a{{end}}{{define \"T\"}}b{{end}}{{template \"T\"}}", None)
t("{{define \"T\"}}{{end}}{{define \"T\"}}b{{end}}{{template \"T\"}}", None)
t("{{define \"T\"}}a{{end}}{{define \"T\"}} {{end}}{{template \"T\"}}", None)
t("{{define \"T\"}}a{{end}}", None)
t("{{define \"\"}}main{{end}}", None)
t("{{define \"\"}}main{{end}}x", None)
t("x{{define \"\"}}main{{end}}", None)
t("{{define \"T\"}}{{template \"T\" .}}{{end}}{{template \"T\"}}", None)
t("{{define \"T\"}}{{if lt . 5}}{{.}}{{template \"T\" (len (printf \"%*s\" (len (printf \"%d.\" .)) \"\"))}}{{end}}{{end}}{{template \"T\" 1}}", None)
t("{{define \"T\"}}{{$}}{{$.a}}{{end}}{{template \"T\" .b}}", {"a": 1, "b": {"a": 2}})
t("{{define \"T\"}}{{$x}}{{end}}{{$x := 1}}{{template \"T\"}}", None)
t("{{define \"T\"}}{{.missing.x}}{{end}}{{template \"T\" .}}", {})
t("{{define \"T\"}}{{index . 5}}{{end}}x\n{{template \"T\" .}}", [1])
t("{{define T}}{{end}}", None)
t("{{define \"T\" 1}}{{end}}", None)
t("{{define \"T\"}}", None)
t("{{define \"T\"}}{{else}}{{end}}", None)
t("{{if 1}}{{define \"T\"}}{{end}}{{end}}", None)
t("{{block \"B\"}}{{end}}", None)
t("{{block}}{{end}}", None)
t("{{template \"x\" .}}{{define \"x\"}}{{range .}}{{template \"x\" .}}{{else}}leaf{{end}}{{end}}", [[[]], [1]])
# errors in parse/lex
t("{{", None)
t("{{.", None)
t("}}", None)
t("{{.a", None)
t("{{\"unterminated}}", None)
t("{{`unterminated}}", None)
t("{{'a}}", None)
t("{{'}}", None)
t("{{\"\\q\"}}", None)
t("{{'\\q'}}", None)
t("{{/* unterminated}}", None)
t("{{/*x*/ 1}}", None)
t("{{ /*x*/}}", None)
t("{{#}}", None)
t("{{@}}", None)
t("{{.a.}}", None)
t("{{..}}", None)
t("{{.1}}", None)
t("{{1.a}}", None)
t("{{x}}", None)
t("{{nil.x}}", None)
t("{{true.x}}", None)
t("{{\"s\".x}}", None)
t("{{.a$x}}", None)
t("{{$x.}}", None)
t("{{$1}}", None)
t("{{$x := }}", None)
t("{{:= 1}}", None)
t("{{$x 1 := 1}}", None)
t("{{$x := 1 := 2}}", None)
t("{{= 1}}", None)
t("{{$x = }}", None)
t("{{print 1 2\n3}}", None)
t("line1\nline2 {{.x.y}}", {"x": None})
t("line1\nline2\n  {{if .}}{{.x.y}}{{end}}", {"x": 1})
t("{{.a}}\n{{\n.b\n}}{{.a.b}}", {"a": 1, "b": 2})
t("{{with .a}}\n\n {{.b.c}}{{end}}", {"a": {"b": "s"}})
t("{{.a.b.c}}", {"a": {"b": 1}})
t("{{.a.b.c}}", {"a": {"b": "s"}})
t("{{index . 1 | print}}", [0])
t("\n{{print (index . 1)}}", [0])
t("{{range $i, $x := .}}{{index $x 3}}{{end}}", [[1]])
t("{{printf \"%d\" (index . 9)}}", [1])
t("{{len .}}", None)
t("{{1e3 | len}}", None)
t("{{print 'x' 1e2 0x10 1i}}", None)
t("{{\"%d\" | printf}}", None)
t("{{else if}}", None)
t("{{range}}{{end}}", None)
t("{{with}}{{end}}", None)
t("{{range .}}{{else}}{{else}}{{end}}", None)
t("{{with .}}{{else if .}}x{{end}}", 0)
t("{{range .}}{{else if .}}{{end}}", [])
t("{{block \"x\" .}}{{else}}{{end}}", None)
t("{{-}}", None)
t("{{- }}", None)
t("{{ -}}", None)
t("{{--}}", None)
t("{{ - }}", None)
t("{{.a-}}", {"a": 1})
t("{{.a -}}", {"a": 1})
t("{{nil}}", None)
t("{{nil 1}}", None)
t("{{print nil}}{{printf \"%v\" nil}}", None)
t("{{index nil}}", None)
t("{{1.5.x}}", None)
t("{{(1.5).x}}", None)
t("{{\"\\xff\"}}", None)
t("{{printf \"%s\" \"\\xff\"}}{{printf \"%q\" \"\\xff\"}}{{printf \"%x\" \"\\xff\"}}{{printf \"%c\" 0xD800}}", None)
t("{{slice \"\\xffab\" 1}}{{len \"\\xff\"}}", None)
t("a\x00b{{.}}", "\x00")
t("{{\"\\u00e9\\U0001F600\\x41\\101\\a\\b\\f\\v\"}}", None)
t("{{.é}}", {"é": 1})
t("{{.a_b}}{{._x}}{{.A1}}", {"a_b": 1, "_x": 2, "A1": 3})
t("{{.a-b}}", {"a": 1})
t("{{print .a-1}}", {"a": 1})
t("{{.a.0}}", {"a": [1]})
t("{{$x := 1}}{{$x.}}", None)
t("{{$x.y.z}}", None)
t("{{$x := .}}{{$x.y.z}}", {"y": {"z": "ok"}})
t("{{range $k, $v := .}}{{$k}}:{{$v.n}} {{end}}", {"b": {"n": 2}, "a": {"n": 1}, "c": {}})
t("{{range .}}{{.n}}{{end}}", [{"n": 1}, {}, {"n": 3}])
t("{{range .}}{{.}}{{end}}", ["a", None, "b"])
t("{{range .}}[{{.}}]{{end}}", [None])
t("{{with index . 0}}{{.}}{{else}}nil{{end}}", [None], [0])
t("{{if index . 0}}t{{else}}f{{end}}", [None], [[]])
t("{{print (index . 0)}}|{{index . 0}}|{{printf \"%v\" (index . 0)}}|{{(index . 0)}}", [None])
t("{{$x := index . 0}}{{$x}}|{{print $x}}", [None])
t("{{index . \"missing\"}}|{{print (index . \"missing\")}}", {})
t("{{.a}}|{{print .a}}|{{printf \"%v\" .a}}|{{.missing}}|{{print .missing}}|{{printf \"%v\" .missing}}", {"a": None})
t("{{eq .a nil}}{{eq .missing nil}}{{ne .a nil}}", {"a": None})
t("{{.a.b}}", {"a": None})
t("{{index .a \"b\"}}", {"a": None})
t("{{len .a}}", {"a": None})
t("{{len .missing}}", {})
t("{{slice .a}}", {"a": None})
t("{{range .a}}x{{end}}", {"a": None})
t("{{html .a}}{{js .a}}{{urlquery .a}}{{html .missing}}", {"a": None})
t("{{printf \"%v %v\" .a .missing}}{{print .a .missing}}{{println .a .missing}}", {"a": None})
t("{{not .a}}{{and .a 1}}{{or .a 1}}{{not .missing}}", {"a": None})
t("{{template \"T\" .a}}{{define \"T\"}}{{.}}|{{print .}}{{end}}", {"a": None})
t("{{with $x := .a}}{{.}}{{else}}{{$x}}{{end}}", {"a": None})
t("{{range $i, $v := .}}{{$v}}{{end}}", [None, 1])
t("{{range .}}{{.x}}{{end}}", [None])
t("{{(index . 0).x}}", [None])
t("{{$x := index . 0}}{{$x.y}}", [None])
t("{{index . 0 0}}", [None])
t("{{eq (index . 0) nil}}{{eq (index . 0) (index . 0)}}", [None])
t("{{lt (index . 0) 1}}", [None])
t("{{eq (index . 0) 1}}", [None])
t("{{eq .a .b}}", {"a": [1], "b": [1]}, {"a": {}, "b": {}}, {"a": [1], "b": 1}, {"a": {"$b": "61"}, "b": "a"})
t("{{call .a}}", {"a": None})
t("{{printf \"%v|%+v|%#v|%T\" . . . .}}", None, {"a": [1, "x", None, True, 1.5, {"b": {"$b": "41"}}]})
t("{{printf \"%#v\" .}}", 1, 1.0, 1e21, 1e-5, "s", True, {"$b": "4142"}, {"$int": "99999999999999999999"}, [1, "a"], {"a": 1}, [], {})
t("{{printf \"%v\" .}}", {"a": {"$int": "99999999999999999999"}}, [{"$int": "-99999999999999999999"}], {"x": 1e21, "y": 1e-5, "z": 100.0})
t("{{printf \"%d\" .}}{{printf \"%s\" .}}", {"a": 1, "b": "x"}, [1.5, "s"])
t("{{printf \"%x\" .}}{{printf \"%X\" .}}", [255, "ab", 1.5], {"$int": "255"})
t("{{printf \"%6.2f\" .}}", [1.234, 2], {"a": 1.5})

# More printf width/flag combinations on numbers.
for f in ["%3c", "%-3c|", "%05s", "%.3d", "%8.3d", "%-8.3d|", "%+.3d", "%x", "%#.3x", "%08b", "%+08d", "%+ d", "%-+5d|",
          "%#X", "%#o", "%#O", "%#c", "%#U", "%.0d", "%.0x", "%#.0x", "%#.0o", "%10.3e", "%-10.3g|", "%+10.3f", "% 10.3f",
          "%010.3f", "%#.3e", "%#x", "%#X", "%.2x", "%e", "%.3b"]:
    for a in [0, 7, -7, 1 << 40, -(1 << 63), 3.5, -0.125, 1e300, 5e-324, 0.0, 1234.5678]:
        T.append(("{{printf %s .}}" % json.dumps(f), a))


def template_cases():
    c = [("template.Execute", [tm, d]) for tm, d in T]
    for s in STRINGS + ["{{.}}", "<&>'\"", "\x00\x01"]:
        c.append(("template.HTMLEscape", [s]))
        c.append(("template.JSEscape", [s]))
    return c


def latin1_or_utf8(t):
    try:
        return t.encode("latin-1")
    except UnicodeEncodeError:
        return t.encode("utf-8")


def tabwriter_cases():
    texts = [
        "a\tb\tc\naaa\tbb\tvv", "", "no tabs", "\t", "a\t\tb\n\tc", "a\tb\n\nc\td", "日本\tx\naa\ty",
        "a\vb\tc\naa\vb\tcc", "a\fb\tc\naa\tb", "x\ty\n", "x\ty\nlonger\tz\tq\n1\t2\t3\t4\n", "\xff\tx\xff\ty\xff\naaaa\tb",
        "\xffa\tb\xff\tc\naa\td", "a\tb\tc\td\te\n1\n1\t2", "trailing\t", "\t\t\t\n\t\t\n\t", "a\r\tb\nc\td",
    ]
    c = [("tabwriter.Write", [t]) for t in texts]
    c += [("tabwriter.Write", [{"$b": latin1_or_utf8(t).hex()}]) for t in texts]
    c += [("tabwriter.Write", [l]) for l in [["a\tb\tc", "aaa\tbb\tvv"], [], [""], ["x\ty", "", "zz\tw"], ["a\tb\n", "c\td"]]]
    return c


CASES = {
    "time": time_cases,
    "time_parse": time_parse_cases,
    "template": template_cases,
    "tabwriter": tabwriter_cases,
}
