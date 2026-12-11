//! Bracketed constructs: structs, lists, calls and function literals (Go's `bracketedLayout`).

use super::util::{
    HIGHEST_PREC, all_brackets_lack_rel_pos, any_has_doc_comment, any_has_post_comment,
    brackets_lack_rel_pos, classify_comments, close_break_doc, elem_break,
    has_line_leading_comment, is_contiguous_opener, is_line_comment, list_omits_commas,
    list_opener, needs_parens, no_elem_has_newline, node_ends_with_line_comment,
    node_is_contiguous_opener, node_manages_interior_comments, non_trailing_prefix, open_break_doc,
    struct_opener, trailing_prefix_comments,
};
use super::{
    Conv, ENDS_WITH_LINE_COMMENT, INTERIOR_PREFIX, IS_AUTHORED, POS_DOC, Slots, rel_break_or,
};
use crate::doc::{
    BLANK_LINE, BREAK_OR_COMMA, BREAK_OR_SPACE, COLON, COMMA, COMMA_SPACE, COMMA_WHEN_BROKEN, Doc,
    ELLIPSIS, EQUALS, HARD, LPAREN, RBRACE, RBRACKET, RPAREN, Row, SPACE,
};
use crate::style::{first_comment_at, has_comment_at, leading_rel_pos};
use crate::tree::{Constraint, Node, NodeId, Pos, RelPos};

/// A bracket body: a finished doc, or table rows plus interior comments still to wrap.
pub(super) enum Body {
    Doc(Doc),
    Rows(Vec<Row>, Vec<NodeId>, Vec<NodeId>),
}

pub(super) struct Layout {
    node: NodeId,
    open_prefix: Doc,
    open: Doc,
    close: Doc,
    opener_rel: RelPos,
    closer_rel: RelPos,
    first: Option<NodeId>,
    num: usize,
    has_interior: bool,
    any_doc: bool,
    any_post: bool,
    same_line_open: bool,
    no_elem_newline: bool,
    line_header: bool,
    force_open_break: bool,
    allows_trailing_comma: bool,
    body: Body,
}

impl Layout {
    fn new(node: NodeId, open: Doc, close: Doc) -> Self {
        Layout {
            node,
            open_prefix: None,
            open,
            close,
            opener_rel: RelPos::None,
            closer_rel: RelPos::None,
            first: None,
            num: 0,
            has_interior: false,
            any_doc: false,
            any_post: false,
            same_line_open: false,
            no_elem_newline: false,
            line_header: false,
            force_open_break: false,
            allows_trailing_comma: false,
            body: Body::Doc(None),
        }
    }
}

#[derive(Default)]
pub(super) struct Policy {
    hug_first: bool,
    hug_last: bool,
    share_indent: bool,
    want_trailing_comma: bool,
    open_break: Doc,
    close_break: Doc,
    use_body_shape: bool,
}

impl Conv<'_, '_> {
    pub(crate) fn struct_lit(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Struct {
            elts,
            lbrace,
            rbrace,
            ..
        } = t.node(x)
        else {
            return None;
        };
        let elems = elts.as_slice();
        let (first, last) = (elems.first().copied(), elems.last().copied());
        let mut slots = classify_comments(t, x);
        if !slots.prefix.is_empty() && self.flag(x) & INTERIOR_PREFIX == 0 {
            slots.prefix = non_trailing_prefix(t, x, std::mem::take(&mut slots.prefix));
        }
        let has_interior = slots.has_interior();
        let open = Some(struct_opener(t, x));
        if elems.is_empty() && !has_interior {
            return self.d.cat(open, Some(RBRACE));
        }
        if elems.len() == 1
            && !has_interior
            && !matches!(t.node(elems[0]), Node::Field(_))
            && self.should_hug(elems[0])
        {
            let d = self.decl(elems[0]);
            return self.d.cats([open, d, Some(RBRACE)]);
        }
        let body = self.decl_slice(elems);
        let inner = self.wrap_interior_comments(body, &slots.prefix, &slots.suffix);
        let mut closer_rel = rbrace.rel();
        let mut force_open_break = false;
        if let Some(l) = last
            && closer_rel < RelPos::Newline
            && self.flag(l) & ENDS_WITH_LINE_COMMENT != 0
        {
            force_open_break = closer_rel == RelPos::None;
            closer_rel = RelPos::Newline;
        }
        let mut b = Layout::new(x, open, Some(RBRACE));
        b.opener_rel = lbrace.rel();
        b.closer_rel = closer_rel;
        b.first = first;
        b.num = elems.len();
        b.has_interior = has_interior;
        b.any_doc = any_has_doc_comment(t, elems);
        b.any_post = any_has_post_comment(t, elems);
        b.same_line_open = self.has_same_line_opener(elems, elems);
        b.no_elem_newline = no_elem_has_newline(t, elems);
        b.line_header = has_line_leading_comment(t, &slots.prefix, first);
        b.force_open_break = force_open_break;
        b.body = Body::Doc(inner);
        let p = self.compute_policy(&b);
        self.apply_bracketed(b, &p)
    }

