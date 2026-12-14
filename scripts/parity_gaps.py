#!/usr/bin/env python3
"""Replay open parity cases. Run with CUECUE=/path/to/cuecue and cue v0.18.0 on PATH."""
import os
import re
import subprocess
import sys
import tempfile
from collections import Counter
from itertools import permutations
from pathlib import Path

# Isolated Python omits the script directory from its import path.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from go_type_cases import go_type_cases


def disjunction_cases():
    terms = ["1", "1&2", ">10&1", "(1+1)&1", "int&string", ">10&<2",
             "!=1&1", "1/0", "{}.z", "3", "{b:1&2}", "{b:1/0}", "[1&2]",
             "[3]", ">10", "1|2"]
    for term in terms:
        other = term.replace("1", "3").replace("2", "4")
        for shape in ["@", "{x:@}", "{x?:@}", "{x!:@}", "{x:{y:@}}", "[@]"]:
            def pair(left, right):
                return "|".join(shape.replace("@", f"({v})") for v in (left, right))

            for n in [1, 3, 5]:
                yield f"a: {pair(term, other)}\na: {pair(n, n + 1)}\n"
    for bound in [">10", "<=0", ">1", ">=2 & <=3", "!=1", "!=2"]:
        for first in ["1|2", "2|1", "1|3", "*1|2"]:
            for last in ["1|2", "2|1", "3|4", "*2|1"]:
                yield f"a:{bound}\na:{first}\na:{last}\n"


def cycle_cases():
    # The first branch loops back to a0. The second ends in empty structs.
    def links(i):
        return f"d:[a{i},b{i}]"

    for loop in range(1, 4):
        for tail in range(1, 4):
            fields = ["a0:" + links(1 % loop), "a0:" + links(loop)]
            for i in range(1, loop + tail + 1):
                target = (i + 1) % loop if i < loop else i + 1
                value = "{}" if i == loop + tail else links(target)
                fields.extend(f"{label}{i}:{value}" for label in "ab")
            fields.append("b0:" + links(loop))
            yield "#T: {d?: [...#T]}\nt:[string]:#T\nt:{" + ",".join(fields) + "}\n"


def cases():
    for last in ['v:1', '("v"):1']:
        for reads in ["v", "vv", "wv", "vw"]:
            fields = "".join(f"o{i}:_c.{key}\n" for i, key in enumerate(reads))
            yield "E1", fields + '_c: {v:1, if {}.missing {("x"): 2}, if true {' + last + '}}\n'
        yield "E1", 'o0:_c.v\no1:_c.v\n_c: {v:1, if {}.missing {v: 2}, if true {' + last + '}}\n'
    for key in "vyw":
        yield "E2", 'o: _c.' + key + '\n_c: {v:1, if {}.missing {("y"):1}, if {}.missing2 {x:2}}\n'
    for ref in ["x", "y"]:
        yield "F2", f"x: {{[{ref}.z]:1}}\ny:x\n"
    yield "F3", "a: >10\na:1|2\na:1|2\n"
    for source in disjunction_cases():
        yield "F4", source
    for source in cycle_cases():
        yield "F5", source
    for operand in ["a.n", "a.n+1"]:
        yield "F6", "a: {if (b.n&1) == _|_ {n:1}}\nb: {if " + operand + " == _|_ {n:1}}"
    yield "F6", '#Y:X+""\nX:#Y.a'
    yield "F6", "X:#Y.a\n#Y:X+X"
    yield "F6", 'X:#Y.a\n#Y:X+""\nZ:#Y.b'
    # F6 already covers X declared before the repeated read.
    yield "F7", "#Y:X+X\nX:#Y.a"
    for expr in ["X+Z", "Z+X"]:
        for order in permutations(["X:#Y.a", "#Y:" + expr, "Z:#Y.b"]):
            yield "F7", "\n".join(order)
    for term in ["#X & Y", "Y & #X"]:
        yield "F8", f"#X:int\nY:{{x:{term}}}"
    yield "G1", "type T [-1]int;type B [2]int;var a error;var X T=a"
    for src in ["A", "B", "T"]:
        for dst in ["bool", "int"]:
            yield "G2", f"type T [1]T;type A=T;type B A;var a {src};var X {dst}=a"
    yield from go_type_cases()
    yield "G5", "type T T;var X T=1"
    yield "G5", "type T T;var a T;var X=a+1"
    for value in ["int", ">=2"]:
        yield "D2", rf'a: error("%f \({value})")'
    for value in [
        "int", "null", "_", ">=2", "len", "int8", "number & >0", "matchN(1,[int])",
        "*1|2", "{a:1}", "[1]", "or([1,2])", "and([int])", "1", "string", "true",
        '"a"', "int|string",
    ]:
        for term in ["_a", "close(_a)", "_a & _", "close(close(_a))", value]:
            decl = "_a: " + value
            out = rf'out:error("%#[1]v|%#[2]v|\({term})\({term})")'
            yield "D1", f"{decl}\n{out}\n"
            yield "D1", f"{out}\n{decl}\n"


def identity(stderr, pattern):
    # Compare which references share an address within each process.
    ids = {}
    return re.sub(pattern,
                  lambda m: str(ids.setdefault(m[0], len(ids))).encode(), stderr)


def run(exe, directory, group, source):
    args = ["export", "-"]
    data = source.encode()
    if group.startswith("G"):
        args = ["get", "go", "--outfile", "-", "."]
        (directory / "p.go").write_text("package p\n" + source + "\n")
        data = None
    p = subprocess.run([exe, *args], input=data, capture_output=True, cwd=directory,
                       env=dict(os.environ, GOMAXPROCS="1", GOPROXY="off", CUE_REGISTRY="none"),
                       timeout=10)
    stderr = p.stderr
    if group == "D1":
        stderr = identity(stderr, rb"(?<=\)\()0x[0-9a-f]+(?=\))")
    elif group == "D2":
        stderr = identity(stderr, rb"0x[0-9a-f]+")
    return p.returncode, p.stdout, stderr


def main():
    cli = Path(os.environ["CUECUE"]).resolve(strict=True)
    version = subprocess.check_output(["cue", "version"]).splitlines()[0]
    if version != b"cue version v0.18.0":
        raise SystemExit(f"Expected cue v0.18.0, got {version!r}")
    total, bad, panics = Counter(), Counter(), Counter()
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)
        (directory / "go.mod").write_text("module mod.test/app\n\ngo 1.25\n")
        for group, source in cases():
            total[group] += 1
            try:
                go = run("cue", directory, group, source)
                rust = run(cli, directory, group, source)
                # The product and type matrices include valid inputs.
                expected = (0, 1) if group == "F4" or group.startswith("G4") else (1,)
                if b"panic:" in go[2]:
                    panics[group] += 1
                elif go[0] in expected and go == rust:
                    continue
                print(group, repr(source), go, rust, sep="\n")
            except subprocess.TimeoutExpired as error:
                print(group, repr(source), error)
            bad[group] += 1
    for group, count in total.items():
        print(f"{group} {count - bad[group]}/{count} matched")
        if panics[group]:
            print(f"{group} Go panics: {panics[group]}")
    count = sum(total.values())
    print(f"Total {count - sum(bad.values())}/{count} matched")
    return int(bool(bad))


if __name__ == "__main__":
    raise SystemExit(main())
