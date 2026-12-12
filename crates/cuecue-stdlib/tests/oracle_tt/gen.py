#!/usr/bin/env python3
"""Regenerates tests/oracle_tt/*.jsonl (time, text/template, text/tabwriter) from `cue` v0.18.0.

Run: TZ=UTC python3 tests/oracle_tt/gen.py [pkg ...]. Cases live in cases.py.
Arg encoding: str, int, float, bool, None, list, dict (-> struct) map to CUE directly;
{"$b": hex} -> bytes, {"$int": "digits"} -> int literal, {"$cue": text} -> raw CUE.
"""
import json, os, re, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from cases import CASES  # noqa: E402

IMPORTS = {"time": "time", "template": "text/template", "tabwriter": "text/tabwriter"}
VALIDATORS = {"time.Time", "time.Duration"}
BATCH = 150


def cue_arg(a):
    if a is None:
        return "null"
    if isinstance(a, bool):
        return "true" if a else "false"
    if isinstance(a, int):
        return str(a)
    if isinstance(a, float):
        r = repr(a)
        return r if any(c in r for c in ".e") else r + ".0"
    if isinstance(a, str):
        return json.dumps(a, ensure_ascii=False)
    if isinstance(a, list):
        return "[" + ", ".join(cue_arg(x) for x in a) + "]"
    if "$b" in a:
        return "'" + "".join("\\x%02x" % b for b in bytes.fromhex(a["$b"])) + "'"
    if "$int" in a:
        return a["$int"]
    if "$cue" in a:
        return a["$cue"]
    return "{" + ", ".join("%s: %s" % (json.dumps(k), cue_arg(v)) for k, v in a.items()) + "}"


def expr(fn, args):
    if fn in VALIDATORS:
        return "%s & %s" % (cue_arg(args[0]), fn)
    return "%s(%s)" % (fn, ", ".join(cue_arg(a) for a in args))


def export(cases, idx):
    imports = "".join('import "%s"\n' % IMPORTS[p] for p in sorted({fn.split(".")[0] for fn, _ in cases}))
    src = imports + "".join("c%d: %s\n" % (i, expr(*cases[i])) for i in idx)
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "x.cue")
        with open(path, "w") as f:
            f.write(src)
        return subprocess.run(["cue", "export", "--out", "json", "x.cue"], capture_output=True, text=True, cwd=d)


ERR = re.compile(r"^c(\d+): (.*?):\n    \./x\.cue:\d+:\d+$", re.M | re.S)


def classify(fn, msg):
    """Strips cue's prefix; returns (key, text)."""
    if fn in VALIDATORS:
        m = re.match(r"invalid value .* \(does not satisfy %s\): " % re.escape(fn), msg, re.S)
        if m:
            return "err", msg[m.end():]
    prefix = "error in call to %s.%s: " % (IMPORTS[fn.split(".")[0]], fn.split(".", 1)[1])
    if msg.startswith(prefix):
        return "err", msg[len(prefix):]
    return "cue_err", msg


def norm(v):
    """Ints beyond int64 would lose precision in serde_json: tag them."""
    if isinstance(v, bool):
        return v
    if isinstance(v, int) and not -(1 << 63) <= v < (1 << 63):
        return {"$int": str(v)}
    if isinstance(v, list):
        return [norm(x) for x in v]
    if isinstance(v, dict):
        return {k: norm(x) for k, x in v.items()}
    return v


def run_batch(cases):
    recs = [None] * len(cases)
    todo = list(range(len(cases)))
    while todo:
        p = export(cases, todo)
        if p.returncode == 0:
            out = json.loads(p.stdout)
            for i in todo:
                recs[i] = {"fn": cases[i][0], "args": cases[i][1], "ok": norm(out["c%d" % i])}
            break
        found = {int(m.group(1)): m.group(2) for m in ERR.finditer(p.stderr)}
        if not found:
            if len(todo) == 1:  # e.g. a parse error in the generated CUE
                i = todo[0]
                recs[i] = {"fn": cases[i][0], "args": cases[i][1], "cue_err": p.stderr.strip()}
                break
            half = len(todo) // 2
            for part in (todo[:half], todo[half:]):
                sub = run_batch([cases[i] for i in part])
                for i, r in zip(part, sub):
                    recs[i] = r
            break
        for i, msg in found.items():
            key, text = classify(cases[i][0], msg)
            recs[i] = {"fn": cases[i][0], "args": cases[i][1], key: text}
        todo = [i for i in todo if i not in found]
    return recs


def main():
    assert os.environ.get("TZ") == "UTC", "run with TZ=UTC"
    for pkg in sys.argv[1:] or sorted(CASES):
        cases = CASES[pkg]()
        batches = [cases[i:i + BATCH] for i in range(0, len(cases), BATCH)]
        with ThreadPoolExecutor(2) as ex:
            recs = [r for b in ex.map(run_batch, batches) for r in b]
        with open(os.path.join(HERE, pkg + ".jsonl"), "w") as f:
            for r in recs:
                f.write(json.dumps(r, ensure_ascii=False) + "\n")
        print(pkg, len(recs), sum("cue_err" in r for r in recs), "cue errors")


if __name__ == "__main__":
    main()
