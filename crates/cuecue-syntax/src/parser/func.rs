//! Function literals (experiment `functions`).

use super::{Parser, is_def};
use crate::Span;
use crate::ast::{Constraint, ExprId, ExprKind, Func, NodeKey, NodeKind, Param, Slice};
use crate::lexer::{Scanner, TokenKind as T};

impl Parser<'_> {
    /// Whether the tokens after `func` look like function syntax: `(...)` followed by `->` or
    /// `:`. Used to give a helpful error when the experiment is off.
    pub(super) fn disabled_func_syntax_ahead(&mut self) -> bool {
        if self.pos() < self.no_func_syntax_before {
            return false;
        }
        let mut la = Lookahead {
            s: self.scanner.clone(),
            depth: 0,
            interp: Vec::new(),
            rparen: 0,
            after_rparen: false,
            decider: false,
        };
        la.s.suppress_errors();
        la.s.set_functions(true);
        if la.next() != T::LParen {
            return false;
        }
        while la.depth > 0 {
            if la.next() == T::Eof {
                return false;
            }
        }
        if matches!(la.next(), T::RArrow | T::Colon) {
            return true;
        }
        if !la.decider {
            self.no_func_syntax_before = la.rparen;
        }
        false
    }

    pub(super) fn parse_func(&mut self) -> ExprId {
        traced!(self, "Func", self.parse_func_inner())
    }

    fn function_expr(&mut self) -> ExprId {
        let start = self.prev_end;
        let expr = self.parse_expr();
        self.ast.function_starts.push((expr, start));
        expr
    }

    fn parse_func_inner(&mut self) -> ExprId {
        let start = self.pos();
        self.expect(T::Func);
        if matches!(
            self.tok.kind,
            T::Colon | T::Bind | T::Option | T::Comma | T::Eof
        ) {
            return self.keyword_ident(T::Func, start);
        }
        self.expect(T::LParen);
        self.closers.push(T::RParen);
        let (params, ellipsis) = self.parse_func_params();
        self.expect_closing(T::RParen, "function parameter list");
        let mut ret = None;
        let mut body = None;
        if self.tok.kind == T::RArrow {
            self.next();
            ret = Some(self.function_expr());
            if self.tok.kind == T::Colon {
                self.next();
                body = Some(self.function_expr());
            }
        } else if self.tok.kind == T::Colon {
            self.next();
            if self.exp.functions {
                body = Some(self.function_expr());
            } else {
                ret = Some(self.function_expr());
            }
        }
        if let Some(e) = ellipsis
            && body.is_some()
        {
            self.errf(e, "open function signature cannot have a body");
        }
        self.closers.pop();
        self.node(
            ExprKind::Func(Func {
                params,
                open: ellipsis.is_some(),
                ret,
                body,
            }),
            start,
        )
    }

    pub(super) fn param_pos(&self, p: &Param) -> u32 {
        p.label
            .map_or_else(|| self.span_of(p.value).start, |l| l.span.start)
    }

    pub(super) fn param_named(&self, p: &Param) -> bool {
        p.label.is_some_and(|l| self.name(l.name) != "_")
    }

    pub(super) fn param_positional_only(&self, p: &Param) -> bool {
        p.label.is_none_or(|l| self.name(l.name) == "_")
    }

    pub(super) fn parse_func_params(&mut self) -> (Slice<Param>, Option<u32>) {
        traced!(self, "FuncParams", self.parse_func_params_inner())
    }

    fn parse_func_params_inner(&mut self) -> (Slice<Param>, Option<u32>) {
        let base = self.scratch_params.len();
        let mut ellipsis = None;
        let mut seen_named = false;
        let mut seen_name_only = false;
        self.c_open_list();
        while self.tok.kind != T::RParen && self.tok.kind != T::Eof {
            if self.tok.kind == T::Ellipsis {
                let pos = self.pos();
                self.next();
                match self.tok.kind {
                    T::Comma | T::RParen | T::Eof => {}
                    T::Attribute => {
                        self.errf(
                            self.pos(),
                            "attributes are not allowed after ... in a parameter list",
                        );
                        self.parse_attributes();
                    }
                    _ => {
                        self.errf(self.pos(), "variadic parameters are not supported");
                        self.parse_expr();
                    }
                }
                if ellipsis.is_none() {
                    ellipsis = Some(pos);
                } else {
                    self.errf(pos, "duplicate ... in parameter list");
                }
                self.expect_comma();
                continue;
            }
            let param = self.parse_func_param();
            let ppos = self.param_pos(&param);
            if ellipsis.is_some() {
                self.errf(ppos, "parameter after ... in parameter list");
            }
            let positional_only = self.param_positional_only(&param);
            let positional = positional_only || param.constraint == Constraint::Regular;
            if (seen_named && positional_only) || (seen_name_only && positional) {
                self.errf(ppos, "positional parameter after named parameter");
            }
            let named = self.param_named(&param);
            if named {
                seen_named = true;
            }
            if named && param.constraint != Constraint::Regular {
                seen_name_only = true;
            }
            self.scratch_params.push(param);
            self.expect_comma();
        }
        self.c_close_list();
        (commit!(self, scratch_params, params, base), ellipsis)
    }

    pub(super) fn parse_func_param(&mut self) -> Param {
        let c = self.c_open();
        let start = self.pos();
        let p = traced!(self, "FuncParam", self.parse_func_param_inner());
        let key = NodeKey::new(NodeKind::Param, Span::new(start, self.prev_end.max(start)));
        self.c_close(c, Some(key));
        p
    }

    fn parse_func_param_inner(&mut self) -> Param {
        let mut param = Param {
            label: None,
            alias: None,
            constraint: Constraint::Regular,
            value: ExprId(0),
            default: None,
            attrs: Slice::EMPTY,
        };
        match self.tok.kind {
            T::Let => {
                self.errf(
                    self.pos(),
                    "let declarations are not allowed in a parameter list",
                );
                param.value = self.skip_func_param(self.pos());
                return param;
            }
            T::Attribute => {
                self.errf(
                    self.pos(),
                    "attribute declarations are not allowed in a parameter list",
                );
                param.value = self.skip_func_param(self.pos());
                return param;
            }
            _ => {}
        }
        if self.tok.kind == T::Ident
            && matches!(self.peek().kind, T::Colon | T::Option | T::Not | T::Tilde)
        {
            let label = self.parse_ident();
            param.label = Some(label);
            param.alias = self.parse_postfix_alias(true);
            if let Some(a) = param.alias
                && a.label.is_some()
            {
                self.errf(
                    a.span.start,
                    "dual postfix alias not supported in function parameters",
                );
            }
            match self.tok.kind {
                T::Option => {
                    param.constraint = Constraint::Optional;
                    self.next();
                }
                T::Not => {
                    param.constraint = Constraint::Required;
                    self.next();
                }
                _ => {}
            }
            let name = self.name(label.name);
            if is_def(name) {
                self.errf(
                    label.span.start,
                    "definitions are not allowed in a parameter list",
                );
            } else if name == "_" && param.constraint != Constraint::Regular {
                self.errf(
                    label.span.start,
                    "an anonymous parameter cannot be marked optional or required",
                );
            }
            self.expect(T::Colon);
        }
        param.value = if param.label.is_some() {
            self.function_expr()
        } else {
            self.parse_expr()
        };
        self.parse_func_param_default(&mut param);
        self.check_func_param_colon(&param);
        param.attrs = self.parse_attributes();
        param
    }

    pub(super) fn parse_func_param_default(&mut self, param: &mut Param) {
        if self.tok.kind != T::Bind {
            return;
        }
        if param.constraint == Constraint::Optional {
            let name = param.label.map_or("_", |l| self.name(l.name)).to_owned();
            self.errf(
                self.pos(),
                format!(
                    "optional parameter {name} cannot have a default; declare it as {name}! instead"
                ),
            );
        }
        self.next();
        param.default = Some(self.function_expr());
    }

    pub(super) fn check_func_param_colon(&mut self, param: &Param) {
        if self.tok.kind != T::Colon {
            return;
        }
        let msg = if param.label.is_some() {
            "multiple labels are not allowed in a parameter list"
        } else if matches!(self.kind(param.value), ExprKind::List { .. }) {
            "pattern constraints are not allowed in a parameter list"
        } else {
            "a parameter name must be an identifier"
        };
        self.errf(self.pos(), msg);
        while self.tok.kind == T::Colon {
            self.next();
            self.parse_expr();
        }
    }

    pub(super) fn skip_func_param(&mut self, from: u32) -> ExprId {
        while !matches!(self.tok.kind, T::Comma | T::RParen | T::Eof) {
            self.next();
        }
        self.alloc(ExprKind::Bad, Span::new(from, self.pos()))
    }
}

/// Token lookahead for `disabled_func_syntax_ahead`, tracking parenthesis depth and driving
/// string interpolations.
struct Lookahead<'a> {
    s: Scanner<'a>,
    depth: i64,
    interp: Vec<i64>,
    rparen: u32,
    after_rparen: bool,
    decider: bool,
}

impl Lookahead<'_> {
    pub(super) fn next(&mut self) -> T {
        loop {
            let t = self.s.scan();
            match t.kind {
                T::Comment => continue,
                T::Interpolation => {
                    self.interp.push(self.depth + 1);
                    continue;
                }
                T::LParen => self.depth += 1,
                T::RParen => {
                    if self.interp.last() == Some(&self.depth) {
                        self.depth -= 1;
                        if self.s.resume_interpolation().kind != T::Interpolation {
                            self.interp.pop();
                        }
                        continue;
                    }
                    self.depth -= 1;
                }
                _ => {}
            }
            if self.after_rparen && matches!(t.kind, T::RArrow | T::Colon) {
                self.decider = true;
            }
            self.after_rparen = t.kind == T::RParen;
            if self.after_rparen {
                self.rparen = t.span.start;
            }
            return t.kind;
        }
    }
}