    pub(crate) fn list_lit(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::List {
            elts,
            lbrack,
            rbrack,
            ..
        } = t.node(x)
        else {
            return None;
        };
        let elems = elts.as_slice();
        let (first, last) = (elems.first().copied(), elems.last().copied());
        let mut slots = classify_comments(t, x);
        slots.prefix = non_trailing_prefix(t, x, std::mem::take(&mut slots.prefix));
        let has_interior = slots.has_interior();
        let open = Some(list_opener(t, x));
        if elems.is_empty() && !has_interior {
            return self.d.cat(open, Some(RBRACKET));
        }
        if elems.len() == 1 && !has_interior && self.should_hug(elems[0]) {
            let e = self.expr(Some(elems[0]));
            return self.d.cats([open, e, Some(RBRACKET)]);
        }
        let omit = list_omits_commas(t, elems, *lbrack, *rbrack);
        let mut closer_rel = rbrack.rel();
        if let Some(l) = last
            && closer_rel < RelPos::Newline
            && self.row_ends_with_comment(l)
        {
            closer_rel = RelPos::Newline;
        }
        let mut b = Layout::new(x, open, Some(RBRACKET));
        b.opener_rel = lbrack.rel();
        b.closer_rel = closer_rel;
        b.first = first;
        b.num = elems.len();
        b.has_interior = has_interior;
        b.any_doc = any_has_doc_comment(t, elems);
        b.any_post = any_has_post_comment(t, elems);
        b.same_line_open = self.has_same_line_opener(elems, elems);
        b.no_elem_newline = no_elem_has_newline(t, elems);
        b.line_header = has_line_leading_comment(t, &slots.prefix, first);
        b.allows_trailing_comma = !omit;
        let mut p = self.compute_policy(&b);
        let ubs = !has_interior && !b.any_doc && !b.any_post && all_brackets_lack_rel_pos(t, elems);
        if ubs {
            p.want_trailing_comma = false;
        }
        p.use_body_shape = ubs;
        let rows = self.element_rows(elems, p.want_trailing_comma, ubs, omit);
        b.body = Body::Rows(rows, slots.prefix, slots.suffix);
        self.apply_bracketed(b, &p)
    }

    pub(crate) fn has_same_line_opener(&self, leads: &[NodeId], values: &[NodeId]) -> bool {
        for (i, &e) in values.iter().enumerate() {
            if leading_rel_pos(self.t, leads[i]) >= RelPos::Newline {
                return false;
            }
            if node_is_contiguous_opener(self.t, e) && self.has_newline_in_subtree(Some(e)) {
                return true;
            }
        }
        false
    }

    pub(crate) fn row_ends_with_comment(&self, e: NodeId) -> bool {
        self.flag(e) & ENDS_WITH_LINE_COMMENT != 0
            || !trailing_prefix_comments(self.t, e).is_empty()
    }

    fn compute_policy(&self, b: &Layout) -> Policy {
        let t = self.t;
        let hug_permitted = !b.has_interior && !b.any_doc && !b.any_post;
        let sole = hug_permitted && b.num == 1;
        let (mut hug_first, mut hug_last) = (false, false);
        if let Some(f) = b.first
            && sole
            && node_is_contiguous_opener(t, f)
        {
            hug_first = !t.pos(f).is_newline();
            hug_last = b.closer_rel < RelPos::Newline;
        }
        let force_open = b.force_open_break
            || b.first.is_some_and(|f| {
                matches!(t.node(f), Node::Field(_)) && self.has_newline_in_subtree(Some(f))
            });
        let infinite = self.flag(b.node) & IS_AUTHORED != 0;
        let share_permitted = !b.has_interior && !b.any_doc;
        let share_indent = infinite
            && share_permitted
            && !hug_first
            && !force_open
            && (b.same_line_open || b.no_elem_newline);
        let lead = b.first.map_or(b.opener_rel, |f| leading_rel_pos(t, f));
        let open_breaks = b.line_header || b.has_interior || lead >= RelPos::Newline || force_open;
        let force_close = open_breaks || b.closer_rel >= RelPos::Newline;
        let want_trailing_comma =
            b.allows_trailing_comma && !hug_last && (force_close || !self.authored(b.node));
        Policy {
            hug_first,
            hug_last,
            share_indent,
            want_trailing_comma,
            open_break: open_break_doc(b.line_header, b.has_interior, force_open, lead),
            close_break: close_break_doc(b.closer_rel, force_close),
            use_body_shape: false,
        }
    }

