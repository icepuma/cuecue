# cuecue architecture

A pure-Rust implementation of CUE (spec: cuelang.org/docs/reference/spec, pinned to v0.18.0),
embeddable as a library so hosts like cuenv need no Go toolchain or FFI.

## Order of work: parity first, then speed

**Phase 1, feature parity.** cuecue matches `cue` v0.18.0 on every upstream and cuenv
case: values, field order, exit codes, error text and positions, `--out yaml`, every CLI
command and script. Semantics are ported from Go's source (see `docs/SHORTCUTS.md`). Speed
work in this phase is limited to what parity needs: structure sharing changes Go's output
(field order, `~(#a)` printing, cycles), so it is ported here as semantics, not tuning.

**Phase 2, speed.** Then make cuecue much faster than Go `cue`, and never let it blow up where
the `rawkode/cue` fork doesn't. Correctness stays a hard constraint: an optimisation that
changes any conformance or anneal result is a bug. The design choices below are the plan for
phase 2; the data layout is already in place.

- **Data layout:** values live in per-evaluation arenas and are addressed by `u32` indices, not
  `Rc<RefCell<…>>` graphs. Labels and strings are interned to `u32` symbols. Small vectors are inline
  (`smallvec`), and hashing uses `FxHash`/`foldhash`.
- **Structure sharing:** a reference to a finished, closed value is shared, not copied and re-unified.
  Unifying a value with itself, or with a value it already subsumes, is O(1). Unification results are
  hash-consed and memoised on (value id, value id).
- **Laziness:** fields are evaluated on demand. Export, lookup and `validate(path)` touch only what they
  need. Comprehensions and imported packages are evaluated once and shared across importers.
- **Disjunctions:** prune by kind before unifying (via the kernel lattice), deduplicate by structural hash,
  and resolve defaults early. No exponential cross products where Go has them.
- **Front end:** a zero-copy lexer over `&str` and a single-pass parser without a lossless CST. Files in a
  package are parsed in parallel (`rayon`, behind a feature) and the parse is cached per file hash.
- **Measurement:** `divan` benchmarks, wall-clock comparison against `cue` v0.18 on
  `cue/testdata/benchmarks` and cuenv's deep `dependsOn` chains, `dhat` allocation counts, and a CI perf
  ratchet that fails on a >5% regression.

## Crates (`crates/`)

| crate | role |
|---|---|
| `cuecue-syntax` | lexer, parser, AST, source positions, syntax diagnostics. No deps beyond std. |
| `cuecue-kernels` | dependency-free scalar kernels (kind lattice, bound/default algebra). Verified with anneal. |
| `cuecue-num` | CUE numbers: apd-compatible decimals, big integers, literal parsing, export formatting, `math` functions. Bit-for-bit with Go CUE. |
| `cuecue-eval` | value model, compiler AST→IR, evaluator (unification, disjunction, defaults, closedness, comprehensions, cycles), builtin stdlib. Pure: no I/O. |
| `cuecue-load` | file/module/package loading (`cue.mod`, imports, build tags) behind a filesystem trait. |
| `cuecue-registry` | OCI module registry client implementing `ModuleResolver` (network I/O lives only here). |
| `cuecue-tools` | source rewrites on `cuecue-format`'s tree: ports of Go's `cue/ast/astutil` (resolve, apply, sanitize) and `tools/fix`. Not published. |
| `cuecue` | public embedding API: load, lookup, decode, export JSON/YAML, errors with positions. |
| `cuecue-cli` | `cuecue eval/export/vet` binary, used for differential testing against `cue`. |
| `cuecue-bench` | benchmarks over `tests/bench` (divan wall clock and allocations, gungraun instruction counts). Not published. |

## Correctness strategy

1. **Differential tests** against the pinned `cue` v0.18.0 binary: same inputs, compare exported
   output or error/no-error. Corpus: upstream `cue/testdata` txtar files plus cuenv's own schemas.
   cuenv is AGPL-3.0, so its fixtures are never committed: `scripts/fetch-cuenv-fixtures.sh` regenerates them
   into gitignored paths from a pinned commit (CI runs it before the tests).
2. **Formal proofs** (anneal, Lean 4) of lattice laws on `cuecue-kernels`. Runs in CI on
   x86-64 Linux (anneal does not support macOS). Kernels stay scalar-only (Profile v1).

## Embedding requirements (from cuenv's `cuengine` bridge)

cuenv today calls a Go fork of CUE (`rawkode/cue`, ≈v0.18) through cgo. To replace it, the
`cuecue` crate must offer, as plain Rust API (no JSON envelopes):

- **Loading:** a module root (`cue.mod/module.cue`) plus a target dir and package name. Same-package files in
  ancestor dirs are unified in. In-module imports, `./...` recursion with CUE's skip rules (`.`/`_` dirs,
  `testdata`, nested `cue.mod`), and all packages in a directory. Dependencies come from `cue.mod/pkg`,
  `cue.mod/gen`, and registry modules (fetched by `cuecue-registry`, see FEATURES.md).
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

cuenv will be adapted to call `cuecue` directly. There is no `cuengine` look-alike. Each bridge feature
becomes a general `cuecue` capability:

