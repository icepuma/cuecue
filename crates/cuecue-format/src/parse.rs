//! Builds a [`Tree`] from source: a port of `cuelang.org/go/cue/parser` (v0.18.0) for valid input.
//!
//! The formatter needs Go's comment attachment exactly: which node each comment group hangs off
//! and at which `Position`. Go decides that from the order of parser events (`openComments`,
//! `closeNode`, a counter bumped per token), so this module mirrors the Go parser function by
//! function, comment bookkeeping included. Error recovery is left out: the caller only formats
//! files that `cuecue-syntax` parsed without diagnostics; anything unexpected sets
//! [`Parser::failed`] and parsing continues best-effort, never panicking.

mod decl;
mod expr;

use crate::tree::{Comment, Node, NodeId, Pos, RelPos, Str, Tree};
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
