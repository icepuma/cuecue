//! Expressions: operands, lists, aliases, unary and binary chains, interpolations.

use super::{MAX_DEPTH, Parser, is_keyword, precedence};
use crate::tree::{Node, NodeId, Pos, Str};
use cuecue_syntax::Span;
use cuecue_syntax::lexer::TokenKind as T;

impl Parser<'_> {
    // ------------------------------------------------------------------
    // Expressions

    pub(super) fn parse_operand(&mut self) -> NodeId {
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

    pub(super) fn parse_index_or_slice(&mut self, x: NodeId) -> NodeId {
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

    pub(super) fn wrap_optional(&mut self, x: NodeId) -> NodeId {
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

    pub(super) fn parse_call(&mut self, fun: NodeId) -> NodeId {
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

    pub(super) fn parse_call_arg_label(&mut self) -> Option<NodeId> {
        if self.tok.kind != T::Ident || self.peek() != T::Colon {
            return None;
        }
        let label = self.parse_ident();
        self.expect(T::Colon);
        Some(label)
    }

    pub(super) fn parse_list(&mut self) -> NodeId {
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

    pub(super) fn parse_list_elements(&mut self) -> Vec<NodeId> {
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

    pub(super) fn parse_list_element(&mut self) -> (NodeId, bool) {
        let c = self.open_comments();
        let (e, ok) = self.parse_list_element_inner();
        self.close_node(c, Some(e));
        (e, ok)
    }

    pub(super) fn parse_list_element_inner(&mut self) -> (NodeId, bool) {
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

    pub(super) fn parse_alias(&mut self, lhs: NodeId) -> NodeId {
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

    pub(super) fn parse_postfix_alias(&mut self) -> Option<NodeId> {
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

    pub(super) fn parse_primary_expr(&mut self) -> NodeId {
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

    pub(super) fn parse_unary_expr(&mut self) -> NodeId {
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

    pub(super) fn parse_binary_expr(&mut self, prec1: i32) -> NodeId {
        self.open_list();
        let x = self.parse_unary_expr();
        let x = self.parse_binary_expr_tail(prec1, x);
        self.close_list();
        x
    }

    pub(super) fn parse_binary_expr_tail(&mut self, prec1: i32, mut x: NodeId) -> NodeId {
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

    pub(super) fn parse_interpolation(&mut self) -> NodeId {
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

    pub(super) fn parse_expr(&mut self) -> NodeId {
        let c = self.open_comments();
        let e = self.parse_binary_expr(1);
        self.close(c, e)
    }

    pub(super) fn parse_rhs(&mut self) -> NodeId {
        self.parse_expr()
    }
}
