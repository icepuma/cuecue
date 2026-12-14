//! Iterative dropping of deep [`Expr`] trees.

use super::{Clause, Decl, Elem, Expr};

/// Drops nested expressions from a heap stack: a tree as deep as Go's parser accepts (10,000
/// nested structs, 100,000 chained fields) would overflow the thread's stack in drop glue.
impl Drop for Expr {
    fn drop(&mut self) {
        let mut stack = Vec::new();
        self.take_children(&mut stack);
        while let Some(mut e) = stack.pop() {
            e.take_children(&mut stack);
        }
    }
}

impl Expr {
    /// A struct literal's declarations, or the expression itself if it is not one.
    pub(crate) fn into_decls(mut self) -> Result<Vec<Decl>, Expr> {
        if let Expr::Struct(ds) = &mut self {
            return Ok(std::mem::take(ds));
        }
        Err(self)
    }

    /// Moves this expression's child expressions onto `stack`, leaving it shallow.
    fn take_children(&mut self, stack: &mut Vec<Expr>) {
        match self {
            Expr::Selector(x, _)
            | Expr::Unary(_, x)
            | Expr::Bound(_, x)
            | Expr::Optional(x)
            | Expr::Open(x)
            | Expr::Alias(_, x) => boxed(x, stack),
            Expr::Index(x, y) | Expr::Binary(_, x, y) => {
                boxed(x, stack);
                boxed(y, stack);
            }
            Expr::Slice(x, lo, hi) => {
                boxed(x, stack);
                for b in lo.iter_mut().chain(hi.iter_mut()) {
                    boxed(b, stack);
                }
            }
            Expr::Call(f, args) => {
                boxed(f, stack);
                stack.append(args);
            }
            Expr::Interpolation { exprs, .. } | Expr::And(exprs) => stack.append(exprs),
            Expr::Or(terms) => stack.extend(terms.drain(..).map(|(e, _)| e)),
            Expr::Struct(ds) => {
                for d in ds.drain(..) {
                    match d {
                        Decl::Field { value, .. } | Decl::Let { value, .. } => stack.push(value),
                        Decl::Dynamic { key, value, .. } => stack.extend([key, value]),
                        Decl::Pattern { filter, value, .. } => stack.extend([filter, value]),
                        Decl::Embed(e) => stack.push(e),
                        Decl::Comprehension {
                            clauses,
                            body,
                            fallback,
                            ..
                        } => {
                            stack.extend(fallback);
                            clauses_and(clauses, body, stack);
                        }
                        Decl::Ellipsis | Decl::Attr { .. } | Decl::Blank => {}
                    }
                }
            }
            Expr::List { elems, rest } => {
                for e in elems.drain(..) {
                    match e {
                        Elem::Expr(e) => stack.push(e),
                        Elem::Comprehension { clauses, body, .. } => {
                            clauses_and(clauses, body, stack);
                        }
                    }
                }
                if let Some(Some(r)) = rest {
                    boxed(r, stack);
                }
            }
            _ => {}
        }
    }
}

fn boxed(b: &mut Box<Expr>, stack: &mut Vec<Expr>) {
    stack.push(std::mem::replace(&mut **b, Expr::Top));
}

fn clauses_and(clauses: Vec<Clause>, body: Expr, stack: &mut Vec<Expr>) {
    stack.push(body);
    stack.extend(clauses.into_iter().filter_map(|c| match c {
        Clause::Try(None) => None,
        Clause::Try(Some((_, e)))
        | Clause::For { source: e, .. }
        | Clause::If(e)
        | Clause::Let { value: e, .. } => Some(e),
    }));
}
