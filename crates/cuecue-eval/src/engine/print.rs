//! Printing values as CUE syntax, for messages.

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::ir::ArcType;
use crate::ir::Ir;
use crate::kind::{DefaultMode, Kind};
use crate::label::quote;
use crate::store::{ConjExpr, VertexId};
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
            Value::Bottom(b) => self.write_bottom(s, b, None),
            Value::Vertex(w) => self.write_vertex(s, *w, depth),
        }
    }

    /// An error value as Go prints it in messages: `_|_(path: msg (and N more errors))`. The
    /// path is that of the value in error, if known; explicit errors and cycles have none.
    fn write_bottom(&self, s: &mut String, b: &Bottom, at: Option<VertexId>) {
        s.push_str("_|_(");
        if !matches!(b.code, ErrCode::User | ErrCode::Cycle) {
            let path = b.path.clone().or_else(|| at.map(|w| self.path_of(w)));
            if let Some(p) = path.filter(|p| !p.is_empty()) {
                s.push_str(&self.path_string(&p));
                s.push_str(": ");
            }
        }
        s.push_str(&b.msg);
        if !b.children.is_empty() {
            s.push_str(" (and ");
            s.push_str(&b.children.len().to_string());
            s.push_str(" more errors)");
        }
        s.push(')');
    }

    /// The vertex a list or struct shares its structure with: one declared by exactly one
    /// reference to another value (`x: #a`).
    fn shared_target(&mut self, w: VertexId) -> Option<VertexId> {
        let cs = &self.store.v(w).conjuncts;
        let [c] = cs.as_slice() else { return None };
        let (ConjExpr::Expr(e), env) = (&c.expr, c.env) else {
            return None;
        };
        let e = *e;
        if !matches!(self.prog.ir(e), Ir::FieldRef { .. } | Ir::Selector { .. }) {
            return None;
        }
        let t = self.resolve(e, env).ok()??;
        let t = self.store.deref(t);
        (t != w).then_some(t)
    }

    /// A field or element, so that an error in it prints with its path.
    fn write_arc(&mut self, s: &mut String, a: VertexId, depth: u32) {
        match self.value_of(a) {
            Value::Bottom(b) => self.write_bottom(s, &b, Some(a)),
            v => self.write_value(s, &v, depth),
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
        if let Some(b) = &x.err {
            self.write_bottom(s, b, Some(w));
            return;
        }
        if (x.is_list || x.is_struct)
            && let Some(t) = self.shared_target(w)
        {
            // Structure shared with another value (`x: #a`): Go prints a reference to it.
            s.push_str("~(");
            let path = self.path_of(t);
            s.push_str(&self.path_string(&path));
            s.push(')');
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
                    s.push(',');
                }
                first = false;
                self.write_arc(s, a, depth + 1);
            }
            // Go prints an open list by its elements only.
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
                    s.push(',');
                }
                first = false;
                s.push_str(&ax.label.selector(&self.int));
                match ax.arc_type {
                    ArcType::Optional => s.push('?'),
                    ArcType::Required => s.push('!'),
                    _ => {}
                }
                s.push(':');
                self.write_arc(s, a, depth + 1);
            }
            s.push('}');
            return;
        }
        if let Some(sc) = &x.scalar {
            self.write_value(s, sc, depth);
            return;
        }
        let cs = x.constraints().to_vec();
        let mut implied = Kind::TOP;
        for (i, (c, _)) in cs.iter().enumerate() {
            if i > 0 {
                s.push_str(" & ");
            }
            implied = implied & c.scalar_kind();
            self.write_value(s, c, depth + 1);
        }
        if cs.is_empty() || x.kind != implied {
            if !cs.is_empty() {
                s.push_str(" & ");
            }
            s.push_str(&x.kind.name());
        }
    }
}
