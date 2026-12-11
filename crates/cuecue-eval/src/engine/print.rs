//! Printing values as CUE syntax, for messages.

use crate::engine::Engine;
use crate::ir::ArcType;
use crate::kind::{DefaultMode, Kind};
use crate::label::quote;
use crate::value::Value;

/// Depth limit for printing nested values in messages.
const MAX_DEPTH: u32 = 8;

impl Engine {
    /// Formats a value as CUE syntax (compact, for error messages).
    pub(crate) fn fmt_value(&mut self, v: &Value) -> String {
        let mut s = String::new();
        self.write_value(&mut s, v, 0);
        s
    }

    fn write_value(&mut self, s: &mut String, v: &Value, depth: u32) {
        match v {
            Value::Top => s.push('_'),
            Value::Null => s.push_str("null"),
            Value::Bool(b) => s.push_str(if *b { "true" } else { "false" }),
            Value::Num(n) => s.push_str(&n.to_cue()),
            Value::Str(x) => s.push_str(&quote(x)),
            Value::Bytes(b) => {
                let q = quote(&String::from_utf8_lossy(b));
                s.push('\'');
                s.push_str(&q[1..q.len() - 1].replace("\\\"", "\"").replace('\'', "\\'"));
                s.push('\'');
            }
            Value::Basic(k) => s.push_str(&k.name()),
            Value::Bound(op, x) => {
                s.push_str(op.token());
                self.write_value(s, x, depth + 1);
            }
            Value::Validator(vd) => {
                let name = self
                    .registry
                    .func(vd.func)
                    .map_or_else(String::new, |f| f.name.clone());
                s.push_str(&name);
                if !vd.args.is_empty() {
                    s.push('(');
                    for (i, a) in vd.args.iter().enumerate() {
                        if i > 0 {
                            s.push_str(", ");
                        }
                        self.write_value(s, a, depth + 1);
                    }
                    s.push(')');
                }
            }
            Value::Func(f) => {
                let name = self
                    .registry
                    .func(*f)
                    .map_or_else(String::new, |f| f.name.clone());
                s.push_str(&name);
            }
            Value::Bottom(_) => s.push_str("_|_"),
            Value::Vertex(w) => self.write_vertex(s, *w, depth),
        }
    }

    fn write_vertex(&mut self, s: &mut String, w: crate::store::VertexId, depth: u32) {
        self.expand(w);
        let w = self.store.deref(w);
        let x = self.store.v(w).clone();
        if depth > MAX_DEPTH {
            s.push_str("...");
            return;
        }
        if x.err.is_some() {
            s.push_str("_|_");
            return;
        }
        if x.is_disjunction {
            for (i, d) in x.disjuncts().iter().enumerate() {
                if i > 0 {
                    s.push_str(" | ");
                }
                if d.mode == DefaultMode::Is {
                    s.push('*');
                }
                self.write_value(s, &d.value, depth + 1);
            }
            return;
        }
        if x.is_list {
            s.push('[');
            let mut first = true;
            for a in x.arcs {
                if self.store.v(a).label.as_index().is_none() {
                    continue;
                }
                if !first {
                    s.push_str(", ");
                }
                first = false;
                let v = self.value_of(a);
                self.write_value(s, &v, depth + 1);
            }
            if x.list_open {
                if !first {
                    s.push_str(", ");
                }
                s.push_str("...");
            }
            s.push(']');
            return;
        }
        if x.is_struct {
            s.push('{');
            let mut first = true;
            for a in x.arcs {
                let ax = self.store.v(a).clone();
                if ax.arc_type == ArcType::NotPresent {
                    continue;
                }
                if !first {
                    s.push_str(", ");
                }
                first = false;
                s.push_str(&ax.label.selector(&self.int));
                match ax.arc_type {
                    ArcType::Optional => s.push('?'),
                    ArcType::Required => s.push('!'),
                    _ => {}
                }
                s.push_str(": ");
                let v = self.value_of(a);
                self.write_value(s, &v, depth + 1);
            }
            s.push('}');
            return;
        }
        if let Some(sc) = &x.scalar {
            self.write_value(s, sc, depth);
            return;
        }
        let cs = x.constraints().to_vec();
        let mut covered = Kind::BOTTOM;
        for (i, (c, _)) in cs.iter().enumerate() {
            if i > 0 {
                s.push_str(" & ");
            }
            covered = covered | c.scalar_kind();
            self.write_value(s, c, depth + 1);
        }
        if cs.is_empty() || !covered.leq(x.kind) || covered != x.kind && x.kind != Kind::TOP {
            if !cs.is_empty() {
                s.push_str(" & ");
            }
            s.push_str(&x.kind.name());
        }
    }
}
