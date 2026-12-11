# cuecue architecture

A pure-Rust implementation of CUE (spec: cuelang.org/docs/reference/spec, pinned to v0.18.0),
embeddable as a library so hosts like cuenv need no Go toolchain or FFI.

## Crates (`crates/`)

| crate | role |
|---|---|
| `cuecue-syntax` | lexer, parser, AST, source positions, syntax diagnostics. No deps beyond std. |
| `cuecue-kernels` | dependency-free scalar kernels (kind lattice, bound/default algebra). Verified with anneal. |
| `cuecue-eval` | value model, compiler AST→IR, evaluator (unification, disjunction, defaults, closedness, comprehensions, cycles), builtin stdlib. Pure: no I/O. |
| `cuecue-load` | file/module/package loading (`cue.mod`, imports, build tags) behind a filesystem trait. |
| `cuecue` | public embedding API: load, lookup, decode, export JSON/YAML, errors with positions. |
| `cuecue-cuengine` | drop-in replacement for cuenv's `cuengine` crate (same API, no Go). |
| `cuecue-cli` | `cuecue eval/export/vet` binary, used for differential testing against `cue`. |

## Correctness strategy

1. **Differential tests** against the pinned `cue` v0.18.0 binary: same inputs, compare exported
   output or error/no-error. Corpus: upstream `cue/testdata` txtar files plus cuenv's own schemas.
2. **Formal proofs** (anneal, Lean 4) of lattice laws on `cuecue-kernels`. Runs in CI on
   x86-64 Linux (anneal does not support macOS). Kernels stay scalar-only (Profile v1).

## Embedding requirements (from cuenv's `cuengine` bridge)

cuenv today calls a Go fork of CUE (`rawkode/cue`, ≈v0.18) through cgo. To replace it, the
`cuecue` crate must offer, as plain Rust API (no JSON envelopes):

- **Loading:** a module root (`cue.mod/module.cue`) plus a target dir and package name. Same-package files in
  ancestor dirs are unified in. In-module imports, `./...` recursion with CUE's skip rules (`.`/`_` dirs,
  `testdata`, nested `cue.mod`), and all packages in a directory. Dependencies come from `cue.mod/pkg`,
  `cue.mod/gen`, and registry modules already in the CUE cache. Network fetching is a host concern.
- **Evaluation output:** strict export (concrete, final) and lenient export (non-concrete → `null`,
  only real errors fail), exact numbers, regular fields only.
- **Introspection:** field iteration with kinds (regular/optional/required/definition/hidden), source positions
  of each field and of the definition it came from, `ReferencePath` of a value (incl. through `&`),
  attributes (`@embed`, `@extern`), and lookup by CUE path.
- **Mutation:** `fill_path` incl. hidden fields scoped to a package path.
- **Validation:** `validate(concrete)` per path; errors carry positions relative to the module root and
  CUE-compatible messages (`conflicting values`, `field not allowed`, `incomplete value`).
- **`@embed`:** file/glob embedding, with file reads done by the host loader.
- **Performance:** the fork's typed-reference *structure sharing* is load-bearing. Deep `dependsOn`
  chains across packages must evaluate in about 1 s; stock v0.18 blows up. The evaluator shares
  structure by design, not as an afterthought.

cuenv-specific behaviour (`_name` injection, `projects`, meta/reference maps, presence/export paths,
instance sources, module dependency version, cross-dir `unify`, error envelope) lives in
`crates/cuecue-cuengine`: a drop-in for cuenv's `cuengine` crate with the same public Rust API,
built on `cuecue`. cuenv's bridge tests are its acceptance suite. The frozen-snapshot API (`freeze_instance`, `evaluate/verify/prepare/validate/specialize_frozen`,
`specialize_prepared`, with its worker) is included too, matching `crates/cuengine/src/frozen*` and the Go `frozen*.go`.
