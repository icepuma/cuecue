//! Go's unsafe builtins inspect the operand type without executing its initializer.
mod calls;
use super::{BTreeSet, Decl, Expr, Scope, Spec, Token, Writer, basic};
use crate::getgo::{
    FieldList,
    check::{Initializer, Ty},
    target::Layout,
};
use calls::{Function, Named};
use std::collections::BTreeMap;
use std::rc::Rc;

// Keep the declaration scope with each type argument. A pointer or slice
// may refer to its enclosing type, so follow its element only on demand.
type Names<'a> = BTreeSet<(&'a str, &'a str)>;

#[derive(Clone)]
struct Argument<'a> {
    // Reuse a checked operand when substituting a result type. Re-evaluating
    // both the argument and result at every nested call is exponential.
    inferred: Option<Rc<Shape<'a>>>,
    operand: Operand<'a>,
    caller: Rc<Names<'a>>,
}

#[derive(Clone)]
struct Operand<'a> {
    scope: Scope<'a>,
    expr: &'a Expr,
    // Uninstantiated type parameters shadow package and predeclared names.
    // Instantiation arguments below retain the bounds of their own caller.
    bounds: Rc<BTreeMap<&'a str, &'a Expr>>,
    params: Rc<BTreeMap<&'a str, Argument<'a>>>,
    is_type: bool,
}

impl<'a> Operand<'a> {
    // A type argument can come from a different package than the generic
    // declaration. Keep the scope of each argument when computing layout.
    fn inferred(ty: &Ty<'a>, caller: &Rc<Names<'a>>) -> Self {
        let mut bounds = ty.parameters();
        let params = ty
            .args
            .iter()
            .map(|(&name, arg)| {
                bounds.remove(name);
                (
                    name,
                    Argument {
                        inferred: None,
                        operand: Self::inferred(arg, caller),
                        caller: caller.clone(),
                    },
                )
            })
            .collect();
        Self {
            scope: Scope {
                pkg: ty.pkg,
                file: ty.file,
            },
            expr: ty.x,
            is_type: true,
            bounds: Rc::new(bounds),
            params: Rc::new(params),
        }
    }

    fn at(&self, expr: &'a Expr) -> Self {
        Self {
            expr,
            ..self.clone()
        }
    }

    fn type_bindings(
        &self,
        params: Option<&'a FieldList>,
        seen: &Names<'a>,
    ) -> Option<BTreeMap<&'a str, Argument<'a>>> {
        let args = calls::indices(self.expr);
        if params.map_or(0, FieldList::num_fields) != args.len() {
            return None;
        }
        Some(params.map_or_else(BTreeMap::new, |list| {
            self.bindings(list, &Rc::new(seen.clone()))
        }))
    }

    fn typ(&self, expr: &'a Expr) -> Self {
        Self {
            is_type: true,
            ..self.at(expr)
        }
    }
}

