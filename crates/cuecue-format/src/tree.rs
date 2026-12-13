//! The formatter's syntax tree: a port of the shape of Go's `cue/ast`, the input of `cue/format`.
//!
//! Every Go node pointer is a [`NodeId`] into one arena, so per-node side tables (comments, layout
//! flags) are plain vectors. Positions carry what the formatter reads from Go's `token.Pos`: the
//! byte offset (if any), the [`RelPos`] layout hint, and the scanner's comma and scanned bits.
//! Strings are [`Str`] handles into the source text or the tree's own text buffer, so building a
//! tree from source allocates no strings.
//!
//! Files are lowered to it from the `cuecue-syntax` AST (see the crate docs for why there are
//! two trees). [`Tree`] doubles as the builder for programmatic ASTs (the evaluator printing
//! values as CUE): create nodes with [`Tree::push`] and strings with [`Tree::intern`], leave positions at
//! [`Pos::NONE`] (or set a [`RelPos`] to request a layout), and print with [`crate::print`].

use std::collections::HashMap;

use cuecue_syntax::lexer::TokenKind;

/// Whitespace before a token, like Go's `token.RelPos`. The order matters: later variants are
/// stronger breaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelPos {
    /// No layout hint (programmatic trees).
    #[default]
    None = 0,
    /// An automatically inserted token (a newline comma).
    Elided = 1,
    NoSpace = 2,
    Blank = 3,
    Newline = 4,
    NewSection = 5,
}

impl From<cuecue_syntax::RelPos> for RelPos {
    fn from(r: cuecue_syntax::RelPos) -> RelPos {
        match r {
            cuecue_syntax::RelPos::NoSpace => RelPos::NoSpace,
            cuecue_syntax::RelPos::Blank => RelPos::Blank,
            cuecue_syntax::RelPos::Newline => RelPos::Newline,
            cuecue_syntax::RelPos::NewSection => RelPos::NewSection,
        }
    }
}

impl RelPos {
    fn from_bits(b: u8) -> RelPos {
        match b & 7 {
            1 => RelPos::Elided,
            2 => RelPos::NoSpace,
            3 => RelPos::Blank,
            4 => RelPos::Newline,
            5 => RelPos::NewSection,
            _ => RelPos::None,
        }
    }
}

const NO_OFFSET: u32 = u32::MAX;
const COMMA: u8 = 0x10;
const SCANNED: u8 = 0x20;

/// A token position: optional byte offset, [`RelPos`], and the scanner's comma/scanned bits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pos {
    off: u32,
    bits: u8,
}

impl Default for Pos {
    fn default() -> Self {
        Pos::NONE
    }
}

impl std::fmt::Debug for Pos {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Pos({:?}@{:?})", self.rel(), self.offset())
    }
}

impl Pos {
    /// No position at all (Go's `token.NoPos`).
    pub const NONE: Pos = Pos {
        off: NO_OFFSET,
        bits: 0,
    };

    /// A position without an offset, carrying only a layout hint.
    pub const fn rel_only(rel: RelPos) -> Pos {
        Pos {
            off: NO_OFFSET,
            bits: rel as u8,
        }
    }

    /// A scanned position at `off` (as a scanner sets it; Go's positions from source), with a
    /// comma after the token if `comma`. Tools that copy input positions into a built tree
    /// use it so the printer treats the tokens like parsed ones.
    pub const fn scanned(off: u32, rel: RelPos, comma: bool) -> Pos {
        Pos {
            off,
            bits: rel as u8 | SCANNED | if comma { COMMA } else { 0 },
        }
    }

    pub fn rel(self) -> RelPos {
        RelPos::from_bits(self.bits)
    }

    #[must_use]
    pub fn with_rel(self, rel: RelPos) -> Pos {
        Pos {
            off: self.off,
            bits: (self.bits & !7) | rel as u8,
        }
    }

    /// Go's `Pos.Add`: the position `n` bytes further, keeping the layout bits; a position
    /// without an offset is returned as it is.
    #[must_use]
    pub fn offset_by(self, n: u32) -> Pos {
        if !self.has_abs() {
            return self;
        }
        Pos {
            off: self.off + n,
            bits: self.bits,
        }
    }

    /// Go's `Pos.WithComma`.
    #[must_use]
    pub fn with_comma(self, comma: bool) -> Pos {
        Pos {
            off: self.off,
            bits: if comma {
                self.bits | COMMA
            } else {
                self.bits & !COMMA
            },
        }
    }

