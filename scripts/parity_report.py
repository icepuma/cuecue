"""Builds docs/PARITY.md from the raw suite output of scripts/parity-report.sh.

Usage: parity_report.py RAW_DIR COMMIT > PARITY.md

Every failing case is grouped by a cause computed from the shape of its diff, and given
an owning crate. Both are a first triage from fixed rules (see `classify_*`), not a
diagnosis: a case lands in the group its diff looks like, and routing may move it.
"""

import json
import re
import sys
from collections import defaultdict
from pathlib import Path

RAW = Path(sys.argv[1])
COMMIT = sys.argv[2] if len(sys.argv) > 2 else "?"
NO_RESULT = "no result (see log)"


def read(name):
    p = RAW / name
    return p.read_text(errors="replace") if p.exists() else ""


def blocks(text):
    """`=== head` blocks: [(head, body)]."""
    out = []
    for chunk in re.split(r"^=== ", text, flags=re.M)[1:]:
        head, _, body = chunk.partition("\n")
        out.append((head.strip(), body))
    return out


def want_got(body):
    """Splits a `--- want ... --- got ...` body."""
    m = re.match(r"--- want\n(.*?)\n--- got\n(.*)\Z", body, flags=re.S)
    return (m.group(1), m.group(2).rstrip("\n")) if m else ("", body)


def first_diff(want, got):
    """The first differing line pair as `want: ... / got: ...`, cut to a table cell."""
    w, g = want.splitlines(), got.splitlines()
    for i in range(max(len(w), len(g))):
        a = w[i] if i < len(w) else "(end)"
        b = g[i] if i < len(g) else "(end)"
        if a != b:
            return f"want `{cut(a)}` got `{cut(b)}`"
    return "differs in trailing whitespace"


def cut(s, n=90):
    s = s.replace("|", "\\|").replace("`", "'")
    return s if len(s) <= n else s[: n - 1] + "…"


# --- error lists -------------------------------------------------------------------------


def errors(text):
    """`cue`'s printed error list as [(message, [positions])]."""
    out = []
    for line in text.splitlines():
        if line.startswith("    ") and out:
            out[-1][1].append(line.strip())
        else:
            out.append((line, []))
    return [(m, tuple(p)) for m, p in out]


def bare_path(p):
    return p[2:] if p.startswith("./") else p


def classify_msg(want, got):
    """Cause and owner of an error message mismatch (both runs failed)."""
    w, g = errors(want), errors(got)
    if sorted(w) == sorted(g):
        return "error order (cue/errors Sanitize: sort by position, path)", "cli"
    if sorted(set(g)) == sorted(set(w)):
        return "duplicate errors (cue/errors Sanitize: dedup)", "cli"
    wm, gm = [m for m, _ in w], [m for m, _ in g]
    if wm == gm:
        wp = [sorted(p) for _, p in w]
        gp = [sorted(p) for _, p in g]
        if wp == gp:
            return "position order within an error", "eval"
        if [[bare_path(x) for x in p] for p in wp] == [[bare_path(x) for x in p] for p in gp]:
            return "position path spelling (./ prefix)", "cli"
        return "positions differ", "eval"
    if sorted(wm) == sorted(gm):
        return "error order with differing positions", "eval"
    strip = lambda m: re.sub(r"^\S+?: ", "", m, count=1)  # noqa: E731
    if [strip(m) for m in wm] == [strip(m) for m in gm]:
        return "error path differs", "eval"
    if len(wm) != len(gm):
        return "different number of errors", "eval"
    if "(and " in got or "(and " in want:
        return "error count summary '(and N more errors)'", "eval"
    return "message text differs", "eval"


def classify_exit(want, got):
    """Cause and owner when the export outcome or stdout differs."""
    wf, gf = want.startswith("(failed)"), got.startswith("(failed)") or got.startswith("(")
    if wf and not gf:
        return "cue fails, cuecue succeeds", "eval"
    if gf and not wf:
        if "timed out" in got:
            return "timeout (hang)", "eval"
        if re.search(r"cannot find package|import|module|cannot load|no CUE files", got):
            return "cuecue fails to load where cue succeeds", "loader"
        if "not yet supported" in got:
            return "not implemented in cuecue", "cli"
        return "cuecue fails where cue succeeds", "eval"
    try:
        same = json.loads(want) == json.loads(got)
    except ValueError:
        same = False
    if same:
        return "JSON text differs, same value (number/escape formatting)", "encoding"
    return "exported value differs", "eval"


