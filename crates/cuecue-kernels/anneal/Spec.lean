/-
Specification of `crates/cuecue-kernels/src/kernels.rs`.

Each kernel is pinned to a reference model written from the CUE spec (sections
"Values", "Default values" and "Field constraints"), not from the Rust body, and
each model carries the algebraic laws the evaluator relies on. `Spec.specs`
bundles both: proving it shows that the shipped Rust functions compute the
models, without faults or divergence, and that the models obey the laws.
-/
module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

open Trusted.MirAst Trusted.MirSemantics

/-! ## Calling a captured function -/

/-- Calling body `defId` of `p` with `args` always returns `ret`: every
execution is fault-free and ends by returning `ret`, none diverges, and one
does return. -/
def Returns (p : Program) (defId : DefId) (args : List Val) (ret : Val) : Prop :=
  SatisfiesPost (entryProgForBody p defId) { args := args }
      (fun out => out = .returned ⟨ret, ⟨[]⟩⟩) ∧
    ¬ Diverges (entryProgForBody p defId) { args := args } ∧
    Behavior (entryProgForBody p defId) { args := args } (.returned ⟨ret, ⟨[]⟩⟩)

/-- `p` contains the Rust function `name` (a top-level item of the kernels
crate), and `P` holds of its index and body. -/
def Fn (p : Program) (identity : String) (P : DefId → Body → Prop) : Prop :=
  ∃ defId body,
    Trusted.MirSemantics.getElem? p.bodies defId = some body ∧
    body.identity = identity ∧
    P defId body

/-! ## Kinds

A kind is a set of basic CUE types encoded as a `u16` bitmask, here the natural
number `k < 2^16` whose binary digits are the members. The lattice order is set
inclusion: meet is intersection (`Nat.land`), join is union (`Nat.lor`), and
`a ⊑ b` means that `a` is its own meet with `b`. -/

def kindVal (k : Nat) : Val := .scalar ⟨.i16, false, BitVec.ofNat 128 k⟩

def IsKind (k : Nat) : Prop := Nat.blt k 65536 = true

/-- `_|_`, the empty set. -/
def bottom : Nat := 0
/-- `_`, all nine basic kinds (`TOP_KIND`). -/
def top : Nat := 511

def meet (a b : Nat) : Nat := Nat.land a b
def join (a b : Nat) : Nat := Nat.lor a b
def KindLeq (a b : Nat) : Prop := meet a b = a

/-- The kind lattice laws. -/
def KindLattice : Prop :=
  (∀ a b, meet a b = meet b a) ∧
  (∀ a b, join a b = join b a) ∧
  (∀ a b c, meet a (meet b c) = meet (meet a b) c) ∧
  (∀ a b c, join a (join b c) = join (join a b) c) ∧
  (∀ a, meet a a = a) ∧
  (∀ a, join a a = a) ∧
  (∀ a b, meet a (join a b) = a) ∧
  (∀ a b, join a (meet a b) = a) ∧
  (∀ a, meet bottom a = bottom ∧ join bottom a = a) ∧
  (∀ a, KindLeq a top → meet top a = a ∧ join top a = top) ∧
  -- `⊑` is a partial order, agrees with join, and meet is the greatest lower bound.
  (∀ a, KindLeq a a) ∧
  (∀ a b, KindLeq a b → KindLeq b a → a = b) ∧
  (∀ a b c, KindLeq a b → KindLeq b c → KindLeq a c) ∧
  (∀ a b, KindLeq a b ↔ join a b = b) ∧
  (∀ a b c, KindLeq c (meet a b) ↔ KindLeq c a ∧ KindLeq c b)

/-- `kind_meet`, `kind_join` and `kind_leq` compute `meet`, `join` and `⊑` on
every pair of `u16` arguments. -/
def KindFns (p : Program) : Prop :=
  Fn p "rust-path-v1::kind_meet" (fun defId _ => ∀ a b, IsKind a → IsKind b →
    Returns p defId [kindVal a, kindVal b] (kindVal (meet a b))) ∧
  Fn p "rust-path-v1::kind_join" (fun defId _ => ∀ a b, IsKind a → IsKind b →
    Returns p defId [kindVal a, kindVal b] (kindVal (join a b))) ∧
  Fn p "rust-path-v1::kind_leq" (fun defId _ => ∀ a b, IsKind a → IsKind b →
    Returns p defId [kindVal a, kindVal b] (.bool (Nat.beq (meet a b) a)))

/-! ## Default marking (spec "Default values")

A disjunct either carries no default information (`maybe`, from an unmarked
disjunction: `⟨v⟩`), or its disjunction has defaults and the disjunct is in the
default set (`is`) or not (`not`). Variant order follows the Rust enum. -/

inductive Mode where
  | maybe
  | is
  | not

def Mode.index : Mode → Nat
  | .maybe => 0
  | .is => 1
  | .not => 2

