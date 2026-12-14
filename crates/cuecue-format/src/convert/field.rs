//! Fields, comprehensions and imports.

use super::util::{
    braceless_chain_collapsible, classify_comments, comprehension_clause_comments,
    import_decl_parenthesised, is_leaf_lit_value, is_line_comment, partition_import_comments,
    partition_line_comments, val_needs_leading_break,
};
use super::{Conv, ENDS_WITH_LINE_COMMENT, Slots, ident_name, rel_break_or};
use crate::doc::{
    BLANK_LINE, BREAK_OR_COMMA, BREAK_OR_EMPTY, BREAK_OR_SPACE, COLON, COMMA, COMMA_SPACE, Doc,
    EQUALS_SPACE, FOR, FOR_SPACE, HARD, IN_SPACE, RPAREN, Row, SPACE, SPACE_EQUALS, SWITCH_HARD,
};
use crate::style::{POS_DOC, has_comment_at, leading_rel_pos};
use crate::tree::{Constraint, Node, NodeId, RelPos};

impl Conv<'_, '_> {
    pub(crate) fn comprehension(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Comprehension {
            clauses,
            value,
            fallback,
        } = t.node(x)
        else {
            return None;
        };
        let mut parts = Vec::with_capacity(clauses.len() + 3);
        let mut prev_ends = false;
        let after = comprehension_clause_comments(t, x);
        for (i, &clause) in clauses.iter().enumerate() {
            let extra: &[NodeId] = after.as_ref().map_or(&[], |a| a[i].as_slice());
            let c = self.clause(clause);
            let mut cd = self.with_comments(clause, c);
            for &cg in extra {
                let sep = if is_line_comment(t, cg) { SPACE } else { HARD };
                let g = self.comment_group(cg);
                cd = self.d.cats([cd, Some(sep), g]);
            }
            if i > 0 {
                let inline = if has_comment_at(t, clause, POS_DOC) || prev_ends {
                    Some(HARD)
                } else {
                    Some(SPACE)
                };
                let sep = rel_break_or(leading_rel_pos(t, clause), inline);
                cd = self.d.cat(sep, cd);
            }
            parts.push(cd);
            prev_ends = self.flag(clause) & ENDS_WITH_LINE_COMMENT != 0 || !extra.is_empty();
        }
        let forced = leading_rel_pos(t, *value) >= RelPos::Newline;
        parts.push(Some(if forced || prev_ends { HARD } else { SPACE }));
        parts.push(self.expr(Some(*value)));
        prev_ends = self.flag(*value) & ENDS_WITH_LINE_COMMENT != 0;
        if let Some(fb) = fallback {
            let lead = Some(if prev_ends { HARD } else { SPACE });
            let kw = if clauses.len() == 1
                && matches!(t.node(clauses[0]), Node::If { .. } | Node::Try { .. })
            {
                "else"
            } else {
                "otherwise"
            };
            let k = self.d.lit(kw);
            let body = match t.node(*fb) {
                Node::Fallback { body, .. } => self.expr(Some(*body)),
                _ => None,
            };
            parts.push(self.d.cats([lead, k, Some(SPACE), body]));
        }
        self.d.cats_slice(&parts)
    }

    fn clause(&mut self, cl: NodeId) -> Doc {
        let t = self.t;
        match t.node(cl) {
            Node::For { .. } => self.for_clause(cl),
            Node::If { cond, .. } => {
                let k = self.d.lit("if ");
                let c = self.expr(Some(*cond));
                self.d.cat(k, c)
            }
            Node::Let { .. } => self.let_clause(cl),
            Node::Try { ident, expr, .. } => match ident {
                Some(i) => {
                    let k = self.d.lit("try ");
                    let n = self.d.lit(ident_name(t, *i));
                    let e = self.expr(*expr);
                    self.d.cats([k, n, Some(EQUALS_SPACE), e])
                }
                None => self.d.lit("try"),
            },
            _ => None,
        }
    }