# --- suites ------------------------------------------------------------------------------


def conformance():
    rows = []
    for case, why in blocks(read("conformance.failures")):
        head = why.splitlines()[0] if why else ""
        if case.endswith(" msg"):
            want, got = want_got(why)
            cause, owner = classify_msg(want, got)
            rows.append((f"{case[:-4]} (msg)", cause, owner, first_diff(want.rstrip(), got.rstrip())))
        elif head.startswith("export differs"):
            lines = why.splitlines()
            w = lines[1][len("want: ") :] if len(lines) > 1 else ""
            g = lines[2][len("got:  ") :] if len(lines) > 2 else ""
            rows.append((case, "exported value differs", "eval", first_diff(w, g)))
        elif head.startswith("unexpected error: unsupported"):
            # The embedding-API runner takes no CLI flags or qualifiers; the export suite
            # runs these cases through the CLI.
            rows.append(
                (case, "CLI-only arguments (covered by the export suite)", "conformance runner",
                 f"`{cut(head[len('unexpected error: '):])}`")
            )
        elif head.startswith("unexpected error"):
            loader = re.search(r"cannot find package|import|module", why)
            rows.append(
                (
                    case,
                    "cuecue fails where cue succeeds",
                    "loader" if loader else "eval",
                    f"`{cut(head[len('unexpected error: '):])}`",
                )
            )
        elif head.startswith("expected error"):
            rows.append((case, "cue fails, cuecue succeeds", "eval", f"`{cut(head)}`"))
        else:
            rows.append((case, "other", "eval", f"`{cut(head)}`"))
    table = re.findall(r"^(\S+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)/(\d+)$", read("conformance.log"), re.M)
    total = [sum(int(r[i]) for r in table) for i in range(1, 7)]
    summary = (
        f"{total[1]}/{total[0] - total[3]} pass ({total[3]} skipped), "
        f"error messages {total[4]}/{total[5]} exact" if table else NO_RESULT
    )
    return summary, rows


def export():
    rows = []
    for head, body in blocks(read("export.failures")):
        case, _, kind = head.rpartition(" ")
        want, got = want_got(body)
        if kind == "msg":
            cause, owner = classify_msg(want, got)
        elif kind == "exit":
            cause, owner = classify_exit(want, got)
        else:
            cause, owner = "--out yaml differs", "encoding"
        rows.append((f"{case} ({kind})", cause, owner, first_diff(want, got)))
    m = re.search(r"^export corpus: .*$", read("export.log"), re.M)
    return (m.group(0)[len("export corpus: ") :] if m else NO_RESULT), rows


SCRIPT_OWNERS = [
    (r"^(help|version|get_go_|language_version_getgo|lsp_|pprof)", "cli"),
    (r"^fmt", "cli"),
    (r"(jsonschema|openapi|crd)", "schema"),
    (r"^(import|encoding|filetypes)", "encoding"),
    (r"^(embed|load|pkg|mod|inside|stdin|cmd_)", "loader"),
    (r"^(def|eval_toplevel|export_cue|export_compact)", "inspect/printer"),
]


