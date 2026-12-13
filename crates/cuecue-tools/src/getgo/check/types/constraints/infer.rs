//! Infer type arguments for calls in package initializers. Like go/types,
//! unify typed operands first, then constraints, then untyped constants.
mod arity;
mod assign;
mod values;

use super::{Context, Expr, Token, Ty, application, parameters, token};
use crate::getgo::check::components;
use crate::go::ast::FuncType;
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

type Diagnostic = (token::Pos, String);

struct Actual<'a> {
    x: &'a Expr,
    ty: Ty<'a>,
    untyped: Option<&'static str>,
}

pub(in crate::getgo::check) fn selector_error(
    e: &super::Extractor,
    pkg: &super::Package,
    file: &super::File,
    expr: &Expr,
) -> Option<String> {
    let Expr::Selector { x, sel } = expr else {
        return None;
    };
    let invalid = BTreeSet::new();
    let base = Ty::new(e, pkg, file, x, &invalid);
    let arg = base.single(&mut BTreeSet::new())?;
    let typ = if let Some(kind) = arg.untyped {
        format!("untyped {kind}")
    } else if sel.name == "_"
        || matches!(arg.ty.expand(true).x,Expr::Ident(n) if arg.ty.named().is_none() && e.target.basic(&n.name).is_some() && n.name!="error")
    {
        arg.ty.text()
    } else {
        return None;
    };
    Some(format!(
        "{}.{} undefined (type {typ} has no field or method {})",
        file.expression(x),
        sel.name,
        sel.name
    ))
}

impl Context<'_> {
    pub(super) fn call(&mut self, expr: &Expr) {
        let call = self.ty(expr);
        let Expr::Call { fun, .. } = expr else { return };
        let Some((owner, sig)) = call.function(fun) else {
            return;
        };
        if sig.type_params.is_none() {
            return;
        }
        if let Err((pos, msg)) = call.infer(owner, sig, &mut BTreeSet::new()) {
            self.error(pos, msg);
        }
    }
}

struct Inference<'a> {
    parameters: BTreeSet<&'a str>,
    bound: BTreeMap<&'a str, Ty<'a>>,
}

