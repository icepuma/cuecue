//! Go type sets. A union adds alternatives. An interface intersects
//! its embedded sets and collects their method requirements.
mod infer;

use crate::getgo::render::{Bound, ConstantError};
mod methods;
mod union;
use super::{Checker, Expr, Extractor, FieldList, File, Package, Spec, Token, application, token};
use crate::getgo::tags;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

// Each use binds to the declaration visible at that source position. Initializers
// may refer to a different variable with the same spelling in an outer block.
#[derive(Clone)]
pub(in crate::getgo) struct Binding<'a> {
    pub(in crate::getgo) type_spec: Option<&'a Spec>,
    pub(in crate::getgo) typ: Option<&'a Expr>,
    pub(in crate::getgo) init: Option<super::Initializer<'a>>,
    pub(in crate::getgo) constant: Option<crate::getgo::render::LocalConstant<'a>>,
}
pub(in crate::getgo) type Bindings<'a> = Rc<BTreeMap<*const Expr, Binding<'a>>>;

pub(super) type Bounds<'a> = BTreeMap<&'a str, (&'a Package, &'a File, &'a Expr)>;

// Go wraps concrete constraints in an implicit interface. A named
// interface is already a constraint and keeps its name in the CUE output.
pub(in crate::getgo) fn render_constraint(
    e: &Extractor,
    pkg: &Package,
    file: &File,
    x: &Expr,
    params: &BTreeMap<&str, &Expr>,
) -> bool {
    let ty = Ty::for_render(e, pkg, file, x, params);
    (ty.named().is_some() && ty.underlying().interface())
        || ty.set().strictly_comparable(&mut BTreeSet::new())
}

#[derive(Clone)]
pub(in crate::getgo) struct Ty<'a> {
    pub(in crate::getgo) bindings: Option<Bindings<'a>>,
    inferred_length: Option<u64>,
    pub(in crate::getgo) iota: usize,
    origin: &'a Package,
    scope: Option<usize>,
    pub(in crate::getgo) signature: Option<&'a crate::go::ast::FuncType>,
    // go/types creates a distinct result parameter for each generic
    // complex, real or imag call. Its constraint has no source AST.
    derived: Option<Rc<Derived<'a>>>,
    // T.M has an explicit first parameter in the caller's package and scope.
    receiver: Option<Rc<(Ty<'a>, &'a str)>>,
    e: &'a Extractor<'a>,
    pub(in crate::getgo) pkg: &'a Package,
    pub(in crate::getgo) file: &'a File,
    pub(in crate::getgo) x: &'a Expr,
    pub(in crate::getgo) invalid: Option<&'a BTreeSet<*const Expr>>,
    bounds: Rc<Bounds<'a>>,
    pub(in crate::getgo) args: Rc<BTreeMap<&'a str, Ty<'a>>>,
}

pub(super) fn constant_type(ty: &Ty<'_>) -> bool {
    let Expr::Ident(n) = ty.underlying().x else {
        return false;
    };
    crate::getgo::render::numeric(&n.name)
        || matches!(
            n.name.as_str(),
            "string" | "bool" | "complex64" | "complex128"
        )
}

// Keep checks with each operand until its value is needed. Go checks a
// map key before its value and each slice bound before the next expression.
type Operands<'a> = BTreeMap<*const Expr, Vec<Pending<'a>>>;