    fn body_doc(&mut self, body: Body) -> Doc {
        match body {
            Body::Doc(d) => d,
            Body::Rows(rows, prefix, suffix) => {
                let tb = self.d.table(rows);
                self.wrap_interior_comments(tb, &prefix, &suffix)
            }
        }
    }

    fn shared_indent_body(&mut self, mut rows: Vec<Row>) -> Doc {
        for i in 1..rows.len() {
            let r = &rows[i];
            if !r.opener && (r.sep == Some(HARD) || r.sep == Some(BLANK_LINE)) {
                let tail = rows.split_off(i);
                let sep = tail[0].sep;
                let head = self.d.table(rows);
                let rest = self.d.table(tail);
                let inner = self.d.cat(sep, rest);
                let n = self.d.nest(inner);
                return self.d.cat(head, n);
            }
        }
        self.d.table(rows)
    }

    fn apply_bracketed(&mut self, b: Layout, p: &Policy) -> Doc {
        if p.use_body_shape {
            let tc = if b.allows_trailing_comma {
                Some(COMMA)
            } else {
                None
            };
            let inner = self.body_doc(b.body);
            let bs = self.d.body_shape(inner, tc);
            let all = self.d.cats([b.open_prefix, b.open, bs, b.close]);
            return self.maybe_group(b.node, all);
        }
        let inner = if p.hug_first {
            self.body_doc(b.body)
        } else if p.share_indent {
            let body = match b.body {
                Body::Rows(rows, ..) => self.shared_indent_body(rows),
                Body::Doc(d) => d,
            };
            self.d.cat(p.open_break, body)
        } else {
            let body = self.body_doc(b.body);
            let c = self.d.cat(p.open_break, body);
            self.d.nest(c)
        };
        let close_break = if p.hug_last { None } else { p.close_break };
        let all = self
            .d
            .cats([b.open_prefix, b.open, inner, close_break, b.close]);
        self.maybe_group(b.node, all)
    }

    pub(crate) fn element_rows(
        &mut self,
        elems: &[NodeId],
        trailing_comma: bool,
        wrap_linked: bool,
        omit_commas: bool,
    ) -> Vec<Row> {
        let t = self.t;
        let mut rows = self.d.row_vec();
        let last = elems.len().saturating_sub(1);
        let (mut prev_lack, mut prev_comment) = (false, false);
        for (i, &e) in elems.iter().enumerate() {
            let (mut row, post) =
                self.list_elem_row(None, e, i == last, trailing_comma, omit_commas);
            row.opener = is_contiguous_opener(t, e);
            if wrap_linked && !row.cells.is_empty() {
                row.cells[0] = self.d.next_group_noop(row.cells[0]);
            }
            let cur_lack = brackets_lack_rel_pos(t, e);
            if i > 0 {
                row.sep = if prev_lack && cur_lack && !prev_comment && row.doc_comment.is_none() {
                    Some(if omit_commas { COMMA_SPACE } else { SPACE })
                } else if prev_comment {
                    rel_break_or(leading_rel_pos(t, e), Some(HARD))
                } else if omit_commas {
                    rel_break_or(leading_rel_pos(t, e), Some(BREAK_OR_COMMA))
                } else {
                    elem_break(t, e)
                };
            }
            prev_lack = cur_lack;
            prev_comment = row.has_comment || !post.is_empty() || self.row_ends_with_comment(e);
            rows.push(row);
            self.post_comment_rows(&post, &mut rows);
        }
        rows
    }

