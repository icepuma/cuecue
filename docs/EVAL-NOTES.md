# Evaluator working notes

Practical notes for whoever picks up `crates/cuecue-eval` next. The design is in
`crates/cuecue-eval/README.md` and `docs/ARCHITECTURE.md`; this file records how the
engine actually behaves today, the traps found while fixing conformance cases, and the
open problems.

## Workflow

- Reproduce a corpus case: `python3 mat.py CASE.txtar OUTDIR` (a scratch helper that
  materializes the `in/` files and prints the file arguments), then run
  `target/debug/examples/export <args>` (`cargo build -p cuecue --example export`) next to
  `cue export <args>` (the oracle, v0.18.0).
- The shared worktree usually holds other agents' uncommitted work, which may not build or
  may crash the corpus. Check changes in a scratch `git worktree` at HEAD with only your
  hunks copied in. Copy the ignored `tests/conformance/cases/cuenv` and
  `tests/conformance/vendor` directories into it. Then run fmt, clippy, the cuecue-eval
  tests and the corpus (`CUECUE_FAILURES=... cargo test -p cuecue-conformance --test corpus
  -- --nocapture` prints `newly passing` / `REGRESSED`).
- Commit only your own hunks. When a file also carries someone else's edits, build the
  blob (HEAD plus your change), then `git hash-object -w` and `git update-index --cacheinfo`.
  The same goes for `tests/conformance/baseline.txt`: add your ids to HEAD's version, never
  to the working copy (it collects other agents' ids).
- Wrap heavy commands in `lockf -k <scratchpad>/heavy.lock` and keep `CARGO_BUILD_JOBS=2`.

## Engine map

| File | Role |
| --- | --- |
| `engine/unify.rs` | `expand` (conjunct loop, settle, patterns, closedness check, disjunctions), `add_vertex` (reference unification and structural-cycle checks), `add_value` |
| `engine/fields.rs` | struct literals (`add_struct`), fields, dynamic fields, patterns, pre-v0.18 embedding (`allow_own_fields`), pattern filter errors |
| `engine/closedness.rs` | group tree (definition-ID sets): `child_ctx`, `combine_ctx`, `declare_*`, `check_closedness` |
| `engine/order.rs` | Go's field toposort (export and inspect `fields()`) |
| `engine/resolve.rs` | references, selectors, index, `lookup`, let resolution |
| `engine/expr.rs` | expression values, `value_of`, inline temp vertices (`eval_inline`) |
| `engine/comprehension.rs` | comprehensions |
| `engine/disjunction.rs` | disjunct expansion (owned by the disjunction agent) |
| `engine/scalar.rs` | kinds, bounds, conflict messages (`describe`, `meet_kind_only` via `fmt_expr`) |

## Behaviour that matches Go, and why

- **Closedness.** Each conjunct carries a group. Labels and `...` declared in a group are
  declared in all of its ancestors too: `...` in `#B` opens `#A.c` for `#A: {c: #B}`. It
  does not open sibling groups: `#B & {...}` stays closed. Definition roots are keyed by
  (vertex, label), so `{#X: {a: 1}} & {#X: {b: 1}}` closes once.
- **Pre-v0.18 embedding** (`legacy_embed`). A literal that embeds a definition allows its
  own fields in every group the embeddings brought in. This runs after the vertex settled
  (`ctx.legacy`), because embeddings can be deferred. At a package root it covers all
  files.
- **Lets.** `let X = <plain reference>` resolves to the referenced vertex itself.
  Otherwise `let S = self` copies the struct into the let and makes a false structural
  cycle.
- **Disjuncts.** `enter_disjunct`/`leave_disjunct` make references to V from inside a
  disjunct D resolve to D (`A: b: A.c, A: null | {c: x: 1}`), checked both in `resolve`
  (by the referencing env's vertex) and in `add_vertex` (by the vertex being evaluated).
- **Reference cycles.**
  - A vertex that failed with `ErrCode::Cycle` is evaluated again when next asked, up to
    8 times (`cycle_retries`).
  - A cyclic conjunct is dropped when another conjunct gives a concrete value
    (`z3: z1 - 3, z3: 8`).
  - A closed list still being evaluated can be read (`len(a[k])`).
- **Errors when selecting.** Selecting into a vertex with its own error returns that error
  (except while a reference cycle is resolving). An undefined field of a closed struct is
  an eval error, otherwise incomplete.
- **Comprehension-only literals.** `{if c {=~"^10"}}` is whatever the comprehensions
  yield; one that yields nothing marks the vertex as a struct.
- **Messages.** Values print compactly (`{a:1,b:2}`). Conflicts name literals as written
  (`fmt_expr`). Regexp errors use Go's RE2 text (`regex_error` in engine.rs).

## Open problems

1. **Field order of shared or referenced structure** (every remaining cuenv failure is
   order-only; the perf agent owns shared structure). There are four patterns, all
   first-difference paths:
   - `ci.pipelines.*.tasks[i]` (a list element that is a reference to a task unified with
     the schema): Go gives alphabetical order, which means its toposort found a cycle and
     sorted the SCC by name. We emit schema order.
   - `ci.contributors[0].tasks[0]`: Go `id, script, env, label, priority`, we
     `id, env, label, priority, script`.
   - `env` in modules/file-references: Go `TIER, SHARED`, we `SHARED, TIER` (multi-file
     `#Base` embedding).
   - `services.*.entrypoint`: Go `command, args`, we `args, command`.
2. **issue502, issue3929, issue4513** (field not allowed): closedness of nested definition
   groups when a value comes from outside the definition (`#T & V` recursion, `_in` alias
   chains). There is no minimal repro yet.
3. **compbottom**: the cycle runs through a builtin call (`regexp.FindNamedSubmatch` on a
   still-cyclic value). The error surfaces as "undefined field", so the cycle retry does
   not fire. Errors derived from a `Cycle` input should keep the `Cycle` code.
4. **pushdown_inline_cyclic**: `eval_inline` reports a structural cycle when the same
   expression already has a temp vertex among the ancestors. Allowing one nested level
   fixes the case but blows the budget on cycle/issue4377 and issue4475. Detection must
   key on (expr, env).
5. **issue4397/4399**: pattern labels `[or(...)]` that depend on a comprehension over the
   same struct's keys need a known-field-set scheduler.
6. **Error positions**: Go puts a selector error at the selector label and adds the
   declaration of the selected struct. We give the start of the reference.
