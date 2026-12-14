"""Builds docs/PARITY.md from the raw suite output of scripts/parity-report.sh.

Usage: parity_report.py RAW_DIR|NEXTEST_LOG COMMIT [CUECUE_BINARY] > PARITY.md

A combined nextest log must include the output of each passing test. Use the
raw directory for failed runs so the per-case differences are available.

Every failing case is grouped by a cause computed from the shape of its diff, and given
an owning crate. Both are a first triage from fixed rules (see `classify_*`), not a
diagnosis: a case lands in the group its diff looks like, and routing may move it.
"""

import json
import os
import re
import subprocess
import sys
import tempfile
from collections import defaultdict
from pathlib import Path

RAW = Path(sys.argv[1])
COMMIT = sys.argv[2] if len(sys.argv) > 2 else "?"
NO_RESULT = "no result (see log)"


def nextest_logs(path):
    """Separate the captured suite output from other tests with similar summaries."""
    text = path.read_text(errors="replace")
    summary = re.search(r"^ +Summary \[.*?\] (\d+) tests run: \1 passed(?: \(.*?\))?, 0 skipped$", text, re.M)
    records = re.split(r"^ +PASS +\[.*?\] +\( *\d+/\d+\) ", text, flags=re.M)[1:]
    if not summary or len(records) != int(summary.group(1)):
        raise SystemExit("Expected a complete passing nextest run with no skipped tests")
    logs = defaultdict(list)
    for block in records:
        test, _, output = block.partition("\n")
        if test.startswith("cuecue-schema::"):
            name = "schema.log"
        else:
            name = {
                "cuecue-conformance::corpus corpus": "conformance.log",
                "cuecue-conformance export::incremental::incremental_matches_cold_corpus": "incremental.log",
                "cuecue-cli::export_corpus export_corpus": "export.log",
                "cuecue-cli::export_corpus get_go_standard_library": "export.log",
                "cuecue-cli::export_corpus get_go_declarations": "export.log",
                "cuecue-cli::yaml_resolution preview_decoder_corpus": "preview-yaml.log",
                "cuecue-cli::script scripts": "scripts.log",
            }.get(test)
        if name:
            logs[name].append(re.sub("^    ", "", output, flags=re.M))
    return {name: "\n".join(parts) for name, parts in logs.items()}, summary.group(1)


LOGS, TEST_COUNT = nextest_logs(RAW) if RAW.is_file() else ({}, None)


def read(name):
    if TEST_COUNT:
        return LOGS.get(name, "")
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
    # Report::table prints suite, total, pass, fail, and matching/compared messages.
    table = re.findall(r"^ *\S+ +(\d+) +(\d+) +(\d+) +(\d+)/(\d+) *$", read("conformance.log"), re.M)
    if not table:
        return NO_RESULT, rows
    total, passed, failed, matched, compared = (sum(map(int, col)) for col in zip(*table))
    if passed + failed != total or matched > compared:
        raise SystemExit("Inconsistent conformance totals")
    if len(rows) != failed + compared - matched:
        raise SystemExit("The conformance failure details do not match the suite totals")
    summary = f"{passed}/{total} pass, error messages {matched}/{compared} exact"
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
    m = re.search(r"^(?:test export_corpus \.\.\. )?export corpus: (.*)$", read("export.log"), re.M)
    preview = re.search(r"preview YAML export: (\d+/\d+ exact)", read("export.log"))
    if not m or not preview:
        return NO_RESULT, rows
    return f"{m[1]}, preview YAML {preview[1]}", rows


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
    m = re.search(r"^(?:test scripts \.\.\. )?scripts: (.*)$", read("scripts.log"), re.M)
    return (m.group(1) if m else NO_RESULT), rows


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
        if TEST_COUNT and m.group(2) != m.group(3):
            raise SystemExit(f"Use raw suite logs to diagnose differences in {suite}")
        sums.append(f"{suite} {m.group(2)}/{m.group(3)}")
        for name, body in pending:
            w, g = want_got(body)
            rows.append((f"{suite}: {name}", suite, "schema", first_diff(w, g)))
        pending = []
    return ("<br>".join(sorted(sums)) if sums else NO_RESULT), rows


def get_go():
    log = read("export.log")
    packages = re.search(r"get go: (\d+)/(\d+) standard packages match", log)
    decls = re.search(r"get go: (\d+) exact declaration comparisons", log)
    if not packages or not decls or packages[1] != packages[2]:
        return NO_RESULT, []
    return (f"{packages[1]}/{packages[2]} standard packages, "
            f"{decls[1]} exact declaration comparisons"), []


def preview_yaml():
    log = read("preview-yaml.log")
    total = re.search(r"preview YAML: (\d+)/(\d+) exact", log)
    rows = [(case, "YAML decoding", "encoding", detail)
            for case, detail in re.findall(r"^preview difference (.+?\.yaml) (.*)$", log, re.M)]
    if not total or int(total[2]) - int(total[1]) != len(rows):
        return NO_RESULT, rows
    return f"{total[1]}/{total[2]} exact", rows


