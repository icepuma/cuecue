//! Types of expressions supplied to a generic call. A variable initialized
//! by a constant takes its default type, while a const preserves its kind.
use super::{Actual, BTreeSet, Expr, FuncType, Mode, Selection, Token, Ty, application, token};
use crate::{
    getgo::{
        Package,
        check::{
            Initializer,
            types::{function, import_base},
        },
    },
    go::ast::Ident,
};
use std::sync::LazyLock;

pub(super) fn rank(kind: &str) -> Option<usize> {
    ["int", "rune", "float", "complex"]
        .iter()
        .position(|&s| s == kind)
}

pub(super) use crate::getgo::check::basic_type as basic;

impl<'a> Ty<'a> {
    pub(super) fn multiple_values(&self, x: &Expr, values: &[Actual<'_>]) -> String {
        format!(
            "multiple-value {} (value of type {}) in single-value context",
            self.file.operand_text(x),
            Self::tuple_type(values)
        )
    }

    fn tuple_type(values: &[Actual<'_>]) -> String {
        let types = values
            .iter()
            .map(|v| match v.mode {
                Mode::NamedResult(name) => format!("{name} {}", v.ty.text()),
                _ => v.ty.text(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("({types})")
    }

    // go/types keeps the partially resolved type of an invalid operand for
    // the argument count diagnostic, even though it cannot be assigned.
    pub(super) fn invalid_argument_type(
        &self,
        values: Option<&[Actual<'_>]>,
        seen: &mut BTreeSet<*const Expr>,
        invalid: &dyn Fn(&Expr) -> bool,
    ) -> String {
        if let Expr::Call {
            fun,
            args,
            ellipsis,
            ..
        } = self.x
        {
            let builtin = self
                .pkg
                .builtin(fun)
                .filter(|_| self.binding(fun.unparen()).is_none());
            if let Some(name) = builtin.filter(|name| !matches!(*name, "new" | "make")) {
                if (*ellipsis != token::NO_POS && name != "append") || args.iter().any(invalid) {
                    return "unknown type".into();
                }
                return self
                    .builtin_operand_type(name, args, seen)
                    .unwrap_or_else(|| "unknown type".into());
            }
            if let Some(x) = args.first()
                && (self.at(fun).is_type_operand() || builtin.is_some())
                && let Some(arg) = self.at(x).single(seen)
            {
                return super::arity::summary(&[arg]);
            }
        }
        match values {
            Some([]) => {
                if let Expr::Call { fun, .. } = self.x
                    && let Some(arg) = self.at(fun).single(seen)
                {
                    return arg.ty.text();
                }
            }
            Some(one @ [_]) => return super::arity::summary(one),
            Some(tuple) => return Self::tuple_type(tuple),
            None if self.is_type_operand() => return self.text(),
            None => {
                if let Expr::Binary { x, .. } = self.x
                    && let Some(arg) = self.at(x).single(seen)
                {
                    return super::arity::summary(&[arg]);
                }
            }
        }
        "unknown type".to_owned()
    }

    fn element() -> Expr {
        Expr::Ident(Ident {
            name_pos: token::NO_POS,
            name: "E".into(),
        })
    }

    pub(super) fn variadic(self) -> Self {
        static VARIADIC: LazyLock<Expr> = LazyLock::new(|| Expr::Ellipsis {
            ellipsis: token::NO_POS,
            elt: Some(Box::new(Ty::element())),
        });
        self.wrap(&VARIADIC)
    }

    pub(super) fn empty_interface(&self) -> Self {
        static EMPTY: LazyLock<Expr> = LazyLock::new(|| Expr::InterfaceType {
            interface: token::NO_POS,
            methods: super::FieldList::default(),
            incomplete: false,
        });
        self.at(&EMPTY)
    }

    pub(super) fn pointer(self) -> Self {
        static POINTER: LazyLock<Expr> = LazyLock::new(|| Expr::Star {
            star: token::NO_POS,
            x: Box::new(Ty::element()),
        });
        self.wrap(&POINTER)
    }

    pub(super) fn slice(self) -> Self {
        static SLICE: LazyLock<Expr> = LazyLock::new(|| Expr::ArrayType {
            lbrack: token::NO_POS,
            len: None,
            elt: Box::new(Ty::element()),
        });
        self.wrap(&SLICE)
    }

    // Instantiate *E or []E with the operand or element type.
    fn wrap(self, template: &'static Expr) -> Self {
        let mut ty = self.rebind(self.pkg, self.file, template);
        std::rc::Rc::make_mut(&mut ty.args).insert("E", self);
        ty
    }

    fn symbol(&self, expr: &'a Expr) -> Option<(&'a Package, &'a str)> {
        if self.binding(import_base(expr)).is_some() {
            return None;
        }
        match expr {
            Expr::Ident(n) if self.bounds.contains_key(n.name.as_str()) => None,
            Expr::Ident(n) => Some((
                self.file.dot_package(self.e, &n.name).unwrap_or(self.pkg),
                &n.name,
            )),
            Expr::Selector { x, sel } => Some((
                self.e
                    .packages
                    .get(self.file.imports.get(self.file.text(x))?)?,
                &sel.name,
            )),
            _ => None,
        }
    }

    fn member(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Selector {x, ..} if self.binding(x).is_some() || !self.file.imports.contains_key(self.file.text(x)))
    }

    fn callable(self) -> Option<(Self, &'a FuncType)> {
        if let Some(sig) = self.signature {
            return Some((self, sig));
        }
        let owner = self.underlying();
        let Expr::FuncType(sig) = owner.x else {
            return None;
        };
        Some((owner, sig))
    }

    pub(super) fn function(
        &self,
        fun: &'a Expr,
        seen: &mut BTreeSet<*const Expr>,
    ) -> Option<(Self, &'a FuncType)> {
        let fun = fun.unparen();
        if let Expr::FuncLit { typ, .. } = fun {
            return Some((self.at(fun), typ));
        }
        let (base, _) = application(fun);
        if let Some((pkg, name)) = self.symbol(base) {
            if let Some((file, sig)) = function(pkg, name) {
                return Some((self.rebind(pkg, file, fun), sig));
            }
            pkg.value_decl(name)?;
        }
        // Variables, field selections, indices and calls can yield function
        // values. Resolve their type by the same rules as other operands.
        self.at(fun).single(seen)?.ty.callable()
    }

    pub(super) fn values(&self, seen: &mut BTreeSet<*const Expr>) -> Option<Vec<Actual<'a>>> {
        if !seen.insert(self.x) {
            return None;
        }
        let result = stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || self.resolve(seen));
        seen.remove(&std::ptr::from_ref(self.x));
        result
    }

    // A receive, map index or assertion supplies a second, untyped bool
    // only in two-result assignments. The bound variable gets type bool.
    pub(super) fn assignment_values(
        &self,
        x: &'a Expr,
        seen: &mut BTreeSet<*const Expr>,
        comma_ok: bool,
    ) -> Option<Vec<Actual<'a>>> {
        let mut vals = self.values(seen)?;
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
                ty: self.at(basic("bool").expect("predeclared bool type")),
                untyped: Some("bool"),
                mode: Mode::OkValue,
            });
        }
        Some(vals)
    }

    pub(in crate::getgo) fn untyped_kind(&self) -> Option<&'static str> {
        self.single(&mut BTreeSet::new())?.untyped
    }

    pub(super) fn single(&self, seen: &mut BTreeSet<*const Expr>) -> Option<Actual<'a>> {
        let mut values = self.values(seen)?;
        if values.len() == 1 {
            values.pop()
        } else {
            None
        }
    }

    fn resolve(&self, seen: &mut BTreeSet<*const Expr>) -> Option<Vec<Actual<'a>>> {
        let typed = |ty| Actual {
            x: self.x,
            ty,
            untyped: None,
            mode: Mode::Value,
        };
        let literal = |kind| {
            Some(Actual {
                x: self.x,
                ty: self.at(basic(match kind {
                    "float" => "float64",
                    "complex" => "complex128",
                    _ => kind,
                })?),
                untyped: Some(kind),
                mode: Mode::Value,
            })
        };
        if matches!(self.x, Expr::Index { .. } | Expr::IndexList { .. })
            && let Some((mut owner, sig)) = self.function(self.x, seen)
            && let Some(list) = &sig.type_params
        {
            let args = application(self.x).1;
            if args.len() > list.num_fields() {
                return None;
            }
            owner.signature = Some(sig);
            owner.args = super::explicit_arguments(self, list, args);
            return Some(vec![typed(owner)]);
        }
        if let Some(local) = self.binding(self.x) {
            let mut value = if let Some(t) = local.typ {
                typed(self.at(t))
            } else {
                match local.init.as_ref()? {
                    Initializer::Expression(expr) => {
                        let mut v = self.at(expr).single(seen)?;
                        v.instantiate_without_target(self.file).ok()?;
                        v
                    }
                    Initializer::Inferred(t) => {
                        let mut ty = t.as_ref().clone();
                        ty.bindings.clone_from(&self.bindings);
                        typed(ty)
                    }
                }
            };
            value.x = self.x;
            if let Some(constant) = &local.constant {
                value.untyped = constant.untyped;
            } else {
                value.mode = Mode::Variable;
                value.untyped = None;
            }
            return Some(vec![value]);
        }
        let mut arg = match self.x {
            Expr::BasicLit(lit) => literal(match lit.kind {
                Token::Int => "int",
                Token::Float => "float",
                Token::Imag => "complex",
                Token::Char => "rune",
                Token::String => "string",
                _ => return None,
            })?,
            Expr::Unary {
                x, op: Token::And, ..
            } => typed(self.at(x).single(seen)?.ty.pointer()),
            Expr::FuncLit { typ, .. } => typed(Self {
                signature: Some(typ),
                ..self.clone()
            }),
            Expr::Selector { x, sel } if self.member(self.x) => {
                let (base, type_expr) = self.at(x).receiver(seen)?;
                match base.select(&sel.name, &self.pkg.import_path)? {
                    Selection::Field(_, ty, addressable) if !type_expr => Actual {
                        mode: if addressable {
                            Mode::Variable
                        } else {
                            Mode::Value
                        },
                        ..typed(ty)
                    },
                    Selection::Method(method) => typed(Self {
                        signature: Some(method.sig),
                        receiver: type_expr
                            .then(|| std::rc::Rc::new((base.ty, method.receiver_name))),
                        ..method.owner
                    }),
                    Selection::Field(..) | Selection::Pointer | Selection::Ambiguous => {
                        return None;
                    }
                }
            }
            Expr::Ident(_) | Expr::Selector { .. } => {
                let (pkg, name) = self.symbol(self.x)?;
                if let Some(v) = pkg.value_decl(name) {
                    let mut value = if let Some(t) = v.typ {
                        typed(self.rebind(pkg, v.file, t))
                    } else {
                        let expr = v.initializer?;
                        let mut init = self.rebind(pkg, v.file, expr);
                        if v.token == Token::Const {
                            init.iota = v.index;
                        }
                        // Inherited constants share syntax, but their values
                        // and errors depend on the declaration's own iota.
                        if v.token == Token::Const && expr.pos() < v.name.pos() {
                            match self.e.is_constant(&init, Some(v.name.pos()), expr) {
                                Ok(true) => {}
                                Err(err) if err.unknown => {}
                                _ => return None,
                            }
                        } else if self.invalid.is_some_and(|set| {
                            set.contains(&std::ptr::from_ref(expr))
                                || set.contains(&std::ptr::from_ref(expr.unparen()))
                        }) {
                            return None;
                        }
                        // A failed assignment count leaves every inferred name
                        // without a type. Only a pair permits the comma-ok form.
                        let values = init.assignment_values(expr, seen, v.names.len() == 2)?;
                        if values.len() != v.names.len() {
                            return None;
                        }
                        values.into_iter().nth(v.result_index.unwrap_or(0))?
                    };
                    if v.token == Token::Var {
                        if value.untyped == Some("nil") {
                            return None;
                        }
                        value.instantiate_without_target(v.file).ok()?;
                        value.mode = Mode::Variable;
                        value.untyped = None;
                    }
                    value
                } else {
                    if let Some((decl, sig)) = self.function(self.x, seen) {
                        return Some(vec![typed(Self {
                            signature: Some(sig),
                            ..decl
                        })]);
                    }
                    literal(match name {
                        "true" | "false" => "bool",
                        "nil" => "nil",
                        "iota" => "int",
                        _ => return None,
                    })?
                }
            }
            Expr::CompositeLit {
                typ: Some(t), elts, ..
            } => {
                let mut ty = self.at(t);
                if let Expr::ArrayType { len: Some(n), .. } = ty.x
                    && matches!(n.as_ref(), Expr::Ellipsis { .. })
                {
                    ty.inferred_length = self.e.literal_length(self, elts);
                }
                typed(ty)
            }
            Expr::TypeAssert { typ: Some(t), .. } => Actual {
                mode: Mode::CommaOk,
                ..typed(self.at(t))
            },
            Expr::Call { fun, args, .. } => {
                let ty = self.at(fun);
                if ty.local_type().is_some() || ty.bound().is_some() {
                    return Some(vec![typed(ty)]);
                }
                if self.binding(import_base(fun)).is_none()
                    && let Some(name) = self.file.unsafe_member(fun)
                {
                    let ty = self.unsafe_result(name, args, seen)?;
                    return Some(vec![typed(ty)]);
                }
                if let Some((owner, sig)) = self.function(fun, seen) {
                    let decl = if let Some(decl) = self.declared_results(owner.clone(), sig) {
                        decl
                    } else {
                        self.infer(owner, sig, seen, &mut Vec::new(), |_| false)
                            .ok()??
                    };
                    let mut values = Vec::new();
                    for field in sig.results.iter().flat_map(|list| &list.list) {
                        let ty = decl.at(field.typ.as_ref()?);
                        if field.names.is_empty() {
                            values.push(typed(ty));
                        } else {
                            values.extend(field.names.iter().map(|name| Actual {
                                mode: Mode::NamedResult(&name.name),
                                ..typed(ty.clone())
                            }));
                        }
                    }
                    return Some(values);
                }
                match self.pkg.builtin(fun) {
                    Some("new") => {
                        let x = args.first()?;
                        let ty = if self.at(x).is_type_operand() {
                            self.at(x)
                        } else {
                            let mut value = self.at(x).single(seen)?;
                            value.instantiate_without_target(self.file).ok()?;
                            value.ty
                        };
                        typed(ty.pointer())
                    }
                    Some(name) if super::numeric_builtin(name) => {
                        let mut operands = Vec::new();
                        for x in args {
                            operands.extend(self.at(x).values(seen)?);
                        }
                        if operands.is_empty() {
                            return None;
                        }
                        let result = if matches!(name, "min" | "max") {
                            let index = self.extremum_type(name, &operands);
                            operands.swap_remove(index)
                        } else if let Some(typed_arg) =
                            operands.iter().find(|arg| arg.untyped.is_none())
                        {
                            typed(typed_arg.ty.component_type(name, self.x.pos())?)
                        } else {
                            literal(if name == "complex" {
                                "complex"
                            } else {
                                "float"
                            })?
                        };
                        // A variable shift can leave all arguments untyped.
                        // Go gives nonconstant numeric results their default type.
                        if result.untyped.is_some()
                            && matches!(self.e.is_constant(self, None, self.x), Ok(false))
                        {
                            typed(result.ty)
                        } else {
                            result
                        }
                    }
                    Some("recover") => typed(self.empty_interface()),
                    Some("make") => typed(self.at(args.first()?)),
                    Some("append") => {
                        typed(self.at(args.first()?).values(seen)?.into_iter().next()?.ty)
                    }
                    Some("len" | "cap" | "copy") => typed(self.at(basic("int")?)),
                    Some(_) => return None,
                    _ if ty.is_type_operand() => typed(ty),
                    _ => return None,
                }
            }
            Expr::Unary {
                x,
                op: Token::Add | Token::Sub | Token::Xor | Token::Tilde | Token::Not,
                ..
            } => self.at(x).single(seen)?,
            Expr::Star { x, .. } => Actual {
                mode: Mode::Variable,
                ..typed(self.at(x).single(seen)?.pointer_base(self).ok()?)
            },
            Expr::Unary {
                x,
                op: Token::Arrow,
                ..
            } => Actual {
                mode: Mode::CommaOk,
                ..typed(
                    self.at(x)
                        .single(seen)?
                        .channel_element(self, crate::go::ast::RECV)
                        .ok()?,
                )
            },
            Expr::Index { x, .. } | Expr::IndexList { x, .. } | Expr::Slice { x, .. } => {
                let base = self.at(x).single(seen)?;
                self.subscript_type(&base).ok()?.0
            }
            Expr::Binary { x, y, op, .. } => {
                if matches!(
                    op,
                    Token::Eql | Token::Neq | Token::Lss | Token::Leq | Token::Geq | Token::Gtr
                ) {
                    literal("bool")?
                } else {
                    let a = self.at(x).single(seen)?;
                    let b = self.at(y).single(seen)?;
                    // A constant shift of an integral untyped float or complex
                    // number produces an untyped integer (go/types.shift).
                    if matches!(op, Token::Shl | Token::Shr)
                        && matches!(a.untyped, Some("float" | "complex"))
                        && !matches!(self.e.is_constant(self, None, self.x), Ok(false))
                    {
                        literal("int")?
                    } else if matches!(op, Token::Shl | Token::Shr)
                        || a.untyped.is_none()
                        || b.untyped.is_some()
                            && a.untyped.and_then(rank) >= b.untyped.and_then(rank)
                    {
                        a
                    } else {
                        b
                    }
                }
            }
            _ => return None,
        };
        if matches!(
            self.x,
            Expr::Unary {
                op: Token::Add | Token::Sub | Token::Xor | Token::Tilde | Token::Not,
                ..
            } | Expr::Binary { .. }
                | Expr::Call { .. }
        ) {
            arg.mode = Mode::Value;
        }
        arg.x = self.x;
        Some(vec![arg])
    }
}