    /// Whether the position holds any information (Go's `IsValid`).
    pub fn is_valid(self) -> bool {
        self != Pos::NONE
    }

    /// Whether it has a byte offset (Go's `HasAbsPos`).
    pub fn has_abs(self) -> bool {
        self.off != NO_OFFSET
    }

    pub fn offset(self) -> Option<u32> {
        self.has_abs().then_some(self.off)
    }

    pub fn is_newline(self) -> bool {
        self.rel() >= RelPos::Newline
    }

    pub fn has_comma(self) -> bool {
        self.bits & COMMA != 0
    }

    pub fn is_scanned(self) -> bool {
        self.bits & SCANNED != 0
    }
}

/// Identifies a node in a [`Tree`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

/// A string held by a [`Tree`]: a slice of the source text or of the tree's own buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Str {
    start: u32,
    len: u32,
}

const EXTRA: u32 = 1 << 31;

impl Str {
    pub(crate) fn src(start: u32, end: u32) -> Str {
        Str {
            start,
            len: end - start,
        }
    }
}

/// `?` or `!` after a field label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Constraint {
    #[default]
    None,
    Optional,
    Required,
}

impl Constraint {
    pub fn as_str(self) -> &'static str {
        match self {
            Constraint::None => "",
            Constraint::Optional => "?",
            Constraint::Required => "!",
        }
    }
}

/// A field (Go `ast.Field`) or function parameter (`ast.FuncParam`).
#[derive(Clone, Debug, Default)]
pub struct FieldData {
    /// Always set for fields; optional for parameters.
    pub label: Option<NodeId>,
    pub alias: Option<NodeId>,
    pub constraint: Constraint,
    /// Position of the `:`.
    pub token_pos: Pos,
    pub value: Option<NodeId>,
    /// `= default` of a parameter.
    pub equal: Pos,
    pub default: Option<NodeId>,
    pub attrs: Vec<NodeId>,
}

/// One `//` comment.
#[derive(Clone, Copy, Debug)]
pub struct Comment {
    pub slash: Pos,
    /// The text including `//`.
    pub text: Str,
}

/// The node kinds of Go's `cue/ast`. Operators and literal kinds use the lexer's [`TokenKind`].
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub enum Node {
    BadExpr {
        from: Pos,
        to: Pos,
    },
    Bottom {
        pos: Pos,
    },
    Ident {
        pos: Pos,
        name: Str,
    },
    /// `kind` is Int, Float, String, Null, True or False.
    BasicLit {
        pos: Pos,
        kind: TokenKind,
        value: Str,
    },
    /// Alternating string fragments ([`Node::BasicLit`]) and expressions.
    Interpolation {
        elts: Vec<NodeId>,
    },
    Func {
        func: Pos,
        lparen: Pos,
        params: Vec<NodeId>,
        ellipsis: Pos,
        rparen: Pos,
        ret: Option<NodeId>,
        body: Option<NodeId>,
    },
    FuncParam(FieldData),
    Field(FieldData),
    Struct {
        hash: Pos,
        lbrace: Pos,
        elts: Vec<NodeId>,
        rbrace: Pos,
    },
    List {
        hash: Pos,
        lbrack: Pos,
        elts: Vec<NodeId>,
        rbrack: Pos,
    },
    Ellipsis {
        pos: Pos,
        ty: Option<NodeId>,
    },
    For {
        pos: Pos,
        key: Option<NodeId>,
        value: NodeId,
        source: NodeId,
    },
    If {
        pos: Pos,
        cond: NodeId,
    },
    Let {
        pos: Pos,
        ident: NodeId,
        expr: NodeId,
    },
    Try {
        pos: Pos,
        ident: Option<NodeId>,
        expr: Option<NodeId>,
    },
    Fallback {
        pos: Pos,
        body: NodeId,
    },
    Paren {
        lparen: Pos,
        x: NodeId,
        rparen: Pos,
    },
    Selector {
        x: NodeId,
        sel: NodeId,
    },
    Index {
        x: NodeId,
        lbrack: Pos,
        index: NodeId,
        rbrack: Pos,
    },
    Slice {
        x: NodeId,
        lbrack: Pos,
        low: Option<NodeId>,
        high: Option<NodeId>,
        rbrack: Pos,
    },
    Call {
        fun: NodeId,
        lparen: Pos,
        args: Vec<NodeId>,
        /// Empty, or one entry per argument.
        labels: Vec<Option<NodeId>>,
        ellipsis: Pos,
        rparen: Pos,
    },
    Unary {
        pos: Pos,
        op: TokenKind,
        x: NodeId,
    },
    Binary {
        x: NodeId,
        pos: Pos,
        op: TokenKind,
        y: NodeId,
    },
    /// `x?` or `x...`.
    Postfix {
        x: NodeId,
        op: TokenKind,
        pos: Pos,
    },
    /// Old-style `X=expr`.
    Alias {
        ident: NodeId,
        expr: NodeId,
    },
    PostfixAlias {
        tilde: Pos,
        label: Option<NodeId>,
        field: NodeId,
    },
    Comprehension {
        clauses: Vec<NodeId>,
        value: NodeId,
        fallback: Option<NodeId>,
    },
    Attribute {
        pos: Pos,
        text: Str,
    },
    CommentGroup {
        doc: bool,
        line: bool,
        position: i8,
        list: Vec<Comment>,
    },
    ImportSpec {
        name: Option<NodeId>,
        path: NodeId,
    },
    ImportDecl {
        import: Pos,
        lparen: Pos,
        specs: Vec<NodeId>,
        rparen: Pos,
    },
    Embed {
        expr: NodeId,
    },
    BadDecl {
        from: Pos,
        to: Pos,
    },
    Package {
        pos: Pos,
        name: NodeId,
    },
    File {
        decls: Vec<NodeId>,
    },
}

