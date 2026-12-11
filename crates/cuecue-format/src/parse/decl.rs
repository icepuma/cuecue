//! Fields, structs, comprehensions and functions.

use super::{MAX_DEPTH, Parser, is_label};
use crate::tree::{Constraint, FieldData, Node, NodeId, Pos};
use cuecue_syntax::lexer::TokenKind as T;

impl Parser<'_> {
    pub(super) fn consume_decl_comma(&mut self) {
        if self.at_comma(&[T::RBrace, T::Eof]) {
            self.next();
        }
    }

    pub(super) fn parse_field_list(&mut self) -> Vec<NodeId> {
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

    pub(super) fn parse_let_decl(&mut self) -> (Option<NodeId>, Option<NodeId>) {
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

    pub(super) fn parse_comprehension(&mut self) -> (Option<NodeId>, Option<NodeId>) {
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
    pub(super) fn comprehension_rest(&mut self, clauses: Vec<NodeId>, closer: T) -> NodeId {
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

    pub(super) fn parse_field(&mut self) -> Option<NodeId> {
        self.depth += 1;
        let c = self.open_comments();
        let tok = self.tok.kind;
        let from = self.tok.pos;
        let d = self.parse_field_inner(tok, from);
        self.close_node(c, d);
        self.depth -= 1;
        d
    }

    pub(super) fn parse_field_inner(&mut self, tok: T, from: Pos) -> Option<NodeId> {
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

    pub(super) fn parse_constraint(&mut self, f: &mut FieldData) {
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

    pub(super) fn parse_attributes(&mut self) -> Vec<NodeId> {
        let mut attrs = Vec::new();
        self.open_list();
        while self.tok.kind == T::Attribute {
            attrs.push(self.parse_attribute());
        }
        self.close_list();
        attrs
    }

    pub(super) fn parse_attribute(&mut self) -> NodeId {
        let c = self.open_comments();
        let a = self.tree.push(Node::Attribute {
            pos: self.tok.pos,
            text: self.lit_str(),
        });
        self.next();
        self.close(c, a)
    }

    /// Go's `parseLabel`: `(label, expr, decl, ok)`.
    pub(super) fn parse_label(
        &mut self,
        rhs: bool,
    ) -> (Option<NodeId>, Option<NodeId>, Option<NodeId>, bool) {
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

    pub(super) fn parse_struct(&mut self) -> NodeId {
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
    pub(super) fn parse_comprehension_clauses(&mut self) -> (Vec<NodeId>, Option<usize>) {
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

    pub(super) fn parse_fallback_clause(&mut self) -> NodeId {
        let c = self.open_comments();
        let pos = self.tok.pos;
        self.next();
        let body = self.parse_struct();
        let f = self.tree.push(Node::Fallback { pos, body });
        self.close(c, f)
    }

    /// Go's `parseClosedLiteral`: `#{...}` or `#[...]`, if the current `#` starts one.
    pub(super) fn parse_closed_literal(&mut self) -> Option<NodeId> {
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

    pub(super) fn parse_func(&mut self) -> NodeId {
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

    pub(super) fn parse_func_params(&mut self) -> (Vec<NodeId>, Pos) {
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

    pub(super) fn parse_func_param(&mut self) -> NodeId {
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
}