impl<'a> Checker<'a, '_> {
    pub(super) fn ty(&self, x: &'a Expr) -> Ty<'a> {
        Ty {
            bounds: self.bounds.clone(),
            bindings: self.bindings.clone(),
            ..Ty::new(self.e, self.pkg, self.file, x, None)
        }
    }

    pub(super) fn literal(&mut self, root: &'a Expr, typ: &'a Expr, elts: &'a [Expr]) {
        if elts.is_empty() {
            return;
        }
        let mut operands = Operands::new();
        let ty = self.ty(typ);
        self.literal_inputs(root, &ty, elts, &mut operands);
        self.defer(Check::Literal(root, operands));
    }

    pub(super) fn subscript_inputs(&mut self, root: &'a Expr) {
        let mut operands = Operands::new();
        if let Expr::Slice { low, high, max, .. } = root {
            for bound in [low, high, max].into_iter().flatten() {
                self.operand_input(bound, &mut operands, Self::initializer);
            }
        } else {
            // An invalid base uses all indices, but only an indexable
            // operand requires the first index to be a value.
            for index in application(root).1 {
                self.operand_input(index, &mut operands, Self::use_operand);
            }
        }
        self.defer(Check::Subscript(root, operands));
    }

    fn literal_inputs(
        &mut self,
        root: &'a Expr,
        ty: &Ty<'_>,
        elts: &'a [Expr],
        checks: &mut Operands<'a>,
    ) {
        let mut base = ty.underlying();
        if let Expr::Star { x, .. } = base.x {
            base = base.at(x).underlying();
        }
        for elt in elts {
            let (key, value) = match elt {
                Expr::KeyValue { key, value, .. } => (Some(key.as_ref()), value.as_ref()),
                _ => (None, elt),
            };
            match base.x {
                Expr::ArrayType { elt, .. } => {
                    if let Some(k) = key {
                        self.literal_input(k, None, checks);
                    }
                    self.literal_input(value, Some(base.at(elt)), checks);
                }
                Expr::MapType {
                    key: k, value: v, ..
                } => {
                    if let Some(key) = key {
                        self.literal_input(key, Some(base.at(k)), checks);
                        self.literal_input(value, Some(base.at(v)), checks);
                    }
                }
                Expr::StructType { .. } => {
                    if let Some(k) = key {
                        self.checks.unused_args.insert(std::ptr::from_ref(k));
                    }
                    self.literal_input(value, None, checks);
                }
                _ => {
                    self.operand_input(root, checks, Self::use_literal_values);
                    return;
                }
            }
        }
    }

    fn literal_input(&mut self, x: &'a Expr, hint: Option<Ty<'_>>, checks: &mut Operands<'a>) {
        if let (
            Some(ty),
            Expr::CompositeLit {
                typ: None, elts, ..
            },
        ) = (hint, x)
        {
            self.literal_inputs(x, &ty, elts, checks);
            return;
        }
        self.operand_input(x, checks, Self::initializer);
    }

    fn operand_input(
        &mut self,
        x: &'a Expr,
        checks: &mut Operands<'a>,
        check: fn(&mut Self, &'a Expr),
    ) {
        let start = self.delayed.len();
        let before = self.errors.len();
        let outer = std::mem::replace(&mut self.in_argument, true);
        check(self, x);
        self.in_argument = outer;
        self.defer_operand_errors(x, before);
        if self.delayed.len() > start {
            checks.insert(std::ptr::from_ref(x), self.delayed.split_off(start));
        }
    }
}

struct Inputs<'a, 'b> {
    root: &'a Expr,
    operands: Operands<'a>,
    delayed: Option<&'b mut Vec<Pending<'a>>>,
    invalid: BTreeSet<*const Expr>,
    unused: &'b mut BTreeSet<*const Expr>,
}

impl Inputs<'_, '_> {
    fn check(&mut self, c: &mut Context<'_>, x: &Expr) -> bool {
        let Some(tasks) = self.operands.remove(&std::ptr::from_ref(x)) else {
            return !c.has_invalid_operand(x);
        };
        let mut valid = true;
        for task in tasks {
            // indexedElts checks the value of the key even when an
            // element inside a nested literal failed assignment.
            let elements = matches!(task.check, Check::Literal(..));
            let before = c.errors.len();
            task.run(
                c.e,
                c.pkg,
                &mut self.invalid,
                self.unused,
                c.errors,
                self.delayed.as_deref_mut(),
            );
            valid &= elements || before == c.errors.len();
        }
        valid
    }
}

pub(super) fn parameters(list: &FieldList) -> impl Iterator<Item = (&str, &Expr)> {
    list.list.iter().flat_map(|f| {
        f.names
            .iter()
            .filter_map(|n| Some((n.name.as_str(), f.typ.as_ref()?)))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeFormat {
    Text,
    // go/types.funcString suppresses parameter names throughout a method
    // diagnostic, while still displaying aliases and named result tuples.
    Method,
    Qualified,
    Identity,
    // Go's IdenticalIgnoreTags applies recursively to anonymous types.
    Conversion,
}

impl TypeFormat {
    fn canonical(self) -> bool {
        matches!(self, Self::Identity | Self::Conversion)
    }
}

impl<'a> Ty<'a> {
    pub(in crate::getgo) fn at(&self, x: &'a Expr) -> Self {
        if let Expr::Ident(n) = x.unparen()
            && let Some(arg) = self.args.get(n.name.as_str())
        {
            return arg.clone();
        }
        Self {
            signature: None,
            receiver: None,
            derived: None,
            inferred_length: self
                .inferred_length
                .filter(|_| std::ptr::eq(x.unparen(), self.x)),
            x: x.unparen(),
            ..self.clone()
        }
    }

    pub(in crate::getgo) fn for_render(
        e: &'a Extractor<'a>,
        pkg: &'a Package,
        file: &'a File,
        x: &'a Expr,
        params: &BTreeMap<&'a str, &'a Expr>,
    ) -> Self {
        Self {
            bounds: Rc::new(params.iter().map(|(&n, &t)| (n, (pkg, file, t))).collect()),
            ..Self::new(e, pkg, file, x, None)
        }
    }

    pub(in crate::getgo) fn new(
        e: &'a Extractor<'a>,
        pkg: &'a Package,
        file: &'a File,
        x: &'a Expr,
        invalid: Option<&'a BTreeSet<*const Expr>>,
    ) -> Self {
        Self {
            e,
            pkg,
            file,
            origin: pkg,
            bindings: None,
            inferred_length: None,
            iota: 0,
            x: x.unparen(),
            invalid,
            scope: None,
            derived: None,
            signature: None,
            receiver: None,
            bounds: Rc::default(),
            args: Rc::default(),
        }
    }

    fn rebind(&self, pkg: &'a Package, file: &'a File, x: &'a Expr) -> Self {
        Self {
            origin: self.origin,
            ..Self::new(self.e, pkg, file, x, self.invalid)
        }
    }

    pub(in crate::getgo) fn parameters(&self) -> BTreeMap<&'a str, &'a Expr> {
        self.bounds.iter().map(|(&n, &(_, _, t))| (n, t)).collect()
    }

    fn bound(&self) -> Option<Self> {
        let Expr::Ident(n) = self.x else { return None };
        // Synthetic identifiers already denote a predeclared type.
        if n.name_pos == token::NO_POS {
            return None;
        }
        let &(pkg, file, x) = self.bounds.get(n.name.as_str())?;
        Some(Self {
            pkg,
            file,
            x,
            ..self.clone()
        })
    }

    pub(in crate::getgo) fn is_type_operand(&self) -> bool {
        let base = super::operand::type_base(self.x);
        if let Some(binding) = self.binding(base) {
            return binding.type_spec.is_some();
        }
        self.binding(super::import_base(base)).is_none()
            && super::is_type(self.e, self.pkg, self.file, &self.bounds, base)
    }

    fn binding(&self, x: &Expr) -> Option<&Binding<'a>> {
        self.bindings.as_ref()?.get(&std::ptr::from_ref(x))
    }

    pub(in crate::getgo) fn local_type(&self) -> Option<&'a Spec> {
        let binding = self.binding(application(self.x.unparen()).0.unparen())?;
        binding.typ?;
        binding.type_spec
    }

    pub(in crate::getgo) fn named(&self) -> Option<(&'a Package, &'a str)> {
        let base = application(self.x.unparen()).0;
        if self.signature.is_some() || self.binding(super::import_base(base)).is_some() {
            return None;
        }
        match application(self.x).0 {
            Expr::Ident(n)
                if (n.name_pos == token::NO_POS && n.name == "unsafe.Pointer")
                    || (n.name == "Pointer"
                        && self.file.unsafe_member(self.x) == Some("Pointer")) =>
            {
                Some((self.e.packages.get("unsafe")?, "Pointer"))
            }
            Expr::Ident(n)
                if n.name_pos != token::NO_POS && !self.bounds.contains_key(n.name.as_str()) =>
            {
                let pkg = self.file.dot_package(self.e, &n.name).unwrap_or(self.pkg);
                pkg.type_spec(&n.name).map(|_| (pkg, n.name.as_str()))
            }
            Expr::Selector { x, sel } => Some((
                self.e
                    .packages
                    .get(self.file.imports.get(self.file.text(x))?)?,
                &sel.name,
            )),
            _ => None,
        }
    }

    pub(in crate::getgo) fn expand(&self, aliases_only: bool) -> Self {
        let mut t = self.clone();
        let mut seen = BTreeSet::new();
        loop {
            let local = t.local_type();
            let (pkg, spec) = if let Some(spec) = local {
                (t.pkg, Some((t.file, spec)))
            } else if let Some((pkg, name)) = t.named() {
                (pkg, pkg.type_spec(name))
            } else {
                break;
            };
            let Some((
                file,
                Spec::Type {
                    typ,
                    assign,
                    type_params,
                    ..
                },
            )) = spec
            else {
                break;
            };
            if type_params.as_ref().map_or(0, FieldList::num_fields) != application(t.x).1.len()
                || self
                    .invalid
                    .is_some_and(|invalid| invalid.contains(&std::ptr::from_ref(typ)))
                || (aliases_only && *assign == token::NO_POS)
                || !seen.insert(std::ptr::from_ref(typ))
            {
                break;
            }
            // The declaration captures its lexical scope. Only arguments
            // explicitly supplied at the use site cross into this scope.
            let mut next = t.rebind(pkg, file, typ);
            if local.is_some() {
                next.bindings.clone_from(&t.bindings);
                next.bounds.clone_from(&t.bounds);
            }
            if let Some(params) = type_params {
                let args = application(t.x).1;
                for ((n, _), x) in parameters(params).zip(args) {
                    Rc::make_mut(&mut next.args).insert(n, t.at(x));
                }
                next = next.at(typ);
            }
            t = next;
        }
        t
    }

    pub(in crate::getgo) fn underlying(&self) -> Self {
        self.expand(false)
    }

    fn array_length(&self, n: &Expr) -> String {
        self.array_bound(n)
            .map_or_else(|| self.file.operand_text(n), |v| v.to_string())
    }

    fn array_bound(&self, n: &Expr) -> Option<u64> {
        if matches!(n, Expr::Ellipsis { .. }) {
            self.inferred_length
        } else {
            self.e
                .bound_constant(Bound::Array, self, self.iota, None, n)
                .ok()
                .flatten()
        }
    }

    // Preserve aliases in diagnostics. Identity resolves aliases, including
    // the two predeclared aliases rune and byte, and scopes named types.
    fn format_type(&self, mode: TypeFormat, trail: &[*const Expr]) -> String {
        if let Some(result) = &self.derived {
            if self.bound().is_none() {
                let union = result
                    .terms
                    .iter()
                    .map(Term::text)
                    .collect::<Vec<_>>()
                    .join(" | ");
                return format!("interface{{{union}}}");
            }
            if mode.canonical() {
                return format!("$result@{}", result.pos);
            }
        }
        let signature = self.signature.or(match self.x {
            Expr::FuncType(sig) => Some(sig),
            _ => None,
        });
        if let Some(sig) = signature {
            return format!("func{}", methods::format_signature(self, sig, mode, trail));
        }
        match self.x {
            Expr::Ellipsis { elt: Some(x), .. } => {
                return format!("[]{}", self.at(x).format_type(mode, trail));
            }
            Expr::Unary {
                op: Token::Tilde,
                x,
                ..
            } => return format!("~{}", self.at(x).format_type(mode, trail)),
            Expr::Binary {
                x,
                y,
                op: Token::Or,
                ..
            } => {
                return format!(
                    "{} | {}",
                    self.at(x).format_type(mode, trail),
                    self.at(y).format_type(mode, trail)
                );
            }
            _ => {}
        }
        tags::qualified_name(self.file, self.x, &mut |n| self.array_length(n), &|x| {
            let t = self.at(x);
            if !std::ptr::eq(x, t.x) {
                return Some(t.format_type(mode, trail));
            }
            match x {
                Expr::StructType { fields, .. } if mode.canonical() => {
                    return Some(t.struct_key(fields, mode, trail));
                }
                Expr::InterfaceType { methods, .. } => {
                    return methods::interface(&t, methods, mode, trail);
                }
                Expr::FuncType(_) => return Some(t.format_type(mode, trail)),
                Expr::ChanType { dir, value, .. } => {
                    let elem = t.at(value).format_type(mode, trail);
                    return Some(match *dir {
                        crate::go::ast::SEND => format!("chan<- {elem}"),
                        crate::go::ast::RECV => format!("<-chan {elem}"),
                        _ if elem.starts_with("<-chan ") => format!("chan ({elem})"),
                        _ => format!("chan {elem}"),
                    });
                }
                _ => {}
            }
            if let Some(Spec::Type { name, assign, .. }) = t.local_type() {
                if mode.canonical() && *assign != token::NO_POS {
                    let base = t.expand(true);
                    if base.local_type().is_none_or(
                        |s| !matches!(s,Spec::Type{assign,..} if *assign!=token::NO_POS),
                    ) {
                        return Some(base.format_type(mode, trail));
                    }
                }
                if !application(x).1.is_empty() {
                    return (mode == TypeFormat::Conversion)
                        .then(|| t.format_type(TypeFormat::Identity, trail));
                }
                if mode == TypeFormat::Qualified {
                    return Some(format!("{}.{}", t.pkg.import_path, name.name));
                }
                if !mode.canonical() {
                    return Some(name.name.clone());
                }
                return Some(format!(
                    "$local@{}:{}:{}",
                    t.file.name,
                    name.pos(),
                    name.name
                ));
            }
            if let Some((pkg, name)) = t.named() {
                if mode.canonical() && pkg.decl(name).is_some_and(|(_, _, alias)| alias) {
                    let base = t.expand(true);
                    if !std::ptr::eq(base.x, t.x)
                        && !base
                            .named()
                            .is_some_and(|(p, n)| p.decl(n).is_some_and(|(_, _, a)| a))
                    {
                        return Some(base.format_type(mode, trail));
                    }
                }
                if !application(x).1.is_empty() {
                    // Named instantiations need identical type arguments even
                    // for conversions (go/types.identicalInstance).
                    return (mode == TypeFormat::Conversion)
                        .then(|| t.format_type(TypeFormat::Identity, trail));
                }
                if mode.canonical() || mode == TypeFormat::Qualified {
                    return Some(format!("{}.{name}", pkg.import_path));
                }
                if !std::ptr::eq(pkg, self.origin) {
                    return Some(format!("{}.{name}", pkg.name));
                }
                return Some(name.to_string());
            }
            if mode.canonical()
                && let Expr::Ident(n) = x
            {
                // A parameter may shadow a predeclared type. All its uses share
                // one constraint position, including grouped declarations [T,U any].
                if let Some(bound) = t.bound() {
                    return Some(format!(
                        "$param@{}:{}:{}:{}",
                        bound.pkg.import_path,
                        bound.file.name,
                        bound.x.pos(),
                        n.name
                    ));
                }
                return Some(
                    match n.name.as_str() {
                        "byte" => "uint8",
                        "rune" => "int32",
                        "any" => "interface{}",
                        name => name,
                    }
                    .into(),
                );
            }
            if let Expr::Ident(n) = x {
                if !mode.canonical()
                    && t.bound().is_some()
                    && let Some(text) = crate::getgo::check::parameter_annotation(self.e, &n.name)
                {
                    return Some(text);
                }
                return Some(n.name.clone());
            }
            None
        })
    }

    fn struct_key(&self, fields: &'a FieldList, mode: TypeFormat, trail: &[*const Expr]) -> String {
        let mut rows = Vec::new();
        for field in &fields.list {
            let Some(t) = &field.typ else { continue };
            let mut ty = self.at(t).format_type(mode, trail);
            if mode == TypeFormat::Identity
                && let Some(tag) = field
                    .tag
                    .as_ref()
                    .and_then(|v| crate::getgo::unquote(&v.value))
                && !tag.is_empty()
            {
                ty.push(' ');
                ty.push_str(&cuecue_syntax::literal::go_quote(&tag));
            }
            // An embedded alias keeps its declared field name even when its
            // type resolves to the same type as another embedded field.
            let embedded = field.names.is_empty();
            let names = field
                .names
                .iter()
                .chain(embedded.then(|| crate::getgo::check::embedded(t)).flatten());
            for name in names {
                let name = &name.name;
                let prefix = if embedded { "*" } else { "" };
                if crate::getgo::exported(name) {
                    rows.push(format!("{prefix}{name} {ty}"));
                } else {
                    rows.push(format!("{prefix}{}.{name} {ty}", self.pkg.import_path));
                }
            }
        }
        format!("struct{{{}}}", rows.join("; "))
    }

    fn conversion_key(&self) -> String {
        self.format_type(TypeFormat::Conversion, &[])
    }

    pub(in crate::getgo) fn key(&self) -> String {
        self.format_type(TypeFormat::Identity, &[])
    }
    pub(super) fn text(&self) -> String {
        self.format_type(TypeFormat::Text, &[])
    }
    // A named instance exists before Go checks its argument count. Its
    // underlying type is unavailable if substitution cannot be completed.
    pub(super) fn invalid_underlying(&self) -> bool {
        // An unresolved name has no underlying type. Its enclosing
        // container still supports operations such as indexing and len.
        let x = self.x.unparen();
        self.invalid(true)
            || (matches!(
                x,
                Expr::Ident(_)
                    | Expr::Selector { .. }
                    | Expr::Index { .. }
                    | Expr::IndexList { .. }
                    | Expr::Star { .. }
            ) && self
                .invalid
                .is_some_and(|set| set.contains(&std::ptr::from_ref(x))))
    }

    fn invalid_type(&self) -> bool {
        if self.invalid(false) {
            return true;
        }
        // A container with an invalid component still supports len or
        // indexing, but cannot provide a type for an operator diagnostic.
        let Some(invalid) = self.invalid.filter(|set| !set.is_empty()) else {
            return false;
        };
        let mut found = false;
        crate::go::ast::inspect_exprs(self.x, &mut |x| {
            found |= invalid.contains(&std::ptr::from_ref(x));
            !found
                && matches!(
                    x,
                    Expr::ArrayType { .. }
                        | Expr::MapType { .. }
                        | Expr::ChanType { .. }
                        | Expr::Star { .. }
                        | Expr::StructType { .. }
                        | Expr::FuncType(_)
                        | Expr::InterfaceType { .. }
                        | Expr::Ellipsis { .. }
                        | Expr::Paren { .. }
                )
        });
        found
    }

    fn invalid(&self, underlying: bool) -> bool {
        if self.invalid_declaration(underlying) {
            return true;
        }
        // An alias inherits the validity of the type it denotes. For an
        // operand description, also follow definitions to the underlying
        // type. Expansion stops at the first invalid declaration.
        if self.invalid.is_some_and(|invalid| !invalid.is_empty()) {
            let resolved = self.expand(!underlying);
            return !std::ptr::eq(self.x, resolved.x) && resolved.invalid_declaration(underlying);
        }
        false
    }

    fn invalid_declaration(&self, underlying: bool) -> bool {
        let (base, args) = application(self.x.unparen());
        // A qualified type requires a package name. A local binding in
        // its place was diagnosed when resolving the declaration.
        if self.signature.is_none()
            && matches!(base, Expr::Selector { x, .. } if self.binding(x).is_some())
        {
            return true;
        }
        let local = self.binding(base.unparen());
        let spec = if let Some(spec) = local.and_then(|b| b.type_spec) {
            if local.is_some_and(|b| b.typ.is_none()) {
                return underlying
                    || matches!(spec, Spec::Type { assign, .. } if *assign != token::NO_POS);
            }
            spec
        } else {
            let Some((pkg, name)) = self.named() else {
                return false;
            };
            let Some((_, spec)) = pkg.type_spec(name) else {
                return false;
            };
            spec
        };
        let Spec::Type {
            type_params,
            typ,
            assign,
            ..
        } = spec
        else {
            return false;
        };
        if (underlying || args.is_empty())
            && type_params.as_ref().map_or(0, FieldList::num_fields) != args.len()
        {
            return true;
        }
        if !self
            .invalid
            .is_some_and(|invalid| invalid.contains(&std::ptr::from_ref(typ)))
        {
            return false;
        }
        // A defined type retains its identity when its underlying type
        // is invalid. A direct declaration cycle instead invalidates the
        // name at which resolution re-entered the cycle (go/types.objDecl).
        underlying
            || *assign != token::NO_POS
            || matches!(typ, Expr::Ident(_))
                && self
                    .at(typ)
                    .underlying()
                    .named()
                    .and_then(|(pkg, name)| pkg.type_spec(name))
                    .is_some_and(|(_, root)| std::ptr::eq(root, spec))
    }

    fn imported_constraint(&self) -> bool {
        if self
            .expand(true)
            .named()
            .is_some_and(|(pkg, _)| !std::ptr::eq(pkg, self.pkg))
            && self.underlying().interface()
        {
            let set = self.set();
            return set.terms.is_some() || set.comparable;
        }
        false
    }

    // go/types uses the underlying pointer for the check but names
    // the declared type in assignment, method and selector errors.
    fn interface_pointer_error(&self) -> Option<String> {
        let base = self.underlying();
        let Expr::Star { x, .. } = base.x else {
            return None;
        };
        let element = base.at(x).underlying();
        let kind = if element.bound().is_some() {
            "type parameter"
        } else if element.interface() {
            "interface"
        } else {
            return None;
        };
        Some(format!(
            "type {} is pointer to {kind}, not {kind}",
            self.text()
        ))
    }

    fn interface(&self) -> bool {
        // A method expression retains its receiver's syntax for name lookup.
        // Its type is the method signature, even for an interface receiver.
        if self.signature.is_some() || self.bound().is_some() {
            return false;
        }
        matches!(self.x, Expr::InterfaceType { .. })
            || matches!(self.x,Expr::Ident(n) if matches!(n.name.as_str(),"any"|"comparable"|"error") && self.named().is_none())
    }

    fn comparable(&self, strict: bool, seen: &mut BTreeSet<*const Expr>) -> bool {
        if self.signature.is_some() {
            return false;
        }
        if !seen.insert(self.x) {
            return true;
        }
        let u = self.underlying();
        let result = if let Some(b) = u.bound() {
            b.type_set(seen).strictly_comparable(seen)
        } else {
            match u.x {
                Expr::ArrayType { len, elt, .. } => {
                    len.is_some() && u.at(elt).comparable(strict, seen)
                }
                Expr::StructType { fields, .. } => fields
                    .list
                    .iter()
                    .filter_map(|f| f.typ.as_ref())
                    .all(|x| u.at(x).comparable(strict, seen)),
                Expr::MapType { .. } | Expr::FuncType(_) => false,
                _ if u.interface() => !strict,
                _ => true,
            }
        };
        seen.remove(&std::ptr::from_ref(self.x));
        result
    }
}

struct Derived<'a> {
    pos: token::Pos,
    terms: Vec<Term<'a>>,
}

#[derive(Clone)]
struct Term<'a> {
    ty: Ty<'a>,
    tilde: bool,
}
impl Term<'_> {
    fn text(&self) -> String {
        format!(
            "{}{}",
            if self.tilde { "~" } else { "" },
            self.ty.format_type(TypeFormat::Qualified, &[])
        )
    }
    fn includes(&self, other: &Self) -> bool {
        if self.tilde {
            self.ty.key() == other.ty.underlying().key()
        } else {
            !other.tilde && self.ty.key() == other.ty.key()
        }
    }
    fn overlaps(&self, other: &Self) -> bool {
        self.includes(other) || other.includes(self)
    }
}

