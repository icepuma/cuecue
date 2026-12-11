//! Translates a [`Tree`] into a [`Doc`]: a port of Go's `internal/pretty/ast.go`.
//!
//! The Go converter is a large set of layout rules keyed off relative positions, comment slots
//! and per-node flags computed in one analysis walk. The port keeps Go's function boundaries
//! and names (snake-cased) so the two can be compared side by side:
//!
//! - this file: entry point, analysis, files and declaration lists, comment plumbing;
//! - [`bracket`]: structs, lists, calls and function literals;
//! - [`ops`]: unary, binary, selector, index, slice, paren and interpolation expressions;
//! - [`field`]: fields, comprehensions and imports;
//! - [`util`]: the free helper predicates.

mod bracket;
mod field;
mod ops;
mod util;

use crate::doc::{
    BARE, BLANK_LINE, BOTTOM, BREAK_OR_COMMA, Doc, Docs, EQUALS, HARD, SPACE, SWITCH_HARD,
};
use crate::style::{POS_DOC, first_comment_at, has_comment_at, leading_rel_pos};
use crate::tree::{Node, NodeId, RelPos, Tree};
use cuecue_syntax::lexer::TokenKind as T;
pub(crate) use util::*;

pub(crate) const REL_POS_IN_CHILDREN: u8 = 1;
pub(crate) const NEWLINE_IN_CHILDREN: u8 = 1 << 1;
pub(crate) const IS_AUTHORED: u8 = 1 << 2;
pub(crate) const ENDS_WITH_OWN_LINE_COMMENT: u8 = 1 << 3;
pub(crate) const ENDS_WITH_LINE_COMMENT: u8 = 1 << 4;
pub(crate) const INTERIOR_PREFIX: u8 = 1 << 5;
pub(crate) const AFTER_COMMENTS_LIFTED: u8 = 1 << 6;
pub(crate) const COMPACT_OPERATORS: u8 = 1 << 7;

pub(crate) const POS_PREFIX: i8 = 1;
pub(crate) const POS_SUFFIX: i8 = 2;
pub(crate) const POS_TRAILING_MIN: i8 = 3;
pub(crate) const POS_IMPORT_BEFORE_RPAREN: i8 = 3;
pub(crate) const POS_INDEX_AFTER_LBRACK: i8 = 2;
pub(crate) const POS_INDEX_BEFORE_RBRACK: i8 = 4;

/// Go's `commentSlots`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Slots {
    pub(crate) doc: Vec<NodeId>,
    pub(crate) prefix: Vec<NodeId>,
    pub(crate) suffix: Vec<NodeId>,
    pub(crate) trailing: Vec<NodeId>,
}

impl Slots {
    pub(crate) fn any(&self) -> bool {
        !(self.doc.is_empty()
            && self.prefix.is_empty()
            && self.suffix.is_empty()
            && self.trailing.is_empty())
    }

    pub(crate) fn has_interior(&self) -> bool {
        !self.prefix.is_empty() || !self.suffix.is_empty()
    }

    pub(crate) fn non_doc(&self) -> Vec<NodeId> {
        let mut v = self.prefix.clone();
        v.extend_from_slice(&self.suffix);
        v.extend_from_slice(&self.trailing);
        v
    }

    pub(crate) fn all(&self) -> Vec<NodeId> {
        let mut v = self.doc.clone();
        v.extend(self.non_doc());
        v
    }
}

/// Go's `converter`.
pub(crate) struct Conv<'t, 'a> {
    pub(crate) t: &'t Tree<'a>,
    pub(crate) d: Docs,
    pub(crate) flags: Vec<u8>,
    /// Stack of field chains being converted (see `simple_field_chain`): each `decl_slice`
    /// frame owns the entries above its base and truncates them when done.
    chains: Vec<NodeId>,
}

impl<'t, 'a> Conv<'t, 'a> {
    pub(crate) fn new(t: &'t Tree<'a>) -> Self {
        Conv {
            t,
            d: Docs::with_capacity(t.len(), t.source().len()),
            flags: vec![0; t.len()],
            chains: Vec::new(),
        }
    }

    pub(crate) fn flag(&self, n: NodeId) -> u8 {
        self.flags.get(n.0 as usize).copied().unwrap_or(0)
    }

