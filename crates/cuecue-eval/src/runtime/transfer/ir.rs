//! Copy the reachable compiled syntax. Reserve each ID before following references:
//! a let binding or a vertex in the IR can lead back to the original expression.

use super::Transfer;
use crate::ir::{
    Clause, Comprehension, Decl, ExprId, Ir, LetId, ListElem, Pos, StructId, StructLit,
};
use std::sync::Arc;

impl Transfer<'_> {
    pub(crate) fn expr(&mut self, id: ExprId) -> ExprId {
        if let Some(&mapped) = self.exprs.get(&id) {
            return mapped;
        }
        crate::grow_stack(|| {
            let mapped = self.dst.prog.add(Ir::Top, Pos::NONE);
            self.exprs.insert(id, mapped);
            let mut node = self.src.prog.exprs[id.0 as usize].clone();
            node.pos = self.pos(node.pos);
            self.remap_ir(&mut node.ir);
            self.dst.prog.exprs[mapped.0 as usize] = node;
            self.expr_metadata(id, mapped);
            mapped
        })
    }

    fn remap_ir(&mut self, ir: &mut Ir) {
        match ir {
            Ir::Top
            | Ir::Bottom(_)
            | Ir::NoShare
            | Ir::Null
            | Ir::Bool(_)
            | Ir::Num(_)
            | Ir::Str(_)
            | Ir::Bytes(_)
            | Ir::Basic(_)
            | Ir::LabelRef { .. }
            | Ir::ValueRef { .. }
            | Ir::SelfRef => {}
            Ir::Struct(id) => *id = self.struct_id(*id),
            Ir::Vertex(id) => *id = self.vertex(*id),
            Ir::Builtin(id) => *id = self.builtin(*id),
            Ir::Import(id) => *id = self.package(*id),
            Ir::LetRef { id, .. } => *id = self.let_id(*id),
            Ir::FieldRef { label, .. } => *label = self.label(*label),
            Ir::Selector { x, label } => {
                *x = self.expr(*x);
                *label = self.label(*label);
            }
            Ir::Unary { x, .. } | Ir::Bound { x, .. } | Ir::Outer { x, .. } | Ir::Open(x) => {
                *x = self.expr(*x);
            }
            Ir::Binary { x, y, .. } | Ir::Unify(x, y) | Ir::Index { x, index: y } => {
                *x = self.expr(*x);
                *y = self.expr(*y);
            }
            Ir::Slice { x, lo, hi } => {
                *x = self.expr(*x);
                *lo = lo.map(|e| self.expr(e));
                *hi = hi.map(|e| self.expr(e));
            }
            Ir::Call {
                func, args, labels, ..
            } => {
                *func = self.expr(*func);
                for arg in args {
                    *arg = self.expr(*arg);
                }
                for label in labels.iter_mut().flatten() {
                    *label = self.label(*label);
                }
            }
            Ir::Func(lit) => {
                let lit = Arc::make_mut(lit);
                for p in &mut lit.params {
                    p.label = p.label.map(|l| self.label(l));
                    p.local = p.local.map(|l| self.label(l));
                    p.value = p.value.map(|e| self.expr(e));
                    p.default = p.default.map(|e| self.expr(e));
                    p.pos = self.pos(p.pos);
                }
                lit.ret = lit.ret.map(|e| self.expr(e));
                lit.body = lit.body.map(|e| self.expr(e));
            }
            Ir::Interpolation { exprs, .. } => {
                for e in exprs {
                    *e = self.expr(*e);
                }
            }
            Ir::Disjunction { elems, .. } => {
                for (e, _) in elems {
                    *e = self.expr(*e);
                }
            }
            Ir::List { elems, rest, .. } => {
                for elem in elems {
                    match elem {
                        ListElem::Vertex(v) => *v = self.vertex(*v),
                        ListElem::Expr(e) => *e = self.expr(*e),
                        ListElem::Comprehension(c) => self.comprehension(Arc::make_mut(c)),
                    }
                }
                if let Some(Some(e)) = rest {
                    *e = self.expr(*e);
                }
            }
        }
    }

    fn expr_metadata(&mut self, id: ExprId, mapped: ExprId) {
        let src = &self.src.prog;
        if let Some(mut meta) = src.meta.get(&id).cloned() {
            for pos in &mut meta.attr_pos {
                *pos = self.pos(*pos);
            }
            self.dst.prog.meta.insert(mapped, meta);
        }
        if let Some(&p) = src.optional_refs.get(&id) {
            let p = self.pos(p);
            self.dst.prog.optional_refs.insert(mapped, p);
        }
        if let Some(&p) = src.label_pos.get(&id) {
            let p = self.pos(p);
            self.dst.prog.label_pos.insert(mapped, p);
        }
        if let Some(&p) = src.sel_pos.get(&id) {
            let p = self.pos(p);
            self.dst.prog.sel_pos.insert(mapped, p);
        }
        if let Some((sym, alias)) = src.import_specs.get(&id) {
            let path = self.sym(*sym);
            self.dst
                .prog
                .import_specs
                .insert(mapped, (path, alias.clone()));
        }
        let dst = &mut self.dst.prog;
        if src.file_lits.contains(&id) {
            dst.file_lits.insert(mapped);
        }
        if let Some(head) = src.file_heads.get(&id) {
            dst.file_heads.insert(mapped, head.clone());
        }
        if let Some(&range) = src.ranges.get(&id) {
            dst.ranges.insert(mapped, range);
        }
        for (from, to) in [
            (&src.value_aliases, &mut dst.value_aliases),
            (&src.label_aliases, &mut dst.label_aliases),
            (&src.pattern_aliases, &mut dst.pattern_aliases),
            (&src.field_aliases, &mut dst.field_aliases),
            (&src.ref_names, &mut dst.ref_names),
            (&src.lit_texts, &mut dst.lit_texts),
            (&src.func_srcs, &mut dst.func_srcs),
            (&src.selector_sources, &mut dst.selector_sources),
        ] {
            if let Some(text) = from.get(&id) {
                to.insert(mapped, text.clone());
            }
        }
    }

    pub(crate) fn struct_id(&mut self, id: StructId) -> StructId {
        if let Some(&mapped) = self.structs.get(&id) {
            return mapped;
        }
        let src = &self.src.prog;
        let mapped = self.dst.prog.add_struct(StructLit::default());
        self.structs.insert(id, mapped);
        let mut lit = src.strukt(id).clone();
        for decl in &mut lit.decls {
            match decl {
                Decl::Field { label, value, .. } => {
                    *label = self.label(*label);
                    *value = self.expr(*value);
                }
                Decl::Dynamic { key, value, .. } | Decl::Pattern { filter: key, value } => {
                    *key = self.expr(*key);
                    *value = self.expr(*value);
                }
                Decl::Embed(e) => *e = self.expr(*e),
                Decl::Ellipsis => {}
                Decl::Comprehension(c) => self.comprehension(c),
            }
        }
        self.dst.prog.structs[mapped.0 as usize] = lit;
        if let Some(lets) = src.struct_lets.get(&id) {
            let lets = lets.iter().map(|&(i, l)| (i, self.let_id(l))).collect();
            self.dst.prog.struct_lets.insert(mapped, lets);
        }
        if let Some(positions) = src.struct_attr_pos.get(&id) {
            let positions = positions.iter().map(|&p| self.pos(p)).collect();
            self.dst.prog.struct_attr_pos.insert(mapped, positions);
        }
        let dst = &mut self.dst.prog;
        if let Some(attrs) = src.struct_attrs.get(&id) {
            dst.struct_attrs.insert(mapped, attrs.clone());
        }
        if let Some(docs) = src.struct_attr_docs.get(&id) {
            dst.struct_attr_docs.insert(mapped, docs.clone());
        }
        if let Some(sections) = src.struct_sections.get(&id) {
            dst.struct_sections.insert(mapped, sections.clone());
        }
        if src.first_sections.contains(&id) {
            dst.first_sections.insert(mapped);
        }
        mapped
    }

    pub(crate) fn let_id(&mut self, id: LetId) -> LetId {
        if let Some(&mapped) = self.lets.get(&id) {
            return mapped;
        }
        let src = &self.src.prog;
        let pos = self.pos(src.let_pos[id.0 as usize]);
        let mapped = self
            .dst
            .prog
            .add_let(ExprId(u32::MAX), src.let_name(id), pos);
        self.lets.insert(id, mapped);
        self.dst.prog.lets[mapped.0 as usize] = self.expr(src.let_expr(id));
        mapped
    }

    pub(crate) fn comprehension(&mut self, c: &mut Comprehension) {
        c.pos = self.pos(c.pos);
        for clause in &mut c.clauses {
            match clause {
                Clause::Try { pos, binding } => {
                    *pos = self.pos(*pos);
                    if let Some((label, expr)) = binding {
                        *label = self.label(*label);
                        *expr = self.expr(*expr);
                    }
                }
                Clause::For {
                    key,
                    value,
                    src,
                    pos,
                    ..
                } => {
                    *pos = self.pos(*pos);
                    *src = self.expr(*src);
                    *key = key.map(|l| self.label(l));
                    *value = self.label(*value);
                    self.dst
                        .prog
                        .for_vars
                        .extend(key.iter().copied().chain([*value]));
                }
                Clause::If(expr, pos) => {
                    *expr = self.expr(*expr);
                    *pos = self.pos(*pos);
                }
                Clause::Let { label, expr } => {
                    *label = self.label(*label);
                    *expr = self.expr(*expr);
                }
            }
        }
        c.body = self.expr(c.body);
        c.fallback = c.fallback.map(|e| self.expr(e));
    }
}