    pub(crate) fn let_clause(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Let { ident, expr, .. } = t.node(x) else {
            return None;
        };
        let k = self.d.lit("let ");
        let n = self.d.lit(ident_name(t, *ident));
        let e = self.expr_after(Some(SPACE_EQUALS), Some(EQUALS_SPACE), Some(*expr));
        self.d.cats([k, n, e])
    }

    fn for_clause(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::For {
            key, value, source, ..
        } = t.node(x)
        else {
            return None;
        };
        let mut tail = Vec::new();
        let mut ident = |this: &mut Self, tok: Doc, tok_sep: Doc, id: NodeId| -> Doc {
            let slots = classify_comments(t, id);
            tail.extend(slots.non_doc());
            let name = this.d.lit(ident_name(t, id));
            let d = this.with_comments_slots(
                id,
                name,
                Slots {
                    doc: slots.doc,
                    ..Slots::default()
                },
            );
            this.doc_after(tok, tok_sep, id, d)
        };
        let (mut tok, mut tok_sep) = (Some(FOR), Some(FOR_SPACE));
        let mut k = None;
        if let Some(key) = key {
            k = ident(self, tok, tok_sep, *key);
            tok = Some(COMMA);
            tok_sep = Some(COMMA_SPACE);
        }
        let v = ident(self, tok, tok_sep, *value);
        let s = self.expr(Some(*source));
        let d = self.d.cats([k, v, Some(IN_SPACE), s]);
        self.with_comments_slots(
            x,
            d,
            Slots {
                trailing: tail,
                ..Slots::default()
            },
        )
    }

    pub(crate) fn field(&mut self, f: NodeId) -> Doc {
        let t = self.t;
        let Node::Field(fd) = t.node(f) else {
            return None;
        };
        let slots = classify_comments(t, f);
        let mut key = self.field_key(f);
        let mut pre_val = if fd.value.is_some_and(|v| has_comment_at(t, v, POS_DOC))
            || val_needs_leading_break(t, fd.value)
            || !slots.suffix.is_empty()
        {
            Some(HARD)
        } else {
            None
        };
        for &cg in &slots.suffix {
            let cd = self.comment_group(cg);
            if is_line_comment(t, cg) {
                let s = self.comment_sep(cg, cd);
                key = self.d.cat(key, s);
            } else {
                pre_val = self.d.cats([pre_val, cd, Some(HARD)]);
            }
        }
        let val = self.field_val_doc(f, pre_val);
        let mut parts = Vec::new();
        for &cg in &slots.doc {
            parts.push(self.comment_group(cg));
            parts.push(Some(HARD));
        }
        let body = if pre_val.is_none() {
            self.d.cats([key, Some(SPACE), val])
        } else {
            self.d.cat(key, val)
        };
        parts.push(body);
        for &cg in &slots.trailing {
            let g = self.comment_group(cg);
            parts.push(self.comment_sep(cg, g));
            parts.push(Some(SWITCH_HARD));
        }
        self.d.cats_slice(&parts)
    }