impl<'a> Ty<'a> {
    fn infer(
        &self,
        mut owner: Self,
        sig: &'a FuncType,
        seen: &mut BTreeSet<*const Expr>,
    ) -> Result<Option<Self>, Diagnostic> {
        let Expr::Call {
            fun,
            args,
            ellipsis,
            ..
        } = self.x
        else {
            return Ok(None);
        };
        let Some(list) = &sig.type_params else {
            return Ok(Some(owner));
        };
        let explicit = application(fun.unparen()).1;
        if explicit.len() > list.num_fields() {
            return Ok(None);
        }
        let mut state = Inference {
            parameters: parameters(list).map(|(n, _)| n).collect(),
            bound: parameters(list)
                .zip(explicit)
                .map(|((n, _), x)| (n, self.at(x)))
                .collect(),
        };
        let mut actual = Vec::new();
        for x in args {
            let Some(values) = self.at(x).values(seen) else {
                return Ok(None);
            };
            actual.extend(values);
        }
        let mut formals: Vec<_> = components(&sig.params).collect();
        owner.args = Rc::new(state.bound.clone());
        arity::check(self, &owner, &formals, &actual)?;
        // A spread passes the entire slice. Only ordinary variadic
        // calls expand the last formal into individual element types.
        if *ellipsis == token::NO_POS
            && let Some(Expr::Ellipsis { elt: Some(elt), .. }) = formals.last().copied()
        {
            formals.pop();
            formals.resize(actual.len(), elt);
        }
        let name = self.at(fun).text();
        let error = |msg: String| (self.x.pos(), format!("in call to {name}, {msg}"));
        let missing = || {
            list.list
                .iter()
                .flat_map(|f| &f.names)
                .map(|n| n.name.as_str())
        };
        for (&formal, arg) in formals.iter().zip(&actual) {
            if arg.untyped.is_some() {
                continue;
            }
            let ty = owner.at(formal);
            if !ty.uses(&state.parameters) {
                continue;
            }
            if !state.unify(&ty, &arg.ty) {
                let mut inferred = owner.clone();
                inferred.args = Rc::new(state.bound.clone());
                let found = inferred.at(formal).text();
                let expected = ty.text();
                let tail = if found == expected {
                    let names = missing()
                        .filter(|n| !state.bound.contains_key(n))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{expected} (cannot infer {names})")
                } else {
                    format!("inferred type {found} for {expected}")
                };
                return Err((
                    arg.x.pos(),
                    format!(
                        "in call to {name}, type {} of {} does not match {tail}",
                        arg.ty.text(),
                        self.file.expression(arg.x)
                    ),
                ));
            }
        }
        if explicit.len() < list.num_fields() {
            loop {
                let count = state.bound.len();
                for (n, t) in parameters(list) {
                    let constraint = owner.at(t);
                    let set = constraint.set();
                    if !set.methods.is_empty()
                        && let Some(arg) = state.bound.get(n).cloned()
                    {
                        for (&method, want) in &set.methods {
                            if let Expr::FuncType(sig) = want.x
                                && let Some((have, other)) =
                                    super::methods::implementation(&arg, method, want)
                            {
                                state.signatures(want, sig, &have, other);
                            }
                        }
                        let mut check = constraint.clone();
                        check.args = Rc::new(state.bound.clone());
                        if let Some(reason) = super::methods::missing(&arg, &check.set().methods) {
                            return Err(error(format!(
                                "{n} (type {}) does not satisfy {} {reason}",
                                arg.text(),
                                constraint.text()
                            )));
                        }
                    }
                    let Some([term]) = set.terms.as_deref() else {
                        continue;
                    };
                    if let Some(arg) = state.bound.get(n).cloned() {
                        if !state.unify(&term.ty.underlying(), &arg.underlying()) {
                            return Err(error(format!(
                                "{n} (type {}) does not satisfy {}",
                                arg.text(),
                                constraint.text()
                            )));
                        }
                    } else if !term.tilde {
                        state.bound.insert(n, term.ty.clone());
                    }
                }
                if state.bound.len() == count {
                    break;
                }
            }
        }
        let mut defaults: BTreeMap<&str, &Actual<'a>> = BTreeMap::new();
        for (&formal, arg) in formals.iter().zip(&actual) {
            let Some(kind) = arg.untyped else { continue };
            let Expr::Ident(id) = formal.unparen() else {
                continue;
            };
            let n = id.name.as_str();
            if kind == "nil" || !state.parameters.contains(n) || state.bound.contains_key(n) {
                continue;
            }
            if let Some(prev) = defaults.get(n)
                && let Some(old) = prev.untyped
            {
                if old == kind {
                    continue;
                }
                let (Some(a), Some(b)) = (values::rank(old), values::rank(kind)) else {
                    return Err((
                        arg.x.pos(),
                        format!(
                            "in call to {name}, mismatched types untyped {old} and untyped {kind} (cannot infer {n})"
                        ),
                    ));
                };
                if a >= b {
                    continue;
                }
            }
            defaults.insert(n, arg);
        }
        state
            .bound
            .extend(defaults.into_iter().map(|(n, arg)| (n, arg.ty.clone())));
        for id in list.list.iter().flat_map(|f| &f.names) {
            if !state.bound.contains_key(id.name.as_str()) {
                return Err(error(format!(
                    "cannot infer {} (declared at {})",
                    id.name,
                    owner.file.positions.position(id.pos())
                )));
            }
        }
        owner.args = Rc::new(state.bound);
        for (&formal, arg) in formals.iter().zip(&actual) {
            assign::check(self, arg, &owner.at(formal))?;
        }
        if explicit.len() < list.num_fields() {
            for (i, (n, t)) in parameters(list).enumerate() {
                if let Some(msg) = owner.args[n].failure(&owner.at(t)) {
                    return Err((explicit.get(i).map_or(self.x.pos(), Expr::pos), msg));
                }
            }
        }
        Ok(Some(owner))
    }

