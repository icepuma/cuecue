//! Infer type arguments for calls in package initializers. Like go/types,
//! unify typed operands first, then constraints, then untyped constants.
mod allocation;
mod arity;
mod assertion;
mod assign;
mod binary;
mod bindings;
mod body;
mod builtin;
mod callee;
mod conversion;
mod index;
mod literal;
mod make;
mod numeric;
mod offset;
mod unary;
mod unsafe_builtins;
use bindings::explicit_arguments;
mod target;
mod values;

use super::super::numeric_builtin;
use super::methods::{self, Selection};
use super::{Context, Expr, FieldList, Token, Ty, application, parameters, token};
use crate::getgo::check::components;
use crate::go::ast::FuncType;
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

type Diagnostic = (token::Pos, String);

#[derive(Clone, PartialEq, Eq)]
enum Mode<'a> {
    Invalid(String),
    Value,
    NamedResult(&'a str),
    FunctionResult(usize),
    OkValue,
    Variable,
    MapIndex,
    CommaOk,
}

#[derive(Clone)]
struct Actual<'a> {
    x: &'a Expr,
    ty: Ty<'a>,
    untyped: Option<&'static str>,
    mode: Mode<'a>,
}

mod selector;
pub(super) use selector::selector_error;

impl<'ctx> Context<'ctx> {
    pub(super) fn has_invalid_operand(&self, x: &Expr) -> bool {
        if self.invalid.is_empty() {
            return false;
        }
        let mut found = false;
        crate::go::ast::inspect_exprs(x, &mut |v| {
            found |= self.invalid.contains(&std::ptr::from_ref(v));
            // A literal keeps its declared type even if one of its
            // elements is invalid. The element checks still matter to len.
            if let Expr::CompositeLit { typ, .. } = v {
                found |= typ.as_ref().is_some_and(|t| self.has_invalid_operand(t));
                return false;
            }
            // After checking the type and arity, go/types keeps make's
            // result type even when a length or capacity is invalid.
            if let Expr::Call { fun, .. } = v
                && self.pkg.builtin(fun) == Some("make")
                && !self.bounds.contains_key("make")
                && self.ty(fun).binding(fun.unparen()).is_none()
            {
                return false;
            }
            // Argument errors do not change a known result type, even
            // inside a larger expression. Generic inference needs its inputs.
            if !found
                && let Expr::Call { fun, .. } = v
                && let call = self.ty(v)
                && let Some((owner, sig)) = call.function(fun, &mut BTreeSet::new())
                && call.declared_results(owner, sig).is_some()
            {
                found = self.has_invalid_operand(fun);
                return false;
            }
            // The result type of a subscript survives errors in its indices.
            // A bad base already invalidated the subscript itself.
            !found
                && !matches!(
                    v,
                    Expr::Index { .. } | Expr::IndexList { .. } | Expr::Slice { .. }
                )
        });
        found
    }