    /// Go's `fieldRow`.
    #[allow(clippy::too_many_lines)]
    /// Pushes the rows for the field chain `self.chains[base..base + len]` onto `rows` and
    /// returns the comments to print after them.
    pub(crate) fn field_row(
        &mut self,
        base: usize,
        len: usize,
        rows: &mut Vec<Row>,
    ) -> Vec<NodeId> {
        let t = self.t;
        let head = self.chains[base];
        let leaf = self.chains[base + len - 1];
        let Node::Field(lf) = t.node(leaf) else {
            rows.push(Row::default());
            return Vec::new();
        };
        let slots = classify_comments(t, head);
        let mut line_docs: Vec<Doc> = Vec::new();
        let mut fallback: Doc = None;
        let mut trailing_comments = Vec::new();
        let mut has_comment = !slots.suffix.is_empty();
        for &cg in &slots.trailing {
            has_comment = true;
            let cd = self.comment_group(cg);
            let rel = t.pos(cg).rel();
            if t.cg_line(cg) || (rel == RelPos::Newline && !line_docs.is_empty()) {
                line_docs.push(cd);
            } else if t.pos(cg).is_newline() {
                trailing_comments.push(cg);
            } else {
                fallback = self.join_lines(fallback, cd);
            }
        }
        let mut leaf_slots = Slots::default();
        let mut leaf_filtered = false;
        if is_leaf_lit_value(t, lf.value)
            && let Some(v) = lf.value
        {
            leaf_slots = classify_comments(t, v);
            let (lifted, kept) = partition_line_comments(t, &leaf_slots);
            if lifted.any() {
                leaf_slots = kept;
                leaf_filtered = true;
                for cg in lifted.all() {
                    has_comment = true;
                    line_docs.push(self.comment_group(cg));
                }
            }
        }
        let mut tdocs: Vec<Doc> = Vec::new();
        if line_docs.len() >= 2 {
            tdocs.extend_from_slice(&line_docs);
            if fallback.is_some() {
                let i = tdocs.len() - 1;
                tdocs[i] = self.join_lines(tdocs[i], fallback);
            }
        } else if line_docs.len() == 1 || fallback.is_some() {
            let mut combined = line_docs.first().copied().flatten();
            if fallback.is_some() {
                combined = self.join_lines(combined, fallback);
            }
            tdocs.push(combined);
        }
        let doc_comment = self.doc_comment_block(&slots.doc, t.pos(head).rel());
        let value = lf.value;
        let attrs = lf.attrs.clone();
        let is_bin =
            !tdocs.is_empty() && value.is_some_and(|v| matches!(t.node(v), Node::Binary { .. }));
        let is_sel =
            !tdocs.is_empty() && value.is_some_and(|v| matches!(t.node(v), Node::Selector { .. }));
        let mut val_doc;
        let mut attrs_doc = None;
        let join_trailing = |this: &mut Self, tdocs: &mut Vec<Doc>| -> Doc {
            let mut c = None;
            for d in tdocs.drain(..) {
                c = this.join_lines(c, d);
            }
            c
        };
        let mut handled = false;
        val_doc = None;
        if let (true, Some(v)) = (is_bin, value) {
            let (arms, ht) = self.binary_chain_arms(v);
            if ht && self.chain_aligns(v, &arms) {
                let jt = join_trailing(self, &mut tdocs);
                let tb = self.binary_chain_table(v, &arms, jt);
                val_doc = self.append_attrs(tb, &attrs);
                handled = true;
            }
        }
        if !handled && let (true, Some(v)) = (is_sel, value) {
            let (arms, ht) = self.flatten_selector_chain(v);
            if ht {
                let jt = join_trailing(self, &mut tdocs);
                let tb = self.selector_table_expr(arms, jt);
                val_doc = self.append_attrs(tb, &attrs);
                handled = true;
            }
        }
        if !handled {
            if leaf_filtered {
                let v = value.unwrap_or(leaf);
                let core = self.expr_core(Some(v));
                val_doc = self.with_comments_slots(v, core, leaf_slots);
            } else {
                val_doc = self.expr(value);
            }
            attrs_doc = self.attrs_spaced(&attrs);
        }
        for &cg in &slots.suffix {
            let g = self.comment_group(cg);
            let s = self.comment_sep(cg, g);
            val_doc = self.d.cat(s, val_doc);
        }
        let mut merged = if len > 1 && !self.d.can_break(val_doc) {
            val_doc
        } else {
            None
        };
        let mut key: Doc = None;
        for i in (base..base + len).rev() {
            let f = self.chains[i];
            let fk = self.field_key(f);
            if key.is_none() {
                key = fk;
            } else {
                let c = self.d.cat(Some(BREAK_OR_SPACE), key);
                let n = self.d.nest(c);
                let k = self.d.cat(fk, n);
                key = self.d.group(k);
            }
            if merged.is_some() {
                let c = self.d.cat(Some(BREAK_OR_SPACE), merged);
                let n = self.d.nest(c);
                let k = self.d.cat(fk, n);
                merged = self.d.group(k);
            }
        }
        let first_trailing = tdocs.first().copied().flatten();
        let mut cells = crate::doc::Cells::of(&[key, val_doc]);
        if attrs_doc.is_some() || first_trailing.is_some() {
            cells.push(attrs_doc);
            if first_trailing.is_some() {
                cells.push(first_trailing);
            }
        }
        let ncells = cells.len();
        rows.push(Row {
            doc_comment,
            cells,
            has_comment,
            allow_row_break: true,
            merged_first_cell: merged,
            ..Row::default()
        });
        if first_trailing.is_some() {
            for &d in tdocs.iter().skip(1) {
                let mut cont = crate::doc::Cells::none(ncells);
                cont[ncells - 1] = d;
                rows.push(Row {
                    sep: Some(HARD),
                    cells: cont,
                    has_comment: true,
                    allow_row_break: true,
                    ..Row::default()
                });
            }
        }
        trailing_comments
    }

