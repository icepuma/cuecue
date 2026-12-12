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
| `cuecue-cli/src/stats.rs` `fetch` | `CUE_TEST_MEMSTATS` and `CUE_TEST_SYSUSAGE` replace the allocation and process counters in every run; Go's `fetchStats` honours them only under `testing.Testing()`, i.e. in its test binary | honour them only in the test build of the CLI: a test-only build flag (feature or `cfg`) set by the script harness, which then must run that build instead of the release binary | cli |
| `cuecue-cli/src/cmd_add.rs` `--list` | refused with an error: Go executes stdin as a `text/template` over the `*build.Instance`, whose fields and methods cuecue's `Instance` does not mirror | a template data kind for Go structs in `cuecue_stdlib::template` (field and method lookup, `can't evaluate field` errors) and a `build.Instance` view of the loaded instance | cli |
| `cuecue-registry/src/modfile/format.rs`, `cuecue-load/src/tags.rs`, `cuecue/src/data.rs`, `cuecue-cli/src/cuetext.rs` | each has its own approximate string quoting instead of Go's `strconv.Quote`/`literal` quoting | one shared port of Go's quoting (with the `is_print` tables now in `cuecue-syntax`), used by all four | shortcuts |
| `cuecue-tools/src/go/unicode.rs`, `cuecue-stdlib/src/template/unicode.rs` | duplicate copies of Go's `IsPrint` tables | use the single `is_print`/`is_graphic` in `cuecue-syntax` | shortcuts |
| `cuecue-stdlib` time parsing | a zone abbreviation is given offset 0 (assumes `Local` is UTC); Go uses the local zone's offset when the name matches it | use the `time.Local` port in `cuecue-registry/src/localtime.rs`, moved to a shared crate | shortcuts |
| `cuecue-schema` `generate.rs`, `jsonschema/decode.rs`, `openapi/build.rs`; `cuecue-tools/src/trim.rs` | the `ponytail:` markers there (schema approximations; trim's sort is not Go's pdqsort) | port Go's code at each marker | shortcuts |
| `cuecue-eval/src/store.rs` `reset` / `Store::recycled` | a vertex is reset and its arcs recycled by label; an arc still evaluating when its parent re-adds the label gets a fresh vertex. Go never resets a vertex, so arc identity never changes | add conjuncts to a live evaluation in place of `reset()`, as Go does | evaluator |
| `cuecue-eval` inline values | an inline struct's arcs are evaluated eagerly; Go only completes them shallowly (`CompleteArcsShallow`) and evaluates an arc when it is looked up. No known case differs since the errs-vs-BaseValue split and unevaluated-arc printing | lazy arcs for inline values, as Go's scheduler does | evaluator |
| `cuecue-eval` `Extra::inline_shared` | inside a temporary, a held share is still unified into the vertex; `inline_shared` records the shared value so the dep walk and pivotter can treat the vertex as having no arcs. Go shares the vertex outright, so it really has none | share inside temporaries as Go does (keeping the eErr5 conflict order), then delete `inline_shared` | evaluator |
| `cuecue-eval/src/engine/share.rs` `can_share` | the closed-into-open test uses final closedness (closedness groups); Go reads `ClosedRecursive` as evaluation has set it so far, copied from the parent when a vertex starts evaluating (e.g. `definitions/root3` in v0.17) | snapshot `ClosedRecursive` per vertex when its evaluation starts and test that, as Go | evaluator |
| `cuecue-eval` `current_disjunct` (resolve.rs, unify.rs) | a reference to a value whose disjunction is being expanded resolves to the disjunct in progress; Go resolves it to the value itself (`DerefNonDisjunct`) and leaves the inner disjunction pending under the outer one's attemptOnly mode (e.g. `cue/cycle/issue4373`) | port Go's semantics for references into a disjunct in progress (blocks issue4430) | evaluator |
| `Cargo.toml` dev profile | none: opt-level 2 for hot crates is CI speed only | the slow cases (`disjunctelim`, `mergeddisjunction`, `issue4512`) are perf bugs | perf |

Performance-only notes (`ponytail:` on O(n·m) diff, ancestor walks, per-call
allocations) are not correctness shortcuts and stay until a benchmark says otherwise.
