//! Lowers a `cuecue-syntax` [`Ast`] to the formatter's Go-shaped [`Tree`].
//!
//! The AST carries Go's comment attachment ([`Ast::node_comments`], from a parse with
//! [`cuecue_syntax::ParseOptions::node_comments`]) but not every token position Go's `ast` keeps
//! (`:` of a field, the operator of a binary expression, ...). Those are recovered from the source:
//! between two tokens there is only whitespace and `//` comments, so the next token after an
//! offset is found by skipping both, and the previous one by skipping whitespace and the known
//! comment spans.

use crate::tree::{Comment, Constraint, FieldData, Node, NodeId, Pos, RelPos, Str, Tree};
use cuecue_syntax::lexer::TokenKind as T;
use cuecue_syntax::{
    Ast, BinaryOp, Clause, Decl, ExprId, ExprKind, Field, Ident, Label, NodeKey, NodeKind, Param,
    PostfixAlias, Span, UnaryOp,
};

/// Builds the tree for `ast` (parsed from `src`) and returns it with its [`Node::File`].
pub(crate) fn lower<'a>(ast: &Ast, src: &'a str) -> (Tree<'a>, NodeId) {
    let mut comments: Vec<Span> = ast
        .comments()
        .iter()
        .flat_map(|g| ast[g.comments].iter().copied())
        .collect();
    comments.sort_unstable_by_key(|s| s.end);
    let mut l = Lower {
        ast,
        src,
        tree: Tree::new(src),
        comments,
    };
    let root = l.file();
    (l.tree, root)
}

struct Lower<'s, 'a> {
    ast: &'s Ast,
    src: &'a str,
    tree: Tree<'a>,
    /// Every comment span, sorted by end.
    comments: Vec<Span>,
}

fn rel_of(r: cuecue_syntax::RelPos) -> RelPos {
    match r {
        cuecue_syntax::RelPos::NoSpace => RelPos::NoSpace,
        cuecue_syntax::RelPos::Blank => RelPos::Blank,
        cuecue_syntax::RelPos::Newline => RelPos::Newline,
        cuecue_syntax::RelPos::NewSection => RelPos::NewSection,
    }
}

fn unary_tok(op: UnaryOp) -> T {
    match op {
        UnaryOp::Pos => T::Add,
        UnaryOp::Neg => T::Sub,
        UnaryOp::Not => T::Not,
        UnaryOp::Default => T::Mul,
        UnaryOp::Lss => T::Lss,
        UnaryOp::Leq => T::Leq,
        UnaryOp::Gtr => T::Gtr,
        UnaryOp::Geq => T::Geq,
        UnaryOp::Neq => T::Neq,
        UnaryOp::Eql => T::Eql,
        UnaryOp::Mat => T::Mat,
        _ => T::NMat,
    }
}

fn binary_tok(op: BinaryOp) -> T {
    match op {
        BinaryOp::Or => T::Or,
        BinaryOp::And => T::And,
        BinaryOp::LOr => T::LOr,
        BinaryOp::LAnd => T::LAnd,
        BinaryOp::Eql => T::Eql,
        BinaryOp::Neq => T::Neq,
        BinaryOp::Lss => T::Lss,
        BinaryOp::Leq => T::Leq,
        BinaryOp::Gtr => T::Gtr,
        BinaryOp::Geq => T::Geq,
        BinaryOp::Mat => T::Mat,
        BinaryOp::NMat => T::NMat,
        BinaryOp::Add => T::Add,
        BinaryOp::Sub => T::Sub,
        BinaryOp::Mul => T::Mul,
        _ => T::Quo,
    }
}

impl Lower<'_, '_> {
    // ------------------------------------------------------------------
    // Source positions

    fn byte(&self, off: u32) -> u8 {
        self.src.as_bytes().get(off as usize).copied().unwrap_or(0)
    }