def scripts():
    rows = []
    for name, why in blocks(read("scripts.failures")):
        # Keep the failing path relative to the script's working directory.
        why = re.sub(r"/[^\s]*?/cuecue-script-\d+/script-" + re.escape(name) + "/", "$WORK/", why)
        lines = why.splitlines()
        head = lines[0] if lines else ""
        cmd = re.sub(r"^line \d+: ", "", head)
        owner = next((o for p, o in SCRIPT_OWNERS if re.search(p, name)), None)
        if "unexpected success" in why:
            cause = "cuecue succeeds where cue fails"
        elif "unexpected failure" in why:
            cause = "cuecue fails where cue succeeds"
        elif "timed out" in why:
            cause = "timeout (hang)"
        elif cmd.startswith(("cmp stderr", "cmpenv stderr")) or re.match(r"!? ?stderr", cmd):
            cause = "stderr differs"
        elif cmd.startswith(("cmp", "cmpenv")) or re.match(r"!? ?stdout", cmd):
            cause = "stdout or file differs"
        else:
            cause = "other"
        if owner is None:
            owner = "eval" if cause != "stdout or file differs" else "inspect/printer"
        # The first expected/actual line pair the runner printed.
        w = g = ""
        if "--- want" in why or "--- " in why:
            parts = re.split(r"^--- (\S+)\n", why, flags=re.M)
            if len(parts) >= 5:
                g, w = parts[2], parts[4]
        summary = first_diff(w, g) if (w or g) else f"`{cut(' '.join(lines[1:3]))}`"
        rows.append((name, f"{cause}: `{cut(cmd, 60)}`" if cause == "other" else cause, owner, summary))
    m = re.search(r"^scripts: .*$", read("scripts.log"), re.M)
    return (m.group(0)[len("scripts: ") :] if m else NO_RESULT), rows


def schema():
    rows, pending, sums = [], [], []
    # With --nocapture, the first failure can share a line with the test name.
    log = re.sub(r"^test \S+ \.\.\. ", "", read("schema.log"), flags=re.M)
    for chunk in re.split(r"^(?==== |\S[^\n]*: \d+/\d+ agree)", log, flags=re.M):
        if chunk.startswith("=== "):
            head, _, body = chunk[4:].partition("\n")
            pending.append((head.strip(), body))
            continue
        m = re.match(r"(\S[^\n]*?): (\d+)/(\d+) agree", chunk)
        if not m:
            continue
        suite = m.group(1)
        sums.append(f"{suite} {m.group(2)}/{m.group(3)}")
        for name, body in pending:
            w, g = want_got(body)
            rows.append((f"{suite}: {name}", suite, "schema", first_diff(w, g)))
        pending = []
    return ("; ".join(sums) if sums else NO_RESULT), rows


def main():
    suites = [
        ("Conformance corpus (embedding API)", conformance()),
        ("`cuecue export` on the corpus (CLI bytes)", export()),
        ("CLI scripts (`cmd/cue/cmd/testdata/script`)", scripts()),
        ("Schema ratchets", schema()),
    ]
    print(f"# Parity with cue v0.18.0\n")
    print(
        f"Generated by `scripts/parity-report.sh` at {COMMIT}.\n"
        "The report groups differences by their first visible symptom. Check the cause before you make a change.\n"
    )
    print("| Suite | Result | Failing |\n|---|---|---|")
    for title, (summary, rows) in suites:
        print(f"| {title} | {summary} | {len(rows)} |")
    # Report both suite totals. List a shared diagnostic only once when the
    # full expected and actual messages agree across runners.
    def messages(suite):
        return {
            head: tuple(part.rstrip() for part in want_got(body))
            for head, body in blocks(read(suite + ".failures")) if head.endswith(" msg")
        }

    api = messages("conformance")
    cli = messages("export")
    common = {f"{key[:-4]} (msg)" for key in api if api[key] == cli.get(key)}
    if common:
        print(f"\nThe API and CLI have {len(common)} identical diagnostic differences. The list below shows them once.")
        suites = [
            ("Shared API and CLI diagnostics", ("", [r for r in suites[0][1][1] if r[0] in common])),
            *(("Other differences in " + title, (summary, [r for r in rows if r[0] not in common]))
              for title, (summary, rows) in suites[:2]),
            *suites[2:],
        ]
    by_owner = defaultdict(int)
    for _, (_, rows) in suites:
        for r in rows:
            by_owner[r[2]] += 1
    print("\n| Owner | Failing |\n|---|---|")
    for o, n in sorted(by_owner.items(), key=lambda x: -x[1]):
        print(f"| {o} | {n} |")
    for title, (summary, rows) in suites:
        print(f"\n## {title}\n")
        if not rows:
            print("No other differences." if summary != NO_RESULT else "No result. See the suite log.")
            continue
        groups = defaultdict(list)
        for case, cause, owner, diff in rows:
            groups[(owner, cause)].append((case, diff))
        for (owner, cause), cases in sorted(groups.items(), key=lambda x: (-len(x[1]), x[0])):
            print(f"\n### {cause} ({owner}, {len(cases)})\n")
            for case, diff in sorted(cases):
                print(f"- `{case}`: {diff}")
    print(STATS_GAPS, end="")