def incremental():
    result = re.search(r"Verified (\d+ cases, \d+ instances, \d+ load errors, \d+ reused fields, \d+ reused after edits)",
                       read("incremental.log"))
    return (result[1] if result else NO_RESULT), []


def main():
    suites = [
        ("Conformance corpus (embedding API)", conformance()),
        ("`cuecue export` on the corpus (CLI bytes)", export()),
        ("Preview YAML decoder (`CUE_EXPERIMENT=yamlgoccy`)", preview_yaml()),
        ("CLI scripts (`cmd/cue/cmd/testdata/script`)", scripts()),
        ("Schema ratchets", schema()),
        ("`cuecue get go`", get_go()),
        ("Incremental builds compared with fresh builds", incremental()),
    ]
    print("# Parity with cue v0.18.0\n")
    if TEST_COUNT:
        if any(summary == NO_RESULT for _, (summary, _) in suites):
            raise SystemExit("Missing suite output. Run nextest with --success-output immediate")
        print(f"Generated by `scripts/parity_report.py` at {COMMIT}.")
        print(f"All {TEST_COUNT} tests in the nextest run passed. No tests were skipped.\n")
    else:
        print(f"Generated by `scripts/parity-report.sh` at {COMMIT}.\n")
    print("The results apply to the cases below. They do not establish full feature parity.\n")
    print("| Suite | Result | Failing |\n|---|---|---|")
    for title, (summary, rows) in suites:
        failing = "—" if summary == NO_RESULT and not rows else len(rows)
        print(f"| {title} | {summary} | {failing} |")
    if all(summary != NO_RESULT and not rows for _, (summary, rows) in suites):
        return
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
        print("\nThe report lists each diagnostic difference shared by the API and CLI only once.")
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


# Compare CUE counters only. Process resource usage depends on the host.
STATS_INPUTS = [
    "x: {for k, v in {p: 1, q: 2} {(k): v}}",
    "a?: 1, b!: int, c: 2, _h: 3, #D: {x: int}",
    "#A: {a: int, b?: string}, x: #A & {a: 1}, y: x.a + 1",
    "let X = {a: 1}, b: X.a, c: [for v in [1,2] {v * 2}]",
    "a: {x: 1} | {x: 2}, a: x: 1",
    "#D: {x: int}, v: #D & {x: 1}",
    "#A: {a: int}, x: #A, x: a: 1",
    'a: int | string, a: 1, b: *"x" | string',
    "a: [1,2]|[1,2]",
    "a:{x:1}|{x:1},b:a",
    "a:1|1,b:a & 1",
    "a:*1|2, b:a|a",
    "let A=1 | 1, a:A",
    "x:len({a:1}), y:len({a:2})",
    "a:[for v in [1,2] {{x:v,y:v+1}.x}]",
    "x: [for v in [{a:1},{a:2}] {v.a}]",
    "a:{x:1,y:1&2}.x",
    "a:{x:1,y:1/0}.x",
    "a:{x:1,y:_|_}.x",
]


def measure_stats(binary):
    version = subprocess.check_output(["cue", "version"], text=True).splitlines()[0]
    if version != "cue version v0.18.0":
        raise SystemExit(f"Expected cue version v0.18.0, got {version}")
    binary = Path(binary).resolve()
    runs = []
    with tempfile.TemporaryDirectory() as work:
        stats = Path(work) / "stats.json"
        for source in STATS_INPUTS:
            for cmd in ("export", "def"):
                pair = []
                for exe in ("cue", binary):
                    result = subprocess.run(
                        [exe, cmd, "-"], input=source + "\n", text=True, cwd=work,
                        capture_output=True, timeout=30, env=dict(os.environ, CUE_STATS_FILE=str(stats)),
                    )
                    # Exporting a required field without a value must fail.
                    if result.returncode not in (0, 1) or not stats.exists():
                        raise SystemExit(f"{exe} {cmd} failed for {source}: {result.stderr}")
                    pair.append((result.returncode, json.loads(stats.read_text())["CUE"]))
                    stats.unlink()
                if pair[0][0] != pair[1][0]:
                    raise SystemExit(f"Different exit codes for {cmd} on {source}")
                runs.append((cmd, source, pair[0][1], pair[1][1]))
    return runs


def report_stats():
    print("\n## Evaluation statistics (`CUE_STATS_FILE`)\n")
    path = RAW / "stats.json"
    if len(sys.argv) > 3:
        runs = measure_stats(sys.argv[3])
        if not TEST_COUNT:
            path.write_text(json.dumps(runs, indent=2))
    elif path.exists():
        runs = json.loads(path.read_text())
    else:
        print("No counter measurements in the suite logs.")
        return
    gaps = []
    for cmd, source, go, rust in runs:
        diff = [f"{k} {go.get(k, '-')}/{rust.get(k, '-')}" for k in sorted(go.keys() | rust.keys())
                if go.get(k) != rust.get(k)]
        if diff:
            gaps.append(f"- `{cmd}` on `{source}` ({', '.join(diff)})")
    print(f"All CUE counters match in {len(runs) - len(gaps)} of {len(runs)} runs.")
    if gaps:
        print("Each pair shows the Go count followed by the Rust count.\n")
        print("\n".join(gaps))


main()
report_stats()
