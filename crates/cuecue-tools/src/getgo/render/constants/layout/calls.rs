//! Infer the types of call results without evaluating function bodies.
use super::{
    Argument, Decl, Expr, FieldList, Kind, Measure, Names, Operand, Scope, Shape, Token, basic,
    embedded_name,
};
use crate::{
    getgo::Package,
    go::{ast::FuncType, token::NO_POS},
};
use std::{collections::BTreeMap, rc::Rc};

struct Inference<'a> {
    parameters: &'a FieldList,
    bound: BTreeMap<&'a str, Argument<'a>>,
    defaults: BTreeMap<&'a str, (u8, Argument<'a>)>,
    caller: Rc<Names<'a>>,
}

pub(super) struct Named<'a> {
    pub(super) pkg: &'a Package,
    pub(super) name: &'a str,
    pub(super) arguments: Vec<Argument<'a>>,
}

#[derive(Clone)]
pub(super) struct Function<'a> {
    pub(super) decl: Operand<'a>,
    pub(super) typ: &'a FuncType,
}

use crate::getgo::check::components;

pub(super) fn indices(x: &Expr) -> &[Expr] {
    crate::getgo::check::application(x.unparen()).1
}

impl<'a> Operand<'a> {
    pub(super) fn bindings(
        &self,
        list: &'a FieldList,
        caller: &Rc<Names<'a>>,
    ) -> BTreeMap<&'a str, Argument<'a>> {
        list.list
            .iter()
            .flat_map(|f| &f.names)
            .zip(indices(self.expr))
            .map(|(n, arg)| {
                (
                    n.name.as_str(),
                    Argument {
                        inferred: None,
                        operand: self.typ(arg),
                        caller: caller.clone(),
                    },
                )
            })
            .collect()
    }
}

impl<'a> Function<'a> {
    pub(super) fn explicit(&mut self, caller: &Operand<'a>, seen: &Names<'a>) -> Option<()> {
        let args = indices(caller.expr);
        if args.is_empty() {
            return Some(());
        }
        let list = self.typ.type_params.as_ref()?;
        if args.len() > list.num_fields() {
            return None;
        }
        self.decl.params = Rc::new(caller.bindings(list, &Rc::new(seen.clone())));
        Some(())
    }
}

