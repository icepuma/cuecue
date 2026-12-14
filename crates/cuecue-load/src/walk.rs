//! A walk over fields and declaration attributes of a file, for `@tag` and `@embed`.

use cuecue_syntax::{Ast, Attribute, Clause, Constraint, Decl, ExprId, ExprKind, Field, Label};

/// Where a node sits, for the `@tag not allowed within ...` checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ctx {
    /// Set inside a list, comprehension or field constraint: the reason tags are invalid.
    pub(crate) invalid: Option<&'static str>,
}

pub(crate) trait Visitor {
    fn field(&mut self, _f: &Field, _ctx: Ctx) {}
    fn decl_attr(&mut self, _a: Attribute, _ctx: Ctx) {}
}

/// Visits `decls` (a file's or a struct's) and everything below them. Nested structs recurse
/// here, on a grown stack, as Go's goroutine stacks grow.
pub(crate) fn decls(ast: &Ast, ds: &[Decl], ctx: Ctx, v: &mut dyn Visitor) {
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || decls_inner(ast, ds, ctx, v));
}

fn decls_inner(ast: &Ast, ds: &[Decl], ctx: Ctx, v: &mut dyn Visitor) {
    for d in ds {
        match *d {
            Decl::Field(f) => {
                let concrete = match f.label {
                    Label::Ident(_) => true,
                    Label::String(e) => matches!(ast[e].kind, ExprKind::String),
                    _ => false,
                };
                let inner = if ctx.invalid.is_none()
                    && (!concrete || f.constraint != Constraint::Regular)
                {
                    Ctx {
                        invalid: Some("@tag not allowed within field constraint"),
                    }
                } else {
                    ctx
                };
                v.field(&f, inner);
                match f.label {
                    Label::Dynamic(e) | Label::Pattern(e) | Label::String(e) => {
                        expr(ast, e, inner, v);
                    }
                    _ => {}
                }
                expr(ast, f.value, inner, v);
            }
            Decl::Embed(e) | Decl::Comprehension(e) | Decl::Let { expr: e, .. } => {
                expr(ast, e, ctx, v);
            }
            Decl::Attribute(a) => v.decl_attr(a, ctx),
            _ => {}
        }
    }
}

fn within(ctx: Ctx, why: &'static str) -> Ctx {
    Ctx {
        invalid: ctx.invalid.or(Some(why)),
    }
}

/// Visits the fields and attributes inside an expression.
pub(crate) fn expr(ast: &Ast, e: ExprId, ctx: Ctx, v: &mut dyn Visitor) {
    // Explicit stack: expressions such as long `a & b & ...` chains nest deeply.
    let mut stack = vec![(e, ctx)];
    while let Some((e, ctx)) = stack.pop() {
        let mut push = |x: ExprId, c: Ctx| stack.push((x, c));
        match ast[e].kind {
            ExprKind::Struct { decls: ds, .. } => decls(ast, &ast[ds], ctx, v),
            ExprKind::List { elems, .. } => {
                let c = within(ctx, "@tag not allowed within lists");
                for &x in &ast[elems] {
                    push(x, c);
                }
            }
            ExprKind::Comprehension(c) => {
                let cc = within(ctx, "@tag not allowed within comprehension");
                for cl in &ast[c.clauses] {
                    match *cl {
                        Clause::For { source: x, .. }
                        | Clause::If { condition: x, .. }
                        | Clause::Let { expr: x, .. }
                        | Clause::Try {
                            binding: Some((_, x)),
                            ..
                        } => push(x, cc),
                        _ => {}
                    }
                }
                push(c.value, cc);
                if let Some(f) = c.fallback {
                    push(f, cc);
                }
            }
            ExprKind::Interpolation { exprs, .. } => {
                for &x in &ast[exprs] {
                    push(x, ctx);
                }
            }
            ExprKind::Ellipsis(Some(x))
            | ExprKind::Paren(x)
            | ExprKind::Selector { x, .. }
            | ExprKind::Unary { x, .. }
            | ExprKind::Optional(x)
            | ExprKind::Open(x)
            | ExprKind::Alias { expr: x, .. } => push(x, ctx),
            ExprKind::Index { x, index } => {
                push(x, ctx);
                push(index, ctx);
            }
            ExprKind::Slice { x, lo, hi } => {
                push(x, ctx);
                lo.into_iter().chain(hi).for_each(|y| push(y, ctx));
            }
            ExprKind::Call { func, args, .. } => {
                push(func, ctx);
                for a in &ast[args] {
                    push(a.value, ctx);
                }
            }
            ExprKind::Binary { x, y, .. } => {
                push(x, ctx);
                push(y, ctx);
            }
            ExprKind::Func(f) => {
                for p in &ast[f.params] {
                    push(p.value, ctx);
                    if let Some(d) = p.default {
                        push(d, ctx);
                    }
                }
                f.ret.into_iter().chain(f.body).for_each(|y| push(y, ctx));
            }
            _ => {}
        }
    }
}
