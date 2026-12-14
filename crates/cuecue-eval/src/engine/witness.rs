//! Witnesses for the coverage relation of function signatures (Go's `refutesByWitness`,
//! `admitsConcrete` and `witnessCandidates` in internal/core/adt/funcsig.go): concrete
//! values one constraint admits and another rejects.

use std::sync::Arc;

use crate::engine::Engine;
use crate::engine::admission::A;
use crate::hash::FxSet;
use crate::kind::Kind;
use crate::num::{Num, NumKind};
use crate::value::Value;

/// Go's `maxWitnesses`.
const MAX_WITNESSES: usize = 48;

impl Engine {
    /// Go's `refutesByWitness`.
    pub(crate) fn refutes_by_witness(&mut self, a: &A, b: &A) -> bool {
        if let A::Scalar(s) = b
            && is_data_scalar(s)
        {
            let (ok, decided) = self.admits_concrete(a, s);
            return !ok && decided;
        }
        for w in self.witness_candidates(a, b) {
            let (ok, decided) = self.admits_concrete(a, &w);
            if ok || !decided {
                continue;
            }
            if self.admits_concrete(b, &w).0 {
                return true;
            }
        }
        false
    }

    /// Go's `admitsConcrete`: whether `v` admits `w`, and whether that is decided.
    pub(crate) fn admits_concrete(&mut self, v: &A, w: &Value) -> (bool, bool) {
        if is_data_scalar(w) {
            match v {
                A::Top => return (true, true),
                A::Basic(k) => return (w.scalar_kind().leq(*k), true),
                A::Disj(_, ds)
                    if ds
                        .iter()
                        .all(|d| matches!(d, A::Scalar(s) if is_data_scalar(s))) =>
                {
                    let ok = ds.iter().any(|d| match d {
                        A::Scalar(s) => {
                            s.scalar_kind() == w.scalar_kind() && crate::value::scalar_eq(s, w)
                        }
                        _ => false,
                    });
                    return (ok, true);
                }
                A::Scalar(s) if is_data_scalar(s) => {
                    return (
                        s.scalar_kind() == w.scalar_kind() && crate::value::scalar_eq(s, w),
                        true,
                    );
                }
                _ => {}
            }
        }
        let n = self.values_vertex(&[Self::a_value(v), w.clone()]);
        let n = self.store.deref(n);
        match self.store.v(n).err.clone() {
            Some(b) => (false, !b.is_incomplete()),
            None => (true, true),
        }
    }

