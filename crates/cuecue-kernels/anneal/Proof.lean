module
prelude
public import Expected
import Anneal.MirWp
import Anneal.MirWp.Execution
import Anneal.MirWp.Reflection
import Anneal.MirWp.Scalars
import Anneal.MirSymExec
import Anneal.AiPcc.MirPcc
import Anneal.AiPcc.MirBridge
import Anneal.InitLemmas
import Init.Data.Nat.Bitwise.Lemmas

namespace Proof

open Trusted.MirAst Trusted.MirSemantics Anneal.MirWp Anneal.MirSymExec

/-! ## Generic glue -/

theorem returns_of_exec {p : Program} {defId : DefId} {args : List Val} {ret : Val}
    (fuel : Nat)
    (h : execProg (entryProgForBody p defId) fuel { args := args }
      (fun out => out = .returned ⟨ret, ⟨[]⟩⟩)) :
    Spec.Returns p defId args ret := by
  have ⟨post, term, out, beh, hEq⟩ :=
    wellFormed_and_spec_of_wp _ _ fuel _ (wpProg_of_execProg h)
  subst hEq
  exact ⟨post, term, beh⟩

theorem enum3 {e : EnumTy} (hLen : e.discriminants.length = 3) {v : Val}
    (h : checkVal v (.enum e) = true) :
    v = .enumVal e 0 ∨ v = .enumVal e 1 ∨ v = .enumVal e 2 := by
  have ⟨_, ⟨i, hi⟩, hv⟩ := checkVal_enum_iff.mp h
  subst hv
  rw [hLen] at hi
  match i, hi with
  | 0, _ => exact .inl rfl
  | 1, _ => exact .inr (.inl rfl)
  | 2, _ => exact .inr (.inr rfl)
  | n + 3, hi =>
    exact False.elim (Nat.not_lt_zero n
      (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ (Nat.lt_of_succ_lt_succ hi))))

theorem bool2 {v : Val} (h : checkVal v .bool = true) :
    v = .bool false ∨ v = .bool true := by
  have ⟨b, hv⟩ := checkVal_bool_iff.mp h
  subst hv
  cases b
  · exact .inl rfl
  · exact .inr rfl

/-! ## Enum types of the captured crate -/

abbrev modeE : EnumTy :=
  match Captured.ty_0 with
  | .enum e => e
  | _ => ⟨0, .isize, true, .zeroSized, []⟩

abbrev markerE : EnumTy :=
  match Captured.ty_1 with
  | .enum e => e
  | _ => ⟨0, .isize, true, .zeroSized, []⟩

/-! ## Default modes -/

theorem default_mode_returns (dm tm : Bool) :
    Spec.Returns Captured.program 3 [.bool dm, .bool tm]
      (Spec.modeVal modeE (Spec.termMode dm tm)) := by
  cases dm <;> cases tm <;> exact returns_of_exec 64 rfl

theorem default_unify_returns (a b : Spec.Mode) :
    Spec.Returns Captured.program 4 [Spec.modeVal modeE a, Spec.modeVal modeE b]
      (Spec.modeVal modeE (Spec.unifyMode a b)) := by
  cases a <;> cases b <;> exact returns_of_exec 64 rfl

theorem default_unify_dropping_returns (a b : Spec.Mode) (da db : Bool) :
    Spec.Returns Captured.program 5
      [Spec.modeVal modeE a, Spec.modeVal modeE b, .bool da, .bool db]
      (Spec.modeVal modeE (Spec.unifyMode (Spec.strip da a) (Spec.strip db b))) := by
  cases a <;> cases b <;> cases da <;> cases db <;> exact returns_of_exec 128 rfl

/-! ## Field markers -/

def markerUnify : Spec.Marker → Spec.Marker → Spec.Marker
  | .regular, _ => .regular
  | .required, .regular => .regular
  | .required, _ => .required
  | .optional, b => b

theorem markerUnify_glb (a b : Spec.Marker) : Spec.IsGlb (markerUnify a b) a b := by
  cases a <;> cases b <;>
    exact ⟨trivial, trivial, fun c _ _ => by cases c <;> assumption⟩

theorem field_unify_returns (a b : Spec.Marker) :
    Spec.Returns Captured.program 6 [Spec.markerVal markerE a, Spec.markerVal markerE b]
      (Spec.markerVal markerE (markerUnify a b)) := by
  cases a <;> cases b <;> exact returns_of_exec 64 rfl