    /// Go's `listElemRow`.
    pub(crate) fn list_elem_row(
        &mut self,
        label: Option<NodeId>,
        e: NodeId,
        last: bool,
        trailing: bool,
        omit_commas: bool,
    ) -> (Row, Vec<NodeId>) {
        let t = self.t;
        let comma = if !last {
            if omit_commas { None } else { Some(COMMA) }
        } else if trailing {
            Some(COMMA_WHEN_BROKEN)
        } else {
            None
        };
        let mut slots = classify_comments(t, e);
        let mut core = None;
        if let Node::Ellipsis { ty: Some(ty), .. } = t.node(e) {
            let ts = classify_comments(t, *ty);
            if ts.any() {
                let c = self.expr_core(Some(*ty));
                core = self.d.cat(Some(ELLIPSIS), c);
                slots.doc.extend(ts.doc);
                slots.prefix.extend(ts.prefix);
                slots.suffix.extend(ts.suffix);
                slots.trailing.extend(ts.trailing);
            }
        }
        if core.is_none() {
            core = self.expr_core(Some(e));
        }
        let skip_interior = node_manages_interior_comments(t, e);
        let mut route: Vec<NodeId> = Vec::new();
        let mut doc_rel = t.pos(e).rel();
        if let Some(l) = label {
            let ld = self.label(l);
            core = self.d.cats([ld, Some(COLON), Some(SPACE), core]);
            let ls = classify_comments(t, l);
            doc_rel = if ls.doc.is_empty() {
                RelPos::Newline
            } else {
                t.pos(l).rel()
            };
            route.extend(ls.non_doc());
            let mut d = ls.doc;
            d.append(&mut slots.doc);
            slots.doc = d;
        }
        if !skip_interior {
            route.extend_from_slice(&slots.prefix);
            route.extend_from_slice(&slots.suffix);
        }
        route.extend_from_slice(&slots.trailing);
        route.extend(trailing_prefix_comments(t, e));
        let mut trailing_comment = None;
        let mut post = Vec::new();
        let has_comment = !route.is_empty();
        for cg in route {
            if is_line_comment(t, cg) {
                let g = self.comment_group(cg);
                trailing_comment = self.join_lines(trailing_comment, g);
            } else {
                post.push(cg);
            }
        }
        let mut cells = crate::doc::Cells::of(&[self.d.cat_fresh(core, comma)]);
        if trailing_comment.is_some() {
            cells.push(trailing_comment);
        }
        let doc_comment = self.doc_comment_block(&slots.doc, doc_rel);
        (
            Row {
                cells,
                doc_comment,
                has_comment,
                ..Row::default()
            },
            post,
        )
    }

    pub(crate) fn post_comment_rows(&mut self, cgs: &[NodeId], out: &mut Vec<Row>) {
        for &cg in cgs {
            let sep = rel_break_or(self.t.pos(cg).rel(), Some(HARD));
            let raw = self.comment_group(cg);
            out.push(Row {
                sep,
                raw,
                ..Row::default()
            });
        }
    }

    /// Go's `joinLines`.
    pub(crate) fn join_lines(&mut self, acc: Doc, cd: Doc) -> Doc {
        if acc.is_none() {
            return cd;
        }
        self.d.cats([acc, Some(HARD), cd])
    }

    pub(crate) fn ellipsis(&mut self, ty: Option<NodeId>) -> Doc {
        match ty {
            Some(ty) => {
                let e = self.expr(Some(ty));
                self.d.cat(Some(ELLIPSIS), e)
            }
            None => Some(ELLIPSIS),
        }
    }

    // ------------------------------------------------------------------
    // Calls

