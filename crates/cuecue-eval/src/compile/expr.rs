//! Expressions, literals and predeclared identifiers.

use std::sync::Arc;

use cuecue_syntax::{BinaryOp, ExprId as AstExpr, ExprKind, UnaryOp, literal};

use super::{CompileError, Compiler};
use crate::ir::{BinOp, BoundOp, ExprId, Ir, ListElem, Pos, UnOp};
use crate::kind::Kind;
use crate::label::Label;
use crate::num::{Num, compile_literal, parse_literal};
use crate::value::Value;

impl Compiler<'_> {
    /// The compiled node points at the expression inside any grouping parentheses.
    pub(super) fn source_expr(&self, mut e: AstExpr) -> AstExpr {
        while let ExprKind::Paren(inner) = self.ast[e].kind {
            e = inner;
        }
        e
    }

    /// Nesting recurses here; it runs on a grown stack, as Go's goroutine stacks grow.
    pub(crate) fn expr(&mut self, e: AstExpr) -> ExprId {
        let id = crate::engine::grow_stack(|| self.expr_inner(e));
        let node = &mut self.prog.exprs[id.0 as usize];
        if node.pos.file == self.file {
            // Parentheses compile to their inner expression.
            node.syntax.get_or_insert(e);
        }
        id
    }

    fn expr_inner(&mut self, e: AstExpr) -> ExprId {
        let node = self.ast[e];
        let pos = self.pos(node.span);
        let ir = match node.kind {
            ExprKind::Bad => return self.err(pos, "invalid expression"),
            ExprKind::Bottom => Ir::Bottom(None),
            ExprKind::Null => Ir::Null,
            ExprKind::Bool(b) => Ir::Bool(b),
            ExprKind::Int | ExprKind::Float => {
                let text = node.span.text(self.src);
                match compile_literal(text) {
                    Ok(n) => return self.prog.add_number(n, text, pos),
                    Err(e) => return self.err(pos, e),
                }
            }
            ExprKind::String => {
                let text = node.span.text(self.src);
                let (ir, plain) = match literal::unquote(text) {
                    Ok(literal::Unquoted::Str(s)) => (
                        Ir::Str(Arc::from(s.as_str())),
                        text.starts_with('"')
                            && !text.starts_with("\"\"\"")
                            && !text.contains('\\')
                            && !text.chars().any(char::is_control),
                    ),
                    Ok(literal::Unquoted::Bytes(b)) => (Ir::Bytes(Arc::from(b.as_slice())), false),
                    Err(err) => return self.err(pos, err.to_string()),
                };
                let id = self.add(ir, pos);
                // Go's export prints a literal as written (`extractBasic`).
                if !plain {
                    self.prog.lit_texts.insert(id, Arc::from(text));
                }
                return id;
            }
            ExprKind::Interpolation { segments, exprs } => {
                let ast = self.ast;
                let parts = match literal::unquote_interpolation(self.src, &ast[segments]) {
                    Ok(p) => p,
                    Err(err) => return self.err(pos, err.to_string()),
                };
                let bytes = matches!(parts.first(), Some(literal::Unquoted::Bytes(_)));
                let parts = parts
                    .into_iter()
                    .map(|p| match p {
                        literal::Unquoted::Str(s) => Arc::from(s.as_str()),
                        literal::Unquoted::Bytes(b) => {
                            Arc::from(String::from_utf8_lossy(&b).as_ref())
                        }
                    })
                    .collect();
                let exprs = ast[exprs].iter().map(|&x| self.expr(x)).collect();
                Ir::Interpolation {
                    parts,
                    exprs,
                    bytes,
                }
            }
            ExprKind::Ident(sym) => {
                let name = self.ast.name(sym).to_owned();
                return self.resolve(&name, pos);
            }
            ExprKind::Struct { decls, closed } => {
                return self.struct_lit(decls, closed, node.span, false);
            }
            ExprKind::List { elems, closed } => {
                return self.list(elems, pos, closed);
            }
            // Go's `%s values not allowed in this position` with `ast.Name(n)`.
            ExprKind::Comprehension(_) => {
                return self.err(pos, "comprehension values not allowed in this position");
            }
            ExprKind::Ellipsis(_) => {
                return self.err(pos, "ellipsis values not allowed in this position");
            }
            ExprKind::Paren(x) => return self.expr(x),
            ExprKind::Selector { x, sel, quoted } => {
                let xe = self.selector_operand(x);
                let sp = self.pos(sel.span);
                self.prog.sel_pos.insert(xe, sp);
                let name = self.ast.name(sel.name).to_owned();
                let label = if quoted {
                    match literal::unquote(&name).map(cuecue_syntax::literal::Unquoted::into_string)
                    {
                        Ok(Ok(s)) => Label::literal(self.int, s.as_bytes()),
                        _ => return self.err(pos, format!("invalid selector {name}")),
                    }
                } else {
                    self.ident_label(&name)
                };
                Ir::Selector { x: xe, label }
            }
            ExprKind::Index { x, index } => Ir::Index {
                x: self.selector_operand(x),
                index: self.expr(index),
            },
            ExprKind::Slice { x, lo, hi } => Ir::Slice {
                x: self.expr(x),
                lo: lo.map(|l| self.expr(l)),
                hi: hi.map(|h| self.expr(h)),
            },
            ExprKind::Call {
                func,
                args,
                partial,
            } => {
                let f = self.expr(func);
                let ast = self.ast;
                let args_ast = &ast[args];
                let args = args_ast.iter().map(|a| self.expr(a.value)).collect();
                let labels = match self.arg_labels(args_ast) {
                    Ok(l) => l,
                    Err(b) => return b,
                };
                Ir::Call {
                    func: f,
                    args,
                    labels,
                    partial,
                }
            }
            ExprKind::Unary { op, x } => return self.unary(op, x, pos),
            ExprKind::Binary { op, x, y } => return self.binary(op, x, y, pos),
            ExprKind::Open(x) => Ir::Open(self.expr(x)),
            ExprKind::Optional(inner) => {
                if !self.ast.experiments().try_ {
                    self.err(pos, "optional marker (?) requires the try experiment (language version v0.16.0 or later)");
                } else if self.try_owner.is_none() {
                    self.err(pos, "optional marker (?) is only valid within a try clause");
                }
                let x = self.expr(inner);
                match self.prog.ir(x) {
                    Ir::FieldRef { .. } | Ir::Selector { .. } | Ir::Index { .. } => {
                        if let Some(owner) = self.try_owner {
                            self.prog.optional_refs.insert(x, owner);
                        }
                        return x;
                    }
                    Ir::Bottom(_) => return x,
                    _ => {
                        return self.err(pos, "optional marker (?) can only be used on references");
                    }
                }
            }
            ExprKind::Alias { .. } => return self.err(pos, "alias not allowed here"),
            ExprKind::Func(f) => {
                let id = self.func(f, pos);
                let text = &self.src[node.span.start as usize..node.span.end as usize];
                self.prog.func_srcs.insert(id, Arc::from(text));
                return id;
            }
            _ => return self.err(pos, "unsupported expression"),
        };
        self.add(ir, pos)
    }

    fn selector_operand(&mut self, x: AstExpr) -> ExprId {
        let id = self.expr(x);
        let source = self.source_expr(x);
        // Literal spellings and plain references are already in the IR.
        // Do not store a copy of every prefix of a field path.
        let compound = match self.ast[source].kind {
            ExprKind::Selector { x, quoted, .. } => {
                quoted
                    || !matches!(
                        self.ast[x].kind,
                        ExprKind::Ident(_) | ExprKind::Selector { .. }
                    )
            }
            ExprKind::Binary { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Call { .. }
            | ExprKind::Interpolation { .. }
            | ExprKind::Slice { .. }
            | ExprKind::Index { .. } => true,
            _ => false,
        };
        if compound {
            let text = cuecue_format::format_expr(self.ast, self.src, source);
            self.prog.selector_sources.insert(id, Arc::from(text));
        }
        id
    }

    fn list(&mut self, elems: cuecue_syntax::Slice<AstExpr>, pos: Pos, closed: bool) -> ExprId {
        self.push_frame(1);
        let ast = self.ast;
        let mut out = Vec::new();
        let mut rest = None;
        let all = &ast[elems];
        for (i, &el) in all.iter().enumerate() {
            match ast[el].kind {
                ExprKind::Ellipsis(t) => {
                    if i + 1 != all.len() {
                        let p = self.pos_of(el);
                        let e = self.err(p, "ellipsis must be last element in list");
                        out.push(ListElem::Expr(e));
                    }
                    rest = Some(t.map(|t| self.expr(t)));
                }
                ExprKind::Comprehension(c) => {
                    out.push(ListElem::Comprehension(Arc::new(self.comprehension(c))));
                }
                _ => out.push(ListElem::Expr(self.expr(el))),
            }
        }
        self.pop_frame();
        let open_data = !closed && self.prog.open_lists.contains(&pos.file);
        self.add(
            Ir::List {
                elems: out,
                rest,
                open_data,
            },
            pos,
        )
    }

    fn unary(&mut self, op: UnaryOp, x: AstExpr, pos: Pos) -> ExprId {
        let bound = |op| Some(op);
        let b = match op {
            UnaryOp::Lss => bound(BoundOp::Lt),
            UnaryOp::Leq => bound(BoundOp::Le),
            UnaryOp::Gtr => bound(BoundOp::Gt),
            UnaryOp::Geq => bound(BoundOp::Ge),
            UnaryOp::Neq => bound(BoundOp::Ne),
            UnaryOp::Eql => bound(BoundOp::Eq),
            UnaryOp::Mat => bound(BoundOp::Match),
            UnaryOp::NMat => bound(BoundOp::NotMatch),
            _ => None,
        };
        if let Some(op) = b {
            let xe = self.expr(x);
            return self.add(Ir::Bound { op, x: xe }, pos);
        }
        let op = match op {
            UnaryOp::Neg => UnOp::Neg,
            UnaryOp::Pos => UnOp::Pos,
            UnaryOp::Not => UnOp::Not,
            UnaryOp::Default => {
                return self.err(pos, "preference mark not allowed at this position");
            }
            _ => return self.err(pos, "unsupported unary operator"),
        };
        // A sign is an operator, even for numeric literals. Keep it for
        // Value.Expr and for the distinction between source and computed values.
        let xe = self.expr(x);
        self.add(Ir::Unary { op, x: xe }, pos)
    }

    fn binary(&mut self, op: BinaryOp, x: AstExpr, y: AstExpr, pos: Pos) -> ExprId {
        match op {
            BinaryOp::Or => {
                let elems: Vec<_> = or_terms(self.ast, x, y)
                    .map(|(term, marked)| (self.expr(term), marked))
                    .collect();
                let has_defaults = elems.iter().any(|(_, d)| *d);
                self.add(
                    Ir::Disjunction {
                        elems,
                        has_defaults,
                    },
                    pos,
                )
            }
            BinaryOp::And => {
                let (xe, ye) = (self.expr(x), self.expr(y));
                self.add(Ir::Unify(xe, ye), pos)
            }
            _ => {
                let op = match op {
                    BinaryOp::LOr => BinOp::Or,
                    BinaryOp::LAnd => BinOp::And,
                    BinaryOp::Eql => BinOp::Eq,
                    BinaryOp::Neq => BinOp::Ne,
                    BinaryOp::Lss => BinOp::Lt,
                    BinaryOp::Leq => BinOp::Le,
                    BinaryOp::Gtr => BinOp::Gt,
                    BinaryOp::Geq => BinOp::Ge,
                    BinaryOp::Mat => BinOp::Match,
                    BinaryOp::NMat => BinOp::NotMatch,
                    BinaryOp::Add => BinOp::Add,
                    BinaryOp::Sub => BinOp::Sub,
                    BinaryOp::Mul => BinOp::Mul,
                    BinaryOp::Quo => BinOp::Div,
                    _ => return self.err(pos, "unsupported binary operator"),
                };
                let (xe, ye) = (self.expr(x), self.expr(y));
                self.assert_concrete_is_possible(x, xe, op);
                self.assert_concrete_is_possible(y, ye, op);
                self.add(Ir::Binary { op, x: xe, y: ye }, pos)
            }
        }
    }

    /// Go's `compiler.assertConcreteIsPossible`: an operand of an arithmetic or comparison
    /// operator that is a non-concrete value (`int`, `<=2`, `_`) can never be concrete.
    fn assert_concrete_is_possible(&mut self, src: AstExpr, e: ExprId, op: BinOp) {
        // A predeclared numeric range is a constraint value in Go. Only
        // those synthesized unifications are known to be non-concrete.
        if !matches!(self.prog.ir(e), Ir::Basic(_) | Ir::Bound { .. } | Ir::Top)
            && !self.prog.ranges.contains_key(&e)
        {
            return;
        }
        let text = cuecue_format::debug_expr(self.ast, self.src, src);
        let pos = self.pos_of(src);
        self.errors.push(CompileError {
            path: self.path.join("."),
            prev: None,
            msg: format!(
                "invalid operand {text} ('{}' requires concrete value)",
                op.token()
            ),
            pos,
        });
    }

    /// A synthetic predeclared range has its own source (Go's `BuiltinRange.expr`).
    pub(super) fn range_source(&self, id: ExprId, separator: &str) -> Option<String> {
        builtin_range_source(self.prog.ranges.get(&id)?, separator)
    }

    pub(super) fn term_text(&self, src: AstExpr, id: ExprId) -> String {
        if let Some(text) = self.range_source(id, "&") {
            return text;
        }
        if matches!(self.prog.ir(id), Ir::Bottom(Some(_))) {
            return "_".into();
        }
        cuecue_format::debug_expr(self.ast, self.src, self.source_expr(src))
    }

    /// Predeclared identifiers: basic types, builtins and integer/float ranges.
    pub(crate) fn predeclared(&mut self, name: &str, pos: Pos) -> Option<ExprId> {
        // Go: `__closeAll` and `__reclose` exist only with their prefix.
        if matches!(name, "__closeAll" | "__reclose")
            && let Some(f) = self.registry.lookup("", name)
        {
            return Some(self.add(Ir::Builtin(f), pos));
        }
        if name == "__no_sharing" {
            return Some(self.add(Ir::NoShare, Pos::NONE));
        }
        if name == "__test_experiment" {
            let f = self.registry.lookup("", "testExperiment")?;
            return Some(self.add(Ir::Builtin(f), pos));
        }
        if matches!(name, "testExperiment" | "__testExperiment") {
            return None;
        }
        let n = name.strip_prefix("__").unwrap_or(name);
        let kind = match n {
            "string" => Some(Kind::STRING),
            "bytes" => Some(Kind::BYTES),
            "bool" => Some(Kind::BOOL),
            "int" => Some(Kind::INT),
            "float" => Some(Kind::FLOAT),
            "number" => Some(Kind::NUMBER),
            _ => None,
        };
        if let Some(k) = kind {
            return Some(self.add(Ir::Basic(k), pos));
        }
        if n == "self" {
            // The innermost enclosing struct (aliasv2, stable in v0.18). Go's `verifyVersion`.
            if !self.ast.alias_v2() {
                return Some(self.err(
                    pos,
                    format!(
                        "predeclared identifier {name:?} requires language version v0.18.0 or @experiment(aliasv2)"
                    ),
                ));
            }
            return Some(self.add(Ir::SelfRef, pos));
        }
        if let Some(f) = self.registry.lookup("", n) {
            // Go's `verifyVersion`: a file at an earlier language version than the one that
            // added the builtin cannot use it; one without a version has the latest.
            let added = self.registry.func(f).and_then(|x| x.added);
            let exp = self.ast.experiments();
            let v = exp.language_version();
            if let Some(added) = added
                && !v.is_empty()
                && cuecue_syntax::version::compare(added, v).is_gt()
            {
                return Some(self.err(
                    pos,
                    format!(
                        "builtin {n:?} is not available in version {v}; it was added in version {added:?}"
                    ),
                ));
            }
            return Some(self.add(Ir::Builtin(f), pos));
        }
        let (name, (lo, hi, k)) = range(n)?;
        // Go's range conjunction is synthesized: it has no source position.
        let _ = pos;
        let pos = Pos::NONE;
        let mut e = self.add(Ir::Basic(k), pos);
        for (op, text) in [(BoundOp::Ge, lo), (BoundOp::Le, hi)] {
            let Some(text) = text else { continue };
            let n = parse_literal(text).ok()?;
            let v = self.add(Ir::Num(n), pos);
            let b = self.add(Ir::Bound { op, x: v }, pos);
            e = self.add(Ir::Unify(e, b), pos);
        }
        self.prog.ranges.insert(e, name);
        Some(e)
    }
}

