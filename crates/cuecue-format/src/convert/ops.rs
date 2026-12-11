//! Operators and other expressions: unary, binary chains, selectors, index, slice, parens and
//! interpolations.

use super::util::{
    HIGHEST_PREC, UNARY_PREC, binary_walk, classify_comments, elem_break, flattens_right,
    is_bracketed_injection_target, is_contiguous_opener, is_line_comment, list_omits_commas,
    list_opener, node_manages_interior_comments, non_trailing_prefix, operators_would_merge,
    precedence, struct_opener, trailing_prefix_comments, unary_interior_comments,
    unary_op_merges_with_operand,
};
use super::{
    COMPACT_OPERATORS, Conv, ENDS_WITH_LINE_COMMENT, INTERIOR_PREFIX, POS_INDEX_AFTER_LBRACK,
    POS_INDEX_BEFORE_RBRACK, POS_PREFIX, POS_TRAILING_MIN, rel_break, rel_break_or,
};
use crate::doc::{
    BARE, COLON, Doc, HARD, LBRACKET, LPAREN, PERIOD, RBRACE, RBRACKET, RPAREN, Row, SPACE,
};
use crate::style::{POS_DOC, has_comment_at, leading_rel_pos};
use crate::tree::{Node, NodeId, RelPos};
use cuecue_syntax::lexer::TokenKind as T;

/// Go's `chainArm`.
#[derive(Clone, Debug)]
pub(crate) struct ChainArm {
    pub(crate) expr: NodeId,
    pub(crate) trailing: Vec<NodeId>,
    pub(crate) interior: Vec<NodeId>,
}

/// Go's `selArm`.
#[derive(Clone, Debug)]
pub(crate) struct SelArm {
    pub(crate) doc: Doc,
    pub(crate) rel: RelPos,
    pub(crate) trailing: Vec<NodeId>,
}

struct ChainRow {
    cell: Doc,
    trailing: Vec<NodeId>,
}

impl Conv<'_, '_> {
    pub(crate) fn unary_expr(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Unary { op, x: operand, .. } = t.node(x) else {
            return None;
        };
        let (op, operand) = (*op, *operand);
        let core = self.expr_core(Some(operand));
        let x_doc = self.wrap_for_precedence(core, operand, UNARY_PREC);
        let mut xs = classify_comments(t, operand);
        let mut inner = unary_interior_comments(t, x);
        inner.extend_from_slice(&xs.doc);
        let op_doc = self.d.lit(op.as_str());
        if !inner.is_empty() {
            xs.doc.clear();
            let mut parts = Vec::with_capacity(inner.len() * 2 + 2);
            for (i, &cg) in inner.iter().enumerate() {
                let sep = if i == 0 && is_line_comment(t, cg) {
                    SPACE
                } else {
                    HARD
                };
                parts.push(Some(sep));
                parts.push(self.comment_group(cg));
            }
            parts.push(Some(HARD));
            parts.push(x_doc);
            let body = self.d.cats_slice(&parts);
            let n = self.d.nest(body);
            let all = self.d.cat(op_doc, n);
            return self.with_comments_slots(operand, all, xs);
        }
        let body = if unary_op_merges_with_operand(t, op, operand) {
            self.d.cats([op_doc, Some(SPACE), x_doc])
        } else {
            self.d.cat(op_doc, x_doc)
        };
        self.with_comments_slots(operand, body, xs)
    }

    pub(crate) fn postfix_expr(&mut self, x: NodeId) -> Doc {
        let Node::Postfix { x: operand, op, .. } = self.t.node(x) else {
            return None;
        };
        let (operand, op) = (*operand, *op);
        let core = self.expr_core(Some(operand));
        let xd = self.wrap_for_precedence(core, operand, HIGHEST_PREC);
        let o = self.d.lit(op.as_str());
        let body = self.d.cat(xd, o);
        self.with_comments(operand, body)
    }

