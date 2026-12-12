# cuecue status and handoff

Snapshot: 2026-12-12. Branch `claude/repo-cleanup-2ecc97`, PR
[icepuma/cuecue#1](https://github.com/icepuma/cuecue/pull/1) into an empty `main`.
Tick items off here as they land; keep this file current when you hand over.

## Goal and rules

cuecue is a pure-Rust CUE, pinned to Go `cue` v0.18.0, embeddable by cuenv and
any Rust host. The order of work is fixed:

1. **Phase 1, parity.** Match `cue` v0.18 everywhere: values, field order, exit
   codes, exact error text and positions, every CLI command. ← we are here
2. **Phase 2, speed.** Then optimise against Go's benchmarks (`docs/PERFORMANCE.md`).

Standing rules:
- **No shortcuts.** Root-cause fixes ported from Go's source (not inferred from
  its output). Anything that differs from Go goes in `docs/SHORTCUTS.md` until fixed.
- **Same limits as Go.** No extra caps; host budgets are opt-in.
- **Baselines only grow.** Never remove an id from a baseline file to get green.
- **Never commit the AGPL cuenv fixtures** (`tests/conformance/cases/cuenv`,
  `tests/conformance/vendor`); `scripts/fetch-cuenv-fixtures.sh` regenerates them.
- Commit in logical units; push to the PR after each verified unit. Never
  rebase or force-push the PR branch; changing `main` needs the user's OK.

## Where we are

Measured against `cue` v0.18.0. Latest full runs, per suite.

| Area | Matching `cue` | Notes |
|---|---|---|
| Parser, formatter (v2 and legacy), standard library | 100% | parser 2,046/2,046; `cue fmt` byte-identical |
| Upstream language cases | 538 / 538 | |
| Upstream command cases | 328 / 328 | |
| cuenv cases | 114 / 115 | `services-api` still fails |
| Standard-library cases | 57 / 57 | |
| Export corpus (CLI bytes) | values 926/926, `--out yaml` 430/430 | about 92 cases still differ, almost all in error text |
| CLI test scripts (upstream `testdata/script`) | 487 pass, 3 fail, 31 unsupported | |
| JSON Schema / OpenAPI / CRDs, both directions | all of Go's cases | |
| Registry and every `cue mod` command | complete | module zips byte-identical |
| `cue trim` | 89 / 92 | |
| Open entries in `docs/SHORTCUTS.md` | 9 | plus the Go-limit table |

## Checklist

### In flight (verify, merge, push)

- [x] Push `1585424`: Go's `dep.go` ported in full, plus `cue def -l`
      file comments. Fixes `eval_issue4449`, `eval_issue2944`, `def_issue3476`.
      Needs one green full check (earlier runs were frozen by the Mac sleeping).
- [x] `def_comments`: fix is uncommitted in the runner's worktree
      (`worktree-agent-a617944054fd42b44`); verify, commit, merge.
