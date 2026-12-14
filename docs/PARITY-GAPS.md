# Open work for CUE v0.18.0 parity

Updated 2026-12-14. [Suite results](PARITY.md) cover the recorded tests.
This list tracks failures outside those tests and the checks still due.
The counts below refer to different sets of inputs. Do not add them to
calculate a percentage of the language.

## Replay results

The first run of [parity_gaps.py](../scripts/parity_gaps.py) found 86
differences in 200 comparisons at `7560fb25`. A separate Go comparison
found two more under G5. The build with the fixes in `ab346a7d` matched
**202 of 202**. All inputs remain in the script. The repeat at `79cf0f39` also passed.
F2 and F3 add three comparisons to the original 202. The local result is **204 of 205**. F3 still fails.

| ID | Before | After | What the comparison checks |
|---|---:|---:|---|
| E2 | 0/3 | 3/3 | Two failed guards. Reading `_c.v` must fail. Reading `_c.y` or `_c.w` must retain both errors. |
| E1 | 0/10 | 10/10 | A failed guard and another declaration of `v:1`. Report the conflict on the correct read. |
| G1 | 0/1 | 1/1 | Assign an `error` to an array of length `-1`. Keep the type assertion diagnostic. |
| G2 | 0/6 | 6/6 | Report the array assignment before the recursive type error for `T`, its alias and a named type. |
| G5 | 0/2 | 2/2 | After `type T T`, report only the recursive type error for `var X T=1` and `var a T;var X=a+1`. |
| F2 | 0/2 | 2/2 | Preserve the path of a missing field in a pattern with a cyclic alias. |
| F3 | 0/1 | 0/1 | Retain the scalar conflict between repeated alternatives under a bound. |
| D1 | 114/180 | 180/180 | Compare the node types and which arguments share addresses in each process. |

Run the following commands at the repository root with Go CUE v0.18.0 on
`PATH`. Set `CUECUE` to the built executable if Cargo uses a custom target.
The script prints each failing input and both results. A difference, crash
or timeout fails the run. D1 numbers addresses in order of first use within
each process. This tests identity relationships. It cannot prove byte equality
of addresses between processes.

```sh
cargo build --locked -p cuecue-cli
CUECUE="${CARGO_TARGET_DIR:-target}/debug/cuecue" python3 -I scripts/parity_gaps.py
```

For each fix, add a regression test, rerun the comparison and record the
commit and result here. Keep the inputs after the fix.

## Verification checklist

- [x] E2 and E1. Run `cargo test --locked -p cuecue-cli --test eval_cycles` and replay all 13 failures.
- [x] G1, G2, G3 and G5. Run `cargo test --locked -p cuecue-cli --test export_corpus get_go` and replay the nine failures.
- [x] D1. Run `cargo test --locked -p cuecue-eval --test debug_messages` and repeat all 180 identity comparisons.
- [ ] G4. Check the remaining Go rules and layouts.
- [ ] D2. Compare the output for invalid format directives.
- [x] A1. Check public inspection methods and compare the selected operations before and after evaluation.
- [x] A2. Run all eight combinations of Serde, registry and codespan-reporting.
- [x] I1. Compare incremental builds and retained values with fresh builds. Check field reuse and source release.
- [ ] F1. Save each failing input and record all timeouts under R1 through R5.
- [ ] V1. Link the final clean report to its tested revision.

## Checks outside the replay script