# Evaluation statistics (`CUE_STATS_FILE`) no suite measures yet: counter values differing
# from `cue` v0.18.0 (Go/cuecue), found by comparing against Go by hand. Delete an entry
# when it matches.
STATS_GAPS = """
## Evaluation statistics (`CUE_STATS_FILE`)

`stats.txtar` passes. Counter values are parity too; these differ (Go/cuecue). Delete an
entry when it matches.

### counter differs: evaluation order or laziness (eval, 7 runs)

- `x: {for k, v in {p: 1, q: 2} {(k): v}}` (`export`): Unifications 7/5, Conjuncts 11/9,
  ConjunctInfos 7/5. Go's `ForClause.yield` runs each source arc to `arcTypeKnown`
  (`a.getState(c).process`), which unifies `p` and `q`; cuecue reads the source arcs'
  conjuncts without evaluating them.
- same (`def`): Unifications 9/5, Conjuncts 13/9, ConjunctInfos 9/5, Freed 6/4, Reused 1/0,
  Allocs 8/7. As above, plus Go's `export.Def` finalizes two value vertices
  (`mergeValues`) that cuecue does not build.
- `a?: 1, b!: int, c: 2, _h: 3, #D: {x: int}` (`export`): Unifications 7/5, Conjuncts 7/5,
  ConjunctInfos 7/5, OrderEdges 0/4. Go's `cue export` validates before encoding
  (`Validate(Concrete)` finalizes the optional and required fields too) and stops at
  `b: field is required` before any toposort; cuecue leaves optional/required fields
  unevaluated and sorts fields while exporting.
- `#A: {a: int, b?: string}, x: #A & {a: 1}, y: x.a + 1` (`export`): Unifications 8/6,
  Conjuncts 11/9, ConjunctInfos 10/8. Go finalizes the optional `b` of `#A` and of `x`;
  cuecue leaves optional fields unevaluated.
- `let X = {a: 1}, b: X.a, c: [for v in [1,2] {v * 2}]` (`export`): Unifications 10/9,
  NumCloseIDs 0/1, ConjunctInfos 10/9, Freed 7/5, Reused 2/0, Allocs 8/10. Go evaluates the
  let as an arc of the root and `X.a` through it, frees the let at its own finalization
  (`reclaimTempBuffers`), and evaluates the list source as an inline vertex reusing those
  node contexts; cuecue's let vertex is never finalized, `X.a` resolves without evaluating
  the arc (and takes a closedness ID Go's shared reference does not), and the source
  elements are evaluated later.
- `a: {x: 1} | {x: 2}, a: x: 1` (`export`): Unifications 3/4, Conjuncts 8/9,
  ConjunctInfos 3/4; (`def`): Unifications 6/5, Conjuncts 11/10, ConjunctInfos 6/5,
  Freed 8/6, Reused 2/0. Not traced yet; Go also counts 3 GenerationMismatch here (see
  below), so its disjunct overlay likely evaluates the struct disjuncts differently.

### counter not ported (eval)

- MaxReqSets: Go's `getReqSets` (`typocheck.go`) counts the largest set of typo-check
  requirement sets a node gets (`#D: {x: int}, v: #D & {x: 1}`: 1/0 under `export` and
  `def`; also `#A: {a: int, b?: string}, x: #A & {a: 1}, y: x.a + 1` and
  `#A: {a: int}, x: #A, x: a: 1`). Needs Go's requirement sets (`reqDefIDs`, `filterTop`,
  `markIgnored`) beside our closedness model.
- GenerationMismatch: Go counts a disjunct overlay found on a node of an older generation
  (`unify.go`; `a: int | string, a: 1, b: *"x" | string`: 1/0, and the `{x: 1} | {x: 2}`
  case above: 3/0). cuecue's disjuncts are fresh vertices with no overlay generations.
"""


main()
