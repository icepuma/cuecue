//! Builds a [`Tree`] from source: a port of `cuelang.org/go/cue/parser` (v0.18.0) for valid input.
//!
//! The formatter needs Go's comment attachment exactly: which node each comment group hangs off
//! and at which `Position`. Go decides that from the order of parser events (`openComments`,
//! `closeNode`, a counter bumped per token), so this module mirrors the Go parser function by
//! function, comment bookkeeping included. Error recovery is left out: the caller only formats
//! files that `cuecue-syntax` parsed without diagnostics; anything unexpected sets
//! [`Parser::failed`] and parsing continues best-effort, never panicking.

use crate::tree::{Comment, Constraint, FieldData, Node, NodeId, Pos, RelPos, Str, Tree};
use cuecue_syntax::lexer::{Scanner, TokenKind as T};
use cuecue_syntax::{FileId, SourceMap, Span};

/// Experiment-dependent syntax, taken from the `cuecue-syntax` parse of the same file.
#[derive(Clone, Debug, Default)]
pub(crate) struct Syntax {
    /// `func` starts a function literal (experiment `functions`).
    pub(crate) functions: bool,
    /// Offsets of `#` tokens that start a closed list `#[...]` (experiment `openlists`).
    pub(crate) closed_lists: Vec<u32>,
}

#[derive(Clone, Copy)]
struct Tok {
    kind: T,
    span: Span,
    pos: Pos,
}

/// Go's `commentState`.
#[derive(Clone, Default)]
struct CState {
    parent: Option<usize>,
    pos: i8,
    groups: Vec<NodeId>,
    is_list: i32,
    last_child: Option<NodeId>,
    last_pos: i8,
}

/// Go's `prec` for binary operators.
pub(crate) fn precedence(t: T) -> i32 {
    match t {
        T::Or => 1,
        T::And => 2,
        T::LOr => 3,
        T::LAnd => 4,
        T::Eql | T::Neq | T::Lss | T::Leq | T::Gtr | T::Geq | T::Mat | T::NMat => 5,
        T::Add | T::Sub => 6,
        T::Mul | T::Quo => 7,
        _ => 0,
    }
}

fn is_keyword(t: T) -> bool {
    matches!(
        t,
        T::If
            | T::Else
            | T::For
            | T::In
            | T::Let
            | T::Try
            | T::Fallback
            | T::Otherwise
            | T::Func
            | T::True
            | T::False
            | T::Null
    )
}

pub(crate) struct Parser<'a> {
    src: &'a str,
    scanner: Scanner<'a>,
    tok: Tok,
    peeked: Option<Tok>,
    next_has_comma: bool,
    map: Option<SourceMap>,
    pub(crate) tree: Tree<'a>,
    lead_comment: Option<NodeId>,
    states: Vec<CState>,
    free: Vec<usize>,
    cur: usize,
    syntax: Syntax,
    pub(crate) failed: bool,
    /// Guards against runaway recursion on unexpected input.
    depth: u32,
}

const MAX_DEPTH: u32 = 2000;

impl<'a> Parser<'a> {
    pub(crate) fn new(src: &'a str, syntax: Syntax) -> Self {
        let mut scanner = Scanner::new(src, FileId(0));
        scanner.set_functions(syntax.functions);
        let mut p = Parser {
            src,
            scanner,
            tok: Tok {
                kind: T::Illegal,
                span: Span::default(),
                pos: Pos::NONE,
            },
            peeked: None,
            next_has_comma: false,
            map: None,
            tree: Tree::new(src),
            lead_comment: None,
            states: vec![CState {
                pos: -1,
                ..CState::default()
            }],
            free: Vec::new(),
            cur: 0,
            syntax,
            failed: false,
            depth: 0,
        };
        p.next();
        p
    }

    // ------------------------------------------------------------------
    // Tokens

    fn line(&mut self, off: u32) -> u32 {
        let src = self.src;
        self.map
            .get_or_insert_with(|| SourceMap::new(src))
            .line_col(off)
            .line
    }

    fn scan(&mut self) -> Tok {
        let t = self.scanner.scan();
        let _ = self.scanner.take_errors();
        let inserted = t.kind == T::Comma && t.span.is_empty();
        let pos = if inserted {
            Pos::scanned(t.span.start, RelPos::Elided, false)
        } else {
            let had = self.next_has_comma;
            if t.kind == T::Comma {
                self.next_has_comma = true;
            }
            let comma = had && t.kind != T::Comment;
            if comma {
                self.next_has_comma = false;
            }
            let rel = match cuecue_syntax::RelPos::of(self.src, t.span.start) {
                cuecue_syntax::RelPos::NoSpace => RelPos::NoSpace,
                cuecue_syntax::RelPos::Blank => RelPos::Blank,
                cuecue_syntax::RelPos::Newline => RelPos::Newline,
                cuecue_syntax::RelPos::NewSection => RelPos::NewSection,
            };
            Pos::scanned(t.span.start, rel, comma)
        };
        Tok {
            kind: t.kind,
            span: t.span,
            pos,
        }
    }

    fn next0(&mut self) {
        self.tok = match self.peeked.take() {
            Some(t) => t,
            None => self.scan(),
        };
    }

    fn peek(&mut self) -> T {
        if self.peeked.is_none() {
            let t = self.scan();
            self.peeked = Some(t);
        }
        self.peeked.map_or(T::Eof, |t| t.kind)
    }

    fn peek_tok(&mut self) -> Option<Tok> {
        self.peek();
        self.peeked
    }