    fn field_key(&mut self, f: NodeId) -> Doc {
        let Node::Field(fd) = self.t.node(f) else {
            return None;
        };
        let mut key = fd.label.and_then(|l| self.label(l));
        if let Some(a) = fd.alias {
            let pa = self.postfix_alias(a);
            key = self.d.cat(key, pa);
        }
        if fd.constraint != Constraint::None {
            let c = self.d.lit(fd.constraint.as_str());
            key = self.d.cat(key, c);
        }
        self.d.cat_fresh(key, Some(COLON))
    }

    fn field_val_doc(&mut self, f: NodeId, pre_val: Doc) -> Doc {
        let t = self.t;
        let Node::Field(fd) = t.node(f) else {
            return None;
        };
        let v = if fd.attrs.is_empty() {
            self.field_val_expr(fd.value)
        } else {
            self.expr(fd.value)
        };
        let val = self.append_attrs(v, &fd.attrs);
        if pre_val.is_none() {
            return val;
        }
        if braceless_chain_collapsible(t, fd.value)
            && !fd.value.is_some_and(|v| has_comment_at(t, v, POS_DOC))
            && !val_needs_leading_break(t, fd.value)
        {
            self.d.cat(pre_val, val)
        } else {
            let c = self.d.cat(pre_val, val);
            self.d.nest(c)
        }
    }

    fn field_val_expr(&mut self, v: Option<NodeId>) -> Doc {
        if !braceless_chain_collapsible(self.t, v) {
            return self.expr(v);
        }
        match v.map(|v| self.t.node(v)) {
            Some(Node::Struct { elts, .. }) => self.decl_slice(elts),
            _ => None,
        }
    }

    pub(crate) fn postfix_alias(&mut self, a: NodeId) -> Doc {
        let t = self.t;
        let Node::PostfixAlias { label, field, .. } = t.node(a) else {
            return None;
        };
        let open = self.d.lit("~(");
        let f = self.d.lit(ident_name(t, *field));
        match label {
            None => self.d.cats([open, f, Some(RPAREN)]),
            Some(l) => {
                let l = self.d.lit(ident_name(t, *l));
                self.d.cats([open, l, Some(COMMA), f, Some(RPAREN)])
            }
        }
    }

    pub(crate) fn append_attrs(&mut self, mut val: Doc, attrs: &[NodeId]) -> Doc {
        for &a in attrs {
            if let Node::Attribute { text, .. } = self.t.node(a) {
                let l = self.d.lit(self.t.text(*text));
                val = self.d.cats([val, Some(SPACE), l]);
            }
        }
        val
    }

    fn attrs_spaced(&mut self, attrs: &[NodeId]) -> Doc {
        let mut out = None;
        for (i, &a) in attrs.iter().enumerate() {
            if i > 0 {
                out = self.d.cat(out, Some(SPACE));
            }
            if let Node::Attribute { text, .. } = self.t.node(a) {
                let l = self.d.lit(self.t.text(*text));
                out = self.d.cat(out, l);
            }
        }
        out
    }

