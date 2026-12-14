//! Local assignments and short declarations (go/types/assignments.go).
use super::super::values;
use super::{Actual, BTreeSet, Body, Context, Expr, Local, Mode, Token, assign};

impl<'a> Body<'a> {
    pub(super) fn writable(c: &mut Context<'_>, dest: &Actual<'_>) -> bool {
        if matches!(dest.mode, Mode::Variable | Mode::MapIndex) {
            return true;
        }
        c.error(
            dest.x.pos(),
            format!(
                "cannot assign to {} (neither addressable nor a map index expression)",
                c.file.operand_text(dest.x)
            ),
        );
        false
    }

    pub(super) fn assignment(
        &mut self,
        c: &mut Context<'a>,
        lhs: &'a [Expr],
        rhs: &'a [Expr],
        tok: Token,
        pos: usize,
        start: usize,
    ) {
        let define = tok == Token::Define;
        let compound = !matches!(tok, Token::Define | Token::Assign);
        let before = c.errors.len();
        let mut repeated = BTreeSet::new();
        if define {
            let mut names = BTreeSet::new();
            for x in lhs {
                if let Expr::Ident(id) = x
                    && id.name != "_"
                    && !names.insert(&id.name)
                {
                    c.error(id.pos(), format!("{} repeated on left side of :=", id.name));
                    repeated.insert(id.pos());
                }
            }
        }
        // Evaluate the right side before the new variables enter scope.
        for x in rhs {
            self.expr(c, x);
        }
        let mut tuple = None;
        let mut count = rhs.len();
        if let [v] = rhs
            && let Some(mut vals) = c.ty(v).values(&mut BTreeSet::new())
        {
            if lhs.len() == 2
                && matches!(vals.as_slice(),[arg] if matches!(arg.mode,Mode::CommaOk|Mode::MapIndex))
            {
                vals.push(Actual {
                    x: v,
                    ty: c.ty(values::basic("bool").expect("predeclared bool type")),
                    untyped: None,
                    mode: Mode::Value,
                });
            }
            count = vals.len();
            if count > 1 {
                for (i, arg) in vals.iter_mut().enumerate() {
                    arg.x = v;
                    arg.mode = Mode::FunctionResult(i);
                }
                tuple = Some(vals);
            }
        }
        let mismatch = lhs.len() != count;
        if mismatch
            && c.errors.len() == before
            && let Some(v) = rhs.first()
        {
            let callee = match v.unparen() {
                Expr::Call { fun, .. } if rhs.len() == 1 => {
                    format!("{} returns ", c.file.operand_text(fun))
                }
                _ => String::new(),
            };
            let plural = |n| if n == 1 { "" } else { "s" };
            c.error(
                v.pos(),
                format!(
                    "assignment mismatch: {} variable{} but {callee}{count} value{}",
                    lhs.len(),
                    plural(lhs.len()),
                    plural(count)
                ),
            );
        }
        let original = self.locals.len();
        for (i, x) in lhs.iter().enumerate() {
            let arg = if let Some(vals) = &tuple {
                vals.get(i).cloned()
            } else {
                rhs.get(i).and_then(|v| Self::value(c, v))
            };
            if let Expr::Ident(id) = x {
                if repeated.contains(&id.pos()) {
                    continue;
                }
                let new = define && !self.locals[start..].iter().any(|l| l.id.name == id.name);
                if let Some(v) = &arg
                    && v.untyped == Some("nil")
                {
                    if id.name == "_" {
                        c.error(
                            v.x.pos(),
                            "use of untyped nil in assignment to _ identifier",
                        );
                    } else if new {
                        c.error(v.x.pos(), "use of untyped nil in assignment");
                    }
                }
                if id.name == "_" {
                    continue;
                }
                if new {
                    self.locals.push(Local {
                        id,
                        typ: tuple.as_ref().and_then(|t| t.get(i)).map(|v| v.ty.x),
                        init: rhs.get(i),
                        used: false,
                        kind: Token::Var,
                    });
                    continue;
                }
            }
            if self.local(x).is_some() {
                self.bind(c, x, compound);
            } else if !self.expr(c, x) {
                continue;
            }
            if mismatch {
                continue;
            }
            let Some(dest) = Self::value(c, x) else {
                continue;
            };
            if compound
                && let Some(v) = rhs.get(i)
                && !c.binary_operands(x, tok, v)
            {
                continue;
            }
            if Self::writable(c, &dest)
                && !compound
                && let Some(v) = arg
            {
                let usage = if lhs.len() > 1 {
                    "multiple assignment"
                } else {
                    "assignment"
                };
                match assign::check_value(&c.ty(v.x), &v, &dest.ty, || usage.into()) {
                    Ok(errors) => c.report(errors),
                    Err((pos, msg)) => c.error(pos, msg),
                }
            }
        }
        if define && original == self.locals.len() && before == c.errors.len() {
            c.error(pos, "no new variables on left side of :=");
        }
    }
}