    /// Start of the first token at or after `off`.
    fn next_tok(&self, mut off: u32) -> u32 {
        let b = self.src.as_bytes();
        loop {
            match b.get(off as usize) {
                Some(b' ' | b'\t' | b'\r' | b'\n') => off += 1,
                Some(b'/') if b.get(off as usize + 1) == Some(&b'/') => {
                    while !matches!(b.get(off as usize), None | Some(b'\n')) {
                        off += 1;
                    }
                }
                _ => return off,
            }
        }
    }

    /// End of the last token before `off`.
    fn prev_tok_end(&self, mut off: u32) -> u32 {
        let b = self.src.as_bytes();
        loop {
            while off > 0 && matches!(b.get(off as usize - 1), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                off -= 1;
            }
            match self.comments.binary_search_by_key(&off, |s| s.end) {
                Ok(i) if off > 0 => off = self.comments[i].start,
                _ => return off,
            }
        }
    }

    /// The next token after `off` that is not a `,`.
    fn skip_commas(&self, mut off: u32) -> u32 {
        loop {
            let p = self.next_tok(off);
            if self.byte(p) != b',' {
                return p;
            }
            off = p + 1;
        }
    }

    /// The position of the token at `off`, as Go's scanner reports it.
    fn pos(&self, off: u32) -> Pos {
        let prev = self.prev_tok_end(off);
        let comma = prev > 0 && self.byte(prev - 1) == b',';
        Pos::scanned(off, rel_of(cuecue_syntax::RelPos::of(self.src, off)), comma)
    }

    fn span(&self, id: ExprId) -> Span {
        self.ast[id].span
    }

    // ------------------------------------------------------------------
    // Comments

    fn attach(&mut self, n: NodeId, kind: NodeKind, span: Span) {
        let groups = self.ast.node_comments(NodeKey::new(kind, span));
        if groups.is_empty() {
            return;
        }
        let mut ids = Vec::with_capacity(groups.len());
        for g in groups {
            let mut list: Vec<Comment> = self.ast[g.comments]
                .iter()
                .map(|s| Comment {
                    slash: Pos::scanned(
                        s.start,
                        rel_of(cuecue_syntax::RelPos::of(self.src, s.start)),
                        false,
                    ),
                    text: Str::src(s.start, s.end),
                })
                .collect();
            if let Some(first) = list.first_mut() {
                first.slash = first.slash.with_rel(rel_of(g.rel));
            }
            ids.push(self.tree.push(Node::CommentGroup {
                doc: g.doc,
                line: g.line,
                position: g.position,
                list,
            }));
        }
        self.tree.set_comments(n, ids);
    }

    /// Pushes `n` with the comments of the expression at `span`.
    fn push_expr(&mut self, n: Node, span: Span) -> NodeId {
        let id = self.tree.push(n);
        self.attach(id, NodeKind::Expr, span);
        id
    }

    // ------------------------------------------------------------------
    // File and declarations

    fn file(&mut self) -> NodeId {
        let ast = self.ast;
        let f = &ast.file;
        let mut head: Vec<(u32, NodeId)> = Vec::new();
        for &a in &ast[f.attrs] {
            head.push((a.span.start, self.attribute(a.span)));
        }
        if let Some(name) = f.package {
            let kw = self.prev_tok_end(name.span.start).saturating_sub(7);
            let name_id = self.ident(name);
            let p = self.tree.push(Node::Package {
                pos: self.pos(kw),
                name: name_id,
            });
            self.attach(p, NodeKind::Package, Span::new(kw, name.span.end));
            head.push((kw, p));
        }
        for d in ast.import_decls() {
            let mut specs = Vec::new();
            for s in &ast[d.specs] {
                let name = s.name.map(|n| self.ident(n));
                let path = self.tree.push(Node::BasicLit {
                    pos: self.pos(s.path.start),
                    kind: T::String,
                    value: Str::src(s.path.start, s.path.end),
                });
                let spec = self.tree.push(Node::ImportSpec { name, path });
                self.attach(spec, NodeKind::ImportSpec, s.span);
                specs.push(spec);
            }
            let n = self.tree.push(Node::ImportDecl {
                import: self.pos(d.span.start),
                lparen: d.lparen.map_or(Pos::NONE, |p| self.pos(p)),
                specs,
                rparen: d.rparen.map_or(Pos::NONE, |p| self.pos(p)),
            });
            self.attach(n, NodeKind::ImportDecl, d.span);
            head.push((d.span.start, n));
        }
        head.sort_by_key(|&(off, _)| off);
        let mut decls: Vec<NodeId> = head.into_iter().map(|(_, n)| n).collect();
        for d in &ast[f.decls] {
            decls.push(self.decl(d));
        }
        let file = self.tree.push(Node::File { decls });
        self.attach(file, NodeKind::File, Span::default());
        file
    }

