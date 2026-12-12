#!/usr/bin/env python3
"""Regenerates tests/data/oracle.tsv: number expressions and what `cue` v0.18.0 exports for them.

Usage: python3 crates/cuecue-num/tests/oracle/generate.py   (needs `cue` v0.18.0 on PATH)

Each line is `expr<TAB>json<TAB>cue`, where json is the `cue export` output and cue the
`cue export --out cue` output, or `expr<TAB>error<TAB>message` when cue reports an error.
JSON that cue cannot write (an infinity) is recorded as `!json`.
"""
import json, os, random, re, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(HERE, "..", "data", "oracle.tsv")
rng = random.Random(20261211)


def digits(n, lead=True):
    s = "".join(rng.choice("0123456789") for _ in range(n))
    return (rng.choice("123456789") + s[1:]) if lead and n > 0 else s


INTS = ["0", "1", "2", "3", "5", "7", "10", "42", "100", "255", "1000", "12345", "999999999",
        "2147483647", "4294967296", "9223372036854775807", "9223372036854775808",
        "18446744073709551615", "18446744073709551616", "123456789012345678901234567890",
        "1" + "0" * 34, "9" * 34, "9" * 35, "1" + "0" * 40, "3" * 50,
        "0x1F", "0xffff_ffff_ffff_ffff", "0X10", "0o777", "0b1011", "1_000_000", "1K", "1Ki",
        "2.5M", "1.5Gi", "3T", "1Pi", "0K", "7Mi", "12G", "0.5K", "1.25Ki"]
INTS += [digits(rng.randint(1, 18)) for _ in range(25)]
INTS += [digits(rng.randint(19, 60)) for _ in range(15)]

FLOATS = ["0.0", "1.0", "0.5", "0.1", "0.2", "0.3", "1.5", "2.5", "3.5", "3.14159", "1.50",
          "1.000", "100.0", "1e10", "1E-7", "1e-6", "1.5e300", "1e-300", "6.02214076e23", ".5",
          "1.", "0.000001", "0.0000001", "123.456e2", "1e100000", "1e-99999", "2.0", "10.0",
          "12345678901234567890123456789012345.0", "1.2345678901234567890123456789012345678",
          "9.999999999999999999999999999999999", "0.1234567890123456789012345678901234",
          "1.00000000000000000000000000000000005", "0.00000000000000000000000000000000001",
          "4.0", "9.0", "8.0", "0.25", "1e3", "1e+3", "5e-1", "0.0e10", "1.23456789e-20"]
for _ in range(45):
    whole = digits(rng.randint(1, 20))
    frac = digits(rng.randint(1, 25), lead=False)
    f = f"{whole}.{frac}"
    r = rng.random()
    if r < 0.3:
        f += f"e{rng.randint(-60, 60)}"
    elif r < 0.4:
        f = "0." + "0" * rng.randint(0, 8) + frac
    FLOATS.append(f)

ATOMS = INTS + FLOATS
NEGZERO = ["(-1*0)", "(-1.0*0)", "(0.0*-2)"]


def atom():
    a = rng.choice(ATOMS + NEGZERO)
    return "-" + a if rng.random() < 0.3 and not a.startswith("(") else a


def small_int():
    return str(rng.choice([rng.randint(-30, 30), rng.randint(-10**6, 10**6), rng.randint(-10**30, 10**30)]))


cases = []
for a in ATOMS + NEGZERO:
    cases += [a, "-" + a if not a.startswith("(") else "-" + a]
for _ in range(2600):
    cases.append(f"{atom()} {rng.choice('+-*/')} {atom()}")
for _ in range(150):
    cases.append(f"{atom()} {rng.choice(['==', '!=', '<', '<=', '>', '>='])} {atom()}")
for _ in range(120):
    a = atom()
    cases.append(f"({a} {rng.choice('+-*/')} {atom()}) {rng.choice('+-*/')} {atom()}")
# Integer division builtins.
for _ in range(400):
    x = rng.choice([small_int(), small_int(), rng.choice(INTS)])
    y = rng.choice([small_int(), "0", rng.choice(["1", "-1", "2", "-2", "3", "-7", "10"])])
    cases.append(f"{rng.choice(['div', 'mod', 'quo', 'rem'])}({x}, {y})")
# Rounding ties at 34 digits and other precise cases.
for _ in range(150):
    d = digits(35)
    d = d[:-1] + rng.choice("05")
    cases.append(f"{d}.0 + 0.0" if rng.random() < 0.5 else f"-{d}.0 * 1.0")
for n in [1, 2, 3, 6, 7, 9, 11, 13, 17, 19, 23, 97, 1000003]:
    cases += [f"1 / {n}", f"2 / {n}", f"-1 / {n}", f"1.0 / {n}", f"{n} / 3", f"10 / {n}.00"]
