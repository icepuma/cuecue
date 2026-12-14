//! Package and file scopes, matching go/types.collectObjects. Collect names
//! before checking references so later declarations are visible in every file.
mod cycles;
mod initializers;
mod types;
// Go's types.TypeString marks parameters that shadow a universe object.
pub(super) fn parameter_annotation(e: &Extractor<'_>, name: &str) -> Option<String> {
    initializers::predeclared(e, name).then(|| format!("{name}/* type parameter */"))
}
pub(super) use types::{Binding, Bindings, Ty, is_type, render_constraint};

use super::{
    BTreeMap, BTreeSet, Decl, Expr, Extractor, FieldList, File, Package, Spec, ast, exported, token,
};
use ast::{FuncType, Ident};
use token::{Position, Token};

pub(super) fn basic_type(name: &str) -> Option<&'static Expr> {
    static TYPES: std::sync::LazyLock<[Expr; 13]> = std::sync::LazyLock::new(|| {
        [
            "int",
            "rune",
            "float64",
            "complex128",
            "float32",
            "complex64",
            "string",
            "bool",
            "nil",
            "byte",
            "uintptr",
            "uint",
            "unsafe.Pointer",
        ]
        .map(|s| {
            Expr::Ident(Ident {
                name_pos: token::NO_POS,
                name: s.into(),
            })
        })
    });
    TYPES
        .iter()
        .find(|x| matches!(x,Expr::Ident(n) if n.name==name))
}

// The compiler supplies these names. unsafe.go only documents them.
const UNSAFE_MEMBERS: &[&str] = &[
    "Add",
    "Alignof",
    "Offsetof",
    "Pointer",
    "Sizeof",
    "Slice",
    "SliceData",
    "String",
    "StringData",
];

pub(super) fn package_names(decl: &Decl) -> impl Iterator<Item = &Ident> {
    let (function, specs) = match decl {
        Decl::Func {
            recv: None, name, ..
        } if name.name != "init" => (Some(name), &[][..]),
        Decl::Gen { specs, .. } => (None, specs.as_slice()),
        _ => (None, &[][..]),
    };
    function
        .into_iter()
        .chain(specs.iter().flat_map(|spec| match spec {
            Spec::Type { name, .. } => std::slice::from_ref(name),
            Spec::Value { names, .. } => names.as_slice(),
            Spec::Import { .. } => &[],
        }))
        .filter(|n| n.name != "_")
}

pub(super) fn components(list: &FieldList) -> impl Iterator<Item = &Expr> {
    list.list.iter().flat_map(|f| {
        f.typ
            .iter()
            .flat_map(|t| std::iter::repeat_n(t, f.names.len().max(1)))
    })
}

pub(super) fn application(x: &Expr) -> (&Expr, &[Expr]) {
    match x {
        Expr::Index { x, index, .. } => (x, std::slice::from_ref(index.as_ref())),
        Expr::IndexList { x, indices, .. } => (x, indices),
        _ => (x, &[]),
    }
}

pub(super) fn embedded(x: &Expr) -> Option<&Ident> {
    match x.unparen() {
        Expr::Star { x, .. } | Expr::Index { x, .. } | Expr::IndexList { x, .. } => embedded(x),
        Expr::Ident(n) | Expr::Selector { sel: n, .. } => Some(n),
        _ => None,
    }
}

type Names<'a> = BTreeMap<&'a str, Position>;

fn declare<'a>(names: &mut Names<'a>, name: &'a str, pos: Position, errors: &mut Vec<String>) {
    if name == "_" {
        return;
    }
    if let Some(old) = names.get(name) {
        errors.push(format!(
            "{pos}: {name} redeclared in this block\n{old}: \tother declaration of {name}"
        ));
    } else {
        names.insert(name, pos);
    }
}

fn special(pkg: &Package, name: &str) -> bool {
    name == "init" || (pkg.name == "main" && name == "main")
}