    pub(crate) fn binary_expr(&mut self, x: NodeId) -> Doc {
        let Node::Binary { op, .. } = self.t.node(x) else {
            return None;
        };
        let op = *op;
        let (arms, has_trailing) = self.binary_chain_arms(x);
        if has_trailing && self.chain_aligns(x, &arms) {
            return self.binary_chain_table(x, &arms, None);
        }
        if op == T::Or || op == T::And {
            if arms.len() > 1
                && arms[1..]
                    .iter()
                    .all(|a| is_contiguous_opener(self.t, a.expr))
            {
                return self.binary_expr_prec(x);
            }
            return self.chain_group_arms(x, &arms);
        }
        self.binary_expr_prec(x)
    }

    pub(crate) fn chain_aligns(&self, x: NodeId, arms: &[ChainArm]) -> bool {
        let Node::Binary { op, .. } = self.t.node(x) else {
            return false;
        };
        if *op == T::Or || *op == T::And {
            return true;
        }
        if self.flag(x) & COMPACT_OPERATORS != 0 {
            return false;
        }
        arms.iter()
            .all(|a| a.trailing.iter().all(|&cg| self.t.cg_line(cg)))
    }

    pub(crate) fn binary_chain_table(
        &mut self,
        x: NodeId,
        arms: &[ChainArm],
        field_trailing: Doc,
    ) -> Doc {
        for a in &arms[..arms.len() - 1] {
            self.tails(a.expr, true);
        }
        let Node::Binary { op, .. } = self.t.node(x) else {
            return None;
        };
        if *op == T::Or || *op == T::And {
            self.chain_table_expr(x, arms, field_trailing)
        } else {
            self.arith_chain_table_expr(x, arms, field_trailing)
        }
    }

    pub(crate) fn binary_chain_arms(&mut self, x: NodeId) -> (Vec<ChainArm>, bool) {
        let (mut arms, mut has_trailing) = self.flatten_binary_chain(x);
        for i in 0..arms.len().saturating_sub(1) {
            let mut tail = self.tails(arms[i].expr, false);
            if !tail.is_empty() {
                tail.append(&mut arms[i].trailing);
                arms[i].trailing = tail;
                has_trailing = true;
            }
        }
        (arms, has_trailing)
    }

    /// Go's `tails`; with `lift`, marks the comments as rendered elsewhere.
    pub(crate) fn tails(&mut self, n: NodeId, lift: bool) -> Vec<NodeId> {
        let t = self.t;
        let flags = self.flag(n);
        if flags & ENDS_WITH_LINE_COMMENT == 0 {
            return Vec::new();
        }
        let mut out = match t.node(n) {
            Node::Binary { y, .. } => self.tails(*y, lift),
            Node::Unary { x, .. } | Node::Postfix { x, .. } => self.tails(*x, lift),
            _ => Vec::new(),
        };
        if flags & super::AFTER_COMMENTS_LIFTED != 0 {
            return out;
        }
        let own = out.len();
        let slots = classify_comments(t, n);
        if node_manages_interior_comments(t, n) {
            if flags & INTERIOR_PREFIX == 0 {
                out.extend(trailing_prefix_comments(t, n));
            }
        } else {
            out.extend_from_slice(&slots.prefix);
            out.extend_from_slice(&slots.suffix);
        }
        out.extend_from_slice(&slots.trailing);
        if lift && out.len() > own {
            self.set_flag(n, super::AFTER_COMMENTS_LIFTED);
        }
        out
    }

