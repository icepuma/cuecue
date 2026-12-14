# cuecue status and handoff

Snapshot: 2026-12-14. Branch `claude/repo-cleanup-2ecc97`, PR
[icepuma/cuecue#1](https://github.com/icepuma/cuecue/pull/1) into an empty `main`.
Use [the open parity checklist](PARITY-GAPS.md) for active failures,
reproduction steps and closure checks. The checklist below records past work.

## Goal and rules

cuecue is a pure-Rust CUE, pinned to Go `cue` v0.18.0, embeddable by cuenv and
any Rust host. The order of work is fixed:

1. **Phase 1, parity.** Match `cue` v0.18 everywhere: values, field order, exit
   codes, exact error text and positions, every CLI command. ← we are here
2. **Phase 2, speed.** Then optimise against Go's benchmarks (`docs/PERFORMANCE.md`).

Standing rules:
- **No shortcuts.** Root-cause fixes ported from Go's source (not inferred from
  its output). Anything that differs from Go goes in `docs/SHORTCUTS.md` until fixed.
- **Same limits as Go.** No extra caps; host budgets are opt-in.
- **Baselines only grow.** Never remove an id from a baseline file to get green.
- **Never commit the AGPL cuenv fixtures** (`tests/conformance/cases/cuenv`,
  `tests/conformance/vendor`); `scripts/fetch-cuenv-fixtures.sh` regenerates them.
- Commit in logical units; push to the PR after each verified unit. Never
  rebase or force-push the PR branch; changing `main` needs the user's OK.

## What must pass before we close the work

Keep these checks separate. One test can run thousands of Go comparisons.
Report the revision, new failures, remaining differences and the next check
for each area. A larger case count alone does not close an area.

| Area | Work to finish | Evidence needed |
|---|---|---|
| CUE language, CLI and schemas | Preserve the current baselines and audit the public API against v0.18.0. | Full workspace run with zero skips, exact output and diagnostics, and a test for each uncovered API. |
| Go extraction | Check named assignments, built-ins, constants and layout against Go. Record the first difference for each rule. | Standard library and declaration comparison counts in PARITY.md. List panics and nondeterministic diagnostics separately. |
| Reference limits | Keep the four standalone timeouts and debug output differences visible. | Run every input. Record exact matches, timeouts, crashes and process-dependent output separately. Never count an unavailable result as a match. |
| Incremental evaluation | Track field reads, invalidate dependent fields and reuse unaffected fields. | Compare edited results and diagnostics with a fresh build over the corpus and generated edits. Verify actual reuse. |
| Rust host features | Audit the v1 entries in FEATURES.md, including memory limits, retained data, frozen values, registry access and diagnostics. | Public API tests, feature combinations, repeated loads and measurements of retained memory. |
| Release checks | Run sustained differential fuzz tests. After correctness checks pass, compare speed and peak memory with Go. | Reproducible inputs for every failure, clean reruns and benchmark results in PERFORMANCE.md. |

## Where we are

Measured against `cue` v0.18.0. Latest full runs, per suite.

| Area | Matching `cue` | Notes |
|---|---|---|
| Parser and formatter (v2 and legacy) | 2,046/2,046 parser cases and 2,046/2,046 formatter inputs | All 4,092 stdin comparisons matched exit status, stdout and stderr for `cue fmt -` and `cue fmt --files -`. The 57 syntax errors and 2 package errors are checked separately. |
| Standard library | All comparisons pass | Includes all 3,407 math, 6,186 strconv and 5,738 template cases. |
| Data decoders | 927/927 | JSON 71, JSON Lines 10, TOML 158, YAML 688 |
| Upstream language cases | 538 / 538 | |
| Upstream command cases | 328 / 328 | All 140 command error messages match. |
| cuenv cases | 115 / 115 | |
| Standard-library cases | 60 / 60 | |
| Export corpus (CLI bytes) | output or failure 1,041/1,041, `--out yaml` 1,041/1,041 | Includes cuenv. The API and CLI match all 533 Go error messages. |
| CLI test scripts (upstream `testdata/script`) | 521 pass, 0 fail | All 521 scripts run. |
| JSON Schema / OpenAPI / CRDs, both directions | All recorded schema checks pass | JSON Schema generation passes 37/37. OpenAPI generation passes 34/34 v3 inputs. |
| Registry and every `cue mod` command | complete | module zips byte-identical |
| `tools/trim` | 92 / 92 | All upstream v3 archives match. A second trim leaves each valid result unchanged. |
| `get go` on the Go standard library | 379/379 | Go 1.27.4, darwin/arm64, CGO disabled. Compare status, stdout and stderr. |
| Open differences | See [SHORTCUTS.md](SHORTCUTS.md) | Includes timeouts, unstable output and inputs that crash Go. |

## Checklist

### In flight (verify, merge, push)

- [x] Push `1585424`: Go's `dep.go` ported in full, plus `cue def -l`
      file comments. Fixes `eval_issue4449`, `eval_issue2944`, `def_issue3476`.
      Needs one green full check (earlier runs were frozen by the Mac sleeping).
- [x] `def_comments`: fix is uncommitted in the runner's worktree
      (`worktree-agent-a617944054fd42b44`); verify, commit, merge.