    fn decl(&mut self, d: &Decl) -> NodeId {
        match *d {
            Decl::Field(f) => self.field(&f),
            Decl::Embed(e) => {
                let expr = self.expr(e);
                let n = self.tree.push(Node::Embed { expr });
                self.attach(n, NodeKind::Embed, self.span(e));
                n
            }
            Decl::Let { ident, expr, span } => {
                let ident = self.ident(ident);
                let expr = self.expr(expr);
                let n = self.tree.push(Node::Let {
                    pos: self.pos(span.start),
                    ident,
                    expr,
                });
                self.attach(n, NodeKind::Clause, span);
                n
            }
            Decl::Comprehension(e) => self.expr(e),
            Decl::Ellipsis(span) => self.push_expr(
                Node::Ellipsis {
                    pos: self.pos(span.start),
                    ty: None,
                },
                span,
            ),
            Decl::Attribute(a) => self.attribute(a.span),
            Decl::Bad(span) => self.tree.push(Node::BadDecl {
                from: self.pos(span.start),
            }),
            _ => self.tree.push(Node::BadDecl { from: Pos::NONE }),
        }
    }

    fn attribute(&mut self, span: Span) -> NodeId {
        let n = self.tree.push(Node::Attribute {
            pos: self.pos(span.start),
            text: Str::src(span.start, span.end),
        });
        self.attach(n, NodeKind::Attribute, span);
        n
    }

    fn ident(&mut self, id: Ident) -> NodeId {
        self.push_expr(
            Node::Ident {
                pos: self.pos(id.span.start),
                name: Str::src(id.span.start, id.span.end),
            },
            id.span,
        )
    }

    fn postfix_alias(&mut self, pa: Option<PostfixAlias>) -> Option<NodeId> {
        let pa = pa?;
        let label = pa.label.map(|l| self.ident(l));
        let field = self.ident(pa.field);
        Some(self.tree.push(Node::PostfixAlias {
            tilde: self.pos(pa.span.start),
            label,
            field,
        }))
    }

    /// The position of the `:` after a label ending at `end`.
    fn colon(&self, end: u32, pa: Option<PostfixAlias>, c: cuecue_syntax::Constraint) -> Pos {
        let mut p = self.next_tok(pa.map_or(end, |a| a.span.end));
        if c != cuecue_syntax::Constraint::Regular {
            p = self.next_tok(p + 1);
        }
        self.pos(p)
    }

    fn constraint(c: cuecue_syntax::Constraint) -> Constraint {
        match c {
            cuecue_syntax::Constraint::Optional => Constraint::Optional,
            cuecue_syntax::Constraint::Required => Constraint::Required,
            cuecue_syntax::Constraint::Regular => Constraint::None,
        }
    }

    fn field(&mut self, f: &Field) -> NodeId {
        let (mut label, end) = self.label(f.label);
        if let Some(a) = f.alias {
            let ident = self.ident(a);
            label = self.tree.push(Node::Alias { ident, expr: label });
        }
        let token_pos = self.colon(end, f.postfix_alias, f.constraint);
        let alias = self.postfix_alias(f.postfix_alias);
        let value = self.expr(f.value);
        let ast = self.ast;
        let attrs = ast[f.attrs]
            .iter()
            .map(|a| self.attribute(a.span))
            .collect();
        let n = self.tree.push(Node::Field(FieldData {
            label: Some(label),
            alias,
            constraint: Self::constraint(f.constraint),
            token_pos,
            value: Some(value),
            equal: Pos::NONE,
            default: None,
            attrs,
        }));
        self.attach(n, NodeKind::Field, f.span);
        n
    }

