//! Infer type arguments for calls in package initializers. Like go/types,
//! unify typed operands first, then constraints, then untyped constants.
mod arity;
mod assign;
mod target;
mod values;

use super::{Context, Expr, FieldList, Token, Ty, application, parameters, token};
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
        if let Err((pos, msg)) = call.infer(owner, sig, &mut BTreeSet::new()) {
            self.error(pos, msg);
        }
    }
}

fn parameter_names(list: &FieldList) -> String {
    let names = parameters(list).map(|(n, _)| n).collect::<Vec<_>>();
    match names.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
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
        let list = sig.type_params.as_ref().filter(|_| owner.args.is_empty());
        let explicit = application(fun.unparen()).1;
        if explicit.len() > list.map_or(0, FieldList::num_fields) {
            return Ok(None);
        }
        let inference = list.map(|list| {
            let state = Inference::new(self, list, explicit);
            owner.args = Rc::new(state.bound.clone());
            (list, state)
        });
        let mut actual = Vec::new();
        for x in args {
            let Some(values) = self.at(x).values(seen) else {
                return Ok(None);
            };
            actual.extend(values);
        }
        let mut formals: Vec<_> = components(&sig.params).collect();
        arity::check(self, &owner, &formals, &actual)?;
        // A spread passes the entire slice. Only ordinary variadic
        // calls expand the last formal into individual element types.
        if *ellipsis == token::NO_POS
            && let Some(Expr::Ellipsis { elt: Some(elt), .. }) = formals.last().copied()
        {
            formals.pop();
            formals.resize(actual.len(), elt);
        }
        if let Some((list, mut state)) = inference
            && explicit.len() < list.num_fields()
        {
            let name = self.at(fun).text();
            let error = |msg: String| (self.x.pos(), format!("in call to {name}, {msg}"));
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
                    let tail = if state.bound.is_empty() {
                        format!("{expected} (cannot infer {})", parameter_names(list))
                    } else if found == expected {
                        expected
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
            state.constrain(&owner, list).map_err(&error)?;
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
            state.finish(&mut owner, list).map_err(error)?;
        }
        for (&formal, arg) in formals.iter().zip(&actual) {
            assign::check(self, arg, &owner.at(formal))?;
        }
        if let Some(list) = list {
            owner.verify_inferred(list, explicit, self.x.pos())?;
        }
        Ok(Some(owner))
    }

    fn verify_inferred(
        &self,
        list: &'a FieldList,
        explicit: &[Expr],
        pos: token::Pos,
    ) -> Result<(), Diagnostic> {
        // The indexed expression checks a complete explicit argument list.
        if explicit.len() < list.num_fields() {
            for (i, (n, t)) in parameters(list).enumerate() {
                if let Some(msg) = self.args[n].failure(&self.at(t)) {
                    return Err((explicit.get(i).map_or(pos, Expr::pos), msg));
                }
            }
        }
        Ok(())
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
    fn new(caller: &Ty<'a>, list: &'a FieldList, explicit: &'a [Expr]) -> Self {
        Self {
            parameters: parameters(list).map(|(n, _)| n).collect(),
            bound: parameters(list)
                .zip(explicit)
                .map(|((n, _), x)| (n, caller.at(x)))
                .collect(),
        }
    }
    fn constrain(&mut self, owner: &Ty<'a>, list: &'a FieldList) -> Result<(), String> {
        loop {
            let count = self.bound.len();
            for (n, t) in parameters(list) {
                let constraint = owner.at(t);
                let set = constraint.set();
                if !set.methods.is_empty()
                    && let Some(arg) = self.bound.get(n).cloned()
                {
                    for (&method, want) in &set.methods {
                        if let Expr::FuncType(sig) = want.x
                            && let Some((have, other)) =
                                super::methods::implementation(&arg, method, want)
                        {
                            self.signatures(want, sig, &have, other);
                        }
                    }
                    let mut check = constraint.clone();
                    check.args = Rc::new(self.bound.clone());
                    if let Some(reason) = super::methods::missing(&arg, &check.set().methods) {
                        return Err(format!(
                            "{n} (type {}) does not satisfy {} {reason}",
                            arg.text(),
                            constraint.text()
                        ));
                    }
                }
                let Some([term]) = set.terms.as_deref() else {
                    continue;
                };
                if let Some(arg) = self.bound.get(n).cloned() {
                    if !self.unify(&term.ty.underlying(), &arg.underlying()) {
                        return Err(format!(
                            "{n} (type {}) does not satisfy {}",
                            arg.text(),
                            constraint.text()
                        ));
                    }
                } else if !term.tilde {
                    self.bound.insert(n, term.ty.clone());
                }
            }
            if self.bound.len() == count {
                break;
            }
        }

        Ok(())
    }
    fn finish(self, owner: &mut Ty<'a>, list: &'a FieldList) -> Result<(), String> {
        for id in list.list.iter().flat_map(|f| &f.names) {
            if !self.bound.contains_key(id.name.as_str()) {
                return Err(format!(
                    "cannot infer {} (declared at {})",
                    id.name,
                    owner.file.positions.position(id.pos())
                ));
            }
        }
        owner.args = Rc::new(self.bound);
        Ok(())
    }
    fn signatures(&mut self, l: &Ty<'a>, f: &'a FuncType, r: &Ty<'a>, g: &'a FuncType) -> bool {
        let variadic = |sig: &FuncType| {
            matches!(
                sig.params.list.last().and_then(|f| f.typ.as_ref()),
                Some(Expr::Ellipsis { .. })
            )
        };
        let pair = |a: &'a FieldList, b: &'a FieldList| components(a).zip(components(b));
        if variadic(f) != variadic(g)
            || f.params.num_fields() != g.params.num_fields()
            || !pair(&f.params, &g.params).all(|(x, y)| self.unify(&l.at(x), &r.at(y)))
        {
            return false;
        }
        match (&f.results, &g.results) {
            (Some(a), Some(b)) => {
                a.num_fields() == b.num_fields()
                    && pair(a, b).all(|(x, y)| self.unify(&l.at(x), &r.at(y)))
            }
            (a, b) => {
                a.as_ref().is_none_or(|a| a.num_fields() == 0)
                    && b.as_ref().is_none_or(|b| b.num_fields() == 0)
            }
        }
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
                Expr::Ellipsis { elt: Some(y), .. }
                | Expr::ArrayType {
                    len: None, elt: y, ..
                },
            )
            | (Expr::Star { x, .. }, Expr::Star { x: y, .. })
            | (Expr::ChanType { value: x, .. }, Expr::ChanType { value: y, .. }) => {
                self.unify(&l.at(x), &r.at(y))
            }
            (Expr::ArrayType { len: a, elt: x, .. }, Expr::ArrayType { len: b, elt: y, .. }) => {
                a.as_ref().map(|n| l.file.expression(n)) == b.as_ref().map(|n| r.file.expression(n))
                    && self.unify(&l.at(x), &r.at(y))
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
