#!/usr/bin/env python3
"""Regenerates the `-- expect --` section of tests/oracle/*.txtar with the pinned `cue`
(v0.18.0 on PATH): `cue export --out json ARGS` in a fresh tree. Success records the sorted
top-level keys of each exported document, one line each; failure records `error:` and stderr.
Usage: tests/oracle.py [CASE...]  (at most 2 cue processes run at once)."""
import json, os, re, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))

def parse(text):
    header, sections, cur = [], [], None
    for line in text.splitlines(keepends=True):
        m = re.fullmatch(r"-- (.+) --\n?", line)
        if m:
            cur = [m.group(1), ""]
            sections.append(cur)
        elif cur is None:
            header.append(line.rstrip("\n"))
        else:
            cur[1] += line
    return header, sections

def run(path):
    text = open(path).read()
    header, sections = parse(text)
    sections = [s for s in sections if s[0] != "expect"]
    args = [h[6:] for h in header if h.startswith("args: ")]
    cwd = next((h[5:] for h in header if h.startswith("cwd: ")), "")
    stdin = "".join(h[7:] + "\n" for h in header if h.startswith("stdin: "))
    with tempfile.TemporaryDirectory() as tmp:
        tmp = os.path.realpath(tmp)
        for name, body in sections:
            p = os.path.join(tmp, name)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write(body)
        r = subprocess.run(["cue", "export", "--out", "json", *args], cwd=os.path.join(tmp, cwd), input=stdin,
                           capture_output=True, text=True, env={**os.environ, "CUE_REGISTRY": "none"})
        if r.returncode == 0:
            dec, s, out = json.JSONDecoder(), r.stdout.strip(), []
            while s:
                v, i = dec.raw_decode(s)
                out.append(" ".join(sorted(v)) if isinstance(v, dict) else "<value>")
                s = s[i:].strip()
            expect = "\n".join(out) + "\n"
        else:
            expect = "error:\n" + r.stderr.replace(tmp, "$WORK")
    body = "".join(f"-- {n} --\n{b}" for n, b in sections)
    head = "".join(h + "\n" for h in header)
    open(path, "w").write(head + body + "-- expect --\n" + expect)

cases = sys.argv[1:] or sorted(os.path.join(HERE, "oracle", f) for f in os.listdir(os.path.join(HERE, "oracle")))
with ThreadPoolExecutor(2) as ex:
    list(ex.map(run, cases))