    fn chain_group_arms(&mut self, x: NodeId, arms: &[ChainArm]) -> Doc {
        let Node::Binary { op, .. } = self.t.node(x) else {
            return None;
        };
        let outer = precedence(*op);
        if arms.len() == 1 {
            return self.arm_doc(&arms[0], outer);
        }
        let op_doc = self.d.lit(&format!(" {}", op.as_str()));
        let f = self.arm_doc(&arms[0], outer);
        let first = self.d.cat(f, op_doc);
        let rest_arms = &arms[1..];
        let mut rest = Vec::with_capacity(rest_arms.len() * 2);
        for (i, arm) in rest_arms.iter().enumerate() {
            let mut elem = self.arm_doc(arm, outer + 1);
            if i + 1 < rest_arms.len() {
                elem = self.d.cat(elem, op_doc);
            }
            rest.push(elem_break(self.t, arm.expr));
            rest.push(elem);
        }
        let chain_breaks = rest_arms
            .iter()
            .any(|a| leading_rel_pos(self.t, a.expr) >= RelPos::Newline);
        let body = self.d.cats_slice(&rest);
        let wrapped = if self.authored(x) && !chain_breaks {
            body
        } else {
            let n = self.d.nest(body);
            Some(self.d.switch_mode(n, body))
        };
        let all = self.d.cat(first, wrapped);
        self.maybe_group(x, all)
    }

    fn flatten_binary_chain(&self, x: NodeId) -> (Vec<ChainArm>, bool) {
        let t = self.t;
        let Node::Binary { op: xop, .. } = t.node(x) else {
            return (Vec::new(), false);
        };
        let xop = *xop;
        let lifted = trailing_prefix_comments(t, x);
        let mut arms: Vec<ChainArm> = Vec::new();
        let mut pending: Vec<NodeId> = Vec::new();
        let mut has_trailing = false;
        // Iterative in-order walk over the left spine and flattened right operands.
        enum W {
            Visit(NodeId, bool, bool),
            Mid(NodeId, bool),
        }
        let mut stack = vec![W::Visit(x, true, false)];
        while let Some(w) = stack.pop() {
            match w {
                W::Visit(e, outermost, right) => {
                    let flat = match t.node(e) {
                        Node::Binary { op, .. } => *op == xop && (!right || flattens_right(t, e)),
                        _ => false,
                    };
                    if !flat {
                        arms.push(ChainArm {
                            expr: e,
                            trailing: Vec::new(),
                            interior: std::mem::take(&mut pending),
                        });
                        continue;
                    }
                    let Node::Binary { x: bx, y: by, .. } = t.node(e) else {
                        continue;
                    };
                    stack.push(W::Visit(*by, false, true));
                    stack.push(W::Mid(e, outermost));
                    stack.push(W::Visit(*bx, false, false));
                }
                W::Mid(bin, outermost) => {
                    let mut trailing = Vec::new();
                    for &cg in t.comments(bin) {
                        let p = t.cg_position(cg);
                        if outermost && lifted.contains(&cg) {
                        } else if p == POS_PREFIX {
                            pending.push(cg);
                        } else if outermost && (p == POS_DOC || p >= POS_TRAILING_MIN) {
                        } else {
                            trailing.push(cg);
                        }
                    }
                    has_trailing |= !trailing.is_empty();
                    if let Some(prev) = arms.last_mut() {
                        prev.trailing.extend(trailing);
                    }
                }
            }
        }
        (arms, has_trailing)
    }

    fn chain_table(&mut self, rows: Vec<ChainRow>, connector: Doc, field_trailing: Doc) -> Doc {
        let mut out = Vec::with_capacity(rows.len());
        let last = rows.len() - 1;
        for (i, r) in rows.into_iter().enumerate() {
            let mut comment = None;
            for cg in r.trailing {
                let g = self.comment_group(cg);
                comment = self.join_lines(comment, g);
            }
            let mut cell0 = r.cell;
            if i < last {
                cell0 = self.d.cat(cell0, connector);
            } else if field_trailing.is_some() {
                comment = self.join_lines(comment, field_trailing);
            }
            let has_comment = comment.is_some();
            if i == 0 {
                let mut raw = cell0;
                if has_comment {
                    raw = self.d.cats([raw, Some(SPACE), comment]);
                }
                out.push(Row {
                    raw,
                    has_comment,
                    ..Row::default()
                });
                continue;
            }
            let mut cells = crate::doc::Cells::of(&[cell0]);
            if has_comment {
                cells.push(comment);
            }
            out.push(Row {
                sep: Some(HARD),
                cells,
                has_comment,
                ..Row::default()
            });
        }
        let tb = self.d.table(out);
        self.d.nest(tb)
    }