impl<'a> Measure<'_, 'a> {
    /// Go expands multiple results only when the call is the sole argument.
    fn argument_tuple(&mut self, o: &Operand<'a>, args: &'a [Expr]) -> Option<Vec<Operand<'a>>> {
        let [arg] = args else { return None };
        self.tuple(&o.at(arg))
    }

    pub(super) fn first_argument(
        &mut self,
        o: &Operand<'a>,
        args: &'a [Expr],
    ) -> Option<Shape<'a>> {
        if let Some(tuple) = self.argument_tuple(o, args) {
            return self.shape(tuple.first()?);
        }
        self.shape(&o.at(args.first()?))
    }

    pub(super) fn common(&mut self, o: &Operand<'a>, args: &'a [Expr]) -> Option<Shape<'a>> {
        // A tuple has no untyped operands. The builtin requires matching types.
        let mut result = self.first_argument(o, args)?;
        for next in &args[1..] {
            let value = self.shape(&o.at(next))?;
            if value.rank() > result.rank() {
                result = value;
            }
        }
        Some(result)
    }

    pub(super) fn is_conversion(&self, o: &Operand<'a>, fun: &'a Expr) -> bool {
        let base = crate::getgo::check::application(fun.unparen()).0.unparen();
        if let Some(local) = self.writer.binding(base) {
            return local.type_spec.is_some();
        }
        matches!(fun.unparen(), Expr::FuncType(_))
            || o.scope
                .named(self.writer.e, fun)
                .is_some_and(|(pkg, name)| pkg.type_spec(name).is_some())
    }

    pub(super) fn callee(&mut self, o: &Operand<'a>, fun: &'a Expr) -> Option<Shape<'a>> {
        // In f[i](x), an index selects a value unless it instantiates a
        // parameterized type or function. Indexing a function value below
        // handles explicit type arguments.
        if matches!(fun.unparen(), Expr::Index { .. }) && !self.is_conversion(o, fun) {
            return self.shape(&Operand {
                is_type: false,
                ..o.at(fun)
            });
        }
        self.shape(&o.typ(fun))
    }

    pub(super) fn tuple(&mut self, o: &Operand<'a>) -> Option<Vec<Operand<'a>>> {
        let Expr::Call { fun, .. } = o.expr.unparen() else {
            return None;
        };
        let Kind::Function(f) = self.callee(o, fun)?.kind else {
            return None;
        };
        if f.typ.results.as_ref()?.num_fields() < 2 || self.is_conversion(o, fun) {
            return None;
        }
        self.results(o, f)
    }

    pub(super) fn results(
        &mut self,
        o: &Operand<'a>,
        mut f: Function<'a>,
    ) -> Option<Vec<Operand<'a>>> {
        let Expr::Call { args, ellipsis, .. } = o.expr.unparen() else {
            return None;
        };
        if let Some(parameters) = &f.typ.type_params
            && f.decl.params.len() < parameters.num_fields()
        {
            let mut inference = Inference {
                parameters,
                bound: (*f.decl.params).clone(),
                defaults: BTreeMap::new(),
                caller: Rc::new(self.seen.clone()),
            };
            let actual = self
                .argument_tuple(o, args)
                .unwrap_or_else(|| args.iter().map(|arg| o.at(arg)).collect());
            let mut formals = components(&f.typ.params);
            let mut variadic = None;
            for arg in actual {
                let formal = if let Some(t) = variadic {
                    t
                } else {
                    formals.next()?
                };
                if let Expr::Ellipsis { elt: Some(t), .. } = formal {
                    if *ellipsis == NO_POS {
                        variadic = Some(t.as_ref());
                        inference.unify(self, &f.decl.typ(t), &arg);
                    } else if let Kind::Slice(elem) = self.shape(&arg)?.kind {
                        inference.unify(self, &f.decl.typ(t), &elem);
                    }
                } else {
                    inference.unify(self, &f.decl.typ(formal), &arg);
                }
            }
            inference.constraints(self, &f.decl);
            for (name, (_, arg)) in inference.defaults {
                inference.bound.entry(name).or_insert(arg);
            }
            f.decl.params = Rc::new(inference.bound);
        }
        Some(
            components(f.typ.results.as_ref()?)
                .map(|t| f.decl.typ(t))
                .collect(),
        )
    }
}