cases += ["1e100000 * 10", "1e100000 * 1.0", "1e-99999 / 1e10", "1e-99999 * 1e-10", "9e99999 + 9e99999",
          "1 / 0", "0 / 0", "1.0 / 0", "0.0 / 0.0", "6.00 / 3", "6.00 / 3.0", "1 / 3 * 3", "4 / 2", "-4 / 2",
          "0 / 5", "0.0 / 5", "0 / 5.00", "(-1*0) / 5", "1e10 / 1e5", "100 / 0.01", "1 / 1e-5"]

FUNCS1 = ["Abs", "Floor", "Ceil", "Trunc", "Round", "RoundToEven", "Sqrt", "Exp", "Exp2", "Log",
          "Log10", "Log2", "Cbrt", "Signbit"]
MATH_ARGS = ["0", "1", "2", "3", "4", "8", "10", "27", "100", "1000", "0.5", "1.5", "2.5", "-0.5",
             "-1.5", "-2.5", "0.1", "0.25", "3.14159", "-3.7", "1e10", "1e-10", "123456789.987654321",
             "0.999999", "1.000001", "-8", "-27", "64.0", "2.0", "1e100", "-1", "7", "0.001", "(-1.0*0)",
             "12345678901234567890.5", "99.5", "-99.5", "0.49999999999999999999999999999999999"]
for f in FUNCS1:
    for a in MATH_ARGS:
        cases.append(f"math.{f}({a})")
    for _ in range(12):
        cases.append(f"math.{f}({rng.choice(FLOATS + INTS[:30])})")
POW_ARGS = ["0", "1", "2", "3", "-2", "0.5", "-0.5", "1.5", "10", "-1", "2.5", "0.1", "100"]
for x in ["0", "1", "2", "3", "-2", "0.5", "10", "1.5", "-3", "2.0", "7"]:
    for y in POW_ARGS:
        cases.append(f"math.Pow({x}, {y})")
for n in [0, 1, 2, 5, 34, 40, -1, -2, -10, -40]:
    cases.append(f"math.Pow10({n})")
for _ in range(40):
    cases.append(f"math.{rng.choice(['Copysign', 'Dim', 'MultipleOf'])}({atom()}, {atom()})")



def rand_dec(neg=False):
    d = digits(rng.randint(1, 40))
    p = rng.randint(0, len(d))
    v = (d[:p] or "0") + "." + (d[p:] or "0")
    if rng.random() < 0.3:
        v += f"e{rng.randint(-20, 20)}"
    return ("-" if neg and rng.random() < 0.5 else "") + v


for f in ["Exp", "Log", "Log10", "Log2", "Cbrt", "Sqrt", "Exp2", "Round", "Floor", "Trunc"]:
    for _ in range(60):
        cases.append(f"math.{f}({rand_dec(neg=f in ('Cbrt', 'Exp', 'Exp2', 'Round', 'Floor', 'Trunc'))})")
for _ in range(200):
    cases.append(f"math.Pow({rand_dec()}, {rng.choice([small_int(), rand_dec(neg=True), str(rng.randint(-40, 40))])})")

seen = set()
cases = [c for c in cases if not (c in seen or seen.add(c))]


def run(args, fields):
    with tempfile.NamedTemporaryFile("w", suffix=".cue", delete=False) as f:
        f.write('import "math"\n\n')
        for i in fields:
            f.write(f"c{i}: {cases[i]}\n")
        path = f.name
    p = subprocess.run(["cue", "export", *args, path], capture_output=True, text=True)
    os.unlink(path)
    return p


def field_errors(stderr):
    errs = {}
    for line in stderr.splitlines():
        m = re.match(r"^c(\d+): (.*)$", line)
        if m:
            errs.setdefault(int(m.group(1)), m.group(2).rstrip(":"))
    return errs


version = subprocess.run(["cue", "version"], capture_output=True, text=True).stdout
assert "v0.18.0" in version.splitlines()[0], version

results = {}
todo = list(range(len(cases)))
for _ in range(3):
    p = run(["--out", "cue"], todo)
    errs = field_errors(p.stderr)
    for i, m in errs.items():
        results[i] = ("error", m)
    todo = [i for i in todo if i not in errs]
    if p.returncode == 0:
        break
cue_out = {}
for line in p.stdout.splitlines():
    m = re.match(r"^c(\d+):\s+(.*)$", line)
    if m:
        cue_out[int(m.group(1))] = m.group(2)
ok = [i for i in todo if not re.search(r"Infinity|NaN", cue_out.get(i, ""))]
for i in todo:
    if i not in ok:
        results[i] = ("!json", cue_out[i])
p = run([], ok)
assert p.returncode == 0, p.stderr
data = json.loads(p.stdout, parse_float=str, parse_int=str)
for i in ok:
    v = data[f"c{i}"]
    results[i] = ("true" if v is True else "false" if v is False else v, cue_out[i])

with open(OUT, "w") as f:
    for i, c in enumerate(cases):
        f.write("\t".join((c,) + results[i]) + "\n")
print(f"{len(cases)} cases, {sum(r[0] == 'error' for r in results.values())} errors -> {OUT}")