| ID | Evidence so far | Next check for closure |
|---|---|---|
| G1, G2, G3 and G5 | All 874 focused comparisons matched at `ab346a7d`. They include invalid pointers and deferred map key errors. | All 93 added declarations in [assignments.rs](../crates/cuecue-cli/tests/getgo/assignments.rs) passed in the clean run at `79cf0f39`. All 8,317 declarations matched. |
| G4 | The [feature list](FEATURES.md#go-package-extraction) identifies named types and struct layout as incomplete. | Check named assignments, constant conversions, builtin calls and `unsafe.Sizeof` on each supported target. Record failures by rule and rerun `get_go_target_layout` and all 379 packages. |
| D2 | Two invalid format cases differed in 2,324 checks. The verb `%f` can expose Go runtime fields. | Compare field names, types and values separately from process addresses. Retain all raw differences. |
| F1 | At `7560fb25`, 2,359 of 2,363 inputs matched. Go timed out on the same four inputs as before. | Run all four fuzz targets in [fuzz](../fuzz) and repeat the Go comparison. Record duration, inputs, crashes and failures. Keep a reproducer for each new failure. |
| V1 | The [last full report](PARITY.md) records the verified commit. | Run formatting, Clippy, documentation, all workspace tests, all 521 scripts and doctests on the final revision. Require zero skips. Regenerate the report and push the verified changes. |

## G4. Go type checks still due

These are coverage gaps. A test that passes for one declaration does
not prove that all declarations follow the same rule. Compare valid
and invalid inputs with `cue get go --outfile - .`. Check the exit code,
generated CUE and diagnostics. Add failures to the declaration tests.

- [ ] G4a. Assign named types, aliases and unnamed values with the same underlying type. Include embedded fields and interface methods.
- [ ] G4b. Convert typed and untyped constants at the minimum and maximum values of each target integer type. Include overflow and fractional values.
- [ ] G4c. Check builtin calls with missing arguments, extra arguments, invalid operands and constant results. Compare the first error and its source location.
- [ ] G4d. Check struct padding, trailing zero-size fields and nested arrays with `unsafe.Sizeof`, `Alignof` and `Offsetof`. The current [layout test](../crates/cuecue-cli/tests/export_corpus.rs) selects Linux 386 and amd64. Record the target for each comparison.

## F1. Fuzz failures at `79cf0f39`

The evaluator made 31,485 runs in 182 seconds. The formatter made
52,612 runs and the parser made 92,265 runs in 181 seconds each.
These were local development builds without a sanitizer. The export
test stopped twice. The longer fuzz run is still due.

The [comparison script](../fuzz/diff_oracle.sh) checked 2,363 seed
inputs and 793 new inputs from the evaluator. **3,095 of 3,156 matched**
on exit code, output and error text. Both tools rejected 55 inputs with
different diagnostics. Six comparisons stopped at a resource limit.
The table gives SHA-1 prefixes for individual inputs where available.
A row stays open until a repeat comparison passes.

The local replay at `99443721` matched 49 of the 55 diagnostic cases. The six resource failures
still need a repeat run. The clean report predates these fixes.

| ID | Open / original | What must match |
|---|---:|---|
| F1a | 0/33 | Scanner output for control characters and invalid escape sequences |
| F1b | 0/3 | Default version in experiment errors (`8068863`, `9612894`, `97bb859`) |
| F1c | 0/4 | Optional marker (`305c5ad`), import (`362a127`), tag text (`62ef4eb`), nested error under an invalid label (`a874d3d`) |
| F1d | 0/4 | Argument error order (`089d90a`), quoted package path (`29b248d`), unary validator (`16bdd70`), duration overflow (`4fb243f`) |
| F1e | 0/3 | Conflict locations in `net.ParseCIDR` (`2542fa2`, `e24968b`) and interpolation (`4a9f022`) |
| F1f | 0/1 | Propagate the pattern filter error (`dc0c45f`) |
| F1g | 2/3 | Order of dependent guard errors (`02376e0`), scalar and struct conflict (fixed locally, `eba1e59`), repeated disjunctions (`8d01223`) |
| F1h | 4/4 | Missing disjunction position (`13ee66b`), recursive dependency errors (`8fa6dcf`, `c70d37f`), repeated `matchN` failure (`fa39b08`) |
| F1i | 6/6 | Go timed out on 4540 medium and large. Go reached the memory limit on all three 4603 inputs. Both tools reached it on 4531 large. The four R1 inputs overlap this row. |

The [pattern tests](../crates/cuecue-cli/tests/export_diagnostics.rs)
now pass for `x: {[y]:1}` followed by `y:x`. Both tools export two
empty objects. All 45 focused tests passed locally.

### Additional cases in the replay script

- [x] F2. For `x: {[y.z]:1}` or `x: {[x.z]:1}` followed by `y:x`,
  report the undefined field on `x` only. Both examples now match Go.
- [ ] F3. For `a: >10` followed by two declarations of `a:1|2`,
  report the conflict between 1 and 2 before the bound error.
  This is a reduced example of F1g, input `8d01223`.

### Export checks

The export test first exhausted the second evaluation budget on
`2854-laughs.large`. Both CLIs produced the same 2,374,891 bytes on
both exports. The next run reached the 1 GiB limit on `4512-fanin.large`.
Verify both inputs and repeat the complete export test.

## A2. Public API feature combinations

At `79cf0f39`, all eight runs passed with zero ignored tests. The counts
include doctests. Each run used `cargo test --locked -p cuecue
--no-default-features --no-fail-fast`. Add `--features` with the selected
names separated by commas. The tests include imports after cancellation,
frozen values shared between workers and source release. The registry
integration suite checks credentials, digest rejection and cache reuse
in the full workspace run.

| Features | Tests passed |
|---|---:|
| None | 458 |
| serde | 472 |
| registry | 460 |
| codespan-reporting | 460 |
| serde,registry | 474 |
| serde,codespan-reporting | 474 |
| registry,codespan-reporting | 462 |
| serde,registry,codespan-reporting | 476 |

## Reference failures

These remain open. A passing Rust regression alone cannot establish
a match. See [the reference failure notes](SHORTCUTS.md) for the inputs
and the Rust results. Record a direct comparison when Go returns a result.

| ID | Reference behavior | Inputs |
|---|---|---|
| R1 | Go times out in the standalone run | Issue 4603, its Helm and list variants, and issue 4540 large inline union |
| R2 | Go overflows its stack or panics during evaluation | Required field with a bound, and the recursive list selected by `eval -e a` |
| R3 | Go panics during package extraction | Direct complex constant, three array length declarations and channel constraints on type parameters |
| R4 | Go panics during module loading | Module named `@v0` and a trailing `@` when loading a subdirectory |
| R5 | Go timed out. A separate run crossed the 500 MiB process limit for both variants. | `type T (T);var X T=1` and `type T ((T));var X T=1` |

## Verified fixes

| Commit | Check | Result |
|---|---|---|
| `bdf2c841` | Original 14 language failures | All 533 corpus error messages matched. |
| `1671e7ce` | Nested `close(or(...))` across pending and evaluated items | 866/866 matched, including the 82 former differences. |
| `7560fb25` | Reused bounds and source lifetime | All eight incremental constraint tests passed, including the test that drops the original parse. |
| `771002a0` | D1. Compare vertex copies and shared constraints in both declaration orders. | 180/180 matched, up from 114. |
| `fe76c845` | I1. Check six generations for each of 1,024 instances and 39 load errors across the 1,041 cases. | All 6,144 comparisons passed, including 3,072 edits. Reuse returned to 1,175 fields and 2,533 after edits. |
| `a92707cc` | I1. Repeat the 64 generated builds in [incremental.rs](../crates/cuecue/tests/incremental.rs) and recheck retained values. | All matched fresh builds. The nine constraint tests also passed, including old source release. |
| `a92707cc` | E1 and E2. Preserve guard errors and resolve repeated reads in order. | 10/10 and 3/3 matched. All 2,768 wider evaluator checks passed. |
| `7eb6b80b` | A1. Check lookups after evaluation and list default selection at 8, 9 and 20 members. | The missing field regression now passes. All 28 evaluation, field option, default and frozen value tests passed. |
| `79cf0f39` | A1. Resolve the correct source when two builds use the same filename. | The nine new [inspection tests](../crates/cuecue/tests/inspection.rs) passed. Tests now call all 72 public `Context` methods in [inspect.rs](../crates/cuecue/src/inspect.rs). The count measures direct calls only. |

Performance comparisons follow feature parity. Merging the branch is a
separate decision.