    pub(crate) fn set_flag(&mut self, n: NodeId, f: u8) {
        if let Some(x) = self.flags.get_mut(n.0 as usize) {
            *x |= f;
        }
    }

    /// Go's `converter.node`.
    pub(crate) fn node(&mut self, n: NodeId) -> Doc {
        self.analyse(n);
        match self.t.node(n) {
            Node::File { .. } => {
                let f = self.file(n);
                let g = self.maybe_group(n, f);
                self.d.cat(g, Some(HARD))
            }
            Node::Field(_)
            | Node::Embed { .. }
            | Node::Let { .. }
            | Node::Package { .. }
            | Node::ImportDecl { .. }
            | Node::Attribute { .. }
            | Node::CommentGroup { .. }
            | Node::BadDecl { .. } => self.decl(n),
            _ => self.expr(Some(n)),
        }
    }

    fn analyse(&mut self, root: NodeId) {
        struct F {
            flags: u8,
            has_rel: bool,
            last_trailing_line: bool,
            last_ends_line: bool,
            node: NodeId,
            depth: i32,
        }
        enum Step {
            Enter(NodeId),
            Exit(NodeId),
        }
        let t = self.t;
        let mut frames: Vec<F> = Vec::new();
        let mut steps = vec![Step::Enter(root)];
        let mut kids = Vec::new();
        while let Some(s) = steps.pop() {
            match s {
                Step::Enter(n) => {
                    let rel = t.pos(n).rel();
                    let has_rel = rel != RelPos::None;
                    if has_rel {
                        let mut anc = REL_POS_IN_CHILDREN;
                        if rel >= RelPos::Newline {
                            anc |= NEWLINE_IN_CHILDREN;
                        }
                        for f in frames.iter_mut().rev() {
                            if anc & !f.flags == 0 {
                                break;
                            }
                            f.flags |= anc;
                        }
                    }
                    kids.clear();
                    kids.extend_from_slice(t.comments(n));
                    if !matches!(t.node(n), Node::CommentGroup { .. }) {
                        t.children(n, &mut kids);
                    }
                    // A leaf without comments: what its exit step would do, inline (it sets
                    // no flags of its own, and `wrap_eligibility` is false for these kinds).
                    if kids.is_empty()
                        && !matches!(
                            t.node(n),
                            Node::Struct { .. }
                                | Node::List { .. }
                                | Node::File { .. }
                                | Node::Func { .. }
                                | Node::Call { .. }
                                | Node::Binary { .. }
                                | Node::Index { .. }
                                | Node::Slice { .. }
                                | Node::For { .. }
                                | Node::Comprehension { .. }
                                | Node::ImportDecl { .. }
                        )
                    {
                        debug_assert!(!wrap_eligibility(t, n).0);
                        if let Some(p) = frames.last_mut() {
                            p.has_rel |= has_rel;
                            p.last_trailing_line = false;
                            p.last_ends_line = false;
                        }
                        continue;
                    }
                    if let Node::Comprehension { value, .. } = t.node(n) {
                        self.set_flag(*value, INTERIOR_PREFIX);
                    }
                    let mut f = F {
                        flags: 0,
                        has_rel,
                        last_trailing_line: false,
                        last_ends_line: false,
                        node: n,
                        depth: 1,
                    };
                    if let Some(p) = frames.last() {
                        f.depth = operand_depth(t, p.node, p.depth, n);
                    }
                    if matches!(t.node(n), Node::Binary { .. } | Node::Slice { .. }) && f.depth > 1
                    {
                        f.flags |= COMPACT_OPERATORS;
                    }
                    frames.push(f);
                    steps.push(Step::Exit(n));
                    steps.extend(kids.iter().rev().map(|&k| Step::Enter(k)));
                }
                Step::Exit(n) => {
                    let Some(f) = frames.pop() else { continue };
                    let mut flags = f.flags;
                    if f.has_rel {
                        let (eligible, authored) = wrap_eligibility(t, n);
                        if eligible && authored {
                            flags |= IS_AUTHORED;
                        } else if let Some(p) = frames.last_mut() {
                            p.has_rel = true;
                        }
                    }
                    let slots = classify_comments(t, n);
                    let tl = (f.last_trailing_line && !is_bracketed(t, n))
                        || has_trailing_comment_line(t, &slots);
                    if tl {
                        flags |= ENDS_WITH_OWN_LINE_COMMENT;
                    }
                    if let Some(p) = frames.last_mut() {
                        p.last_trailing_line = tl;
                    }
                    let el = (f.last_ends_line && !is_bracketed(t, n))
                        || node_ends_with_line_comment(t, n, &slots)
                        || self.lifts_child_comment(n);
                    if el {
                        flags |= ENDS_WITH_LINE_COMMENT;
                    }
                    if let Some(p) = frames.last_mut() {
                        p.last_ends_line = el;
                    }
                    if flags != 0 {
                        self.set_flag(n, flags);
                    }
                }
            }
        }
    }