def markerLeqB : Spec.Marker → Spec.Marker → Bool
  | .regular, _ => true
  | .required, .regular => false
  | .required, _ => true
  | .optional, .optional => true
  | .optional, _ => false

theorem markerLeqB_iff (a b : Spec.Marker) : markerLeqB a b = true ↔ Spec.MarkerLeq a b := by
  cases a <;> cases b <;> constructor <;> intro h <;> first | trivial | rfl | cases h

theorem field_leq_returns (a b : Spec.Marker) :
    Spec.Returns Captured.program 7 [Spec.markerVal markerE a, Spec.markerVal markerE b]
      (.bool (markerLeqB a b)) := by
  cases a <;> cases b <;> exact returns_of_exec 64 rfl


/-! ## Kinds: lattice laws on the model -/

theorem tl (a b i : Nat) : (Nat.land a b).testBit i = (a.testBit i && b.testBit i) :=
  Nat.testBit_and a b i

theorem tor (a b i : Nat) : (Nat.lor a b).testBit i = (a.testBit i || b.testBit i) :=
  Nat.testBit_or a b i

theorem bit_eq {a b : Nat} (h : a = b) (i : Nat) : a.testBit i = b.testBit i := by
  rw [h]

theorem kind_lattice : Spec.KindLattice := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro a b; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.land a b).testBit i = (Nat.land b a).testBit i
    rw [tl, tl]; cases a.testBit i <;> cases b.testBit i <;> rfl
  · intro a b; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.lor a b).testBit i = (Nat.lor b a).testBit i
    rw [tor, tor]; cases a.testBit i <;> cases b.testBit i <;> rfl
  · intro a b c; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.land a (Nat.land b c)).testBit i = (Nat.land (Nat.land a b) c).testBit i
    rw [tl, tl, tl, tl]
    cases a.testBit i <;> cases b.testBit i <;> cases c.testBit i <;> rfl
  · intro a b c; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.lor a (Nat.lor b c)).testBit i = (Nat.lor (Nat.lor a b) c).testBit i
    rw [tor, tor, tor, tor]
    cases a.testBit i <;> cases b.testBit i <;> cases c.testBit i <;> rfl
  · intro a; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.land a a).testBit i = a.testBit i
    rw [tl]; cases a.testBit i <;> rfl
  · intro a; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.lor a a).testBit i = a.testBit i
    rw [tor]; cases a.testBit i <;> rfl
  · intro a b; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.land a (Nat.lor a b)).testBit i = a.testBit i
    rw [tl, tor]; cases a.testBit i <;> cases b.testBit i <;> rfl
  · intro a b; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.lor a (Nat.land a b)).testBit i = a.testBit i
    rw [tor, tl]; cases a.testBit i <;> cases b.testBit i <;> rfl
  · intro a
    refine ⟨?_, ?_⟩
    · apply Nat.eq_of_testBit_eq; intro i
      show (Nat.land 0 a).testBit i = (0 : Nat).testBit i
      rw [tl, Nat.zero_testBit]; rfl
    · apply Nat.eq_of_testBit_eq; intro i
      show (Nat.lor 0 a).testBit i = a.testBit i
      rw [tor, Nat.zero_testBit]; rfl
  · intro a h
    have hb := bit_eq h
    refine ⟨?_, ?_⟩
    · apply Nat.eq_of_testBit_eq; intro i
      have hi := hb i
      show (Nat.land 511 a).testBit i = a.testBit i
      change (Nat.land a 511).testBit i = a.testBit i at hi
      rw [tl] at hi
      rw [tl]
      revert hi; cases a.testBit i <;> cases (511 : Nat).testBit i <;> decide
    · apply Nat.eq_of_testBit_eq; intro i
      have hi := hb i
      show (Nat.lor 511 a).testBit i = (511 : Nat).testBit i
      change (Nat.land a 511).testBit i = a.testBit i at hi
      rw [tl] at hi; rw [tor]
      revert hi; cases a.testBit i <;> cases (511 : Nat).testBit i <;> decide
  · intro a; apply Nat.eq_of_testBit_eq; intro i
    show (Nat.land a a).testBit i = a.testBit i
    rw [tl]; cases a.testBit i <;> rfl
  · intro a b hab hba; apply Nat.eq_of_testBit_eq; intro i
    have h₁ := bit_eq hab i
    have h₂ := bit_eq hba i
    change (Nat.land a b).testBit i = a.testBit i at h₁
    change (Nat.land b a).testBit i = b.testBit i at h₂
    rw [tl] at h₁
    rw [tl] at h₂
    revert h₁ h₂; cases a.testBit i <;> cases b.testBit i <;> decide
  · intro a b c hab hbc; apply Nat.eq_of_testBit_eq; intro i
    have h₁ := bit_eq hab i
    have h₂ := bit_eq hbc i
    change (Nat.land a b).testBit i = a.testBit i at h₁
    change (Nat.land b c).testBit i = b.testBit i at h₂
    show (Nat.land a c).testBit i = a.testBit i
    rw [tl] at h₁
    rw [tl] at h₂
    rw [tl]
    revert h₁ h₂; cases a.testBit i <;> cases b.testBit i <;> cases c.testBit i <;> decide
  · intro a b
    refine ⟨fun h => ?_, fun h => ?_⟩
    · apply Nat.eq_of_testBit_eq; intro i
      have h₁ := bit_eq h i
      change (Nat.land a b).testBit i = a.testBit i at h₁
      show (Nat.lor a b).testBit i = b.testBit i
      rw [tl] at h₁; rw [tor]
      revert h₁; cases a.testBit i <;> cases b.testBit i <;> decide
    · apply Nat.eq_of_testBit_eq; intro i
      have h₁ := bit_eq h i
      change (Nat.lor a b).testBit i = b.testBit i at h₁
      show (Nat.land a b).testBit i = a.testBit i
      rw [tor] at h₁; rw [tl]
      revert h₁; cases a.testBit i <;> cases b.testBit i <;> decide
  · intro a b c
    refine ⟨fun h => ⟨?_, ?_⟩, fun ⟨h₁, h₂⟩ => ?_⟩
    · apply Nat.eq_of_testBit_eq; intro i
      have h₁ := bit_eq h i
      change (Nat.land c (Nat.land a b)).testBit i = c.testBit i at h₁
      show (Nat.land c a).testBit i = c.testBit i
      rw [tl, tl] at h₁; rw [tl]
      revert h₁; cases a.testBit i <;> cases b.testBit i <;> cases c.testBit i <;> decide
    · apply Nat.eq_of_testBit_eq; intro i
      have h₁ := bit_eq h i
      change (Nat.land c (Nat.land a b)).testBit i = c.testBit i at h₁
      show (Nat.land c b).testBit i = c.testBit i
      rw [tl, tl] at h₁; rw [tl]
      revert h₁; cases a.testBit i <;> cases b.testBit i <;> cases c.testBit i <;> decide
    · apply Nat.eq_of_testBit_eq; intro i
      have g₁ := bit_eq h₁ i
      have g₂ := bit_eq h₂ i
      change (Nat.land c a).testBit i = c.testBit i at g₁
      change (Nat.land c b).testBit i = c.testBit i at g₂
      show (Nat.land c (Nat.land a b)).testBit i = c.testBit i
      rw [tl] at g₁
      rw [tl] at g₂
      rw [tl, tl]
      revert g₁ g₂; cases a.testBit i <;> cases b.testBit i <;> cases c.testBit i <;> decide

