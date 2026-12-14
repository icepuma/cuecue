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
| `convert.maxNestingDepth` | 10,000 | 10,000 (task results and Serde encoding) |
| YAML `MaxAliasNodes` | 50,000 | 50,000 |
| go-yaml flow level / indents | 10,000 | 10,000 |
| JSON nesting (Go `encoding/json`) | 10,000 | 10,000 |
| go-toml `maxValueNesting` | 10,000 | 10,000 |
| evaluation steps | none | none (opt-in `Limits::max_steps`) |
| evaluation depth | none (1 GB goroutine stack) | none (opt-in `Limits::max_depth`); the stack grows |

The editor now resolves navigation from source scopes. Syntax errors in
one declaration no longer prevent navigation to other declarations.

Go CUE v0.18.0 overflows its stack for `x: {>3,a!:int}` during bound
validation. Rust reports the required field conflict. Compare the diagnostic
again when the reference version can evaluate this input.

Go CUE v0.18.0 panics when it converts a complex constant directly to
CUE. Rust reports the source position and the value. CUE has no imaginary
literal. The real and imaginary parts are valid outputs.

Go CUE v0.18.0 with Go 1.27.4 panics on three array declarations
inside a function literal. Rust reports a recursive type for
`type A[T any] [len(A[T]{})]T` and an invalid length for
`type A [len((*A)(nil))]int`. For `type A [len([1]A{{}})]int`, Rust
uses the outer array length of one. The declaration test checks these
results separately. Exact comparison requires a working Go reference.

Go CUE v0.18.0 panics in `makeType2` when a type parameter expands
to a channel during generation. Examples include `type A[T ~chan int] []T`
and `type A[T ~chan int] struct{Val T}`. Rust returns a CLI error with
the position and channel type. It keeps the usual Go filtering rules
for fields declared directly as channels.

Performance-only notes (`ponytail:` on O(n·m) diff, ancestor walks, per-call
allocations) are not correctness shortcuts and stay until a benchmark says otherwise.

Go CUE v0.18.0 also panics on a module named `@v0`. Rust reports an
invalid path. For `a: [1, 2, a[2] + 1]`, `cue eval -e a` can panic if the
index exceeds the identifier table. Rust keeps the reference in that case.

## Open differences from Go CUE v0.18.0

See [the parity checklist](PARITY-GAPS.md) for the active evaluator,
Go extraction and diagnostic failures. The replay script covers the
cases marked E1, E2, G1, G2, G5 and D1.

- Go timed out on `type T (T);var X T=1` during the Go assignment checks.
  A second run stopped Go at 500 MiB on this input and the double
  parenthesis variant. Both remain open under R5.

- With a trailing `@` in the main module path, both tools reject
  `cue export .`. Go panics for a subdirectory. Rust reports an error.

- The [standalone export checks](STATUS.md#standalone-export-checks) count
  every timeout as a failure. Go exceeds 10 seconds on all three issue 4603
  inputs and the large inline union in issue 4540. Rust finishes all four.
  The issue 4603 tests check each result. The large inline union produces
  the same 15 tasks as the equivalent named definition in Go.
  At `8199d847`, Go also timed out on issue 4540 medium and Rust timed out
  on issue 4531 large. Both outputs matched in separate, longer runs.
- Debug formats such as `%#v` include process addresses. Tests check the
  node type, the live runtime address and repeated references in each
  process. Invalid directives such as `%f` can expose internal Go fields.
  Rust reports the referenced objects. Their memory layouts differ.