    /// A field label and the offset where it ends.
    fn label(&mut self, l: Label) -> (NodeId, u32) {
        match l {
            Label::Ident(id) => {
                let kind = match id.span.text(self.src) {
                    "null" => Some(T::Null),
                    "true" => Some(T::True),
                    "false" => Some(T::False),
                    _ => None,
                };
                let n = match kind {
                    Some(kind) => self.push_expr(
                        Node::BasicLit {
                            pos: self.pos(id.span.start),
                            kind,
                            value: Str::src(id.span.start, id.span.end),
                        },
                        id.span,
                    ),
                    None => self.ident(id),
                };
                (n, id.span.end)
            }
            Label::String(e) => (self.expr(e), self.span(e).end),
            Label::Dynamic(inner) => {
                let lp = self.prev_tok_end(self.span(inner).start).saturating_sub(1);
                let x = self.expr(inner);
                let rp = self.next_tok(self.span(inner).end);
                let n = self.push_expr(
                    Node::Paren {
                        lparen: self.pos(lp),
                        x,
                        rparen: self.pos(rp),
                    },
                    Span::new(lp, rp + 1),
                );
                (n, rp + 1)
            }
            Label::Pattern(elem) => {
                let lb = self.prev_tok_end(self.span(elem).start).saturating_sub(1);
                let x = self.expr(elem);
                let rb = self.skip_commas(self.span(elem).end);
                let n = self.push_expr(
                    Node::List {
                        hash: Pos::NONE,
                        lbrack: self.pos(lb),
                        elts: vec![x],
                        rbrack: self.pos(rb),
                    },
                    Span::new(lb, rb + 1),
                );
                (n, rb + 1)
            }
            Label::Bad(span) => (
                self.tree.push(Node::BadExpr {
                    from: self.pos(span.start),
                }),
                span.end,
            ),
            _ => (self.tree.push(Node::BadExpr { from: Pos::NONE }), 0),
        }
    }

    fn clause(&mut self, c: Clause) -> NodeId {
        let (n, span) = match c {
            Clause::For {
                key,
                value,
                source,
                span,
            } => {
                let key = key.map(|k| self.ident(k));
                let value = self.ident(value);
                let source = self.expr(source);
                let n = Node::For {
                    pos: self.pos(span.start),
                    key,
                    value,
                    source,
                };
                (n, span)
            }
            Clause::If { condition, span } => {
                let cond = self.expr(condition);
                let n = Node::If {
                    pos: self.pos(span.start),
                    cond,
                };
                (n, span)
            }
            Clause::Let { ident, expr, span } => {
                let ident = self.ident(ident);
                let expr = self.expr(expr);
                let n = Node::Let {
                    pos: self.pos(span.start),
                    ident,
                    expr,
                };
                (n, span)
            }
            Clause::Try { binding, span } => {
                let (ident, expr) = match binding {
                    Some((i, e)) => (Some(self.ident(i)), Some(self.expr(e))),
                    None => (None, None),
                };
                let n = Node::Try {
                    pos: self.pos(span.start),
                    ident,
                    expr,
                };
                (n, span)
            }
            _ => (Node::BadDecl { from: Pos::NONE }, Span::default()),
        };
        let id = self.tree.push(n);
        self.attach(id, NodeKind::Clause, span);
        id
    }