#[derive(Default)]
struct Set<'a> {
    // None is the universe. Some(empty) is the empty type set.
    terms: Option<Vec<Term<'a>>>,
    methods: methods::Methods<'a>,
    comparable: bool,
}

impl Set<'_> {
    fn strictly_comparable(&self, seen: &mut BTreeSet<*const Expr>) -> bool {
        self.comparable
            || self.terms.as_ref().is_some_and(|terms| {
                !terms.is_empty() && terms.iter().all(|t| t.ty.comparable(true, seen))
            })
    }

    fn intersect(&mut self, other: Self, seen: &mut BTreeSet<*const Expr>) {
        self.comparable |= other.comparable;
        self.methods.extend(other.methods);
        if let Some(right) = other.terms {
            self.terms = Some(if let Some(left) = self.terms.take() {
                let mut terms = Vec::new();
                for a in &left {
                    for b in &right {
                        if a.includes(b) {
                            terms.push(b.clone());
                        } else if b.includes(a) {
                            terms.push(a.clone());
                        }
                    }
                }
                terms
            } else {
                right
            });
        }
        if self.comparable
            && let Some(terms) = &mut self.terms
        {
            terms.retain(|t| t.ty.comparable(true, seen));
            self.comparable = false;
        }
    }
}

impl<'a> Ty<'a> {
    // Go's commonUnder permits a mix of bidirectional and restricted
    // channels only when all elements agree and the directions agree.
    fn common_under(
        &self,
        check: impl Fn(Option<(&Self, &Self)>) -> Result<(), String>,
    ) -> Result<Self, String> {
        use crate::go::ast::{RECV, SEND};
        let Some(bound) = self.bound() else {
            let u = self.underlying();
            check(Some((self, &u)))?;
            return Ok(u);
        };
        let mut common: Option<(Ty<'_>, Ty<'_>)> = None;
        for term in bound.set().terms.into_iter().flatten() {
            let t = term.ty;
            let u = t.underlying();
            check(Some((&t, &u)))?;
            if let Some((first, base)) = &common {
                if let (
                    Expr::ChanType {
                        dir: d, value: v, ..
                    },
                    Expr::ChanType {
                        dir: e, value: w, ..
                    },
                ) = (base.x, u.x)
                {
                    if base.at(v).key() != u.at(w).key() {
                        return Err(format!(
                            "channels {} and {} have different element types",
                            first.text(),
                            t.text()
                        ));
                    }
                    if d == e || *e == SEND | RECV {
                        continue;
                    }
                    if *d != SEND | RECV {
                        return Err(format!(
                            "channels {} and {} have conflicting directions",
                            first.text(),
                            t.text()
                        ));
                    }
                } else if base.key() != u.key() {
                    return Err(format!(
                        "{} and {} have different underlying types",
                        first.text(),
                        t.text()
                    ));
                } else {
                    continue;
                }
            }
            common = Some((t, u));
        }
        if let Some((_, u)) = common {
            return Ok(u);
        }
        check(None)?;
        Err("no specific type".into())
    }