    fn lifts_child_comment(&self, n: NodeId) -> bool {
        match self.t.node(n) {
            Node::For { key, value, .. } => {
                key.is_some_and(|k| self.flag(k) & ENDS_WITH_LINE_COMMENT != 0)
                    || self.flag(*value) & ENDS_WITH_LINE_COMMENT != 0
            }
            _ => false,
        }
    }

    fn file(&mut self, f: NodeId) -> Doc {
        let t = self.t;
        let Node::File { decls } = t.node(f) else {
            return None;
        };
        let mut np = 0;
        for (i, &d) in decls.iter().enumerate() {
            match t.node(d) {
                Node::Package { .. } | Node::ImportDecl { .. } => np = i + 1,
                Node::CommentGroup { .. } | Node::Attribute { .. } => {}
                _ => break,
            }
        }
        let header = self.file_header(&decls[..np]);
        let body = self.decl_slice(&decls[np..]);
        let (mut leading, mut trailing) = (Vec::new(), Vec::new());
        for &cg in t.comments(f) {
            if t.cg_position(cg) == POS_DOC {
                leading.push(cg);
            } else {
                trailing.push(cg);
            }
        }
        let first_decl_sep = decls
            .first()
            .and_then(|&d| rel_break_or(leading_rel_pos(t, d), Some(HARD)));
        let mut parts: Vec<Doc> = Vec::new();
        for (i, &cg) in leading.iter().enumerate() {
            parts.push(self.comment_group(cg));
            if i + 1 == leading.len() {
                parts.push(first_decl_sep);
            } else {
                parts.push(rel_break_or(t.pos(leading[i + 1]).rel(), Some(HARD)));
            }
        }
        if header.is_some() {
            parts.push(header);
            if body.is_some() {
                parts.push(self.decl_sep(decls[np], Some(decls[np - 1])));
            }
        }
        if body.is_some() {
            parts.push(body);
        }
        for cg in trailing {
            let g = self.comment_group(cg);
            parts.push(self.comment_sep(cg, g));
            parts.push(Some(SWITCH_HARD));
        }
        self.d.cats_slice(&parts)
    }

    fn file_header(&mut self, decls: &[NodeId]) -> Doc {
        let mut docs = Vec::with_capacity(decls.len() * 2);
        let mut prev = None;
        for &decl in decls {
            let sep = if prev.is_some() {
                self.decl_sep(decl, prev)
            } else {
                None
            };
            let mut doc = self.decl(decl);
            if !matches!(self.t.node(decl), Node::CommentGroup { .. }) {
                doc = self.with_comments(decl, doc);
            }
            docs.push(sep);
            docs.push(doc);
            prev = Some(decl);
        }
        self.d.cats_slice(&docs)
    }