    fn chain_table_expr(&mut self, x: NodeId, arms: &[ChainArm], field_trailing: Doc) -> Doc {
        let Node::Binary { op, .. } = self.t.node(x) else {
            return None;
        };
        let op = *op;
        let outer = precedence(op);
        let mut rows = Vec::with_capacity(arms.len());
        for (i, arm) in arms.iter().enumerate() {
            let prec = if i > 0 { outer + 1 } else { outer };
            rows.push(ChainRow {
                cell: self.arm_doc(arm, prec),
                trailing: arm.trailing.clone(),
            });
        }
        let conn = self.d.lit(&format!(" {}", op.as_str()));
        let tb = self.chain_table(rows, conn, field_trailing);
        self.maybe_group(x, tb)
    }

    fn arith_chain_table_expr(&mut self, x: NodeId, arms: &[ChainArm], field_trailing: Doc) -> Doc {
        let Node::Binary { op, .. } = self.t.node(x) else {
            return None;
        };
        let op = *op;
        let co = self.binary_cutoff(x);
        let prec = precedence(op);
        let mut rows = Vec::with_capacity(arms.len());
        for (i, arm) in arms.iter().enumerate() {
            let p = if i == 0 { prec } else { prec + 1 };
            let mut cell = self.binary_operand(arm.expr, p);
            if !arm.interior.is_empty() {
                let mut parts = Vec::with_capacity(arm.interior.len() * 2 + 1);
                for &cg in &arm.interior {
                    parts.push(self.comment_group(cg));
                    parts.push(Some(HARD));
                }
                parts.push(cell);
                cell = self.d.cats_slice(&parts);
            }
            rows.push(ChainRow {
                cell,
                trailing: arm.trailing.clone(),
            });
        }
        let mut conn = self.d.lit(op.as_str());
        if prec < co {
            conn = self.d.cat(Some(SPACE), conn);
        }
        let tb = self.chain_table(rows, conn, field_trailing);
        self.maybe_group(x, tb)
    }

    fn arm_doc(&mut self, a: &ChainArm, outer: i32) -> Doc {
        let e = self.expr(Some(a.expr));
        let body = self.wrap_for_precedence(e, a.expr, outer);
        if a.interior.is_empty() {
            return body;
        }
        if is_bracketed_injection_target(self.t, a.expr) {
            return self.inject_interior_comments(a.expr, &a.interior);
        }
        let mut parts = Vec::with_capacity(a.interior.len() * 2 + 1);
        for &cg in &a.interior {
            parts.push(self.comment_group(cg));
            parts.push(Some(HARD));
        }
        parts.push(body);
        self.d.cats_slice(&parts)
    }

    fn inject_interior_comments(&mut self, x: NodeId, extra: &[NodeId]) -> Doc {
        let t = self.t;
        let (open, body, close, closer_rel) = match t.node(x) {
            Node::Struct { elts, rbrace, .. } => {
                let b = self.decl_slice(elts);
                (Some(struct_opener(t, x)), b, Some(RBRACE), rbrace.rel())
            }
            Node::List {
                elts,
                lbrack,
                rbrack,
                ..
            } => {
                let omit = list_omits_commas(t, elts, *lbrack, *rbrack);
                let rows = self.element_rows(elts, false, false, omit);
                let b = self.d.table(rows);
                (Some(list_opener(t, x)), b, Some(RBRACKET), rbrack.rel())
            }
            _ => return self.expr(Some(x)),
        };
        let inner = self.wrap_interior_comments(body, extra, &[]);
        let mut open_break = Some(HARD);
        let mut close_break = rel_break(closer_rel);
        if extra.first().is_some_and(|&cg| is_line_comment(t, cg)) {
            open_break = Some(SPACE);
            if closer_rel < RelPos::Newline {
                close_break = Some(HARD);
            }
        }
        let c = self.d.cat(open_break, inner);
        let n = self.d.nest(c);
        let all = self.d.cats([open, n, close_break, close]);
        self.maybe_group(x, all)
    }