#[derive(Clone)]
enum Kind<'a> {
    Basic(&'a str),
    Untyped(Token),
    Pointer(Operand<'a>),
    Slice(Operand<'a>),
    Map(Operand<'a>, Operand<'a>),
    Channel(Operand<'a>),
    Array(Operand<'a>, u64),
    Function(Function<'a>),
    Struct(Rc<[Field<'a>]>, Operand<'a>),
    Other,
}

#[derive(Clone)]
struct Shape<'a> {
    named: Option<Rc<Named<'a>>>,
    // An array can have a constant length even when its element has
    // variable size. Only operations on its memory layout need both.
    layout: Option<Layout>,
    kind: Kind<'a>,
}

#[derive(Clone)]
struct Field<'a> {
    name: &'a str,
    embedded: bool,
    offset: Option<u64>,
    operand: Operand<'a>,
}

fn embedded_name(x: &Expr) -> Option<&str> {
    Some(&crate::getgo::check::embedded(x)?.name)
}

// A variable is enough to make min or complex nonconstant. Array
// lengths, however, only depend on calls and channel receives.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Mode {
    Constant,
    Value,
    CallOrReceive,
}

fn declaration_mode(pkg: &crate::getgo::Package, name: &str) -> Mode {
    if pkg
        .value_decl(name)
        .is_some_and(|v| v.token == Token::Const)
    {
        Mode::Constant
    } else {
        Mode::Value
    }
}

enum Selection<'a> {
    Field(Option<u64>, Operand<'a>),
    Method(Function<'a>),
}

struct Measure<'w, 'a> {
    writer: &'w mut Writer<'a>,
    need_layout: bool,
    iota: usize,
    seen: &'w mut Names<'a>,
    layouts: BTreeMap<(&'a str, &'a str), Shape<'a>>,
}

impl<'a> Writer<'a> {
    pub(super) fn measure(
        &mut self,
        s: Scope<'a>,
        x: &'a Expr,
        op: &str,
        iota: usize,
        seen: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> Option<u64> {
        let o = Operand {
            scope: s,
            expr: x,
            bounds: Rc::new(self.params.clone()),
            params: Rc::default(),
            is_type: false,
        };
        let mut m = Measure {
            writer: self,
            need_layout: !matches!(op, "len" | "cap"),
            iota,
            seen,
            layouts: BTreeMap::new(),
        };
        let (operand, value) = match op {
            "len" | "cap" => {
                let Expr::Call { args, .. } = x else {
                    return None;
                };
                return m.length(&o.at(args.first()?), x, op);
            }
            "Sizeof" => (x, m.shape(&o)?.layout?.size),
            "Alignof" => return Some(m.shape(&o)?.layout?.align),
            "Offsetof" => {
                let Expr::Selector { x, sel } = x.unparen() else {
                    return None;
                };
                let Selection::Field(offset, _) = m.select(&o.at(x), &sel.name, true)? else {
                    return None;
                };
                (x.as_ref(), offset)
            }
            _ => return None,
        };
        if value.is_none() {
            let pos = self.constant_position(s, operand.pos());
            let mut ty = self.checked_type(s, operand);
            ty.iota = iota;
            let desc = ty.layout_operand(operand);
            self.render_error = Some(format!("{pos}: {desc} is too large"));
        }
        value
    }
}

impl<'a> Measure<'_, 'a> {
    fn shape(&mut self, o: &Operand<'a>) -> Option<Shape<'a>> {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || self.operand(o))
    }

    fn scalar(&self, name: &'a str) -> Option<Shape<'a>> {
        Some(Shape {
            named: None,
            layout: Some(self.writer.e.target.basic(name)?),
            kind: Kind::Basic(name),
        })
    }

    fn untyped(&self, token: Token) -> Option<Shape<'a>> {
        let mut value = self.scalar(default_type(token)?)?;
        value.kind = Kind::Untyped(token);
        Some(value)
    }

    fn slice(&self, elem: Operand<'a>) -> Shape<'a> {
        Shape {
            named: None,
            layout: Some(self.writer.e.target.word().array(3)),
            kind: Kind::Slice(elem),
        }
    }

    fn checked_element(&self, o: &Operand<'a>) -> Option<Operand<'a>> {
        let mut site = crate::getgo::check::Ty::for_render(
            self.writer.e,
            o.scope.pkg,
            o.scope.file,
            o.expr,
            &o.bounds,
        );
        site.bindings.clone_from(&self.writer.bindings);
        let ty = site.layout_element()?;
        Some(Operand {
            scope: Scope {
                pkg: ty.pkg,
                file: ty.file,
            },
            bounds: Rc::new(ty.parameters()),
            ..o.typ(ty.x)
        })
    }

    fn initializer(&mut self, o: &Operand<'a>, result_index: Option<usize>) -> Option<Shape<'a>> {
        let Some(i) = result_index else {
            return self.shape(o);
        };
        match o.expr.unparen() {
            Expr::Call { .. } => {
                let values = self.tuple(o)?;
                self.shape(values.get(i)?)
            }
            // The optional second result of a map lookup, assertion or receive is a bool.
            Expr::Index { .. }
            | Expr::TypeAssert { .. }
            | Expr::Unary {
                op: Token::Arrow, ..
            } => match i {
                0 => self.shape(o),
                1 => self.scalar("bool"),
                _ => None,
            },
            _ => None,
        }
    }

    fn operand(&mut self, o: &Operand<'a>) -> Option<Shape<'a>> {
        let s = o.scope;
        let base = crate::getgo::check::application(o.expr.unparen())
            .0
            .unparen();
        if let Some(local) = self.writer.binding(base)
            && let Some(Spec::Type { type_params, .. }) = local.type_spec
        {
            // Resolve arguments at the use site, then enter the declaration
            // with only its own parameters, just as for package types.
            return self.shape(&Operand {
                bounds: Rc::default(),
                params: Rc::new(o.type_bindings(type_params.as_ref(), self.seen)?),
                ..o.typ(local.typ?)
            });
        }
        if let Some(local) = self.writer.binding(o.expr) {
            if let Some(t) = local.typ {
                return self.shape(&o.typ(t));
            }
            return match local.init.as_ref()? {
                // A callee can be a type or a function. Its initializer
                // is a value, so an index on a map must select its element.
                Initializer::Expression(expr) => self.shape(&Operand {
                    is_type: false,
                    ..o.at(expr)
                }),
                Initializer::Inferred(ty) => {
                    let input = Operand::inferred(ty, &Rc::new(self.seen.clone()));
                    self.shape(&input)
                }
            };
        }
        let word = self.writer.e.target.word();
        let kind = match o.expr {
            Expr::CompositeLit { typ: Some(t), .. }
                if !matches!(t.as_ref(), Expr::ArrayType { .. }) =>
            {
                return self.shape(&o.typ(t));
            }
            Expr::CompositeLit { typ: Some(_), .. } | Expr::ArrayType { .. } => {
                return self.array(o);
            }
            Expr::StructType { fields, .. } => return self.structure(o, fields),
            Expr::FuncType(typ) | Expr::FuncLit { typ, .. } => Kind::Function(Function {
                decl: o.clone(),
                typ,
            }),
            Expr::MapType { key, value, .. } => Kind::Map(o.typ(key), o.typ(value)),
            Expr::ChanType { value, .. } => Kind::Channel(o.typ(value)),
            Expr::TypeAssert { typ: Some(t), .. } => return self.shape(&o.typ(t)),
            Expr::InterfaceType { .. } => return self.scalar("any"),
            Expr::Star { x, .. } if o.is_type => Kind::Pointer(o.typ(x)),
            Expr::Unary {
                x, op: Token::And, ..
            } => Kind::Pointer(o.at(x)),
            Expr::Star { x, .. }
            | Expr::Unary {
                x,
                op: Token::Arrow,
                ..
            } => {
                let elem = match self.shape(&o.at(x)).map(|s| s.kind) {
                    Some(Kind::Pointer(t) | Kind::Channel(t)) => t,
                    None if !o.bounds.is_empty() => self.checked_element(o)?,
                    _ => return None,
                };
                return self.shape(&elem);
            }
            Expr::Index { x, .. } | Expr::Slice { x, .. } if !o.is_type => {
                let slice = matches!(o.expr, Expr::Slice { .. });
                let Some(mut base) = self.shape(&o.at(x)) else {
                    if o.bounds.is_empty() {
                        return None;
                    }
                    // A parameter has variable size. An indexed element
                    // or a slice of a constrained array can have fixed size.
                    let elem = self.checked_element(o)?;
                    return if slice {
                        Some(self.slice(elem))
                    } else {
                        self.shape(&elem)
                    };
                };
                if let Kind::Pointer(t) = base.kind {
                    base = self.shape(&t)?;
                }
                match base.kind {
                    Kind::Slice(t) | Kind::Array(t, _) if slice => {
                        return Some(self.slice(t));
                    }
                    Kind::Slice(t) | Kind::Array(t, _) | Kind::Map(_, t) => return self.shape(&t),
                    Kind::Function(mut f) => {
                        f.explicit(o, self.seen)?;
                        base.kind = Kind::Function(f);
                        return Some(base);
                    }
                    Kind::Basic("string") | Kind::Untyped(Token::String) => {
                        return self.scalar(if slice { "string" } else { "byte" });
                    }
                    _ => return None,
                }
            }
            Expr::Paren { x, .. } | Expr::Unary { x, .. } => return self.shape(&o.at(x)),
            Expr::BasicLit(lit) => return self.untyped(lit.kind),
            Expr::Call { fun, args, .. } => match self.writer.constant_builtin(s, fun) {
                Some("Sizeof" | "Alignof" | "Offsetof") => return self.scalar("uintptr"),
                Some("Add") => return self.scalar("unsafe.Pointer"),
                Some("String") => return self.scalar("string"),
                Some("StringData") => {
                    Kind::Pointer(o.typ(crate::getgo::check::basic_type("byte")?))
                }
                // The result of unsafe.Slice or unsafe.SliceData has a
                // fixed layout even if its argument is a type parameter.
                Some(name @ ("Slice" | "SliceData")) if !o.bounds.is_empty() => {
                    let elem = self.checked_element(o)?;
                    if name == "Slice" {
                        return Some(self.slice(elem));
                    }
                    Kind::Pointer(elem)
                }
                Some("SliceData") => {
                    let Kind::Slice(elem) = self.shape(&o.at(args.first()?))?.kind else {
                        return None;
                    };
                    Kind::Pointer(elem)
                }
                Some("Slice") => {
                    let ptr = self.first_argument(o, args)?;
                    let Kind::Pointer(elem) = ptr.kind else {
                        return None;
                    };
                    return Some(self.slice(elem));
                }
                Some("min" | "max") => return self.common(o, args),
                Some("append") => return self.first_argument(o, args),
                Some("recover") => return self.scalar("any"),
                Some("new") => {
                    let arg = args.first()?;
                    Kind::Pointer(Operand {
                        is_type: self.writer.checked_type(s, arg).is_type_operand(),
                        ..o.at(arg)
                    })
                }
                Some("complex") => {
                    return match self.common(o, args)?.kind {
                        Kind::Untyped(_) => self.untyped(Token::Imag),
                        Kind::Basic("float32") => self.scalar("complex64"),
                        _ => self.scalar("complex128"),
                    };
                }
                Some("real" | "imag") => {
                    return match self.shape(&o.at(args.first()?))?.kind {
                        Kind::Untyped(_) => self.untyped(Token::Float),
                        Kind::Basic("complex64") => self.scalar("float32"),
                        _ => self.scalar("float64"),
                    };
                }
                Some("make") => return self.shape(&o.typ(args.first()?)),
                Some("len" | "cap" | "copy") => return self.scalar("int"),
                _ => {
                    let f = self.callee(o, fun)?;
                    if let Kind::Function(func) = &f.kind
                        && !self.is_conversion(o, fun)
                    {
                        let mut results = self.results(o, func.clone())?;
                        if results.len() != 1 {
                            return None;
                        }
                        return self.shape(&results.pop()?);
                    }
                    return Some(f);
                }
            },
            // The element of unsafe.StringData is the predeclared byte,
            // even in a package that declares its own type named byte.
            Expr::Ident(n) if n.name_pos == crate::go::token::NO_POS => {
                return self.scalar(&n.name);
            }
            Expr::Ident(n) if o.bounds.contains_key(n.name.as_str()) => return None,
            Expr::Ident(n) if o.params.contains_key(n.name.as_str()) => {
                // Resolve T in the caller's scope, before entering this
                // declaration. Box[Box[int]] is not a recursive definition.
                let arg = o.params.get(n.name.as_str())?;
                if let Some(shape) = &arg.inferred {
                    return Some((**shape).clone());
                }
                let saved = std::mem::replace(self.seen, (*arg.caller).clone());
                let result = self.shape(&arg.operand);
                *self.seen = saved;
                return result;
            }
            Expr::Ident(_)
            | Expr::Selector { .. }
            | Expr::Index { .. }
            | Expr::IndexList { .. } => {
                if s.file.unsafe_member(o.expr) == Some("Pointer") {
                    return self.scalar("unsafe.Pointer");
                }
                if let Some((pkg, name)) = s.named(self.writer.e, o.expr) {
                    return self.named(o, pkg, name);
                }
                match o.expr {
                    Expr::Selector { x, sel } => match self.select(&o.at(x), &sel.name, false) {
                        Some(Selection::Method(method)) => Kind::Function(method),
                        Some(Selection::Field(_, member)) => return self.shape(&member),
                        None => {
                            // Interface layout erases the method set. Recover the
                            // selected signature and its type arguments from the checker.
                            let ty = self.writer.checked_type(s, o.expr).layout_element()?;
                            Kind::Function(Function {
                                typ: ty.signature?,
                                decl: Operand::inferred(&ty, &Rc::new(self.seen.clone())),
                            })
                        }
                    },
                    Expr::Ident(n) if n.name == "iota" => return self.untyped(Token::Int),
                    Expr::Ident(n) if matches!(n.name.as_str(), "true" | "false") => {
                        return self.scalar("bool");
                    }
                    Expr::Ident(n) => return self.scalar(&n.name),
                    _ => return None,
                }
            }
            Expr::Binary { x, op, y, .. } => return self.binary(o, x, *op, y),
            _ => return None,
        };
        Some(Shape {
            named: None,
            layout: Some(word),
            kind,
        })
    }

    fn binary(
        &mut self,
        o: &Operand<'a>,
        x: &'a Expr,
        op: Token,
        y: &'a Expr,
    ) -> Option<Shape<'a>> {
        if matches!(
            op,
            Token::Eql | Token::Neq | Token::Lss | Token::Leq | Token::Geq | Token::Gtr
        ) {
            return self.scalar("bool");
        }
        let left = self.shape(&o.at(x))?;
        if matches!(op, Token::Shl | Token::Shr) {
            // Go converts an integral untyped float or complex constant
            // to an untyped int before shifting. A rune stays a rune.
            if matches!(left.kind, Kind::Untyped(Token::Float | Token::Imag)) {
                return self.untyped(Token::Int);
            }
            return Some(left);
        }
        let right = self.shape(&o.at(y))?;
        // Untyped numbers take the type of the other operand, or the
        // widest untyped numeric kind if both operands are untyped.
        Some(if left.rank() < right.rank() {
            right
        } else {
            left
        })
    }

    fn length(&mut self, o: &Operand<'a>, call: &Expr, op: &str) -> Option<u64> {
        let s = o.scope;
        let x = o.expr;
        let mut shape = self.shape(o)?;
        if let Kind::Pointer(t) = shape.kind {
            shape = self.shape(&t)?;
        }
        match shape.kind {
            Kind::Array(_, count) if self.mode(o) != Mode::CallOrReceive => return Some(count),
            Kind::Basic("string") | Kind::Untyped(Token::String) => {
                let value = self.writer.evaluate(s, x, self.iota, self.seen);
                if op == "cap" {
                    let arg = s.file.operand_text(x);
                    let desc = match value {
                        Some((super::Constant::Str(b), typ)) => {
                            let text = crate::go::strconv::quote(std::str::from_utf8(&b).ok()?);
                            super::constant_description(self.writer.e, typ, "string", &text, &arg)
                        }
                        _ => "variable of type string".into(),
                    };
                    let pos = self.writer.constant_position(s, x.pos());
                    self.writer.render_error = Some(format!(
                        "{pos}: invalid argument: {arg} ({desc}) for built-in cap"
                    ));
                    return None;
                }
                if let Some(length) = self.writer.string_length(value) {
                    return Some(length);
                }
            }
            _ => {}
        }
        if !self.writer.require_constant {
            return None;
        }
        let pos = self.writer.constant_position(s, call.pos());
        self.writer.render_error = Some(format!(
            "{pos}: {op}({}) (value of type int) is not constant",
            s.file.operand_text(x)
        ));
        None
    }

    // go/types checks only the expression passed to len or cap. A variable's
    // initializer and a function literal's body are outside that expression.
    fn mode(&mut self, o: &Operand<'a>) -> Mode {
        use Mode::{CallOrReceive, Constant, Value};
        let s = o.scope;
        if let Some(local) = self.writer.binding(o.expr) {
            return if local.constant.is_some() {
                Constant
            } else {
                Value
            };
        }
        let mut mode = |x: &'a Expr| self.mode(&o.at(x));
        match o.expr {
            Expr::BasicLit(_) => Constant,
            Expr::Ident(n)
                if matches!(n.name.as_str(), "true" | "false" | "iota")
                    && !s.pkg.declares(&n.name) =>
            {
                Constant
            }
            Expr::Ident(_) => s
                .named(self.writer.e, o.expr)
                .map_or(Value, |(pkg, name)| declaration_mode(pkg, name)),
            Expr::Selector { x, .. } => {
                if let Some((pkg, name)) = s.named(self.writer.e, o.expr) {
                    return declaration_mode(pkg, name);
                }
                Value.max(self.mode(&o.at(x)))
            }
            Expr::Unary {
                op: Token::Arrow, ..
            } => CallOrReceive,
            Expr::Paren { x, .. } | Expr::Unary { x, .. } => mode(x),
            Expr::Star { x, .. } | Expr::TypeAssert { x, .. } => Value.max(mode(x)),
            Expr::Binary { x, y, .. }
            | Expr::KeyValue {
                key: x, value: y, ..
            } => mode(x).max(mode(y)),
            Expr::Index { x, index, .. } => Value.max(mode(x)).max(mode(index)),
            Expr::Slice {
                x, low, high, max, ..
            } => {
                let base = Value.max(mode(x));
                [low, high, max]
                    .into_iter()
                    .filter_map(|e| e.as_deref())
                    .map(mode)
                    .fold(base, Mode::max)
            }
            Expr::CompositeLit { elts, .. } => elts.iter().map(mode).fold(Value, Mode::max),
            Expr::Call { fun, args, .. } => {
                let invalid = self
                    .writer
                    .invalid
                    .is_some_and(|set| set.contains(&std::ptr::from_ref(o.expr)));
                // Go restores hasCallOrRecv after checking len and cap.
                // Only a valid nonconstant result sets it in the caller.
                let builtin = self.writer.constant_builtin(s, fun);
                if matches!(builtin, Some("len" | "cap")) {
                    return if invalid { Value } else { self.call_mode(o) };
                }
                let arg = args
                    .iter()
                    .map(|x| self.mode(&o.at(x)))
                    .max()
                    .unwrap_or(Constant);
                if arg == CallOrReceive {
                    return arg;
                }
                if invalid {
                    return Value;
                }
                match builtin {
                    Some("Sizeof" | "Alignof" | "Offsetof") => return self.call_mode(o),
                    Some("min" | "max" | "complex" | "real" | "imag") if arg == Constant => {
                        return Constant;
                    }
                    Some(_) => return CallOrReceive,
                    None => {}
                }
                if self.is_conversion(o, fun) {
                    return arg;
                }
                if matches!(fun.unparen(), Expr::Ident(n) if o.bounds.contains_key(n.name.as_str()))
                {
                    return Value.max(arg);
                }
                match self.shape(&o.typ(fun)).map(|t| t.kind) {
                    None | Some(Kind::Function(_)) => CallOrReceive,
                    Some(Kind::Basic(_)) => arg,
                    _ => Value,
                }
            }
            _ => Value,
        }
    }

    // A nested builtin counts as a call if its result is not constant.
    // In particular, unsafe operations may depend on a type parameter.
    fn call_mode(&mut self, o: &Operand<'a>) -> Mode {
        let saved = self.writer.render_error.take();
        let value = self.writer.evaluate(o.scope, o.expr, self.iota, self.seen);
        self.writer.render_error = saved;
        if value.is_some() {
            Mode::Constant
        } else {
            Mode::CallOrReceive
        }
    }

    fn array(&mut self, o: &Operand<'a>) -> Option<Shape<'a>> {
        let t = if let Expr::CompositeLit { typ: Some(t), .. } = o.expr {
            t.as_ref()
        } else {
            o.expr
        };
        let Expr::ArrayType { elt, len, .. } = t else {
            return None;
        };
        let elem = o.typ(elt);
        let Some(len) = len else {
            return Some(self.slice(elem));
        };
        let count = if matches!(len.as_ref(), Expr::Ellipsis { .. }) {
            let Expr::CompositeLit { elts, .. } = o.expr else {
                return None;
            };
            self.writer
                .inferred_length(o.scope, elts, self.iota, self.seen)?
        } else {
            self.writer
                .array_bound(o.scope, len, self.iota, self.seen, false)?
        };
        Some(Shape {
            named: None,
            // len and cap need the count even if the element type is
            // still being defined. Only unsafe operations need its size.
            layout: if self.need_layout {
                self.shape(&elem)
                    .and_then(|s| s.layout)
                    .map(|l| l.array(count))
            } else {
                None
            },
            kind: Kind::Array(elem, count),
        })
    }

    fn structure(&mut self, o: &Operand<'a>, fields: &'a FieldList) -> Option<Shape<'a>> {
        let mut layout = self.need_layout.then(Layout::default);
        let mut members = Vec::new();
        let mut last_zero = false;
        for f in &fields.list {
            let t = f.typ.as_ref()?;
            let operand = o.typ(t);
            // Field types remain selectable even when a parameter makes
            // the enclosing struct's offsets and size nonconstant.
            let field = layout.and_then(|_| self.shape(&operand)?.layout);
            if field.is_none() {
                layout = None;
            }
            last_zero = field.is_some_and(|f| f.size == Some(0));
            for i in 0..f.names.len().max(1) {
                let name = match f.names.get(i) {
                    Some(n) => &n.name,
                    None => embedded_name(t)?,
                };
                members.push(Field {
                    name,
                    embedded: f.names.is_empty(),
                    offset: layout.as_mut().zip(field).and_then(|(l, f)| l.field(f)),
                    operand: operand.clone(),
                });
            }
        }
        Some(Shape {
            named: None,
            layout: layout.map(|l| l.finish(last_zero)),
            kind: Kind::Struct(members.into(), o.clone()),
        })
    }

    // Go looks for promoted fields one embedding level at a time.
    fn select(&mut self, o: &Operand<'a>, name: &str, offset_only: bool) -> Option<Selection<'a>> {
        let mut level = vec![(Some(0u64), o.clone(), false)];
        let mut root = None;
        let mut visited = BTreeSet::new();
        while !level.is_empty() {
            let mut next = Vec::new();
            let mut result = None;
            for (base, owner, mut indirect) in level {
                let mut shape = self.shape(&owner)?;
                if let Kind::Pointer(t) = shape.kind {
                    indirect |= root.is_some();
                    shape = self.shape(&t)?;
                }
                if offset_only {
                    shape.layout?;
                }
                if !visited.insert(std::ptr::from_ref(owner.expr)) {
                    continue;
                }
                if !offset_only
                    && let Some(named) = shape.named
                    && let Some(method) = named.method(&owner, name)
                {
                    if result.is_some() {
                        return None;
                    }
                    result = Some((Selection::Method(method), false));
                    continue;
                }
                let Kind::Struct(fields, typ) = shape.kind else {
                    continue;
                };
                root.get_or_insert(typ);
                for f in fields.iter() {
                    let offset = Layout::add_offset(base, f.offset);
                    if f.name == name {
                        if result.is_some() {
                            return None;
                        }
                        result = Some((Selection::Field(offset, f.operand.clone()), indirect));
                    } else if f.embedded {
                        next.push((offset, f.operand.clone(), indirect));
                    }
                }
            }
            if let Some((member, indirect)) = result {
                if offset_only && indirect {
                    let t = root?;
                    let base = crate::getgo::tags::expr_name(t.scope.file, t.expr, &mut |n| {
                        t.scope.file.operand_text(n)
                    });
                    let pos = self.writer.constant_position(o.scope, o.expr.pos());
                    self.writer.render_error = Some(format!(
                        "{pos}: invalid argument: field {name} is embedded via a pointer in {base}"
                    ));
                    return None;
                }
                return Some(member);
            }
            level = next;
        }
        None
    }

    fn named(
        &mut self,
        o: &Operand<'a>,
        pkg: &'a crate::getgo::Package,
        name: &'a str,
    ) -> Option<Shape<'a>> {
        if name == "align64"
            && matches!(
                pkg.import_path.as_str(),
                "sync/atomic" | "internal/runtime/atomic"
            )
        {
            return Some(Shape {
                named: None,
                layout: Some(Layout {
                    size: Some(0),
                    align: 8,
                }),
                kind: Kind::Other,
            });
        }
        let key = (pkg.import_path.as_str(), name);
        if let Some(shape) = self.layouts.get(&key) {
            return Some(shape.clone());
        }
        let mut params = BTreeMap::new();
        let mut inferred_variable = false;
        let mut result_index = None;
        let declaration = pkg.type_spec(name);
        let (file, expr, is_type) = if let Some((
            file,
            Spec::Type {
                typ, type_params, ..
            },
        )) = declaration
        {
            params = o.type_bindings(type_params.as_ref(), self.seen)?;
            (file, typ, true)
        } else if let Some(v) = pkg.value_decl(name) {
            if v.typ.is_none() {
                result_index = v.result_index;
            }
            inferred_variable = v.token == Token::Var && v.typ.is_none();
            (v.file, v.typ.or(v.initializer)?, v.typ.is_some())
        } else {
            for file in &pkg.files {
                for d in &file.ast.decls {
                    if let Decl::Func {
                        recv: None,
                        name: n,
                        typ,
                        ..
                    } = d
                        && n.name == name
                    {
                        let callee = Operand {
                            scope: Scope { pkg, file },
                            bounds: Rc::default(),
                            params: Rc::default(),
                            ..o.clone()
                        };
                        let mut func = Function { decl: callee, typ };
                        func.explicit(o, self.seen)?;
                        return Some(Shape {
                            named: None,
                            layout: Some(self.writer.e.target.word()),
                            kind: Kind::Function(func),
                        });
                    }
                }
            }
            return None;
        };
        let concrete = params.is_empty();
        if !self.seen.insert(key) {
            return None;
        }
        let operand = Operand {
            scope: Scope { pkg, file },
            expr,
            is_type,
            bounds: Rc::default(),
            params: Rc::new(params),
        };
        let shape = self.initializer(&operand, result_index);
        self.seen.remove(&key);
        let mut shape = shape?;
        if inferred_variable {
            shape = shape.defaulted();
        }
        if declaration.is_some()
            && let Kind::Struct(_, typ) = &mut shape.kind
        {
            *typ = o.clone();
        }
        if let Some((
            _,
            Spec::Type {
                assign,
                type_params,
                ..
            },
        )) = declaration
            && *assign == crate::go::token::NO_POS
        {
            shape.named = Some(Rc::new(Named {
                pkg,
                name,
                arguments: type_params
                    .iter()
                    .flat_map(|list| &list.list)
                    .flat_map(|field| &field.names)
                    .filter_map(|n| operand.params.get(n.name.as_str()).cloned())
                    .collect(),
            }));
        }
        if concrete {
            self.layouts.insert(key, shape.clone());
        }
        Some(shape)
    }
}

impl Shape<'_> {
    fn defaulted(mut self) -> Self {
        if let Kind::Untyped(t) = self.kind
            && let Some(name) = default_type(t)
        {
            self.kind = Kind::Basic(name);
        }
        self
    }
    fn rank(&self) -> u8 {
        match self.kind {
            Kind::Untyped(Token::Imag) => 3,
            Kind::Untyped(Token::Float) => 2,
            Kind::Untyped(Token::Char) => 1,
            Kind::Untyped(_) => 0,
            _ => 4,
        }
    }
}

fn default_type(t: Token) -> Option<&'static str> {
    Some(match t {
        Token::Int => "int",
        Token::Float => "float64",
        Token::String => "string",
        Token::Char => "rune",
        Token::Imag => "complex128",
        _ => return None,
    })
}