    fn single_operand<'a>(&self, x: &'a Expr, usage: &str) -> Result<Option<Actual<'a>>, String>
    where
        'ctx: 'a,
    {
        self.single_operand_in(x, usage, &mut BTreeSet::new())
    }

    fn single_operand_in<'a>(
        &self,
        x: &'a Expr,
        usage: &str,
        seen: &mut BTreeSet<*const Expr>,
    ) -> Result<Option<Actual<'a>>, String>
    where
        'ctx: 'a,
    {
        if self.has_invalid_operand(x) {
            return Ok(None);
        }
        let site = self.ty(x);
        let Some(mut vals) = site.values(seen) else {
            return Ok(None);
        };
        if let [arg] = vals.as_mut_slice() {
            arg.x = x;
            return Ok(vals.pop());
        }
        let msg = if vals.is_empty() {
            format!("{} (no value) used as {usage}", self.file.operand_text(x))
        } else {
            site.multiple_values(x, &vals)
        };
        Err(self.diagnostic(x.pos(), msg))
    }

    fn checked_operand<'a>(&self, x: &'a Expr, usage: &str) -> Result<Option<Actual<'a>>, String>
    where
        'ctx: 'a,
    {
        let arg = self.single_operand(x, usage)?;
        if arg.is_some()
            && matches!(
                x.unparen(),
                Expr::Binary { .. } | Expr::Unary { .. } | Expr::BasicLit(_)
            )
            && let Err(err) = self.e.is_constant(&self.ty(x), self.inherited, x)
            && !err.unknown
        {
            return err.diagnostic.map_or(Ok(None), Err);
        }
        Ok(arg)
    }

    // Operators have no target signature for reverse inference. A generic
    // function can only use its explicit arguments and constraints here.
    fn standalone_operand<'a>(&self, x: &'a Expr, usage: &str) -> Result<Option<Actual<'a>>, String>
    where
        'ctx: 'a,
    {
        let Some(mut arg) = self.checked_operand(x, usage)? else {
            return Ok(None);
        };
        arg.instantiate_without_target(self.file)
            .map_err(|(pos, msg)| self.diagnostic(pos, msg))?;
        Ok(Some(arg))
    }

    fn report(&mut self, errors: Vec<Diagnostic>) {
        for (pos, msg) in errors {
            self.error(pos, msg);
        }
    }

    pub(super) fn call_argument_error(&self, x: &Expr, sole: bool) -> Option<String> {
        if self.has_invalid_operand(x) {
            return None;
        }
        let site = self.ty(x);
        let values = site.values(&mut BTreeSet::new())?;
        let msg = match values.as_slice() {
            [] => format!("{} (no value) used as value", self.file.operand_text(x)),
            [_] => return None,
            _ if sole => return None,
            _ => site.multiple_values(x, &values),
        };
        Some(self.diagnostic(x.pos(), msg))
    }

    pub(super) fn call(&mut self, expr: &Expr) {
        let Expr::Call { fun, .. } = expr else { return };
        if self.has_invalid_operand(fun) {
            return;
        }
        let call = self.ty(expr);
        let mut seen = BTreeSet::new();
        let Some((owner, sig)) = call.function(fun, &mut seen) else {
            return;
        };
        let mut errors = Vec::new();
        let result = call.infer(owner, sig, &mut seen, &mut errors, |x| {
            self.has_invalid_operand(x)
        });
        self.report(errors);
        if let Err((pos, msg)) = result {
            self.error(pos, msg);
        }
    }
}