    // go/types.typeset visits the underlying type of every permitted term.
    // A type parameter without specific terms cannot guarantee any shape.
    fn underlying_types(&self) -> impl Iterator<Item = Self> + '_ {
        let terms = self
            .bound()
            .and_then(|b| b.set().terms)
            .filter(|ts| !ts.is_empty());
        let ordinary = terms.is_none().then(|| self.underlying());
        ordinary
            .into_iter()
            .chain(terms.into_iter().flatten().map(|t| t.ty.underlying()))
    }

    fn set(&self) -> Set<'a> {
        self.type_set(&mut BTreeSet::new())
    }
    fn type_set(&self, seen: &mut BTreeSet<*const Expr>) -> Set<'a> {
        if let Some(result) = &self.derived {
            return Set {
                terms: Some(result.terms.clone()),
                ..Set::default()
            };
        }
        if !seen.insert(self.x) {
            return Set::default();
        }
        let u = self.underlying();
        let mut set = Set::default();
        match u.x {
            // Invalid definitions cannot contribute a term. A valid
            // interface still contributes its other methods and embeddings
            // when a component has a separate diagnostic.
            _ if u.invalid_underlying() => {}
            Expr::InterfaceType { methods, .. } => {
                for field in &methods.list {
                    let Some(t) = &field.typ else { continue };
                    if field.names.is_empty() {
                        let embedded = u.at(t).type_set(seen);
                        // Go excludes unsupported constraints from the method set.
                        if (embedded.terms.is_some() || embedded.comparable)
                            && u.file.go_minor(u.pkg).is_some_and(|v| v < 18)
                        {
                            continue;
                        }
                        set.intersect(embedded, seen);
                    } else {
                        for n in &field.names {
                            let id = methods::MethodId::new(&n.name, &u.pkg.import_path);
                            set.methods.insert(id, u.at(t));
                        }
                    }
                }
            }
            Expr::Ident(n) if n.name == "comparable" => set.comparable = true,
            Expr::Ident(n) if n.name == "any" => {}
            Expr::Ident(n) if n.name == "error" => {
                set.methods
                    .insert(methods::MethodId::Exported("Error"), u.clone());
            }
            Expr::Binary {
                x,
                y,
                op: Token::Or,
                ..
            } => {
                // go/types.computeUnionTypeSet ignores invalid terms.
                // In a union they contribute the empty set, not all types.
                let mut terms = |x| {
                    let ty = u.at(x);
                    if ty.invalid_underlying() {
                        Some(Vec::new())
                    } else {
                        ty.type_set(seen).terms
                    }
                };
                set.terms = terms(x).zip(terms(y)).map(|(mut left, right)| {
                    for t in right {
                        if left.iter().any(|a| a.includes(&t)) {
                            continue;
                        }
                        left.retain(|a| !t.includes(a));
                        left.push(t);
                    }
                    left
                });
            }
            Expr::Unary {
                x,
                op: Token::Tilde,
                ..
            } => {
                let ty = u.at(x);
                set.terms = Some(if ty.invalid_underlying() {
                    Vec::new()
                } else {
                    vec![Term { ty, tilde: true }]
                });
            }
            _ => {
                set.terms = Some(vec![Term {
                    ty: self.clone(),
                    tilde: false,
                }]);
            }
        }
        seen.remove(&std::ptr::from_ref(self.x));
        set
    }
}

