//! A function value can obtain its type arguments from the signature on
//! the left of an assignment. A call cannot infer them from its result.
use super::super::methods;
use super::{
    BTreeSet, Context, Expr, Inference, Mode, Token, Ty, application, assign, parameter_names,
};

impl Context<'_> {
    pub(in super::super) fn assignment(&mut self, name: &str, target: Option<&Expr>, value: &Expr) {
        let v = self.ty(value);
        let fun = v.x;
        let dest = target.map(|x| self.ty(x));
        let Some((mut owner, sig)) = v.function(fun, &mut BTreeSet::new()) else {
            return;
        };
        let Some(list) = sig.type_params.as_ref().filter(|_| owner.args.is_empty()) else {
            return;
        };
        let explicit = application(fun).1;
        if explicit.len() > list.num_fields() {
            return;
        }
        let target = dest.as_ref().map(Ty::underlying);
        let signature = target.as_ref().and_then(|t| match t.x {
            Expr::FuncType(g) if !matches!(value, Expr::Paren { .. }) => Some((t, g.as_ref())),
            _ => None,
        });
        if signature.is_none() && explicit.is_empty() {
            self.error(
                v.x.pos(),
                format!(
                    "cannot use generic function {} without instantiation",
                    v.text()
                ),
            );
            return;
        }
        owner.signature = Some(sig);
        let mut state = Inference::default();
        owner.args = super::explicit_arguments(&v, list, explicit);
        if explicit.len() < list.num_fields() {
            state.register(&mut owner, list, 0);
            if let Some((dest, g)) = signature
                && !state.signatures(&owner, sig, dest, g)
            {
                let before = owner.text();
                let no_match = state.bound.is_empty();
                owner.args = state.bindings(0);
                let after = owner.text();
                let target = format!("type func{} of {name}", methods::signature(dest, g, false));
                let msg = if no_match {
                    let all = parameter_names(list);
                    format!("{target} does not match {before} (cannot infer {all})")
                } else if before != after {
                    format!("inferred type {after} for {before} does not match {target}")
                } else {
                    format!("{target} does not match {before}")
                };
                self.error(v.x.pos(), msg);
                return;
            }
            if let Err(msg) = state
                .constrain(&[(&owner, list)])
                .and_then(|()| state.finish(&mut owner, list))
            {
                self.error(v.x.pos(), msg);
                return;
            }
            if let Err((pos, msg)) = owner.verify_inferred(list, explicit, v.x.pos()) {
                self.error(pos, msg);
                return;
            }
        }
        if let Some(dest) = dest.as_ref()
            && let Some(msg) = mismatch(&owner, dest, &v.text())
        {
            self.error(v.x.pos(), msg);
        }
    }
}

fn mismatch(actual: &Ty<'_>, want: &Ty<'_>, source: &str) -> Option<String> {
    let cause = assign::failure(actual, want)?;
    Some(format!(
        "cannot use {source} (value of type {}) as {} value in variable declaration{cause}",
        actual.text(),
        want.text()
    ))
}

impl Context<'_> {
    pub(in super::super) fn init(
        &mut self,
        x: &Expr,
        typ: Option<&Expr>,
        tok: Token,
        count: usize,
    ) {
        if self.has_invalid_operand(x) || typ.is_some_and(|t| self.has_invalid_operand(t)) {
            return;
        }
        let site = self.ty(x);
        let Some(mut vals) = site.values(&mut BTreeSet::new()) else {
            return;
        };
        let constant = tok == Token::Const;
        if count > 1 {
            if let Expr::Call { fun, .. } = x.unparen()
                && self.file.unsafe_member(fun).is_some()
            {
                let name = self.file.expression(fun);
                return self.error(
                    x.pos(),
                    format!("assignment mismatch: {count} variables but {name} returns 1 value"),
                );
            }
            if matches!(x.unparen(), Expr::Index { .. } | Expr::IndexList { .. })
                && !(count == 2 && matches!(vals.as_slice(), [arg] if arg.mode == Mode::MapIndex))
            {
                return self.error(
                    x.pos(),
                    format!("assignment mismatch: {count} variables but 1 value"),
                );
            }
            if let Some(t) = typ {
                let target = site.at(t);
                for (pos, msg) in site.multi_assignment(&vals, &target, count) {
                    self.error(pos, msg);
                }
            }
            return;
        }
        let [arg] = vals.as_mut_slice() else { return };
        arg.x = x;
        // Generic functions get their type arguments from the destination
        // signature in the preceding inference pass.
        if arg.ty.signature.is_some_and(|s| s.type_params.is_some()) {
            return;
        }
        if arg.untyped == Some("nil") {
            if constant {
                return self.error(x.pos(), "nil is not constant");
            }
            if typ.is_none() {
                return self.error(x.pos(), "use of untyped nil in variable declaration");
            }
        }
        if constant
            || matches!(
                x.unparen(),
                Expr::Binary { .. } | Expr::Unary { .. } | Expr::BasicLit(_)
            )
        {
            match self
                .e
                .is_constant(self.pkg, self.iota, self.inherited, self.file, x)
            {
                Ok(false) if constant => {
                    return self.error(x.pos(), format!("{} is not constant", arg.operand(&site)));
                }
                Err(msg) => return self.errors.push(msg),
                _ => {}
            }
        }
        if typ.is_none() && (constant || arg.untyped.is_none()) {
            return;
        }
        let target = typ.map_or_else(|| arg.ty.clone(), |t| site.at(t));
        if target.invalid_type() || arg.ty.invalid_type() {
            return;
        }
        if arg.untyped.and_then(super::values::rank).is_some() {
            let materialized = if target.underlying().interface() {
                &arg.ty
            } else {
                &target
            };
            if let Some((pos, msg)) = site.shift_context(x, materialized) {
                return self.error(pos, msg);
            }
        }
        if let Err((pos, msg)) = assign::check_value(&site, arg, &target, || {
            if constant {
                "constant declaration".into()
            } else {
                "variable declaration".into()
            }
        }) {
            self.error(pos, msg);
        }
    }
}

impl Ty<'_> {
    fn multi_assignment(
        &self,
        vals: &[super::Actual<'_>],
        dest: &Ty<'_>,
        count: usize,
    ) -> Vec<super::Diagnostic> {
        let mut errors = Vec::new();
        if let [arg] = vals
            && count == 2
            && matches!(arg.mode, Mode::CommaOk | Mode::MapIndex)
        {
            if let Err(err) = assign::check_value(self, arg, dest, || "multiple assignment".into())
            {
                errors.push(err);
            }
            let base = dest.underlying();
            if base.key() != "bool" && !base.interface() {
                errors.push((self.x.pos(),format!("cannot use ok value of (comma, ok) expression (untyped bool value) as {} value in multiple assignment",dest.text())));
            }
        } else if vals.len() == count {
            for (i, arg) in vals.iter().enumerate() {
                if let Some(cause) = assign::failure(&arg.ty, dest) {
                    let result = super::function_result(i);
                    errors.push((
                        self.x.pos(),
                        format!(
                            "cannot use {result} ({}) as {} value in multiple assignment{cause}",
                            arg.description(),
                            dest.text()
                        ),
                    ));
                }
            }
        }
        errors
    }
}