    pub(crate) fn call_expr(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Call {
            fun,
            lparen,
            args,
            labels,
            ellipsis,
            rparen,
        } = t.node(x)
        else {
            return None;
        };
        let fe = self.expr(Some(*fun));
        let fun_doc = self.wrap_for_precedence(fe, *fun, HIGHEST_PREC);
        if args.is_empty() {
            let s = if ellipsis.is_valid() { "(...)" } else { "()" };
            let l = self.d.lit(s);
            return self.d.cat(fun_doc, l);
        }
        let label_of = |i: usize| labels.get(i).copied().flatten();
        let lead_of = |i: usize| -> NodeId {
            let Some(l) = label_of(i) else { return args[i] };
            if !has_comment_at(t, l, POS_DOC)
                && let Some(cg) = first_comment_at(t, args[i], POS_DOC)
                && t.pos(cg).rel() >= t.pos(l).rel()
            {
                return cg;
            }
            l
        };
        if args.len() == 1
            && self.should_hug(args[0])
            && !ellipsis.is_valid()
            && label_of(0).is_none_or(|l| !t.pos(l).is_newline() && t.comments(l).is_empty())
        {
            let a = self.call_arg(args[0], label_of(0));
            return self.d.cats([fun_doc, Some(LPAREN), a, Some(RPAREN)]);
        }
        let mut any_doc = any_has_doc_comment(t, args);
        let mut any_post = any_has_post_comment(t, args);
        let mut closer_rel = rparen.rel();
        let same_line_open;
        let no_elem_newline;
        let mut last_ends = self.row_ends_with_comment(args[args.len() - 1]);
        if labels.is_empty() {
            same_line_open = self.has_same_line_opener(args, args);
            no_elem_newline = no_elem_has_newline(t, args);
        } else {
            let leads: Vec<NodeId> = (0..args.len()).map(lead_of).collect();
            let (mut moves, mut last_moves) = (false, false);
            for i in 0..args.len() {
                last_moves = label_of(i)
                    .is_some_and(|l| node_ends_with_line_comment(t, l, &classify_comments(t, l)));
                moves |= last_moves;
            }
            any_doc |= any_has_doc_comment(t, &leads);
            any_post |= any_has_post_comment(t, &leads);
            same_line_open = self.has_same_line_opener(&leads, args);
            no_elem_newline = !moves && no_elem_has_newline(t, &leads);
            last_ends |= last_moves;
        }
        if last_ends && !ellipsis.is_valid() && closer_rel < RelPos::Newline {
            closer_rel = RelPos::Newline;
        }
        let first = lead_of(0);
        let mut b = Layout::new(x, Some(LPAREN), Some(RPAREN));
        b.open_prefix = fun_doc;
        b.opener_rel = lparen.rel();
        b.closer_rel = closer_rel;
        b.first = Some(first);
        b.num = args.len();
        b.any_doc = any_doc;
        b.any_post = any_post;
        b.same_line_open = same_line_open;
        b.no_elem_newline = no_elem_newline;
        b.line_header = has_line_leading_comment(t, &[], Some(first));
        b.allows_trailing_comma = true;
        let mut p = self.compute_policy(&b);
        let ubs = !b.any_doc && !b.any_post && all_brackets_lack_rel_pos(t, args);
        if ubs {
            p.want_trailing_comma = false;
        }
        p.use_body_shape = ubs;
        let rows = self.call_arg_rows(x, p.want_trailing_comma, ubs);
        b.body = Body::Rows(rows, Vec::new(), Vec::new());
        self.apply_bracketed(b, &p)
    }

    fn call_arg(&mut self, arg: NodeId, label: Option<NodeId>) -> Doc {
        let a = self.expr(Some(arg));
        match label {
            Some(l) => {
                let ld = self.label(l);
                self.d.cats([ld, Some(COLON), Some(SPACE), a])
            }
            None => a,
        }
    }

    fn call_arg_rows(&mut self, x: NodeId, trailing_comma: bool, wrap_linked: bool) -> Vec<Row> {
        let t = self.t;
        let Node::Call {
            args,
            labels,
            ellipsis,
            ..
        } = t.node(x)
        else {
            return Vec::new();
        };
        let open = ellipsis.is_valid();
        let label_of = |i: usize| labels.get(i).copied().flatten();
        let lead_of = |i: usize| -> NodeId {
            let Some(l) = label_of(i) else { return args[i] };
            if !has_comment_at(t, l, POS_DOC)
                && let Some(cg) = first_comment_at(t, args[i], POS_DOC)
                && t.pos(cg).rel() >= t.pos(l).rel()
            {
                return cg;
            }
            l
        };
        let mut rows = Vec::with_capacity(args.len() + 1);
        let last = if open { args.len() } else { args.len() - 1 };
        let (mut prev_lack, mut prev_comment) = (false, false);
        let mut soft = BREAK_OR_SPACE;
        for (i, &e) in args.iter().enumerate() {
            let label = label_of(i);
            let (mut row, post) = self.list_elem_row(label, e, i == last, trailing_comma, false);
            row.opener = label.is_none() && is_contiguous_opener(t, e);
            if wrap_linked && !row.cells.is_empty() {
                row.cells[0] = self.d.next_group_noop(row.cells[0]);
            }
            let cur_lack = brackets_lack_rel_pos(t, e);
            if i > 0 {
                row.sep = if prev_lack && cur_lack && !prev_comment && row.doc_comment.is_none() {
                    Some(SPACE)
                } else {
                    rel_break_or(leading_rel_pos(t, lead_of(i)), Some(soft))
                };
            }
            prev_lack = cur_lack;
            prev_comment = row.has_comment || !post.is_empty() || self.row_ends_with_comment(e);
            soft = if prev_comment { HARD } else { BREAK_OR_SPACE };
            rows.push(row);
            self.post_comment_rows(&post, &mut rows);
        }
        if open {
            let mut r = Row {
                cells: crate::doc::Cells::of(&[Some(ELLIPSIS)]),
                ..Row::default()
            };
            if !rows.is_empty() {
                r.sep = rel_break_or(ellipsis.rel(), Some(soft));
            }
            rows.push(r);
        }
        rows
    }