    fn binary_expr_prec(&mut self, x: NodeId) -> Doc {
        crate::grow(|| self.binary_expr_prec_inner(x))
    }

    fn binary_expr_prec_inner(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Binary {
            x: bx, op, y: by, ..
        } = t.node(x)
        else {
            return None;
        };
        let (bx, op, by) = (*bx, *op, *by);
        let prec = precedence(op);
        let co = self.binary_cutoff(x);
        let lifted = self.tails(bx, true);
        let left = self.binary_operand(bx, prec);
        let right = self.binary_operand(by, prec + 1);
        let op_doc = self.d.lit(op.as_str());
        let maybe_space = if prec < co || operators_would_merge(t, op, by) {
            Some(SPACE)
        } else {
            None
        };
        let slots = classify_comments(t, x);
        let interior = non_trailing_prefix(t, x, slots.prefix.clone());
        let mut op_inline: Vec<Doc> = Vec::new();
        let mut mid_block: Vec<NodeId> = Vec::new();
        for cg in lifted.into_iter().chain(slots.suffix.iter().copied()) {
            if is_line_comment(t, cg) {
                op_inline.push(Some(SPACE));
                op_inline.push(self.comment_group(cg));
            } else {
                mid_block.push(cg);
            }
        }
        let broken_rhs = |this: &mut Self, body: Doc, mid: &[NodeId], op_inline: &[Doc]| -> Doc {
            let mut inner = Vec::with_capacity(mid.len() * 2 + 2);
            inner.push(Some(HARD));
            for &cg in mid {
                inner.push(this.comment_group(cg));
                inner.push(Some(HARD));
            }
            inner.push(body);
            let ic = this.d.cats_slice(&inner);
            let n = this.d.nest(ic);
            let oi = this.d.cats_slice(op_inline);
            this.d.cats([left, maybe_space, op_doc, oi, n])
        };
        if !interior.is_empty() {
            if is_bracketed_injection_target(t, by) {
                let injected = self.inject_interior_comments(by, &interior);
                if !op_inline.is_empty()
                    || !mid_block.is_empty()
                    || leading_rel_pos(t, by) >= RelPos::Newline
                {
                    return broken_rhs(self, injected, &mid_block, &op_inline);
                }
                return self
                    .d
                    .cats([left, maybe_space, op_doc, maybe_space, injected]);
            }
            mid_block.extend(interior);
        }
        if leading_rel_pos(t, by) >= RelPos::Newline
            || !op_inline.is_empty()
            || !mid_block.is_empty()
        {
            return broken_rhs(self, right, &mid_block, &op_inline);
        }
        self.d.cats([left, maybe_space, op_doc, maybe_space, right])
    }

    fn binary_operand(&mut self, e: NodeId, prec: i32) -> Doc {
        if let Node::Binary { op, .. } = self.t.node(e)
            && precedence(*op) >= prec
        {
            return self.binary_expr_prec(e);
        }
        let d = self.expr(Some(e));
        self.wrap_for_precedence(d, e, prec)
    }

    fn binary_cutoff(&self, e: NodeId) -> i32 {
        if self.flag(e) & COMPACT_OPERATORS != 0 {
            return 6;
        }
        let (h6, h7) = binary_walk(self.t, e);
        if h6 && h7 { 7 } else { 8 }
    }