    /// Go's `declSlice`.
    pub(crate) fn decl_slice(&mut self, decls: &[NodeId]) -> Doc {
        if decls.is_empty() {
            return None;
        }
        let t = self.t;
        let mut docs = self.d.doc_vec();
        docs.reserve(decls.len() * 2);
        let mut rows = self.d.row_vec();
        let mut new_rows = self.d.row_vec();
        let mut has_aligned = false;
        let mut cur_chain_len = 0;
        let multi_line = decls
            .iter()
            .skip(1)
            .any(|&d| leading_rel_pos(t, d) >= RelPos::Newline);
        let flush = |this: &mut Self,
                     docs: &mut Vec<Doc>,
                     rows: &mut Vec<crate::doc::Row>,
                     has_aligned: &mut bool,
                     cur: &mut usize| {
            if rows.is_empty() {
                return;
            }
            if *has_aligned {
                let sep = rows[0].sep;
                docs.push(sep);
                let tb = this.d.table_drain(rows);
                docs.push(tb);
            } else {
                for r in rows.drain(..) {
                    docs.push(r.sep);
                    docs.push(r.raw);
                }
            }
            *has_aligned = false;
            *cur = 0;
        };
        let mut prev: Option<NodeId> = None;
        for &decl in decls {
            let mut sep = None;
            if prev.is_some() {
                sep = self.decl_sep(decl, prev);
                if multi_line && sep == Some(BREAK_OR_COMMA) {
                    sep = Some(HARD);
                }
            }
            prev = Some(decl);
            if matches!(t.node(decl), Node::CommentGroup { .. }) {
                flush(
                    self,
                    &mut docs,
                    &mut rows,
                    &mut has_aligned,
                    &mut cur_chain_len,
                );
                docs.push(sep);
                docs.push(self.decl(decl));
                continue;
            }
            if sep == Some(BLANK_LINE) {
                flush(
                    self,
                    &mut docs,
                    &mut rows,
                    &mut has_aligned,
                    &mut cur_chain_len,
                );
            }
            let is_field = matches!(t.node(decl), Node::Field(_));
            let chain = if is_field {
                self.simple_field_chain(decl)
            } else {
                None
            };
            if let Some((base, chain_len)) = chain {
                new_rows.clear();
                let post = self.field_row(base, chain_len, &mut new_rows);
                self.chains.truncate(base);
                new_rows[0].sep = sep;
                if new_rows[0].doc_comment.is_some() && !rows.is_empty() {
                    flush(
                        self,
                        &mut docs,
                        &mut rows,
                        &mut has_aligned,
                        &mut cur_chain_len,
                    );
                }
                if cur_chain_len != 0 && cur_chain_len != chain_len {
                    flush(
                        self,
                        &mut docs,
                        &mut rows,
                        &mut has_aligned,
                        &mut cur_chain_len,
                    );
                }
                rows.append(&mut new_rows);
                has_aligned = true;
                cur_chain_len = chain_len;
                if !post.is_empty() {
                    flush(
                        self,
                        &mut docs,
                        &mut rows,
                        &mut has_aligned,
                        &mut cur_chain_len,
                    );
                    for cg in post {
                        docs.push(rel_break_or(t.pos(cg).rel(), Some(HARD)));
                        docs.push(self.comment_group(cg));
                    }
                }
                continue;
            }
            flush(
                self,
                &mut docs,
                &mut rows,
                &mut has_aligned,
                &mut cur_chain_len,
            );
            let mut doc = self.decl(decl);
            if !is_field {
                doc = self.with_comments(decl, doc);
            }
            docs.push(sep);
            docs.push(doc);
        }
        flush(
            self,
            &mut docs,
            &mut rows,
            &mut has_aligned,
            &mut cur_chain_len,
        );
        let out = self.d.cats_slice(&docs);
        self.d.recycle_docs(docs);
        self.d.recycle_rows(rows);
        self.d.recycle_rows(new_rows);
        out
    }

    /// Pushes `f`'s field chain onto `self.chains`, returning its base and length; `None`
    /// (with nothing pushed) if `f` is not a simple field.
    fn simple_field_chain(&mut self, f: NodeId) -> Option<(usize, usize)> {
        let t = self.t;
        let base = self.chains.len();
        unchain_field(t, f, &mut self.chains);
        let leaf = self.chains[self.chains.len() - 1];
        let simple = if let Node::Field(lf) = t.node(leaf)
            && let Some(v) = lf.value
        {
            !(t.pos(v).is_newline()
                || has_comment_at(t, v, POS_DOC)
                || has_comment_at(t, leaf, POS_SUFFIX))
        } else {
            false
        };
        if !simple {
            self.chains.truncate(base);
            return None;
        }
        Some((base, self.chains.len() - base))
    }