impl Pos {
    /// The position of a package clause built without positions: none, but a section break
    /// (`token.NewSection`, which Go's export sets on it) is kept.
    fn unpositioned(self) -> Pos {
        if self.rel() == RelPos::NewSection {
            Pos::rel_only(RelPos::NewSection)
        } else {
            Pos::NONE
        }
    }
}

impl Node {
    /// Drops the node's positions as for a tree built without them: Go's export gives none,
    /// but the package clause's section break ([`Pos::unpositioned`]).
    /// Comments and comprehension clauses keep theirs.
    pub(crate) fn unposition(&mut self) {
        // Go's export sets a section break on the package clause only.
        let package = matches!(self, Node::Package { .. });
        let ps: Vec<&mut Pos> = match self {
            Node::BadExpr { from, to } | Node::BadDecl { from, to } => vec![from, to],
            Node::Bottom { pos }
            | Node::Ident { pos, .. }
            | Node::BasicLit { pos, .. }
            | Node::Ellipsis { pos, .. }
            | Node::Unary { pos, .. }
            | Node::Binary { pos, .. }
            | Node::Postfix { pos, .. }
            | Node::Attribute { pos, .. }
            | Node::Package { pos, .. } => vec![pos],
            Node::Func {
                func,
                lparen,
                ellipsis,
                rparen,
                ..
            } => vec![func, lparen, ellipsis, rparen],
            Node::FuncParam(f) | Node::Field(f) => vec![&mut f.token_pos, &mut f.equal],
            Node::Struct {
                hash,
                lbrace,
                rbrace,
                ..
            } => vec![hash, lbrace, rbrace],
            Node::List {
                hash,
                lbrack,
                rbrack,
                ..
            } => vec![hash, lbrack, rbrack],
            Node::Paren { lparen, rparen, .. } => vec![lparen, rparen],
            Node::Index { lbrack, rbrack, .. } | Node::Slice { lbrack, rbrack, .. } => {
                vec![lbrack, rbrack]
            }
            Node::Call {
                lparen,
                ellipsis,
                rparen,
                ..
            } => vec![lparen, ellipsis, rparen],
            Node::PostfixAlias { tilde, .. } => vec![tilde],
            Node::ImportDecl {
                import,
                lparen,
                rparen,
                ..
            } => vec![import, lparen, rparen],
            // Comprehension clauses keep their source positions (Go's export `copyMeta`).
            Node::For { .. }
            | Node::If { .. }
            | Node::Let { .. }
            | Node::Try { .. }
            | Node::Fallback { .. }
            | Node::Interpolation { .. }
            | Node::Selector { .. }
            | Node::Alias { .. }
            | Node::Comprehension { .. }
            | Node::CommentGroup { .. }
            | Node::ImportSpec { .. }
            | Node::Embed { .. }
            | Node::File { .. } => Vec::new(),
        };
        for p in ps {
            *p = if package { p.unpositioned() } else { Pos::NONE };
        }
    }
}

/// An arena of [`Node`]s plus their comments; see the module docs.
#[derive(Clone, Debug)]
pub struct Tree<'a> {
    src: &'a str,
    extra: String,
    nodes: Vec<Node>,
    /// Per node, its index in `comment_lists` (0, an empty list, for most nodes: a `Vec`
    /// per node made large trees markedly slower to build).
    comment_of: Vec<u32>,
    comment_lists: Vec<Vec<NodeId>>,
}