    fn param(&mut self, p: &Param) -> NodeId {
        let value_span = self.span(p.value);
        let start = p.label.map_or(value_span.start, |l| l.span.start);
        let mut f = FieldData::default();
        if let Some(l) = p.label {
            f.label = Some(self.ident(l));
            f.token_pos = self.colon(l.span.end, p.alias, p.constraint);
            f.alias = self.postfix_alias(p.alias);
            f.constraint = Self::constraint(p.constraint);
        }
        f.value = Some(self.expr(p.value));
        let mut end = value_span.end;
        if let Some(d) = p.default {
            f.equal = self.pos(self.next_tok(value_span.end));
            f.default = Some(self.expr(d));
            end = self.span(d).end;
        }
        let ast = self.ast;
        for a in &ast[p.attrs] {
            f.attrs.push(self.attribute(a.span));
            end = a.span.end;
        }
        let n = self.tree.push(Node::FuncParam(f));
        self.attach(n, NodeKind::Param, Span::new(start, end));
        n
    }

    // ------------------------------------------------------------------
    // Expressions

    fn lit(&mut self, kind: T, span: Span) -> NodeId {
        self.push_expr(
            Node::BasicLit {
                pos: self.pos(span.start),
                kind,
                value: Str::src(span.start, span.end),
            },
            span,
        )
    }

    fn opt_expr(&mut self, e: Option<ExprId>) -> Option<NodeId> {
        e.map(|e| self.expr(e))
    }