    pub(crate) fn wrap_for_precedence(&mut self, d: Doc, e: NodeId, prec: i32) -> Doc {
        if needs_parens(self.t, e, prec) {
            self.d.cats([Some(LPAREN), d, Some(RPAREN)])
        } else {
            d
        }
    }

    // ------------------------------------------------------------------
    // Function literals

    pub(crate) fn func_expr(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        let Node::Func {
            lparen,
            params,
            ellipsis,
            rparen,
            ..
        } = t.node(x)
        else {
            return None;
        };
        let open = ellipsis.is_valid();
        let func = self.d.lit("func");
        if params.is_empty() && !open {
            let d = self.d.cats([func, Some(LPAREN), Some(RPAREN)]);
            return self.func_result(d, x);
        }
        let (mut any_comment, mut any_newline, mut any_doc, mut any_post, mut first_hoisted) =
            (false, false, false, false, false);
        for (i, &p) in params.iter().enumerate() {
            let slots = func_param_comments(t, p);
            any_comment |= slots.any();
            if func_param_leading_rel_pos(t, p, &slots) >= RelPos::Newline {
                any_newline = true;
            }
            if !slots.doc.is_empty() {
                any_doc = true;
                if i == 0 && !has_comment_at(t, p, POS_DOC) {
                    first_hoisted = true;
                }
            }
            if slots.non_doc().iter().any(|&cg| !is_line_comment(t, cg)) {
                any_post = true;
            }
        }
        let mut closer_rel = rparen.rel();
        if !any_comment
            && !any_newline
            && ellipsis.rel() < RelPos::Newline
            && closer_rel < RelPos::Newline
        {
            let mut args: Vec<Doc> = params.iter().map(|&p| self.func_param_core(p)).collect();
            if open {
                args.push(Some(ELLIPSIS));
            }
            let a = self.d.sep(Some(COMMA_SPACE), &args);
            let d = self.d.cats([func, Some(LPAREN), a, Some(RPAREN)]);
            return self.func_result(d, x);
        }
        if any_comment && closer_rel < RelPos::Newline {
            closer_rel = RelPos::Newline;
        }
        let ends: Vec<NodeId> = params.iter().map(|&p| func_param_end(t, p)).collect();
        let first = params.first().copied();
        let mut b = Layout::new(x, Some(LPAREN), Some(RPAREN));
        b.open_prefix = func;
        b.opener_rel = lparen.rel();
        b.closer_rel = closer_rel;
        b.first = first;
        b.num = params.len();
        b.any_doc = any_doc;
        b.any_post = any_post;
        b.same_line_open = self.has_same_line_opener(params, &ends);
        b.no_elem_newline = !any_newline;
        b.line_header = has_line_leading_comment(t, &[], first);
        b.force_open_break = first_hoisted;
        b.allows_trailing_comma = true;
        let p = self.compute_policy(&b);
        let rows = self.func_param_rows(params, *ellipsis, p.want_trailing_comma);
        b.body = Body::Rows(rows, Vec::new(), Vec::new());
        let d = self.apply_bracketed(b, &p);
        self.func_result(d, x)
    }

    fn func_result(&mut self, mut d: Doc, x: NodeId) -> Doc {
        let Node::Func { ret, body, .. } = self.t.node(x) else {
            return d;
        };
        if ret.is_some() {
            let arrow = self.d.lit(" -> ");
            let r = self.expr(*ret);
            d = self.d.cats([d, arrow, r]);
        }
        if body.is_some() {
            let b = self.expr(*body);
            d = self.d.cats([d, Some(COLON), Some(SPACE), b]);
        }
        d
    }