/-! ## Kinds: the captured bodies compute the model -/

theorem kind_lt {a : Nat} (h : Spec.IsKind a) : a < 65536 := Nat.le_of_ble_eq_true h

theorem ofNat_toNat {a : Nat} (h : a < 65536) : (BitVec.ofNat 128 a).toNat = a :=
  Anneal.InitLemmas.bv_toNat_ofNat_of_lt (Nat.lt_of_lt_of_le h (by decide))

theorem lt16 {a : Nat} (h : a < 65536) :
    (BitVec.ofNat 128 a).toNat < intWidthModulus .i16 := by
  rw [ofNat_toNat h]
  exact Nat.lt_of_lt_of_le h (by decide)

theorem trunc16 {a : Nat} (h : a < 65536) :
    truncateBits .i16 (BitVec.ofNat 128 a) = BitVec.ofNat 128 a := by
  apply Anneal.AiPcc.truncateBits_of_lt
  rw [ofNat_toNat h]
  exact Nat.lt_of_lt_of_le h (by decide)

theorem trunc16c {a : Nat} (h : a < 65536) :
    Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 a) = BitVec.ofNat 128 a := by
  rw [Anneal.MirTotal.truncateBitsComp_eq]
  exact trunc16 h

theorem land_lt {a b : Nat} (hb : b < 65536) : Nat.land a b < 65536 :=
  Nat.and_lt_two_pow a (n := 16) hb