    fn expr(&mut self, id: ExprId) -> NodeId {
        let ast = self.ast;
        let e = ast[id];
        let span = e.span;
        let (start, end) = (span.start, span.end);
        let n = match e.kind {
            ExprKind::Binary { .. } => return self.binary(id),
            ExprKind::Bad => {
                return self.tree.push(Node::BadExpr {
                    from: self.pos(start),
                });
            }
            ExprKind::Bottom => Node::Bottom {
                pos: self.pos(start),
            },
            ExprKind::Null => return self.lit(T::Null, span),
            ExprKind::Bool(true) => return self.lit(T::True, span),
            ExprKind::Bool(false) => return self.lit(T::False, span),
            ExprKind::Int => return self.lit(T::Int, span),
            ExprKind::Float => return self.lit(T::Float, span),
            ExprKind::String => return self.lit(T::String, span),
            ExprKind::Interpolation { segments, exprs } => {
                let mut elts = Vec::new();
                let exprs = &ast[exprs];
                for (i, &seg) in ast[segments].iter().enumerate() {
                    elts.push(self.lit(T::String, seg));
                    if let Some(&x) = exprs.get(i) {
                        elts.push(self.expr(x));
                    }
                }
                Node::Interpolation { elts }
            }
            ExprKind::Ident(_) => Node::Ident {
                pos: self.pos(start),
                name: Str::src(start, end),
            },
            ExprKind::Struct { decls, closed } => {
                let (hash, lbrace, rbrace) = match self.byte(start) {
                    b'#' if closed => (
                        self.pos(start),
                        self.pos(start + 1),
                        self.pos(end.saturating_sub(1)),
                    ),
                    b'{' => (Pos::NONE, self.pos(start), self.pos(end.saturating_sub(1))),
                    // The implicit struct of a chained field `a: b: c`: no braces, and Go
                    // never attaches comments to it.
                    _ => {
                        let elts = ast[decls].iter().map(|d| self.decl(d)).collect();
                        return self.tree.push(Node::Struct {
                            hash: Pos::NONE,
                            lbrace: Pos::NONE,
                            elts,
                            rbrace: Pos::NONE,
                        });
                    }
                };
                let elts = ast[decls].iter().map(|d| self.decl(d)).collect();
                Node::Struct {
                    hash,
                    lbrace,
                    elts,
                    rbrace,
                }
            }
            ExprKind::List { elems, closed } => {
                let (hash, lbrack) = if closed && self.byte(start) == b'#' {
                    (self.pos(start), self.pos(start + 1))
                } else {
                    (Pos::NONE, self.pos(start))
                };
                let elts = ast[elems].iter().map(|&x| self.expr(x)).collect();
                Node::List {
                    hash,
                    lbrack,
                    elts,
                    rbrack: self.pos(end.saturating_sub(1)),
                }
            }
            ExprKind::Comprehension(c) => {
                let clauses = ast[c.clauses].iter().map(|&c| self.clause(c)).collect();
                let value = self.expr(c.value);
                let fallback = c.fallback.map(|body| {
                    let b = self.span(body);
                    let kw_end = self.prev_tok_end(b.start);
                    let kw = self.src.as_bytes()[..kw_end as usize]
                        .iter()
                        .rev()
                        .take_while(|c| c.is_ascii_alphabetic())
                        .count();
                    #[allow(clippy::cast_possible_truncation)]
                    let kw = kw_end - kw as u32;
                    let body = self.expr(body);
                    let n = self.tree.push(Node::Fallback {
                        pos: self.pos(kw),
                        body,
                    });
                    self.attach(n, NodeKind::Clause, Span::new(kw, b.end));
                    n
                });
                Node::Comprehension {
                    clauses,
                    value,
                    fallback,
                }
            }
            ExprKind::Ellipsis(ty) => Node::Ellipsis {
                pos: self.pos(start),
                ty: self.opt_expr(ty),
            },
            ExprKind::Paren(x) => Node::Paren {
                lparen: self.pos(start),
                x: self.expr(x),
                rparen: self.pos(end.saturating_sub(1)),
            },
            ExprKind::Selector { x, sel, quoted } => {
                let x = self.expr(x);
                let sel = if quoted {
                    self.tree.push(Node::BasicLit {
                        pos: self.pos(sel.span.start),
                        kind: T::String,
                        value: Str::src(sel.span.start, sel.span.end),
                    })
                } else {
                    self.ident(sel)
                };
                Node::Selector { x, sel }
            }
            ExprKind::Index { x, index } => {
                let lbrack = self.pos(self.next_tok(self.span(x).end));
                Node::Index {
                    x: self.expr(x),
                    lbrack,
                    index: self.expr(index),
                    rbrack: self.pos(end.saturating_sub(1)),
                }
            }
            ExprKind::Slice { x, lo, hi } => {
                let lbrack = self.pos(self.next_tok(self.span(x).end));
                Node::Slice {
                    x: self.expr(x),
                    lbrack,
                    low: self.opt_expr(lo),
                    high: self.opt_expr(hi),
                    rbrack: self.pos(end.saturating_sub(1)),
                }
            }
            ExprKind::Call {
                func,
                args,
                partial,
            } => {
                let lp = self.next_tok(self.span(func).end);
                let fun = self.expr(func);
                let args = &ast[args];
                let mut labels = Vec::new();
                if args.iter().any(|a| a.label.is_some()) {
                    labels = args
                        .iter()
                        .map(|a| a.label.map(|l| self.ident(l)))
                        .collect();
                }
                let arg_ids = args.iter().map(|a| self.expr(a.value)).collect();
                let ellipsis = if partial {
                    let after = args.last().map_or(lp + 1, |a| self.span(a.value).end);
                    self.pos(self.skip_commas(after))
                } else {
                    Pos::NONE
                };
                Node::Call {
                    fun,
                    lparen: self.pos(lp),
                    args: arg_ids,
                    labels,
                    ellipsis,
                    rparen: self.pos(end.saturating_sub(1)),
                }
            }
            ExprKind::Unary { op, x } => Node::Unary {
                pos: self.pos(start),
                op: unary_tok(op),
                x: self.expr(x),
            },
            ExprKind::Optional(x) => Node::Postfix {
                x: self.expr(x),
                op: T::Option,
                pos: self.pos(end.saturating_sub(1)),
            },
            ExprKind::Open(x) => Node::Postfix {
                x: self.expr(x),
                op: T::Ellipsis,
                pos: self.pos(end.saturating_sub(3)),
            },
            ExprKind::Alias { ident, expr } => Node::Alias {
                ident: self.ident(ident),
                expr: self.expr(expr),
            },
            ExprKind::Func(f) => {
                let lp = self.next_tok(start + 4);
                let params: Vec<NodeId> = ast[f.params].iter().map(|p| self.param(p)).collect();
                let mut after = ast[f.params].last().map_or(lp + 1, |p| {
                    let a = ast[p.attrs].last().map(|a| a.span.end);
                    let d = p.default.map(|d| self.span(d).end);
                    a.or(d).unwrap_or(self.span(p.value).end)
                });
                let mut ellipsis = Pos::NONE;
                if f.open {
                    let e = self.skip_commas(after);
                    ellipsis = self.pos(e);
                    after = e + 3;
                }
                let rparen = self.pos(self.skip_commas(after));
                Node::Func {
                    func: self.pos(start),
                    lparen: self.pos(lp),
                    params,
                    ellipsis,
                    rparen,
                    ret: self.opt_expr(f.ret),
                    body: self.opt_expr(f.body),
                }
            }
            _ => Node::BadExpr {
                from: self.pos(start),
            },
        };
        self.push_expr(n, span)
    }

