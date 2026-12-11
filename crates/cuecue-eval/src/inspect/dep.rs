//! The vertices a value's conjuncts reference (Go's `dep.Visit` without a config).

use std::collections::HashSet;

use crate::ir::{Clause, Comprehension, Decl, ExprId, Ir, LetId, ListElem};
use crate::label::Label;
use crate::runtime::Runtime;
use crate::store::{ConjExpr, EnvId, VertexId};

/// The state of one walk (Go's `dep.visitor`).
struct Visit {
    /// The value whose dependencies are collected: references to it are not reported.
    node: VertexId,
    /// Inside call arguments (Go's `all`): the fields of struct and list literals count too.
    all: bool,
    /// The `let`s and detached vertices already walked (Go's `visitedInternal`).
    lets: HashSet<(EnvId, LetId)>,
    internal: HashSet<VertexId>,
    out: Vec<VertexId>,
}

impl Runtime {
    /// The vertices the conjuncts of `v` reference, in order (Go's `dep.Visit` with no
    /// config: each `Dependency.Node`). References within the fields of struct and list
    /// literals are not followed, except in call arguments; references local to a literal
    /// or comprehension are not dependencies; `let`s are looked through.
    pub fn dependencies(&mut self, v: VertexId) -> Vec<VertexId> {
        let node = self.eng.store.deref(v);
        let mut s = Visit {
            node,
            all: false,
            lets: HashSet::new(),
            internal: HashSet::new(),
            out: Vec::new(),
        };
        self.mark_conjuncts(v, &mut s);
        s.out
    }

    fn mark_conjuncts(&mut self, v: VertexId, s: &mut Visit) {
        for c in self.eng.store.v(v).conjuncts.clone() {
            if let ConjExpr::Expr(e) = c.expr {
                self.mark_expr(e, c.env, s);
            }
        }
    }

    /// A scope of a literal or comprehension (Go's `Environment{Vertex: empty}`): names
    /// declared in it resolve to nothing, so they are not dependencies.
    fn local_env(&mut self, env: EnvId) -> EnvId {
        let empty = self.eng.store.new_vertex(Label::index(0), None);
        self.eng.new_env(Some(env), empty)
    }

    fn mark_expr(&mut self, e: ExprId, env: EnvId, s: &mut Visit) {
        match self.eng.prog.ir(e).clone() {
            Ir::LetRef { up, id } => {
                // Go: a let's vertex has a let parent and is only looked through.
                let env = self.eng.env_up(env, up);
                if s.lets.insert((env, id)) {
                    let x = self.eng.prog.let_expr(id);
                    self.mark_expr(x, env, s);
                }
            }
            Ir::FieldRef { .. }
            | Ir::ValueRef { .. }
            | Ir::Import(_)
            | Ir::Selector { .. }
            | Ir::Index { .. } => match self.eng.resolve(e, env) {
                Ok(Some(w)) => self.report(w, s),
                _ => match self.eng.prog.ir(e).clone() {
                    Ir::Selector { x, .. } => self.mark_expr(x, env, s),
                    Ir::Index { x, index } => {
                        self.mark_expr(x, env, s);
                        self.mark_expr(index, env, s);
                    }
                    _ => {}
                },
            },
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) => {
                self.mark_expr(x, env, s);
                self.mark_expr(y, env, s);
            }
            Ir::Unary { x, .. } | Ir::Bound { x, .. } | Ir::Open(x) => self.mark_expr(x, env, s),
            Ir::Outer { up, x } => {
                let env = self.eng.env_up(env, up);
                self.mark_expr(x, env, s);
            }
            Ir::Interpolation { exprs, .. } => {
                for x in exprs {
                    self.mark_expr(x, env, s);
                }
            }
            Ir::Call { func, args } => {
                self.mark_expr(func, env, s);
                let saved = std::mem::replace(&mut s.all, true);
                for a in args {
                    self.mark_expr(a, env, s);
                }
                s.all = saved;
            }
            Ir::Disjunction { elems, .. } => {
                for (x, _) in elems {
                    self.mark_expr(x, env, s);
                }
            }
            Ir::Slice { x, lo, hi } => {
                for x in [Some(x), lo, hi].into_iter().flatten() {
                    self.mark_expr(x, env, s);
                }
            }
            Ir::List { elems, rest } => {
                let env = self.local_env(env);
                for el in elems {
                    match el {
                        ListElem::Comprehension(c) => self.mark_comprehension(&c, env, s),
                        ListElem::Expr(x) => self.mark_sub_expr(x, env, s),
                    }
                }
                if let Some(Some(x)) = rest {
                    self.mark_sub_expr(x, env, s);
                }
            }
            Ir::Struct(sid) => {
                let env = self.local_env(env);
                for d in self.eng.prog.strukt(sid).decls.clone() {
                    match d {
                        Decl::Field { value, .. } => self.mark_sub_expr(value, env, s),
                        Decl::Pattern { filter, value } => {
                            self.mark_expr(filter, env, s);
                            self.mark_sub_expr(value, env, s);
                        }
                        Decl::Dynamic { key, value, .. } => {
                            self.mark_expr(key, env, s);
                            self.mark_sub_expr(value, env, s);
                        }
                        Decl::Comprehension(c) => self.mark_comprehension(&c, env, s),
                        Decl::Embed(x) => self.mark_expr(x, env, s),
                        Decl::Ellipsis => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn mark_sub_expr(&mut self, e: ExprId, env: EnvId, s: &mut Visit) {
        if s.all {
            self.mark_expr(e, env, s);
        }
    }

    fn mark_comprehension(&mut self, c: &Comprehension, mut env: EnvId, s: &mut Visit) {
        for cl in &c.clauses {
            match *cl {
                Clause::For { src, .. } => {
                    self.mark_expr(src, env, s);
                    env = self.local_env(env);
                }
                Clause::If(x) => self.mark_expr(x, env, s),
                Clause::Let { expr, .. } => {
                    self.mark_expr(expr, env, s);
                    env = self.local_env(env);
                }
            }
        }
        self.mark_expr(c.body, env, s);
    }

    /// Go's `reportDependency`: a detached vertex (a value computed in place, not a field)
    /// is looked through; its own references are the dependencies.
    fn report(&mut self, w: VertexId, s: &mut Visit) {
        let w = self.eng.store.deref(w);
        if w == s.node {
            return;
        }
        let x = self.eng.store.v(w);
        let detached = x.parent.is_none() && !self.eng.pkgs.iter().any(|p| p.root == Some(w));
        if detached {
            if s.internal.insert(w) {
                let saved = std::mem::replace(&mut s.all, false);
                self.mark_conjuncts(w, s);
                s.all = saved;
            }
            return;
        }
        self.eng.expand(w);
        s.out.push(w);
    }
}