theorem lor_lt {a b : Nat} (ha : a < 65536) (hb : b < 65536) : Nat.lor a b < 65536 :=
  Nat.or_lt_two_pow (n := 16) ha hb

def kenv (a b : Nat) : SymEnv := fun i =>
  match i with
  | 0 => Spec.kindVal a
  | _ => Spec.kindVal b

def kargs : List SymVal := [.scalar (.var 0 .i16 false), .scalar (.var 1 .i16 false)]

theorem kargs_eval {a b : Nat} (ha : a < 65536) (hb : b < 65536) :
    kargs.map (SymVal.eval (kenv a b)) = [Spec.kindVal a, Spec.kindVal b] := by
  show [Val.scalar ⟨.i16, false, Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 a)⟩,
        Val.scalar ⟨.i16, false, Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 b)⟩] = _
  rw [trunc16c ha, trunc16c hb]
  all_goals rfl

theorem kvalid {a b : Nat} (ha : a < 65536) (hb : b < 65536) (body : Body)
    (hTys : (body.locals.drop 1).take body.argumentCount =
      [.int .i16 false, .int .i16 false]) :
    ValidEntryArgs body [Spec.kindVal a, Spec.kindVal b] := by
  unfold ValidEntryArgs
  rw [hTys, checkArgsMatch_cons_iff]
  refine ⟨_, _, rfl, checkVal_int_iff.mpr ⟨_, rfl, trunc16 ha⟩, ?_⟩
  rw [checkArgsMatch_cons_iff]
  exact ⟨_, _, rfl, checkVal_int_iff.mpr ⟨_, rfl, trunc16 hb⟩, rfl⟩

theorem and_eval {a b : Nat} (ha : a < 65536) (hb : b < 65536) :
    SymScalar.eval (kenv a b) (.binOp .bitAnd (.var 0 .i16 false) (.var 1 .i16 false)) =
      ⟨.i16, false, BitVec.ofNat 128 (Nat.land a b)⟩ := by
  show (match Anneal.MirTotal.evalBinOpComp .bitAnd
      (.scalar ⟨.i16, false, Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 a)⟩)
      (.scalar ⟨.i16, false, Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 b)⟩) with
    | .ok (.scalar sv) => sv
    | _ => ⟨.i16, false, BitVec.ofNat 128 0⟩) = _
  rw [trunc16c ha, trunc16c hb, Anneal.MirTotal.evalBinOpComp_eq,
    Anneal.MirWp.evalBinOp_bitAnd_eq .i16 false (BitVec.ofNat 128 a) (BitVec.ofNat 128 b)
      (lt16 ha) (lt16 hb)]
  dsimp only
  rw [ofNat_toNat ha, ofNat_toNat hb, trunc16 (land_lt hb)]

theorem or_eval {a b : Nat} (ha : a < 65536) (hb : b < 65536) :
    SymScalar.eval (kenv a b) (.binOp .bitOr (.var 0 .i16 false) (.var 1 .i16 false)) =
      ⟨.i16, false, BitVec.ofNat 128 (Nat.lor a b)⟩ := by
  show (match Anneal.MirTotal.evalBinOpComp .bitOr
      (.scalar ⟨.i16, false, Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 a)⟩)
      (.scalar ⟨.i16, false, Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 b)⟩) with
    | .ok (.scalar sv) => sv
    | _ => ⟨.i16, false, BitVec.ofNat 128 0⟩) = _
  rw [trunc16c ha, trunc16c hb, Anneal.MirTotal.evalBinOpComp_eq,
    Anneal.MirWp.evalBinOp_bitOr_eq .i16 false (BitVec.ofNat 128 a) (BitVec.ofNat 128 b)
      (lt16 ha) (lt16 hb)]
  dsimp only
  rw [ofNat_toNat ha, ofNat_toNat hb, trunc16 (lor_lt ha hb)]

