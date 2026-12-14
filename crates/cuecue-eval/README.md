# cuecue-eval

The CUE evaluator: compiler from syntax to IR, value graph, unification, disjunctions,
closedness, comprehensions, builtins and JSON export. Pure: no I/O, clock or environment
(loading lives in `cuecue-load`, the embedding API in `cuecue`). How to add builtin packages:
[BUILTINS.md](BUILTINS.md).

Status marks: **[done]** implemented, **[partial]**, **[planned]** (designed for, not built).

## Pipeline

```
cuecue-syntax AST ──compile──▶ IR (Program) ──Runtime::root──▶ vertex graph ──finalize──▶ export
```

- `Runtime` (`runtime.rs`) owns one `Engine`: all packages of one evaluation. Packages are
  declared by import path (`declare_package`), compiled (`compile_package`) in any order, and
  evaluated lazily from `root(pkg)`.
- Builtin packages come from a `Registry` (`builtin.rs`); a package may also carry CUE source.

## Value model (`store.rs`, `value.rs`) [done]

Everything lives in arenas indexed by `u32` newtypes; nothing is reference-counted or
borrowed across the graph.

- **Vertex** (`VertexId`): a node of the value graph: label, parent, arc type
  (`Member`/`Required`/`Optional`/`NotPresent`, ordered so unification is `min`), status
  (`Unprocessed → Expanding → Expanded → Finalizing → Final`), its **conjuncts**, its **arcs**
  (children in insertion order; a hash index kicks in above 8 arcs), the scalar state (kind
  lattice, at most one concrete scalar, pending constraints), error, and flags (struct, list,
  disjunction, disjunct). Rare state (patterns, closedness info, disjuncts, list length/rest,
  disjunction choices, structural-cycle bookkeeping) is boxed in `Extra`. `forward` makes a
  vertex an alias of another (a disjunction resolved to one disjunct).
- **Conjunct**: an IR expression (or an already evaluated `Value`) + environment + closedness
  context. A field reference copies the target's *declared* conjuncts, not its value, so
  definitions re-bind (`#D: {x: int, y: x}; a: #D & {x: 1}` gives `a.y: 1`).
- **Env** (`EnvId`): `{up, vertex, label}` — the lexical scope chain at run time. The compiler
  resolves every identifier to `(up, label)`, so lookup is `up` hops then one arc lookup.
- **Value**: scalars inline (`Null`, `Bool`, `Num` (cuecue-num, apd-compatible), `Str`, `Bytes`),
  `Basic(Kind)`, `Bound(op, v)`, `Validator(func, args)`, `Func`, `Bottom(Arc<Bottom>)`, and
  `Vertex(id)` for anything with structure. Cloning is cheap.
- **Kinds** (`kind.rs`): `u16` bitset mirroring `cuecue-kernels`; swap in the verified kernel
  when it lands (same bit layout). **Default marks**: `DefaultMode {Maybe, Is, Not}` combined
  per spec rules M/U.
- **Errors** (`error.rs`): `Bottom {code, msg, pos[], path, children}`; codes ordered
  `Incomplete < Cycle < Eval < User < StructuralCycle` so combining keeps the most severe.
  Messages follow Go's text.

## Compiler (`compile.rs`, `compile/decl.rs`, `compile/expr.rs`) [done]

AST → `Program { exprs: Vec<Node{ir, pos}>, structs, lets }`.

- Lexical scoping with frames: file scope (all files of a package share top-level fields),
  struct frames, comprehension clause frames, pattern/label alias frames, `let` (compiled once
  per declaration, memoized per environment at run time), imports per file.
- References become `FieldRef{up,label}`, `LetRef`, `LabelRef`/`ValueRef` (postfix aliases
  `~X`, `~(K,V)`), `Import(pkg)`, `Builtin(func)`; selectors/index/slice/call stay structural.
- Labels (`label.rs`): interned `Label(u32)` packing kind (int index, regular, `#def`, `_hidden`
  scoped by package, `_#hidden def`).
- Compile errors match Go: `reference "x" not found`, `unreferenced alias or let clause x`,
  `imported and not used: "list" as x`.
- Literals are decoded with cuecue-num (`parse_literal`) so `1.0` stays a float and ints are
  arbitrary precision.

## Evaluation (`engine/*.rs`)

`expand(v)` (`unify.rs`) processes conjuncts into the vertex; `finalize(v)` expands and then
finalizes every member arc (optional/required arcs only when looked up).

- **Unification** [done]: struct literals insert arcs lazily (their conjuncts are added, not
  evaluated); scalars/bounds/validators meet in `scalar.rs` (bound tightening, `>=x & <=x`,
  `incompatible number bounds`, `invalid value X (out of bound B)`); lists (`list.rs`) with
  closed length, `[...T]`, `incompatible list lengths`.
