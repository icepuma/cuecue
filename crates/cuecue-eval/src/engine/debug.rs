//! Go's `debug.NodeString` (internal/core/debug, not compact): expressions with references
//! as `〈up;label〉`, as `cue` writes a value it cannot convert in a message.

use crate::engine::Engine;
use crate::ir::{ArcType, Clause, Comprehension, Decl, ExprId, Ir, ListElem, UnOp};
use crate::label::quote;
use crate::value::Value;

const OPEN: char = '\u{3008}';
const CLOSE: char = '\u{3009}';

impl Engine {
    /// Go's `debug.NodeString` of a value that is not a vertex.
    pub(crate) fn debug_value(&mut self, v: &Value) -> String {
        let mut s = String::new();
        match v {
            Value::Fn(f) => self.write_func_value(&mut s, f, false),
            other => s = self.fmt_value(other),
        }
        s
    }

    /// Go's `printer.node` of an expression, not compact.
    pub(crate) fn write_debug_expr(&mut self, s: &mut String, e: ExprId) {
        let ind = |s: &mut String, n: usize| {
            s.push('\n');
            for _ in 0..n {
                s.push_str("  ");
            }
        };
        self.debug_expr(s, e, 0, &ind);
    }

    fn debug_expr(
        &mut self,
        s: &mut String,
        e: ExprId,
        lvl: usize,
        ind: &dyn Fn(&mut String, usize),
    ) {
        match &self.prog.ir(e).clone() {
            Ir::Struct(id) => {
                let decls = &self.prog.strukt(*id).decls.clone();
                if decls.is_empty() {
                    s.push_str("{}");
                    return;
                }
                s.push('{');
                for d in decls {
                    ind(s, lvl + 1);
                    self.debug_decl(s, d, lvl + 1, ind);
                }
                ind(s, lvl);
                s.push('}');
            }
            Ir::List { elems, rest, .. } => {
                if elems.is_empty() && rest.is_none() {
                    s.push_str("[]");
                    return;
                }
                s.push('[');
                for el in elems {
                    ind(s, lvl + 1);
                    match el {
                        ListElem::Vertex(w) => self.write_path_reference(s, *w),
                        ListElem::Expr(x) => self.debug_expr(s, *x, lvl + 1, ind),
                        ListElem::Comprehension(c) => self.debug_comprehension(s, c, lvl + 1, ind),
                    }
                    s.push(',');
                }
                if let Some(r) = rest {
                    ind(s, lvl + 1);
                    s.push_str("...");
                    if let Some(t) = r {
                        self.debug_expr(s, *t, lvl + 1, ind);
                    }
                    s.push(',');
                }
                ind(s, lvl);
                s.push(']');
            }
            Ir::FieldRef { up, label } => {
                s.push(OPEN);
                s.push_str(&up.to_string());
                s.push(';');
                s.push_str(&self.debug_label(*label));
                s.push(CLOSE);
            }
            Ir::ValueRef { up, .. } => {
                s.push(OPEN);
                s.push_str(&up.to_string());
                s.push(CLOSE);
            }
            Ir::LabelRef { up } => {
                s.push(OPEN);
                s.push_str(&up.to_string());
                s.push_str(";-");
                s.push(CLOSE);
            }
            Ir::LetRef { up, id } => {
                s.push(OPEN);
                s.push_str(&up.to_string());
                s.push_str(";let ");
                s.push_str(self.prog.let_name(*id));
                s.push(CLOSE);
            }
            Ir::Outer { up, x } => {
                s.push(OPEN);
                s.push_str(&up.to_string());
                s.push_str(";(");
                self.debug_expr(s, *x, lvl, ind);
                s.push(')');
                s.push(CLOSE);
            }
            Ir::Import(p) => {
                s.push(OPEN);
                s.push_str("import;");
                self.write_import_ref(s, e, *p);
                s.push(CLOSE);
            }
            Ir::Selector { x, label } => {
                self.debug_expr(s, *x, lvl, ind);
                s.push('.');
                s.push_str(&self.debug_label(*label));
            }
            Ir::Index { x, index } => {
                self.debug_expr(s, *x, lvl, ind);
                s.push('[');
                self.debug_expr(s, *index, lvl, ind);
                s.push(']');
            }
            Ir::Slice { x, lo, hi } => {
                self.debug_expr(s, *x, lvl, ind);
                s.push('[');
                if let Some(lo) = lo {
                    self.debug_expr(s, *lo, lvl, ind);
                }
                s.push(':');
                if let Some(hi) = hi {
                    self.debug_expr(s, *hi, lvl, ind);
                }
                s.push(']');
            }
            Ir::Interpolation {
                parts,
                exprs,
                bytes,
            } => {
                let q = if *bytes { '\'' } else { '"' };
                s.push(q);
                for (i, p) in parts.iter().enumerate() {
                    s.push_str(p);
                    if let Some(&x) = exprs.get(i) {
                        s.push_str("\\(");
                        self.debug_expr(s, x, lvl, ind);
                        s.push(')');
                    }
                }
                s.push(q);
            }
            Ir::Unary { op, x } => {
                s.push_str(match op {
                    UnOp::Neg => "-",
                    UnOp::Pos => "+",
                    UnOp::Not => "!",
                });
                self.debug_expr(s, *x, lvl, ind);
            }
            Ir::Bound { op, x } => {
                s.push_str(op.token());
                self.debug_expr(s, *x, lvl, ind);
            }
            Ir::Binary { op, x, y } => self.debug_binary(s, op.token(), *x, *y, lvl, ind),
            Ir::Unify(x, y) => self.debug_binary(s, "&", *x, *y, lvl, ind),
            Ir::Open(x) => {
                self.debug_expr(s, *x, lvl, ind);
                s.push_str("...");
            }
            Ir::Disjunction { elems, .. } => {
                s.push('(');
                for (i, (x, default)) in elems.iter().enumerate() {
                    if i > 0 {
                        s.push('|');
                    }
                    if *default {
                        s.push('*');
                    }
                    self.debug_expr(s, *x, lvl, ind);
                }
                s.push(')');
            }
            Ir::Call {
                func, args, labels, ..
            } => {
                self.debug_expr(s, *func, lvl, ind);
                s.push('(');
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    if let Some(Some(l)) = labels.get(i) {
                        s.push_str(&l.selector(&self.int));
                        s.push_str(": ");
                    }
                    self.debug_expr(s, *a, lvl, ind);
                }
                s.push(')');
            }
            Ir::Func(_) => {
                let mut t = String::new();
                self.write_fn(&mut t, e, false);
                s.push_str(&t);
            }
            // Literals, types, builtins and errors print as in the compact form.
            _ => s.push_str(&self.fmt_expr(e)),
        }
        if self.prog.optional_refs.contains_key(&e) {
            s.push('?');
        }
    }

    fn debug_binary(
        &mut self,
        s: &mut String,
        op: &str,
        x: ExprId,
        y: ExprId,
        lvl: usize,
        ind: &dyn Fn(&mut String, usize),
    ) {
        s.push('(');
        self.debug_expr(s, x, lvl, ind);
        s.push(' ');
        s.push_str(op);
        s.push(' ');
        self.debug_expr(s, y, lvl, ind);
        s.push(')');
    }

    fn debug_decl(
        &mut self,
        s: &mut String,
        d: &Decl,
        lvl: usize,
        ind: &dyn Fn(&mut String, usize),
    ) {
        let suffix = |a: &ArcType| match a {
            ArcType::Optional => "?",
            ArcType::Required => "!",
            _ => "",
        };
        match d {
            Decl::Field { label, arc, value } => {
                s.push_str(&self.debug_label(*label));
                s.push_str(suffix(arc));
                s.push_str(": ");
                self.debug_expr(s, *value, lvl, ind);
            }
            Decl::Dynamic { key, arc, value } => {
                self.debug_expr(s, *key, lvl, ind);
                s.push_str(suffix(arc));
                s.push_str(": ");
                self.debug_expr(s, *value, lvl, ind);
            }
            Decl::Pattern { filter, value } => {
                s.push('[');
                self.debug_expr(s, *filter, lvl, ind);
                s.push_str("]: ");
                self.debug_expr(s, *value, lvl, ind);
            }
            Decl::Ellipsis => s.push_str("..."),
            Decl::Embed(x) => self.debug_expr(s, *x, lvl, ind),
            Decl::Comprehension(c) => self.debug_comprehension(s, c, lvl, ind),
        }
    }

    fn debug_comprehension(
        &mut self,
        s: &mut String,
        c: &Comprehension,
        lvl: usize,
        ind: &dyn Fn(&mut String, usize),
    ) {
        for clause in &c.clauses {
            match clause {
                Clause::For {
                    key, value, src, ..
                } => {
                    s.push_str("for ");
                    s.push_str(&key.map_or_else(|| "_".to_owned(), |k| k.selector(&self.int)));
                    s.push_str(", ");
                    s.push_str(&value.selector(&self.int));
                    s.push_str(" in ");
                    self.debug_expr(s, *src, lvl, ind);
                    s.push(' ');
                }
                Clause::If(x, _) => {
                    s.push_str("if ");
                    self.debug_expr(s, *x, lvl, ind);
                    s.push(' ');
                }
                Clause::Try { binding, .. } => {
                    s.push_str("try ");
                    if let Some((label, expr)) = binding {
                        s.push_str(&label.selector(&self.int));
                        s.push_str(" = ");
                        self.debug_expr(s, *expr, lvl, ind);
                        s.push(' ');
                    }
                }
                Clause::Let { label, expr } => {
                    s.push_str("let ");
                    s.push_str(&label.selector(&self.int));
                    s.push_str(" = ");
                    self.debug_expr(s, *expr, lvl, ind);
                    s.push(' ');
                }
            }
        }
        self.debug_expr(s, c.body, lvl, ind);
        if let Some(fb) = c.fallback {
            s.push_str(
                if matches!(c.clauses.as_slice(), [Clause::If(..) | Clause::Try { .. }]) {
                    " else "
                } else {
                    " fallback "
                },
            );
            self.debug_expr(s, fb, lvl, ind);
        }
    }

    /// Go's `printer.label` qualifies hidden fields with the declaring package ID.
    pub(super) fn debug_label(&self, l: crate::label::Label) -> String {
        if l.is_hidden()
            && let Some((name, pkg)) = self.int.str(l.sym()).split_once('\0')
            && pkg != "_"
        {
            return format!("{name}({pkg})");
        }
        let sel = l.selector(&self.int);
        if sel.is_empty() {
            return quote("");
        }
        sel
    }
}