pub(super) enum Check<'a> {
    Body(&'a crate::go::ast::FuncType, &'a crate::go::ast::BlockStmt),
    Assignment(&'a str, Option<&'a Expr>, &'a Expr),
    Call(&'a Expr),
    CallArgument(&'a Expr, bool),
    Conversion(&'a Expr),
    Builtin(&'a Expr, &'static str),
    BuiltinArgument(&'a Expr),
    Init(&'a Expr, Option<&'a Expr>, Token, usize),
    Expression(&'a Expr),
    Assertion(&'a Expr, Vec<String>),
    MakeSize(&'a Expr, Option<&'a Expr>),
    ArrayLength(&'a Expr),
    Literal(&'a Expr, Operands<'a>),
    Subscript(&'a Expr, Operands<'a>),
    Value(&'a Expr),
    Key(&'a Expr),
    TypeArguments(&'a Package, &'a File, &'a FieldList, &'a Expr),
    Arguments(&'a Package, &'a File, &'a FieldList, &'a [Expr]),
    Union(Vec<(token::Pos, &'a Expr, bool)>),
    Embedding(&'a Expr),
    ImportedConstraint(&'a Expr),
    Storage(*const Expr, Vec<String>),
    Error(String),
    InvalidOperand(&'a Expr, Vec<String>),
}

pub(super) struct Pending<'a> {
    bindings: Option<Bindings<'a>>,
    pub(super) guard: Option<&'a Expr>,
    pub(super) argument: Option<&'a Expr>,
    iota: usize,
    pub(super) inherited: Option<token::Pos>,
    file: &'a File,
    bounds: Rc<Bounds<'a>>,
    check: Check<'a>,
}

impl<'a> Checker<'a, '_> {
    pub(super) fn make_arity(&self, x: &'a Expr) -> Result<usize, String> {
        let mut ty = self.ty(x);
        ty.invalid = Some(&self.checks.invalid);
        let base = ty.common_under(|pair| match pair.map(|(_, u)| u.x) {
            None
            | Some(
                Expr::ArrayType { len: None, .. } | Expr::MapType { .. } | Expr::ChanType { .. },
            ) => Ok(()),
            _ => Err("type must be slice, map, or channel".into()),
        })?;
        Ok(if matches!(base.x, Expr::ArrayType { .. }) {
            2
        } else {
            1
        })
    }

    pub(super) fn parameter(&self, t: &Expr) -> bool {
        matches!(t.unparen(),Expr::Ident(n) if self.bounds.contains_key(n.name.as_str()))
    }
    pub(super) fn defer(&mut self, check: Check<'a>) {
        self.delayed.push(self.pending(check));
    }
    pub(super) fn pending(&self, check: Check<'a>) -> Pending<'a> {
        Pending {
            bindings: if matches!(check, Check::Body(..)) {
                None
            } else {
                self.bindings.clone()
            },
            guard: None,
            argument: None,
            iota: self.iota.unwrap_or_default(),
            inherited: self.inherited,
            file: self.file,
            bounds: self.bounds.clone(),
            check,
        }
    }
    pub(super) fn var_type(&mut self, t: &'a Expr) {
        let before = self.errors.len();
        self.typ(t);
        if before == self.errors.len() {
            self.defer(Check::Value(t));
        }
    }
}

struct Context<'a> {
    bindings: Option<Bindings<'a>>,
    iota: usize,
    inherited: Option<token::Pos>,
    e: &'a Extractor<'a>,
    pkg: &'a Package,
    file: &'a File,
    bounds: Rc<Bounds<'a>>,
    invalid: &'a BTreeSet<*const Expr>,
    errors: &'a mut Vec<String>,
}
impl<'a> Pending<'a> {
    // A recursive array or struct still has a usable type until its
    // deferred validType check. Drop the task for every valid declaration.
    pub(super) fn prepare_storage(
        &mut self,
        storage: &mut super::super::cycles::StorageErrors,
    ) -> bool {
        let Check::Storage(root, _) = self.check else {
            return true;
        };
        let Some((invalid, errors)) = storage.remove(&root) else {
            return false;
        };
        self.check = Check::Storage(invalid, errors);
        true
    }

    pub(super) fn deferred(&self) -> bool {
        matches!(
            self.check,
            Check::Body(..)
                | Check::Value(_)
                | Check::Key(_)
                | Check::TypeArguments(..)
                | Check::Arguments(..)
                | Check::Union(_)
                | Check::Embedding(_)
                | Check::ImportedConstraint(_)
                | Check::Storage(..)
        )
    }

    pub(super) fn run(
        self,
        e: &Extractor,
        pkg: &Package,
        invalid: &mut BTreeSet<*const Expr>,
        unused_args: &mut BTreeSet<*const Expr>,
        errors: &mut Vec<String>,
        delayed: Option<&mut Vec<Pending<'a>>>,
    ) {
        if self
            .guard
            .is_some_and(|x| invalid.contains(&std::ptr::from_ref(x)))
        {
            if let Check::Expression(x) | Check::Subscript(x, _) | Check::Assertion(x, _) =
                self.check
            {
                invalid.insert(std::ptr::from_ref(x));
            }
            return;
        }
        // Preserve the enclosing scope for closures in composite elements.
        // An invalid callee discards its guarded operands before this point.
        if matches!(self.check, Check::Body(..) | Check::TypeArguments(..))
            && let Some(queue) = delayed
        {
            queue.push(self);
            return;
        }
        let before = errors.len();
        let mut c = Context {
            bindings: self.bindings,
            iota: self.iota,
            inherited: self.inherited,
            e,
            pkg,
            file: self.file,
            bounds: self.bounds,
            invalid,
            errors,
        };
        match self.check {
            Check::ArrayLength(len) => {
                c.array_length(len);
                if c.errors.len() > before || c.has_invalid_operand(len) {
                    invalid.insert(std::ptr::from_ref(len));
                }
            }
            Check::Literal(root, operands) | Check::Subscript(root, operands) => {
                let mut state = Inputs {
                    root,
                    operands,
                    delayed,
                    invalid: c.invalid.clone(),
                    unused: unused_args,
                };
                match root {
                    Expr::CompositeLit { typ: Some(t), .. } => {
                        c.literal_elements(&mut state, &c.ty(t), root);
                    }
                    Expr::Slice { .. } | Expr::Index { .. } | Expr::IndexList { .. } => {
                        if !c.subscript(root, &mut state) {
                            state.invalid.insert(std::ptr::from_ref(root));
                        }
                    }
                    _ => unreachable!(),
                }
                *invalid = state.invalid;
            }
            Check::Body(typ, body) => c.function_body(typ, body),
            Check::Assignment(name, target, x) => c.assignment(name, target, x),
            Check::Call(t) => {
                if !c.invalid.contains(&std::ptr::from_ref(t)) {
                    c.call(t);
                }
            }
            Check::CallArgument(x, sole) => {
                if let Some(msg) = c.call_argument_error(x, sole) {
                    errors.push(msg);
                    invalid.insert(std::ptr::from_ref(x.unparen()));
                }
            }
            Check::Init(t, target, tok, count) => {
                c.init(t, target, tok, count);
                // Only an explicit constant type survives a failed initializer.
                if tok == token::Token::Const
                    && target.is_none()
                    && (c.errors.len() > before || c.has_invalid_operand(t))
                {
                    invalid.insert(std::ptr::from_ref(t));
                }
            }
            Check::BuiltinArgument(x) => {
                if let Some(msg) = c.builtin_argument_error(x) {
                    errors.push(msg);
                    invalid.insert(std::ptr::from_ref(x));
                }
            }
            Check::Conversion(t) | Check::Builtin(t, _) => {
                if c.has_invalid_operand(t) {
                    invalid.insert(std::ptr::from_ref(t));
                    return;
                }
                if let Check::Builtin(_, usage) = self.check {
                    if !c.builtin(t, usage) {
                        invalid.insert(std::ptr::from_ref(t));
                    }
                } else if !c.conversion(t) {
                    invalid.insert(std::ptr::from_ref(t));
                }
            }
            Check::Expression(t) => {
                let mut valid = match t {
                    Expr::Selector { x, .. } => {
                        if c.has_invalid_operand(x) {
                            false
                        } else if let Some((pos, msg)) = infer::selector_error(&c.ty(x), t) {
                            c.error(pos, msg);
                            false
                        } else {
                            true
                        }
                    }
                    Expr::BasicLit(_) => true,
                    Expr::Binary { .. } => c.binary(t),
                    Expr::Unary { .. } | Expr::Star { .. } => c.unary(t),
                    Expr::Call { args, .. } => {
                        let callable = c.callee(t);
                        if !callable {
                            unused_args.extend(args.iter().map(std::ptr::from_ref));
                        }
                        callable
                    }
                    _ => unreachable!("unexpected expression check"),
                };
                if valid
                    && matches!(
                        t,
                        Expr::Binary { .. } | Expr::Unary { .. } | Expr::BasicLit(_)
                    )
                    && let Err(err) = c.e.is_constant(&c.ty(t), c.inherited, t)
                {
                    // Report failed constant operations before the enclosing
                    // call checks its arguments. Precision loss alone leaves
                    // the type usable, unlike division by zero or typed overflow.
                    if let Some(msg) = err.diagnostic {
                        c.errors.push(msg);
                        valid = false;
                    } else if let Some((origin, msg)) = err.overflow
                        && std::ptr::eq(origin, t)
                    {
                        c.errors.push(msg);
                    }
                }
                if !valid {
                    invalid.insert(std::ptr::from_ref(t));
                }
            }
            Check::Assertion(t, type_errors) => {
                if !c.assertion(t, type_errors) {
                    invalid.insert(std::ptr::from_ref(t));
                }
            }
            Check::MakeSize(size, length) => c.make_size(size, length),
            Check::Value(t) => c.value(t),
            Check::Key(t) => c.map_key(t),
            Check::TypeArguments(pkg, owner, list, t) => {
                let (base, args) = application(t);
                let want = list.num_fields();
                let got = args.len();
                if got == want {
                    c.verify(pkg, owner, list, args);
                } else {
                    let reason = if got < want { "not enough" } else { "too many" };
                    let name = crate::getgo::check::embedded(base)
                        .map_or_else(|| c.file.text(base), |n| n.name.as_str());
                    c.error(
                        base.pos(),
                        format!("{reason} type arguments for type {name}: have {got}, want {want}"),
                    );
                }
            }
            Check::Arguments(p, f, l, a) => c.verify(p, f, l, a),
            Check::Union(terms) => c.validate_union(terms),
            Check::Embedding(t) => c.embedding(t),
            Check::ImportedConstraint(t) => {
                let ty = c.ty(t);
                if ty.imported_constraint() {
                    c.error(
                        t.pos(),
                        format!(
                            "using type constraint {} requires go1.18 or later",
                            ty.text()
                        ),
                    );
                }
            }
            Check::Storage(invalid_type, messages) => {
                invalid.insert(invalid_type);
                errors.extend(messages);
            }
            Check::Error(msg) => c.errors.push(msg),
            Check::InvalidOperand(operand, messages) => {
                // A failed operand has no type for the enclosing call or initializer.
                // Apply this per declaration because inherited constants share the AST.
                invalid.insert(std::ptr::from_ref(operand));
                errors.extend(messages);
            }
        }
    }
}

impl<'a> Context<'a> {
    fn bound_constant(&self, bound: Bound, x: &Expr) -> Result<Option<u64>, ConstantError> {
        self.e
            .bound_constant(bound, &self.ty(x), self.iota, self.inherited, x)
    }

    fn error(&mut self, pos: token::Pos, msg: impl std::fmt::Display) {
        self.errors.push(self.diagnostic(pos, msg));
    }

    fn diagnostic(&self, pos: token::Pos, msg: impl std::fmt::Display) -> String {
        format!(
            "{}: {msg}",
            self.file.positions.position(self.inherited.unwrap_or(pos))
        )
    }
    fn ty<'s>(&self, x: &'s Expr) -> Ty<'s>
    where
        'a: 's,
    {
        Ty {
            bindings: self.bindings.clone(),
            bounds: self.bounds.clone(),
            iota: self.iota,
            ..Ty::new(self.e, self.pkg, self.file, x, Some(self.invalid))
        }
    }

    fn value(&mut self, t: &Expr) {
        let ty = self.ty(t);
        if !ty.underlying().interface() {
            return;
        }
        let set = ty.set();
        let cause = if set.comparable {
            "is (or embeds) comparable"
        } else if set.terms.is_some() {
            "contains type constraints"
        } else {
            return;
        };
        self.error(
            t.pos(),
            format!(
                "cannot use type {} outside a type constraint: interface {cause}",
                ty.text()
            ),
        );
    }

    fn map_key(&mut self, key: &Expr) {
        let ty = self.ty(key);
        if !ty.comparable(false, &mut BTreeSet::new()) {
            let hint = if ty.bound().is_some() {
                " (missing comparable constraint)"
            } else {
                ""
            };
            self.error(
                key.pos(),
                format!("invalid map key type {}{hint}", ty.text()),
            );
        }
    }

    fn verify(&mut self, pkg: &Package, file: &File, list: &FieldList, args: &[Expr]) {
        // Substitute all arguments together. A constraint can refer to a
        // parameter declared later in the same list.
        let bindings = Rc::new(
            parameters(list)
                .zip(args)
                .map(|((n, _), x)| (n, self.ty(x)))
                .collect(),
        );
        for ((_, x), arg) in parameters(list).zip(args) {
            let actual = self.ty(arg);
            let mut required = actual.rebind(pkg, file, x);
            required.args = Rc::clone(&bindings);
            required.bindings.clone_from(&self.bindings);
            if actual.invalid_underlying() || required.invalid_underlying() {
                continue;
            }
            if let Some(msg) = actual.failure(&required) {
                self.error(arg.pos(), msg);
                break;
            }
        }
    }
}

impl Ty<'_> {
    fn mentions(&self, actual: &Self) -> bool {
        match self.x {
            Expr::InterfaceType { methods, .. } => methods
                .list
                .iter()
                .filter(|f| f.names.is_empty())
                .filter_map(|f| f.typ.as_ref())
                .any(|x| self.at(x).mentions(actual)),
            Expr::Binary { x, y, .. } => self.at(x).mentions(actual) || self.at(y).mentions(actual),
            Expr::Unary { x, .. } => self.at(x).mentions(actual),
            _ => self.key() == actual.key(),
        }
    }

    fn failure(&self, bound: &Self) -> Option<String> {
        self.mismatch(bound, "satisfy")
    }

    fn mismatch(&self, bound: &Self, verb: &str) -> Option<String> {
        // go/types.implements accepts invalid underlying types to avoid
        // cascading method-set diagnostics.
        if self.invalid_underlying() || bound.invalid_underlying() {
            return None;
        }
        let base = self.underlying();
        if let Expr::Star { x, .. } = base.x
            && base.at(x).invalid_underlying()
        {
            return None;
        }
        let required = bound.set();
        if required.terms.is_none() && required.methods.is_empty() && !required.comparable {
            return None;
        }
        let actual = self
            .bound()
            .map(|b| b.set())
            .or_else(|| base.interface().then(|| self.set()));
        if actual
            .as_ref()
            .is_some_and(|s| s.terms.as_ref().is_some_and(Vec::is_empty))
        {
            return None;
        }
        if required.terms.as_ref().is_some_and(Vec::is_empty) {
            return Some(format!("cannot satisfy {} (empty type set)", bound.text()));
        }
        let message = || format!("{} does not {verb} {}", self.text(), bound.text());
        if !required.methods.is_empty() {
            let missing = match &actual {
                Some(set) => methods::missing_in_set(&set.methods, &required.methods),
                None => methods::missing(self, &required.methods),
            };
            if let Some(reason) = missing {
                return Some(format!("{} {reason}", message()));
            }
        }
        if let Some(terms) = &required.terms {
            let accepts = |v: &Term| terms.iter().any(|t| t.includes(v));
            if let Some(set) = actual {
                if !set.terms.is_some_and(|ts| ts.iter().all(accepts)) {
                    return Some(message());
                }
            } else if !accepts(&Term {
                ty: self.clone(),
                tilde: false,
            }) {
                let v = self.text();
                let b = bound.text();
                let underlying = self.underlying().key();
                let detail = if let Some(alt) = terms.iter().find(|t| {
                    !t.tilde && t.ty.key() == underlying && t.ty.underlying().key() == underlying
                }) {
                    format!("possibly missing ~ for {} in {b}", alt.ty.text())
                } else if bound.underlying().interface() && bound.underlying().mentions(self) {
                    format!("{b} mentions {v}, but {v} is not in the type set of {b}")
                } else {
                    // An unnamed term containing an unresolved type would
                    // print "invalid type", which Go omits after an error.
                    if terms.iter().any(|t| t.ty.invalid_type()) {
                        return None;
                    }
                    let options = terms.iter().map(Term::text).collect::<Vec<_>>().join(" | ");
                    format!("{v} missing in {options}")
                };
                return Some(format!("{} ({detail})", message()));
            }
        }
        if !required.comparable || self.comparable(true, &mut BTreeSet::new()) {
            return None;
        }
        // Go 1.20 permits comparable interface values and aggregates
        // containing them to satisfy (but not implement) comparable.
        if verb == "satisfy" && self.comparable(false, &mut BTreeSet::new()) {
            return self.file.version_error(
                self.pkg,
                20,
                format_args!("{} to satisfy comparable", self.text()),
            );
        }
        Some(format!("{} does not {verb} comparable", self.text()))
    }
}