def modeVal (ety : EnumTy) (m : Mode) : Val := .enumVal ety m.index

def Mode.hasDefault : Mode → Bool
  | .maybe => false
  | _ => true

/-- Whether the disjunct is in its default set, where `⟨v⟩` counts as its own
default (rule U1: `⟨v1, d1⟩ & ⟨v2⟩ => ⟨v1&v2, d1&v2⟩`). -/
def Mode.inDefaults : Mode → Bool
  | .not => false
  | _ => true

/-- Rules M0 and M1: a term of an unmarked disjunction carries no default; a
term of a marked disjunction is a default exactly when it is marked. -/
def termMode (disjunctionMarked termMarked : Bool) : Mode :=
  match disjunctionMarked, termMarked with
  | false, _ => .maybe
  | true, true => .is
  | true, false => .not

/-- Rules U0 to U2 on one disjunct of a cross product: the result has a default
when either side has one, and is in the default set when both sides are. -/
def unifyMode (a b : Mode) : Mode :=
  match a.hasDefault || b.hasDefault, a.inDefaults && b.inDefaults with
  | false, _ => .maybe
  | true, true => .is
  | true, false => .not

/-- Rule M3: an unmarked term strips the defaults of the side it came from. -/
def strip (drop : Bool) (m : Mode) : Mode :=
  match drop with
  | true => .maybe
  | false => m

/-- The default-mode laws. -/
def ModeLaws : Prop :=
  (∀ a b, unifyMode a b = unifyMode b a) ∧
  (∀ a b c, unifyMode a (unifyMode b c) = unifyMode (unifyMode a b) c) ∧
  (∀ a, unifyMode a a = a) ∧
  (∀ a, unifyMode .maybe a = a) ∧
  (∀ a, unifyMode .not a = .not) ∧
  (∀ a b, unifyMode a b = a ∨ unifyMode a b = b)

def ModeFns (p : Program) : Prop :=
  Fn p "rust-path-v1::default_mode" (fun defId body => ∃ ety,
    Trusted.MirSemantics.getElem? body.locals 0 = some (.enum ety) ∧
    ∀ dm tm, Returns p defId [.bool dm, .bool tm] (modeVal ety (termMode dm tm))) ∧
  Fn p "rust-path-v1::default_unify" (fun defId body => ∃ ety,
    Trusted.MirSemantics.getElem? body.locals 0 = some (.enum ety) ∧
    ∀ a b, Returns p defId [modeVal ety a, modeVal ety b] (modeVal ety (unifyMode a b))) ∧
  Fn p "rust-path-v1::default_unify_dropping" (fun defId body => ∃ ety,
    Trusted.MirSemantics.getElem? body.locals 0 = some (.enum ety) ∧
    ∀ a b da db,
      Returns p defId [modeVal ety a, modeVal ety b, .bool da, .bool db]
        (modeVal ety (unifyMode (strip da a) (strip db b))))

/-! ## Field markers (spec "Field constraints")

`{a: x} ⊑ {a!: x} ⊑ {a?: x}` for every `x`. Unifying two declarations of a
field keeps the greatest lower bound of their markers. -/

inductive Marker where
  | regular
  | required
  | optional

def Marker.index : Marker → Nat
  | .regular => 0
  | .required => 1
  | .optional => 2

def markerVal (ety : EnumTy) (m : Marker) : Val := .enumVal ety m.index

/-- The subsumption chain of the spec, as a relation. -/
def MarkerLeq : Marker → Marker → Prop
  | .regular, _ => True
  | .required, .regular => False
  | .required, _ => True
  | .optional, .optional => True
  | .optional, _ => False

/-- `m` is the greatest lower bound of `a` and `b`. -/
def IsGlb (m a b : Marker) : Prop :=
  MarkerLeq m a ∧ MarkerLeq m b ∧ ∀ c, MarkerLeq c a → MarkerLeq c b → MarkerLeq c m

def MarkerFns (p : Program) : Prop :=
  Fn p "rust-path-v1::field_unify" (fun defId body => ∃ ety,
    Trusted.MirSemantics.getElem? body.locals 0 = some (.enum ety) ∧
    ∀ a b, ∃ m, IsGlb m a b ∧ Returns p defId [markerVal ety a, markerVal ety b] (markerVal ety m)) ∧
  Fn p "rust-path-v1::field_leq" (fun defId body => ∃ ety,
    Trusted.MirSemantics.getElem? body.locals 1 = some (.enum ety) ∧
    ∀ a b, ∃ r : Bool, (r = true ↔ MarkerLeq a b) ∧
      Returns p defId [markerVal ety a, markerVal ety b] (.bool r))

def specs : Specs :=
  { safety := fun _ _ => True
    property := fun p =>
      KindFns p ∧ KindLattice ∧ ModeFns p ∧ ModeLaws ∧ MarkerFns p }

end Spec

end
