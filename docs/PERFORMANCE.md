# Evaluator performance plan

Research summary (2026-12-11). Paths refer to the Go CUE v0.18.0 source; issue numbers to cue-lang/cue.

## Adopt, in priority order

| # | Technique | Source | Impact | Correctness guard |
|---|---|---|---|---|
| 1 | Property scheduler: tasks wait on `<vertex, property>` (arc exists, scalar, all conjuncts, all subfields, recursive). On a dependency cycle, freeze and unblock. | `internal/core/adt/sched.go`, #2852 | No re-queue loops; basis for laziness | Match Go's unblock order where it affects output |
| 2 | Plain structure sharing: a field whose only conjunct is a reference points at the target. | `share.go`, #2854 | Exponential → linear (billion laughs) | Go's refusals (`shareIfPossible`): node has arcs, target non-rooted/dynamic/`let`, cyclic, errors pending, closed node + open target |
| 3 | Typed-reference sharing: `ref & #D ≡ ref` when the target is already closed by `#D` and other alternatives are disjoint. Cache per definition pair. | rawkode/cue `typed_share.go`; #4512, #4540 | cuenv `dependsOn` chains: exponential → linear | Copy every fork guard (opened, cyclic, cycle-sensitive, disjunct ownership, imported extra fields via a one-off `v & #D` check) |
| 4 | Discriminator quick-check: per disjunct, a few (path, kind/concrete) pairs are checked before any work. | #2851, #4531, fork `selectExclusiveDisjunct`; Malouf et al. 2000 | Quadratic/exponential → linear on tagged unions | Only on paths already concrete or kind-known; respect `!` and optional-bottom fields |
| 5 | Quasi-destructive disjunct evaluation: generation-stamped scratch layer, dropped in O(1) on failure, no full vertex clones. | Tomabechi 1991; `overlay.go`; #4155 | Big constant factor, no GC churn | Remap environments to the settled vertex (fork `SettledEnvironment`) |
| 6 | Linear closedness via definition-ID sets per vertex; `explicitopen` semantics for language v0.18. | `closed.go`, `typocheck.go`, #2853 | Up to 90% on embedding-heavy code | This is semantics: pin it in tests |
| 7 | Hash-consing and memoised meets, only for final, environment-free values. The key includes closedness context and default mode. | Filliâtre & Conchon 2006 | Moderate | Wrong if the key misses context |
| 8 | Lazy API (lookup evaluates only what it needs); imports evaluated once and shared, cached by content hash. | #4558, Dhall | Large for hosts | Export and validate must still surface all conflicts |
| 9 | Native builtins, interned labels, arenas with `u32` ids. | jrsonnet, #4155 | Constant factor | Low |
| 10 | Fine-grained sharing (share unchanged sub-arcs). Last. | #2854, `benchmarks/sharefg.txtar` | Large; Go hasn't done it | High |

## Pitfalls (each has broken Go or the fork)

1. Sharing an open value into a recursively closed node gives the wrong closedness (`reg: {}; #def: sub: reg`).
2. Completing a sibling from inside a disjunct that is later discarded hides cycles or conflicts.
3. Defaults: forward refs that exclude the default (#4530), and defaults lost after an early read (#4526).
4. Structural cycle detection must not depend on sharing (#4527). Run conformance with sharing on and off; both must
   agree and terminate.
5. Comprehensions add arcs late: never share a node with arcs. Cache inline (non-rooted) structs per evaluation
   (#4595, #4561, #4603).
6. Non-rooted and dynamic vertices, and `let`: don't share (#3801).
7. A value completed under a bounded cycle is cycle-sensitive: don't share it elsewhere.
8. Disjunct dedup must include closedness IDs and default marks.
9. Compare `export` JSON in differential tests, not `eval` text (shared values print as `~(x)`).

## Oracle caveats

Go v0.18.0 hangs on #4603 (v0.16.1 is correct). Where the oracle is wrong or hangs, the corpus records a documented
deviation instead of the oracle output.

## Benchmarks to add

- All 29 files in `cue/testdata/benchmarks/*.txtar` plus `cue/testdata/eval/issue4512.txtar`.
- From issues (inline repros): #4540 (cuenv chain via inline union, n ≥ 20), #4512 (fan-in), #4531 (discriminated
  recursive disjunction ×2000), #2850 (closedness × disjunction), #2854 (billion laughs), #1044, #3881, #4603,
  #4527, #4475, #4377.
- Larger, linked: #3654, #4421, #4422, #3185; API: #899 (FillPath repeated).
- Correctness regressions around sharing and defaults: #4526, #4528, #4529, #4530, #4532, #4595.