pub(crate) fn builtin_range_source(name: &str, separator: &str) -> Option<String> {
    let (_, (lo, hi, kind)) = range(name)?;
    let mut s = String::new();
    if kind == Kind::INT {
        s.push_str("__int");
        s.push_str(separator);
    }
    s.push_str(">=");
    s.push_str(lo?);
    if let Some(hi) = hi {
        s.push_str(separator);
        s.push_str("<=");
        s.push_str(hi);
    }
    Some(s)
}

type RangeDecl = (&'static str, &'static str, Option<&'static str>, bool);
type Range = (Option<&'static str>, Option<&'static str>, Kind);

/// Go's `builtinRanges`, in its order: name, lower and upper bound, and whether the range
/// is of ints.
static RANGES: &[RangeDecl] = &[
    ("rune", "0", Some("1114111"), true),
    ("int8", "-128", Some("127"), true),
    ("int16", "-32768", Some("32767"), true),
    ("int32", "-2147483648", Some("2147483647"), true),
    (
        "int64",
        "-9223372036854775808",
        Some("9223372036854775807"),
        true,
    ),
    (
        "int128",
        "-170141183460469231731687303715884105728",
        Some("170141183460469231731687303715884105727"),
        true,
    ),
    ("uint", "0", None, true),
    ("uint8", "0", Some("255"), true),
    ("uint16", "0", Some("65535"), true),
    ("uint32", "0", Some("4294967295"), true),
    ("uint64", "0", Some("18446744073709551615"), true),
    (
        "uint128",
        "0",
        Some("340282366920938463463374607431768211455"),
        true,
    ),
    (
        "float32",
        "-3.40282346638528859811704183484516925440e+38",
        Some("3.40282346638528859811704183484516925440e+38"),
        false,
    ),
    (
        "float64",
        "-1.797693134862315708145274237317043567981e+308",
        Some("1.797693134862315708145274237317043567981e+308"),
        false,
    ),
];

pub(crate) fn builtin_range_decl(name: &str) -> Option<&'static RangeDecl> {
    RANGES.iter().find(|r| r.0 == name)
}