    // ------------------------------------------------------------------
    // Selectors

    pub(crate) fn selector_expr(&mut self, x: NodeId) -> Doc {
        let (arms, has_trailing) = self.flatten_selector_chain(x);
        if has_trailing {
            return self.selector_table_expr(arms, None);
        }
        self.selector_group_arms(&arms)
    }

    pub(crate) fn flatten_selector_chain(&mut self, x: NodeId) -> (Vec<SelArm>, bool) {
        let t = self.t;
        // Collect the chain from the outermost selector inwards.
        let mut sels = Vec::new();
        let mut e = x;
        while let Node::Selector { x: inner, .. } = t.node(e) {
            sels.push(e);
            e = *inner;
        }
        let head_doc = self.expr(Some(e));
        let head = self.wrap_for_precedence(head_doc, e, HIGHEST_PREC);
        let mut arms = vec![SelArm {
            doc: head,
            rel: RelPos::None,
            trailing: Vec::new(),
        }];
        let mut has_trailing = false;
        for &sel in sels.iter().rev() {
            let outermost = sel == x;
            let Node::Selector { sel: label, .. } = t.node(sel) else {
                continue;
            };
            let label = *label;
            let mut trailing = Vec::new();
            for &cg in t.comments(sel) {
                let p = t.cg_position(cg);
                if outermost && (p == POS_DOC || p >= POS_TRAILING_MIN) {
                    continue;
                }
                trailing.push(cg);
            }
            has_trailing |= !trailing.is_empty();
            if let Some(prev) = arms.last_mut() {
                prev.trailing.extend(trailing);
            }
            let mut arm = SelArm {
                doc: self.label(label),
                rel: t.pos(label).rel(),
                trailing: Vec::new(),
            };
            let docs = classify_comments(t, label).doc;
            if !docs.is_empty() {
                let dc = self.doc_comment_block(&docs, RelPos::Newline);
                arm.doc = self.d.cat(dc, arm.doc);
                arm.rel = arm.rel.max(RelPos::Newline);
            }
            arms.push(arm);
        }
        (arms, has_trailing)
    }

    fn selector_group_arms(&mut self, arms: &[SelArm]) -> Doc {
        let first = self.d.cat(arms[0].doc, Some(PERIOD));
        let rest = &arms[1..];
        let mut parts = Vec::with_capacity(rest.len() * 2);
        for (i, arm) in rest.iter().enumerate() {
            parts.push(rel_break_or(arm.rel, None));
            let mut elem = arm.doc;
            if i + 1 < rest.len() {
                elem = self.d.cat(elem, Some(PERIOD));
            }
            parts.push(elem);
        }
        let body = self.d.cats_slice(&parts);
        let n = self.d.nest(body);
        self.d.cat(first, n)
    }

    pub(crate) fn selector_table_expr(&mut self, arms: Vec<SelArm>, field_trailing: Doc) -> Doc {
        let rows = arms
            .into_iter()
            .map(|a| ChainRow {
                cell: a.doc,
                trailing: a.trailing,
            })
            .collect();
        let tb = self.chain_table(rows, Some(PERIOD), field_trailing);
        self.d.group(tb)
    }

    // ------------------------------------------------------------------
    // Index, slice, parens