    /// Go's `declSep`.
    pub(crate) fn decl_sep(&self, d: NodeId, prev: Option<NodeId>) -> Doc {
        let t = self.t;
        let mut rel = leading_rel_pos(t, d);
        let Some(prev) = prev else {
            return rel_break_or(rel, Some(BREAK_OR_COMMA));
        };
        let mask = REL_POS_IN_CHILDREN | ENDS_WITH_OWN_LINE_COMMENT;
        if rel < RelPos::NewSection && self.flag(prev) & mask == mask {
            match t.node(prev) {
                Node::Field(f) => {
                    if crate::style::is_definition(t, f.label) {
                        rel = RelPos::NewSection;
                    }
                }
                Node::CommentGroup { .. } => {}
                Node::ImportDecl { .. } => {
                    if !matches!(t.node(d), Node::ImportDecl { .. }) {
                        rel = RelPos::NewSection;
                    }
                }
                _ => rel = RelPos::NewSection,
            }
        }
        if rel < RelPos::Newline && self.flag(prev) & ENDS_WITH_LINE_COMMENT != 0 {
            rel = RelPos::Newline;
        }
        rel_break_or(rel, Some(BREAK_OR_COMMA))
    }

    pub(crate) fn authored(&self, n: NodeId) -> bool {
        self.flag(n) & REL_POS_IN_CHILDREN != 0
    }

    pub(crate) fn should_hug(&self, child: NodeId) -> bool {
        !self.t.pos(child).is_newline()
            && self.t.comments(child).is_empty()
            && self.flag(child) & ENDS_WITH_LINE_COMMENT == 0
            && self.has_newline_in_subtree(Some(child))
    }

    pub(crate) fn has_newline_in_subtree(&self, n: Option<NodeId>) -> bool {
        n.is_some_and(|n| self.t.pos(n).is_newline() || self.flag(n) & NEWLINE_IN_CHILDREN != 0)
    }

    pub(crate) fn render_comment_chain(&mut self, cgs: &[NodeId]) -> Doc {
        let mut parts = Vec::with_capacity(cgs.len() * 2);
        for (i, &cg) in cgs.iter().enumerate() {
            if i > 0 {
                parts.push(rel_break_or(self.t.pos(cg).rel(), Some(HARD)));
            }
            parts.push(self.comment_group(cg));
        }
        self.d.cats_slice(&parts)
    }

    pub(crate) fn doc_comment_block(&mut self, cgs: &[NodeId], mut trailing: RelPos) -> Doc {
        let chain = self.render_comment_chain(cgs);
        chain?;
        if cgs.last().is_some_and(|&cg| self.t.cg_doc(cg)) && trailing > RelPos::Newline {
            trailing = RelPos::Newline;
        }
        self.d.cat(chain, rel_break_or(trailing, Some(HARD)))
    }

    pub(crate) fn wrap_interior_comments(
        &mut self,
        inner: Doc,
        prefix: &[NodeId],
        suffix: &[NodeId],
    ) -> Doc {
        if prefix.is_empty() && suffix.is_empty() {
            return inner;
        }
        let mut parts = Vec::with_capacity(5);
        if !prefix.is_empty() {
            parts.push(self.render_comment_chain(prefix));
        }
        if inner.is_some() {
            if !prefix.is_empty() {
                parts.push(Some(HARD));
            }
            parts.push(inner);
            if !suffix.is_empty() {
                parts.push(Some(HARD));
            }
        } else if !prefix.is_empty() && !suffix.is_empty() {
            parts.push(Some(HARD));
        }
        if !suffix.is_empty() {
            parts.push(self.render_comment_chain(suffix));
        }
        self.d.cats_slice(&parts)
    }

    pub(crate) fn with_comments(&mut self, n: NodeId, body: Doc) -> Doc {
        let slots = classify_comments(self.t, n);
        self.with_comments_slots(n, body, slots)
    }

    pub(crate) fn with_comments_slots(&mut self, n: NodeId, body: Doc, mut slots: Slots) -> Doc {
        let t = self.t;
        if matches!(t.node(n), Node::ImportDecl { .. }) {
            let p = partition_import_comments(t, n);
            slots = Slots {
                doc: p.doc,
                trailing: p.trailing,
                ..Slots::default()
            };
        }
        if !slots.any() {
            return body;
        }
        let mut trailing = Vec::new();
        let flags = self.flag(n);
        if flags & AFTER_COMMENTS_LIFTED == 0 {
            if node_manages_interior_comments(t, n) {
                if flags & INTERIOR_PREFIX == 0 {
                    trailing.extend(trailing_prefix_comments(t, n));
                }
            } else {
                trailing.extend_from_slice(&slots.prefix);
                trailing.extend_from_slice(&slots.suffix);
            }
            trailing.extend_from_slice(&slots.trailing);
        }
        let mut parts = Vec::with_capacity(trailing.len() + 3);
        let dc = self.doc_comment_block(&slots.doc, t.pos(n).rel());
        if dc.is_some() {
            parts.push(dc);
        }
        parts.push(body);
        if !trailing.is_empty() {
            for cg in trailing {
                let g = self.comment_group(cg);
                parts.push(self.comment_sep(cg, g));
            }
            parts.push(Some(SWITCH_HARD));
        }
        self.d.cats_slice(&parts)
    }