    fn uses(&self, names: &BTreeSet<&str>) -> bool {
        let mut found = false;
        crate::go::ast::inspect_exprs(self.x, &mut |x| {
            found |= matches!(x,Expr::Ident(n) if n.name_pos!=token::NO_POS && names.contains(n.name.as_str()) && !self.args.contains_key(n.name.as_str()));
            !found
        });
        found
    }
}

impl<'a> Inference<'a> {
    fn signatures(&mut self, l: &Ty<'a>, f: &'a FuncType, r: &Ty<'a>, g: &'a FuncType) -> bool {
        let fields = |sig: &'a FuncType| {
            components(&sig.params).chain(sig.results.iter().flat_map(components))
        };
        f.params.num_fields() == g.params.num_fields()
            && fields(f).count() == fields(g).count()
            && fields(f)
                .zip(fields(g))
                .all(|(x, y)| self.unify(&l.at(x), &r.at(y)))
    }
    fn unify(&mut self, left: &Ty<'a>, right: &Ty<'a>) -> bool {
        if let Expr::Ident(n) = left.x
            && self.parameters.contains(n.name.as_str())
            && n.name_pos != token::NO_POS
        {
            if let Some(prev) = self.bound.get(n.name.as_str()) {
                return prev.key() == right.key();
            }
            self.bound.insert(&n.name, right.clone());
            return true;
        }
        if left.key() == right.key() {
            return true;
        }
        if let (Some(a), Some(b)) = (left.named(), right.named()) {
            if a.0.import_path != b.0.import_path || a.1 != b.1 {
                return false;
            }
            let xs = application(left.x).1;
            let ys = application(right.x).1;
            return xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys)
                    .all(|(x, y)| self.unify(&left.at(x), &right.at(y)));
        }
        let l = left.underlying();
        let r = right.underlying();
        match (l.x, r.x) {
            (
                Expr::Ellipsis { elt: Some(x), .. },
                Expr::ArrayType {
                    len: None, elt: y, ..
                },
            ) => self.unify(&l.at(x), &r.at(y)),
            (Expr::ArrayType { len: a, elt: x, .. }, Expr::ArrayType { len: b, elt: y, .. }) => {
                a.as_ref().map(|n| l.file.expression(n)) == b.as_ref().map(|n| r.file.expression(n))
                    && self.unify(&l.at(x), &r.at(y))
            }
            (Expr::Star { x, .. }, Expr::Star { x: y, .. })
            | (Expr::ChanType { value: x, .. }, Expr::ChanType { value: y, .. }) => {
                self.unify(&l.at(x), &r.at(y))
            }
            (
                Expr::MapType {
                    key: a, value: b, ..
                },
                Expr::MapType {
                    key: x, value: y, ..
                },
            ) => self.unify(&l.at(a), &r.at(x)) && self.unify(&l.at(b), &r.at(y)),
            (Expr::FuncType(f), Expr::FuncType(g)) => self.signatures(&l, f, &r, g),
            (Expr::FuncType(f), _) if r.signature.is_some() => {
                r.signature.is_some_and(|g| self.signatures(&l, f, &r, g))
            }
            (Expr::StructType { fields: a, .. }, Expr::StructType { fields: b, .. }) => {
                let names = |list: &'a super::FieldList| {
                    list.list.iter().flat_map(|f| &f.names).map(|id| &id.name)
                };
                names(a).eq(names(b))
                    && a.num_fields() == b.num_fields()
                    && components(a)
                        .zip(components(b))
                        .all(|(x, y)| self.unify(&l.at(x), &r.at(y)))
            }
            _ => l.key() == r.key(),
        }
    }
}
