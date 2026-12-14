use crate::ir::BoundOp;
use crate::store::{CloseCtx, ConjExpr, Conjunct, VertexId};
use crate::value::Value;
use crate::{Bottom, Engine, ErrCode, Kind, Runtime};

impl Runtime {
    /// Go's `Value.Len`. Keep the result at the input path, including errors.
    pub fn len(&mut self, v: VertexId) -> VertexId {
        self.eng.finalize(v);
        let Some(w) = self.checked_read(v) else {
            let reason = self.stop_reason().expect("size check stopped evaluation");
            return self.eng.stop_vertex(reason);
        };
        let (value, open) = match self.eng.value_of(w) {
            Value::Str(s) => (count(s.chars().count()), false),
            Value::Bytes(b) => (count(b.len()), false),
            Value::Vertex(w) if self.eng.store.v(w).is_list => {
                let x = self.eng.store.v(w);
                let n = x
                    .arcs
                    .iter()
                    .filter(|&&a| self.eng.store.v(a).label.as_index().is_some())
                    .count();
                (count(n), !Engine::fixed_length_list(x))
            }
            _ => {
                let msg = format!("len not supported for type {}", self.kind(v).name());
                let pos = self.eng.value_pos(self.eng.store.deref(v));
                let err = Bottom::new(ErrCode::Eval, msg)
                    .at_all(&pos)
                    .primary_if_placed();
                (Value::bottom(err), false)
            }
        };
        let out = if open {
            // Keep both constraints so the length can unify with a concrete integer.
            let out = self.eng.value_vertex(Value::Basic(Kind::INT));
            let env = self.eng.root_env();
            self.eng.store.vm(out).conjuncts.push(Conjunct {
                expr: ConjExpr::value(Value::Bound(
                    BoundOp::Ge,
                    value.into(),
                    crate::ir::Pos::NONE,
                )),
                env,
                close: CloseCtx::default(),
            });
            out
        } else {
            self.eng.value_vertex(value)
        };
        if let Some(reason) = self.stop_reason() {
            return self.eng.stop_vertex(reason);
        }
        self.place_result(v, out)
    }
}

fn count(n: usize) -> Value {
    Value::int(i64::try_from(n).expect("a slice length fits in isize"))
}