    fn lit(&self) -> &'a str {
        self.tok.span.text(self.src)
    }

    fn lit_str(&self) -> Str {
        Str::src(self.tok.span.start, self.tok.span.end)
    }

    fn is_inserted_comma(&self) -> bool {
        self.tok.kind == T::Comma && self.tok.span.is_empty()
    }

    fn consume_comment(&mut self) -> (Comment, u32) {
        let endline = self.line(self.tok.span.start);
        let c = Comment {
            slash: self.tok.pos,
            text: self.lit_str(),
        };
        self.next0();
        (c, endline)
    }

    fn consume_comment_group(&mut self, prev_line: u32, n: u32) -> (NodeId, u32) {
        let mut endline = self.line(self.tok.span.start);
        let rel = match endline.wrapping_sub(prev_line) {
            0 => RelPos::Blank,
            1 => RelPos::Newline,
            _ => RelPos::NewSection,
        };
        let mut list = Vec::new();
        while self.tok.kind == T::Comment && self.line(self.tok.span.start) <= endline + n {
            let (c, e) = self.consume_comment();
            endline = e;
            list.push(c);
        }
        if let Some(first) = list.first_mut() {
            first.slash = first.slash.with_rel(rel);
        }
        let cg = self.tree.push(Node::CommentGroup {
            doc: false,
            line: false,
            position: 0,
            list,
        });
        (cg, endline)
    }

    /// Go's `next`: advances to the next non-comment token, grouping and recording comments.
    fn next(&mut self) {
        if let Some(lead) = self.lead_comment.take() {
            self.add(lead);
        }
        let prev = self.tok.pos;
        let prev_off = self.tok.span.start;
        self.next0();
        let c = self.cur;
        self.states[c].pos = self.states[c].pos.wrapping_add(1);

        if self.tok.kind == T::Comment {
            let mut comment: Option<NodeId> = None;
            let mut current_line = self.line(self.tok.span.start);
            let mut prev_line = if prev.is_valid() {
                self.line(prev_off)
            } else {
                0
            };
            if prev_line == current_line {
                let (cg, endline) = self.consume_comment_group(prev_line, 0);
                if (self.line(self.tok.span.start) != endline || self.tok.kind == T::Eof)
                    && let Node::CommentGroup { line, .. } = self.tree.node_mut(cg)
                {
                    *line = true;
                }
                comment = Some(cg);
            }
            let mut endline: i64 = -1;
            while self.tok.kind == T::Comment {
                if let Some(cg) = comment {
                    self.add(cg);
                }
                let (cg, e) = self.consume_comment_group(prev_line, 1);
                comment = Some(cg);
                endline = i64::from(e);
                prev_line = current_line;
                current_line = self.line(self.tok.span.start);
            }
            if let Some(cg) = comment {
                let next_line = i64::from(self.line(self.tok.span.start));
                if endline + 1 == next_line && self.tok.kind != T::Eof {
                    if let Node::CommentGroup { doc, .. } = self.tree.node_mut(cg) {
                        *doc = true;
                    }
                    self.lead_comment = Some(cg);
                } else {
                    self.add(cg);
                }
            }
        }
    }

    fn expect(&mut self, t: T) -> Pos {
        let pos = self.tok.pos;
        let ok = self.tok.kind == t;
        if !ok {
            self.failed = true;
        }
        self.next();
        if ok { pos } else { Pos::NONE }
    }

    fn expect_closing(&mut self, t: T) -> Pos {
        if self.tok.kind != t && self.is_inserted_comma() {
            self.failed = true;
            self.next();
        }
        self.expect(t)
    }

    fn expect_comma(&mut self) {
        match self.tok.kind {
            T::Comma => self.next(),
            T::RParen | T::RBrace | T::Eof => {}
            _ => {
                self.failed = true;
                self.sync_expr();
            }
        }
    }

    fn sync_expr(&mut self) {
        while !matches!(self.tok.kind, T::Comma | T::Eof) {
            self.next();
        }
    }

    fn at_comma(&mut self, follow: &[T]) -> bool {
        if self.tok.kind == T::Comma {
            return true;
        }
        if follow.contains(&self.tok.kind) {
            return false;
        }
        self.failed = true;
        true
    }

    // ------------------------------------------------------------------
    // Comment states

    fn alloc_state(&mut self) -> usize {
        if let Some(i) = self.free.pop() {
            return i;
        }
        self.states.push(CState::default());
        self.states.len() - 1
    }

    fn free_state(&mut self, i: usize) {
        let mut groups = std::mem::take(&mut self.states[i].groups);
        groups.clear();
        self.states[i] = CState {
            groups,
            ..CState::default()
        };
        self.free.push(i);
    }

    fn add(&mut self, cg: NodeId) {
        let c = self.cur;
        let pos = self.states[c].pos;
        self.tree.cg_set_position(cg, pos);
        self.states[c].groups.push(cg);
    }

    fn open_comments(&mut self) -> usize {
        let child = self.alloc_state();
        let c = self.cur;
        self.states[child].parent = Some(c);
        if self.states[c].is_list > 0 {
            let groups = std::mem::take(&mut self.states[c].groups);
            if let Some(last) = self.states[c].last_child {
                let last_pos = self.states[c].last_pos;
                let mut all: Vec<NodeId> = groups
                    .iter()
                    .copied()
                    .filter(|&g| self.tree.cg_position(g) == 0)
                    .collect();
                all.extend_from_slice(self.tree.comments(last));
                for &g in &groups {
                    if self.tree.cg_position(g) != 0 {
                        self.tree.cg_set_position(g, last_pos);
                        all.push(g);
                    }
                }
                self.tree.set_comments(last, all);
            } else {
                for &g in &groups {
                    self.tree.cg_set_position(g, 0);
                }
                self.states[child].groups.extend_from_slice(&groups);
            }
            let mut groups = groups;
            groups.clear();
            self.states[c].groups = groups;
        }
        if let Some(lead) = self.lead_comment.take() {
            self.states[child].groups.push(lead);
        }
        self.cur = child;
        child
    }

    fn open_list(&mut self) {
        let c = self.cur;
        if self.states[c].is_list > 0 {
            self.states[c].is_list += 1;
            return;
        }
        let l = self.alloc_state();
        self.states[l].parent = Some(c);
        self.states[l].is_list = 1;
        self.cur = l;
    }

    fn close_list(&mut self) {
        let c = self.cur;
        if let Some(last) = self.states[c].last_child {
            let last_pos = self.states[c].last_pos;
            let groups = std::mem::take(&mut self.states[c].groups);
            for &g in &groups {
                self.tree.cg_set_position(g, last_pos);
                self.tree.add_comment(last, g);
            }
        }
        self.states[c].is_list -= 1;
        if self.states[c].is_list < 0 {
            self.failed = true;
            self.states[c].is_list = 0;
            return;
        }
        if self.states[c].is_list == 0 {
            let Some(parent) = self.states[c].parent else {
                self.failed = true;
                return;
            };
            let groups = std::mem::take(&mut self.states[c].groups);
            self.states[parent].groups.extend_from_slice(&groups);
            self.states[parent].pos = self.states[parent].pos.wrapping_add(1);
            self.cur = parent;
            self.free_state(c);
        }
    }

    fn close_node(&mut self, c: usize, n: Option<NodeId>) {
        if self.cur != c {
            self.failed = true;
            return;
        }
        let parent = self.states[c].parent;
        if let Some(p) = parent {
            self.cur = p;
            self.states[p].last_child = n;
            self.states[p].last_pos = self.states[c].pos;
            self.states[p].pos = self.states[p].pos.wrapping_add(1);
        }
        if let Some(n) = n {
            let groups = std::mem::take(&mut self.states[c].groups);
            for &g in &groups {
                self.tree.add_comment(n, g);
            }
        }
        self.free_state(c);
    }

    fn close(&mut self, c: usize, n: NodeId) -> NodeId {
        self.close_node(c, Some(n));
        n
    }

    fn set_pos(&mut self, c: usize, pos: i8) {
        self.states[c].pos = pos;
    }

    // ------------------------------------------------------------------
    // Identifiers

    fn parse_ident(&mut self) -> NodeId {
        let c = self.open_comments();
        let name = self.lit_str();
        let pos = self.expect(T::Ident);
        let id = self.tree.push(Node::Ident { pos, name });
        self.close(c, id)
    }

    fn parse_key_ident(&mut self) -> NodeId {
        let c = self.open_comments();
        let pos = self.tok.pos;
        let name = self.lit_str();
        self.next();
        let id = self.tree.push(Node::Ident { pos, name });
        self.close(c, id)
    }

    /// An identifier named after a keyword token at `pos`/`span`, already consumed.
    fn keyword_ident(&mut self, pos: Pos, span: Span) -> NodeId {
        self.tree.push(Node::Ident {
            pos,
            name: Str::src(span.start, span.end),
        })
    }

    // ------------------------------------------------------------------
    // Expressions

    fn parse_operand(&mut self) -> NodeId {
        match self.tok.kind {
            T::Ident => {
                if self.lit() == "#"
                    && let Some(x) = self.parse_closed_literal()
                {
                    return x;
                }
                let ident = self.parse_ident();
                if self.tok.kind == T::Option && self.peek() != T::Colon {
                    return self.wrap_optional(ident);
                }
                ident
            }
            T::LBrace => self.parse_struct(),
            T::LBrack => self.parse_list(),
            T::Func => {
                if self.syntax.functions {
                    self.parse_func()
                } else {
                    self.parse_key_ident()
                }
            }
            T::Bottom => {
                let c = self.open_comments();
                let x = self.tree.push(Node::Bottom { pos: self.tok.pos });
                self.next();
                self.close(c, x)
            }
            T::Null | T::True | T::False | T::Int | T::Float | T::String => {
                let c = self.open_comments();
                let x = self.tree.push(Node::BasicLit {
                    pos: self.tok.pos,
                    kind: self.tok.kind,
                    value: self.lit_str(),
                });
                self.next();
                self.close(c, x)
            }
            T::Interpolation => self.parse_interpolation(),
            T::LParen => {
                let c = self.open_comments();
                let lparen = self.tok.pos;
                self.next();
                self.open_list();
                let x = self.parse_rhs();
                self.close_list();
                let rparen = self.expect(T::RParen);
                let e = self.tree.push(Node::Paren { lparen, x, rparen });
                self.close(c, e)
            }
            k if is_keyword(k) => self.parse_key_ident(),
            _ => {
                self.failed = true;
                let c = self.open_comments();
                let from = self.tok.pos;
                if self.tok.kind != T::Eof {
                    self.next();
                }
                let x = self.tree.push(Node::BadExpr { from });
                self.close(c, x)
            }
        }
    }

    fn parse_index_or_slice(&mut self, x: NodeId) -> NodeId {
        let c = self.open_comments();
        self.set_pos(c, 1);
        let lbrack = self.expect(T::LBrack);
        let mut index: [Option<NodeId>; 2] = [None, None];
        if self.tok.kind == T::RBrack {
            self.failed = true;
        } else if self.tok.kind != T::Colon {
            index[0] = Some(self.parse_rhs());
        }
        let mut ncolons = 0;
        while self.tok.kind == T::Colon && ncolons < 1 {
            ncolons += 1;
            self.next();
            if !matches!(self.tok.kind, T::Colon | T::RBrack | T::Eof) {
                index[ncolons] = Some(self.parse_rhs());
            }
        }
        if ncolons == 0 && self.tok.kind == T::Comma {
            self.next();
        }
        let rbrack = self.expect(T::RBrack);
        let e = if ncolons > 0 {
            self.tree.push(Node::Slice {
                x,
                lbrack,
                low: index[0],
                high: index[1],
                rbrack,
            })
        } else {
            let index = match index[0] {
                Some(i) => i,
                None => self.tree.push(Node::BadExpr { from: rbrack }),
            };
            let e = self.tree.push(Node::Index {
                x,
                lbrack,
                index,
                rbrack,
            });
            self.wrap_optional(e)
        };
        self.close(c, e)
    }

    fn wrap_optional(&mut self, x: NodeId) -> NodeId {
        if self.tok.kind == T::Option {
            let pos = self.tok.pos;
            self.next();
            return self.tree.push(Node::Postfix {
                x,
                op: T::Option,
                pos,
            });
        }
        x
    }

    fn parse_call(&mut self, fun: NodeId) -> NodeId {
        let c = self.open_comments();
        self.open_list();
        let lparen = self.expect(T::LParen);
        let mut args = Vec::new();
        let mut labels: Vec<Option<NodeId>> = Vec::new();
        let mut has_labels = false;
        let mut ellipsis = Pos::NONE;
        while !matches!(self.tok.kind, T::RParen | T::Eof) {
            if self.tok.kind == T::Ellipsis {
                ellipsis = self.tok.pos;
                self.next();
                if self.tok.kind == T::Comma {
                    self.next();
                }
                break;
            }
            let label = self.parse_call_arg_label();
            args.push(self.parse_rhs());
            if label.is_some() || has_labels {
                if !has_labels {
                    has_labels = true;
                    labels = vec![None; args.len() - 1];
                }
                labels.push(label);
            }
            if !self.at_comma(&[T::RParen]) {
                break;
            }
            self.next();
        }
        let rparen = self.expect_closing(T::RParen);
        let e = self.tree.push(Node::Call {
            fun,
            lparen,
            args,
            labels,
            ellipsis,
            rparen,
        });
        self.close_list();
        self.close(c, e)
    }

    fn parse_call_arg_label(&mut self) -> Option<NodeId> {
        if self.tok.kind != T::Ident || self.peek() != T::Colon {
            return None;
        }
        let label = self.parse_ident();
        self.expect(T::Colon);
        Some(label)
    }

    fn consume_decl_comma(&mut self) {
        if self.at_comma(&[T::RBrace, T::Eof]) {
            self.next();
        }
    }

    fn parse_field_list(&mut self) -> Vec<NodeId> {
        let mut list = Vec::new();
        self.open_list();
        while !matches!(self.tok.kind, T::RBrace | T::Eof) {
            match self.tok.kind {
                T::Attribute => {
                    list.push(self.parse_attribute());
                    self.consume_decl_comma();
                }
                T::Ellipsis => {
                    let c = self.open_comments();
                    let e = self.tree.push(Node::Ellipsis {
                        pos: self.tok.pos,
                        ty: None,
                    });
                    self.next();
                    self.close_node(c, Some(e));
                    list.push(e);
                    self.consume_decl_comma();
                }
                _ => {
                    let before = self.tok.span.start;
                    if let Some(d) = self.parse_field() {
                        list.push(d);
                    }
                    if self.tok.span.start == before && self.tok.kind != T::Eof {
                        // No progress: bail out rather than loop.
                        self.failed = true;
                        self.next();
                    }
                }
            }
            if self.failed && self.depth > MAX_DEPTH {
                break;
            }
        }
        self.close_list();
        list
    }

    fn parse_let_decl(&mut self) -> (Option<NodeId>, Option<NodeId>) {
        let c = self.open_comments();
        let let_pos = self.tok.pos;
        let let_span = self.tok.span;
        self.expect(T::Let);
        if self.tok.kind != T::Ident {
            self.close_node(c, None);
            let id = self.keyword_ident(let_pos, let_span);
            return (None, Some(id));
        }
        let ident = self.parse_ident();
        self.expect(T::Bind);
        let expr = self.parse_rhs();
        self.consume_decl_comma();
        let d = self.tree.push(Node::Let {
            pos: let_pos,
            ident,
            expr,
        });
        self.close_node(c, Some(d));
        (Some(d), None)
    }

    fn parse_comprehension(&mut self) -> (Option<NodeId>, Option<NodeId>) {
        let c = self.open_comments();
        let (tpos, tspan) = (self.tok.pos, self.tok.span);
        let (clauses, fc) = self.parse_comprehension_clauses();
        if let Some(fc) = fc {
            let ident = self.keyword_ident(tpos, tspan);
            self.close_node(fc, Some(ident));
            self.close_node(c, None);
            return (None, Some(ident));
        }
        let d = self.comprehension_rest(clauses, T::RBrace);
        self.close_node(c, Some(d));
        (Some(d), None)
    }

    /// The part of a comprehension after its clauses, shared by struct and list contexts.
    fn comprehension_rest(&mut self, clauses: Vec<NodeId>, closer: T) -> NodeId {
        let sc = self.open_comments();
        let value = self.parse_struct();
        self.close_node(sc, Some(value));
        let fallback = if matches!(self.tok.kind, T::Else | T::Fallback | T::Otherwise) {
            Some(self.parse_fallback_clause())
        } else {
            None
        };
        if self.at_comma(&[closer]) {
            self.next();
        }
        self.tree.push(Node::Comprehension {
            clauses,
            value,
            fallback,
        })
    }

    fn parse_field(&mut self) -> Option<NodeId> {
        self.depth += 1;
        let c = self.open_comments();
        let tok = self.tok.kind;
        let from = self.tok.pos;
        let d = self.parse_field_inner(tok, from);
        self.close_node(c, d);
        self.depth -= 1;
        d
    }

    fn parse_field_inner(&mut self, tok: T, from: Pos) -> Option<NodeId> {
        let (label, expr, decl, ok) = self.parse_label(false);
        if decl.is_some() {
            return decl;
        }
        if !ok {
            let expr = match expr {
                Some(e) => e,
                None => self.parse_rhs(),
            };
            if matches!(self.tree.node(expr), Node::Alias { .. }) {
                self.failed = true;
                self.consume_decl_comma();
                return Some(self.tree.push(Node::BadDecl { from }));
            }
            let e = self.tree.push(Node::Embed { expr });
            self.consume_decl_comma();
            return Some(e);
        }
        let mut fd = FieldData {
            label,
            alias: self.parse_postfix_alias(),
            ..FieldData::default()
        };
        self.parse_constraint(&mut fd);
        match self.tok.kind {
            T::Colon => {}
            T::Comma | T::RBrace | T::Eof => {
                if self.tok.kind == T::Comma {
                    self.expect_comma();
                }
                let is_alias =
                    expr.is_some_and(|e| matches!(self.tree.node(e), Node::Alias { .. }));
                if !is_alias
                    && matches!(
                        tok,
                        T::Ident
                            | T::LBrack
                            | T::LParen
                            | T::String
                            | T::Interpolation
                            | T::Null
                            | T::True
                            | T::False
                            | T::For
                            | T::If
                            | T::Let
                            | T::In
                            | T::Try
                            | T::Else
                            | T::Fallback
                            | T::Otherwise
                    )
                    && let Some(expr) = expr
                {
                    return Some(self.tree.push(Node::Embed { expr }));
                }
                self.failed = true;
                return Some(self.tree.push(Node::BadDecl { from }));
            }
            _ => {
                self.failed = true;
                return Some(self.tree.push(Node::BadDecl { from }));
            }
        }
        fd.token_pos = self.tok.pos;
        self.expect(T::Colon);

        // Chained labels: collect the fields, then nest them from the inside out.
        let mut chain = vec![fd];
        let value = loop {
            let (label, expr, _, ok) = self.parse_label(true);
            if !ok || !matches!(self.tok.kind, T::Colon | T::Option | T::Not | T::Tilde) {
                break match expr {
                    Some(e) => e,
                    None => self.parse_rhs(),
                };
            }
            let mut f = FieldData {
                label,
                alias: self.parse_postfix_alias(),
                ..FieldData::default()
            };
            self.parse_constraint(&mut f);
            f.token_pos = self.tok.pos;
            self.expect(T::Colon);
            chain.push(f);
        };
        let attrs = self.parse_attributes();
        self.consume_decl_comma();

        let mut value = Some(value);
        let mut attrs = Some(attrs);
        let mut last = None;
        while let Some(mut f) = chain.pop() {
            f.value = value.take();
            if let Some(a) = attrs.take() {
                f.attrs = a;
            }
            let id = self.tree.push(Node::Field(f));
            if !chain.is_empty() {
                value = Some(self.tree.push(Node::Struct {
                    hash: Pos::NONE,
                    lbrace: Pos::NONE,
                    elts: vec![id],
                    rbrace: Pos::NONE,
                }));
            }
            last = Some(id);
        }
        last
    }

    fn parse_constraint(&mut self, f: &mut FieldData) {
        match self.tok.kind {
            T::Option => {
                f.constraint = Constraint::Optional;
                self.next();
            }
            T::Not => {
                f.constraint = Constraint::Required;
                self.next();
            }
            _ => {}
        }
    }

    fn parse_attributes(&mut self) -> Vec<NodeId> {
        let mut attrs = Vec::new();
        self.open_list();
        while self.tok.kind == T::Attribute {
            attrs.push(self.parse_attribute());
        }
        self.close_list();
        attrs
    }

    fn parse_attribute(&mut self) -> NodeId {
        let c = self.open_comments();
        let a = self.tree.push(Node::Attribute {
            pos: self.tok.pos,
            text: self.lit_str(),
        });
        self.next();
        self.close(c, a)
    }

    /// Go's `parseLabel`: `(label, expr, decl, ok)`.
    fn parse_label(&mut self, rhs: bool) -> (Option<NodeId>, Option<NodeId>, Option<NodeId>, bool) {
        let mut label = None;
        let mut ok = false;
        let mut expr = None;
        match self.tok.kind {
            T::For | T::If | T::Try => {
                if rhs {
                    expr = Some(self.parse_expr());
                } else {
                    let (comp, ident) = self.parse_comprehension();
                    if comp.is_some() {
                        return (None, None, comp, false);
                    }
                    expr = ident;
                }
            }
            T::Else | T::Fallback | T::Otherwise => expr = Some(self.parse_expr()),
            T::Let => {
                let (decl, ident) = self.parse_let_decl();
                if decl.is_some() {
                    return (None, None, decl, false);
                }
                expr = ident;
            }
            T::Ident
            | T::String
            | T::Interpolation
            | T::LParen
            | T::Null
            | T::True
            | T::False
            | T::In
            | T::Func => expr = Some(self.parse_expr()),
            T::LBrack => {
                let e = self.parse_rhs();
                expr = Some(e);
                if matches!(self.tree.node(e), Node::List { .. }) {
                    label = Some(e);
                    ok = true;
                }
            }
            _ => {}
        }
        if let Some(e) = expr {
            match self.tree.node(e) {
                Node::BasicLit { kind, .. } => {
                    if matches!(kind, T::String | T::Null | T::True | T::False | T::Func) {
                        label = Some(e);
                        ok = true;
                    }
                }
                Node::Ident { .. } => {
                    let a = self.parse_alias(e);
                    expr = Some(a);
                    if let Node::Alias { expr: ae, .. } = self.tree.node(a) {
                        ok = is_label(self.tree.node(*ae));
                        if ok {
                            label = Some(a);
                        }
                    } else {
                        label = Some(e);
                        ok = true;
                    }
                }
                n if is_label(n) => {
                    label = Some(e);
                    ok = true;
                }
                _ => {}
            }
        }
        (label, expr, None, ok)
    }

    fn parse_struct(&mut self) -> NodeId {
        let lbrace = self.expect(T::LBrace);
        let elts = if self.tok.kind == T::RBrace {
            Vec::new()
        } else {
            self.parse_field_list()
        };
        let rbrace = self.expect_closing(T::RBrace);
        self.tree.push(Node::Struct {
            hash: Pos::NONE,
            lbrace,
            elts,
            rbrace,
        })
    }

    /// Go's `parseComprehensionClauses`: the clauses, or the open comment state of a keyword
    /// that turned out to be a label.
    fn parse_comprehension_clauses(&mut self) -> (Vec<NodeId>, Option<usize>) {
        let mut clauses = Vec::new();
        let mut first = true;
        loop {
            match self.tok.kind {
                T::For => {
                    let c = self.open_comments();
                    let for_pos = self.expect(T::For);
                    if first
                        && matches!(
                            self.tok.kind,
                            T::Colon | T::Bind | T::Option | T::Not | T::Comma | T::Eof
                        )
                    {
                        return (Vec::new(), Some(c));
                    }
                    let mut key = None;
                    let mut value = self.parse_ident();
                    if self.tok.kind == T::Comma {
                        self.expect(T::Comma);
                        key = Some(value);
                        value = self.parse_ident();
                    }
                    self.set_pos(c, 4);
                    self.expect(T::In);
                    let source = self.parse_rhs();
                    let cl = self.tree.push(Node::For {
                        pos: for_pos,
                        key,
                        value,
                        source,
                    });
                    clauses.push(self.close(c, cl));
                }
                T::If => {
                    let c = self.open_comments();
                    let if_pos = self.expect(T::If);
                    if first {
                        let next_is_colon = self.tok.kind == T::Not && self.peek() == T::Colon;
                        match self.tok.kind {
                            T::Colon | T::Bind | T::Option | T::Comma | T::Eof => {
                                return (Vec::new(), Some(c));
                            }
                            T::Not if next_is_colon => return (Vec::new(), Some(c)),
                            _ => {}
                        }
                    }
                    let cond = self.parse_rhs();
                    let cl = self.tree.push(Node::If { pos: if_pos, cond });
                    clauses.push(self.close(c, cl));
                }
                T::Let => {
                    let c = self.open_comments();
                    let let_pos = self.expect(T::Let);
                    let ident = self.parse_ident();
                    self.expect(T::Bind);
                    let expr = self.parse_rhs();
                    let cl = self.tree.push(Node::Let {
                        pos: let_pos,
                        ident,
                        expr,
                    });
                    clauses.push(self.close(c, cl));
                }
                T::Try => {
                    let c = self.open_comments();
                    let try_pos = self.expect(T::Try);
                    if first
                        && matches!(
                            self.tok.kind,
                            T::Colon | T::Bind | T::Option | T::Not | T::Comma | T::Eof
                        )
                    {
                        return (Vec::new(), Some(c));
                    }
                    let (mut ident, mut expr) = (None, None);
                    if self.tok.kind == T::Ident {
                        ident = Some(self.parse_ident());
                        self.expect(T::Bind);
                        expr = Some(self.parse_rhs());
                    }
                    let cl = self.tree.push(Node::Try {
                        pos: try_pos,
                        ident,
                        expr,
                    });
                    clauses.push(self.close(c, cl));
                }
                _ => return (clauses, None),
            }
            if self.tok.kind == T::Comma {
                self.next();
            }
            first = false;
        }
    }

    fn parse_fallback_clause(&mut self) -> NodeId {
        let c = self.open_comments();
        let pos = self.tok.pos;
        self.next();
        let body = self.parse_struct();
        let f = self.tree.push(Node::Fallback { pos, body });
        self.close(c, f)
    }

    /// Go's `parseClosedLiteral`: `#{...}` or `#[...]`, if the current `#` starts one.
    fn parse_closed_literal(&mut self) -> Option<NodeId> {
        let hash = self.tok.pos;
        let off = self.tok.span.start;
        let next = self.peek_tok()?;
        let adjacent = next.span.start == off + 1;
        let is_closed_list = self.syntax.closed_lists.binary_search(&off).is_ok();
        if next.kind == T::LBrace && adjacent {
            self.next();
            let s = self.parse_struct();
            if let Node::Struct { hash: h, .. } = self.tree.node_mut(s) {
                *h = hash;
            }
            return Some(s);
        }
        if next.kind == T::LBrack && adjacent && is_closed_list {
            self.next();
            let l = self.parse_list();
            if let Node::List { hash: h, .. } = self.tree.node_mut(l) {
                *h = hash;
            }
            return Some(l);
        }
        None
    }

    fn parse_func(&mut self) -> NodeId {
        let fpos = self.tok.pos;
        let fspan = self.tok.span;
        let func = self.expect(T::Func);
        if matches!(
            self.tok.kind,
            T::Colon | T::Bind | T::Option | T::Comma | T::Eof
        ) {
            return self.keyword_ident(fpos, fspan);
        }
        let lparen = self.expect(T::LParen);
        let (params, ellipsis) = self.parse_func_params();
        let rparen = self.expect_closing(T::RParen);
        let (mut ret, mut body) = (None, None);
        if self.tok.kind == T::RArrow {
            self.next();
            ret = Some(self.parse_expr());
            if self.tok.kind == T::Colon {
                self.next();
                body = Some(self.parse_expr());
            }
        } else if self.tok.kind == T::Colon {
            self.next();
            body = Some(self.parse_expr());
        }
        self.tree.push(Node::Func {
            func,
            lparen,
            params,
            ellipsis,
            rparen,
            ret,
            body,
        })
    }

    fn parse_func_params(&mut self) -> (Vec<NodeId>, Pos) {
        let mut list = Vec::new();
        let mut ellipsis = Pos::NONE;
        self.open_list();
        while !matches!(self.tok.kind, T::RParen | T::Eof) {
            if self.tok.kind == T::Ellipsis {
                let pos = self.tok.pos;
                self.next();
                if !matches!(self.tok.kind, T::Comma | T::RParen | T::Eof) {
                    self.failed = true;
                    self.parse_expr();
                }
                if ellipsis == Pos::NONE {
                    ellipsis = pos;
                }
                self.expect_comma();
                continue;
            }
            let before = self.tok.span.start;
            list.push(self.parse_func_param());
            self.expect_comma();
            if self.tok.span.start == before {
                self.failed = true;
                break;
            }
        }
        self.close_list();
        (list, ellipsis)
    }

    fn parse_func_param(&mut self) -> NodeId {
        let c = self.open_comments();
        let mut f = FieldData::default();
        if self.tok.kind == T::Ident
            && matches!(self.peek(), T::Colon | T::Option | T::Not | T::Tilde)
        {
            f.label = Some(self.parse_ident());
            f.alias = self.parse_postfix_alias();
            self.parse_constraint(&mut f);
            f.token_pos = self.expect(T::Colon);
        }
        f.value = Some(self.parse_expr());
        if self.tok.kind == T::Bind {
            f.equal = self.tok.pos;
            self.next();
            f.default = Some(self.parse_expr());
        }
        f.attrs = self.parse_attributes();
        let p = self.tree.push(Node::FuncParam(f));
        self.close(c, p)
    }

    fn parse_list(&mut self) -> NodeId {
        let lbrack = self.expect(T::LBrack);
        let mut elts = self.parse_list_elements();
        if self.tok.kind == T::Ellipsis {
            let e = self.tree.push(Node::Ellipsis {
                pos: self.tok.pos,
                ty: None,
            });
            elts.push(e);
            self.next();
            if !matches!(self.tok.kind, T::Comma | T::RBrack) {
                let t = self.parse_rhs();
                if let Node::Ellipsis { ty, .. } = self.tree.node_mut(e) {
                    *ty = Some(t);
                }
            }
            if self.at_comma(&[T::RBrack]) {
                self.next();
            }
        }
        let rbrack = self.expect_closing(T::RBrack);
        self.tree.push(Node::List {
            hash: Pos::NONE,
            lbrack,
            elts,
            rbrack,
        })
    }

    fn parse_list_elements(&mut self) -> Vec<NodeId> {
        let mut list = Vec::new();
        self.open_list();
        while !matches!(self.tok.kind, T::RBrack | T::Ellipsis | T::Eof) {
            let before = self.tok.span.start;
            let (e, ok) = self.parse_list_element();
            list.push(e);
            if !ok || self.tok.span.start == before {
                break;
            }
        }
        self.close_list();
        list
    }

    fn parse_list_element(&mut self) -> (NodeId, bool) {
        let c = self.open_comments();
        let (e, ok) = self.parse_list_element_inner();
        self.close_node(c, Some(e));
        (e, ok)
    }

    fn parse_list_element_inner(&mut self) -> (NodeId, bool) {
        let mut expr = match self.tok.kind {
            T::For | T::If | T::Try => {
                let (tpos, tspan) = (self.tok.pos, self.tok.span);
                let (clauses, fc) = self.parse_comprehension_clauses();
                match fc {
                    None => return (self.comprehension_rest(clauses, T::RBrack), true),
                    Some(fc) => {
                        let id = self.keyword_ident(tpos, tspan);
                        self.close_node(fc, Some(id));
                        id
                    }
                }
            }
            _ => self.parse_unary_expr(),
        };
        expr = self.parse_binary_expr_tail(1, expr);
        expr = self.parse_alias(expr);
        if !self.at_comma(&[T::RBrack, T::For, T::If]) {
            return (expr, false);
        }
        self.next();
        (expr, true)
    }

    fn parse_alias(&mut self, lhs: NodeId) -> NodeId {
        if self.tok.kind != T::Bind {
            return lhs;
        }
        self.next();
        let expr = self.parse_rhs();
        if matches!(self.tree.node(lhs), Node::Ident { .. }) {
            return self.tree.push(Node::Alias { ident: lhs, expr });
        }
        self.failed = true;
        expr
    }

    fn parse_postfix_alias(&mut self) -> Option<NodeId> {
        if self.tok.kind != T::Tilde {
            return None;
        }
        let tilde = self.tok.pos;
        self.next();
        match self.tok.kind {
            T::LParen => {
                self.next();
                if self.tok.kind != T::Ident {
                    self.failed = true;
                    return None;
                }
                let k = self.parse_ident();
                if self.tok.kind == T::RParen {
                    self.next();
                    return Some(self.tree.push(Node::PostfixAlias {
                        tilde,
                        label: None,
                        field: k,
                    }));
                }
                self.expect(T::Comma);
                if self.tok.kind != T::Ident {
                    self.failed = true;
                    return None;
                }
                let v = self.parse_ident();
                self.expect(T::RParen);
                Some(self.tree.push(Node::PostfixAlias {
                    tilde,
                    label: Some(k),
                    field: v,
                }))
            }
            T::Ident => {
                let field = self.parse_ident();
                Some(self.tree.push(Node::PostfixAlias {
                    tilde,
                    label: None,
                    field,
                }))
            }
            _ => {
                self.failed = true;
                None
            }
        }
    }

    fn parse_primary_expr(&mut self) -> NodeId {
        let mut x = self.parse_operand();
        loop {
            match self.tok.kind {
                T::Period => {
                    let c = self.open_comments();
                    self.set_pos(c, 1);
                    self.next();
                    let sel = match self.tok.kind {
                        T::Ident => Some(self.parse_ident()),
                        T::String
                            if self.lit().starts_with('"') && !self.lit().starts_with("\"\"") =>
                        {
                            let s = self.tree.push(Node::BasicLit {
                                pos: self.tok.pos,
                                kind: T::String,
                                value: self.lit_str(),
                            });
                            self.next();
                            Some(s)
                        }
                        k if is_keyword(k) => Some(self.parse_key_ident()),
                        _ => None,
                    };
                    x = if let Some(sel) = sel {
                        let s = self.tree.push(Node::Selector { x, sel });
                        self.wrap_optional(s)
                    } else {
                        self.failed = true;
                        let sel = self.tree.push(Node::Ident {
                            pos: self.tok.pos,
                            name: self.lit_str(),
                        });
                        self.tree.push(Node::Selector { x, sel })
                    };
                    self.close_node(c, Some(x));
                }
                T::LBrack => x = self.parse_index_or_slice(x),
                T::LParen => x = self.parse_call(x),
                T::Ellipsis => {
                    let pos = self.tok.pos;
                    let c = self.open_comments();
                    self.next();
                    let e = self.tree.push(Node::Postfix {
                        x,
                        op: T::Ellipsis,
                        pos,
                    });
                    x = self.close(c, e);
                }
                _ => return x,
            }
            if self.failed && self.tok.kind == T::Eof {
                return x;
            }
        }
    }

    fn parse_unary_expr(&mut self) -> NodeId {
        self.depth += 1;
        let r = if self.depth > MAX_DEPTH {
            self.failed = true;
            let x = self.tree.push(Node::BadExpr { from: self.tok.pos });
            while self.tok.kind != T::Eof {
                self.next();
            }
            x
        } else {
            match self.tok.kind {
                T::Add
                | T::Sub
                | T::Not
                | T::Mul
                | T::Lss
                | T::Leq
                | T::Geq
                | T::Gtr
                | T::Neq
                | T::Mat
                | T::NMat
                | T::Eql => {
                    let (pos, op) = (self.tok.pos, self.tok.kind);
                    let c = self.open_comments();
                    self.next();
                    let x = self.parse_unary_expr();
                    let u = self.tree.push(Node::Unary { pos, op, x });
                    self.close(c, u)
                }
                _ => self.parse_primary_expr(),
            }
        };
        self.depth -= 1;
        r
    }

    fn parse_binary_expr(&mut self, prec1: i32) -> NodeId {
        self.open_list();
        let x = self.parse_unary_expr();
        let x = self.parse_binary_expr_tail(prec1, x);
        self.close_list();
        x
    }

    fn parse_binary_expr_tail(&mut self, prec1: i32, mut x: NodeId) -> NodeId {
        loop {
            let op = self.tok.kind;
            let prec = precedence(op);
            if prec < prec1 {
                return x;
            }
            let c = self.open_comments();
            self.set_pos(c, 1);
            let pos = self.expect(op);
            let y = self.parse_binary_expr(prec + 1);
            let b = self.tree.push(Node::Binary { x, pos, op, y });
            x = self.close(c, b);
        }
    }

    fn parse_interpolation(&mut self) -> NodeId {
        let c = self.open_comments();
        self.open_list();
        let mut cc = self.open_comments();
        let mut last_lit = self.lit();
        let mut last = self.tree.push(Node::BasicLit {
            pos: self.tok.pos,
            kind: T::String,
            value: self.lit_str(),
        });
        self.next();
        let mut elts = vec![last];
        while last_lit.ends_with('(') {
            self.set_pos(c, 1);
            self.expect(T::LParen);
            self.close_node(cc, Some(last));
            elts.push(self.parse_rhs());
            cc = self.open_comments();
            if self.is_inserted_comma() {
                self.next();
            }
            if self.tok.kind != T::RParen {
                self.failed = true;
                break;
            }
            // Resume the string at the `)`, like Go's `ResumeInterpolation`.
            self.peeked = None;
            let start = self.tok.span.start;
            let seg = self.scanner.resume_interpolation();
            let _ = self.scanner.take_errors();
            let end = seg.span.end.max(start);
            last_lit = self.src.get(start as usize..end as usize).unwrap_or("");
            last = self.tree.push(Node::BasicLit {
                pos: self.tok.pos,
                kind: T::String,
                value: Str::src(start, end),
            });
            self.tok.span = Span::new(start, end);
            self.next();
            elts.push(last);
        }
        self.close_node(cc, Some(last));
        let e = self.tree.push(Node::Interpolation { elts });
        self.close_list();
        self.close(c, e)
    }

    fn parse_expr(&mut self) -> NodeId {
        let c = self.open_comments();
        let e = self.parse_binary_expr(1);
        self.close(c, e)
    }

    fn parse_rhs(&mut self) -> NodeId {
        self.parse_expr()
    }

    // ------------------------------------------------------------------
    // Declarations

    fn parse_import_spec(&mut self) -> NodeId {
        let c = self.open_comments();
        let name = if self.tok.kind == T::Ident {
            Some(self.parse_ident())
        } else {
            None
        };
        let pos = self.tok.pos;
        let value = if self.tok.kind == T::String {
            let v = self.lit_str();
            self.next();
            v
        } else {
            self.failed = true;
            Str::src(0, 0)
        };
        self.expect_comma();
        let path = self.tree.push(Node::BasicLit {
            pos,
            kind: T::String,
            value,
        });
        let spec = self.tree.push(Node::ImportSpec { name, path });
        self.close(c, spec)
    }

    fn parse_imports(&mut self) -> NodeId {
        let c = self.open_comments();
        let ident = self.parse_ident();
        let import = self.tree.pos(ident);
        let (mut lparen, mut rparen) = (Pos::NONE, Pos::NONE);
        let mut specs = Vec::new();
        if self.tok.kind == T::LParen {
            lparen = self.tok.pos;
            self.next();
            self.open_list();
            while !matches!(self.tok.kind, T::RParen | T::Eof) {
                let before = self.tok.span.start;
                specs.push(self.parse_import_spec());
                if self.tok.span.start == before {
                    self.failed = true;
                    break;
                }
            }
            self.close_list();
            rparen = self.expect(T::RParen);
            self.expect_comma();
        } else {
            specs.push(self.parse_import_spec());
        }
        let d = self.tree.push(Node::ImportDecl {
            import,
            lparen,
            specs,
            rparen,
        });
        self.close(c, d)
    }

    /// Go's `parseFile`. Returns the [`Node::File`].
    pub(crate) fn parse_file(&mut self) -> NodeId {
        let c = self.cur;
        self.open_list();
        let mut decls = Vec::new();
        while self.tok.kind == T::Attribute {
            decls.push(self.parse_attribute());
            self.consume_decl_comma();
        }
        if self.tok.kind == T::Ident && self.lit() == "package" {
            let pc = self.open_comments();
            let pos = self.tok.pos;
            self.expect(T::Ident);
            let name = self.parse_ident();
            let pkg = self.tree.push(Node::Package { pos, name });
            decls.push(pkg);
            self.expect_comma();
            self.close_node(pc, Some(pkg));
        }
        while self.tok.kind == T::Attribute {
            decls.push(self.parse_attribute());
            self.consume_decl_comma();
        }
        while self.tok.kind == T::Ident && self.lit() == "import" {
            decls.push(self.parse_imports());
        }
        decls.extend(self.parse_field_list());
        self.expect(T::Eof);
        self.close_list();
        let f = self.tree.push(Node::File { decls });
        if self.cur == c {
            self.close_node(c, Some(f));
        } else {
            self.failed = true;
        }
        f
    }
}

/// Whether a node implements Go's `ast.Label`.
fn is_label(n: &Node) -> bool {
    matches!(
        n,
        Node::Ident { .. }
            | Node::BasicLit { .. }
            | Node::Interpolation { .. }
            | Node::List { .. }
            | Node::Paren { .. }
            | Node::Alias { .. }
    )
}