-- The symbolic results below are what the bodies compute: `a & b`, `a | b`
-- and `(a & b) == a`. Each is checked by kernel evaluation of the executor.
theorem meet_run :
    symRun Captured.body_0 32 (symEntry Captured.body_0 kargs) =
      .ret (.scalar (.binOp .bitAnd (.var 0 .i16 false) (.var 1 .i16 false))) := rfl

theorem join_run :
    symRun Captured.body_1 32 (symEntry Captured.body_1 kargs) =
      .ret (.scalar (.binOp .bitOr (.var 0 .i16 false) (.var 1 .i16 false))) := rfl

theorem leq_run :
    symRun Captured.body_2 32 (symEntry Captured.body_2 kargs) =
      .ret (.bool (.cmp .eq (.binOp .bitAnd (.var 0 .i16 false) (.var 1 .i16 false))
        (.var 0 .i16 false))) := rfl

theorem returns_of_sym {defId : DefId} {body : Body} {a b : Nat} {out : SymVal} {ret : Val}
    (ha : a < 65536) (hb : b < 65536)
    (hBody : Trusted.MirSemantics.getElem? Captured.program.bodies defId = some body)
    (hAdm : BodyStaticAdmitted Captured.program body = true)
    (hTys : (body.locals.drop 1).take body.argumentCount =
      [.int .i16 false, .int .i16 false])
    (hRun : symRun body 32 (symEntry body kargs) = .ret out)
    (hOut : out.eval (kenv a b) = ret)
    (hNoCall : bodyHasAnyCall body = false) :
    Spec.Returns Captured.program defId [Spec.kindVal a, Spec.kindVal b] ret := by
  have hArgs := kargs_eval ha hb
  have hValid : ValidEntryArgs body (kargs.map (SymVal.eval (kenv a b))) := by
    rw [hArgs]
    exact kvalid ha hb body hTys
  have h := symRun_entry_behavior hBody hAdm (kenv a b) hValid hRun hNoCall
  rw [hArgs, hOut] at h
  exact ⟨h.2.2.2.2, h.2.2.2.1, h.2.2.1⟩