impl<'a> Tree<'a> {
    /// An empty tree whose [`Str`]s may refer to `src`.
    pub fn new(src: &'a str) -> Self {
        Tree {
            src,
            extra: String::new(),
            nodes: Vec::with_capacity(src.len() / 4),
            comment_of: Vec::with_capacity(src.len() / 4),
            comment_lists: vec![Vec::new()],
        }
    }

    /// Adds a node.
    pub fn push(&mut self, n: Node) -> NodeId {
        #[allow(clippy::cast_possible_truncation)]
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(n);
        self.comment_of.push(0);
        id
    }

    /// Stores a string in the tree's own buffer.
    pub fn intern(&mut self, s: &str) -> Str {
        #[allow(clippy::cast_possible_truncation)]
        let start = self.extra.len() as u32 | EXTRA;
        self.extra.push_str(s);
        #[allow(clippy::cast_possible_truncation)]
        Str {
            start,
            len: s.len() as u32,
        }
    }

    pub fn text(&self, s: Str) -> &str {
        let (buf, start) = if s.start & EXTRA != 0 {
            (self.extra.as_str(), s.start & !EXTRA)
        } else {
            (self.src, s.start)
        };
        buf.get(start as usize..(start + s.len) as usize)
            .unwrap_or("")
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0 as usize]
    }

    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.0 as usize]
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The comment groups attached to a node, ordered by position.
    pub fn comments(&self, id: NodeId) -> &[NodeId] {
        &self.comment_lists[self.comment_of[id.0 as usize] as usize]
    }

    fn comments_mut(&mut self, id: NodeId) -> &mut Vec<NodeId> {
        let i = &mut self.comment_of[id.0 as usize];
        if *i == 0 {
            #[allow(clippy::cast_possible_truncation)]
            {
                *i = self.comment_lists.len() as u32;
            }
            self.comment_lists.push(Vec::new());
        }
        &mut self.comment_lists[*i as usize]
    }

    /// Go's `internal.NewComment`. A generated comment is either a leading
    /// doc group or a trailing line group, even when it spans several lines.
    pub fn new_comment(&mut self, doc: bool, text: &str) -> Option<NodeId> {
        if text.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        let mut buf = String::new();
        for line in text.split_inclusive('\n') {
            let words = line.split_whitespace();
            // Count Unicode characters after normalizing spaces. Only lines
            // over 100 columns are wrapped, and then to 80 columns.
            let wrap = line.len() > 97
                && 2 + words.clone().map(|w| w.chars().count() + 1).sum::<usize>() > 100;
            buf.clear();
            buf.push_str("//");
            let mut width = 2;
            for word in words {
                if wrap {
                    let n = 1 + word.chars().count();
                    if width + n > 80 && width > 3 {
                        list.push(Comment {
                            slash: Pos::NONE,
                            text: self.intern(&buf),
                        });
                        buf.truncate(2);
                        // Go counts the space after // on continuation lines.
                        width = 3;
                    }
                    width += n;
                }
                buf.push(' ');
                buf.push_str(word);
            }
            list.push(Comment {
                slash: Pos::NONE,
                text: self.intern(&buf),
            });
        }
        if list.last().is_some_and(|c| self.text(c.text) == "//") {
            list.pop();
        }
        Some(self.push(Node::CommentGroup {
            doc,
            line: !doc,
            position: if doc { 0 } else { 10 },
            list,
        }))
    }

    /// Attaches a comment group, keeping the list sorted by `position` (Go's `AddComment`).
    pub fn add_comment(&mut self, id: NodeId, cg: NodeId) {
        let p = self.cg_position(cg);
        let positions: Vec<i8> = self
            .comments(id)
            .iter()
            .map(|&g| self.cg_position(g))
            .collect();
        let list = self.comments_mut(id);
        list.push(cg);
        let mut i = list.len() - 1;
        while i > 0 && positions[i - 1] > p {
            list.swap(i - 1, i);
            i -= 1;
        }
    }

    pub fn set_comments(&mut self, id: NodeId, cgs: Vec<NodeId>) {
        if cgs.is_empty() && self.comment_of[id.0 as usize] == 0 {
            return;
        }
        *self.comments_mut(id) = cgs;
    }

    /// The `position` of a comment group (0 for other nodes).
    pub fn cg_position(&self, cg: NodeId) -> i8 {
        match self.node(cg) {
            Node::CommentGroup { position, .. } => *position,
            _ => 0,
        }
    }

    /// Whether comment group `cg` is a doc comment (Go's `CommentGroup.Doc`).
    pub fn cg_doc(&self, cg: NodeId) -> bool {
        matches!(self.node(cg), Node::CommentGroup { doc: true, .. })
    }

    pub(crate) fn cg_line(&self, cg: NodeId) -> bool {
        matches!(self.node(cg), Node::CommentGroup { line: true, .. })
    }

    pub fn cg_list(&self, cg: NodeId) -> &[Comment] {
        match self.node(cg) {
            Node::CommentGroup { list, .. } => list,
            _ => &[],
        }
    }

    /// Go's `n.Pos()`: the position of the node's first token.
    pub fn pos(&self, id: NodeId) -> Pos {
        self.pos_ref(id)
            .map_or(Pos::NONE, |(n, f)| self.read_pos(n, f))
    }

    /// Go's `ast.SetRelPos`: sets the relative position of the node's first token.
    pub fn set_rel(&mut self, id: NodeId, rel: RelPos) {
        if let Some((n, f)) = self.pos_ref(id) {
            let p = self.read_pos(n, f).with_rel(rel);
            self.write_pos(n, f, p);
        }
    }

    /// Go's `ast.SetPos`: sets the position of the node's first token.
    pub fn set_pos(&mut self, id: NodeId, p: Pos) {
        if let Some((n, f)) = self.pos_ref(id) {
            self.write_pos(n, f, p);
        }
    }

    /// The node and field holding `id`'s first position (Go's `pos()` pointer), if any.
    fn pos_ref(&self, mut id: NodeId) -> Option<(NodeId, PosField)> {
        loop {
            match self.node(id) {
                Node::Interpolation { elts } => id = *elts.first()?,
                Node::Struct {
                    hash, lbrace, elts, ..
                } => {
                    if hash.is_valid() {
                        return Some((id, PosField::Hash));
                    }
                    if *lbrace == Pos::NONE && !elts.is_empty() {
                        id = elts[0];
                    } else {
                        return Some((id, PosField::Main));
                    }
                }
                Node::List { hash, .. } => {
                    return Some((
                        id,
                        if hash.is_valid() {
                            PosField::Hash
                        } else {
                            PosField::Main
                        },
                    ));
                }
                Node::Selector { x, .. }
                | Node::Index { x, .. }
                | Node::Slice { x, .. }
                | Node::Binary { x, .. }
                | Node::Postfix { x, .. }
                | Node::Call { fun: x, .. }
                | Node::Embed { expr: x }
                | Node::Alias { ident: x, .. } => id = *x,
                Node::Field(f) => id = f.label?,
                Node::FuncParam(f) => id = f.label.or(f.value)?,
                Node::Comprehension { clauses, .. } => id = *clauses.first()?,
                Node::CommentGroup { list, .. } => {
                    return (!list.is_empty()).then_some((id, PosField::Main));
                }
                Node::ImportSpec { name, path } => id = name.unwrap_or(*path),
                Node::Package { pos, name } => {
                    if pos.is_valid() {
                        return Some((id, PosField::Main));
                    }
                    id = *name;
                }
                Node::File { decls } => id = *decls.first()?,
                _ => return Some((id, PosField::Main)),
            }
        }
    }

    fn read_pos(&self, id: NodeId, f: PosField) -> Pos {
        match (self.node(id), f) {
            (Node::Struct { hash, .. } | Node::List { hash, .. }, PosField::Hash) => *hash,
            (
                Node::Struct { lbrace: p, .. }
                | Node::List { lbrack: p, .. }
                | Node::BadExpr { from: p, .. }
                | Node::BadDecl { from: p, .. }
                | Node::Bottom { pos: p }
                | Node::Ident { pos: p, .. }
                | Node::BasicLit { pos: p, .. }
                | Node::Func { func: p, .. }
                | Node::Ellipsis { pos: p, .. }
                | Node::For { pos: p, .. }
                | Node::If { pos: p, .. }
                | Node::Let { pos: p, .. }
                | Node::Try { pos: p, .. }
                | Node::Fallback { pos: p, .. }
                | Node::Paren { lparen: p, .. }
                | Node::Unary { pos: p, .. }
                | Node::PostfixAlias { tilde: p, .. }
                | Node::Attribute { pos: p, .. }
                | Node::ImportDecl { import: p, .. }
                | Node::Package { pos: p, .. },
                _,
            ) => *p,
            (Node::CommentGroup { list, .. }, _) => list.first().map_or(Pos::NONE, |c| c.slash),
            _ => Pos::NONE,
        }
    }

    fn write_pos(&mut self, id: NodeId, f: PosField, v: Pos) {
        match (self.node_mut(id), f) {
            (Node::Struct { hash, .. } | Node::List { hash, .. }, PosField::Hash) => *hash = v,
            (
                Node::Struct { lbrace: p, .. }
                | Node::List { lbrack: p, .. }
                | Node::BadExpr { from: p, .. }
                | Node::BadDecl { from: p, .. }
                | Node::Bottom { pos: p }
                | Node::Ident { pos: p, .. }
                | Node::BasicLit { pos: p, .. }
                | Node::Func { func: p, .. }
                | Node::Ellipsis { pos: p, .. }
                | Node::For { pos: p, .. }
                | Node::If { pos: p, .. }
                | Node::Let { pos: p, .. }
                | Node::Try { pos: p, .. }
                | Node::Fallback { pos: p, .. }
                | Node::Paren { lparen: p, .. }
                | Node::Unary { pos: p, .. }
                | Node::PostfixAlias { tilde: p, .. }
                | Node::Attribute { pos: p, .. }
                | Node::ImportDecl { import: p, .. }
                | Node::Package { pos: p, .. },
                _,
            ) => *p = v,
            (Node::CommentGroup { list, .. }, _) => {
                if let Some(c) = list.first_mut() {
                    c.slash = v;
                }
            }
            _ => {}
        }
    }

    /// The children of a node in Go's `ast.Walk` order, excluding comments.
    pub fn children(&self, id: NodeId, out: &mut Vec<NodeId>) {
        let opt = |out: &mut Vec<NodeId>, x: Option<NodeId>| out.extend(x);
        match self.node(id) {
            Node::Field(f) | Node::FuncParam(f) => {
                opt(out, f.label);
                opt(out, f.alias);
                opt(out, f.value);
                opt(out, f.default);
                out.extend_from_slice(&f.attrs);
            }
            Node::Func {
                params, ret, body, ..
            } => {
                out.extend_from_slice(params);
                opt(out, *ret);
                opt(out, *body);
            }
            Node::Struct { elts, .. } | Node::List { elts, .. } => out.extend_from_slice(elts),
            Node::Interpolation { elts } => out.extend_from_slice(elts),
            Node::Ellipsis { ty, .. } => opt(out, *ty),
            Node::Paren { x, .. } => out.push(*x),
            Node::Selector { x, sel } => out.extend([*x, *sel]),
            Node::Index { x, index, .. } => out.extend([*x, *index]),
            Node::Slice { x, low, high, .. } => {
                out.push(*x);
                opt(out, *low);
                opt(out, *high);
            }
            Node::Call {
                fun, args, labels, ..
            } => {
                out.push(*fun);
                out.extend(labels.iter().flatten());
                out.extend_from_slice(args);
            }
            Node::Unary { x, .. } | Node::Postfix { x, .. } => out.push(*x),
            Node::Binary { x, y, .. } => out.extend([*x, *y]),
            Node::ImportSpec { name, path } => {
                opt(out, *name);
                out.push(*path);
            }
            Node::ImportDecl { specs, .. } => out.extend_from_slice(specs),
            Node::Embed { expr } => out.push(*expr),
            Node::Let { ident, expr, .. } | Node::Alias { ident, expr } => {
                out.extend([*ident, *expr]);
            }
            Node::Try { ident, expr, .. } => {
                if let (Some(i), Some(e)) = (ident, expr) {
                    out.extend([*i, *e]);
                }
            }
            Node::PostfixAlias { label, field, .. } => {
                opt(out, *label);
                out.push(*field);
            }
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => {
                out.extend_from_slice(clauses);
                out.push(*value);
                opt(out, *fallback);
            }
            Node::File { decls } => out.extend_from_slice(decls),
            Node::Package { name, .. } => out.push(*name),
            Node::For {
                key, value, source, ..
            } => {
                opt(out, *key);
                out.extend([*value, *source]);
            }
            Node::If { cond, .. } => out.push(*cond),
            Node::Fallback { body, .. } => out.push(*body),
            _ => {}
        }
    }

    /// Removes `child` from the declarations of file or struct `id`.
    pub fn remove_child(&mut self, id: NodeId, child: NodeId) {
        if let Node::File { decls: elts } | Node::Struct { elts, .. } = self.node_mut(id) {
            elts.retain(|&e| e != child);
        }
    }

    /// Replaces the child `old` of `id` (one of [`Tree::children`]) by `new`.
    pub fn replace_child(&mut self, id: NodeId, old: NodeId, new: NodeId) {
        let set = |x: &mut NodeId| {
            if *x == old {
                *x = new;
            }
        };
        let opt = |x: &mut Option<NodeId>| {
            if *x == Some(old) {
                *x = Some(new);
            }
        };
        match self.node_mut(id) {
            Node::Field(f) | Node::FuncParam(f) => {
                opt(&mut f.label);
                opt(&mut f.alias);
                opt(&mut f.value);
                opt(&mut f.default);
                f.attrs.iter_mut().for_each(set);
            }
            Node::Func {
                params, ret, body, ..
            } => {
                params.iter_mut().for_each(set);
                opt(ret);
                opt(body);
            }
            Node::Struct { elts, .. }
            | Node::List { elts, .. }
            | Node::Interpolation { elts }
            | Node::File { decls: elts }
            | Node::ImportDecl { specs: elts, .. } => elts.iter_mut().for_each(set),
            Node::Ellipsis { ty, .. } => opt(ty),
            Node::Paren { x, .. }
            | Node::Unary { x, .. }
            | Node::Postfix { x, .. }
            | Node::Embed { expr: x }
            | Node::If { cond: x, .. }
            | Node::Fallback { body: x, .. }
            | Node::Package { name: x, .. } => set(x),
            Node::Selector { x, sel: y }
            | Node::Index { x, index: y, .. }
            | Node::Binary { x, y, .. }
            | Node::Let {
                ident: x, expr: y, ..
            }
            | Node::Alias { ident: x, expr: y } => {
                set(x);
                set(y);
            }
            Node::Slice { x, low, high, .. } => {
                set(x);
                opt(low);
                opt(high);
            }
            Node::Call {
                fun, args, labels, ..
            } => {
                set(fun);
                labels.iter_mut().for_each(opt);
                args.iter_mut().for_each(set);
            }
            Node::ImportSpec { name, path } => {
                opt(name);
                set(path);
            }
            Node::Try { ident, expr, .. } => {
                opt(ident);
                opt(expr);
            }
            Node::PostfixAlias { label, field, .. } => {
                opt(label);
                set(field);
            }
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => {
                clauses.iter_mut().for_each(set);
                set(value);
                opt(fallback);
            }
            Node::For {
                key, value, source, ..
            } => {
                opt(key);
                set(value);
                set(source);
            }
            _ => {}
        }
        let cs = self.comments(id).to_vec();
        if cs.contains(&old) {
            let cs = cs
                .into_iter()
                .map(|c| if c == old { new } else { c })
                .collect();
            self.set_comments(id, cs);
        }
    }

    /// Go's `ast.Walk` (pre-order with comment groups first), with an explicit stack.
    /// `before` returns whether to descend; `after` runs once a node's subtree is done.
    pub fn walk(
        &self,
        root: NodeId,
        before: &mut dyn FnMut(&Self, NodeId) -> bool,
        after: &mut dyn FnMut(&Self, NodeId),
    ) {
        enum Step {
            Enter(NodeId),
            Exit(NodeId),
        }
        let mut stack = vec![Step::Enter(root)];
        let mut kids = Vec::new();
        while let Some(s) = stack.pop() {
            match s {
                Step::Exit(n) => after(self, n),
                Step::Enter(n) => {
                    if !before(self, n) {
                        continue;
                    }
                    stack.push(Step::Exit(n));
                    kids.clear();
                    kids.extend_from_slice(self.comments(n));
                    if let Node::CommentGroup { .. } = self.node(n) {
                    } else {
                        self.children(n, &mut kids);
                    }
                    stack.extend(kids.iter().rev().map(|&k| Step::Enter(k)));
                }
            }
        }
    }

    /// The source text the tree's [`Str`]s refer to.
    pub fn source(&self) -> &'a str {
        self.src
    }

    /// Copies the subtree `id` of `from`, with its comments, into this tree. `from`'s source
    /// must appear in this tree's source at offset `base`: source strings and positions are
    /// moved by it, so that files joined into one tree keep their positions apart. `map` records
    /// the new node of every node copied.
    pub fn graft(
        &mut self,
        from: &Tree<'_>,
        id: NodeId,
        base: u32,
        map: &mut HashMap<NodeId, NodeId>,
    ) -> NodeId {
        self.copy(from, id, Some(base), map)
    }

    /// Copies the subtree `id` of `from`, with its comments and positions, into this tree,
    /// its strings into this tree's own text.
    pub fn copy_from(&mut self, from: &Tree<'_>, id: NodeId) -> NodeId {
        self.copy(from, id, None, &mut HashMap::new())
    }

    /// [`Tree::graft`] with `base`; else [`Tree::copy_from`].
    fn copy(
        &mut self,
        from: &Tree<'_>,
        id: NodeId,
        base: Option<u32>,
        map: &mut HashMap<NodeId, NodeId>,
    ) -> NodeId {
        let mut node = from.node(id).clone();
        if let Some(b) = base {
            node.shift_pos(b);
        }
        let str = |t: &mut Self, s: Str| match base {
            Some(b) => t.graft_str(from, s, b),
            None => t.intern(from.text(s)),
        };
        match &mut node {
            Node::Ident { name: s, .. }
            | Node::BasicLit { value: s, .. }
            | Node::Attribute { text: s, .. } => *s = str(self, *s),
            Node::CommentGroup { list, .. } => {
                for c in list {
                    c.text = str(self, c.text);
                }
            }
            _ => {}
        }
        let n = self.push(node);
        let mut kids = Vec::new();
        from.children(id, &mut kids);
        // Through placeholders no node has, so that a new id equal to an old one is not
        // replaced again.
        for (i, &k) in kids.iter().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            self.replace_child(n, k, NodeId(u32::MAX - i as u32));
        }
        for (i, &k) in kids.iter().enumerate() {
            let new = self.copy(from, k, base, map);
            #[allow(clippy::cast_possible_truncation)]
            self.replace_child(n, NodeId(u32::MAX - i as u32), new);
        }
        let cgs: Vec<NodeId> = from
            .comments(id)
            .iter()
            .map(|&cg| self.copy(from, cg, base, map))
            .collect();
        self.set_comments(n, cgs);
        map.insert(id, n);
        n
    }

    fn graft_str(&mut self, from: &Tree<'_>, s: Str, base: u32) -> Str {
        if s.start & EXTRA == 0 {
            Str {
                start: s.start + base,
                len: s.len,
            }
        } else {
            self.intern(from.text(s))
        }
    }
}

