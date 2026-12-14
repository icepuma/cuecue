//! Local assignments and short declarations (go/types/assignments.go).
use super::super::values;
use super::{Actual, BTreeSet, Body, Context, Expr, Local, Mode, Token, assign};

impl<'a> Body<'a> {
    pub(super) fn writable(c: &mut Context<'_>, dest: &Actual<'_>) -> bool {
        if matches!(dest.mode, Mode::Variable | Mode::MapIndex) {
            return true;
        }
        let text = c.file.operand_text(dest.x);
        let reason = if let Expr::Selector { x, .. } = dest.x.unparen()
            && Self::value(c, x).is_some_and(|base| base.mode == Mode::MapIndex)
        {
            format!("cannot assign to struct field {text} in map")
        } else {
            format!("cannot assign to {text} (neither addressable nor a map index expression)")
        };
        c.error(dest.x.pos(), reason);
        false
    }

    fn lhs(&mut self, c: &mut Context<'a>, x: &'a Expr) -> Option<Actual<'a>> {
        if matches!(x.unparen(),Expr::Ident(n) if n.name=="_") {
            return None;
        }
        if self.local(x).is_some() {
            self.bind(c, x.unparen(), false);
        } else if !self.expr(c, x) {
            return None;
        }
        Self::value(c, x)
    }

    pub(super) fn single_expr(&mut self, c: &mut Context<'a>, x: &'a Expr) -> Option<Actual<'a>> {
        if !self.expr(c, x) {
            return None;
        }
        Self::single_value(c, x)
    }

    pub(super) fn single_value(c: &mut Context<'a>, x: &'a Expr) -> Option<Actual<'a>> {
        match c.single_operand_in(x, "value", &mut BTreeSet::new()) {
            Ok(value) => value,
            Err(msg) => {
                c.errors.push(msg);
                None
            }
        }
    }

    // go/types.multiExpr permits the extra boolean only in assignments.
    pub(super) fn multi_expr(
        c: &mut Context<'a>,
        x: &'a Expr,
        comma_ok: bool,
    ) -> Option<Vec<Actual<'a>>> {
        let mut vals = c.ty(x).values(&mut BTreeSet::new())?;
        if vals.is_empty() {
            c.error(
                x.pos(),
                format!("{} (no value) used as value", c.file.operand_text(x)),
            );
            return None;
        }
        let tuple = vals.len() > 1;
        for (i, arg) in vals.iter_mut().enumerate() {
            arg.x = x;
            if tuple {
                arg.mode = Mode::FunctionResult(i);
            }
        }
        if comma_ok
            && matches!(vals.as_slice(),[arg] if matches!(arg.mode,Mode::CommaOk|Mode::MapIndex))
        {
            vals.push(Actual {
                x,
                ty: c.ty(values::basic("bool").expect("predeclared bool type")),
                untyped: Some("bool"),
                mode: Mode::OkValue,
            });
        }
        Some(vals)
    }

    pub(super) fn mismatch(c: &mut Context<'_>, n: usize, rhs: &[Expr], count: usize) {
        if let Some(v) = rhs.first() {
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
                    n,
                    plural(n),
                    plural(count)
                ),
            );
        }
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
        if !matches!(tok, Token::Assign | Token::Define) {
            if let ([x], [v]) = (lhs, rhs) {
                let valid = self.expr(c, x);
                if self.expr(c, v)
                    && valid
                    && c.binary_operands(x, tok, v)
                    && let Some(dest) = Self::value(c, x)
                {
                    Self::writable(c, &dest);
                }
            }
            return;
        }
        let top = self.delayed.len();
        let define = tok == Token::Define;
        // A short declaration resolves all names before it checks any values.
        // Its new variables only enter scope after all initializers.
        let mut invalid = BTreeSet::new();
        let mut new = Vec::new();
        if define {
            let mut names = BTreeSet::new();
            for (i, x) in lhs.iter().enumerate() {
                let Expr::Ident(id) = x else {
                    self.lhs(c, x);
                    c.error(
                        x.pos(),
                        format!("non-name {} on left side of :=", c.file.operand_text(x)),
                    );
                    invalid.insert(i);
                    continue;
                };
                if id.name == "_" {
                    continue;
                }
                if !names.insert(&id.name) {
                    c.error(id.pos(), format!("{} repeated on left side of :=", id.name));
                    invalid.insert(i);
                } else if let Some(old) = self.locals[start..].iter().find(|l| l.id.name == id.name)
                {
                    if old.type_spec.is_some() || old.constant.is_some() {
                        c.error(id.pos(), format!("cannot assign to {}", id.name));
                        invalid.insert(i);
                    }
                } else {
                    new.push((i, id));
                }
            }
        }
        let before = c.errors.len();
        let direct =
            lhs.len() == rhs.len() && !matches!(rhs,[v] if matches!(v.unparen(),Expr::Call{..}));
        let mut tuple = None;
        let mut count = rhs.len();
        if !direct {
            if !define && rhs.len() != 1 {
                for x in lhs {
                    self.lhs(c, x);
                }
            }
            let mut valid = true;
            for v in rhs {
                valid &= self.expr(c, v);
            }
            if let [v] = rhs
                && valid
                && let Some(vals) = Self::multi_expr(c, v, lhs.len() == 2)
            {
                count = vals.len();
                tuple = Some(vals);
            }
        }
        if lhs.len() == count {
            let usage = if lhs.len() > 1 {
                "multiple assignment"
            } else {
                "assignment"
            };
            let mut fresh = new.iter().peekable();
            for (i, x) in lhs.iter().enumerate() {
                let declared = fresh.next_if(|(index, _)| *index == i).is_some();
                let blank = matches!(x.unparen(),Expr::Ident(id) if id.name=="_");
                let dest = if declared || invalid.contains(&i) || blank {
                    None
                } else {
                    self.lhs(c, x).filter(|v| Self::writable(c, v))
                };
                let arg = if direct {
                    self.single_expr(c, &rhs[i])
                } else {
                    tuple.as_ref().and_then(|values| values.get(i)).cloned()
                };
                let Some(v) = arg else { continue };
                let context = if !define && blank && lhs.len() == 1 {
                    "assignment to _ identifier"
                } else {
                    usage
                };
                let target = if let Some(dest) = &dest {
                    &dest.ty
                } else if declared || blank || invalid.contains(&i) {
                    if v.untyped == Some("nil") {
                        c.error(v.x.pos(), format!("use of untyped nil in {context}"));
                        continue;
                    }
                    &v.ty
                } else {
                    continue;
                };
                match assign::check_value(&c.ty(v.x), &v, target, || context.into()) {
                    Ok(errors) => c.report(errors),
                    Err((pos, msg)) => c.error(pos, msg),
                }
            }
        } else {
            if tuple.is_some() || c.errors.len() == before {
                Self::mismatch(c, lhs.len(), rhs, count);
            }
            if !define && rhs.len() == 1 {
                for x in lhs {
                    self.lhs(c, x);
                }
            }
        }
        if define {
            self.process_delayed(c, top);
            if new.is_empty() && invalid.is_empty() {
                c.error(pos, "no new variables on left side of :=");
            }
        }
        for (i, id) in new {
            self.locals.push(Local {
                id,
                typ: tuple
                    .as_ref()
                    .filter(|t| t.len() > 1)
                    .and_then(|t| t.get(i))
                    .map(|v| v.ty.x),
                init: rhs.get(i),
                used: false,
                type_spec: None,
                constant: None,
            });
        }
    }
}
