//! Local assignments and short declarations (go/types/assignments.go).
use super::{Actual, BTreeSet, Body, Context, Expr, Initializer, Local, Mode, Token, assign};

impl<'a> Body<'a> {
    pub(super) fn lhs(&mut self, c: &mut Context<'a>, x: &'a Expr) -> Option<Actual<'a>> {
        if matches!(x.unparen(),Expr::Ident(n) if n.name=="_") {
            return None;
        }
        // Only a local variable can be bound for writing without a read.
        // Type names and constants still need ordinary expression checks.
        let dest = if self
            .local(x)
            .is_some_and(|l| l.type_spec.is_none() && l.constant.is_none())
        {
            self.bind(c, x.unparen(), false);
            Self::value(c, x)
        } else {
            self.standalone_expr(c, x)
        }?;
        if matches!(dest.mode, Mode::Variable | Mode::MapIndex) {
            return Some(dest);
        }
        let text = c.file.operand_text(dest.x);
        let reason = if let Expr::Selector { x, .. } = dest.x.unparen()
            && self
                .standalone_expr(c, x)
                .is_some_and(|base| base.mode == Mode::MapIndex)
        {
            format!("cannot assign to struct field {text} in map")
        } else {
            format!("cannot assign to {text} (neither addressable nor a map index expression)")
        };
        c.error(dest.x.pos(), reason);
        None
    }

    // An arity mismatch still checks names. A bare assignment target
    // does not count as a read and need not be a single value.
    fn use_lhs(&mut self, c: &mut Context<'a>, lhs: &'a [Expr]) -> bool {
        let mut valid = true;
        for x in lhs {
            if self.local(x).is_none() {
                valid &= self.operand(c, x, "use");
            }
        }
        valid
    }

    pub(super) fn single_expr(&mut self, c: &mut Context<'a>, x: &'a Expr) -> Option<Actual<'a>> {
        if !self.expr(c, x) {
            return None;
        }
        Self::single_value(c, x)
    }

    pub(super) fn single_value(c: &mut Context<'a>, x: &'a Expr) -> Option<Actual<'a>> {
        match c.checked_operand(x, "value") {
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
        let vals = c
            .ty(x)
            .assignment_values(x, &mut BTreeSet::new(), comma_ok)?;
        if vals.is_empty() {
            c.error(
                x.pos(),
                format!("{} (no value) used as value", c.file.operand_text(x)),
            );
            return None;
        }
        Some(vals)
    }

    fn compound_assignment(
        &mut self,
        c: &mut Context<'a>,
        lhs: &'a [Expr],
        rhs: &'a [Expr],
        tok: Token,
        pos: usize,
    ) {
        let ([x], [v]) = (lhs, rhs) else {
            c.error(
                pos,
                format!(
                    "assignment operation {} requires single-valued expressions",
                    tok.as_str()
                ),
            );
            return;
        };
        let lhs = self.standalone_expr(c, x);
        let rhs = self.standalone_expr(c, v);
        if let (Some(dest), Some(arg)) = (lhs, rhs)
            && c.binary_operands(dest, tok, arg)
        {
            self.lhs(c, x);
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
            return self.compound_assignment(c, lhs, rhs, tok, pos);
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
                    self.use_lhs(c, std::slice::from_ref(x));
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
        let direct =
            lhs.len() == rhs.len() && !matches!(rhs,[v] if matches!(v.unparen(),Expr::Call{..}));
        let mut tuple = None;
        let mut valid = true;
        if !direct {
            if let [v] = rhs {
                if self.expr(c, v) {
                    tuple = Self::multi_expr(c, v, lhs.len() == 2);
                }
                valid = tuple.is_some();
            } else {
                // Check names on both sides before reporting the count.
                // A recoverable type error can still leave a valid operand.
                valid = define || self.use_lhs(c, lhs);
                for v in rhs {
                    valid &= self.operand(c, v, "use");
                }
            }
        }
        let count = tuple.as_ref().map_or(rhs.len(), Vec::len);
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
                } else if let Some(dest) = self.lhs(c, x) {
                    Some(dest)
                } else {
                    if direct {
                        self.operand(c, &rhs[i], "use");
                    }
                    continue;
                };
                let arg = if direct {
                    self.single_expr(c, &rhs[i])
                } else {
                    tuple.as_ref().and_then(|values| values.get(i)).cloned()
                };
                let Some(mut v) = arg else { continue };
                if direct
                    && v.ty.signature.is_some_and(|s| s.type_params.is_some())
                    && let Err((at, msg)) = v.instantiate_for(
                        c.file,
                        dest.as_ref().map(|d| &d.ty),
                        &c.file.operand_text(x),
                    )
                {
                    c.error(at, msg);
                    continue;
                }
                let context = if !define && blank && lhs.len() == 1 {
                    "assignment to _ identifier"
                } else {
                    usage
                };
                let target = if let Some(dest) = &dest {
                    &dest.ty
                } else {
                    if v.untyped == Some("nil") {
                        c.error(v.x.pos(), format!("use of untyped nil in {context}"));
                        continue;
                    }
                    &v.ty
                };
                match assign::check_value(&c.ty(v.x), &v, target, || context.into()) {
                    Ok(errors) => c.report(errors),
                    Err((pos, msg)) => c.error(pos, msg),
                }
            }
        } else {
            if valid {
                c.assignment_mismatch(lhs.len(), rhs, count);
            }
            if !define && rhs.len() == 1 {
                self.use_lhs(c, lhs);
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
                kind: "local variable",
                id,
                typ: None,
                init: if let Some(vals) = tuple.as_ref().filter(|t| t.len() > 1) {
                    vals.get(i).map(|v| Initializer::inferred(&v.ty))
                } else {
                    rhs.get(i).map(Initializer::Expression)
                },
                used: false,
                type_spec: None,
                constant: None,
            });
        }
    }
}
