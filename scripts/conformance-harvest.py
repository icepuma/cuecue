#!/usr/bin/env python3
"""Harvest conformance case inputs into tests/conformance/cases.

Usage: scripts/conformance-harvest.py CUE_SRC CUENV_SRC

Writes only `-- in/... --` sections and the header. Expectations are added
by scripts/oracle.sh; run it afterwards.
"""

import re
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CASES = ROOT / "tests/conformance/cases"
VENDOR = ROOT / "tests/conformance/vendor"
CUENV_MODULE = 'module: "example.com/consumer"\nlanguage: version: "v0.18.0"\n'

skipped = []  # (source, reason)


def parse_txtar(text):
    comment, files, name, buf = [], [], None, []
    for line in text.splitlines(keepends=True):
        m = re.fullmatch(r"-- (.+?) --\r?\n?", line)
        if m:
            if name is not None:
                files.append((name, "".join(buf)))
            name, buf = m.group(1), []
        elif name is None:
            comment.append(line)
        else:
            buf.append(line)
    if name is not None:
        files.append((name, "".join(buf)))
    return "".join(comment), files


def write_case(case_id, source, files, args=(), vendor=None):
    lines = [f"# source: {source}\n", "cmd: export\n"]
    lines += [f"arg: {a}\n" for a in args]
    if vendor:
        lines.append(f"vendor: {vendor}\n")
    for name, content in files:
        if content and not content.endswith("\n"):
            content += "\n"
        lines.append(f"-- in/{name} --\n{content}")
    path = CASES / f"{case_id}.txtar"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(lines))


def harvest_cuetxtar(suite, base, files_glob):
    for f in sorted(base.glob(files_glob)):
        _, sections = parse_txtar(f.read_text())
        inputs = [
            (n, c)
            for n, c in sections
            if n.endswith(".cue") and not n.startswith(("out/", "diff/"))
        ]
        rel = f.relative_to(base)
        if not inputs:
            skipped.append((str(rel), "no .cue inputs"))
            continue
        case = str(rel.with_suffix(""))
        if suite == "pkg":
            case = case.replace("/testdata/", "/")
        # cuetxtar loads package-less files as one instance; `cue export .`
        # rejects them, so name them explicitly.
        top = [n for n, _ in inputs if "/" not in n]
        args = []
        if not any(re.search(r"^package ", c, re.M) for n, c in inputs if n in top):
            args = top
        write_case(f"{suite}/{case}", f"cue-src/{base.name}/{rel}", inputs, args)


SCRIPT_OK = re.compile(r"^(!\s*)?(exec cue (export|eval|vet)\b.*|cmp(env)? .*|!?\s*std(out|err) .*|#.*|)$")
VALUE_FLAGS = {"-e", "--expression", "-p", "--package", "-t", "--inject", "-l", "--path", "-d", "--schema"}
BOOL_FLAGS = {"--list", "--with-context", "-c", "--concrete", "-a", "--all", "--merge=false"}


def harvest_scripts(cue_src):
    base = cue_src / "cmd/cue/cmd/testdata/script"
    for f in sorted(base.glob("*.txtar")):
        text = f.read_text()
        if re.search(r"CUE_REGISTRY|memregistry|_registry/|\bdeps:", text):
            skipped.append((f.name, "needs a module registry"))
            continue
        comment, sections = parse_txtar(text)
        files = [(n, c) for n, c in sections if not n.endswith("/") and not re.match(r"(expect|want|stdout|stderr)", Path(n).name)]
        seen, n = set(), 0
        for line in comment.splitlines():
            line = line.strip()
            if not SCRIPT_OK.match(line):
                break  # state changes (cd, env, cp, other commands): stop here
            m = re.match(r"^(?:!\s*)?exec cue (export|eval|vet)\s*(.*)$", line)
            if not m:
                continue
            args = convert_args(m.group(1), m.group(2))
            if args is None or tuple(args) in seen:
                continue
            seen.add(tuple(args))
            n += 1
            write_case(f"cmd/{f.stem}.{n}", f"cue-src/cmd/cue/cmd/testdata/script/{f.name}", files, args)
        if n == 0:
            skipped.append((f.name, "no self-contained export/eval/vet of local files"))


def testscript_split(s):
    """Split like testscript: whitespace-separated, '...' quotes, '' is a quote."""
    toks, cur, quoted, i, have = [], [], False, 0, False
    while i < len(s):
        c = s[i]
        if quoted:
            if c == "'" and s[i + 1 : i + 2] == "'":
                cur.append("'")
                i += 1
            elif c == "'":
                quoted = False
            else:
                cur.append(c)
        elif c == "'":
            quoted, have = True, True
        elif c in " \t":
            if cur or have:
                toks.append("".join(cur))
            cur, have = [], False
        elif c == "#" and not cur and not have:
            break
        else:
            cur.append(c)
        i += 1
    if quoted:
        return None
    if cur or have:
        toks.append("".join(cur))
    return toks