fn parameter_names(list: &FieldList) -> String {
    names_string(&parameters(list).map(|(n, _)| n).collect::<Vec<_>>())
}
fn names_string(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

type TypeSite = (Option<usize>, *const Expr);

#[derive(Default)]
struct Inference<'a> {
    comparing: BTreeSet<(TypeSite, TypeSite)>,
    slots: BTreeMap<(usize, &'a str), usize>,
    bound: BTreeMap<usize, Ty<'a>>,
}

impl<'a> Ty<'a> {
    fn params(&self, sig: &'a FuncType) -> impl Iterator<Item = Self> {
        self.receiver
            .iter()
            .map(|recv| recv.0.clone())
            .chain(components(&sig.params).map(|t| self.at(t)))
    }

    // Match go/types.callExpr: argument errors leave the result tuple
    // intact if its types do not require inference.
    fn declared_results(&self, mut owner: Self, sig: &'a FuncType) -> Option<Self> {
        let Some(list) = sig.type_params.as_ref().filter(|_| owner.args.is_empty()) else {
            return Some(owner);
        };
        let Expr::Call { fun, .. } = self.x else {
            return None;
        };
        let explicit = application(fun.unparen()).1;
        if explicit.len() > list.num_fields() {
            return None;
        }
        if explicit.len() == list.num_fields() {
            owner.args = explicit_arguments(self, list, explicit);
        } else {
            // Go defers partial instantiation until inference succeeds.
            let mut scope = owner.clone();
            Inference::default().register(&mut scope, list, 0);
            if sig
                .results
                .iter()
                .flat_map(components)
                .any(|x| scope.at(x).uses_parameters())
            {
                return None;
            }
        }
        Some(owner)
    }

    fn infer(
        &self,
        mut owner: Self,
        sig: &'a FuncType,
        seen: &mut BTreeSet<*const Expr>,
        errors: &mut Vec<Diagnostic>,
        invalid: impl Fn(&Expr) -> bool,
    ) -> Result<Option<Self>, Diagnostic> {
        let Expr::Call {
            fun,
            args,
            ellipsis,
            lparen,
            ..
        } = self.x
        else {
            return Ok(None);
        };
        let list = sig.type_params.as_ref().filter(|_| owner.args.is_empty());
        // An index on a collection of functions selects a value. Only a
        // generic signature consumes the bracketed expressions as types.
        let explicit = if list.is_some() {
            application(fun.unparen()).1
        } else {
            &[]
        };
        if explicit.len() > list.map_or(0, FieldList::num_fields) {
            return Ok(None);
        }
        let mut state = Inference::default();
        if let Some(list) = list {
            owner.args = explicit_arguments(self, list, explicit);
            if explicit.len() < list.num_fields() {
                state.register(&mut owner, list, 0);
            }
        }
        let mut actual = Vec::new();
        for x in args {
            let site = self.at(x);
            let values = site.values(seen);
            if invalid(x) {
                actual.push(Actual {
                    x,
                    mode: Mode::Invalid(site.invalid_argument_type(
                        values.as_deref(),
                        seen,
                        &invalid,
                    )),
                    ty: site,
                    untyped: None,
                });
            } else if let Some(values) = values
                && !values.is_empty()
                && (args.len() == 1 || values.len() == 1)
            {
                // Ty::at strips parentheses for lookup. Like go/types.rawExpr,
                // restore the caller's expression for each value it supplies.
                actual.extend(values.into_iter().map(|value| Actual { x, ..value }));
            } else {
                return Ok(None);
            }
        }
        let mut formals: Vec<_> = owner.params(sig).collect();
        let mut generic = Vec::new();
        for (i, arg) in actual.iter_mut().enumerate() {
            let Some(params) = arg.ty.signature.and_then(|s| s.type_params.as_ref()) else {
                continue;
            };
            if arg.ty.args.len() >= params.num_fields() {
                continue;
            }
            if matches!(arg.x, Expr::Paren { .. }) {
                // Inference stops at the parentheses. The inner expression
                // must supply a fully instantiated function on its own.
                let inner = arg.x.unparen();
                return Err((
                    inner.pos(),
                    format!(
                        "cannot use generic function {} without instantiation",
                        self.file.operand_text(inner)
                    ),
                ));
            }
            // Before Go 1.21 partial function arguments must infer their
            // remaining types without the enclosing call's signature.
            if !arg.ty.args.is_empty() && self.file.go_minor(self.pkg).is_some_and(|v| v < 21) {
                arg.instantiate_without_target(self.file)?;
                continue;
            }
            state.register(&mut arg.ty, params, i + 1);
            generic.push((i, params));
        }
        arity::check(self, &formals, &actual)?;
        if owner.scope.is_some() {
            let (pos, feature) = match super::super::index_pos(fun) {
                Some(pos) => (pos, "function instantiation"),
                None => (*lparen, "implicit function instantiation"),
            };
            if let Some(msg) = self.file.version_error(self.pkg, 18, feature) {
                errors.push((pos, msg));
            }
        }
        if let Some(&(i, _)) = generic.first()
            && let Some(msg) = self.file.version_error(
                self.pkg,
                21,
                "implicitly instantiated function as argument",
            )
        {
            errors.push((actual[i].x.pos(), msg));
        }
        // A spread passes the entire slice. Only ordinary variadic
        // calls expand the last formal into individual element types.
        if *ellipsis == token::NO_POS
            && let Some(Expr::Ellipsis { elt: Some(elt), .. }) = formals.last().map(|t| t.x)
        {
            formals.pop();
            formals.resize(actual.len(), owner.at(elt));
        }
        let callee = list.filter(|_| owner.scope.is_some());
        if !state.slots.is_empty() {
            if actual
                .iter()
                .any(|arg| matches!(arg.mode, Mode::Invalid(_)))
            {
                return Ok(None);
            }
            let name = self.at(fun).text();
            let error = |msg: String| (self.x.pos(), format!("in call to {name}, {msg}"));
            for (formal, arg) in formals.iter().zip(&actual) {
                if arg.untyped.is_some() {
                    continue;
                }
                if !formal.uses_parameters() && arg.ty.scope.is_none() {
                    continue;
                }
                if !state.unify(formal, &arg.ty) {
                    let mut inferred = formal.clone();
                    if owner.scope.is_some() {
                        inferred.args = state.partial(0);
                    }
                    let found = inferred.at(formal.x).text();
                    let expected = formal.text();
                    let tail = if state.bound.is_empty() {
                        let names = callee
                            .into_iter()
                            .chain(generic.iter().map(|&(_, l)| l))
                            .flat_map(parameters)
                            .map(|(n, _)| n)
                            .collect::<Vec<_>>();
                        format!("{expected} (cannot infer {})", names_string(&names))
                    } else if found == expected {
                        expected
                    } else {
                        format!("inferred type {found} for {expected}")
                    };
                    return Err((
                        arg.x.pos(),
                        format!(
                            "in call to {name}, type {} of {} does not match {tail}",
                            arg.diagnostic_type(),
                            self.file.operand_text(arg.x)
                        ),
                    ));
                }
            }
            let groups = callee
                .into_iter()
                .map(|list| (&owner, list))
                .chain(generic.iter().map(|&(i, list)| (&actual[i].ty, list)))
                .collect::<Vec<_>>();
            state.constrain(&groups).map_err(&error)?;
            // Compute the maximum untyped kind for each declared parameter
            // before applying defaults to slots shared by multiple parameters.
            let mut defaults: BTreeMap<&str, &Actual<'a>> = BTreeMap::new();
            for (formal, arg) in formals.iter().zip(&actual) {
                let Some(kind) = arg.untyped else { continue };
                let Expr::Ident(id) = formal.x.unparen() else {
                    continue;
                };
                let n = id.name.as_str();
                let Some(slot) = state.slot(formal) else {
                    continue;
                };
                if kind == "nil" || state.bound.contains_key(&slot) {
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
            if let Some(list) = callee {
                for (n, _) in parameters(list) {
                    if let Some(arg) = defaults.get(n) {
                        state.bound.insert(state.slots[&(0, n)], arg.ty.clone());
                    }
                }
                state.finish(&mut owner, list).map_err(&error)?;
            }
            for &(i, params) in &generic {
                state.finish(&mut actual[i].ty, params).map_err(&error)?;
            }
        }
        for (formal, arg) in formals.iter().zip(&actual) {
            if matches!(arg.mode, Mode::Invalid(_)) {
                continue;
            }
            // Once inference succeeds, each argument is checked independently.
            let result = if formal.scope == Some(0) {
                assign::check(self, arg, &owner.at(formal.x))
            } else {
                assign::check(self, arg, formal)
            };
            match result {
                Ok(extra) => errors.extend(extra),
                Err(error) => errors.push(error),
            }
        }
        if let Some(list) = list {
            owner.verify_inferred(list, explicit, self.x.pos())?;
        }
        for (i, params) in generic {
            actual[i].ty.verify_inferred(params, &[], self.x.pos())?;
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
}

impl Ty<'_> {
    pub(in super::super) fn imported_operand(&self) -> Option<String> {
        let arg = self.single(&mut BTreeSet::new())?;
        if let Some(sig) = arg.ty.signature
            && let Some(list) = &sig.type_params
        {
            let name = arg.source(self);
            let typ = arg.generic_signature(sig, list);
            return Some(format!("{name} (value of type {typ})"));
        }
        Some(arg.operand(self))
    }
}

impl Actual<'_> {
    fn diagnostic_type(&self) -> String {
        if let Mode::Invalid(text) = &self.mode {
            return text.clone();
        }
        if self.ty.scope.is_some()
            && let Some(sig) = self.ty.signature
            && let Some(list) = &sig.type_params
        {
            return self.generic_signature(sig, list);
        }
        self.ty.text()
    }

    fn generic_signature(&self, sig: &FuncType, list: &FieldList) -> String {
        let params = super::super::parameter_declarations(self.ty.file, list);
        let mut original = self.ty.clone();
        original.args = Rc::default();
        format!(
            "func[{params}]{}",
            super::methods::signature(&original, sig, false)
        )
    }
}

impl<'a> Inference<'a> {
    fn constrain(&mut self, groups: &[(&Ty<'a>, &'a FieldList)]) -> Result<(), String> {
        loop {
            let count = self.bound.len();
            for &(owner, list) in groups {
                let Some(scope) = owner.scope else {
                    continue;
                };
                for (n, t) in parameters(list) {
                    let slot = self.slots[&(scope, n)];
                    let constraint = owner.at(t);
                    let set = constraint.set();
                    if !set.methods.is_empty()
                        && let Some(arg) = self.bound.get(&slot).cloned()
                    {
                        for (&method, want) in &set.methods {
                            if let Expr::FuncType(sig) = want.x
                                && let Some((have, other)) =
                                    super::methods::implementation(&arg, method.name(), want)
                            {
                                self.signatures(want, sig, &have, other);
                            }
                        }
                        let mut check = constraint.clone();
                        check.args = self.bindings(scope);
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
                    if let Some(arg) = self.bound.get(&slot).cloned() {
                        if !self.unify(&term.ty.underlying(), &arg.underlying()) {
                            return Err(format!(
                                "{n} (type {}) does not satisfy {}",
                                arg.text(),
                                constraint.text()
                            ));
                        }
                    } else if !term.tilde {
                        self.bound.insert(slot, term.ty.clone());
                    }
                }
            }
            if self.bound.len() == count {
                break;
            }
        }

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
            || f.params.num_fields() + usize::from(l.receiver.is_some())
                != g.params.num_fields() + usize::from(r.receiver.is_some())
            || !l
                .params(f)
                .zip(r.params(g))
                .all(|(x, y)| self.unify(&x, &y))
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
        // A recursive binding can lead back to the same pair of expressions.
        // Leave the cycle check to resolve, which sees the complete solution.
        let pair = (
            (left.scope, std::ptr::from_ref(left.x)),
            (right.scope, std::ptr::from_ref(right.x)),
        );
        if !self.comparing.insert(pair) {
            return true;
        }
        let result = self.unify_inner(left, right);
        self.comparing.remove(&pair);
        result
    }

    fn unify_inner(&mut self, left: &Ty<'a>, right: &Ty<'a>) -> bool {
        if let Some(slot) = self.slot(left) {
            return self.bind(slot, right);
        }
        if let Some(slot) = self.slot(right) {
            return self.bind(slot, left);
        }
        if left.key() == right.key() && !left.uses_parameters() && !right.uses_parameters() {
            return true;
        }
        if left.underlying().interface() && right.signature.is_some() {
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
        let signature = |ty: &Ty<'a>| {
            ty.signature.or(match ty.x {
                Expr::FuncType(sig) => Some(sig.as_ref()),
                _ => None,
            })
        };
        match (signature(&l), signature(&r)) {
            (Some(f), Some(g)) => return self.signatures(&l, f, &r, g),
            (None, None) => {}
            _ => return false,
        }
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
                a.as_ref().map(|n| l.array_length(n)) == b.as_ref().map(|n| r.array_length(n))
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

fn function_result(i: usize) -> String {
    let suffix = match i {
        0 => "st",
        1 => "nd",
        2 => "rd",
        _ => "th",
    };
    format!("{}{suffix} function result", i + 1)
}