impl Extractor<'_> {
    pub(super) fn check_declarations(&self) -> Result<(), String> {
        let mut errors = Vec::new();
        for pkg in self
            .packages
            .values()
            .filter(|p| !p.standard || !p.dep_only)
        {
            self.check_scopes(pkg, &mut errors);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    fn check_scopes(&self, pkg: &Package, errors: &mut Vec<String>) {
        let mut package = Names::new();
        let mut imports = Vec::new();
        for file in &pkg.files {
            let mut local = Names::new();
            for (p, alias, path) in &file.import_specs {
                let Some(dep) = self.packages.get(path) else {
                    continue;
                };
                let pos = file.positions.position(*p);
                let alias = alias.as_str();
                match alias {
                    "init" => errors.push(format!(
                        "{pos}: cannot import package as init - init must be a func"
                    )),
                    "_" => {}
                    "." => {
                        if path == "unsafe" {
                            for &name in UNSAFE_MEMBERS {
                                declare(&mut local, name, pos.clone(), errors);
                                imports.push((name, None, dep, "dot-import"));
                            }
                        }
                        for src in &dep.files {
                            for n in src
                                .ast
                                .decls
                                .iter()
                                .flat_map(package_names)
                                .filter(|n| exported(&n.name))
                            {
                                let location = src.positions.position(n.pos());
                                if local.contains_key(n.name.as_str()) {
                                    declare(&mut local, &n.name, pos.clone(), errors);
                                } else {
                                    local.insert(&n.name, location.clone());
                                    imports.push((
                                        n.name.as_str(),
                                        Some(location),
                                        dep,
                                        "dot-import",
                                    ));
                                }
                            }
                        }
                    }
                    _ => {
                        declare(&mut local, alias, pos.clone(), errors);
                        imports.push((alias, Some(pos), dep, "import"));
                    }
                }
            }
            for decl in &file.ast.decls {
                for n in package_names(decl) {
                    let pos = file.positions.position(n.pos());
                    if special(pkg, &n.name) && !matches!(decl, Decl::Func { .. }) {
                        errors.push(format!("{pos}: cannot declare {} - must be func", n.name));
                    } else {
                        declare(&mut package, &n.name, pos, errors);
                    }
                }
                match decl {
                    Decl::Gen {
                        tok: tok @ (Token::Const | Token::Var),
                        specs,
                        ..
                    } => file.arity(self, pkg, *tok, specs, errors),
                    Decl::Func {
                        recv: None,
                        name,
                        typ,
                        body,
                        ..
                    } if special(pkg, &name.name) => {
                        let pos = file.positions.position(name.pos());
                        if let Some(param) = typ.type_params.as_ref().and_then(|p| p.list.first()) {
                            errors.push(format!(
                                "{}: func {} must have no type parameters",
                                file.positions.position(param.pos()),
                                name.name
                            ));
                        }
                        if typ.params.num_fields() != 0 || typ.results.is_some() {
                            errors.push(format!(
                                "{pos}: func {} must have no arguments and no return values",
                                name.name
                            ));
                        }
                        if name.name == "init" && body.is_none() {
                            errors.push(format!("{pos}: func init must have a body"));
                        }
                    }
                    Decl::Func { recv, typ, .. } => {
                        if let Some(first) = typ.type_params.as_ref().and_then(|p| p.list.first()) {
                            let (minor, what) = if recv.is_some() {
                                (27, "generic method")
                            } else {
                                (18, "type parameter")
                            };
                            if let Some(msg) = file.version_error(pkg, minor, what) {
                                errors.push(format!(
                                    "{}: {msg}",
                                    file.positions.position(first.pos())
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for (alias, old, dep, kind) in imports {
            if let Some(pos) = package.get(alias) {
                let mut message = format!(
                    "{pos}: {alias} already declared through {kind} of package {} (\"{}\")",
                    dep.name, dep.import_path
                );
                if let Some(old) = old {
                    use std::fmt::Write as _;
                    let _ = write!(message, "\n{old}: \tother declaration of {alias}");
                }
                errors.push(message);
            }
        }
        members(pkg, errors);
        let checks = types::check(self, pkg, errors, &package);
        initializers::check(self, pkg, &checks, &package, errors);
    }
}

impl File {
    fn version_error(
        &self,
        pkg: &Package,
        minor: u32,
        feature: impl std::fmt::Display,
    ) -> Option<String> {
        self.go_minor(pkg)
            .is_some_and(|v| v < minor)
            .then(|| format!("{feature} requires go1.{minor} or later"))
    }

    pub(super) fn unsafe_member<'a>(&self, x: &'a Expr) -> Option<&'a str> {
        let (alias, name) = match x.unparen() {
            Expr::Selector { x, sel } => {
                let Expr::Ident(id) = x.as_ref() else {
                    return None;
                };
                (id.name.as_str(), sel.name.as_str())
            }
            Expr::Ident(id) => (".", id.name.as_str()),
            _ => return None,
        };
        if !UNSAFE_MEMBERS.contains(&name) {
            return None;
        }
        // There can be several dot imports in one file.
        self.import_specs
            .iter()
            .any(|(_, a, path)| a == alias && path == "unsafe")
            .then_some(name)
    }

    pub(super) fn unsafe_builtin<'a>(&self, fun: &'a Expr) -> Option<&'a str> {
        self.unsafe_member(fun).filter(|name| *name != "Pointer")
    }

    fn unknown_unsafe_member(&self, x: &Expr, name: &str) -> String {
        let hint = UNSAFE_MEMBERS
            .iter()
            .find(|other| other.eq_ignore_ascii_case(name))
            .map_or_else(String::new, |other| format!(" (but have {other})"));
        format!("undefined: {}{hint}", self.expression(x))
    }

    fn dot_imports<'a>(&self, e: &'a Extractor<'_>) -> Vec<&'a Package> {
        self.import_specs
            .iter()
            .filter(|(_, name, _)| name == ".")
            .filter_map(|(_, _, path)| e.packages.get(path))
            .collect()
    }
    // go/types.WriteExpr abbreviates composite and function literals.
    pub(super) fn operand_text(&self, x: &Expr) -> String {
        let text = |x: &Expr| self.operand_text(x);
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
            Expr::StructType { .. } | Expr::InterfaceType { .. } | Expr::FuncType(_) => {
                self.type_expression(x)
            }
            Expr::CompositeLit {
                typ: Some(t), elts, ..
            } => {
                let body = if elts.is_empty() { "" } else { "…" };
                format!("{}{{{body}}}", self.type_expression(t))
            }
            Expr::FuncLit { typ, .. } => format!(
                "({} literal)",
                self.expression(&Expr::FuncType(typ.clone()))
            ),
            Expr::Paren { x, .. } => format!("({})", text(x)),
            Expr::Selector { x, sel } => format!("{}.{}", text(x), sel.name),
            Expr::TypeAssert {
                x, typ: Some(t), ..
            } => format!("{}.({})", text(x), self.type_expression(t)),
            Expr::Binary { x, op, y, .. } => format!("{} {} {}", text(x), op.as_str(), text(y)),
            Expr::Unary { op, x, .. } => format!("{}{}", op.as_str(), text(x)),
            Expr::Star { x, .. } => format!("*{}", text(x)),
            Expr::Index { x, index, .. } => format!("{}[{}]", text(x), text(index)),
            Expr::Slice {
                x, low, high, max, ..
            } => {
                let low = low.as_deref().map_or_else(String::new, text);
                let high = high.as_deref().map_or_else(String::new, text);
                let max = max
                    .as_deref()
                    .map_or_else(String::new, |m| format!(":{}", text(m)));
                format!("{}[{low}:{high}{max}]", text(x))
            }
            _ => self.expression(x),
        }
    }

    pub(super) fn expression(&self, x: &Expr) -> String {
        use crate::go::printer;
        let bytes = printer::fprint(
            printer::Config {
                mode: printer::USE_SPACES,
                tabwidth: 8,
                indent: 0,
            },
            &self.positions,
            &self.ast.comments,
            printer::Node::Expr(x),
        );
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn arity(
        &self,
        e: &Extractor<'_>,
        pkg: &Package,
        tok: Token,
        specs: &[Spec],
        errors: &mut Vec<String>,
    ) {
        if tok == Token::Const {
            for (spec, init) in const_specs(specs) {
                self.check_arity(spec, Some(init), errors);
            }
            return;
        }
        for spec in specs {
            if let Spec::Value { names, values, .. } = spec
                && self.check_arity(spec, None, errors)
            {
                for value in values {
                    self.assignment(
                        e,
                        pkg,
                        value,
                        if values.len() == 1 { names.len() } else { 1 },
                        errors,
                    );
                }
            }
        }
    }

    // go/types.arityMatch runs before checking each local declaration, but
    // before checking any initializers at package scope.
    fn check_arity(&self, spec: &Spec, init: Option<&Spec>, errors: &mut Vec<String>) -> bool {
        let Spec::Value {
            names, typ, values, ..
        } = spec
        else {
            return false;
        };
        let n = names.len();
        let pos = self.positions.position(spec.pos());
        let r = match init {
            Some(Spec::Value { values, .. }) => values.len(),
            _ => values.len(),
        };
        if init.is_none() && r == 0 {
            if typ.is_some() {
                return true;
            }
            errors.push(format!("{pos}: missing type or init expr"));
        } else if let Some(x) = values.get(n) {
            errors.push(format!(
                "{}: extra init expr {}",
                self.positions.position(x.pos()),
                self.expression(x)
            ));
        } else if n < r {
            let origin = self.positions.position(init.unwrap_or(spec).pos());
            errors.push(format!("{pos}: extra init expr at {origin}"));
        } else if n > r && (init.is_some() || r != 1) {
            let missing = &names[r];
            errors.push(format!(
                "{}: missing init expr for {}",
                self.positions.position(missing.pos()),
                missing.name
            ));
        } else {
            return true;
        }
        false
    }
}

// go/types.walkDecl uses the last explicit constant specification for
// omitted initializers. An initial omission has no expressions to inherit.
fn const_specs(specs: &[Spec]) -> impl Iterator<Item = (&Spec, &Spec)> {
    let mut last = None;
    specs.iter().filter_map(move |spec| {
        let Spec::Value { typ, values, .. } = spec else {
            return None;
        };
        if typ.is_some() || !values.is_empty() {
            last = Some(spec);
        }
        Some((spec, last.unwrap_or(spec)))
    })
}

fn field_names(fields: &FieldList, interface: bool) -> impl Iterator<Item = (&Ident, &Expr)> {
    fields.list.iter().flat_map(move |f| {
        let embedded = if !interface && f.names.is_empty() {
            f.typ.as_ref().and_then(embedded)
        } else {
            None
        };
        f.names
            .iter()
            .chain(embedded)
            .filter_map(|id| Some((id, f.typ.as_ref()?)))
    })
}

fn parameters(file: &File, recv: Option<&FieldList>, typ: &FuncType, errors: &mut Vec<String>) {
    let mut names = Names::new();
    if let Some(fields) = recv {
        if fields.list.is_empty() {
            errors.push(format!(
                "{}: method has no receiver",
                file.positions.position(fields.pos())
            ));
        }
        if let Some(second) = fields
            .list
            .first()
            .and_then(|f| f.names.get(1))
            .map(Ident::pos)
            .or_else(|| fields.list.get(1).map(ast::Field::pos))
        {
            errors.push(format!(
                "{}: method has multiple receivers",
                file.positions.position(second)
            ));
        }
        if let Some(t) = fields.list.first().and_then(|f| f.typ.as_ref()) {
            let t = match t.unparen() {
                Expr::Star { x, .. } => x.unparen(),
                other => other,
            };
            let (_, args) = application(t);
            for arg in args {
                if let Expr::Ident(n) = arg {
                    declare(
                        &mut names,
                        &n.name,
                        file.positions.position(n.pos()),
                        errors,
                    );
                }
            }
        }
    }
    for list in typ
        .type_params
        .iter()
        .chain(recv)
        .chain([&typ.params])
        .chain(&typ.results)
    {
        for n in list.list.iter().flat_map(|f| &f.names) {
            declare(
                &mut names,
                &n.name,
                file.positions.position(n.pos()),
                errors,
            );
        }
    }
}

fn nested(file: &File, x: &Expr, errors: &mut Vec<String>) {
    ast::inspect_exprs(x, &mut |expr| {
        let fields = match expr {
            Expr::StructType { fields, .. } => fields,
            Expr::InterfaceType { methods, .. } => methods,
            Expr::FuncType(typ) | Expr::FuncLit { typ, .. } => {
                parameters(file, None, typ, errors);
                return true;
            }
            _ => return true,
        };
        let interface = matches!(expr, Expr::InterfaceType { .. });
        let mut names = Names::new();
        for (id, _) in field_names(fields, interface) {
            let name = id.name.as_str();
            let pos = file.positions.position(id.pos());
            if name == "_" {
                if interface {
                    errors.push(format!("{pos}: methods must have a unique non-blank name"));
                }
            } else if let Some(old) = names.get(name) {
                if interface {
                    errors.push(format!("{pos}: duplicate method {name}\n{old}: \tother declaration of method {name}"));
                } else {
                    errors.push(format!(
                        "{pos}: {name} redeclared\n{old}: \tother declaration of {name}"
                    ));
                }
            } else {
                names.insert(name, pos);
            }
        }
        true
    });
}

// A method belongs to the defined receiver type, even through a pointer
// or an alias. Its underlying struct's fields share the method namespace.
fn members(pkg: &Package, errors: &mut Vec<String>) {
    let mut methods = BTreeMap::new();
    for file in &pkg.files {
        for decl in &file.ast.decls {
            match decl {
                Decl::Gen { specs, .. } => {
                    for spec in specs {
                        match spec {
                            Spec::Type {
                                type_params, typ, ..
                            } => {
                                if let Some(params) = type_params {
                                    let mut names = Names::new();
                                    for n in params.list.iter().flat_map(|f| &f.names) {
                                        declare(
                                            &mut names,
                                            &n.name,
                                            file.positions.position(n.pos()),
                                            errors,
                                        );
                                    }
                                }
                                nested(file, typ, errors);
                            }
                            Spec::Value { typ, values, .. } => {
                                for x in typ.iter().chain(values) {
                                    nested(file, x, errors);
                                }
                            }
                            Spec::Import { .. } => {}
                        }
                    }
                }
                Decl::Func {
                    recv, name, typ, ..
                } => {
                    parameters(file, recv.as_ref(), typ, errors);
                    for f in typ
                        .params
                        .list
                        .iter()
                        .chain(typ.results.iter().flat_map(|l| &l.list))
                    {
                        if let Some(t) = &f.typ {
                            nested(file, t, errors);
                        }
                    }
                    if name.name == "_" {
                        continue;
                    }
                    let Some(mut base) = recv
                        .as_ref()
                        .and_then(|r| r.list.first())
                        .and_then(|f| f.typ.as_ref())
                        .and_then(embedded)
                    else {
                        continue;
                    };
                    let mut seen = BTreeSet::new();
                    while let Some((_, rhs, true)) = pkg.decl(&base.name) {
                        if !seen.insert(&base.name) {
                            break;
                        }
                        let Some(next) = embedded(rhs) else { break };
                        base = next;
                    }
                    let key = (&base.name, &name.name);
                    let pos = file.positions.position(name.pos());
                    if let Some(old) = methods.get(&key) {
                        errors.push(format!(
                            "{pos}: method {}.{} already declared at {old}",
                            base.name, name.name
                        ));
                    } else {
                        methods.insert(key, pos);
                    }
                }
                Decl::Bad { .. } => {}
            }
        }
    }
    for ((base, name), pos) in methods {
        let mut seen = BTreeSet::new();
        let mut target = base;
        while seen.insert(target) {
            let Some((file, rhs, _)) = pkg.decl(target) else {
                break;
            };
            match rhs.unparen() {
                Expr::Ident(n) => target = &n.name,
                Expr::StructType { fields, .. } => {
                    if let Some((n, _)) = field_names(fields, false).find(|(n, _)| &n.name == name)
                    {
                        errors.push(format!("{pos}: field and method with the same name {name}\n{}: \tother declaration of {name}",file.positions.position(n.pos())));
                    }
                    break;
                }
                _ => break,
            }
        }
    }
}

impl File {
    fn assignment(
        &self,
        e: &Extractor<'_>,
        pkg: &Package,
        value: &Expr,
        n: usize,
        errors: &mut Vec<String>,
    ) {
        let pos = self.positions.position(value.pos());
        let mismatch = |rhs: &str| format!("{pos}: assignment mismatch: {n} variables but {rhs}");
        let Expr::Call { fun, .. } = value.unparen() else {
            if n == 1 {
                return;
            }
            // The type checker distinguishes map lookups from array indices.
            if matches!(value.unparen(), Expr::Index { .. } | Expr::IndexList { .. })
                || n == 2
                    && matches!(
                        value.unparen(),
                        Expr::TypeAssert { .. }
                            | Expr::Unary {
                                op: Token::Arrow,
                                ..
                            }
                    )
            {
                return;
            }
            errors.push(mismatch("1 value"));
            return;
        };
        let base = application(fun.unparen()).0.unparen();
        let sig = match base {
            Expr::FuncLit { typ, .. } => Some((self, typ.as_ref())),
            Expr::Ident(id) => types::function(pkg, &id.name),
            Expr::Selector { x, sel } => self
                .imports
                .get(self.text(x))
                .and_then(|path| e.packages.get(path))
                .and_then(|dep| types::function(dep, &sel.name)),
            _ => None,
        };
        let actual = if let Some((_, typ)) = sig {
            typ.results.as_ref().map_or(0, FieldList::num_fields)
        } else if let Expr::Ident(id) = base
            && (pkg.decl(&id.name).is_some()
                || (e.target.basic(&id.name).is_some()
                    && !pkg
                        .files
                        .iter()
                        .flat_map(|f| &f.ast.decls)
                        .flat_map(package_names)
                        .any(|n| n.name == id.name))
                || pkg.builtin(fun).is_some())
        {
            1
        } else {
            return;
        };
        if n == actual {
            return;
        }
        if actual == 0 {
            errors.push(format!(
                "{pos}: {} (no value) used as value",
                self.operand_text(value)
            ));
        } else if n == 1 {
            if let Some((owner, typ)) = sig
                && let Some(results) = &typ.results
            {
                let types = super::render::method_types(owner, results).join(", ");
                errors.push(format!(
                    "{pos}: multiple-value {} (value of type ({types})) in single-value context",
                    self.expression(value)
                ));
            }
        } else {
            let name = if let Expr::FuncLit { typ, .. } = base {
                format!(
                    "({} literal)",
                    self.expression(&Expr::FuncType(typ.clone()))
                )
            } else {
                self.expression(fun)
            };
            let suffix = if actual == 1 { "" } else { "s" };
            errors.push(mismatch(&format!("{name} returns {actual} value{suffix}")));
        }
    }
}
