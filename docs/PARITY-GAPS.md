# Open work for CUE v0.18.0 parity

Updated 2026-12-14. [Suite results](PARITY.md) cover the recorded tests.
This list tracks failures outside those tests and the checks still due.
The counts below refer to different sets of inputs. Do not add them to
calculate a percentage of the language.

## Reproducible differences

The first run of [parity_gaps.py](../scripts/parity_gaps.py) found **86
differences in 200 comparisons** on `7560fb25`. Start with E2. One input
returns a successful export when Go rejects it. The other 85 differences in
this set concern diagnostics. A change in the working tree stays open until
a new run confirms it.

| ID | Matches | First difference | Required result |
|---|---:|---|---|
| E2 | 0/3 | Two failed guards. Reading `_c.v` succeeds in Rust. Reading `_c.y` or `_c.w` loses a second error. | Report the missing field on `_c` for all three reads. Preserve the selector error and positions. |
| E1 | 0/10 | A failed guard precedes another declaration of `v:1`. Rust reports a missing field first. | Match Go's `conflicting values 1 and 1` on the correct read, including repeated reads and dynamic labels. |
| G1 | 0/1 | Assign an `error` to an array type with length `-1`. | Keep both diagnostics and the suffix `need type assertion`. |
| G2 | 0/6 | Define `type T [1]T; type A=T; type B A`. Assign each type to `int` and `bool`. | Report the array assignment before the recursive type error. |
| D1 | 114/180 | Two debug arguments refer to the same field. Rust and Go disagree on which objects share an address. | Match node types, shared references and distinct references in both declaration orders. |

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

- [ ] E2 and E1. Run `cargo test --locked -p cuecue-cli --test eval_cycles` and replay all 13 failures.
- [ ] G1 through G4. Run `cargo test --locked -p cuecue-cli --test export_corpus get_go` and replay the seven failures.
- [ ] D1 and D2. Run `cargo test --locked -p cuecue-eval --test debug_messages` and repeat both format checks.
- [ ] A1 and A2. Record the API coverage and the four feature combinations.
- [ ] I1. Record the number of edited builds, fresh comparisons and fields reused.
- [ ] F1. Save each failing input and record all timeouts under R1 through R4.
- [ ] V1. Link the final clean report to its tested revision.

## Checks outside the 200 comparisons

| ID | Evidence so far | Next check for closure |
|---|---|---|
| G3 | Additional probes found invalid pointer assignments and deferred map key errors. | Verify the 58 proposed declarations for [assignments.rs](../crates/cuecue-cli/tests/getgo/assignments.rs). Compare error order, positions and text. |
| G4 | The [feature list](FEATURES.md#go-package-extraction) identifies named types and struct layout as incomplete. | Check named assignments, constant conversions, builtin calls and `unsafe.Sizeof` on each supported target. Record failures by rule and rerun `get_go_target_layout` and all 379 packages. |
| D2 | Two invalid format cases differed in 2,324 checks. The verb `%f` can expose Go runtime fields. | Compare field names, types and values separately from process addresses. Retain all raw differences. |
| A1 | Kind and default queries now use evaluated alternatives. | Check the public operations in [FEATURES.md](FEATURES.md) against Go before and after evaluation. Include `expr`, `allows`, `equals`, `subsumes`, closed values, optional fields and paths. List any operation without a test. |
| A2 | Host controls have individual tests for budgets, lifetime and cancellation. | Run the facade tests with no features, Serde only, registry only and both. Verify source release after failed imports, frozen values across workers, registry authentication, checksums and cache reuse. |
| I1 | At `7560fb25`, 1,041 cases matched fresh builds. Reuse fell from 1,175 to 1,174 fields and from 2,533 to 2,530 after edits. | Run `incremental_matches_cold_corpus` and generated edit sequences. Compare values, positions and errors with fresh builds. Verify reuse of unaffected fields and release of old source files. |
| F1 | At `7560fb25`, 2,359 of 2,363 inputs matched. Go timed out on the same four inputs as before. | Run all four fuzz targets in [fuzz](../fuzz) and repeat the Go comparison. Record duration, inputs, crashes and failures. Keep a reproducer for each new failure. |
| V1 | The [last full report](PARITY.md) records the verified commit. | Run formatting, Clippy, documentation, all workspace tests, all 521 scripts and doctests on the final revision. Require zero skips. Regenerate the report and push the verified changes. |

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

## Verified fixes

| Commit | Check | Result |
|---|---|---|
| `bdf2c841` | Original 14 language failures | All 533 corpus error messages matched. |
| `1671e7ce` | Nested `close(or(...))` across pending and evaluated items | 866/866 matched, including the 82 former differences. |
| `7560fb25` | Reused bounds and source lifetime | All eight incremental constraint tests passed, including the test that drops the original parse. |

Performance comparisons follow feature parity. Merging the branch is a
separate decision.
