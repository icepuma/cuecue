//! Declarations: fields, labels, embeddings, `let` and comprehensions.

use super::{Parser, expr::is_label_kind};
use crate::Span;
use crate::ast::{
    Attribute, Clause, Comprehension, Constraint, Decl, ExprId, ExprKind, Field, Ident, Label,
    NodeKey, NodeKind, PostfixAlias, Slice,
};
use crate::lexer::TokenKind as T;

/// Result of `parse_label`.
struct LabelRes {
    label: Option<ExprId>,
    expr: Option<ExprId>,
    decl: Option<Decl>,
}

/// A field in a chain `a: b: c: value`, before its value is known.
#[derive(Clone, Copy)]
struct PendingField {
    label: Label,
    alias: Option<Ident>,
    postfix_alias: Option<PostfixAlias>,
    constraint: Constraint,
    start: u32,
}
impl Parser<'_> {
    pub(super) fn single_decl(&mut self, decl: Decl) -> Slice<Decl> {
        let start =
            u32::try_from(self.ast.decls.len()).expect("declarations fit in the source file");
        self.ast.decls.push(decl);
        Slice::new(start, 1)
    }

    pub(super) fn consume_decl_comma(&mut self) {
        if self.at_comma("struct literal", &[T::RBrace, T::Eof]) {
            self.next();
        }
    }

    pub(super) fn parse_field_list(&mut self) -> Slice<Decl> {
        traced!(self, "FieldList", self.parse_field_list_inner())
    }

    fn parse_field_list_inner(&mut self) -> Slice<Decl> {
        let base = self.scratch_decls.len();
        self.c_open_list();
        while self.tok.kind != T::RBrace && self.tok.kind != T::Eof {
            let d = match self.tok.kind {
                T::Attribute => {
                    let a = self.parse_attribute(false);
                    self.consume_decl_comma();
                    Decl::Attribute(a)
                }
                T::Ellipsis => self.parse_ellipsis_decl(),
                _ => {
                    let c = self.c_open();
                    let d = self.parse_field();
                    self.c_close_decl(c, &d);
                    d
                }
            };
            self.scratch_decls.push(d);
        }
        self.c_close_list();
        commit!(self, scratch_decls, decls, base)
    }

    fn parse_ellipsis_decl(&mut self) -> Decl {
        let c = self.c_open();
        let span = self.tok.span;
        self.next();
        self.c_close(c, Some(NodeKey::new(NodeKind::Expr, span)));
        self.consume_decl_comma();
        Decl::Ellipsis(span)
    }

    fn c_close_decl(&mut self, c: usize, d: &Decl) {
        if self.cmt.is_some() {
            let key = self.decl_key(d);
            self.c_close(c, Some(key));
        }
    }

    /// The [`NodeKey`] of a declaration.
    pub(super) fn decl_key(&self, d: &Decl) -> NodeKey {
        let (kind, span) = match *d {
            Decl::Field(f) => (NodeKind::Field, f.span),
            Decl::Embed(e) => (NodeKind::Embed, self.span_of(e)),
            Decl::Let { span, .. } => (NodeKind::Clause, span),
            Decl::Comprehension(e) => (NodeKind::Expr, self.span_of(e)),
            Decl::Ellipsis(span) => (NodeKind::Expr, span),
            Decl::Attribute(a) => (NodeKind::Attribute, a.span),
            Decl::Bad(span) => (NodeKind::Bad, span),
        };
        NodeKey::new(kind, span)
    }

    /// `Err` carries the `let` keyword as an identifier when it is used as a label.
    pub(super) fn parse_let_decl(&mut self) -> Result<Decl, ExprId> {
        traced!(self, "Field", self.parse_let_decl_inner())
    }

    fn parse_let_decl_inner(&mut self) -> Result<Decl, ExprId> {
        let c = self.c_open();
        let start = self.pos();
        self.expect(T::Let);
        if self.tok.kind != T::Ident {
            self.c_close(c, None);
            return Err(self.keyword_ident(T::Let, start));
        }
        let ident = self.parse_ident_decl();
        self.expect(T::Bind);
        let expr = self.parse_rhs();
        let span = Span::new(start, self.prev_end);
        self.consume_decl_comma();
        self.c_close(c, Some(NodeKey::new(NodeKind::Clause, span)));
        Ok(Decl::Let { ident, expr, span })
    }

    pub(super) fn parse_comprehension(&mut self) -> Result<Decl, ExprId> {
        traced!(self, "Comprehension", self.parse_comprehension_inner())
    }

    fn parse_comprehension_inner(&mut self) -> Result<Decl, ExprId> {
        let c = self.c_open();
        let tok = self.tok.kind;
        let start = self.pos();
        let Some(clauses) = self.parse_comprehension_clauses() else {
            self.c_close(c, None);
            return Err(self.keyword_ident(tok, start));
        };
        let vc = self.c_open();
        let value = self.parse_struct();
        self.c_close_expr(vc, value);
        let fallback = self.parse_opt_fallback(clauses);
        let id = self.node(
            ExprKind::Comprehension(Comprehension {
                clauses,
                value,
                fallback,
            }),
            start,
        );
        if self.at_comma("struct literal", &[T::RBrace]) {
            self.next();
        }
        self.c_close_expr(c, id);
        Ok(Decl::Comprehension(id))
    }

    pub(super) fn parse_opt_fallback(&mut self, clauses: Slice<Clause>) -> Option<ExprId> {
        matches!(self.tok.kind, T::Else | T::Fallback | T::Otherwise)
            .then(|| self.parse_fallback_clause(clauses))
    }

    pub(super) fn label_of(&mut self, id: ExprId) -> (Label, Option<Ident>) {
        let span = self.span_of(id);
        let label = match self.kind(id) {
            ExprKind::Alias { ident, expr } => return (self.label_of(expr).0, Some(ident)),
            ExprKind::Ident(name) => Label::Ident(Ident { name, span }),
            ExprKind::Null | ExprKind::Bool(_) => Label::Ident(Ident {
                name: self.intern(span.text(self.src)),
                span,
            }),
            ExprKind::String | ExprKind::Interpolation { .. } => Label::String(id),
            ExprKind::Paren(inner) => Label::Dynamic(inner),
            ExprKind::List { elems, .. } if !elems.is_empty() => Label::Pattern(self.ast[elems][0]),
            _ => Label::Bad(span),
        };
        (label, None)
    }

    pub(super) fn parse_field(&mut self) -> Decl {
        traced!(self, "Field", self.parse_field_inner())
    }

    #[allow(clippy::too_many_lines)]
    fn parse_field_inner(&mut self) -> Decl {
        let start = self.pos();
        let tok0 = self.tok.kind;

        let r = self.parse_label(false);
        if let Some(d) = r.decl {
            return d;
        }
        let Some(label_id) = r.label else {
            let expr = match r.expr {
                Some(e) => e,
                None => self.parse_rhs(),
            };
            if matches!(self.kind(expr), ExprKind::Alias { .. }) {
                self.error_expected(self.pos(), "label or ':'");
                self.consume_decl_comma();
                return Decl::Bad(Span::new(start, self.pos()));
            }
            self.consume_decl_comma();
            return Decl::Embed(expr);
        };
        let expr = r.expr.unwrap_or(label_id);

        let (label, alias) = self.label_of(label_id);
        let mut first = PendingField {
            label,
            alias,
            postfix_alias: self.parse_postfix_alias(false),
            constraint: Constraint::Regular,
            start,
        };
        if matches!(self.tok.kind, T::Option | T::Not) {
            self.reject_pattern_constraint_marker(label_id);
            first.constraint = if self.tok.kind == T::Option {
                Constraint::Optional
            } else {
                Constraint::Required
            };
            self.next();
        }

        match self.tok.kind {
            T::Colon => {
                if let Label::Ident(id) = first.label
                    && first.alias.is_none()
                {
                    self.check_decl_ident(id);
                }
            }
            T::Comma | T::RBrace | T::Eof => {
                if self.tok.kind == T::Comma {
                    self.expect_comma();
                }
                if !matches!(self.kind(expr), ExprKind::Alias { .. })
                    && matches!(
                        tok0,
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
                {
                    return Decl::Embed(expr);
                }
                self.error_expected(self.pos(), "label or ':'");
                return Decl::Bad(Span::new(start, self.pos()));
            }
            _ => {
                self.error_expected(self.pos(), "label or ':'");
                return Decl::Bad(Span::new(start, self.pos()));
            }
        }
        self.expect(T::Colon);

        let mut chain: Vec<PendingField> = Vec::new();
        let mut cur_label = label_id;
        let value = loop {
            if let ExprKind::List { elems, closed } = self.kind(cur_label) {
                let pos = self.span_of(cur_label).start;
                if closed {
                    self.errf(pos, "a closed list literal cannot be a label");
                } else if elems.len != 1 {
                    self.errf(pos, "square bracket must have exactly one element");
                }
            }
            let fstart = self.pos();
            let r = self.parse_label(true);
            let Some(lid) = r
                .label
                .filter(|_| matches!(self.tok.kind, T::Colon | T::Option | T::Not | T::Tilde))
            else {
                break match r.expr {
                    Some(e) => e,
                    None => self.parse_rhs(),
                };
            };
            self.inc_chain();
            cur_label = lid;
            let (label, alias) = self.label_of(lid);
            let mut f = PendingField {
                label,
                alias,
                postfix_alias: self.parse_postfix_alias(false),
                constraint: Constraint::Regular,
                start: fstart,
            };
            if matches!(self.tok.kind, T::Option | T::Not) {
                self.reject_pattern_constraint_marker(lid);
                f.constraint = if self.tok.kind == T::Option {
                    Constraint::Optional
                } else {
                    Constraint::Required
                };
                self.next();
            }
            self.expect(T::Colon);
            chain.push(f);
        };
        #[allow(clippy::cast_possible_truncation)] // at most MAX_CHAIN
        {
            self.chain -= chain.len() as u32;
        }

        self.finish_field(first, chain, value)
    }

    /// Builds the (possibly chained) field once its value is parsed. Kept out of `parse_field`
    /// to keep that recursive frame small.
    fn finish_field(
        &mut self,
        first: PendingField,
        chain: Vec<PendingField>,
        value: ExprId,
    ) -> Decl {
        let attrs = self.parse_attributes();
        let end = self.prev_end;
        let mut value = value;
        let mut attrs = attrs;
        for f in chain.into_iter().rev() {
            let field = Field {
                label: f.label,
                alias: f.alias,
                postfix_alias: f.postfix_alias,
                constraint: f.constraint,
                value,
                attrs,
                span: Span::new(f.start, end),
            };
            attrs = Slice::EMPTY;
            let decls = self.single_decl(Decl::Field(field));
            value = self.alloc(
                ExprKind::Struct {
                    decls,
                    closed: false,
                },
                Span::new(f.start, end),
            );
        }
        let field = Field {
            label: first.label,
            alias: first.alias,
            postfix_alias: first.postfix_alias,
            constraint: first.constraint,
            value,
            attrs,
            span: Span::new(first.start, end),
        };
        self.consume_decl_comma();
        Decl::Field(field)
    }

    pub(super) fn reject_pattern_constraint_marker(&mut self, label: ExprId) {
        if !matches!(self.kind(label), ExprKind::List { .. }) {
            return;
        }
        match self.tok.kind {
            T::Option => self.errf(self.pos(), "pattern constraint cannot be marked optional"),
            T::Not => self.errf(self.pos(), "pattern constraint cannot be marked required"),
            _ => {}
        }
    }

    pub(super) fn parse_attributes(&mut self) -> Slice<Attribute> {
        #[allow(clippy::cast_possible_truncation)]
        let start = self.ast.attrs.len() as u32;
        self.c_open_list();
        while self.tok.kind == T::Attribute {
            let a = self.parse_attribute(false);
            self.ast.attrs.push(a);
        }
        self.c_close_list();
        #[allow(clippy::cast_possible_truncation)]
        Slice::new(start, self.ast.attrs.len() as u32 - start)
    }

    pub(super) fn parse_attribute(&mut self, in_preamble: bool) -> Attribute {
        let c = self.c_open();
        let a = Attribute {
            span: self.tok.span,
        };
        if in_preamble {
            self.add_file_attribute(a, true);
        }
        self.next();
        self.c_close(c, Some(NodeKey::new(NodeKind::Attribute, a.span)));
        a
    }

    /// Returns the label (if the expression is a valid label), the parsed expression, or a
    /// declaration (comprehension or let clause).
    fn parse_label(&mut self, rhs: bool) -> LabelRes {
        let mut expr = None;
        let mut label = None;
        match self.tok.kind {
            T::For | T::If | T::Try => {
                if rhs {
                    expr = Some(self.parse_expr());
                } else {
                    match self.parse_comprehension() {
                        Ok(d) => {
                            return LabelRes {
                                label: None,
                                expr: None,
                                decl: Some(d),
                            };
                        }
                        Err(id) => expr = Some(id),
                    }
                }
            }
            T::Let => match self.parse_let_decl() {
                Ok(d) => {
                    return LabelRes {
                        label: None,
                        expr: None,
                        decl: Some(d),
                    };
                }
                Err(id) => expr = Some(id),
            },
            T::Else
            | T::Fallback
            | T::Otherwise
            | T::Ident
            | T::String
            | T::Interpolation
            | T::LParen
            | T::Null
            | T::True
            | T::False
            | T::In
            | T::Func => expr = Some(self.parse_expr()),
            T::LBrack => {
                let x = self.parse_rhs();
                expr = Some(x);
            }
            _ => {}
        }
        if let Some(x) = expr {
            match self.kind(x) {
                ExprKind::String
                | ExprKind::Null
                | ExprKind::Bool(_)
                | ExprKind::Interpolation { .. }
                | ExprKind::List { .. }
                | ExprKind::Paren(_) => label = Some(x),
                ExprKind::Ident(_) => {
                    let e = self.parse_alias(x);
                    expr = Some(e);
                    if let ExprKind::Alias { expr: inner, .. } = self.kind(e) {
                        if is_label_kind(self.kind(inner)) {
                            label = Some(e);
                        }
                    } else {
                        label = Some(x);
                    }
                }
                _ => {}
            }
        }
        LabelRes {
            label,
            expr,
            decl: None,
        }
    }

    /// Returns `None` if the first keyword turned out to be a label (`for: x`).
    #[allow(clippy::too_many_lines)] // mirrors Go's parseComprehensionClauses
    pub(super) fn parse_comprehension_clauses(&mut self) -> Option<Slice<Clause>> {
        let base = self.scratch_clauses.len();
        let mut first = true;
        loop {
            let start = self.pos();
            let kw = self.tok.kind;
            let c = if matches!(kw, T::For | T::If | T::Let | T::Try) {
                self.c_open()
            } else {
                0
            };
            let clause = match kw {
                T::For => {
                    self.expect(T::For);
                    if first
                        && matches!(
                            self.tok.kind,
                            T::Colon | T::Bind | T::Option | T::Not | T::Comma | T::Eof
                        )
                    {
                        self.scratch_clauses.truncate(base);
                        self.close_keyword_label(c, kw, start);
                        return None;
                    }
                    let mut value = self.parse_ident_decl();
                    let mut key = None;
                    if self.tok.kind == T::Comma {
                        self.expect(T::Comma);
                        key = Some(value);
                        value = self.parse_ident_decl();
                    }
                    self.c_set_pos(c, 4);
                    self.expect(T::In);
                    let source = self.parse_rhs();
                    Clause::For {
                        key,
                        value,
                        source,
                        span: Span::new(start, self.prev_end),
                    }
                }
                T::If => {
                    self.expect(T::If);
                    if first {
                        let bail = match self.tok.kind {
                            T::Colon | T::Bind | T::Option | T::Comma | T::Eof => true,
                            T::Not => self.peek().kind == T::Colon,
                            _ => false,
                        };
                        if bail {
                            self.scratch_clauses.truncate(base);
                            self.close_keyword_label(c, kw, start);
                            return None;
                        }
                    }
                    let condition = self.parse_rhs();
                    Clause::If {
                        condition,
                        span: Span::new(start, self.prev_end),
                    }
                }
                T::Let => {
                    self.expect(T::Let);
                    let ident = self.parse_ident_decl();
                    self.expect(T::Bind);
                    let expr = self.parse_rhs();
                    Clause::Let {
                        ident,
                        expr,
                        span: Span::new(start, self.prev_end),
                    }
                }
                T::Try => {
                    self.expect(T::Try);
                    if first
                        && matches!(
                            self.tok.kind,
                            T::Colon | T::Bind | T::Option | T::Not | T::Comma | T::Eof
                        )
                    {
                        self.scratch_clauses.truncate(base);
                        self.close_keyword_label(c, kw, start);
                        return None;
                    }
                    let mut binding = None;
                    if self.tok.kind == T::Ident {
                        let id = self.parse_ident();
                        self.expect(T::Bind);
                        binding = Some((id, self.parse_rhs()));
                    }
                    Clause::Try {
                        binding,
                        span: Span::new(start, self.prev_end),
                    }
                }
                _ => return Some(commit!(self, scratch_clauses, clauses, base)),
            };
            if self.cmt.is_some() {
                let span = match clause {
                    Clause::For { span, .. }
                    | Clause::If { span, .. }
                    | Clause::Let { span, .. }
                    | Clause::Try { span, .. } => span,
                };
                self.c_close(c, Some(NodeKey::new(NodeKind::Clause, span)));
            }
            self.scratch_clauses.push(clause);
            if self.tok.kind == T::Comma {
                self.next();
            }
            first = false;
        }
    }

    pub(super) fn parse_fallback_clause(&mut self, clauses: Slice<Clause>) -> ExprId {
        let c = self.c_open();
        let start = self.pos();
        let body = traced!(
            self,
            "FallbackClause",
            self.parse_fallback_clause_inner(clauses)
        );
        let key = NodeKey::new(NodeKind::Clause, Span::new(start, self.span_of(body).end));
        self.c_close(c, Some(key));
        body
    }

    fn parse_fallback_clause_inner(&mut self, clauses: Slice<Clause>) -> ExprId {
        if !self.exp.try_ {
            let msg = format!("{} requires @experiment(try)", self.tok.kind);
            self.errf(self.pos(), msg);
        }
        let single_guard = clauses.len == 1
            && matches!(self.ast[clauses][0], Clause::If { .. } | Clause::Try { .. });
        if single_guard {
            if matches!(self.tok.kind, T::Fallback | T::Otherwise) {
                self.errf(self.pos(), "use 'else' with single 'if' or 'try' clause");
                self.next();
            } else {
                self.expect(T::Else);
            }
        } else {
            if self.tok.kind == T::Else {
                self.errf(
                    self.pos(),
                    "use 'otherwise' for comprehensions with multiple clauses or 'for' clauses",
                );
            }
            self.next();
        }
        self.parse_struct()
    }
}

impl Parser<'_> {
    /// Closes the comment state of a clause keyword that turned out to be a label (`for: x`).
    fn close_keyword_label(&mut self, c: usize, kw: T, start: u32) {
        #[allow(clippy::cast_possible_truncation)]
        let span = Span::new(start, start + kw.as_str().len() as u32);
        self.c_close(c, Some(NodeKey::new(NodeKind::Expr, span)));
    }
}
