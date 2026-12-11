//! Expressions: operands, operators, selectors, calls, literals and aliases.

use super::{MAX_NEST, Parser, is_def};
use crate::Span;
use crate::ast::{
    Arg, BinaryOp, Comprehension, ExprId, ExprKind, Ident, PostfixAlias, Slice, UnaryOp,
};
use crate::lexer::TokenKind as T;

impl Parser<'_> {
    pub(super) fn parse_operand(&mut self) -> ExprId {
        let start = self.pos();
        match self.tok.kind {
            T::Ident => {
                if self.lit() == "#"
                    && let Some(x) = self.parse_closed_literal()
                {
                    return x;
                }
                let id = self.parse_ident();
                let x = self.ident_expr(id);
                if self.tok.kind == T::Option && self.peek().kind != T::Colon {
                    return self.wrap_optional(x);
                }
                return x;
            }
            T::LBrace => return self.parse_struct(),
            T::LBrack => return self.parse_list(),
            T::Func => {
                if self.exp.functions {
                    return self.parse_func();
                }
                if self.disabled_func_syntax_ahead() {
                    self.errf(
                        self.pos(),
                        "function syntax requires @experiment(functions)",
                    );
                    self.scanner.set_functions(true);
                    return self.parse_func();
                }
                let id = self.parse_key_ident();
                return self.ident_expr(id);
            }
            k @ (T::Bottom | T::Null | T::True | T::False | T::Int | T::Float | T::String) => {
                let kind = match k {
                    T::Bottom => ExprKind::Bottom,
                    T::Null => ExprKind::Null,
                    T::True => ExprKind::Bool(true),
                    T::False => ExprKind::Bool(false),
                    T::Int => ExprKind::Int,
                    T::Float => ExprKind::Float,
                    _ => ExprKind::String,
                };
                let span = self.tok.span;
                self.next();
                return self.alloc(kind, span);
            }
            T::Interpolation => return self.parse_interpolation(),
            T::LParen => {
                self.next();
                self.closers.push(T::RParen);
                let x = self.parse_rhs();
                self.expect(T::RParen);
                self.closers.pop();
                return self.node(ExprKind::Paren(x), start);
            }
            k if k.is_keyword() => {
                let id = self.parse_key_ident();
                return self.ident_expr(id);
            }
            _ => {}
        }
        self.error_expected(start, "operand");
        self.sync_expr();
        self.alloc(ExprKind::Bad, Span::new(start, self.pos().max(start)))
    }

    pub(super) fn parse_index_or_slice(&mut self, x: ExprId) -> ExprId {
        let start = self.span_of(x).start;
        self.expect(T::LBrack);
        self.closers.push(T::RBrack);
        let mut index: [Option<ExprId>; 2] = [None, None];
        if self.tok.kind == T::RBrack {
            self.error_expected(self.pos(), "operand");
            let p = self.pos();
            index[0] = Some(self.alloc(ExprKind::Bad, Span::new(p, p)));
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
        self.expect(T::RBrack);
        self.closers.pop();
        if ncolons > 0 {
            return self.node(
                ExprKind::Slice {
                    x,
                    lo: index[0],
                    hi: index[1],
                },
                start,
            );
        }
        let index = match index[0] {
            Some(i) => i,
            None => self.alloc(ExprKind::Bad, Span::new(start, start)),
        };
        let r = self.node(ExprKind::Index { x, index }, start);
        self.wrap_optional(r)
    }

    pub(super) fn wrap_optional(&mut self, x: ExprId) -> ExprId {
        if self.tok.kind == T::Option {
            self.next();
            let start = self.span_of(x).start;
            return self.node(ExprKind::Optional(x), start);
        }
        x
    }

    pub(super) fn parse_call(&mut self, fun: ExprId) -> ExprId {
        let start = self.span_of(fun).start;
        self.expect(T::LParen);
        self.closers.push(T::RParen);
        let base = self.scratch_args.len();
        let mut partial = false;
        let mut seen_label = false;
        while self.tok.kind != T::RParen && self.tok.kind != T::Eof {
            if self.tok.kind == T::Ellipsis {
                if !self.exp.functions {
                    self.errf(
                        self.pos(),
                        "partial application requires @experiment(functions)",
                    );
                }
                partial = true;
                self.next();
                if self.tok.kind == T::Comma {
                    self.next();
                }
                break;
            }
            let label = self.parse_call_arg_label();
            if label.is_some() {
                seen_label = true;
            } else if seen_label {
                self.errf(self.pos(), "positional argument after labeled argument");
            }
            let value = self.parse_rhs();
            self.scratch_args.push(Arg { label, value });
            if !self.at_comma("argument list", &[T::RParen]) {
                break;
            }
            self.next();
        }
        self.expect_closing(T::RParen, "argument list");
        self.closers.pop();
        let args = commit!(self, scratch_args, args, base);
        self.node(
            ExprKind::Call {
                func: fun,
                args,
                partial,
            },
            start,
        )
    }

    pub(super) fn parse_call_arg_label(&mut self) -> Option<Ident> {
        if self.tok.kind != T::Ident || self.peek().kind != T::Colon {
            return None;
        }
        if !self.exp.functions {
            self.errf(
                self.pos(),
                "labeled arguments require @experiment(functions)",
            );
        }
        let label = self.parse_ident();
        let name = self.name(label.name);
        if is_def(name) {
            self.errf(
                label.span.start,
                "definitions are not allowed as argument labels",
            );
        } else if name == "_" {
            self.errf(label.span.start, "_ is not allowed as an argument label");
        }
        self.expect(T::Colon);
        Some(label)
    }

    fn parse_struct_inner(&mut self) -> ExprId {
        let start = self.pos();
        self.expect(T::LBrace);
        self.closers.push(T::RBrace);
        let decls = if self.tok.kind == T::RBrace {
            Slice::EMPTY
        } else {
            self.parse_field_list()
        };
        self.expect_closing(T::RBrace, "struct literal");
        self.closers.pop();
        self.node(
            ExprKind::Struct {
                decls,
                closed: false,
            },
            start,
        )
    }

    /// `#{...}` or `#[...]` if the current token is the identifier `#` followed by a bracket.
    pub(super) fn parse_closed_literal(&mut self) -> Option<ExprId> {
        let start = self.pos();
        let next = self.peek();
        let adjacent = next.span.start == start + 1;
        let enabled = self.exp.open_lists;
        if next.kind == T::LBrace && adjacent {
            if !enabled {
                self.errf(start, "closed literals require @experiment(openlists)");
            }
            self.next();
            let s = self.parse_struct();
            self.close_literal(s, start);
            return Some(s);
        }
        if next.kind == T::LBrack && enabled && !adjacent {
            self.errf(
                next.span.start,
                "an index on a definition named # must be written (#)[...] with @experiment(openlists)",
            );
            return None;
        }
        if next.kind == T::LBrack && enabled {
            self.next();
            let l = self.parse_list();
            self.close_literal(l, start);
            if let ExprKind::List { elems, .. } = self.kind(l)
                && let Some(&last) = self.ast[elems].last()
                && let ExprKind::Ellipsis(_) = self.kind(last)
            {
                let p = self.span_of(last).start;
                self.errf(p, "closed list literal cannot end in an ellipsis");
            }
            return Some(l);
        }
        None
    }

    pub(super) fn close_literal(&mut self, id: ExprId, start: u32) {
        let e = &mut self.ast.exprs[id.0 as usize];
        e.span.start = start;
        match &mut e.kind {
            ExprKind::Struct { closed, .. } | ExprKind::List { closed, .. } => *closed = true,
            _ => {}
        }
    }

    fn parse_list_inner(&mut self) -> ExprId {
        let start = self.pos();
        self.expect(T::LBrack);
        self.closers.push(T::RBrack);
        let base = self.scratch_ids.len();
        while !matches!(self.tok.kind, T::RBrack | T::Ellipsis | T::Eof) {
            let (e, ok) = self.parse_list_element();
            self.scratch_ids.push(e);
            if !ok {
                break;
            }
        }
        if self.tok.kind == T::Ellipsis {
            let estart = self.pos();
            self.next();
            let ty = (!matches!(self.tok.kind, T::Comma | T::RBrack)).then(|| self.parse_rhs());
            let e = self.node(ExprKind::Ellipsis(ty), estart);
            self.scratch_ids.push(e);
            if self.at_comma("list literal", &[T::RBrack]) {
                self.next();
            }
        }
        self.expect_closing(T::RBrack, "list literal");
        self.closers.pop();
        let elems = commit!(self, scratch_ids, ids, base);
        self.node(
            ExprKind::List {
                elems,
                closed: false,
            },
            start,
        )
    }

    pub(super) fn parse_list_element(&mut self) -> (ExprId, bool) {
        let mut expr;
        match self.tok.kind {
            T::For | T::If | T::Try => {
                let tok = self.tok.kind;
                let start = self.pos();
                if let Some(clauses) = self.parse_comprehension_clauses() {
                    let value = self.parse_struct();
                    let fallback = self.parse_opt_fallback(clauses);
                    let id = self.node(
                        ExprKind::Comprehension(Comprehension {
                            clauses,
                            value,
                            fallback,
                        }),
                        start,
                    );
                    if self.at_comma("list literal", &[T::RBrack]) {
                        self.next();
                    }
                    return (id, true);
                }
                expr = self.keyword_ident(tok, start);
            }
            _ => expr = self.parse_unary_expr(),
        }
        expr = self.parse_binary_expr_tail(1, expr);
        expr = self.parse_alias(expr);

        if !self.version_at_least("v0.17.0")
            && self.tok.kind == T::Comma
            && self.tok.span.is_empty()
        {
            self.next();
            if matches!(self.tok.kind, T::RBrack | T::For | T::If) {
                return (expr, false);
            }
            self.errf(self.pos(), "missing ',' before newline in list literal");
            self.next();
            return (expr, true);
        }
        if !self.at_comma("list literal", &[T::RBrack, T::For, T::If]) {
            return (expr, false);
        }
        self.next();
        (expr, true)
    }

    pub(super) fn parse_alias(&mut self, lhs: ExprId) -> ExprId {
        if self.tok.kind != T::Bind {
            return lhs;
        }
        let pos = self.pos();
        if self.exp.alias_v2 {
            let cause = if self.version_at_least("v0.18.0") {
                "as of language version v0.18.0"
            } else {
                "with @experiment(aliasv2)"
            };
            self.errf(
                pos,
                format!(
                    "old-style alias syntax (=) is not allowed {cause}; use postfix syntax (~X or ~(K,V))"
                ),
            );
            self.next();
            return self.parse_rhs();
        }
        self.next();
        let expr = self.parse_rhs();
        if let ExprKind::Ident(name) = self.kind(lhs) {
            let ident = Ident {
                name,
                span: self.span_of(lhs),
            };
            self.check_decl_ident(ident);
            let start = ident.span.start;
            return self.node(ExprKind::Alias { ident, expr }, start);
        }
        self.error_expected(self.pos(), "identifier for alias");
        expr
    }

    pub(super) fn parse_postfix_alias(&mut self, allow_functions: bool) -> Option<PostfixAlias> {
        if self.tok.kind != T::Tilde {
            return None;
        }
        let start = self.pos();
        let enabled = self.exp.alias_v2 || (allow_functions && self.exp.functions);
        if !enabled {
            self.errf(
                start,
                "postfix alias syntax requires language version v0.18.0 or @experiment(aliasv2)",
            );
        }
        self.next();
        match self.tok.kind {
            T::LParen => {
                self.next();
                if self.tok.kind != T::Ident {
                    self.error_expected(self.pos(), "identifier for label alias");
                    return None;
                }
                let k = self.parse_ident();
                if self.tok.kind == T::RParen {
                    self.next();
                    return Some(PostfixAlias {
                        label: None,
                        field: k,
                        span: Span::new(start, self.prev_end),
                    });
                }
                if self.expect(T::Comma).is_none() {
                    return Some(PostfixAlias {
                        label: None,
                        field: k,
                        span: Span::new(start, self.prev_end),
                    });
                }
                if self.tok.kind != T::Ident {
                    self.error_expected(self.pos(), "identifier for field alias");
                    return Some(PostfixAlias {
                        label: Some(k),
                        field: k,
                        span: Span::new(start, self.prev_end),
                    });
                }
                let v = self.parse_ident();
                self.expect(T::RParen);
                Some(PostfixAlias {
                    label: Some(k),
                    field: v,
                    span: Span::new(start, self.prev_end),
                })
            }
            T::Ident => {
                let field = self.parse_ident();
                Some(PostfixAlias {
                    label: None,
                    field,
                    span: Span::new(start, self.prev_end),
                })
            }
            _ => {
                self.error_expected(self.pos(), "identifier or '('");
                None
            }
        }
    }

    /// Checks that `x` is an expression (not an alias, comprehension or ellipsis).
    pub(super) fn check_expr(&mut self, x: ExprId) -> ExprId {
        if matches!(
            self.kind(x),
            ExprKind::Alias { .. } | ExprKind::Comprehension(_) | ExprKind::Ellipsis(_)
        ) {
            let span = self.span_of(x);
            self.error_expected(span.start, "expression");
            return self.alloc(ExprKind::Bad, span);
        }
        x
    }

    pub(super) fn parse_primary_expr_tail(&mut self, mut x: ExprId) -> ExprId {
        loop {
            match self.tok.kind {
                T::Period => {
                    self.next();
                    let start = self.span_of(x).start;
                    match self.tok.kind {
                        T::Ident => {
                            let xx = self.check_expr(x);
                            let sel = self.parse_ident();
                            x = self.node(
                                ExprKind::Selector {
                                    x: xx,
                                    sel,
                                    quoted: false,
                                },
                                start,
                            );
                            x = self.wrap_optional(x);
                        }
                        T::String
                            if self.lit().starts_with('"') && !self.lit().starts_with("\"\"") =>
                        {
                            let span = self.tok.span;
                            let sel = Ident {
                                name: self.intern(self.lit()),
                                span,
                            };
                            self.next();
                            let xx = self.check_expr(x);
                            x = self.node(
                                ExprKind::Selector {
                                    x: xx,
                                    sel,
                                    quoted: true,
                                },
                                start,
                            );
                            x = self.wrap_optional(x);
                        }
                        k if k.is_keyword() => {
                            let xx = self.check_expr(x);
                            let sel = self.parse_key_ident();
                            x = self.node(
                                ExprKind::Selector {
                                    x: xx,
                                    sel,
                                    quoted: false,
                                },
                                start,
                            );
                            x = self.wrap_optional(x);
                        }
                        _ => {
                            let pos = self.pos();
                            self.error_expected(pos, "selector");
                            if self.tok.kind != T::Comma && !self.at_closer() {
                                self.next();
                            }
                            let sel = Ident {
                                name: self.intern("_"),
                                span: Span::new(pos, pos),
                            };
                            x = self.node(
                                ExprKind::Selector {
                                    x,
                                    sel,
                                    quoted: false,
                                },
                                start,
                            );
                        }
                    }
                }
                T::LBrack => {
                    let xx = self.check_expr(x);
                    x = self.parse_index_or_slice(xx);
                }
                T::LParen => {
                    let xx = self.check_expr(x);
                    x = self.parse_call(xx);
                }
                T::Ellipsis => {
                    let pos = self.pos();
                    self.next();
                    if self.exp.explicit_open {
                        let xx = self.check_expr(x);
                        let start = self.span_of(xx).start;
                        x = self.node(ExprKind::Open(xx), start);
                    } else {
                        self.errf(
                            pos,
                            "postfix ... operator requires language version v0.18.0 or @experiment(explicitopen)",
                        );
                        x = self.node(ExprKind::Bad, pos);
                    }
                }
                _ => return x,
            }
        }
    }

    /// Bounds recursion: every level of nesting passes through here (unary expressions,
    /// struct and list literals).
    fn nested(&mut self, f: impl FnOnce(&mut Self) -> ExprId) -> ExprId {
        self.nest += 1;
        if self.nest > MAX_NEST {
            self.errf(
                self.pos(),
                format!("expression exceeds maximum nesting depth of {MAX_NEST}"),
            );
            self.bail = true;
            self.tok = self.eof_token();
        }
        let r = f(self);
        self.nest -= 1;
        r
    }

    pub(super) fn parse_unary_expr(&mut self) -> ExprId {
        self.nested(Self::parse_unary_expr_inner)
    }

    pub(super) fn parse_struct(&mut self) -> ExprId {
        self.nested(Self::parse_struct_inner)
    }

    pub(super) fn parse_list(&mut self) -> ExprId {
        self.nested(Self::parse_list_inner)
    }

    fn parse_unary_expr_inner(&mut self) -> ExprId {
        let op = match self.tok.kind {
            T::Eql if self.exp.struct_cmp => UnaryOp::Eql,
            T::Add => UnaryOp::Pos,
            T::Sub => UnaryOp::Neg,
            T::Not => UnaryOp::Not,
            T::Mul => UnaryOp::Default,
            T::Lss => UnaryOp::Lss,
            T::Leq => UnaryOp::Leq,
            T::Geq => UnaryOp::Geq,
            T::Gtr => UnaryOp::Gtr,
            T::Neq => UnaryOp::Neq,
            T::Mat => UnaryOp::Mat,
            T::NMat => UnaryOp::NMat,
            _ => {
                let x = self.parse_operand();
                return self.parse_primary_expr_tail(x);
            }
        };
        let start = self.pos();
        self.next();
        let x = self.parse_unary_expr();
        let x = self.check_expr(x);
        self.node(ExprKind::Unary { op, x }, start)
    }

    pub(super) fn parse_binary_expr(&mut self, prec1: u8) -> ExprId {
        let x = self.parse_unary_expr();
        self.parse_binary_expr_tail(prec1, x)
    }

    pub(super) fn parse_binary_expr_tail(&mut self, prec1: u8, mut x: ExprId) -> ExprId {
        loop {
            let tok = self.tok.kind;
            let prec = tok.precedence();
            if prec < prec1 {
                return x;
            }
            self.next();
            let xx = self.check_expr(x);
            let y = self.parse_binary_expr(prec + 1);
            let y = self.check_expr(y);
            let op = binary_op(tok);
            let start = self.span_of(xx).start;
            x = self.node(ExprKind::Binary { op, x: xx, y }, start);
        }
    }

    pub(super) fn parse_interpolation(&mut self) -> ExprId {
        let start = self.pos();
        let sbase = self.scratch_spans.len();
        let ebase = self.scratch_ids.len();
        self.scratch_spans.push(self.tok.span);
        let mut more = self.tok.kind == T::Interpolation;
        self.next();
        self.closers.push(T::RParen);
        while more {
            self.expect(T::LParen);
            let e = self.parse_rhs();
            self.scratch_ids.push(e);
            if self.tok.is_inserted_comma() {
                self.next();
            }
            if self.tok.kind != T::RParen {
                self.error_expected(self.pos(), "')' for string interpolation");
            }
            let seg = if self.bail {
                self.eof_token()
            } else {
                self.peeked = None;
                let pos = self.pos();
                let mut seg = self.scanner.resume_interpolation();
                if self.scanner.has_errors() {
                    for d in self.scanner.take_errors() {
                        self.errf(d.span.start, d.message);
                    }
                }
                seg.span.start = pos.min(seg.span.start);
                seg
            };
            more = seg.kind == T::Interpolation;
            self.scratch_spans.push(seg.span);
            self.tok = seg;
            self.next();
        }
        self.closers.pop();
        let segments = commit!(self, scratch_spans, spans, sbase);
        let exprs = commit!(self, scratch_ids, ids, ebase);
        self.node(ExprKind::Interpolation { segments, exprs }, start)
    }

    pub(super) fn parse_expr(&mut self) -> ExprId {
        self.parse_binary_expr(1)
    }

    pub(super) fn parse_rhs(&mut self) -> ExprId {
        let x = self.parse_expr();
        self.check_expr(x)
    }
}

pub(super) fn is_label_kind(k: ExprKind) -> bool {
    matches!(
        k,
        ExprKind::Alias { .. }
            | ExprKind::Ident(_)
            | ExprKind::Null
            | ExprKind::Bool(_)
            | ExprKind::Int
            | ExprKind::Float
            | ExprKind::String
            | ExprKind::Interpolation { .. }
            | ExprKind::List { .. }
            | ExprKind::Paren(_)
    )
}

fn binary_op(t: T) -> BinaryOp {
    match t {
        T::Or => BinaryOp::Or,
        T::And => BinaryOp::And,
        T::LOr => BinaryOp::LOr,
        T::LAnd => BinaryOp::LAnd,
        T::Eql => BinaryOp::Eql,
        T::Neq => BinaryOp::Neq,
        T::Lss => BinaryOp::Lss,
        T::Leq => BinaryOp::Leq,
        T::Gtr => BinaryOp::Gtr,
        T::Geq => BinaryOp::Geq,
        T::Mat => BinaryOp::Mat,
        T::NMat => BinaryOp::NMat,
        T::Add => BinaryOp::Add,
        T::Sub => BinaryOp::Sub,
        T::Mul => BinaryOp::Mul,
        _ => BinaryOp::Quo,
    }
}
