//! A function value can obtain its type arguments from the signature on
//! the left of an assignment. A call cannot infer them from its result.
use super::super::methods;
use super::{BTreeSet, Context, Expr, Inference, Ty, application, assign, parameter_names};

impl Context<'_> {
    pub(in super::super) fn assignment(&mut self, name: &str, target: Option<&Expr>, value: &Expr) {
        let v = self.ty(value);
        let fun = match v.x {
            Expr::Call { fun, .. } => fun.unparen(),
            x => x,
        };
        let dest = target.map(|x| self.ty(x));
        if let Some(dest) = &dest
            && !matches!(v.x, Expr::Call { .. })
            && let Some(arg) = v.single(&mut BTreeSet::new())
            && arg.ty.signature.is_none_or(|sig| sig.type_params.is_none())
            && (arg.addressable || matches!(v.x, Expr::Selector { .. }) && arg.untyped.is_none())
        {
            if let Some(cause) = assign::failure(&arg.ty, dest) {
                self.error(
                    v.x.pos(),
                    format!(
                        "cannot use {} ({}) as {} value in variable declaration{cause}",
                        self.file.expression(value),
                        arg.description(),
                        dest.text()
                    ),
                );
            }
            return;
        }
        let Some((mut owner, sig)) = v.function(fun, &mut BTreeSet::new()) else {
            return;
        };
        let result = if matches!(v.x, Expr::Call { .. }) {
            let Some(dest) = dest.as_ref() else { return };
            let Some(arg) = v.single(&mut BTreeSet::new()) else {
                return;
            };
            mismatch(&arg.ty, dest, &self.file.expression(value))
        } else {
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
                    let target =
                        format!("type func{} of {name}", methods::signature(dest, g, false));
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
            dest.as_ref()
                .and_then(|dest| mismatch(&owner, dest, &v.text()))
        };
        if let Some(msg) = result {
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