fn range(name: &str) -> Option<(&'static str, Range)> {
    let &(name, lo, hi, int) = builtin_range_decl(name)?;
    Some((
        name,
        (Some(lo), hi, if int { Kind::INT } else { Kind::NUMBER }),
    ))
}

/// Go's `compile.MatchBuiltinRange`: the predeclared range that the bounds `cs`, with an
/// `int` type if `has_int`, precisely represent, as messages print it (`int8`).
pub(crate) fn builtin_range_name(cs: &[&Value], has_int: bool) -> Option<&'static str> {
    use std::cmp::Ordering;
    let (mut lo, mut hi) = (None, None);
    for c in cs {
        let Value::Bound(op, v, ..) = c else {
            return None;
        };
        let Value::Num(n) = &**v else { return None };
        let slot = match op {
            BoundOp::Ge => &mut lo,
            BoundOp::Le => &mut hi,
            _ => return None,
        };
        if slot.replace(n).is_some() {
            return None;
        }
    }
    let lo = lo?;
    let eq =
        |n: &Num, text: &str| parse_literal(text).is_ok_and(|r| n.compare(&r) == Ordering::Equal);
    RANGES.iter().find_map(|&(name, rlo, rhi, int)| {
        let same_hi = match (hi, rhi) {
            (None, None) => true,
            (Some(h), Some(r)) => eq(h, r),
            _ => false,
        };
        (int == has_int && same_hi && eq(lo, rlo)).then_some(name)
    })
}

/// Go's `addDisjunctionElem`. Parentheses end a consecutive chain of terms.
pub(super) fn or_terms(
    ast: &cuecue_syntax::Ast,
    x: AstExpr,
    y: AstExpr,
) -> impl Iterator<Item = (AstExpr, bool)> {
    let mut pending = vec![(y, false), (x, false)];
    std::iter::from_fn(move || {
        loop {
            let (term, marked) = pending.pop()?;
            match ast[term].kind {
                ExprKind::Binary {
                    op: BinaryOp::Or,
                    x,
                    y,
                } => {
                    pending.push((y, marked));
                    pending.push((x, marked));
                }
                ExprKind::Unary {
                    op: UnaryOp::Default,
                    x,
                } => pending.push((x, true)),
                _ => return Some((term, marked)),
            }
        }
    })
}
