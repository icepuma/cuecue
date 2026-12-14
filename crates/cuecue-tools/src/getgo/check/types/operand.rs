//! In an expression, conversions, method expressions and the first argument
//! to make or new can have types as operands. Ordinary values cannot.
use super::{
    Checker, Expr, Extractor, FieldList, File, FuncType, Package, Spec, application, exported,
};
use crate::go::{ast, token};
use std::fmt::Write as _;

fn declared_type<'a>(
    e: &'a Extractor<'_>,
    pkg: &'a Package,
    file: &File,
    x: &Expr,
) -> Option<&'a Spec> {
    match x {
        Expr::Ident(n) => file
            .dot_package(e, &n.name)
            .unwrap_or(pkg)
            .type_spec(&n.name)
            .map(|(_, spec)| spec),
        Expr::Selector { x, sel } => {
            let path = file.imports.get(file.text(x))?;
            e.packages
                .get(path)?
                .type_spec(&sel.name)
                .map(|(_, spec)| spec)
        }
        _ => None,
    }
}

pub(super) fn type_base(mut x: &Expr) -> &Expr {
    loop {
        x = match x.unparen() {
            Expr::Star { x: base, .. } => base,
            e @ (Expr::Index { .. } | Expr::IndexList { .. }) => application(e).0,
            base => return base,
        };
    }
}

pub(in crate::getgo) fn is_type(
    e: &Extractor<'_>,
    pkg: &Package,
    file: &File,
    parameters: &std::collections::BTreeMap<&str, impl Sized>,
    x: &Expr,
) -> bool {
    let x = type_base(x);
    match x {
        Expr::ArrayType { .. }
        | Expr::MapType { .. }
        | Expr::StructType { .. }
        | Expr::ChanType { .. }
        | Expr::FuncType(_)
        | Expr::InterfaceType { .. } => true,
        Expr::Ident(n) if parameters.contains_key(n.name.as_str()) => true,
        Expr::Ident(n) if e.target.basic(&n.name).is_some() || n.name == "comparable" => {
            !file.imports.contains_key(&n.name)
                && pkg.value_decl(&n.name).is_none()
                && super::function(pkg, &n.name).is_none()
        }
        _ if file.unsafe_member(x) == Some("Pointer") => true,
        _ => declared_type(e, pkg, file, x).is_some(),
    }
}