    pub(crate) fn comment_group(&mut self, cg: NodeId) -> Doc {
        let t = self.t;
        let mut out = None;
        for (i, c) in t.cg_list(cg).iter().enumerate() {
            if i > 0 {
                out = self.d.cat(out, Some(HARD));
            }
            let l = self.d.lit(t.text(c.text));
            out = self.d.cat(out, l);
        }
        out
    }

    pub(crate) fn comment_sep(&mut self, cg: NodeId, cd: Doc) -> Doc {
        let mut rel = self.t.pos(cg).rel();
        if self.t.cg_line(cg) {
            rel = RelPos::Blank;
        }
        let sep = match rel {
            RelPos::Blank => SPACE,
            RelPos::Newline => HARD,
            _ => BLANK_LINE,
        };
        self.d.cat(Some(sep), cd)
    }

    pub(crate) fn maybe_group(&mut self, n: NodeId, body: Doc) -> Doc {
        if self.flag(n) & IS_AUTHORED != 0 {
            self.d.infinite_width(body)
        } else {
            self.d.finite_width(body)
        }
    }

    pub(crate) fn expr(&mut self, x: Option<NodeId>) -> Doc {
        let x = x?;
        let core = self.expr_core(Some(x));
        self.with_comments(x, core)
    }

    pub(crate) fn expr_core(&mut self, x: Option<NodeId>) -> Doc {
        let x = x?;
        crate::grow(|| self.expr_kind(x))
    }

    fn expr_kind(&mut self, x: NodeId) -> Doc {
        let t = self.t;
        match t.node(x) {
            Node::Ident { name, .. } => self.d.lit(t.text(*name)),
            Node::BasicLit { kind, value, .. } => self.basic_lit(*kind, t.text(*value)),
            Node::Bottom { .. } | Node::BadExpr { .. } => Some(BOTTOM),
            Node::Struct { .. } => self.struct_lit(x),
            Node::List { .. } => self.list_lit(x),
            Node::Ellipsis { ty, .. } => self.ellipsis(*ty),
            Node::Comprehension { .. } => self.comprehension(x),
            Node::Unary { .. } => self.unary_expr(x),
            Node::Binary { .. } => self.binary_expr(x),
            Node::Postfix { .. } => self.postfix_expr(x),
            Node::Selector { .. } => self.selector_expr(x),
            Node::Index { .. } => self.index_expr(x),
            Node::Slice { .. } => self.slice_expr(x),
            Node::Call { .. } => self.call_expr(x),
            Node::Paren { .. } => self.paren_expr(x),
            Node::Interpolation { .. } => self.interpolation(x),
            Node::Func { .. } => self.func_expr(x),
            Node::Alias { ident, expr } => self.alias_expr(*ident, *expr),
            _ => self.d.lit("/* unknown expr */"),
        }
    }

    /// Go's `decl`.
    pub(crate) fn decl(&mut self, d: NodeId) -> Doc {
        crate::grow(|| self.decl_inner(d))
    }

    fn decl_inner(&mut self, d: NodeId) -> Doc {
        let t = self.t;
        match t.node(d) {
            Node::Field(_) => self.field(d),
            Node::Alias { ident, expr } => {
                let i = self.d.lit(ident_name(t, *ident));
                let e = self.expr(Some(*expr));
                self.d.cats([i, Some(crate::doc::EQUALS_SPACE), e])
            }
            Node::Embed { expr } => self.expr(Some(*expr)),
            Node::Let { .. } => self.let_clause(d),
            Node::Ellipsis { ty, .. } => self.ellipsis(*ty),
            Node::Comprehension { .. } => self.comprehension(d),
            Node::Package { name, .. } => {
                let p = self.d.lit("package ");
                let n = self.d.lit(ident_name(t, *name));
                self.d.cat(p, n)
            }
            Node::ImportDecl { .. } => self.import_decl(d),
            Node::Attribute { text, .. } => self.d.lit(t.text(*text)),
            Node::CommentGroup { .. } => self.comment_group(d),
            Node::BadDecl { .. } => Some(BOTTOM),
            _ => self.expr_core(Some(d)),
        }
    }