- [x] `alias_target_version` script (Go's `carriedExperiments`).
- [x] Go's `astutil.Resolve` checks after parsing ("cannot have both alias and
      field…", "alias redeclared", …) as parse errors, one shared copy in
      `cuecue-syntax` (inspect, `worktree-agent-a7de8af31371d14e3`).
- [x] Lets resolved through the let vertex, as Go.
- [x] `issue4430` follows distinct inputs through repeated inline selections.
      Tests include embedded references and recursive inputs.
- [x] `issue3570` resolves references in task order. A lookup that starts a
      disjunction retains the source position of the reference.
- [x] `issue1684` groups equal pattern filters before comparison. On an
      ancestor cycle, a disjunction contributes its known kinds.
- [x] `iferror` and `references/let` retain the positions of individual
      guards and the first declaration in each file.
- [x] Keep the original reference while a disjunction is in progress.
      Selectors and iterations read fields from the active alternative.
      Blocked operands retain the first cycle error when evaluation resumes.
      Checked issue4373 and all six groups of cycle case 052 in both orders.
      `references_during_disjunctions` checks output, errors and counters
      for direct references, selectors, let bindings and recursive `or`.
- [x] `eval_ignore` cycle error naming `a` where Go names `b` (export, `eval -c`).
- [x] `eval -i -c` prints non-concrete values as their errors (`eval_ignore` passes).
- [x] `defaultsMulti` retains field declarations when equal partial alternatives
      merge. The evaluator compares field patterns and list constraints before
      it merges alternatives. It checks allowed fields after the final choice.
- [x] `issue217` (`cue eval` prints only the surviving alternative of `#A`.
      `cue def` keeps the original expression.)
- [x] Order exported fields after validation. Keep the selected value's path
      for explicit errors in `eval -c`, `def` and `export`.
- [x] Count inherited field restrictions and the reuse of temporary
      `let` contexts. See [the report](PARITY.md) for open cases.
- [x] Export checks shared fields in insertion order. It reports the same paths
      and positions as Go for `issue3571` and `selfold`. Output keeps field order.
- [x] cuenv `services-api` preserves the first reference for field order.
- [x] Nested definitions preserve inherited field restrictions. The full
      `exclude`, `issue317` and `embedpackage` cases match Go. Each file
      uses its own `explicitopen` setting in modules before v0.18.
- [x] `definitions/embed`, `explicitopen`, `explicitopen_cycle` and
      `selectclosed` match Go. The evaluator keeps separate embedding scopes
      and preserves field declarations in reference cycles.
- [x] `eval/embed` and `032_definitions_with_embedding` match Go.
      A lookup can use any matching pattern. Final validation checks each
      definition. Later references retain the errors of all rejected fields.
- [x] A concrete scalar can satisfy a reader before its remaining constraints
      run. The evaluator resumes the constraints when the reader completes.
      Optional fields participate in cycle detection in declaration order.
- [x] Compact diagnostics preserve the paths of composite disjuncts in
      `eval/counters` and `eval/notify`.
- [x] The three built-in cycles from `14c7c62` terminate. Export output and
      diagnostics match Go. See `95bcf48c` and `cd065175`.
- [x] Give each vertex a separate scope in schema validation. Compile JSON
      as a file and build YAML documents as separate expressions. Partial
      YAML validation permits missing required fields. All 74 direct checks
      matched Go for output, errors, and exit status.
- [x] All 74 JSON and YAML checks match all CUE counters. A `close`
      wrapper retains its source for schema evaluation. An embedded field
      registers once for updates. The source walk includes new declarations.
      All 22 closure checks and 18 notification checks also matched.
- [x] Slices evaluate each selected element and retain its scope.
      The bounds accept the full unsigned 64-bit range. See `8a3984e4`.
      All 127 slice comparisons matched in both `export` and `def`.
- [x] Both upstream `openlists` cases match. Built-ins and slices preserve the calling file's list rules. Closed literals retain the enclosing definition's rules. Equal alternatives keep the open value.
- [x] Compare validator arguments and disjuncts by structure. Include patterns,
      hidden fields and list constraints. Keep import paths as written.
- [x] Cycle case 025 rejects ambiguous defaults in isolation. The regression
      test covers all 27 combinations of defaults and concrete values.
- [x] The full `matchN` case matches Go. Nested defaults apply before schema
      checks. Errors retain the positions of definitions and copied values.
- [x] Keep the last failure for each right-hand alternative and retain
      explicit `error()` calls across steps. Use Go's sort for duplicate
      diagnostics. Interpolation errors include the input declarations.
- [x] Match `cue/builtins/error` and `cue/references/self`. Keep custom errors
      from list elements. Print field values after evaluation.
- [x] Apply Go format directives to interpolated `error()` messages. Preserve
      plain messages and format pending fields after evaluation.
- [x] Expose `Context::allows` for field and index selectors. Check the
      39 cases in Go CUE's `TestAllows` and six additional cases. An
      ellipsis in one constraint cannot open a separate closed constraint.
- [x] Compare traversal paths, kinds and concrete values with Go for 58
      inputs, including all 19 inputs in `TestWalk`. Keep the parent path
      through shared structs. Check callbacks when a caller omits a subtree.
- [x] Convert CUE numbers to a signed binary significand and exponent with
      `Context::float`. Use the default rounding mode of Go's `big.Float`
      (nearest, ties to even). Share the float64 range check with TOML.
- [x] Build lists from existing values with `Context::new_list`. Keep defaults,
      constraints and references. Return typed path selectors with `Context::path`.
      Preserve package scopes and distinguish wildcards from literal fields.
      Parse indices and quoted names for lookup and source positions.
- [x] Support typed path lookup and filling with values or expressions.
      Bind each enclosing scope directly in the compiler. Test wildcard,
      hidden, optional, required and definition selectors, list elements,
      conflicts, shared references and all six expression cases in `TestFillPath`.
- [x] Preserve missing fields, scope hints and source positions with
      `Context::lookup_path_value` and `Context::exists`. Resolve optional
      and required indices without adding list elements. Check closed lists
      and structs before applying patterns or an ellipsis.
- [x] Represent a value supplied to `FillPath` directly in the evaluator.
      Keep its lexical scope, declaration order and value in diagnostics.
- [x] Compile in-memory files with enclosing scopes, import paths and optional
      builtin inference. Test shadowing, hidden names and escaped imports.
- [x] Build parsed files and expression nodes with the original source offsets.
      Build batches with one result per input and combined build diagnostics.
      Compare raw byte input with Go on 104 cases including malformed UTF-8,
      byte order marks, NUL and syntax errors on separate lines.
- [x] Parse paths independently of lookup with `parse_path`. Keep quoted
      labels distinct from definitions and hidden fields. Report invalid
      expressions separately from missing fields.
- [x] Return the root value and owned path from `Context::reference_path`.
      Preserve the imported package instance and the scope of field references.
- [x] Keep invalid reference indices attached to their package root.
      Report fractional values, overflow and dynamic selectors in source order.
      Keep all three slice operands. Absent bounds use the zero value.
- [x] Compare and format typed paths. Select optional and required definitions,
      hidden fields, indices and wildcards. Test the scope of hidden definitions.
- [x] Return evaluated filters, selectors and combined constraints from
      `Context::pattern_fields`. Schedule list and field patterns in order.
      Compare 18 cases with Go, including bare and repeated ellipses.
- [x] Apply list and field patterns in registration order. Check numeric
      bounds for concrete indices and the wildcard. Test default branches,
      string alternatives and diagnostic order against Go.
- [x] Support `NilIsAny` with `Context::encode_with`. Encode `None` as
      `_` when requested. Preserve `null` for unit values and default calls.
- [x] Build evaluator values from Rust types with `cuecue_codegen::encode_type`.
      Test inline constraints, named definitions, recursive types and the same
      serialized examples as `cue vet`.
- [x] Provide `Context::encode` and `Context::decode` with the default
      `serde` feature. Check 13 cases for bytes, numeric limits, signed zero,
      enums, maps, schema constraints, defaults and nesting depth.
- [x] Check `Value.Subsume` results for 96 operand pairs under all eight
      combinations of Raw, Schema and Final. Include the OpenLists experiment.
      Check five recursive lists with and without default selection.
- [x] Add `Context::format_with` for Go CUE value formatting. Compare
      113 expression layouts with Go. Test numeric flags, raw bytes, docs,
      hidden fields, default selection and shadowed builtins.
- [x] Expose `Context::subsume` and `subsume_with` with diagnostics and the
      inexact marker. Check summaries and sorted details for 50 pairs in
      all eight profiles. A child conflict makes its containing value bottom.
- [x] Compare function types, closures, partial applications, tightened
      signatures and builtins. All 87 upstream cases and 244 additional
      pairs matched Go for all eight profiles (2,648 comparisons).
- [x] Keep each source import path in syntax output and inline comments.
      Verify module edits, version qualifiers, aliases and context transfers.
- [x] Add `Context::syntax_with` for Go's `Value.Syntax`. Preserve references
      in raw fragments and return a file, struct or expression as appropriate.
      All 480 comparisons with Go CUE v0.18.0 matched the formatted output.
- [x] Expose original syntax through `Context::source`. Preserve file
      identity, declarations, references, operands with shared offsets and
      the expression that supplies a merged scalar. Test imported fields,
      comprehensions and synthetic builtin ranges against Go v0.18.0.
- [x] Apply `CompileOptions` to loaded instances with `Context::build_with_options`.
      Resolve free names in the supplied scope and keep cache entries separate
      across scopes, import paths and builtin inference settings.
- [x] Add `Context::build_instance` for loaded, standalone and builtin
      package roots. Keep imported snapshots across reloads. A child field
      has no instance. Use the root from `reference_path` for its import.
- [x] Add `Context::fields_with` for Go's ordered field options. Preserve
      default and alias paths. Return missing required fields with their
      own errors and continue iteration after a child error.
- [x] Expose `ValidateOptions` and `Context::validate_with` for Go's
      Concrete, Final and DisallowCycles options. Compare all eight
      combinations on 20 values and verify nested diagnostic order.
- [x] Track closing through aliases and embedded definitions. Compare
      IsClosed, IsClosedRecursively and Allows on 84 values. Use field
      admission for generated Rust structs with an ellipsis.
- [x] Transfer values between independent contexts with `Context::import_value`
      and `import_values`. Rust handles carry the context ID. Import before
      unification, path filling or list construction. The transfer preserves
      shared references, source files, constraints and host functions.
- [x] Preserve zero values and the first operand's path in unification.
      Report rejected fields at the accepting schema. Compare chained
      and variadic unification, including closed definitions and defaults.
- [x] Add `Context::eval` for Go CUE's `Value.Eval`. Compare unification
      in both directions for nine pairs, including nested constraints.
      Check raw subsumption before and after evaluation for eight pairs.
- [x] Support `Value.Null` with `Context::value_null`. Compare its diagnostics
      and `is_null` with Go for 12 inputs, including defaults and conflicts.
- [x] Support `Value.Len` on lists, strings and bytes. Open lists return
      integer constraints. Preserve the path and position on errors.
- [x] Read signed and unsigned integers, decimal coefficients and exponents,
      and binary64 numbers. Report the saturated result and the rounding
      direction at range limits. Format integers in bases 2 through 62 and
      decimal numbers with CUE's five format directives.
- [x] Cache successful imports by package, module, display directory and
      transitive input fingerprint. Check repeated loads, edits to a shared
      dependency, old values, repeated errors and recovery in one context.
      Recompute hashes once per build to detect host edits to nested imports.
      Use the Go package ID for hidden fields. Remove redundant qualifiers.
      Keep explicit major versions and infer missing ones for resolved dependencies.
- [x] Preserve pending and evaluated arguments of `and`, `or` and `close`.
      Check their aggregate kinds before scheduling terms. Preserve the
      source of selected defaults and report reserved fields in messages.
- [x] Print typed node and runtime references for `%#v` on an
      `adt.Formatter`. Check repeated arguments and transferred values.
- [x] Use Go regular expressions for operators, bounds and field patterns.
      Preserve operand positions across references. Keep closed scalar types
      and incomplete values in debug output.
- [x] Compare 2,319 scalar bound cases and 1,044 cases with references and
      validators. Check numeric equality, range order and implied types.
- [x] Convert syntax labels into typed paths. Preserve hidden package names,
      required and optional fields, and errors at each selector. Check
      `Allows` for explicit ellipses and scalar conflicts.
- [x] Format individual selectors and paths. Print a plain index as `2`
      on its own and `[2]` in a path.
- [x] Preserve error paths for explicit errors and nested conflicts.
      Resolve shared values before typed access, including lists without defaults.
- [x] Keep the original receiver path for field iteration errors. Check
      aliases, explicit errors, defaults and child paths against Go.
- [x] Use the value source for positions and filenames. If a merged value
      has no single source, use the last leaf expression with a position.
- [x] Resolve defaults in comprehension conditions and loop sources before
      checking the value kind. Report unresolved choices at the clause.
      Compare 1,080 list and slice checks and 932 checks for comprehensions
      and operand positions with Go CUE.
- [x] Keep the source of each operand through selectors, defaults, unary
      plus and slices. Check 1,257 operator cases, 1,440 bound cases and
      864 slice cases against Go CUE.
- [x] Resolve loop bindings in their own scope. Keep earlier list items
      when a guard reports a child error. Check ordered bounds after a
      struct conflict. All 9,000 generated comparisons of `eval`, `def`
      and `export` matched after fixes for 441 differences.
- [x] Preserve source spelling for invalid selector operands, including
      values transferred to another context. Compare 138 selector inputs.
      Check 199 slices in both `eval -i` and `export`. At `263505e8`, a mutual
      reference reported the selected field instead of the whole selector.
      All five mutual reference tests passed at `bb76e478`.
- [x] Track when a comprehension can supply fields or a value separately.
      Preserve list items before a failed condition. Keep shared references
      and the source of incomplete values in interpolated error messages.
      All 2,685 diagnostic comparisons and 9,000 generated comparisons
      matched Go CUE at `bb76e478`.
- [x] Compare expression operands before and after evaluation. The 3,904
      valid comparisons matched Go after fixes for ranges, validators,
      list members and failed frames. Both compilers rejected `out: byte`.
      The full run at `20966cfa` found a lost alias path. The regression
      test now checks the path and the value of the scope at `bdf2c841`.
- [x] Check pending list reads and missing fields across scopes. All 1,928
      generated comparisons and 81 focused comparisons matched Go.
- [x] Check nested builtin calls in `get go`. All 270 comparisons matched
      Go. The declaration suite includes 58 new regression cases.
- [x] Check current limits when reading cached and thawed collections,
      required fields, bounds and validator arguments.
- [x] Check evaluated alternatives before kind and default queries. Go
      returned only null for the recursive optional field. The expression
      still exposes both alternatives. All 6,444 valid field checks and
      4,958 valid root checks matched. Both compilers rejected `byte`.
- [x] Check closed alternatives in embeddings and pending list items.
      All 866 comparisons matched, including the 82 former differences.
- [x] Check failed imports and frozen edits for retained source files.
      Repeated host checks keep the first failure after a limit change.
- [x] At `79cf0f39`, all 1,164 workspace tests and 15 documentation
      tests passed with no skips. All 8,317 Go declarations matched.
      All 202 [regression comparisons](PARITY-GAPS.md) passed.
- [x] Read exact decimal values and byte streams from a host. Apply the
      current limits to cached values and values transferred between contexts.
- [x] Preserve each source position in grouped loader errors. See
      [the constructor change](FEATURES.md#loader-diagnostics).
- [x] Validate a module path against its supplied version. Check local and
      main modules, version ordering and the path in version errors.
- [ ] Compare unsupported debug directives that expose Go field layouts.
      See SHORTCUTS.md for the limits of these comparisons.
- [x] Match `cue/benchmarks/issue3517`. Retry pending reads when a conflict
      resolves a cycle. Preserve child errors in failed disjunctions.
- [x] Match `cuenv/reject/readiness-typo`. Keep nested disjunctions in evaluation
      order. Move defaults to the front of the result. Include the package
      name in hidden field paths when printing shared and cyclic values.
- [x] Match `checkdefined`, `issue2568`, `issue837`, `chain` and `issue429`.
      Test defaults and child errors in comparisons with `_|_`. Read known
      scalars before dependent bounds. Resolve nested aliases before field
      checks. Distinguish forward references from completed temporary values.
- [x] Match `cue/builtins/closed`. Preserve incomplete references and scalar
      source positions through `close()`. Evaluate nested calls in their own scope.
- [x] Check whether a conditional changed the error status of its operand
      after evaluation.
- [x] Match `cue/builtins/reclose`. Evaluate closed literals in their destination.
      Track how each alternative closes its fields. A spread conjunction
      checks its operands against each other and permits unrelated outer fields.
- [x] Report cycles in nested fields that a waiting comprehension can add.
      Keep the original error when another comprehension later adds the field.
- [x] Match `cue/cycle/issue241`. Keep scalar dependencies between alternatives.
      Report the reference and bound positions when a cycle prevents a default choice.
- [x] Match `cue/cycle/compbottom2`. Track the fields that active conditions can add.
      Preserve nested cycle errors when a later condition rebuilds a field.
- [x] Match `cue/cycle/freeze`. Keep the set of fields that a loop or builtin read.
      Allow updates to existing fields. Report new fields at the update and the first read.
- [x] Match `cue/cycle/issue2627`. Let a builtin read its own declared fields.
      Keep temporary cycles separate from errors when another field calls a builtin.
- [x] Match `cue/cycle/issue3118` and `cue/eval/incomplete`. Use the type or bound
      when a scalar cycle cannot supply a value. Keep errors from both operands.
- [x] Match `cue/comprehensions/nested2`. A loop can read its source fields before
      unrelated tasks finish. Resume the tasks when a reader needs the full value.
- [x] Match `cue/comprehensions/pushdown`. Reserve literal fields in declaration order.
      Report unresolved dynamic keys at the key and preserve the source of a structural cycle.
- [x] Match `cue/cycle/evaluate` and `cue/cycle/self`. Detect cycles when a builtin reads
      list elements. Check both arguments of integer operations and keep their positions.
- [x] Match both `cue/cycle/issue4228` messages. Keep the lookup state of the
      original node and share fields within the same disjunct.
- [x] Match `cue/cycle/issue4367c` and `cue/disjunctions/nested`. Keep the path
      of the reader in cycle errors. Implement the `__no_sharing` marker.
- [x] Preserve the original field errors for Git and parent path references in cuenv.
- [x] Match `cue/eval/sharing`. Keep the original target of a shared reference
      in each alternative. Select list element defaults in `list.FlattenN` at
      depth zero and preserve the source of a cycle during finalization.
- [x] Match `cue/disjunctions/errors` and the three cuenv task diagnostics.
      Check nested literal conflicts before evaluating alternatives. Combine
      pending task errors with the first failed field. Keep a custom error
      from a later field if a previous lookup already evaluated that field.
- [x] Match all 40 cuenv error messages. Preserve parent field restrictions
      in nested alternatives. Count each inherited conflict once.
- [x] Match `cue/eval/disjunctioncross`. A guard can start a disjunction
      when it reads its own value. Keep the source of the first read.
- [x] Match `cue/cycle/051` and `052`. Keep shared scalar constraints pending
      until the evaluator finishes the choice. Keep the source of a failed read.
- [x] Match `cue/disjunctions/edge`. Propagate embedded fields before the
      choice. Isolate changes in each alternative. Report the position of
      the operand when a selector or index cannot resolve a choice.
- [x] Match `cue/disjunctions/elimination` and `cue/eval/disjunctions`.
      Keep shared references and distinct let declarations in alternatives.
      Resolve pending lookups before selecting a default.
- [x] Match `cue/eval/closedness`. Reuse nested field permissions across
      repeated references. Keep validator positions on rejected fields.
- [x] Match `cue/functions/tighten`. Check the tightest bounds and keep
      the source of a returned closure when comparing function signatures.
- [x] Match `cue/functions/native`. Keep valid alternatives in recursive
      calls. Reuse successful results and retain error positions for
      return types and partial applications.
- [x] Match `cue/eval/nonrooted`. Complete pending scalar checks on the
      consuming task. Report shared failures once. Check comprehension
      bindings at the destination and preserve the source of a failed choice.
- [x] Match `cue/cycle/builtins`. Keep reference paths when recursive
      validators check a schema. Report cycles at the affected field and
      keep the source positions of nested errors.
- [x] Match `cue/definitions/typocheck` and `cue/eval/closedness_old`.
      Keep field permissions in the scope of the original embedding.
      Apply field errors to the selected alternative of a disjunction.
- [x] Match `cue/cycle/structural`. Report a cycle on the reference that
      points back to the active value. Keep the source of the enclosing
      builtin when it evaluates a recursive expression.
- [x] Match `cue/cycle/inline`. Carry the reference chain into nested
      expressions. Let selectors read fields before the final cycle check.
      For `X: {a: b.a, b: X & {}}`, report both the structural cycle at
      `X.b.b` and the undefined field at `X.b.a`.

- [x] Support cancellation across threads and a fresh evaluation arena with
      the same host registry, interpreter and budgets. Check that the old
      cancellation token cannot cancel the next job.
- [x] Expose registry loading through the optional facade feature and verify
      loading a dependency from an offline module cache.
- [x] Read typed field and declaration attributes with argument order,
      key lookup, flags and integer conversion.
- [x] Add optional limits on arena storage, string and byte lengths, list
      lengths and field counts. Test cached and imported values too.
- [x] Share a frozen graph between concurrent readers. Test independent
      constraints in three workers after the original context is dropped.
- [x] Expose input notes and the primary position separately. Suggest a
      unique public sibling field one edit away in `Diagnostic::help`.
      Keep the CUE message and its display unchanged.
- [x] Add optional `codespan-reporting` labels and notes. Test byte columns,
      Unicode characters, end of file and unresolved filenames.

### CLI

- [x] `cue eval` printed a passing `matchN`; a conflict with `matchN`'s data
      copy printed `struct` where cue prints `{}` (Go's `finalCfg`, `updateNodeType`).

- [x] A pattern alias referenced outside its pattern (`labels.txtar`, `Z`) gives
      two extra compiler errors cue doesn't (`unreferenced alias…`, `reference "Z" not found`).

- [x] `encoding_comments`, `vet_issue1319`, `export_incomplete`.
- [x] `export_issue3986` now keeps the extra schema errors from `matchN`
      in the validation context that produced them.
- [x] The Go toolchain runs the generated code tests and the local module proxy tests.
      `exp_gengotypes` passes with the declaration comments, comprehension positions
      and predeclared bound error order that Go uses.
- [x] `eval_try_err` and the error messages for `else` and `try_compile_errors`.
- [x] `openapi generate` in the CLI reports Go's `openapiError`.
- [x] The evaluator records recursive closedness when it creates an arc.
      Temporary values can share definitions. Open selectors and indexes
      keep the operand open.
- [x] Evaluate `if ... else` and `for ... fallback` in structs and lists.
      A fallback runs once in the outer scope when no iteration yields a value.
      The scheduler checks both bodies for cycles.
- [x] Evaluate `try` bindings, struct-form `try`, and optional references.
- [x] Match `cue/cycle/comprehension`. Compare the values supplied by each iteration
      of a recursive copy. Check structural cycles when processing the subfields.
- [x] Match `cue/cycle/issue4495`. Compare recursive `let` inputs by value.
      Preserve the reference chain and the active alternative during selection.
      Check all 18 examples separately, including the successful nested list export.
- [x] Match `cue/eval/bounds` and `cue/eval/required`. Check equality bounds on
      structs and lists after their fields are complete. Report each required field
      that conflicts with an embedded scalar. Allow lookups on partial inputs.
- [x] Match `comprehensions/try` cycle diagnostics. Record the list type before the loop runs.
      Count its elements only when the list is available.
- [x] `cue add --list` parses a named template and executes it for each build before writing files. Tests cover module data, exclusions, syntax nodes, cycles, and failure before writes.
- [x] Share the build instance across template executions for the same package.
      `AddFile` parses the source. `AddSyntax` keeps file identity. `Complete`
      links package names and records import errors. `token.File.SetLines`
      updates existing positions without changing saved `token.Position` values.
- [x] Preserve Go collection types and nil values in build templates. Link identifiers across files and report unused or redeclared imports in `ResolutionErr`.
- [x] Expose module versions and dependencies, shared build contexts, token positions, and resolution error lists to build templates.
- [x] Keep parse errors on invalid files and the build instance. Preserve import
      positions, package paths, and wrapped causes through nested imports and cycles.
- [x] Concrete printing and deferred field errors from the work on
      `b11d680` are covered by `f347207a` and `b8847b08`.
- [x] Run all 92 upstream trim cases in `cargo test -p cuecue-cli --test trim`.
- [x] Run all 25 upstream `cue get go` scripts. All pass.
- [x] Use the Go target architecture for unsigned constants, array bounds and
      `unsafe.Sizeof`, `unsafe.Alignof` and `unsafe.Offsetof`. Compare output and
      errors with Go CUE on Linux for `386` and `amd64`, including nested generic
      types, pointer embedding and array length overflow.
- [x] Count bytes in constant strings. Compute `len` and `cap` for arrays and array pointers.
      Check calls and channel receives in array expressions. Preserve inferred
      array elements when removing function bodies, as Go CUE does.
- [x] Infer call results for Go layout constants. Compare 76 calls with Go CUE
      on Linux 386, amd64, arm64 and js/wasm. Include generic methods, tuple
      results, variadic calls, interface constraints and indexed functions.
- [x] Evaluate ordered constants and infer enum membership from initializers.
      Round typed binary floats at each operation, including subnormal results.
      Check `min`, `max`, typed declarations and diagnostics against Go CUE.
- [x] Evaluate complex arithmetic, comparisons, conversions and real and imaginary
      parts. Check component precision and errors against Go CUE. Direct complex
      output returns an error because CUE has no imaginary literal. Go CUE
      v0.18.0 panics on this input.
- [x] Check package and import names, field and method names, parameter
      scopes, generic type arguments, initializer counts and recursive types.
      Compare both locations for duplicate declarations and each step of a cycle.
- [x] Compare `get go --outfile -` with Go CUE for each package from
      `go list std` with CGO disabled. Include vendor imports, compiler
      builtins, long string expressions and original literal comments.
- [x] Compare 100 Go constraint cases with Go CUE. Check explicit type
      arguments, method sets, unions, map keys and recursive aliases.
- [x] Check generic calls in package initializers. Compare 217 cases for
      inferred arguments, dependent constraints, assignment, variadic calls,
      selector errors, function values and parser recovery with Go CUE.
- [x] Check 108 calls with generic function arguments. Infer the types of
      the callee and its arguments together. Check both possible diagnostics
      when Go assigns conflicting defaults in map iteration order.
- [x] Compare 25 method cases. Check pointer receivers, embedded methods,
      generic receivers, method values, interfaces and function fields.
- [x] Compare 117 method expression and selector cases. Check explicit
      receivers, method values, promoted fields and the error interface.
- [x] Compare 185 operand cases. Check type expressions, nested literal
      keys, make argument counts, integer sizes and capacity bounds.
- [x] Compare 107 conversions and runtime size expressions. Check numeric
      bounds, pointer and slice conversions, interface constraints, nested
      errors and dynamic sizes from len, cap, min and max.
- [x] Compare 168 built-in calls with Go CUE. Check len, cap, append,
      copy and new. Include Go 1.25 and 1.26 module versions, variadic
      arguments, slice element types and calls with multiple results.
- [x] Compare 89 cases for clear, close, delete, panic, print, println,
      recover and interface assignments. Check the Go 1.21 requirement
      for clear and report invalid arguments before missing values.
- [x] Compare 314 cases for min, max, complex, real and imag. Include
      variable and constant declarations, aliases, tuple results, invalid
      expressions, extreme exponents and the Go 1.21 version check.
      Test two more direct complex outputs separately. Go CUE panics on
      these inputs. Check the Rust error and compare the extracted parts.
- [x] Compare 249 more Go declarations. Check variable and constant
      assignments, multiple results, inherited expressions with iota,
      array lengths, shift counts and integer overflow. Compare the order
      and source positions of errors when one expression has two errors.
- [x] Compare 173 index and slice cases in package initializers. Check
      map key types, result counts, array bounds and string byte lengths.
      Track generic applications by syntax node so a nested call cannot
      hide an undefined name or an initialization cycle in the index.
- [x] Compare 373 more package declarations. Check unary and binary
      operators, comparisons, shifts, typed constant overflow, channel
      receives, type assertions and calls on non-functions. Check the
      source positions and order of errors in nested expressions.
- [x] Compare 431 declarations that use the Go unsafe package. Check
      pointer conversions, argument and result types, field selection,
      dot imports, aliases and errors. Repeat 22 declarations for Go
      1.16, 1.17, 1.19 and 1.20. Check offsets, lengths and oversized
      types on Linux 386 and amd64. Keep valid field offsets and alignment
      when the total size exceeds the signed 64-bit limit.
- [x] Check instantiated Go types for map keys, list elements, nested
      structs and JSON v2 tags. Compare generated files with both codecs.
      Go CUE can emit a reference to `#Dict` without a definition when it
      omits the generic declaration. The output comparison includes this case.
- [x] Report syntax errors before resolving imports from invalid files.
      Report both invalid package names and missing modules. Resolve imports
      before reading embedded files.
- [x] Check the type of the first argument of `make` before the argument
      count. Report size errors in operand order. Add 92 regression cases.
- [x] Check 73 uses of built-in functions as operands. Keep the order of
      argument errors and the source spelling of parenthesized operands.
- [x] Compare anonymous interfaces by method set. Check 20 `copy` cases,
      including aliases, embedded interfaces and recursive signatures.
      Keep private methods from separate packages distinct.
- [x] Preserve Go's 512-bit rounding after a constant exceeds the exact
      fraction limit. Check 19 large real and complex expressions.
- [x] Compare 158 array declarations and literals with Go CUE. Check explicit
      and inferred lengths, key order, duplicate indices, assignment errors and
      cycles. Test both top-level literal bodies that Go removes and
      nested literals that Go keeps inside inferred arrays.
- [x] Compare 144 map literals with Go CUE. Check duplicate keys after type
      conversion, dynamic types of interface keys, nested assignments and
      error order. A rejected key prevents evaluation of its value.
      For integral keys outside the signed and unsigned 64-bit ranges, Go
      compares constant identity. Keep typed references distinct from new
      conversions and repeated declarations.
- [x] Check values before reporting an invalid composite literal type.
      Leave possible field names unresolved. All 113 comparisons matched.
- [x] Check function literals in inferred arrays. Compare 125 declarations
      with Go CUE, including names, branches, closures and return values.
      Go CUE filters missing returns even when it retains the body.
- [x] Compare 149 more declarations with Go CUE. Check switch and select
      clauses, channel directions, range variables, deferred calls and
      duplicate cases. Check integer and function iteration before Go 1.22.
- [x] Compare 40 local assignment cases. Check short declarations, target
      validity, value counts, multiple results and compound operations.
- [x] Compare 188 further declarations. Check return parameter shadowing,
      short declaration scope, closure error order, untyped assignments,
      comma-ok results and calls that return no values.
- [x] Add 164 comparisons for local variables and constants. Check result
      counts, scope order, repeated initializers, iota, typed constants,
      invalid declarations, duplicate map keys and duplicate switch cases.
- [x] Compare 98 cases for local functions, types and aliases. Resolve
      names in the current block before built-ins and predeclared types.
      Check type conversions, distinct declarations and recursive types.
- [x] Compare 254 cases for generic types, type arguments, recursive
      declarations and conversions. Preserve the scope of captured variables
      when checking function literals inside composite values.
- [x] Check operand text, literal precision, inherited constants and pointer
      types in local declarations. Count exact comparisons separately from
      reference crashes and diagnostics that can occur in either order.
- [x] Compare 168 cases for generic constants, array lengths, invalid
      declarations and arguments to `new`. Check array lengths before
      storage cycles. Test three Go crashes separately (see SHORTCUTS.md).
- [x] Compare 81 struct literals and 42 Go 1.27 cases with Go CUE.
      Check field order, access, duplicate keys, promoted fields and conflicts
      with enclosing fields. Use Go simple Unicode folding for suggestions.
- [x] Check 23 calls with invalid arguments. Check the argument count for
      `new` before its operands. Report invalid `...` before operand errors.
- [x] Compare 63 calls with multiple invalid arguments. Check each operand
      in order, including calls with zero or multiple results.
- [x] Compare 102 Go builtin calls and declarations. Expand calls with
      multiple results in layout expressions. Preserve untyped complex
      values and check generic function arguments before builtin diagnostics.
- [x] Compare 23 shift expressions with Go. Check the operand type after
      implicit conversion in numeric builtins and argument assignments.
- [x] Compare 153 Go declarations with numeric builtins. Keep result types
      after late shift errors. Report assignment errors at the use site.
- [x] Compare 593 declarations with Go. Check nested struct tags in
      conversions, slice bounds in source order, calls through function
      values and the final types of arithmetic operands. Add 56 cases
      to the declaration suite.
- [x] Detect missing generic function bodies. Infer type arguments when
      a variable holds a generic function. Retain the conversion result type
      after operand errors. Compare 25 declarations and 24 version checks.
- [x] Check all terms of a type parameter for len, cap, clear, close,
      delete, append, copy and make. Compare channel directions and map
      keys. Check untyped constants against each permitted type.
- [x] Preserve inferred types in Go 1.26 new expressions. Distinguish
      pointer types from dereferences during layout calculations. Resolve
      package variables before predeclared names. Add 84 declaration cases.
- [x] Check arithmetic, comparisons, shifts, pointer dereferences and
      channel receives across generic type sets. Preserve shadowed names
      when computing sizes, formatting diagnostics and generating Go tags.
      Of 986 declarations, 984 matched. Go panicked on two channel types.
      Four regression cases check the Rust diagnostic for channel types.
- [x] Apply generic constraints to min, max and integer sizes. Keep
      the result type of generic complex, real and imag calls after Go's
      diagnostic. Resolve slice element types for constant layout checks
      in both declaration checking and schema generation. Add 33 cases.
- [x] Check generic indexing and slicing across Go constraint terms.
      Compare map keys, element types, addressability and array bounds.
      Preserve variable-size results for slice and string parameters.
      All 449 direct comparisons matched Go. The declaration suite includes
      90 combinations of constraints and subscripts.
- [x] Keep array lengths and field types available when generic elements
      have variable size. Check nested unsafe calls for constant results.
      Preserve the first compatible channel in `make` diagnostics.
      All 144 direct Go comparisons matched.
- [x] Check conversions across the type sets of Go parameters and resolve
      generic aliases in their declaration scope. Preserve literal types
      after invalid elements and keys. All 920 direct comparisons matched.
- [x] Apply Go language version rules to generic declarations, type sets,
      instantiation, and assignment. All 234 comparisons across nine Go
      language versions matched, including diagnostic positions.
- [x] Check invalid operands before the enclosing call or initializer.
      Preserve diagnostic order for shared initializers, inherited constants
      and missing callees. Distinguish shadowed type parameters from builtins.
      Check numeric promotion and conversion errors in min, max and complex.
- [x] Preserve the pointer type of `new(expr)` after a Go language version
      error. Check later errors in assignments, constants and binary expressions.
      All 126 comparisons for Go 1.25 and 1.26 matched Go CUE.
- [x] Check constants used in array bounds before their dependents.
      Preserve types after overflow and report invalid initializers at the
      declaration. Compare 36 regression cases with Go CUE.
- [x] Check both results of map access, channel receives and type assertions.
      Resolve aliases for interface checks. Preserve the declared names in
      assignment errors. Check parenthesized builtins and the Go 1.21
      requirement for `clear` in statements, including `go` and `defer`.
- [x] Check control expressions, switch cases, compound assignments,
      channel sends, generic functions and variadic parameters. Resolve
      local names before imports. Check index errors in source order.
      Preserve literal spelling only for explicit constant initializers.
- [x] Check generic functions in constants, failed type declarations and
      string lengths for unknown constants. All 330 new comparisons passed.
- [x] Check data forms, file qualifiers, transitive build tags, binary input
      and output, and Unicode byte order marks. Check the positions in
      Protobuf parser diagnostics.
- [x] Validate module data with the CUE v0.18.0 schema. Check the module
      path, language version, dependency versions and default major versions.
      Keep schema positions in error messages.
- [x] Check initialization cycles through builtin calls and nested array
      lengths. Compare 18 additional declarations with Go CUE.
- [x] Watch embedded files and patterns in the language server. Include
      excluded files from imported packages in the host dependency list.
- [x] Check defaults for open lists and multiple marked alternatives. Keep
      source constraints when a list contains a default expression. Check
      references separately. Preserve distinct documentation groups.
- [x] Check dependent Go declarations after failed initializers. Include
      forward references and multiple return values.
- [x] Keep alias paths when inspecting expressions. Check semantic operands
      of `and` and `or` with defaults, invalid arguments and empty lists.
- [x] Preserve source positions and comments when two schema revisions
      generate the same CUE. Check incremental loads, freeze and thaw.
- [x] Restrict flags by command. Check output file names, contents and
      standard output against Go. Resolve input and output qualifiers with
      the same parser. Check package discovery before import filtering.
- [x] Reject invalid spreads on Go builtins. Check both the operands and
      later uses of the invalid call. Preserve explicit variable types.
      Compare integer conversions, overflow and rune diagnostics with Go.
- [x] Preserve unary operators on numeric literals. Check the first literal
      in a conjunction and resolve disjunctions before checking unary types.
- [x] Check tied defaults, bound implication and builtin validators in
      equality and subsumption. Preserve the argument position on failure.
- [x] Stop cancelled and over-budget builds before allocating more source
      references. Check arena size and source ownership after 32 retries.
- [x] Compare binary operands separately for subtraction and regular
      expressions. Test byte patterns and the positions of selected defaults.
      Check 1,600 generated expressions in the CLI regression suite.
- [x] Preserve the evaluation state of validator arguments during equality
      checks. Carry the cycle state into inline lists in recursive schemas.
      Compare list indices when checking for duplicate items.
- [x] Keep known function result types after a Go argument error. Check
      unresolved component types, generic calls and invalid sizes in `make`.
- [x] Keep alias paths when reading list elements. Test scalar accessors,
      declared module dependency versions and YAML and TOML output.
- [x] Keep import positions separate from loader messages in host diagnostics.
      Check the source of a structural cycle through an inline list argument.
- [x] Support strict and lenient export for whole values and selected paths.
      Report conflicts, missing selections and cancellation in both modes.
- [x] Check pointer assignments, recursive type sets and map key constraints.
      Preserve interface method results and untyped shifts in size calculations.
- [x] Keep earlier type errors during built-in calls and constant checks.
      Check shifts in local assignments and report the underlying integer type.
- [x] Preserve initializer scope for nested functions in conditions, switch
      expressions and cases. Compare 115 inputs with Go CUE.
- [x] Keep the first binding for duplicate names in function signatures.
      Identify parameters and named results in type errors. Compare 93 inputs
      with Go CUE, including deferred calls to built-in functions.
- [x] Report both operand errors in compound assignments. Check the target
      after the arithmetic operation. Keep the Go diagnostic order for
      assignments, short declarations, increments and range loops.
- [x] Reject assignments to local types. Keep unused-variable errors for
      parenthesized targets. At `f625a4b7`, two existing declarations lost
      that error. At `e8060a65`, both matched in 180 focused comparisons.
- [x] Round constant fractions to 512 bits before formatting floating-point
      diagnostics. Compare 63 conversions, including subnormal values.
- [x] Check conversion to an interface before assigning the default type
      of a constant. Check nested parentheses and later uses of the result.
      Compare 246 conversions with Go CUE.
- [x] Preserve parentheses in call diagnostics, including calls with
      multiple results. Check constant operations before assigning the
      arguments. Compare 23 parenthesized calls and 388 constant cases.
- [x] Keep the selected type alias in `min` and `max`. Compare constants
      after rounding to the common operand type. Preserve the source of
      promoted arguments in numeric built-ins. Compare 517 cases with Go.
- [x] Compare 324 cases for named types, aliases and channel assignments.
      Check 276 layout cases for generic structs, embedded fields, method
      values, zero-size fields and pointer indirection.
- [ ] Complete Go type checking and constant evaluation in `get go`, including
      builtin calls and diagnostics for invalid expressions.
- [x] Compare 57 import commands with Go CUE. Check mode selection,
      directory filters, schema order, text placement, standard input,
      format overrides and invalid inputs.
- [x] Compare 60 module edits with Go. Check both module files, output and exit
      status. Apply repeated flags in order. Validate schema constraints before writing.
- [x] Compare completion scripts for Bash, Fish, PowerShell and Zsh byte for byte.
      Check completion candidates, descriptions and directives against Go.
- [x] Compare CLI flag parsing with Go, including negative expressions, repeated
      options, boolean values, help topics and error order.
- [x] Run all 521 CLI scripts. The language server and profiling scripts pass.
- [x] Load CUE packages with editor overlays. Resolve definitions, references and rename edits across module imports. Refresh diagnostics after edits and file changes.
- [x] Support immediate and deferred code actions. Add, remove and toggle struct braces. Organize imports with scope and comment tracking. Use the same bounded text diff for formatting and actions.
      As in Go CUE v0.18.0, removing braces keeps the field span. It can remove comments between that span and the braces.
- [x] Handle workspace folders and configuration changes, dynamic file watches, active module and import directories, progress messages and delayed error reports. Keep unsaved buffers when files change on disk.
- [x] Support external validation with `cuecue lsp --extconfig PATH [--extprofile NAME]`.
      The server connects when the editor opens a file in a Git repository.
      Only the `cuelsp.externalvalidate` command sends the tracked working files,
      including unsaved edits. The client removes credentials from repository
      URLs and rejects links to files outside the tracked set. A null profile
      returns an error. Go CUE v0.18.0 panics for that input.
- [x] Find completion candidates in source scopes. Preserve incomplete field
      values and selectors, lexical variables, repeated declarations, imports,
      and the distinct edits for field and variable suggestions. Check standard
      library signatures against Go CUE for all 387 members in 33 packages.
- [x] Resolve call labels through function aliases, partial applications and
      standard library imports. Show signatures for user-defined functions.
      Track parameter, default, return and body scopes while editing. Verify
      that a local declaration of `close` takes precedence over the builtin.
- [x] Show source constraints and linked documentation on hover. Resolve
      function parameters, list aliases, and references across packages.
      All 196 hover comparisons match Go CUE v0.18.0.
- [x] Resolve imports from the local module cache and local replacements.
      Include unsaved edits to dependencies and module replacement rules.
      Editor requests do not download modules.
- [x] Complete JSON and YAML field names. Preserve JSON quotes and YAML
      mapping scopes. Exclude variable suggestions in data files. Check
      341 requests against Go CUE, including incomplete keys and values.
- [x] Use the source scopes for definition, references, and rename. Follow
      imports in unfinished files and include references from test and tool
      files. Go CUE v0.18.0 matched all 3,745 requests at 749 positions.
- [x] Parse YAML documents independently for completion. If only one
      document produces syntax, keep its original offsets. Several documents
      produce a list with no source position and a null completion response.
      Checked 131 additional requests against Go CUE.
- [x] Link embedded JSON and YAML to the CUE packages that constrain them.
      Resolve file and glob attributes, including shared files and unsaved edits.
      Go CUE v0.18.0 matched all 2,163 requests in 26 embedding fixtures and
      all 70 checks for overlapping YAML globs.
- [x] Apply imported schemas across conjunctions, disjunctions and list
      elements. Include import sites in package references. All 4,361
      editor requests at 623 positions matched Go CUE v0.18.0.
- Go sometimes produces different edit ranges for the same completion
  request. At the end of `x` in `[for v in x {v}]`, Go replaced `x` in 55
  of 60 runs and inserted after it in five. Rust replaces the identifier.

### Shortcuts to remove (`docs/SHORTCUTS.md`)

- [x] Add constraints to live fields during comprehension and selector reads.
      Preserve loop bindings, pattern and list constraints, and legacy embedding
      permissions. Compare output and evaluation counts with Go CUE.
- [x] Preserve source fields during re-embedding. Run parent tasks before
      selecting shared values. `nested_embedding_updates` compares 30 cases
      with Go, including dynamic keys, list items and nested alternatives.
- [x] Remove trial evaluation and resets from comprehension scheduling.
      Run producers on demand and preserve the registration order for
      blocked guards. `comprehension_dependencies` checks 64 cases with Go.
- [x] Resume blocked cycle tasks when a dependency becomes available.
      `suspended_operand_reads` compares output, errors and counters with Go
      for 88 cases, including cycles with one to seven fields.
- [x] Remove field resets and the pool of child arcs. Keep the original
      scheduler for late constraints and finish a selected default before
      processing later declarations. `late_default_constraints` and
      `shared_operand_errors` compare 80 cases with Go, including error
      paths, loop bindings, shared values and automatic field creation.
- [x] Complete inline literals shallowly. Publish pending task errors when a selector completes a nested field.
- [x] Complete inline conjunctions during comparisons with `_|_`. Keep loop sources shallow unless a comparison requires all fields.
- [x] Resolve mutual selectors within active alternatives. Check shared
      paths, missing fields and both declaration orders against Go.
      All 315 comparisons matched the exit status and both output streams.
- [x] Count resolver redirects on the active parent chain. Test replay,
      duplicate references, sibling and nested scopes in 17 cases.
- [x] Schedule fields before iteration. Preserve resolver IDs across disjunctions and reclaim inline values. See the [counter checks](PARITY.md#evaluation-statistics-cue_stats_file).
- [x] Use shared quoting functions and Unicode tables.
- [x] Keep `time.Parse` in UTC. Use the local zone for `time.FormatString` when the offset matches.
- [x] Use Go’s sort order for trim sets of all sizes.
- [x] Resolve the schema approximations and imported file metadata in trim.
- [x] Only the test executable reads the test statistics files.
- [ ] Remove the opt-level-2 dev profile once the slow cases are fixed in phase 2.

### Standalone export checks

The package corpus keeps each module, its imports and its command arguments.
The separate fuzz comparison exports each distinct CUE source file on its own
as `in.cue`. It checks the exit code, standard output and standard error.
A timeout or a crash fails the check. No input has a size exclusion.

The first full comparison after the loader fix matched 2,349 of 2,363
inputs. The full comparison at `fcc592ea` matched 2,357 of 2,363. All eight
output differences below now match Go CUE v0.18.0. Six inputs timed out at that revision.

- [x] Preserve the type of a pending field when a loop first reads a
      comprehension (issue 4595). Allow incomplete lookups in embedded
      definitions that have no struct marker yet (issue 4422).
- [x] Start queued tasks on a let lookup (`cue/eval/let`). Deliver late
      declarations to mutual selectors (`cue/eval/v0.7`).
- [x] Preserve source positions and closedness across disjunctions
      (`cue/definitions/explicitopen`). Keep child errors in
      `cue/definitions/root8` and `cue/eval/embed`. Distinguish interpolated
      labels from parenthesized labels in `cuenv/repo` (schema/images.cue).
- [x] Issue 4540 inline union medium matches Go. Rust also exports the large
      input. The output matches all 15 expected tasks and the Go result for
      the equivalent named definition. The original large input times out in Go.
- [x] Check all three original issue 4603 inputs in Rust with bounded work.
      Go times out on these inputs. Keep the four Go timeouts visible as
      failures in the strict comparison.
- [x] Issue 4531 large matched Go in a separate debug run after moving
      validation data out of ordinary vertices. It exported 2,257,823 bytes
      in 9.63 seconds. The sampled peak was 2,593 MiB. The previous full
      comparison matched 2,358 of 2,363 inputs, including one Rust timeout
      on this case among the five differences.

The full comparison at `179d608a` matched 2,359 of 2,363 inputs. Rust finished
all inputs. Go exceeded the 10-second limit on the three issue 4603 inputs
and the large inline union in issue 4540. All other exit codes, output
bytes and diagnostics matched.

At `2bed4162`, 2,357 of 2,363 inputs matched. Go also exceeded the limit
on issue 4540 medium. Rust exceeded it on issue 4531 large. After the
allocation and ASCII changes, separate runs of both inputs matched the
Go output and finished within 10 seconds. See `docs/PERFORMANCE.md`.
The strict runs at `3d1ee0c6`, `bff2538f` and `9e435269` matched 2,359 of 2,363.
Rust completed every input in all three runs.
The same four Go timeouts from the run at `179d608a` remain failures.

At `8199d847`, 2,357 of 2,363 inputs matched within 10 seconds. Go exceeded
the limit on the same four inputs and issue 4540 medium. Rust exceeded it
on issue 4531 large. All six count as failures. There were no other
differences. Separate runs with a 25-second limit matched exit status,
standard output and standard error for both additional timeouts. Issue
4531 large produced 2,257,823 bytes (Rust 13.65 s, Go 3.71 s). Issue 4540
medium produced 12,895 bytes (Rust 0.02 s, Go 11.12 s).

At `93b07451`, `d547090c` and `4fd12779`, Rust completed all 2,363 inputs
within the ten-second limit per input. Exit status, stdout and stderr
matched for 2,359 inputs.
Go timed out on `4603`, `4603-helm`, `4603-list` and
`4540-inline-union.large`. The four timeouts still count as failures.

At `fefab800`, 2,358 of 2,363 inputs matched within ten seconds. Go timed
out on the same four inputs. Rust timed out on `4531.large`. All five count
as failures. With a separate 25-second limit, both programs returned the
same exit status, 2,257,823 output bytes and no errors for `4531.large`
(Rust 11.70 s, Go 3.22 s).

At `f625a4b7`, `e8060a65`, `3d0e724f` and `d6e6f2fe`, Rust completed
all 2,363 inputs within ten seconds each.
Exit status and both output streams matched for 2,359 inputs. The same
four Go timeouts as at `4fd12779` still count as failures.

At `bb76e478`, 2,358 of 2,363 inputs matched within ten seconds. Go
timed out on the same four inputs. Rust timed out on `4531.large`. All
five count as failures. A separate run of `4531.large` produced identical
exit status, 2,257,823 output bytes and no errors. Rust took 9.04 seconds
and Go took 2.61 seconds.

At `bdf2c841`, 2,359 of 2,363 inputs matched within ten seconds. Rust
finished every input, including `4531.large`. Go timed out on the three
issue 4603 inputs and the large inline union in issue 4540. All four
count as failures.

At `7560fb25`, the same four inputs timed out in Go. Rust finished
all 2,363 inputs. The other 2,359 matched status and both output streams.

At `79cf0f39`, 3,095 of 3,156 inputs matched in the expanded run.
[Section F1](PARITY-GAPS.md#f1-fuzz-failures-at-79cf0f39) lists the
55 diagnostic differences and six resource limits.

### Remaining work

- [x] Preserve scalar callback source positions through freeze and thaw.
      Release imported callbacks on `fresh()` and keep failed imports
      through aliases free of false parent links.
- [x] Keep resolved types for Go range variables and tuple results. Check
      map lookups used as callees and layout of generic results.

- [x] Preserve the package and generic arguments of each result in Go tuple
      assignments. Check layout of map lookups, assertions and receives.
- [x] Provide independent package arenas with `Context::build_frozen`.
      Verify source release after the last snapshot owner drops and check
      that repeated builds leave the host arena unchanged. Ordinary
      `Context::build` values still belong to their original context.

- [x] Resolve names from multiple Go dot imports in expressions, type
      checks, constant arithmetic and layout calculations.
- [x] Make the types for custom file systems, tag variables, decoded data,
      linked syntax trees and registry settings available through `cuecue`.
      Test host integrations with and without optional features.

- [x] Keep source locations when a host callback freezes an argument.
      Check both inputs to a conflict after another context imports the value.
- [x] Stop batch imports on cancellation, vertex limits or arena limits.
      Preserve old handles and report a single error for the failed batch.
      Protect recursive equality and subsumption checks on deep inputs.
- [x] Respect zero parse cache capacity and refresh imported package metadata
      after module, excluded file or directory changes.
- [x] Check single and multiple return values as Go call arguments and
      retain argument count errors when individual operands are invalid.

- [x] Check list addition, range operations, and diagnostic formatting for
      `and` and `or`. Keep source positions and the original operands.
- [x] Check imported operands, private members, named return values and
      individual argument errors in Go declarations.
- [x] Share YAML encoding for the CLI and builtins. Preserve tags, scalar
      styles and literal spelling. Report non-finite numbers at their source.
- [x] Match 688 preview YAML decoder inputs and 1,041 preview YAML exports.
      Compare status, stdout and stderr with Go CUE in the full test suite.
      Check merge precedence, tags, selected disjunctions, decoded numbers,
      Unicode columns and error positions in YAML and JSON Lines streams.

- [x] Reuse completed leaves inside static lists and structs, including
      fields split between struct declarations. Rebuild the containers to
      retain current environments and positions.
- [x] Recompute dynamic keys and invalidate readers of the old and new
      labels. Preserve dependencies through let chains, including self aliases.
      Reuse scalar and bound results within constrained fields. Run the
      remaining checks with current positions and limits.
- [x] Invalidate active field recordings, pending results and lazy import
      caches when size limits change. Check that restoring the same limits
      after an intervening change cannot revive outdated results.
- [x] Compare edits and restored inputs with fresh builds, including all
      prior results, diagnostics, expression selections and validation.
      Test multi-file key swaps, collisions, changed limits and YAML spelling.
- [x] Rebuild root comprehensions and patterns. Invalidate contributions
      from both generations, including inactive field reservations and
      package reads with no matching fields. Reuse independent fields.
- [ ] Phase 2: speed against Go's benchmarks (`docs/PERFORMANCE.md`, `cuecue-bench`).
- [ ] Merge PR #1 into `main` (the user's call).

## How to work on it

- **Oracle:** `cue` v0.18.0 on `PATH`. Read Go's source for semantics:
  `git clone --depth 1 --branch v0.18.0 https://github.com/cue-lang/cue`.
- **Fixtures:** run `scripts/fetch-cuenv-fixtures.sh` once for the cuenv cases.
- **Full check before every push** (from a clean `git archive` copy of HEAD,
  with the cuenv fixtures copied in):
  `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`,
  `cargo nextest list` (must list the `script` test once), then
  `cargo nextest run --workspace --all-features --profile ci --no-fail-fast`.
  Write nextest output to a file, not through `sort`, so a stuck test is visible.
- **Baselines:** `tests/conformance/baseline.txt`,
  `crates/cuecue-cli/tests/{script,export}-baseline.txt`. A newly passing id is
  added; a missing id fails the ratchet.
- **Parallel agents:** one branch per agent (`worktree-agent-<id>`); each merges
  the PR branch first, runs one full check, then hands over `branch@hash`. Only
  the coordinator merges into the PR branch.
- **Machine:** keep the Mac awake and on power for long runs. Sleep freezes test
  processes while timeouts keep counting, which looks like a hang.