def convert_args(cmd, rest):
    """Turn `cue CMD ARGS` into args for `cue export --out json ARGS`, or None."""
    toks = testscript_split(rest)
    if toks is None:
        return None
    out, i = [], 0
    while i < len(toks):
        t = toks[i]
        if "$" in t or t == "-" or t.endswith(".go"):
            return None
        if t in ("--out", "-o") or t.startswith(("--out=", "--outfile")):
            val = t.split("=", 1)[1] if "=" in t else (toks[i + 1] if i + 1 < len(toks) else "")
            if val != "json" or t == "-o":
                return None
            i += 1 if "=" in t else 2
            continue
        if t in VALUE_FLAGS:
            if i + 1 >= len(toks):
                return None
            out += [t, toks[i + 1]]
            i += 2
            continue
        if t.startswith("-") and t.split("=")[0] in VALUE_FLAGS:
            out.append(t)
        elif t in BOOL_FLAGS:
            # eval/vet-only flags carry no meaning for export
            if t in ("--list", "--with-context"):
                out.append(t)
        elif t.startswith("-"):
            return None
        else:
            out.append(t)
        i += 1
    return out


def cue_files(d, recursive):
    it = d.rglob("*.cue") if recursive else d.glob("*.cue")
    return sorted(p for p in it if not p.name.startswith(".") and "cue.mod" not in p.relative_to(d).parts)


def vendor_cuenv(cuenv):
    dest = VENDOR / "github.com/cuenv/cuenv"
    shutil.rmtree(dest, ignore_errors=True)
    for sub in ("schema", "contrib", "examples"):
        for p in cue_files(cuenv / sub, True):
            t = dest / p.relative_to(cuenv)
            t.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(p, t)


def harvest_cuenv(cuenv):
    vendor_cuenv(cuenv)
    mod = ("cue.mod/module.cue", CUENV_MODULE)
    vend = "github.com/cuenv/cuenv"
    td = cuenv / "tests/schema-compat/testdata"
    for kind in ("accept", "reject"):
        for d in sorted(p for p in (td / kind).iterdir() if p.is_dir()):
            files = [(p.name, p.read_text()) for p in cue_files(d, False)]
            write_case(f"cuenv/{kind}/{d.name}", f"cuenv/{d.relative_to(cuenv)}", [mod] + files, vendor=vend)
    for kind in ("modules", "modules-reject"):
        for d in sorted(p for p in (td / kind).iterdir() if p.is_dir()):
            all_files = cue_files(d, True)
            files = [(str(p.relative_to(d)), p.read_text()) for p in all_files]
            for sub in sorted({p.parent.relative_to(d) for p in all_files}):
                name = "root" if str(sub) == "." else str(sub).replace("/", "-")
                args = [] if str(sub) == "." else [f"./{sub}"]
                write_case(f"cuenv/{kind}/{d.name}/{name}", f"cuenv/{d.relative_to(cuenv)}", [mod] + files, args, vend)
    dirs = sorted({p.parent for b in ("examples", "docs/src/showcase") for p in cue_files(cuenv / b, True)})
    for d in dirs:
        rel = d.relative_to(cuenv)
        files = [(p.name, p.read_text()) for p in cue_files(d, False)]
        if any("scriptDirs" in c for _, c in files):
            skipped.append((str(rel), "needs scripts.gen.cue generated by cuenv"))
            continue
        case = str(rel).replace("docs/src/", "")
        write_case(f"cuenv/{case}", f"cuenv/{rel}", [mod] + files, vendor=vend)
    for r in sorted((cuenv / "examples").rglob(".rules.cue")):
        rel = r.parent.relative_to(cuenv)
        write_case(f"cuenv/rules/{r.parent.name}", f"cuenv/{rel}/.rules.cue",
                   [mod, ("rules.cue", r.read_text())], ["rules.cue"], vend)


def main():
    if sys.argv[1:2] == ["--cuenv-only"]:
        # cuenv is AGPL-3.0: its fixtures are fetched, never committed
        # (scripts/fetch-cuenv-fixtures.sh).
        cuenv = Path(sys.argv[2])
        shutil.rmtree(CASES / "cuenv", ignore_errors=True)
        harvest_cuenv(cuenv)
        for src, why in skipped:
            print(f"skip {src}: {why}")
        return
    cue_src, cuenv = Path(sys.argv[1]), Path(sys.argv[2])
    shutil.rmtree(CASES, ignore_errors=True)
    harvest_cuetxtar("cue", cue_src / "cue/testdata", "**/*.txtar")
    harvest_cuetxtar("pkg", cue_src / "pkg", "**/testdata/*.txtar")
    harvest_scripts(cue_src)
    harvest_cuenv(cuenv)
    for src, why in skipped:
        print(f"skip {src}: {why}")


if __name__ == "__main__":
    main()