    /// Go's `label`.
    pub(crate) fn label(&mut self, l: NodeId) -> Doc {
        let t = self.t;
        match t.node(l) {
            Node::Ident { name, .. } => {
                let name = t.text(*name);
                if is_valid_ident(name) {
                    self.d.lit(name)
                } else {
                    let q = quote_label(name);
                    self.d.lit(&q)
                }
            }
            Node::BasicLit { kind, value, .. } => {
                let v = t.text(*value);
                if *kind == T::String
                    && (v.starts_with("\"\"\"") || v.starts_with('#'))
                    && let Ok(u) = cuecue_syntax::literal::unquote(v)
                    && let Ok(s) = u.into_string()
                {
                    let q = quote_label(&s);
                    return self.d.lit(&q);
                }
                self.basic_lit(*kind, v)
            }
            Node::Interpolation { .. } => self.interpolation(l),
            Node::List { elts, .. } => {
                if elts.len() == 1 {
                    let elt = elts[0];
                    let closer = if self.flag(elt) & ENDS_WITH_LINE_COMMENT != 0 {
                        self.d.cat(Some(HARD), Some(crate::doc::RBRACKET))
                    } else {
                        Some(crate::doc::RBRACKET)
                    };
                    let open = list_opener(t, l);
                    let e = self.expr_after(None, None, Some(elt));
                    return self.d.cats([Some(open), e, closer]);
                }
                self.list_lit(l)
            }
            Node::Paren { .. } => self.paren_expr(l),
            Node::Alias { ident, expr } => self.alias_expr(*ident, *expr),
            _ => self.expr(Some(l)),
        }
    }

    pub(crate) fn alias_expr(&mut self, ident: NodeId, expr: NodeId) -> Doc {
        let bind = if alias_equals_merges_with_expr(self.t, expr) {
            self.d.cat(Some(EQUALS), Some(SPACE))
        } else {
            Some(EQUALS)
        };
        let i = self.d.lit(ident_name(self.t, ident));
        let e = self.expr(Some(expr));
        self.d.cats([i, bind, e])
    }

    pub(crate) fn basic_lit(&mut self, kind: T, value: &str) -> Doc {
        let value = normalise_numeric_lit(kind, value);
        if kind == T::String && value.contains('\n') {
            let d = self.reindent_multiline_string(&value);
            if d.is_some() {
                return d;
            }
        }
        let mut out = None;
        for (i, line) in value.split('\n').enumerate() {
            if i > 0 {
                out = self.d.cat(out, Some(BARE));
            }
            let l = self.d.lit(line);
            out = self.d.cat(out, l);
        }
        out
    }

    fn reindent_multiline_string(&mut self, value: &str) -> Doc {
        let (multi, strip) = quote_info(value, value)?;
        if !multi {
            return None;
        }
        let mut lines = value.split('\n');
        let first = lines.next()?;
        let mut body = None;
        let mut any = false;
        for line in lines {
            any = true;
            let (br, text) = match line.strip_prefix(strip) {
                Some(rest) if !strip.is_empty() => (HARD, rest),
                _ => (BARE, line),
            };
            body = self.d.cat(body, Some(br));
            let l = self.d.lit(text);
            body = self.d.cat(body, l);
        }
        if !any {
            return None;
        }
        let f = self.d.lit(first);
        let n = self.d.nest(body);
        self.d.cat(f, n)
    }

    pub(crate) fn expr_after(&mut self, tok: Doc, tok_sep: Doc, x: Option<NodeId>) -> Doc {
        let d = self.expr(x);
        match x {
            Some(x) => self.doc_after(tok, tok_sep, x, d),
            None => self.d.cat(tok_sep, d),
        }
    }