impl<'a> Checker<'a, '_> {
    pub(super) fn unresolved_root(&self, fun: &'a Expr) -> Option<&'a Expr> {
        use super::super::initializers::{declared, is_builtin};
        let mut root = fun.unparen();
        while let Expr::Selector { x, .. } = root {
            root = x.unparen();
        }
        let Expr::Ident(id) = root else { return None };
        let name = id.name.as_str();
        let known = self.file.imports.contains_key(name)
            || self.bounds.contains_key(name)
            || declared(self.pkg, self.file, &self.dots, self.names, name)
            || is_builtin(name)
            || self.e.target.basic(name).is_some()
            || matches!(name, "true" | "false" | "nil" | "iota" | "_" | "comparable");
        (!known).then_some(root)
    }

    // go/types.arrayLength distinguishes a missing type constraint from
    // an ordinary undefined name when the bound is a single identifier.
    pub(super) fn array_length(&mut self, len: &'a Expr) {
        if matches!(len, Expr::Ellipsis { .. }) {
            self.error(
                len.pos(),
                "invalid use of [...] array (outside a composite literal)",
            );
            return;
        }
        if let Expr::Ident(n) = len {
            let name = n.name.as_str();
            let message = if name == "_" || self.unresolved_root(len).is_some() {
                Some(format!(
                    "undefined array length {name} or missing type constraint"
                ))
            } else if name == "iota" && self.iota.is_none() && !self.names.contains_key(name) {
                Some("cannot use iota outside constant declaration".to_owned())
            } else if super::Local::lookup(self.locals, len).map_or_else(
                || {
                    self.pkg
                        .value_decl(name)
                        .is_some_and(|v| v.token == token::Token::Var)
                },
                |local| local.constant.is_none(),
            ) || self.builtin_operand(len)
                || self.is_type_operand(len)
                || self.bounds.contains_key(name)
            {
                Some(format!("invalid array length {name}"))
            } else {
                None
            };
            if let Some(message) = message {
                self.error(n.pos(), message);
                self.checks.unused_args.insert(std::ptr::from_ref(len));
                return;
            }
        }
        // Bounds are type operands. They do not have a later pass for
        // variable initializer references, so resolve their names here.
        let before = self.errors.len();
        let outer = std::mem::replace(&mut self.in_argument, true);
        self.initializer(len);
        self.in_argument = outer;
        if self.errors.len() == before {
            self.defer(super::constraints::Check::ArrayLength(len));
        }
    }

    pub(super) fn composite_literal(&mut self, root: &'a Expr, t: &'a Expr, elts: &'a [Expr]) {
        if let Some(Spec::Type { name, typ, .. }) = self.defining
            && let Expr::Ident(id) = application(t.unparen()).0.unparen()
            && !self.bounds.contains_key(id.name.as_str())
        {
            // Local types cannot have forward references. Package types can
            // also depend on a later declaration through a literal or alias.
            if self.locals.is_empty() {
                self.checks
                    .literal_types
                    .entry(std::ptr::from_ref(typ))
                    .or_default()
                    .push((std::ptr::from_ref(root), id.name.clone()));
            } else if id.name == name.name
                && super::Local::lookup(self.locals, application(t.unparen()).0)
                    .is_some_and(|local| std::ptr::eq(local.id, name))
            {
                if self.checks.invalid.insert(std::ptr::from_ref(typ)) {
                    self.error(
                        name.pos(),
                        format!("invalid recursive type: {} refers to itself", name.name),
                    );
                }
                self.checks.invalid.insert(std::ptr::from_ref(root));
                self.use_literal_values(root);
                return;
            }
        }
        // Only the literal's outer array can infer its length from the elements.
        if let Expr::ArrayType {
            len: Some(len),
            elt,
            ..
        } = t
            && matches!(len.as_ref(), Expr::Ellipsis { .. })
        {
            self.var_type(elt);
        } else {
            let before = self.errors.len();
            self.var_type(t);
            let ty = self.ty(t);
            let unavailable = ty.invalid_underlying()
                || self
                    .checks
                    .applications
                    .get(&std::ptr::from_ref(t.unparen()))
                    == Some(&false);
            if unavailable
                || !matches!(
                    ty.underlying().x,
                    Expr::ArrayType { .. } | Expr::StructType { .. } | Expr::MapType { .. }
                )
            {
                let invalid = self.defer_operand_errors(root, before);
                self.use_literal_values(root);
                if invalid || unavailable {
                    return;
                }
                self.error(
                    t.pos(),
                    format!(
                        "invalid composite literal type {}",
                        self.file.operand_text(t)
                    ),
                );
                self.defer_operand_errors(root, before);
                return;
            }
        }
        self.literal(root, t, elts);
    }

    // Without a usable type a key might be a struct field. Go resolves
    // only the values, before it reports an invalid literal type.
    pub(super) fn use_literal_values(&mut self, root: &'a Expr) {
        let Expr::CompositeLit { elts, .. } = root else {
            unreachable!()
        };
        let outer = std::mem::replace(&mut self.in_argument, true);
        for elt in elts {
            let value = if let Expr::KeyValue { key, value, .. } = elt {
                self.checks
                    .unused_args
                    .insert(std::ptr::from_ref(key.as_ref()));
                value.as_ref()
            } else {
                elt
            };
            let before = self.errors.len();
            self.use_operand(value);
            self.defer_operand_errors(value, before);
        }
        self.in_argument = outer;
    }

    pub(super) fn new_arg(&mut self, arg: &'a Expr, call: &'a Expr) {
        use super::constraints::Check;
        let before = self.errors.len();
        if self.is_type_operand(arg) {
            self.type_operand(arg, false);
            if before == self.errors.len() {
                self.defer(Check::Value(arg));
            }
        } else {
            if self.builtin_operand(arg) {
                self.initializer(arg);
            } else {
                self.initializer_usage(arg, "value or type");
            }
            if before == self.errors.len() {
                self.defer(Check::Builtin(call, "value"));
            }
        }
    }

    pub(super) fn make(&mut self, call: &'a Expr) {
        let Expr::Call { args, rparen, .. } = call else {
            return;
        };
        let Some((typ, sizes)) = args.split_first() else {
            self.error(
                *rparen,
                format!(
                    "invalid operation: not enough arguments for {} (expected 1, found 0)",
                    self.file.operand_text(call)
                ),
            );
            return;
        };
        let before = self.errors.len();
        if let Some(min) = self.make_type(typ) {
            if (min..=min + 1).contains(&args.len()) {
                // Invalid component types do not prevent size checks.
                self.defer_operand_errors(typ, before);
                self.make_sizes(sizes);
                return;
            }
            self.error(
                call.pos(),
                format!(
                    "invalid operation: {} expects {min} or {} arguments; found {}",
                    self.file.operand_text(call),
                    min + 1,
                    args.len()
                ),
            );
        }
        self.checks.invalid.insert(std::ptr::from_ref(call));
        // go/types checks the sizes only after the type and arity succeed.
        self.checks
            .unused_args
            .extend(sizes.iter().map(std::ptr::from_ref));
    }

    // go/types checks each expression and its index before starting the
    // next expression. A failed length does not prevent checking capacity.
    fn make_sizes(&mut self, sizes: &'a [Expr]) {
        use super::constraints::Check;
        let outer = std::mem::replace(&mut self.in_argument, true);
        let mut length = None;
        for size in sizes {
            let before = self.errors.len();
            self.initializer(size);
            if !self.defer_operand_errors(size, before) {
                self.defer(Check::MakeSize(size, length));
                length = Some(size);
            }
        }
        self.in_argument = outer;
    }

    // A private member still has a type. Keep checking its use after
    // reporting the access error, in the same order as go/types.
    pub(super) fn unexported_member(&mut self, sel: &ast::Ident, pkg: &Package) {
        let at = self
            .file
            .positions
            .position(self.inherited.unwrap_or(sel.pos()));
        self.defer(super::constraints::Check::Error(format!(
            "{at}: name {} not exported by package {}",
            sel.name, pkg.name
        )));
    }

    // Qualified names are resolved before checking the enclosing expression.
    pub(super) fn package_selector(&mut self, expr: &Expr) -> bool {
        let Expr::Selector { x, sel } = expr else {
            return false;
        };
        let Expr::Ident(id) = x.as_ref() else {
            return false;
        };
        if super::Local::lookup(self.locals, x).is_some() {
            return false;
        }
        let Some(path) = self.file.imports.get(&id.name) else {
            return false;
        };
        let Some(dep) = self.e.packages.get(path) else {
            return true;
        };
        if path == "unsafe" {
            if self.file.unsafe_member(expr).is_none() {
                self.error(sel.pos(), self.file.unknown_unsafe_member(expr, &sel.name));
            }
        } else if !dep.files.is_empty() && path != "C" {
            let mut hint = String::new();
            for n in super::super::initializers::members(dep) {
                if n == sel.name {
                    if !exported(n) {
                        self.unexported_member(sel, dep);
                    }
                    return true;
                }
                if exported(n) && cuecue_stdlib::text::equal_fold(n, &sel.name) {
                    hint = format!(" (but have {n})");
                }
            }
            self.error(
                sel.pos(),
                format!("undefined: {}.{}{hint}", id.name, sel.name),
            );
        }
        true
    }

    // A built-in is valid as a callee but never as a value. Check it
    // before inferring the containing expression. For arguments, check
    // every name here to preserve the order of the operand diagnostics.
    pub(super) fn operand_name_error(&mut self, expr: &Expr, usage: &str) -> bool {
        use super::super::initializers::{declared, is_builtin, name_error};
        let Expr::Ident(id) = expr.unparen() else {
            return false;
        };
        let name = id.name.as_str();
        if super::Local::lookup(self.locals, expr).is_some() {
            return false;
        }
        if name != "_" && self.file.imports.contains_key(name) {
            self.error(id.pos(), format!("use of package {name} not in selector"));
            return true;
        }
        if !(self.in_argument || usage == "value" && is_builtin(name)) {
            return false;
        }
        if self.bounds.contains_key(name)
            || declared(self.pkg, self.file, &self.dots, self.names, name)
        {
            return false;
        }
        let Some((at, message)) = name_error(
            self.e,
            self.file,
            expr,
            self.iota.is_some(),
            usage == "value",
        ) else {
            return false;
        };
        self.error(at, message);
        self.checks.unused_args.insert(std::ptr::from_ref(expr));
        self.checks.invalid.insert(std::ptr::from_ref(expr));
        true
    }

    // go/types.builtin uses varType, so a name in this position is
    // resolved as a type and does not create an initializer dependency.
    pub(super) fn type_argument(&mut self, typ: &'a Expr) -> Option<()> {
        let t = typ.unparen();
        let before = self.errors.len();
        match t {
            Expr::Ident(_)
            | Expr::Selector { .. }
            | Expr::Index { .. }
            | Expr::IndexList { .. }
            | Expr::Star { .. } => {
                self.var_type(typ);
                if self.errors.len() != before {
                    if super::Local::lookup(self.locals, super::import_base(type_base(t))).is_none()
                    {
                        self.checks.unused_args.insert(std::ptr::from_ref(typ));
                    }
                    return None;
                }
            }
            Expr::ArrayType { len: Some(len), .. }
                if matches!(len.as_ref(), Expr::Ellipsis { .. }) =>
            {
                self.var_type(typ);
                return None;
            }
            // An invalid element type does not invalidate the entire composite.
            Expr::ArrayType { .. }
            | Expr::MapType { .. }
            | Expr::ChanType { .. }
            | Expr::FuncType(_)
            | Expr::InterfaceType { .. }
            | Expr::StructType { .. } => self.var_type(typ),
            _ => {
                self.error(
                    t.pos(),
                    format!("{} is not a type", self.file.operand_text(t)),
                );
                self.value_or_type(t);
                return None;
            }
        }
        Some(())
    }

    fn make_type(&mut self, typ: &'a Expr) -> Option<usize> {
        self.type_argument(typ)?;
        match self.make_arity(typ) {
            Ok(min) => Some(min),
            Err(reason) => {
                self.error(
                    typ.pos(),
                    format!(
                        "invalid argument: cannot make {}: {reason}",
                        self.file.operand_text(typ)
                    ),
                );
                None
            }
        }
    }

    pub(super) fn use_operand(&mut self, arg: &'a Expr) {
        if matches!(arg.unparen(), Expr::Ident(n) if n.name == "_") {
            self.checks.unused_args.insert(std::ptr::from_ref(arg));
        } else {
            self.value_or_type(arg);
        }
    }

    pub(super) fn value_or_type(&mut self, expr: &'a Expr) {
        if self.is_type_operand(expr) {
            self.type_operand(expr, false);
        } else {
            self.initializer_usage(expr, "value or type");
        }
    }

    pub(super) fn type_operand(&mut self, expr: &'a Expr, need_value: bool) {
        let mut base = expr.unparen();
        while let Expr::Star { x, .. } = base {
            base = x.unparen();
        }
        let before = self.errors.len();
        // Parentheses around a generic name force Go to check the
        // operand before it can apply the following index.
        if let Expr::Paren { x, .. } = application(base).0 {
            self.type_operand(x, false);
            if self.errors.len() == before {
                self.error(
                    base.pos(),
                    format!(
                        "invalid operation: {} ({} is not a generic type)",
                        self.file.operand_text(base),
                        self.file.operand_text(x)
                    ),
                );
            }
            return;
        }
        if let Some(Spec::Type {
            type_params: Some(_),
            ..
        }) = super::Local::lookup(self.locals, base).map_or_else(
            || declared_type(self.e, self.pkg, self.file, base),
            |l| l.type_spec,
        ) {
            self.error(
                base.pos(),
                format!(
                    "cannot use generic type {} without instantiation",
                    self.file.operand_text(base)
                ),
            );
            return;
        }
        let start = self.delayed.len();
        self.typ(expr);
        // A failed instantiation has no type. A composite type with an
        // invalid component still denotes a type in go/types.
        if need_value
            && !self.checks.invalid.contains(&std::ptr::from_ref(base))
            && (before == self.errors.len()
                || !matches!(base, Expr::Index { .. } | Expr::IndexList { .. }))
        {
            let at = self.errors.len();
            self.error(
                expr.pos(),
                format!(
                    "{} (type) is not an expression",
                    self.file.operand_text(expr)
                ),
            );
            // Name resolution and type checks precede the value diagnostic.
            if self.delayed.len() > start {
                self.defer_operand_errors(expr, at);
            }
        }
    }
}