theorem int_beq_ofNat (x y : Nat) : (Int.ofNat x == Int.ofNat y) = Nat.beq x y := by
  cases h : Nat.beq x y with
  | true =>
    rw [Nat.eq_of_beq_eq_true h]
    exact Anneal.MirSymExec.int_beq_self_eq_true _
  | false =>
    cases h' : (Int.ofNat x == Int.ofNat y) with
    | false => rfl
    | true =>
      have hxy : x = y := Int.ofNat.inj (Anneal.MirSymExec.int_beq_iff_eq.mp h')
      rw [hxy, Nat.beq_refl] at h
      cases h

theorem kind_fns : Spec.KindFns Captured.program := by
  refine ⟨⟨0, _, rfl, rfl, fun a b ha hb => ?_⟩, ⟨1, _, rfl, rfl, fun a b ha hb => ?_⟩,
    ⟨2, _, rfl, rfl, fun a b ha hb => ?_⟩⟩
  · have ha' := kind_lt ha
    have hb' := kind_lt hb
    refine returns_of_sym ha' hb' rfl rfl rfl meet_run ?_ rfl
    show Val.scalar (SymScalar.eval (kenv a b)
      (.binOp .bitAnd (.var 0 .i16 false) (.var 1 .i16 false))) = _
    rw [and_eval ha' hb']
    all_goals rfl
  · have ha' := kind_lt ha
    have hb' := kind_lt hb
    refine returns_of_sym ha' hb' rfl rfl rfl join_run ?_ rfl
    show Val.scalar (SymScalar.eval (kenv a b)
      (.binOp .bitOr (.var 0 .i16 false) (.var 1 .i16 false))) = _
    rw [or_eval ha' hb']
    all_goals rfl
  · have ha' := kind_lt ha
    have hb' := kind_lt hb
    refine returns_of_sym ha' hb' rfl rfl rfl leq_run ?_ rfl
    show Val.bool (match Anneal.MirTotal.evalBinOpComp .eq
      (.scalar (SymScalar.eval (kenv a b)
        (.binOp .bitAnd (.var 0 .i16 false) (.var 1 .i16 false))))
      (.scalar ⟨.i16, false, Anneal.MirTotal.truncateBitsComp .i16 (BitVec.ofNat 128 a)⟩) with
      | .ok (.bool r) => r
      | _ => false) = _
    rw [and_eval ha' hb', trunc16c ha', Anneal.MirTotal.evalBinOpComp_eq,
      (Anneal.MirWp.evalBinOp_cmp_eq .i16 false
        (BitVec.ofNat 128 (Nat.land a b)) (BitVec.ofNat 128 a)).1]
    dsimp only
    rw [Anneal.MirWp.decodeScalar_unsigned_of_lt (lt16 (land_lt hb')),
      Anneal.MirWp.decodeScalar_unsigned_of_lt (lt16 ha'),
      ofNat_toNat (land_lt hb'), ofNat_toNat ha', int_beq_ofNat]
    all_goals rfl

/-! ## Body verification -/

theorem modeOf {v : Val} (h : checkVal v (.enum modeE) = true) :
    ∃ m, v = Spec.modeVal modeE m := by
  match enum3 rfl h with
  | .inl h => exact ⟨.maybe, h⟩
  | .inr (.inl h) => exact ⟨.is, h⟩
  | .inr (.inr h) => exact ⟨.not, h⟩

theorem markerOf {v : Val} (h : checkVal v (.enum markerE) = true) :
    ∃ m, v = Spec.markerVal markerE m := by
  match enum3 rfl h with
  | .inl h => exact ⟨.regular, h⟩
  | .inr (.inl h) => exact ⟨.required, h⟩
  | .inr (.inr h) => exact ⟨.optional, h⟩

theorem boolOf {v : Val} (h : checkVal v .bool = true) : ∃ b : Bool, v = .bool b :=
  checkVal_bool_iff.mp h

theorem args2 {args : List Val} {t₁ t₂ : MirTy}
    (h : checkArgsMatch args [t₁, t₂] = true) :
    ∃ v₁ v₂, args = [v₁, v₂] ∧ checkVal v₁ t₁ = true ∧ checkVal v₂ t₂ = true := by
  have ⟨v₁, r₁, h₁, hv₁, hr₁⟩ := checkArgsMatch_cons_iff.mp h
  have ⟨v₂, r₂, h₂, hv₂, hr₂⟩ := checkArgsMatch_cons_iff.mp hr₁
  have hn := checkArgsMatch_nil_iff.mp hr₂
  subst h₁ h₂ hn
  exact ⟨v₁, v₂, rfl, hv₁, hv₂⟩

theorem args4 {args : List Val} {t₁ t₂ t₃ t₄ : MirTy}
    (h : checkArgsMatch args [t₁, t₂, t₃, t₄] = true) :
    ∃ v₁ v₂ v₃ v₄, args = [v₁, v₂, v₃, v₄] ∧ checkVal v₁ t₁ = true ∧
      checkVal v₂ t₂ = true ∧ checkVal v₃ t₃ = true ∧ checkVal v₄ t₄ = true := by
  have ⟨v₁, r₁, h₁, hv₁, hr₁⟩ := checkArgsMatch_cons_iff.mp h
  have ⟨v₂, r₂, h₂, hv₂, hr₂⟩ := checkArgsMatch_cons_iff.mp hr₁
  have ⟨v₃, r₃, h₃, hv₃, hr₃⟩ := checkArgsMatch_cons_iff.mp hr₂
  have ⟨v₄, r₄, h₄, hv₄, hr₄⟩ := checkArgsMatch_cons_iff.mp hr₃
  have hn := checkArgsMatch_nil_iff.mp hr₄
  subst h₁ h₂ h₃ h₄ hn
  exact ⟨v₁, v₂, v₃, v₄, rfl, hv₁, hv₂, hv₃, hv₄⟩

theorem body_verified (id : DefId) (body : Body)
    (found : Trusted.MirSemantics.getElem? Captured.program.bodies id = some body) :
    BodyVerified Captured.program id body (Spec.specs.safety body.identity) := by
  match id, found with
  | 0, found =>
    injection found with hEq; subst hEq
    exact Anneal.AiPcc.AutoProve.bodyVerified_of_autoVerifyAcyclic rfl rfl rfl
  | 1, found =>
    injection found with hEq; subst hEq
    exact Anneal.AiPcc.AutoProve.bodyVerified_of_autoVerifyAcyclic rfl rfl rfl
  | 2, found =>
    injection found with hEq; subst hEq
    exact Anneal.AiPcc.AutoProve.bodyVerified_of_autoVerifyAcyclic rfl rfl rfl
  | 3, found =>
    injection found with hEq; subst hEq
    refine ⟨rfl, rfl, fun args valid _ => ?_⟩
    have ⟨v₁, v₂, hArgs, h₁, h₂⟩ := args2 valid
    have ⟨dm, e₁⟩ := boolOf h₁
    have ⟨tm, e₂⟩ := boolOf h₂
    subst hArgs e₁ e₂
    exact (default_mode_returns dm tm).1.1
  | 4, found =>
    injection found with hEq; subst hEq
    refine ⟨rfl, rfl, fun args valid _ => ?_⟩
    have ⟨v₁, v₂, hArgs, h₁, h₂⟩ := args2 valid
    have ⟨a, e₁⟩ := modeOf h₁
    have ⟨b, e₂⟩ := modeOf h₂
    subst hArgs e₁ e₂
    exact (default_unify_returns a b).1.1
  | 5, found =>
    injection found with hEq; subst hEq
    refine ⟨rfl, rfl, fun args valid _ => ?_⟩
    have ⟨v₁, v₂, v₃, v₄, hArgs, h₁, h₂, h₃, h₄⟩ := args4 valid
    have ⟨a, e₁⟩ := modeOf h₁
    have ⟨b, e₂⟩ := modeOf h₂
    have ⟨da, e₃⟩ := boolOf h₃
    have ⟨db, e₄⟩ := boolOf h₄
    subst hArgs e₁ e₂ e₃ e₄
    exact (default_unify_dropping_returns a b da db).1.1
  | 6, found =>
    injection found with hEq; subst hEq
    refine ⟨rfl, rfl, fun args valid _ => ?_⟩
    have ⟨v₁, v₂, hArgs, h₁, h₂⟩ := args2 valid
    have ⟨a, e₁⟩ := markerOf h₁
    have ⟨b, e₂⟩ := markerOf h₂
    subst hArgs e₁ e₂
    exact (field_unify_returns a b).1.1
  | 7, found =>
    injection found with hEq; subst hEq
    refine ⟨rfl, rfl, fun args valid _ => ?_⟩
    have ⟨v₁, v₂, hArgs, h₁, h₂⟩ := args2 valid
    have ⟨a, e₁⟩ := markerOf h₁
    have ⟨b, e₂⟩ := markerOf h₂
    subst hArgs e₁ e₂
    exact (field_leq_returns a b).1.1
  | _ + 8, found => cases found

/-! ## Laws -/

theorem mode_laws : Spec.ModeLaws := by
  refine ⟨?_, ?_, ?_, ?_, ?_, ?_⟩
  · intro a b; cases a <;> cases b <;> rfl
  · intro a b c; cases a <;> cases b <;> cases c <;> rfl
  · intro a; cases a <;> rfl
  · intro a; cases a <;> rfl
  · intro a; cases a <;> rfl
  · intro a b; cases a <;> cases b <;> first | exact .inl rfl | exact .inr rfl

theorem mode_fns : Spec.ModeFns Captured.program :=
  ⟨⟨3, _, rfl, rfl, modeE, rfl, default_mode_returns⟩,
   ⟨4, _, rfl, rfl, modeE, rfl, default_unify_returns⟩,
   ⟨5, _, rfl, rfl, modeE, rfl, default_unify_dropping_returns⟩⟩

theorem marker_fns : Spec.MarkerFns Captured.program :=
  ⟨⟨6, _, rfl, rfl, markerE, rfl,
      fun a b => ⟨markerUnify a b, markerUnify_glb a b, field_unify_returns a b⟩⟩,
   ⟨7, _, rfl, rfl, markerE, rfl,
      fun a b => ⟨markerLeqB a b, markerLeqB_iff a b, field_leq_returns a b⟩⟩⟩

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, body_verified, ?_⟩
  exact ⟨kind_fns, kind_lattice, mode_fns, mode_laws, marker_fns⟩

end Proof