| cuengine feature | `cuecue` capability |
|---|---|
| meta map (field file/line, definition origin) | `Value::source()` / `Value::origins()` (positions of every conjunct) |
| `with_references` | `Value::reference_path()` incl. through `&` |
| `instance_sources` | `Instance::dependencies()` (own, ancestor, imported files, `@embed` patterns) |
| `module_dependency_version` | `Module::dependency(path)` from parsed `cue.mod/module.cue` |
| `unify` other dirs | `Context::load` of several instances + `Value::unify` |
| lenient export, export/presence paths | `ExportOptions { lenient, paths }`, `Value::exists()` |
| `recursive`, `package_scope`, skipped dirs | `LoadConfig { recursive, packages, exclude }` with a report of skipped dirs |
| `_name` injection, `projects` | `Value::fill_path` with package-scoped hidden labels, `Value::lookup` (a few lines in cuenv) |
| error envelope, timeout | `cuecue::Error` diagnostics, `CancelToken` |


## Embedding API (`cuecue` crate)

`cuecue` is the general embedding API for any Rust host. cuenv is just one consumer
of it. Design rules:

- **Shape:** `Context` (owns interned strings and caches, cheap to clone) → `Instance`/`Value`
  (immutable, `Clone` is O(1), `Send + Sync`). No global state, so several contexts can live in one process.
- **Entry points:** `Context::compile_str`, `Context::load(LoadConfig)` (module root, dir, package, `./...`,
  overlays), `Value::{lookup, fields, kind, unify, fill_path, validate, default, attributes, source,
  reference_path}`.
- **Serde:** The default `serde` feature provides `Context::encode(&T)` and
  `Context::decode::<T: DeserializeOwned>(value)`. A `Value` stores a handle.
  The context owns the data and evaluates defaults before decoding.
  JSON and YAML export are behind features (`json` on by default, `yaml`).
- **Host I/O behind traits:** a `FileSystem` trait (std fs default, in-memory for tests and wasm) and a
  `ModuleResolver` trait (cue.mod/pkg, gen, CUE cache, registry). `cuecue-eval` never touches I/O.
- **Errors:** a `cuecue::Error` with a list of `Diagnostic { kind, message, span: path/line/col, cue_path }`,
  CUE-compatible message text, and `Display` matching `cue`'s output. No panics on any input.
- **Limits:** cooperative cancellation (`CancelToken`) plus step and depth budgets, so hosts can enforce
  timeouts without threads.
- **Stability:** a small public surface. Public enums and structs are `#[non_exhaustive]`, internals are
  `pub(crate)`, a pinned MSRV, a documented semver policy, and `docs.rs` examples for every entry point.
- **Targets:** builds for `wasm32-unknown-unknown` (no threads or fs needed in core).

## Code organisation

- **Crate graph is a DAG:** `syntax`, `kernels` and `num` are leaves → `eval` → `load` → `cuecue` → `cli`.
  Lower crates never know about higher ones. A new crate needs a reason: a separate dependency set,
  a separate public API, or separate verification.
- **Modules by concept, not by kind:** `eval/unify.rs`, `eval/disjunction.rs`, `eval/closedness.rs`, not
  `types.rs`/`utils.rs`/`helpers.rs`. Keep files small: one concept each, and split before ~800 lines.
- **2018+ module layout:** `foo.rs` + `foo/bar.rs`, no `mod.rs`.
- **Private by default:** `pub(crate)` for cross-module internals, and `pub` only for the crate's
  deliberate API, re-exported from `lib.rs`. `lib.rs` is a table of contents (module declarations,
  re-exports, crate docs), not logic.
- **Tests:** unit tests in `#[cfg(test)] mod tests` beside the code, cross-module behaviour in
  `crates/<crate>/tests/`, and the differential corpus in `cuecue-conformance`.
- **Dependencies** are declared once in `[workspace.dependencies]`, and crates use `{ workspace = true }`.
  Optional integrations (serde, yaml, rayon) sit behind features.

## CI (`.github/workflows/`)

- **`ci.yml` runs on every PR.** Jobs run in parallel:
  - `fmt` needs no build.
  - `clippy` also builds the docs, both with warnings denied.
  - `test` uses nextest; the conformance ratchet runs here as a normal test.

  A single `ci-ok` job is the required check.
- **Speed:**
  - Runs are cancelled when the same PR gets a new push.
  - Builds use `rust-cache` with one shared key per OS; only `main` writes the cache, and PRs read it.
  - Incremental builds and debuginfo are off, nextest runs test binaries in parallel, and `--locked` is used everywhere.
  - macOS only runs on `main`.
- **Slow jobs are path-filtered or scheduled:**
  - `anneal.yml` runs only when `crates/cuecue-kernels/**` changes.
  - `nightly.yml`: each cargo-fuzz target (`fuzz/`, its own nightly-only workspace) for 10 minutes, then
    `fuzz/diff_oracle.sh` over the eval corpus; wall clock of `cue` against cuecue on `tests/bench` as a job
    summary; on Sundays, a re-check of oracle expectations against `cue` v0.18.
- **Perf gate (`perf.yml`):** instruction counts via `gungraun` (formerly iai-callgrind) on Linux, not wall time,
  because wall time is too noisy on shared runners. It fails when a benchmark of `crates/cuecue-bench` regresses
  by more than 5% against the PR's base. Wall-clock comparisons with `cue` run nightly and are reported, not gated.
