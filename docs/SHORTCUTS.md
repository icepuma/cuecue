# Shortcuts to remove

Rule: no shortcuts and no tape. A fix goes to the root cause. Semantics come from
Go CUE's source (`cue-lang/cue` v0.18.0), never from black-box guessing against
`cue` output.

Limits are exactly Go's, for now. Where Go has a limit we use the same value and
message; where Go has none we have none by default. Host budgets (`Limits`) stay
available, but default to off. Deep recursion that Go survives on its growable
goroutine stack must not overflow ours.

| Go limit (v0.18.0) | Value | Ours |
|---|---|---|
| parser `maxNestLevel` | 10,000 | 500: fix |
| parser `maxChainLevel` | 100,000 | check |
| `adt.MaxRepeatCount` (list/string repeat) | 1,000,000 | check |
| `adt.maxFuncTypeDepth`, `maxWitnesses` | 8, 48 | check |
| `convert.maxNestingDepth` | 10,000 | check |
| YAML `MaxAliasNodes` | 50,000 | 50,000 |
| go-yaml flow level / indents | 10,000 | 10,000 |
| JSON nesting (Go `encoding/json`) | 10,000 | 10,000 |
| evaluation steps | none | 5,000,000 default: make opt-in |
| evaluation depth | none (1 GB goroutine stack) | 2,000 default: make opt-in, grow the stack |

Every entry below is a known shortcut. Delete the entry when it is fixed.

| Where | Shortcut | Root-cause fix | Owner |
|---|---|---|---|
| `cuecue-eval/src/engine/unify.rs:49` | re-unify cap on `seen` (heuristic) | compare closedness group chains, as Go does | perf |
| `cuecue-eval/src/engine/fields.rs:419` | `reembed` stops after 16 rounds | worklist until fixpoint, as Go's scheduler | evaluator |
| `cuecue-eval/src/engine/disjunction.rs:73` | A × (B × C) instead of Go's left fold | fold left like Go | evaluator |
| `cuecue-eval/src/engine/comprehension.rs:94` | mutually waiting comprehensions run in source order | Go's task scheduler semantics | evaluator |
| `cuecue-eval/src/compile.rs:75` | dynamic labels recompiled at the reference | `DynamicRef` IR node | evaluator |
| `cuecue-eval/src/engine/print.rs:288` | identifier names not kept for messages | keep names in the IR | evaluator |
| `cuecue-eval/src/inspect/subsume.rs:12` | recursion past depth 32 "assumed to agree" | cycle detection on vertex pairs, as Go's subsumer | inspect |
| `cuecue-eval/src/inspect/syntax.rs:304,308` | `MAX_DEPTH` 64 and `MAX_INLINE` 256 | track values in progress (Go's export cycle handling) | inspect |
| `cuecue-eval/src/inspect` `expr` | fresh `And` forever on index-pattern-only structs | fix `expr` | inspect |
| blank lines in the printer | heuristic | source line breaks (`struct_sections`, 30b0c63) | inspect |
| `cuecue-schema/src/generate.rs:1153` | depth guard on `list_validators` (a1649b1) | remove once `expr` is fixed | schema |
| `cuecue-schema/src/generate.rs:532` | `make_item` stops at `MAX_DEPTH` 200 (Go: none) | track references in progress, as Go's generator | schema |
| `cuecue-schema/src/openapi/build.rs:365` | `schema` stops at `MAX_DEPTH` 100 (Go: none) | Go's `checkCycle` (needs `dependencies`) | schema |
| field order under structure sharing | rule inferred from ~40 `cue` runs | port Go's ordering from source | perf |
| `cuecue-syntax/src/parser.rs:17` | nesting capped at 500 (Go: 10,000) | grow the stack (or iterate) so 10,000 works | encoding |
| `cuecue-encoding/src/toml/encode.rs:59,133` | float digits ≤ 19, big ints assumed decimal | exact decimal/big.Float formatting like Go | encoding |
| `cuecue-cli/src/cmd_import.rs:373,402` | splits on every `:`; line-based file split | real label/file parsing | encoding |
| `Cargo.toml` dev profile | none: opt-level 2 for hot crates is CI speed only | the slow cases (`disjunctelim`, `mergeddisjunction`, `issue4512`) are perf bugs | perf |

Performance-only notes (`ponytail:` on O(n·m) diff, ancestor walks, per-call
allocations) are not correctness shortcuts and stay until a benchmark says otherwise.