    // ------------------------------------------------------------------
    // Imports

    pub(crate) fn import_decl(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::ImportDecl { specs, rparen, .. } = t.node(x) else {
            return None;
        };
        if specs.is_empty() {
            return None;
        }
        if !import_decl_parenthesised(t, x) {
            let s = specs[0];
            let k = self.d.lit("import ");
            let sd = self.import_spec(s);
            let body = self.d.cat(k, sd);
            return self.with_comments(s, body);
        }
        let comments = partition_import_comments(t, x);
        let mut parts = Vec::new();
        for &cg in &comments.after_lparen {
            let g = self.comment_group(cg);
            parts.push(self.comment_sep(cg, g));
        }
        let mut rows: Vec<Row> = Vec::new();
        for (i, &s) in specs.iter().enumerate() {
            let flat = if i == 0 {
                BREAK_OR_EMPTY
            } else {
                BREAK_OR_COMMA
            };
            let mut r = self.import_spec_row(s);
            r.sep = rel_break_or(leading_rel_pos(t, s), Some(flat));
            if !rows.is_empty() && (r.sep == Some(BLANK_LINE) || r.doc_comment.is_some()) {
                let sep = rows[0].sep;
                parts.push(sep);
                let tb = self.d.table(std::mem::take(&mut rows));
                parts.push(tb);
            }
            rows.push(r);
        }
        if !rows.is_empty() {
            parts.push(rows[0].sep);
            let tb = self.d.table(rows);
            parts.push(tb);
        }
        for &cg in &comments.before_rparen {
            let g = self.comment_group(cg);
            parts.push(self.comment_sep(cg, g));
        }
        let close_break = rel_break_or(rparen.rel(), Some(BREAK_OR_EMPTY));
        let mut open = self.d.lit("import (");
        if !comments.lparen_line.is_empty()
            || !comments.after_lparen.is_empty()
            || !comments.before_rparen.is_empty()
        {
            let mut op = vec![open];
            for &cg in &comments.lparen_line {
                op.push(Some(SPACE));
                op.push(self.comment_group(cg));
            }
            op.push(Some(SWITCH_HARD));
            open = self.d.cats_slice(&op);
        }
        let body = self.d.cats_slice(&parts);
        let n = self.d.nest(body);
        let all = self.d.cats([open, n, close_break, Some(RPAREN)]);
        self.d.group(all)
    }

    fn import_spec_row(&mut self, s: NodeId) -> Row {
        let t = self.t;
        let slots = classify_comments(t, s);
        let spec = self.import_spec(s);
        let mut trailing = None;
        let mut unusual = !slots.prefix.is_empty();
        for &cg in slots.suffix.iter().chain(&slots.trailing) {
            if t.cg_line(cg) || !t.pos(cg).is_newline() {
                let g = self.comment_group(cg);
                trailing = self.join_lines(trailing, g);
            } else {
                unusual = true;
            }
        }
        if unusual {
            return Row {
                raw: self.with_comments(s, spec),
                ..Row::default()
            };
        }
        let mut cells = crate::doc::Cells::of(&[spec]);
        let has_comment = trailing.is_some();
        if has_comment {
            cells.push(trailing);
        }
        Row {
            cells,
            doc_comment: self.doc_comment_block(&slots.doc, t.pos(s).rel()),
            has_comment,
            ..Row::default()
        }
    }

    fn import_spec(&mut self, s: NodeId) -> Doc {
        let t = self.t;
        let Node::ImportSpec { name, path } = t.node(s) else {
            return None;
        };
        let p = match t.node(*path) {
            Node::BasicLit { value, .. } => self.d.lit(t.text(*value)),
            _ => None,
        };
        match name {
            Some(n) => {
                let n = self.d.lit(ident_name(t, *n));
                self.d.cats([n, Some(SPACE), p])
            }
            None => p,
        }
    }
}
