# Feature scope

From a survey of embedders (KubeVela, Timoni, Holos, Grafana, cosign, flipt) and of Rust
language crates (Nickel, jrsonnet, starlark-rust, rhai, cel-rust, KCL, dhall-rust, Pkl bindings).
No existing Rust CUE crate is usable: they are cgo wrappers or partial (the best native one passes 28 of 547 upstream archives).

## v1 must-have (in addition to ARCHITECTURE.md)

1. **AST keeps comments and line-break info** (doc comments, trailing comments, newline/blank line before a node).
   This enables `Value::doc()`, comment export, and later `fmt`.
2. **Printing a `Value` as CUE syntax** (`cue eval`/`cue def` output, Go's `Value.Syntax` + `format`).
3. **Language version per module** (`cue.mod/module.cue` `language.version`) and file-level `@experiment`.
   v0.18 semantics such as `explicitopen` depend on it.
4. **Tag injection:** `@tag(...)`/`-t` values and `@if` build tags in `LoadConfig`. Host-supplied values keep eval pure.
5. **Long-lived hosts:** dropping an `Instance` frees its arena. The `Context` caches (interner, parse cache) are bounded or evictable.
6. **Memory budget** next to the step and depth budgets: arena bytes plus string/list/struct size limits.
7. **Fuzzing gate:** cargo-fuzz targets (parse, eval, export round-trip) and differential fuzzing against `cue`.
8. **Defined thread model:** values are finalised (frozen) before crossing threads, so frozen values are `Send + Sync` with no locks
   (starlark-rust model).
9. **Stable facade:** `cuecue` is the semver-stable API, and `cuecue-eval` and below may change freely (Nickel's split).
   A future C ABI sits on the facade.

### Host controls

Use `Context::set_size_limits` before evaluation. The limits are inclusive
and disabled by default. String and byte limits count bytes. List and field
limits apply to each collection. `Context::arena_bytes` counts the reserved
storage for vertices and environments. A buffer can grow past the limit
before the next check. This measure excludes source text, compiled programs,
and separate heap allocations. It cannot bound process memory.

For independent packages, `Context::build_frozen(&instance)` builds each
package in its own arena. The last copy of the frozen value owns that arena.
Dropping a loader input alone does not release values built by `Context::build`.
Those handles stay valid for the life of their context.

Use `Context::stop_reason` to check why evaluation stopped. Replace the
context with `ctx = ctx.fresh()` to release its arenas and caches. This keeps
the host settings and starts a new cancellation token. To keep a value,
call `ctx.freeze(value)` first. Each worker can read the shared snapshot or
call `frozen.thaw(&mut worker)` to apply its own constraints.

## Loader diagnostics

`Context::load` keeps each message and its source positions in a separate
entry in `Error::diagnostics`. To inspect errors from the loader directly,
iterate over `LoadError::into_diagnostics()` in display order.

The three-field tuple constructor and tuple patterns no longer compile.
Use `LoadError::with_positions(message, positions, kind)` to construct an
error. Use `message()` and `positions()` for the first diagnostic. The
`kind()` method returns the first specific error kind in the group.
Use `to_string()` to print the complete group with source positions.

## Export from a Rust host

Use `Context::export_with_options` with `ExportOptions::default()` for strict
export. Set `lenient` to `true` to write incomplete leaves as `null`.
Conflicts and host limits still stop the export. An empty `paths` slice
selects the whole value. Otherwise, pass paths from `parse_path`. The output
is a struct keyed by the CUE paths, in request order. Each key occurs once.
A missing selection returns an error. Use `Context::exists` to test for it.

Use `cuecue::exported_data` to build a document from the result. Pass its root
to `cuecue::encoding::encode_yaml` or `cuecue::encoding::encode_toml`.
Use `Module::dependency` to read the version under an exact dependency key.

## Also v1 (promoted from should-have)

- Validating JSON/YAML/TOML data with source positions in the data file (`vet schema.cue data.yaml`), including multi-document YAML.
- TOML import and export.
- Host-registered builtin packages, pure and deterministic, with typed argument extraction (rhai/starlark/cel-rust style).
- Diagnostics with secondary spans for every conflicting conjunct, plus notes. Optional `miette`/`codespan-reporting`
  feature. "Did you mean" suggestions as a separate `help`, keeping the message text CUE-compatible.
- Introspection: `subsumes`, `equals`, `allows(label)`, `is_closed`, `expr()` decomposition.
- A package cache reused across loads, keyed by content hash and language version.
- A perf corpus of real third-party CUE projects (Timoni modules, Holos, cue-unity), with memory as well as time ratcheted.

## Also v1 (tooling)

- **Formatter:** `cuecue fmt`, byte-identical to `cue fmt` v0.18 (formatv2), verified against the oracle over the corpus.
- **Schemas:** JSON Schema and OpenAPI 3 export (`cue def --out jsonschema|openapi` parity) and import (`cue import`
  of JSON Schema, OpenAPI and Kubernetes CRDs), checked against the oracle where `cue` supports it.
- **Codegen:** Rust types generated from CUE definitions (build-script friendly), and `#[derive(CueSchema)]` producing
  CUE schemas from Rust types (in a `cuecue-derive` proc-macro crate).

- **Incremental evaluation** (watch mode, editors). It works in layers:
  1. Parse cache by file content hash.
  2. A package is re-evaluated only if its files, its imports, the tags or the language version changed. The
     package dependency graph comes from the loader.
  3. Within a package, the scheduler records which top-level fields each field's evaluation read. After an edit, only fields
     whose recorded inputs changed are re-evaluated; the rest are reused from the previous arena generation.
  Go has no equivalent (#2855). Correctness gate: for every corpus case and a random edit sequence, incremental
  results must equal a from-scratch evaluation.

- **Registry fetching** in a separate `cuecue-registry` crate, behind the `registry` feature of `cuecue`. It implements
  `ModuleResolver`:
  - `CUE_REGISTRY` config, with `registry.cue.works` as the default.
  - OCI distribution API and auth: docker config and `cue login` credentials.
  - Minimal version selection and checksum verification.
  - Writes into the shared CUE cache layout, so the cache stays interoperable with Go `cue`.
  - `mod tidy`/`mod get` equivalents in the CLI.

  The evaluator stays pure; only this crate does network I/O.

## Go package extraction

`cue get go` uses the installed Go toolchain to select packages and source files
with `go list`. Rust code reads the declarations and generates CUE. The 25 upstream
scripts pass. The type checker currently covers a subset of Go. For example, it
does not check all assignments to named types or compute all struct layouts for
`unsafe.Sizeof`.

## Editor support and profiling

`cue lsp` and `cue lsp serve` accept editor requests over standard I/O, TCP
and Unix sockets. Sessions keep separate copies of open files. The server
handles incremental edits, diagnostics, formatting and symbol requests.
It resolves references across packages and applies editor changes to imports.
Use `--extconfig PATH` to configure external validation. The editor must run
`cuelsp.externalvalidate` to send tracked files and unsaved changes for validation.

On Unix, `--cpuprofile` samples the process at 100 Hz. `--memprofile` records
allocation stacks and totals for allocated and live memory. Use `go tool pprof`
to read either file. The allocation tracker adds bookkeeping to Unix CLI
allocations even when recording is off.

## Later

Protobuf, a C ABI and Python bindings. Async resolver traits are a deliberate non-goal: hosts prefetch.
