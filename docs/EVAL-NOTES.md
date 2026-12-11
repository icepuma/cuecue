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
- **Closedness through references** (`combine_ctx`, `keeps_closedness` in unify.rs).
  Every group has a *base*: the closing instance it belongs to, which is Go's defID. A
  field's group (`child`) has the base of its instance. A definition, `close()` or nested
  copy of one is its own base.
  - A referenced conjunct whose field group belongs to an instance that already encloses
    the reference site adds no requirement and takes the site's group
    (`#F: {k: V, a: #W & k}`, issue3929, issue502).
  - A reference to the definition itself still nests a new instance.
  - Selecting into a vertex drops the field groups it inherited unless Go would share that
    vertex with the definition: the vertex is inside a definition, or below a vertex that
    is a single reference (`a: #A` makes `a.b` closed). `p: #P` plus `p: {...}` makes
    `p.d.b & {y: 2}` open (issue4513).
- **Cycles while selecting.** A field missing from a vertex that is still expanding is a
  `Cycle` error, so a concrete conjunct wins and the retry runs (compbottom).
- **Inline values** (`eval_inline`). The same expression below an earlier evaluation of
  itself is a structural cycle only when its scope repeats the earlier scope's position
  (`same_inline_site`) or sits in a disjunct. A reference to an ancestor from inside an
  inline value is not a structural cycle (`inline_between`).

## Open problems

1. **Field order of shared structure.** Every remaining cuenv failure (17) is order-only,
   and so are issue502, issue3919, issue599 and cmd/export_issue3511. Go shares
   `g: f` (one reference conjunct) with `f`, so `g` keeps `f`'s order. We copy the
   conjuncts, both struct infos batch as explicit, they form a cycle and sort
   alphabetically. The perf agent owns this (structure sharing).
2. **Comprehension scheduling.** Several cases run a comprehension or a disjunction
   default before another comprehension adds the fields they read:
   - issue4098 `forBeforeIf`: a `for` over `a.items` runs before an `if` adds
     `a.items.item1`.
   - issue4533 `conflict`: `L.sel` is read before a comprehension makes `L.p` conflict.
   - issue2571: `*#match.value | "bug"` is decided before `#parse` arrives.

   Running `if`s first breaks the mirror cases, so this needs Go's "field set known"
   conditions.
3. **issue4397/4399**: pattern labels `[or(...)]` that depend on a comprehension over the
   same struct's keys. This needs the same scheduler.
4. **issue2209** reduced: field not allowed in a `#Out` disjunction with a comprehension.
5. **definitions/dynamic**: Go drops `(x.hello): "true"` (a dynamic field keyed by another
   dynamic field's result). This looks like a Go bug, marked TODO in the case.
6. **insertion, shortcircuit_noexp**: not investigated.
7. **Error positions**: Go puts `field not allowed` at the field label (we use the value)
   and a selector error at the selector label plus the selected struct's declaration (we
   use the reference start).