    /// Binary chains are left-nested and can be very long: walk the left spine iteratively.
    fn binary(&mut self, id: ExprId) -> NodeId {
        let ast = self.ast;
        let mut spine = Vec::new();
        let mut cur = id;
        while let ExprKind::Binary { x, .. } = ast[cur].kind {
            spine.push(cur);
            cur = x;
        }
        let mut acc = self.expr(cur);
        for &b in spine.iter().rev() {
            let ExprKind::Binary { op, x, y } = ast[b].kind else {
                continue;
            };
            let pos = self.pos(self.next_tok(self.span(x).end));
            let y = self.expr(y);
            acc = self.push_expr(
                Node::Binary {
                    x: acc,
                    pos,
                    op: binary_tok(op),
                    y,
                },
                ast[b].span,
            );
        }
        acc
    }
}

#[cfg(test)]
mod tests {
    use crate::tree::{Node, NodeId, Tree};

    fn dump(t: &Tree<'_>, root: NodeId) -> Vec<String> {
        let mut out = Vec::new();
        t.walk(
            root,
            &mut |t, n| {
                let s = format!("{:?}", t.node(n));
                let mut o = String::new();
                let mut rest = s.as_str();
                while let Some(i) = rest.find("NodeId(") {
                    o.push_str(&rest[..i]);
                    rest = &rest[i..];
                    let j = rest.find(')').unwrap_or(rest.len() - 1);
                    o.push('N');
                    rest = &rest[j + 1..];
                }
                o.push_str(rest);
                if let Node::CommentGroup { .. } = t.node(n) {}
                out.push(o);
                true
            },
            &mut |_, _| {},
        );
        out
    }

    #[test]
    fn lowering_matches_parser() {
        let data = include_str!("../tests/data/fmt.txtar");
        let mut parts = data.split("\n-- ").skip(1).peekable();
        let (mut n, mut bad) = (0, 0);
        while let Some(sec) = parts.next() {
            let Some((header, body)) = sec.split_once(" --\n") else {
                continue;
            };
            let accepted = parts.peek().is_some_and(|n| n.starts_with("out "));
            if !(header.starts_with("in ") && accepted) {
                continue;
            }
            n += 1;
            let opts = cuecue_syntax::ParseOptions::default().with_node_comments();
            let r = cuecue_syntax::parse_file_with(body, cuecue_syntax::FileId(0), &opts);
            let mut p = crate::parse::Parser::new(body, crate::syntax_hints(&r.ast, body));
            let root = p.parse_file();
            let old = dump(&p.tree, root);
            let (t, root) = super::lower(&r.ast, body);
            let new = dump(&t, root);
            if old != new {
                bad += 1;
                if bad <= 3 {
                    let i = old.iter().zip(&new).position(|(a, b)| a != b).unwrap_or(0);
                    eprintln!(
                        "== {header}\n{body}\n-- at {i}\nold: {:?}\nnew: {:?}",
                        old.get(i),
                        new.get(i)
                    );
                }
            }
        }
        eprintln!("checked {n}");
        assert!(n > 2000);
        assert_eq!(bad, 0, "{bad}/{n} differ");
    }
}
