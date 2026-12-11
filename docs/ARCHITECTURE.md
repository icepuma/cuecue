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
| `cuecue-cli` | `cuecue eval/export/vet` binary, used for differential testing against `cue`. |

## Correctness strategy

1. **Differential tests** against the pinned `cue` v0.18.0 binary: same inputs, compare exported
   output or error/no-error. Corpus: upstream `cue/testdata` txtar files plus cuenv's own schemas.
2. **Formal proofs** (anneal, Lean 4) of lattice laws on `cuecue-kernels`. Runs in CI on
   x86-64 Linux (anneal does not support macOS). Kernels stay scalar-only (Profile v1).
