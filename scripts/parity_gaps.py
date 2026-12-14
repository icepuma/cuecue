#!/usr/bin/env python3
"""Replay open parity cases. Run with CUECUE=/path/to/cuecue and cue v0.18.0 on PATH."""
import os
import re
import subprocess
import tempfile
from collections import Counter
from pathlib import Path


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
    yield "G1", "type T [-1]int;type B [2]int;var a error;var X T=a"
    for src in ["A", "B", "T"]:
        for dst in ["bool", "int"]:
            yield "G2", f"type T [1]T;type A=T;type B A;var a {src};var X {dst}=a"
    yield "G5", "type T T;var X T=1"
    yield "G5", "type T T;var a T;var X=a+1"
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


def identity(stderr):
    # Compare which references share an address within each process.
    ids = {}
    return re.sub(rb"(?<=\)\()0x[0-9a-f]+(?=\))",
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
    return p.returncode, p.stdout, identity(p.stderr) if group == "D1" else p.stderr


def main():
    cli = Path(os.environ["CUECUE"]).resolve(strict=True)
    version = subprocess.check_output(["cue", "version"]).splitlines()[0]
    if version != b"cue version v0.18.0":
        raise SystemExit(f"Expected cue v0.18.0, got {version!r}")
    total, bad = Counter(), Counter()
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)
        (directory / "go.mod").write_text("module mod.test/app\n\ngo 1.25\n")
        for group, source in cases():
            total[group] += 1
            try:
                go = run("cue", directory, group, source)
                rust = run(cli, directory, group, source)
                if go[0] == 1 and go == rust and b"panic:" not in go[2]:
                    continue
                print(group, repr(source), go, rust, sep="\n")
            except subprocess.TimeoutExpired as error:
                print(group, repr(source), error)
            bad[group] += 1
    for group, count in total.items():
        print(f"{group} {count - bad[group]}/{count} matched")
    return int(bool(bad))


if __name__ == "__main__":
    raise SystemExit(main())