    pub(crate) fn index_expr(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Index { x: recv, index, .. } = t.node(x) else {
            return None;
        };
        let (recv, index) = (*recv, *index);
        let mut open_break = rel_break(t.pos(index).rel());
        let mut close_break = None;
        let (mut after_open, mut before_close) = (Vec::new(), Vec::new());
        for &cg in t.comments(x) {
            match t.cg_position(cg) {
                POS_INDEX_AFTER_LBRACK => {
                    after_open.push(Some(SPACE));
                    after_open.push(self.comment_group(cg));
                    open_break = Some(HARD);
                }
                POS_INDEX_BEFORE_RBRACK => {
                    let sep = if is_line_comment(t, cg) {
                        Some(SPACE)
                    } else {
                        rel_break_or(t.pos(cg).rel(), Some(HARD))
                    };
                    before_close.push(sep);
                    before_close.push(self.comment_group(cg));
                    close_break = Some(HARD);
                }
                _ => {}
            }
        }
        let r = self.expr(Some(recv));
        let recv_doc = self.wrap_for_precedence(r, recv, HIGHEST_PREC);
        let idx = self.expr(Some(index));
        let ao = self.d.cats_slice(&after_open);
        let bc = self.d.cats_slice(&before_close);
        let inner = self.d.cats([ao, open_break, idx, bc]);
        let n = self.d.nest(inner);
        let all = self
            .d
            .cats([recv_doc, Some(LBRACKET), n, close_break, Some(RBRACKET)]);
        self.maybe_group(x, all)
    }

    pub(crate) fn slice_expr(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Slice {
            x: recv, low, high, ..
        } = t.node(x)
        else {
            return None;
        };
        let (recv, low, high) = (*recv, *low, *high);
        let is_bin =
            |n: Option<NodeId>| n.is_some_and(|n| matches!(t.node(n), Node::Binary { .. }));
        let colon = if self.flag(x) & COMPACT_OPERATORS == 0
            && low.is_some()
            && high.is_some()
            && (is_bin(low) || is_bin(high))
        {
            self.d.cats([Some(SPACE), Some(COLON), Some(SPACE)])
        } else {
            Some(COLON)
        };
        let r = self.expr(Some(recv));
        let recv_doc = self.wrap_for_precedence(r, recv, HIGHEST_PREC);
        let lo = self.expr_after(None, None, low);
        let hi = self.expr_after(None, None, high);
        self.d
            .cats([recv_doc, Some(LBRACKET), lo, colon, hi, Some(RBRACKET)])
    }

    pub(crate) fn paren_expr(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Paren { x: inner, .. } = t.node(x) else {
            return None;
        };
        let inner = *inner;
        if matches!(t.node(inner), Node::Paren { .. }) && t.comments(inner).is_empty() {
            return self.paren_expr(inner);
        }
        if leading_rel_pos(t, inner) >= RelPos::Newline {
            let e = self.expr(Some(inner));
            let c = self.d.cat(Some(HARD), e);
            let n = self.d.nest(c);
            return self.d.cats([Some(LPAREN), n, Some(RPAREN)]);
        }
        let e = self.expr_after(None, None, Some(inner));
        self.d.cats([Some(LPAREN), e, Some(RPAREN)])
    }

    // ------------------------------------------------------------------
    // Interpolation

    pub(crate) fn interpolation(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Interpolation { elts } = t.node(x) else {
            return None;
        };
        let str_lit = |e: NodeId| match t.node(e) {
            Node::BasicLit {
                kind: T::String,
                value,
                ..
            } => Some(t.text(*value)),
            _ => None,
        };
        let multi = elts
            .iter()
            .any(|&e| str_lit(e).is_some_and(|v| v.contains('\n')));
        let has_comments = elts.iter().any(|&e| !t.comments(e).is_empty());
        if !multi && !has_comments {
            let mut out = None;
            for &e in elts {
                let d = match str_lit(e) {
                    Some(v) => self.d.lit(v),
                    None => self.expr(Some(e)),
                };
                out = self.d.cat(out, d);
            }
            return out;
        }
        self.multi_line_interpolation(x, multi)
    }