    fn func_param_core(&mut self, p: NodeId) -> Doc {
        let t = self.t;
        let Node::FuncParam(f) = t.node(p) else {
            return None;
        };
        let mut d = self.expr_core(f.value);
        if f.default.is_some() {
            let def = self.expr_core(f.default);
            d = self
                .d
                .cats([d, Some(SPACE), Some(EQUALS), Some(SPACE), def]);
        }
        d = self.append_attrs(d, &f.attrs);
        let Some(l) = f.label else { return d };
        let mut label = self.label(l);
        if let Some(a) = f.alias {
            let pa = self.postfix_alias(a);
            label = self.d.cat(label, pa);
        }
        if f.constraint != Constraint::None {
            let c = self.d.lit(f.constraint.as_str());
            label = self.d.cat(label, c);
        }
        self.d.cats([label, Some(COLON), Some(SPACE), d])
    }

    fn func_param_rows(
        &mut self,
        params: &[NodeId],
        ellipsis: Pos,
        trailing_comma: bool,
    ) -> Vec<Row> {
        let t = self.t;
        let open = ellipsis.is_valid();
        let mut rows = Vec::with_capacity(params.len() + 1);
        let last = if open {
            params.len()
        } else {
            params.len().saturating_sub(1)
        };
        let mut soft = BREAK_OR_SPACE;
        for (i, &p) in params.iter().enumerate() {
            let comma = if i < last {
                Some(COMMA)
            } else if trailing_comma {
                Some(COMMA_WHEN_BROKEN)
            } else {
                None
            };
            let slots = func_param_comments(t, p);
            let mut trailing = None;
            let mut post = Vec::new();
            for cg in slots.non_doc() {
                if is_line_comment(t, cg) {
                    let g = self.comment_group(cg);
                    trailing = self.join_lines(trailing, g);
                } else {
                    post.push(cg);
                }
            }
            let core = self.func_param_core(p);
            let mut cells = crate::doc::Cells::of(&[self.d.cat(core, comma)]);
            if trailing.is_some() {
                cells.push(trailing);
            }
            let label_none = matches!(t.node(p), Node::FuncParam(f) if f.label.is_none());
            let mut r = Row {
                doc_comment: self.doc_comment_block(&slots.doc, t.pos(p).rel()),
                cells,
                has_comment: slots.any(),
                opener: label_none && node_is_contiguous_opener(t, func_param_end(t, p)),
                ..Row::default()
            };
            if !rows.is_empty() {
                r.sep = rel_break_or(func_param_leading_rel_pos(t, p, &slots), Some(soft));
            }
            rows.push(r);
            self.post_comment_rows(&post, &mut rows);
            soft = if trailing.is_some() || !post.is_empty() {
                HARD
            } else {
                BREAK_OR_SPACE
            };
        }
        if open {
            let mut r = Row {
                cells: crate::doc::Cells::of(&[Some(ELLIPSIS)]),
                ..Row::default()
            };
            if !rows.is_empty() {
                r.sep = rel_break_or(ellipsis.rel(), Some(soft));
            }
            rows.push(r);
        }
        rows
    }
}

fn func_param_end(t: &crate::tree::Tree<'_>, p: NodeId) -> NodeId {
    match t.node(p) {
        Node::FuncParam(f) if !f.attrs.is_empty() => p,
        Node::FuncParam(f) => f.default.or(f.value).unwrap_or(p),
        _ => p,
    }
}

fn func_param_leading_rel_pos(t: &crate::tree::Tree<'_>, p: NodeId, slots: &Slots) -> RelPos {
    match slots.doc.first() {
        Some(&cg) => t.pos(cg).rel(),
        None => t.pos(p).rel(),
    }
}

fn func_param_comments(t: &crate::tree::Tree<'_>, p: NodeId) -> Slots {
    let mut slots = classify_comments(t, p);
    let Node::FuncParam(f) = t.node(p) else {
        return slots;
    };
    for e in [f.value, f.default].into_iter().flatten() {
        let es = classify_comments(t, e);
        slots.doc.extend(es.doc);
        if !node_manages_interior_comments(t, e) {
            slots.prefix.extend(es.prefix);
            slots.suffix.extend(es.suffix);
        }
        slots.trailing.extend(es.trailing);
    }
    slots
}
