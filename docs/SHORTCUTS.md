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
| parser `maxNestLevel` | 10,000 | 10,000 |
| parser `maxChainLevel` | 100,000 | 100,000 |
| `adt.MaxRepeatCount` (list/string repeat) | 1,000,000 | 1,000,000 |
| `adt.maxFuncTypeDepth`, `maxWitnesses` | 8, 48 | 8, 48 |
| `convert.maxNestingDepth` | 10,000 | 10,000 (flow task data) |
| YAML `MaxAliasNodes` | 50,000 | 50,000 |
| go-yaml flow level / indents | 10,000 | 10,000 |
| JSON nesting (Go `encoding/json`) | 10,000 | 10,000 |
| go-toml `maxValueNesting` | 10,000 | 10,000 |
| evaluation steps | none | none (opt-in `Limits::max_steps`) |
| evaluation depth | none (1 GB goroutine stack) | none (opt-in `Limits::max_depth`); the stack grows |

Every entry below is a known shortcut. Delete the entry when it is fixed.

| Where | Shortcut | Root-cause fix | Owner |
|---|---|---|---|
| `cuecue-cli/src/cmd_lsp` | Editor requests use individual open files. Workspace edits, code actions and external validation are incomplete. | Load packages with editor overlays and use package references for navigation and edits. Implement the validator protocol. | cli |
| `cuecue-cli/src/cmd_add` | Build templates expose read access to module, syntax, and error data. Changes via AddFile, AddSyntax, and token.File setters are incomplete. Package errors still lack some position and import stack data. | Keep mutable build data for each execution and preserve loader error details. | cli |
| `cuecue-eval/src/engine/stats.rs` | [Evaluator counters](PARITY.md#evaluation-statistics-cue_stats_file) differ for comprehensions, definitions and disjunctions. | Track operation context changes when encoders visit a surviving disjunct. Check vertex creation and reuse against Go during comprehension and definition evaluation. | eval |
| `cuecue-eval/src/store.rs` `reset` / `Store::recycled` | a vertex is reset and its arcs recycled by label; an arc still evaluating when its parent re-adds the label gets a fresh vertex. Go never resets a vertex, so arc identity never changes | add conjuncts to a live evaluation in place of `reset()`, as Go does | evaluator |
| `cuecue-eval` inline values | an inline struct's arcs are evaluated eagerly; Go only completes them shallowly (`CompleteArcsShallow`) and evaluates an arc when it is looked up. Rust tracks the first selector that commits a pending error during finalization | lazy arcs for inline values, as Go's scheduler does | evaluator |
| `cuecue-eval` `current_disjunct` (resolve.rs, unify.rs) | a reference to a value whose disjunction is being expanded resolves to the disjunct in progress; Go resolves it to the value itself (`DerefNonDisjunct`) and leaves the inner disjunction pending under the outer one's attemptOnly mode (e.g. `cue/cycle/issue4373`) | port Go's semantics for references into a disjunct in progress (blocks issue4430) | evaluator |

Go CUE v0.18.0 overflows its stack for `x: {>3,a!:int}` during bound
validation. Rust reports the required field conflict. Compare the diagnostic
again when the reference version can evaluate this input.

Performance-only notes (`ponytail:` on O(n·m) diff, ancestor walks, per-call
allocations) are not correctness shortcuts and stay until a benchmark says otherwise.