impl File {
    // go/types.WriteExpr abbreviates composite and function literals.
    pub(in crate::getgo) fn operand_text(&self, x: &Expr) -> String {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            let text = |x: &Expr| self.operand_text(x);
            let type_text =
                |typ: Option<&Expr>| typ.map_or_else(|| "(ast: <nil>)".to_owned(), text);
            let bound = |x: Option<&Expr>| x.map_or_else(String::new, text);
            match x {
                Expr::Call {
                    fun,
                    args,
                    ellipsis,
                    ..
                } => {
                    let args = args.iter().map(text).collect::<Vec<_>>().join(", ");
                    let dots = if *ellipsis == token::NO_POS {
                        ""
                    } else {
                        "..."
                    };
                    format!("{}({args}{dots})", text(fun))
                }
                Expr::Ident(n) => n.name.clone(),
                Expr::BasicLit(l) => l.value.clone(),
                Expr::CompositeLit { typ, elts, .. } => {
                    let body = if elts.is_empty() { "" } else { "…" };
                    let typ = type_text(typ.as_deref());
                    format!("{typ}{{{body}}}")
                }
                Expr::FuncLit { typ, .. } => {
                    format!("(func{} literal)", self.signature_expression(typ))
                }
                Expr::Paren { x, .. } => format!("({})", text(x)),
                Expr::Selector { x, sel } => format!("{}.{}", text(x), sel.name),
                Expr::TypeAssert { x, typ, .. } => {
                    format!("{}.({})", text(x), type_text(typ.as_deref()))
                }
                Expr::Binary { x, op, y, .. } => format!("{} {} {}", text(x), op.as_str(), text(y)),
                Expr::Unary { op, x, .. } => format!("{}{}", op.as_str(), text(x)),
                Expr::Star { x, .. } => format!("*{}", text(x)),
                Expr::Slice {
                    x,
                    low,
                    high,
                    max,
                    slice3,
                    ..
                } => {
                    let low = bound(low.as_deref());
                    let high = bound(high.as_deref());
                    let max = if *slice3 {
                        format!(":{}", bound(max.as_deref()))
                    } else {
                        String::new()
                    };
                    format!("{}[{low}:{high}{max}]", text(x))
                }
                Expr::ArrayType { len, elt, .. } => {
                    format!("[{}]{}", bound(len.as_deref()), text(elt))
                }
                Expr::MapType { key, value, .. } => format!("map[{}]{}", text(key), text(value)),
                Expr::ChanType { dir, value, .. } => {
                    let prefix = match *dir {
                        ast::SEND => "chan<-",
                        ast::RECV => "<-chan",
                        _ => "chan",
                    };
                    format!("{prefix} {}", text(value))
                }
                Expr::StructType { fields, .. } => {
                    format!("struct{{{}}}", self.field_expressions(fields, "; ", false))
                }
                Expr::InterfaceType { methods, .. } => format!(
                    "interface{{{}}}",
                    self.field_expressions(methods, "; ", true)
                ),
                Expr::FuncType(f) => format!("func{}", self.signature_expression(f)),
                Expr::Ellipsis { elt, .. } => {
                    format!("...{}", elt.as_deref().map_or_else(String::new, text))
                }
                Expr::Index { .. } | Expr::IndexList { .. } => {
                    let (base, args) = application(x);
                    format!(
                        "{}[{}]",
                        text(base),
                        args.iter().map(text).collect::<Vec<_>>().join(", ")
                    )
                }
                Expr::Bad { .. } => "(ast: *ast.BadExpr)".to_owned(),
                Expr::KeyValue { .. } => "(ast: *ast.KeyValueExpr)".to_owned(),
            }
        })
    }

    fn field_expressions(&self, list: &FieldList, separator: &str, interface: bool) -> String {
        list.list
            .iter()
            .filter_map(|field| {
                let typ = field.typ.as_ref()?;
                let mut s = field
                    .names
                    .iter()
                    .map(|n| n.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                if interface && let Expr::FuncType(sig) = typ {
                    s.push_str(&self.signature_expression(sig));
                } else {
                    if !s.is_empty() {
                        s.push(' ');
                    }
                    s.push_str(&self.operand_text(typ));
                }
                Some(s)
            })
            .collect::<Vec<_>>()
            .join(separator)
    }

    fn signature_expression(&self, sig: &FuncType) -> String {
        let mut out = format!("({})", self.field_expressions(&sig.params, ", ", false));
        if let Some(results) = &sig.results {
            let text = self.field_expressions(results, ", ", false);
            if results.num_fields() == 1 && results.list[0].names.is_empty() {
                out.push(' ');
                out.push_str(&text);
            } else if !text.is_empty() {
                let _ = write!(out, " ({text})");
            }
        }
        out
    }
}