- **Scheduler** [partial]: today a *retry loop*: work that hits an incomplete value is
  deferred with its error and retried until no progress; comprehensions run after the
  conjuncts. Designed replacement [planned]: property-based tasks (Go's `scheduler.go`: each
  task declares what it needs — arc set known, scalar known, closedness known — and is woken
  when the vertex reaches that state), which removes the retry loop's quadratic worst case.
  The `Pending` enum is already the task list; the change is in `settle`.
- **References** (`resolve.rs`) [done]: resolve to a vertex, expand only as far as needed;
  `cannot reference optional field`, `required field missing`, `undefined field`, index and
  selector errors.
- **Disjunctions** (`disjunction.rs`) [done, unoptimized]: the first disjunction in a vertex is
  expanded by creating a disjunct vertex per term holding *all* of the vertex's conjuncts plus
  the choice (`DisjKey` → term index); nested disjunctions recurse inside disjuncts. Failures
  are eliminated, results deduplicated, default modes combined; one survivor forwards the
  vertex. **Scratch layers** [planned]: disjuncts copy conjuncts rather than sharing the
  parent's evaluated state; the plan (PERFORMANCE.md) is quasi-destructive evaluation — evaluate
  the shared prefix once and push per-disjunct deltas on an undo log — plus the
  discriminator quick-check (reject a disjunct when a concrete field such as `kind: "a"`
  conflicts, before full evaluation).
- **Closedness** (`closedness.rs`) [done]: a tree of groups. Each definition (keyed by struct
  site and label) and `close()` opens a group; groups nest when a definition is embedded or
  referenced inside another; declarations mark their group and ancestors. A field is allowed
  iff every group active on the vertex allows it (label, pattern or `...`). Hidden fields and
  definitions are exempt. v0.18 rules: embedding a definition keeps the struct closed,
  `#A...` (`explicitopen`) drops the groups.
- **Comprehensions** (`comprehension.rs`) [done]: `for`/`if`/`let` clauses yield environments
  whose binding vertices hold the variables; bodies are embedded per environment.
- **Cycles** [partial]: reference cycles surface as `Cycle` errors (a value under evaluation is
  read); structural cycles are detected three ways: a reference to an ancestor, a vertex whose
  only conjuncts come through a reference some ancestor already followed (`#A: string | [#A]`),
  and an inline expression recurring among its own ancestors (`f: out: (f & {}).out`).
- **Builtins** (`call.rs`, `builtin.rs`) [done]: see BUILTINS.md. Validators are constraints;
  they run when a scalar is set and, for lists/structs, at finalize.
- **Export** (`export.rs`) [done]: regular fields only, definitions and hidden fields still
  checked for errors, number spelling from cuecue-num. Field order is arc insertion order;
  Go's topological order (`internal/core/toposort`) is [planned] and is the largest single
  export mismatch in the corpus.

## Structure sharing and typed sharing [planned]

The value model is built for it: a vertex can `forward` to another, and conjuncts carry their
environment, so an arc whose only conjunct is a reference to a finished vertex can point at it
instead of re-evaluating (Go's structure sharing). Typed sharing (rawkode/cue
`typed_share.go`): `ref & #D ≡ ref` when `ref` is already closed by `#D` — cache per
(vertex, definition) pair, with the fork's guards (opened, cyclic, disjunct ownership). This
is what makes cuenv's `dependsOn` chains linear. It plugs into `add_vertex`.

## Threads, budgets, incremental evaluation

- **Threads**: an `Engine` is single-threaded and `Send`. The planned frozen form is an
  immutable snapshot of the arenas after `finalize` (no `Unprocessed` vertices reachable), which
  is `Send + Sync` and shareable for reads; evaluation itself stays sequential.
- **Budgets** [done]: `Limits { max_steps, max_depth, max_vertices }`, set with
  `Runtime::set_limits`, bound time, recursion and memory; exceeding them yields an error,
  never a panic. None is set by default, as Go has none. Cancellation [planned]: an
  `Arc<AtomicBool>` checked in `step()`.
- **Incremental evaluation** [planned]: `resolve` is the single place references are followed;
  recording `(vertex, label)` read-sets there gives per-field dependencies, so a host edit
  re-evaluates only dependents.

## Modules

| file | role |
|---|---|
| `lib.rs` | table of contents, public re-exports |
| `runtime.rs` | public `Runtime` API |
| `builtin.rs`, `builtin/core.rs` | builtin interface, predeclared builtins |
| `compile.rs`, `compile/{decl,expr}.rs` | AST → IR |
| `ir.rs` | IR types |
| `store.rs`, `value.rs`, `label.rs`, `kind.rs`, `num.rs`, `error.rs`, `hash.rs` | data model |
| `engine.rs` | `Engine`, limits, helpers |
| `engine/unify.rs` | expansion, conjunct dispatch, struct insertion |
| `engine/{scalar,list,closedness,disjunction,comprehension,resolve,expr,arith,call,finalize,print}.rs` | one concern each |
| `export.rs` | JSON export |