- [x] `alias_target_version` script (Go's `carriedExperiments`).
- [x] Go's `astutil.Resolve` checks after parsing ("cannot have both alias and
      field…", "alias redeclared", …) as parse errors, one shared copy in
      `cuecue-syntax` (inspect, `worktree-agent-a7de8af31371d14e3`).
- [x] Lets resolved through the let vertex, as Go.
- [ ] Go's semantics for references into a disjunct in progress, replacing
      `current_disjunct`, then `issue4430`. Parked work on local branches (not
      pushed): `e2-disj-wip@b175890` (the port: lookup starts at the disjunct in
      progress, `DerefNonDisjunct`, no forwarding when v is a disjunct) and
      `e2-issue4430-v2@23557d2` (non-rooted `detectCycle` for inline values,
      let `refTarget`, `processResolver`'s structural-cycle check). Merged
      together (one conflict in `add_resolved`), issue4373 and issue4430 pass,
      but `cue/cycle/052_resolved_self-reference_cycles_with_disjunction_with_defaults`
      is lost: it passes today only by field order. It needs Go's yield-mode
      (partial) evaluation of fields read during a disjunct attempt first.
- [x] `eval_ignore` cycle error naming `a` where Go names `b` (export, `eval -c`).
- [x] `eval -i -c` prints non-concrete values as their errors (`eval_ignore` passes).
- [ ] `defaultsMulti` (drops a default). Not crossProduct, which matches Go: in
      `#def: {*{} | {a: string} | {b: string}, ...} & {a: "foo", e: "bar"}` Go's
      typo check accepts `a` in the `{}` disjunct, so the all-default combination
      survives; ours rejects it. A closedness-in-disjuncts fix. Minimal repro:
      `#def: { *{} | {a: string}; *{} | {c: string}; *{} | {e: string} }`,
      `a: #def & {a: "foo"}` (cue: `a: a: "foo"`). With two disjunctions it
      matches; with three only fields from the last are accepted, so closedness
      evidence is lost when a combined pair is crossed with a third. Compare
      `doDisjunct` (disjunct2.go ~601, `cloneRoot`) and `mergeCloseInfo`
      (typocheck.go:1078) with `Extra::allowed`.
- [ ] `issue217`: the engine already drops the `[#A]` arm (export and `x: #A`
      give `string`); only `cue eval` printing the field `#A` itself differs,
      `string | list` vs Go's `string`. Printer/inspect rendering of a chosen
      disjunct (print.rs or inspect/syntax.rs).
- [ ] `issue3571`: extra incomplete paths under `simplified.in.in.*` and different
      positions; Go reports only `simplified.in.x.in` and `simplified.in.x.x`.
      Not investigated; possibly value copying/sharing under `#T` embedding.
- [ ] cuenv `services-api`.
- [ ] Legacy embed closedness (pre-v0.18 modules): `#B2 & #A2` wrongly allowed
      when `#B2` embeds a definition (`definitions/embed` reclose3,
      `disjunctions/embed`, `definitions/exclude`). An earlier attempt broke
      reclose3.x (a definition reached twice shares one group); port Go's legacy
      closedness properly.
- [ ] Closedness queue on paused branch `14c7c62` (E3): untested runaway fixes.
      Its own copy of unevaluated-arc printing duplicates `e83d587`; keep one.
- [ ] About 92 export-corpus error messages: mostly which conflicting values Go
      names, their order, and positions (CLI agent's list; `docs/PARITY.md`).

### CLI

- [x] `cue eval` printed a passing `matchN`; a conflict with `matchN`'s data
      copy printed `struct` where cue prints `{}` (Go's `finalCfg`, `updateNodeType`).

- [x] A pattern alias referenced outside its pattern (`labels.txtar`, `Z`) gives
      two extra compiler errors cue doesn't (`unreferenced alias…`, `reference "Z" not found`).

- [x] `encoding_comments`, `vet_issue1319`, `export_incomplete`.
- [ ] `export_issue3986`: one extra error left (`undefined field: #Foo_typo` from
      `yaml.Marshal`). Go loses matchN's `AddBottom` errors when a `cue.Value` API
      builtin finalizes its argument in a fresh `OpContext`; matching it means
      tracking which context first finalized a vertex. Builtins now validate
      their arguments with Go's `Validate` (`Concrete(true)`), not export.
- [ ] `eval_try_err` (needs the `try` experiment), plus the language ones above.
- [x] `openapi generate` in the CLI reports Go's `openapiError`.
- [x] `can_share` (`engine/share.rs`) follows Go's `shareIfPossible` (except the
      `ClosedRecursive` timing, in `docs/SHORTCUTS.md`); was: differs: refuses
      fields closed by an enclosing definition that Go shares, and has no let/dynamic
      arc refusal. Port the exact conditions, then real sharing in temporaries.
- [ ] `try` experiment (paused branch `49aec05`, hook in `sched.rs`
      `run_unstarted`).
- [ ] `cue add --list` (currently refused): run stdin as a `text/template`, as Go.
- [ ] Paused `cue fix`/trim branch `b11d680`: `eval -c` concrete printing and a
      `resolve.rs` field-reference change, unverified; trim's last 3 cases.
- Out of scope for v1: `cue get go`, LSP (most of the 31 unsupported scripts).

### Shortcuts to remove (`docs/SHORTCUTS.md`)

- [ ] Vertex reset recycles arcs; Go never resets (add conjuncts to a live evaluation).
- [ ] Inline struct arcs evaluated eagerly; Go completes them shallowly.
- [ ] Duplicate quoting helpers (four crates) and duplicate `IsPrint` tables.
- [ ] Time zone abbreviations get offset 0.
- [ ] Schema markers and trim's sort (groups 8–9).
- [ ] CLI memory stats via env vars; `cue add --list` (see above).
- [ ] Remove the opt-level-2 dev profile once the slow cases are fixed in phase 2.

### Not started

- [ ] Field-level incremental evaluation (file and package layers exist in the loader).
- [ ] Phase 2: speed against Go's benchmarks (`docs/PERFORMANCE.md`, `cuecue-bench`).
- [ ] Merge PR #1 into `main` (the user's call).

## How to work on it

- **Oracle:** `cue` v0.18.0 on `PATH`. Read Go's source for semantics:
  `git clone --depth 1 --branch v0.18.0 https://github.com/cue-lang/cue`.
- **Fixtures:** run `scripts/fetch-cuenv-fixtures.sh` once for the cuenv cases.
- **Full check before every push** (from a clean `git archive` copy of HEAD,
  with the cuenv fixtures copied in):
  `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`,
  `cargo nextest list` (must list the `script` test once), then
  `cargo nextest run --workspace --all-features --profile ci --no-fail-fast`.
  Write nextest output to a file, not through `sort`, so a stuck test is visible.
- **Baselines:** `tests/conformance/baseline.txt`,
  `crates/cuecue-cli/tests/{script,export}-baseline.txt`. A newly passing id is
  added; a missing id fails the ratchet.
- **Parallel agents:** one branch per agent (`worktree-agent-<id>`); each merges
  the PR branch first, runs one full check, then hands over `branch@hash`. Only
  the coordinator merges into the PR branch.
- **Machine:** keep the Mac awake and on power for long runs. Sleep freezes test
  processes while timeouts keep counting, which looks like a hang.
- **Known stray change:** `crates/cuecue-eval/src/ir.rs` in the main worktree
  has three uncommitted `#[allow(dead_code)]` removals of unknown origin; don't
  commit them by accident.
