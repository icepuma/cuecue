//! Return statements use the result parameter scope and the assignment
//! rules in go/types/stmt.go and go/types/assignments.go.
use super::super::arity;
use super::{Actual, BTreeSet, Body, Context, Expr, assign, components, is_type};

impl<'a> Body<'a> {
    pub(super) fn returns(&mut self, c: &mut Context<'a>, pos: usize, results: &'a [Expr]) {
        if results.is_empty()
            && let Some(sig) = self.results
            && sig.list.first().is_some_and(|f| !f.names.is_empty())
        {
            for field in &sig.list {
                for result in &field.names {
                    let name = &result.name;
                    if name != "_"
                        && let Some(inner) = self.locals.iter().rev().find(|l| l.id.name == *name)
                        && !std::ptr::eq(result, inner.id)
                        && let Some(t) = &field.typ
                    {
                        c.error(
                            pos,
                            format!("result parameter {name} not in scope at return"),
                        );
                        c.error(
                            inner.id.pos(),
                            format!("\tinner declaration of var {name} {}", c.ty(t).text()),
                        );
                    }
                }
            }
            return;
        }

        let targets: Vec<_> = self.results.into_iter().flat_map(components).collect();
        // A single call can supply all results. A comma-ok expression cannot.
        if let [x] = results {
            if !self.expr(c, x) {
                return;
            }
            let Some(vals) = Self::multi_expr(c, x, false) else {
                return;
            };
            if vals.len() == targets.len() {
                for (arg, t) in vals.iter().zip(targets) {
                    Self::return_value(c, arg, t);
                }
            } else {
                Self::return_count(c, x.pos(), &targets, vals.len(), &arity::summary(&vals));
            }
            return;
        }
        if results.len() == targets.len() {
            // Type-check each result independently, even after an error.
            for (x, t) in results.iter().zip(targets) {
                if let Some(v) = self.single_expr(c, x) {
                    Self::return_value(c, &v, t);
                }
            }
            return;
        }
        // Go resolves the expressions before diagnosing an arity mismatch.
        let mut valid = true;
        for x in results {
            valid &= self.operand(c, x, "use");
        }
        if !valid {
            return;
        }
        let have = results
            .iter()
            .map(|x| self.return_type(c, x))
            .collect::<Vec<_>>()
            .join(", ");
        let at = results
            .get(targets.len())
            .or_else(|| results.last())
            .map_or(pos, Expr::pos);
        Self::return_count(c, at, &targets, results.len(), &have);
    }

    fn return_type(&mut self, c: &mut Context<'a>, x: &'a Expr) -> String {
        let site = c.ty(x);
        let text = c.file.operand_text(x);
        if is_type(c.e, c.pkg, c.file, &c.bounds, x) && self.local(x).is_none() {
            c.error(x.pos(), format!("{text} (type) is not an expression"));
            return site.text();
        }
        if let Some(args) = site.values(&mut BTreeSet::new()) {
            match args.as_slice() {
                [] => {
                    c.error(x.pos(), format!("{text} (no value) used as value"));
                    if let Expr::Call { fun, .. } = x.unparen()
                        && let Some(arg) = Self::value(c, fun)
                    {
                        return arg.ty.text();
                    }
                }
                [_] => return arity::summary(&args),
                _ => {
                    c.error(x.pos(), site.multiple_values(x, &args));
                    return format!("({})", arity::summary(&args));
                }
            }
        } else {
            self.expr(c, x);
            // A statement builtin keeps the operand type left by its argument check.
            if let Expr::Call { fun, args, .. } = x.unparen()
                && let Some(name) = c.pkg.builtin(fun)
                && let Some(first) = args.first()
                && let Some(arg) = Self::value(c, first)
            {
                return if name == "panic" {
                    arg.ty.text()
                } else {
                    arity::summary(&[arg])
                };
            }
        }
        "unknown type".into()
    }

    fn return_value(c: &mut Context<'a>, arg: &Actual<'_>, t: &Expr) {
        match assign::check_value(&c.ty(arg.x), arg, &c.ty(t), || "return statement".into()) {
            Ok(errors) => c.report(errors),
            Err((pos, msg)) => c.error(pos, msg),
        }
    }

    fn return_count(c: &mut Context<'a>, pos: usize, targets: &[&Expr], n: usize, have: &str) {
        let kind = if n > targets.len() {
            "too many"
        } else {
            "not enough"
        };
        let want = targets
            .iter()
            .map(|t| c.ty(t).text())
            .collect::<Vec<_>>()
            .join(", ");
        c.error(
            pos,
            format!("{kind} return values\n\thave ({have})\n\twant ({want})"),
        );
    }
}