    pub(crate) fn doc_after(&mut self, tok: Doc, tok_sep: Doc, x: NodeId, d: Doc) -> Doc {
        let Some(cg) = first_comment_at(self.t, x, POS_DOC) else {
            return self.d.cat(tok_sep, d);
        };
        let br = if self.t.cg_line(cg) { SPACE } else { HARD };
        let inner = self.d.cat(Some(br), d);
        let n = self.d.nest(inner);
        self.d.cat(tok, n)
    }
}

/// Go's `relBreakOr`.
pub(crate) fn rel_break_or(rel: RelPos, soft: Doc) -> Doc {
    match rel {
        RelPos::Newline => Some(HARD),
        RelPos::NewSection => Some(BLANK_LINE),
        _ => soft,
    }
}

/// Go's `relBreak`.
pub(crate) fn rel_break(rel: RelPos) -> Doc {
    rel_break_or(rel, Some(crate::doc::BREAK_OR_EMPTY))
}

/// Go's `normaliseNumericLit`.
fn normalise_numeric_lit(kind: T, data: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let mut out: Cow<'_, str> = Cow::Borrowed(data);
    let b = data.as_bytes();
    let mut legacy_octal = false;
    if kind == T::Int && b.len() > 1 && b[0] == b'0' && b[1].is_ascii_digit() {
        out = Cow::Owned(format!("0o{}", &data[1..]));
        legacy_octal = true;
    }
    if ((kind == T::Int && !legacy_octal) || kind == T::Float)
        && let Some(p) = data.find('.')
    {
        let bp = data.as_bytes();
        if p == 0 {
            out = Cow::Owned(format!("0{data}"));
        } else if p == data.len() - 1 {
            out = Cow::Owned(format!("{data}0"));
        } else if !bp[p + 1].is_ascii_digit() {
            out = Cow::Owned(format!("{}0{}", &data[..=p], &data[p + 1..]));
        }
    }
    if (kind == T::Int || kind == T::Float)
        && let Some(p) = out.find('E')
        && p < out.len() - 1
    {
        out = Cow::Owned(out.to_lowercase());
    }
    out
}

/// Go's `literal.ParseQuotes(first, last)`: whether the literal is multi-line, and the
/// whitespace before the closing quote of `last` (empty for single-line literals).
pub(crate) fn quote_info<'s>(first: &str, last: &'s str) -> Option<(bool, &'s str)> {
    let hashes = first.bytes().take_while(|&b| b == b'#').count();
    let rest = &first[hashes..];
    let q = rest.as_bytes().first().copied()?;
    if q != b'"' && q != b'\'' {
        return None;
    }
    let multi = rest.len() >= 3 && rest.as_bytes()[..3].iter().all(|&b| b == q);
    if !multi {
        return Some((false, ""));
    }
    let close_len = 3 + hashes;
    if last.len() < close_len {
        return None;
    }
    let body = &last[..last.len() - close_len];
    let nl = body.rfind('\n')?;
    let ws = &body[nl + 1..];
    if !ws.bytes().all(|b| b == b' ' || b == b'\t') {
        return None;
    }
    Some((true, ws))
}

/// Go's `ast.IsValidIdent`.
pub(crate) fn is_valid_ident(ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let (mut rest, mut consumed) = match ident.strip_prefix('_') {
        Some(r) => (r, true),
        None => (ident, false),
    };
    if rest.is_empty() {
        return true;
    }
    if let Some(r) = rest.strip_prefix('#') {
        rest = r;
        consumed = false;
    }
    let digit = |c: char| c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric());
    let letter = |c: char| c.is_ascii_alphabetic() || (!c.is_ascii() && c.is_alphabetic());
    if !consumed && rest.chars().next().is_some_and(digit) {
        return false;
    }
    rest.chars()
        .all(|c| letter(c) || digit(c) || c == '_' || c == '$')
}

/// Go's `literal.Label.Quote`: a double-quoted single-line string.
// ponytail: approximates Go's isPrint with !is_control; exotic non-printables differ.
pub(crate) fn quote_label(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if c.is_control() => {
                let n = c as u32;
                if n < 0x10000 {
                    let _ = write!(out, "\\u{n:04x}");
                } else {
                    let _ = write!(out, "\\U{n:08x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn ident_name<'t>(t: &'t Tree<'_>, id: NodeId) -> &'t str {
    match t.node(id) {
        Node::Ident { name, .. } => t.text(*name),
        _ => "",
    }
}