impl Node {
    /// Moves every position of the node by `n` bytes ([`Pos::offset_by`]).
    fn shift_pos(&mut self, n: u32) {
        let ps: Vec<&mut Pos> = match self {
            Node::BadExpr { from, to } | Node::BadDecl { from, to } => vec![from, to],
            Node::Bottom { pos }
            | Node::Ident { pos, .. }
            | Node::BasicLit { pos, .. }
            | Node::Ellipsis { pos, .. }
            | Node::Unary { pos, .. }
            | Node::Binary { pos, .. }
            | Node::Postfix { pos, .. }
            | Node::Attribute { pos, .. }
            | Node::Package { pos, .. }
            | Node::For { pos, .. }
            | Node::If { pos, .. }
            | Node::Let { pos, .. }
            | Node::Try { pos, .. }
            | Node::Fallback { pos, .. }
            | Node::PostfixAlias { tilde: pos, .. } => vec![pos],
            Node::Func {
                func,
                lparen,
                ellipsis,
                rparen,
                ..
            } => vec![func, lparen, ellipsis, rparen],
            Node::FuncParam(f) | Node::Field(f) => vec![&mut f.token_pos, &mut f.equal],
            Node::Struct {
                hash,
                lbrace,
                rbrace,
                ..
            } => vec![hash, lbrace, rbrace],
            Node::List {
                hash,
                lbrack,
                rbrack,
                ..
            } => vec![hash, lbrack, rbrack],
            Node::Paren { lparen, rparen, .. } => vec![lparen, rparen],
            Node::Index { lbrack, rbrack, .. } | Node::Slice { lbrack, rbrack, .. } => {
                vec![lbrack, rbrack]
            }
            Node::Call {
                lparen,
                ellipsis,
                rparen,
                ..
            } => vec![lparen, ellipsis, rparen],
            Node::ImportDecl {
                import,
                lparen,
                rparen,
                ..
            } => vec![import, lparen, rparen],
            Node::CommentGroup { list, .. } => list.iter_mut().map(|c| &mut c.slash).collect(),
            Node::Interpolation { .. }
            | Node::Selector { .. }
            | Node::Alias { .. }
            | Node::Comprehension { .. }
            | Node::ImportSpec { .. }
            | Node::Embed { .. }
            | Node::File { .. } => Vec::new(),
        };
        for p in ps {
            *p = p.offset_by(n);
        }
    }
}

#[derive(Clone, Copy)]
enum PosField {
    Main,
    Hash,
}