impl<'a> Named<'a> {
    pub(super) fn method(&self, owner: &Operand<'a>, method: &str) -> Option<Function<'a>> {
        for file in &self.pkg.files {
            for d in &file.ast.decls {
                let Decl::Func {
                    recv: Some(r),
                    name,
                    typ,
                    ..
                } = d
                else {
                    continue;
                };
                if name.name != method {
                    continue;
                }
                let recv = r.list.first()?.typ.as_ref()?.unparen();
                if embedded_name(recv) != Some(self.name) {
                    continue;
                }
                let (base, _) = super::super::super::deref(recv);
                let mut params = BTreeMap::new();
                for (n, arg) in indices(base).iter().zip(&self.arguments) {
                    params.insert(basic(n)?, arg.clone());
                }
                let decl = Operand {
                    scope: Scope {
                        pkg: self.pkg,
                        file,
                    },
                    bounds: Rc::default(),
                    params: Rc::new(params),
                    ..owner.clone()
                };
                return Some(Function { decl, typ });
            }
        }
        None
    }
}

impl<'a> Inference<'a> {
    // go/types uses typed operands first. Untyped numbers only supply a
    // default when neither a typed argument nor a constraint determines T.
    fn unify(&mut self, m: &mut Measure<'_, 'a>, formal: &Operand<'a>, actual: &Operand<'a>) {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            self.match_type(m, formal, actual);
        });
    }

    fn match_type(&mut self, m: &mut Measure<'_, 'a>, formal: &Operand<'a>, actual: &Operand<'a>) {
        let expr = formal.expr.unparen();
        if let Some(name) = basic(expr) {
            if let Some(param) = formal.params.get(name) {
                self.unify(m, &param.operand, actual);
                return;
            }
            if self.bound.contains_key(name)
                || !self
                    .parameters
                    .list
                    .iter()
                    .flat_map(|f| &f.names)
                    .any(|n| n.name == name)
            {
                return;
            }
            let Some(shape) = m.shape(actual) else { return };
            let untyped = matches!(shape.kind, Kind::Untyped(_));
            let rank = shape.rank();
            let arg = Argument {
                inferred: Some(Rc::new(shape.defaulted())),
                operand: actual.clone(),
                caller: self.caller.clone(),
            };
            if untyped {
                if self.defaults.get(name).is_none_or(|(old, _)| *old < rank) {
                    self.defaults.insert(name, (rank, arg));
                }
            } else {
                self.bound.insert(name, arg);
            }
            return;
        }
        let Some(shape) = m.shape(actual) else { return };
        if let Some(named) = &shape.named {
            for (param, arg) in indices(expr).iter().zip(&named.arguments) {
                self.unify(m, &formal.typ(param), &arg.operand);
            }
        }
        match (expr, shape.kind) {
            (Expr::Star { x, .. }, Kind::Pointer(t))
            | (Expr::ArrayType { elt: x, .. }, Kind::Slice(t) | Kind::Array(t, _))
            | (Expr::ChanType { value: x, .. }, Kind::Channel(t)) => {
                self.unify(m, &formal.typ(x), &t);
            }
            (Expr::MapType { key, value, .. }, Kind::Map(k, v)) => {
                self.unify(m, &formal.typ(key), &k);
                self.unify(m, &formal.typ(value), &v);
            }
            (Expr::StructType { fields, .. }, Kind::Struct(members, _)) => {
                for (param, field) in components(fields).zip(members.iter()) {
                    self.unify(m, &formal.typ(param), &field.operand);
                }
            }
            (Expr::FuncType(typ), Kind::Function(f)) => {
                for (a, b) in std::iter::once((&typ.params, &f.typ.params))
                    .chain(typ.results.iter().zip(&f.typ.results))
                {
                    for (t, u) in components(a).zip(components(b)) {
                        self.unify(m, &formal.typ(t), &f.decl.typ(u));
                    }
                }
            }
            _ => {}
        }
    }

    // Follow embedded interfaces in their own declaration scopes. A
    // single type term may refer to a type parameter of the interface.
    fn core(&self, m: &Measure<'_, 'a>, mut t: Operand<'a>) -> Option<(Operand<'a>, bool)> {
        let mut seen = std::collections::BTreeSet::new();
        loop {
            match t.expr.unparen() {
                Expr::Unary {
                    op: Token::Tilde,
                    x,
                    ..
                } => return Some((t.typ(x), false)),
                Expr::Binary { .. } => return None,
                Expr::InterfaceType { methods, .. } => {
                    let mut terms = methods
                        .list
                        .iter()
                        .filter(|f| f.names.is_empty())
                        .filter_map(|f| f.typ.as_ref());
                    let term = terms.next()?;
                    if terms.next().is_some() {
                        return None;
                    }
                    t = t.typ(term);
                }
                x if matches!(basic(x), Some("any" | "comparable")) => return None,
                x => {
                    let Some((pkg, name)) = t.scope.named(m.writer.e, x) else {
                        return Some((t, true));
                    };
                    let (
                        file,
                        super::Spec::Type {
                            typ, type_params, ..
                        },
                    ) = pkg.type_spec(name)?
                    else {
                        return None;
                    };
                    if !matches!(typ.unparen(), Expr::InterfaceType { .. }) {
                        return Some((t, true));
                    }
                    if !seen.insert((&pkg.import_path, name)) {
                        return None;
                    }
                    let params = type_params
                        .as_ref()
                        .map_or_else(BTreeMap::new, |list| t.bindings(list, &self.caller));
                    t = Operand {
                        scope: Scope { pkg, file },
                        expr: typ,
                        is_type: true,
                        bounds: Rc::default(),
                        params: Rc::new(params),
                    };
                }
            }
        }
    }

    fn constraints(&mut self, m: &mut Measure<'_, 'a>, decl: &Operand<'a>) {
        loop {
            let before = self.bound.len();
            for field in &self.parameters.list {
                let Some(t) = field.typ.as_ref() else {
                    continue;
                };
                let Some((core, exact)) = self.core(m, decl.typ(t)) else {
                    continue;
                };
                for n in &field.names {
                    if let Some(arg) = self.bound.get(n.name.as_str()).cloned() {
                        self.unify(m, &core, &arg.operand);
                    } else if exact && m.shape(&core).is_some() {
                        self.bound.insert(
                            &n.name,
                            Argument {
                                inferred: None,
                                operand: core.clone(),
                                caller: self.caller.clone(),
                            },
                        );
                    }
                }
            }
            if self.bound.len() == before {
                break;
            }
        }
    }
}
