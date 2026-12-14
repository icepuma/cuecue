#!/usr/bin/env python3
"""Regenerates tests/oracle/*.jsonl from the pinned `cue` v0.18.0 binary.

Each case is a stdlib call `pkg.Fn(args...)`; the oracle's `cue export` result (or error message)
is recorded next to it. Run: python3 tests/oracle/gen.py [pkg ...]
Arg encoding: str -> CUE string, int -> int, None -> null, list -> list,
{"b": hex} -> bytes, {"cue": text} -> raw CUE expression.
"""
import json, os, random, re, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from cases import CASES  # noqa: E402

IMPORTS = {
    "base64": "encoding/base64", "hex": "encoding/hex", "csv": "encoding/csv",
    "md5": "crypto/md5", "sha1": "crypto/sha1", "sha256": "crypto/sha256",
    "sha512": "crypto/sha512", "hmac": "crypto/hmac", "ed25519": "crypto/ed25519",
    "net": "net", "uuid": "uuid", "math": "math", "bits": "math/bits",
}


def cue_arg(a):
    if a is None:
        return "null"
    if isinstance(a, bool):
        return "true" if a else "false"
    if isinstance(a, int):
        return str(a)
    if isinstance(a, str):
        return json.dumps(a, ensure_ascii=False)
    if isinstance(a, list):
        return "[" + ", ".join(cue_arg(x) for x in a) + "]"
    if "b" in a:
        return "'" + "".join("\\x%02x" % b for b in bytes.fromhex(a["b"])) + "'"
    return a["cue"]


# Called as `arg & pkg.Fn`: `cue` v0.18.0 panics when `uuid.Valid(x)` is called on a valid UUID.
VALIDATOR_FORM = {"uuid.Valid"}


def run(case):
    fn, args = case
    pkg = fn.split(".")[0]
    if fn in VALIDATOR_FORM:
        expr = "%s & %s" % (cue_arg(args[0]), fn)
    else:
        expr = "%s(%s)" % (fn, ", ".join(cue_arg(a) for a in args))
    src = 'import "%s"\nout: %s\n' % (IMPORTS[pkg], expr)
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "x.cue")
        with open(path, "w") as f:
            f.write(src)
        p = subprocess.run(["cue", "export", "--out", "json", path], capture_output=True, text=True)
    rec = {"fn": fn, "args": args}
    if p.returncode == 0:
        rec["ok"] = json.loads(p.stdout)["out"]
    else:
        line = p.stderr.splitlines()[0]
        prefix = "out: error in call to %s: " % (IMPORTS[pkg] + "." + fn.split(".", 1)[1])
        if fn in VALIDATOR_FORM:
            m = re.match(r"out: invalid value .* \(does not satisfy %s\): " % re.escape(fn), line)
            prefix = m.group(0) if m else prefix
        if not line.startswith(prefix):
            rec["cue_err"] = line  # not a call error (e.g. bad argument type)
        else:
            rec["err"] = line[len(prefix):].rstrip(":")
    return rec


def main():
    pkgs = sys.argv[1:] or sorted(CASES)
    for pkg in pkgs:
        cases = CASES[pkg]()
        with ThreadPoolExecutor(2) as ex:
            recs = list(ex.map(run, cases))
        with open(os.path.join(HERE, pkg + ".jsonl"), "w") as f:
            for r in recs:
                f.write(json.dumps(r, ensure_ascii=False) + "\n")
        print(pkg, len(recs))


if __name__ == "__main__":
    random.seed(1)
    main()