    /// Go's `witnessCandidates`.
    pub(crate) fn witness_candidates(&mut self, a: &A, b: &A) -> Vec<Value> {
        let k = self.a_kind(b);
        let mut ws: Vec<Value> = Vec::new();
        let mut seen: FxSet<String> = FxSet::default();
        let mut add = |v: Value, ws: &mut Vec<Value>| {
            let key = match &v {
                Value::Num(n) => format!("{:?}:{n}", n.kind()),
                Value::Str(s) => format!("s:{s}"),
                Value::Bytes(b) => format!("b:{}", String::from_utf8_lossy(b)),
                Value::Bool(b) => b.to_string(),
                _ => "null".to_owned(),
            };
            if ws.len() < MAX_WITNESSES && v.scalar_kind().leq(k) && seen.insert(key) {
                ws.push(v);
            }
        };
        let mut mentioned = Vec::new();
        Self::mention(a, &mut mentioned);
        Self::mention(b, &mut mentioned);
        let one = Num::int(1);
        let half = Num::new(NumKind::Float, cuecue_num::Decimal::new(5, -1));
        let mut strs: Vec<Arc<str>> = Vec::new();
        let mut bytes: Vec<Arc<[u8]>> = Vec::new();
        for m in &mentioned {
            match m {
                Value::Num(n) => {
                    if k.overlaps(Kind::INT)
                        && let Ok(f) = cuecue_num::math::floor(n)
                    {
                        let lo = Num::from_int(&f);
                        add(Value::Num(lo.clone()), &mut ws);
                        if let Ok(v) = lo.sub(&one) {
                            add(Value::Num(v), &mut ws);
                        }
                        if let Ok(v) = lo.add(&one) {
                            add(Value::Num(v.clone()), &mut ws);
                            if let Ok(v) = v.add(&one) {
                                add(Value::Num(v), &mut ws);
                            }
                        }
                    }
                    if k.overlaps(Kind::FLOAT) {
                        let f = Num::new(NumKind::Float, n.value().clone());
                        add(Value::Num(f.clone()), &mut ws);
                        if let Ok(v) = f.sub(&half) {
                            add(Value::Num(v), &mut ws);
                        }
                        if let Ok(v) = f.add(&half) {
                            add(Value::Num(v), &mut ws);
                        }
                    }
                }
                Value::Str(s) => strs.push(s.clone()),
                Value::Bytes(b) => bytes.push(b.clone()),
                _ => {}
            }
        }
        let mut all = String::new();
        for s in &strs {
            add(Value::str(s), &mut ws);
            add(Value::str(&format!("{s}\0")), &mut ws);
            if let Some((i, _)) = s.char_indices().last() {
                // Go slices bytes; a cut inside a rune is not a valid string here.
                if s.len() - i == 1 {
                    add(Value::str(&s[..i]), &mut ws);
                }
            }
            all.push_str(s);
        }
        if !strs.is_empty() {
            add(Value::str(&format!("{all}_")), &mut ws);
        }
        let mut all_b: Vec<u8> = Vec::new();
        for s in &bytes {
            add(Value::Bytes(s.clone()), &mut ws);
            let mut z = s.to_vec();
            z.push(0);
            add(Value::Bytes(z.into()), &mut ws);
            if !s.is_empty() {
                add(Value::Bytes(s[..s.len() - 1].into()), &mut ws);
            }
            all_b.extend_from_slice(s);
        }
        if !bytes.is_empty() {
            all_b.push(b'_');
            add(Value::Bytes(all_b.into()), &mut ws);
        }
        add(Value::Null, &mut ws);
        add(Value::Bool(false), &mut ws);
        add(Value::Bool(true), &mut ws);
        for i in [0, 1, -1] {
            add(Value::int(i), &mut ws);
        }
        for f in [0, 5, -5] {
            add(
                Value::Num(Num::new(NumKind::Float, cuecue_num::Decimal::new(f, -1))),
                &mut ws,
            );
        }
        for s in ["", "a", "b", "z", "A", "0", " ", "_"] {
            add(Value::str(s), &mut ws);
            add(Value::Bytes(s.as_bytes().into()), &mut ws);
        }
        ws
    }

    /// The numbers, strings and bytes a constraint mentions (Go's `mention`).
    fn mention(a: &A, out: &mut Vec<Value>) {
        match a {
            A::Scalar(s) => out.push(s.clone()),
            A::Cons(_, _, cs) => {
                for c in cs {
                    Self::mention_value(c, out);
                }
            }
            A::Disj(_, ds) => {
                for d in ds {
                    Self::mention(d, out);
                }
            }
            _ => {}
        }
    }

    fn mention_value(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Num(_) | Value::Str(_) | Value::Bytes(_) => out.push(v.clone()),
            Value::Bound(_, x, ..) => Self::mention_value(x, out),
            Value::Validator(vd) => {
                for a in vd.args.clone() {
                    Self::mention_value(&a, out);
                }
            }
            _ => {}
        }
    }
}

/// Go's `isConcreteScalar`: null, bool, number, string or bytes.
pub(crate) fn is_data_scalar(v: &Value) -> bool {
    matches!(
        v,
        Value::Null | Value::Bool(_) | Value::Num(_) | Value::Str(_) | Value::Bytes(_)
    )
}
