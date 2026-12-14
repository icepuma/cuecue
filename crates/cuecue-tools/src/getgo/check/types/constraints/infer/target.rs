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
        if signature.is_some()
            && explicit.len() < list.num_fields()
            && let Some(minor) = self.file.go_minor(self.pkg)
        {
            let bracket = super::super::super::index_pos(fun);
            // An explicit instantiation was already checked at the bracket.
            if minor < 18 && bracket.is_none() {
                self.error(fun.pos(), "function instantiation requires go1.18 or later");
            } else if (18..21).contains(&minor) {
                let mode = if bracket.is_some() {
                    "partially"
                } else {
                    "implicitly"
                };
                self.error(
                    bracket.unwrap_or(fun.pos()),
                    format!("{mode} instantiated function in assignment requires go1.21 or later"),
                );
            }
        }
        owner.signature = Some(sig);
        owner.args = super::explicit_arguments(&v, list, explicit);
        if let Err((pos, msg)) = owner.infer_assignment(fun, signature, name) {
            self.error(pos, msg);
            return;
        }
        if let Some(dest) = dest.as_ref()
            && let Some(msg) = mismatch(&owner, dest, &v.text())
        {
            self.error(v.x.pos(), msg);
        }
    }
}

impl<'a> super::Actual<'a> {
    pub(super) fn instantiate_without_target(
        &mut self,
        file: &crate::getgo::File,
    ) -> Result<(), super::Diagnostic> {
        self.instantiate_for(file, None, "")
    }

    pub(super) fn instantiate_for(
        &mut self,
        file: &crate::getgo::File,
        target: Option<&Ty<'a>>,
        name: &str,
    ) -> Result<(), super::Diagnostic> {
        let Some(params) = self.ty.signature.and_then(|sig| sig.type_params.as_ref()) else {
            return Ok(());
        };
        if self.ty.args.len() >= params.num_fields() {
            return Ok(());
        }
        let x = self.x.unparen();
        let dest = target
            .filter(|_| !matches!(self.x, Expr::Paren { .. }))
            .map(Ty::underlying);
        let signature = dest.as_ref().and_then(|t| {
            t.signature
                .or(match t.x {
                    Expr::FuncType(g) => Some(g.as_ref()),
                    _ => None,
                })
                .map(|g| (t, g))
        });
        if signature.is_none() && self.ty.args.is_empty() {
            return Err((
                x.pos(),
                format!(
                    "cannot use generic function {} without instantiation",
                    file.operand_text(x)
                ),
            ));
        }
        self.ty.infer_assignment(x, signature, name)
    }
}

impl<'a> Ty<'a> {
    // Declarations, assignments and sends can all infer a function value's
    // missing type arguments from the destination signature.
    fn infer_assignment(
        &mut self,
        fun: &Expr,
        signature: Option<(&Ty<'a>, &'a crate::go::ast::FuncType)>,
        name: &str,
    ) -> Result<(), super::Diagnostic> {
        let Some(sig) = self.signature else {
            return Ok(());
        };
        let Some(list) = sig
            .type_params
            .as_ref()
            .filter(|l| self.args.len() < l.num_fields())
        else {
            return Ok(());
        };
        let mut state = Inference::default();
        state.register(self, list, 0);
        if let Some((dest, g)) = signature
            && !state.signatures(self, sig, dest, g)
        {
            let before = self.text();
            let no_match = state.bound.is_empty();
            self.args = state.bindings(0);
            let after = self.text();
            let target = format!("type func{} of {name}", methods::signature(dest, g, false));
            let msg = if no_match {
                let all = parameter_names(list);
                format!("{target} does not match {before} (cannot infer {all})")
            } else if before != after {
                format!("inferred type {after} for {before} does not match {target}")
            } else {
                format!("{target} does not match {before}")
            };
            return Err((fun.pos(), msg));
        }
        state
            .constrain(&[(self, list)])
            .and_then(|()| state.finish(self, list))
            .map_err(|msg| (fun.pos(), msg))?;
        self.verify_inferred(list, application(fun).1, fun.pos())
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
    pub(super) fn assignment_mismatch(&mut self, n: usize, rhs: &[Expr], count: usize) {
        if let Some(v) = rhs.first() {
            let callee = match v.unparen() {
                Expr::Call { fun, .. } if rhs.len() == 1 => {
                    format!("{} returns ", self.file.operand_text(fun))
                }
                _ => String::new(),
            };
            let plural = |n| if n == 1 { "" } else { "s" };
            self.error(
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

    pub(in super::super) fn init(
        &mut self,
        x: &Expr,
        typ: Option<&Expr>,
        tok: Token,
        count: usize,
    ) {
        if typ.is_some_and(|t| self.has_invalid_operand(t)) {
            return;
        }
        let site = self.ty(x);
        if count > 1 {
            if self.has_invalid_operand(x) {
                return;
            }
            let Some(vals) = site.assignment_values(x, &mut BTreeSet::new(), count == 2) else {
                return;
            };
            if vals.is_empty() {
                return self.error(
                    x.pos(),
                    format!("{} (no value) used as value", self.file.operand_text(x)),
                );
            }
            if vals.len() != count {
                return self.assignment_mismatch(count, std::slice::from_ref(x), vals.len());
            }
            if let Some(t) = typ {
                let target = site.at(t);
                for arg in &vals {
                    match assign::check_value(&site, arg, &target, || "multiple assignment".into())
                    {
                        Ok(issues) => self.report(issues),
                        Err((pos, msg)) => self.error(pos, msg),
                    }
                }
            }
            return;
        }
        let mut arg = match self.single_operand(x, "value") {
            Ok(Some(arg)) => arg,
            Ok(None) => return,
            Err(error) => return self.errors.push(error),
        };
        let constant = tok == Token::Const;
        if arg.mode != Mode::Variable && arg.ty.signature.is_some_and(|s| s.type_params.is_some()) {
            // A variable can supply a destination signature in the preceding
            // assignment pass. A constant never supplies one.
            if constant {
                if let Err((pos, msg)) = arg.instantiate_without_target(self.file) {
                    self.error(pos, msg);
                } else {
                    self.error(x.pos(), format!("{} is not constant", arg.operand(&site)));
                }
            }
            return;
        }
        // A failed constant binding owns its initializer diagnostics.
        // Check the binding before assigning the inferred operand type.
        if constant
            || matches!(
                x.unparen(),
                Expr::Binary { .. } | Expr::Unary { .. } | Expr::BasicLit(_) | Expr::Ident(_)
            )
        {
            match self.e.is_constant(&site, self.inherited, x) {
                Err(err) if err.unknown => {}
                Ok(false) if constant => {
                    return self.error(x.pos(), format!("{} is not constant", arg.operand(&site)));
                }
                Err(err) => return self.errors.extend(err.diagnostic),
                _ => {}
            }
        }
        if arg.untyped == Some("nil") && typ.is_none() {
            return self.error(x.pos(), "use of untyped nil in variable declaration");
        }
        if typ.is_none() && (constant || arg.untyped.is_none()) {
            return;
        }
        let target = typ.map_or_else(|| arg.ty.clone(), |t| site.at(t));
        if target.invalid_type() || arg.ty.invalid_type() {
            return;
        }
        match assign::check_value(&site, &arg, &target, || {
            if constant {
                "constant declaration".into()
            } else {
                "variable declaration".into()
            }
        }) {
            Ok(errors) => self.report(errors),
            Err((pos, msg)) => self.error(pos, msg),
        }
    }
}
