#!/usr/bin/env python3
"""Regenerates the differential test data for the text packages from the `cue` binary on PATH.

Usage: generate.py [pkg ...]   (must be run with `cue` v0.18.0 on PATH)

Each case calls one stdlib function; `cue export` gives either the JSON result (stored verbatim
as text, so number formatting is preserved) or an error message (the first error line, without
the `out: ` prefix and the trailing positions).
"""

import concurrent.futures
import json
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import cases  # noqa: E402


def cue_lit(a):
    """A JSON-ish argument as CUE source. {"$bytes": s} is a bytes literal, {"$cue": e} raw CUE."""
    if isinstance(a, dict) and "$bytes" in a:
        return "'" + a["$bytes"].replace("\\", "\\\\").replace("'", "\\'") + "'"
    if isinstance(a, dict) and "$cue" in a:
        return a["$cue"]
    if isinstance(a, list):
        return "[" + ", ".join(cue_lit(x) for x in a) + "]"
    return json.dumps(a, ensure_ascii=False)


def run(pkg, fn, args):
    imp = pkg.split("/")[-1]
    src = 'import "%s"\nout: %s.%s(%s)\n' % (pkg, imp, fn, ", ".join(cue_lit(a) for a in args))
    with tempfile.TemporaryDirectory() as d:
        with open(os.path.join(d, "x.cue"), "w") as f:
            f.write(src)
        p = subprocess.run(
            ["cue", "export", "--out", "json", "-e", "out", "x.cue"],
            cwd=d,
            capture_output=True,
            text=True,
        )
    case = {"fn": fn, "args": args}
    if p.returncode == 0:
        case["out"] = p.stdout.strip()
        return case
    lines = [l for l in p.stderr.splitlines() if not l.startswith("    ./")]
    msg = "\n".join(lines)
    if msg.startswith("out: "):
        msg = msg[len("out: ") :]
    if msg.endswith(":"):
        msg = msg[:-1]
    prefix = "error in call to %s.%s: " % (imp, fn)
    if msg.startswith(prefix):
        case["err"] = msg[len(prefix) :]
    else:
        case["cue_err"] = msg
    return case


def main():
    pkgs = sys.argv[1:] or list(cases.CASES)
    with concurrent.futures.ThreadPoolExecutor(max_workers=os.cpu_count()) as ex:
        for pkg in pkgs:
            todo = cases.CASES[pkg]
            out = list(ex.map(lambda c: run(pkg, c[0], list(c[1:])), todo))
            name = pkg.replace("/", "_")
            with open(os.path.join(HERE, name + ".json"), "w") as f:
                f.write("[\n")
                f.write(",\n".join(json.dumps(c, ensure_ascii=False) for c in out))
                f.write("\n]\n")
            print(pkg, len(out), "cases")


if __name__ == "__main__":
    main()