    #[allow(clippy::too_many_lines)]
    fn multi_line_interpolation(&mut self, x: NodeId, multi: bool) -> Doc {
        let t = self.t;
        let Node::Interpolation { elts } = t.node(x) else {
            return None;
        };
        let strip = match (elts.first(), elts.last()) {
            (Some(&f), Some(&l)) => {
                let s = |e: NodeId| match t.node(e) {
                    Node::BasicLit { value, .. } => t.text(*value),
                    _ => "",
                };
                super::quote_info(s(f), s(l)).map_or("", |(_, ws)| ws)
            }
            _ => "",
        };
        struct St {
            opener: Vec<Doc>,
            body: Vec<Doc>,
            interp: Vec<Doc>,
            in_body: bool,
            in_interp: bool,
            interp_leading_break: bool,
        }
        let mut st = St {
            opener: Vec::new(),
            body: Vec::new(),
            interp: Vec::new(),
            in_body: false,
            in_interp: false,
            interp_leading_break: false,
        };
        fn emit(st: &mut St, d: Doc) {
            if !st.in_body {
                st.opener.push(d);
            } else if st.in_interp {
                st.interp.push(d);
            } else {
                st.body.push(d);
            }
        }
        fn emit_break(st: &mut St, br: Doc) {
            st.in_body = true;
            if st.in_interp {
                if st.interp.is_empty() {
                    st.interp_leading_break = true;
                }
                st.interp.push(br);
            } else {
                st.body.push(br);
            }
        }
        let close_interp = |this: &mut Self, st: &mut St| {
            if !st.in_interp {
                return;
            }
            let mut d = this.d.cats_slice(&st.interp);
            if st.interp_leading_break {
                d = this.d.nest(d);
            }
            st.body.push(d);
            st.interp.clear();
            st.in_interp = false;
            st.interp_leading_break = false;
        };
        let mut force_break = false;
        for (idx, &e) in elts.iter().enumerate() {
            let lit = match t.node(e) {
                Node::BasicLit {
                    kind: T::String,
                    value,
                    ..
                } => Some(t.text(*value)),
                _ => None,
            };
            let (mut before, mut after) = (Vec::new(), Vec::new());
            if lit.is_some() {
                for &cg in t.comments(e) {
                    if t.cg_position(cg) <= POS_PREFIX {
                        before.push(cg);
                    } else {
                        after.push(cg);
                    }
                }
            }
            for &cg in &before {
                let g = self.comment_group(cg);
                let d = self.d.cat(Some(SPACE), g);
                emit(&mut st, d);
            }
            if lit.is_some() {
                close_interp(self, &mut st);
            }
            if idx > 0 {
                let mut br = rel_break_or(t.pos(e).rel(), None);
                if br.is_none()
                    && (force_break
                        || !before.is_empty()
                        || (lit.is_none() && has_comment_at(t, e, POS_DOC)))
                {
                    br = Some(HARD);
                }
                if br.is_some() {
                    emit_break(&mut st, br);
                }
            }
            if let Some(v) = lit {
                for (i, line) in v.split('\n').enumerate() {
                    let mut line = line;
                    if i > 0 {
                        match line.strip_prefix(strip) {
                            Some(rest) if !strip.is_empty() => {
                                emit_break(&mut st, Some(HARD));
                                line = rest;
                            }
                            _ => emit_break(&mut st, Some(BARE)),
                        }
                    }
                    if line.is_empty() {
                        continue;
                    }
                    let l = self.d.lit(line);
                    emit(&mut st, l);
                }
            } else {
                let d = self.expr(Some(e));
                emit(&mut st, d);
            }
            for &cg in &after {
                let g = self.comment_group(cg);
                let d = self.d.cat(Some(SPACE), g);
                emit(&mut st, d);
            }
            force_break = !after.is_empty();
            if lit.is_some() && idx + 1 < elts.len() {
                st.in_interp = true;
            }
        }
        let opener = self.d.cats_slice(&st.opener);
        if !st.in_body {
            return opener;
        }
        close_interp(self, &mut st);
        let body = self.d.cats_slice(&st.body);
        if !multi {
            return self.d.cat(opener, body);
        }
        let n = self.d.nest(body);
        self.d.cat(opener, n)
    }
}
