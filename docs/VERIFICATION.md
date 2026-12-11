# Verification of `cuecue-kernels`

`crates/cuecue-kernels/src/kernels.rs` holds the scalar core of CUE's value lattice. It is
checked with [anneal](https://github.com/google/anneal) (`cargo-anneal 0.2.0-alpha.17`), which
captures the file's MIR and asks Lean 4 to prove a specification about it. The evaluator calls
these same functions through thin wrappers (`kind.rs`, `default_mode.rs`, `field_marker.rs`), so
the verified code is the shipped code.

Files: `crates/cuecue-kernels/anneal/request.json` (what to capture), `Spec.lean` (the claim),
`Proof.lean` (its proof). CI: `.github/workflows/anneal.yml`.

## What is proven

`Proof.verify : Expected.claim`, where the claim is anneal's `UnitTheorem` for the eight kernel
functions under `Spec.specs`. In words:

**For every function** (`kind_meet`, `kind_join`, `kind_leq`, `default_mode`, `default_unify`,
`default_unify_dropping`, `field_unify`, `field_leq`): its MIR passes anneal's static admission
and, for every well-typed argument list, no execution reaches undefined behaviour or an
unsupported construct.

**Functional correctness** (each against a model written from the CUE spec, not from the Rust
body; every call returns exactly this value, never diverges, and does return):

| Function | Returns, for all valid arguments |
|---|---|
| `kind_meet(a, b)` | the set intersection of the bitmasks (`Nat.land a b`) |
| `kind_join(a, b)` | the set union (`Nat.lor a b`) |
| `kind_leq(a, b)` | whether `meet a b = a` |
| `default_mode(dm, tm)` | rules M0/M1: `Maybe` if the disjunction is unmarked, else `Is` iff the term is marked |
| `default_unify(a, b)` | rules U0–U2: no default iff neither side has one; else `Is` iff both sides are in their default sets (`⟨v⟩` counts as its own default) |
| `default_unify_dropping(a, b, da, db)` | `default_unify` after rule M3 strips the dropped sides to `Maybe` |
| `field_unify(a, b)` | the greatest lower bound of `a` and `b` in `regular ⊑ required ⊑ optional` |
| `field_leq(a, b)` | whether `a ⊑ b` in that chain |

**Laws on the models** (part of the same claim):

- Kinds: meet and join are commutative, associative and idempotent; absorption both ways;
  bottom (`0`) annihilates meet and is the identity of join; top (`511`) is the identity of meet
  and absorbs join for every kind below it; `⊑` is reflexive, antisymmetric and transitive;
  `a ⊑ b ⇔ join a b = b`; meet is the greatest lower bound (`c ⊑ meet a b ⇔ c ⊑ a ∧ c ⊑ b`).
- Default modes: unification is commutative, associative and idempotent, `Maybe` is its identity,
  `Not` absorbs, and the result is always one of the two inputs (as Go's `combineDefault`, a max).
- Field markers: follow from `field_unify` being the greatest lower bound.

The kind constants (`TOP_KIND` etc.) are not functions and are covered by unit tests only, as
are the wrappers. `crates/cuecue-kernels/tests/laws.rs` re-checks every law above exhaustively in
Rust (all `u16` for single-variable laws, all valid kinds for pairs).

## What is assumed

- **anneal is alpha.** The trusted base is anneal's MIR capture (rustc nightly with
  `-Zmir-preserve-ub`, `-Zmir-opt-level=0`), its Lean model of MIR (`Trusted.MirSemantics`,
  "experimental pointer-free MIR semantics"), Lean's kernel, and the receipt checker. The receipt
  lists three baseline Stage-0 TCB assumptions.
- **Profile v1**, the strongest profile: pointer-free scalars only. Enum results are produced by
  moving arguments or reading `const`s, because writing `DefaultMode::Is` in a body is an MIR
  aggregate that anneal admits only in Profile v2. Keep it that way when editing `kernels.rs`.
- **Scope is `selected_unit`**: the eight functions above. The derived trait impls on the enums
  (`Clone`, `PartialEq`, `Hash`, `Debug`, ...) are in the crate census but not verified; the
  receipt reports them as unverified required items. Everything outside `kernels.rs` is unverified.
- **Target**: `x86_64-unknown-linux-gnu`, default `cfg`, overflow checks off (the kernels do no
  arithmetic, only bitwise operations, comparisons and branches).
- `rustc` compiles the shipped crate separately from anneal's capture; we trust that both compile
  `kernels.rs` to the same MIR semantics.

## How to run

CI runs on every change to the crate: install `cargo-anneal@0.2.0-alpha.17`,
`cargo anneal setup --clear-old`, then

```sh
cargo anneal verify --request crates/cuecue-kernels/anneal/request.json --receipt-out receipt.json
cargo anneal inspect receipt.json --allow-anneal-unstable=mir_ast,mir_semantics,refinement
```

and uploads `receipt.json`. Pass: exit 0, status `selected_unit_verified`, empty `taint_reasons`.

Locally anneal needs x86-64 Linux. On an Apple Silicon Mac, Docker/OrbStack amd64 containers do
**not** work: they run under Rosetta, and capture refuses the Rosetta mapping in the compiler
process. A full-emulation x86-64 VM works (slowly, about 2–4 minutes per run):

```sh
limactl create --name=anneal --arch=x86_64 --vm-type=qemu --cpus=6 --memory=8 template://ubuntu-24.04
limactl start anneal
# inside the VM: install rustup, then cargo-anneal as in CI, then:
cp -r crates/cuecue-kernels/{src,anneal} ~/k/   # copy: Lima's 9p mount of $HOME can serve stale files
cargo anneal verify --request ~/k/anneal/request.json --artifacts ~/art --receipt-out ~/receipt.json
```

`--artifacts` keeps `capture/Captured.lean` (the captured MIR) and `generated/Expected.lean`
for proof work. `--allow-sorry-in-proof` helps while iterating but taints the receipt.

## Status

**Machine-checked in CI, untainted.** The first CI run (GitHub Actions run 48699650936, commit `2d5b001`,
`cargo-anneal 0.2.0-alpha.17`, ubuntu-24.04 x86-64) produced Receipt v3 with status
`selected_unit_verified`:

- taint: untainted; containment: sandboxed (`linux_bwrap`)
- scope: `selected_unit`, 8 roots, 8 selected bodies
- replay: multi-kernel (5273 declarations, also passed the independent `con-ron` kernel)
- axioms: `[Quot.sound, propext]`, so no `sorry` and no extra axioms
- qualified assurance: `correspondence=inapplicable` (the MIR-semantics correspondence to the
  reference models is anneal's own repository-level claim, not checked per crate), and the alpha
  `capture_alpha`/`mir_ast`/`mir_semantics` features are explicitly allowed in `cargo anneal inspect`

So every theorem below, including the kind-lattice section, is kernel-checked against the MIR of the
shipped `kernels.rs`. The usual alpha caveats in "Assumptions" still apply.

History: before CI, verification ran locally, in an x86-64 Lima VM (`cargo-anneal 0.2.0-alpha.17`, Lean sandbox Tier 2
`linux_landlock_seccomp`):

- Capture of `kernels.rs` succeeds in **Profile v1** with all eight roots, and `Spec.lean`
  elaborates against it.
- A run with `--allow-sorry-in-proof` and only the kind section left as `sorry` passed. That run
  was therefore tainted, but it elaborated and kernel-replayed `Proof.verify` for everything else:
  body verification of `default_mode`, `default_unify`, `default_unify_dropping`, `field_unify`
  and `field_leq`, their functional specs (by exhaustive kernel evaluation of the whole-program
  semantics, including the call in `default_unify_dropping`), and the default-mode and
  field-marker laws.
- The kind section (bitwise lattice laws, the symbolic-execution proofs of `kind_meet`,
  `kind_join` and `kind_leq`, and `AutoProve` UB-freedom for those three bodies) was written and
  reviewed against the bundled `Anneal.*` lemma statements, but local verification stopped
  before it was checked. If CI fails, the likely spots are the guessed symbolic results in
  `meet_run`/`join_run`/`leq_run` and the `show`/`rw` steps in `and_eval`, `or_eval` and the
  `kind_leq` case of `kind_fns`. Rerun with `--artifacts` and read `capture/Captured.lean`.
