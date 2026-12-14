//! Resolve names in Go type positions. An index in a value expression can
//! be an ordinary subscript, and generic functions can infer omitted arguments.
mod constraints;
mod labels;
mod operand;
use super::application;
use crate::getgo::{Decl, Expr, Extractor, FieldList, File, Package, Spec, exported, token};
use crate::go::ast::FuncType;
pub(in crate::getgo) use constraints::{Binding, Bindings, Ty, render_constraint};
pub(in crate::getgo) use operand::is_type;
use std::rc::Rc;
use token::Token;

// F[T] and F[T]()[i] have the same start position. Only the inner
// expression is a type application.
pub(super) type Applications = super::BTreeMap<*const Expr, bool>;

#[derive(Default)]
pub(super) struct Checks {
    pub(super) unused_args: super::BTreeSet<*const Expr>,
    pub(super) invalid_const: super::BTreeSet<*const Expr>,
    pub(super) invalid: super::BTreeSet<*const Expr>,
    pub(super) applications: Applications,
    // A named composite literal requires the underlying type immediately.
    pub(super) literal_types: super::BTreeMap<*const Expr, Vec<(*const Expr, String)>>,
    aliases: super::BTreeSet<*const Expr>,
    checked_values: super::BTreeSet<*const super::Ident>,
    package_complete: bool,
    // A reference may be evaluated again while resolving a cycle.
    // Report argument errors after its missing callee on each visit.
    pub(super) argument_errors: super::BTreeMap<(*const Expr, Option<token::Pos>), Vec<String>>,
}

pub(super) fn check(
    e: &Extractor<'_>,
    pkg: &Package,
    errors: &mut Vec<String>,
    names: &super::Names<'_>,
) {
    let mut checks = Checks::default();
    let mut delayed = Vec::new();
    // go/types checks type declarations first. A bound can require a
    // package constant before its declaration is visited in source order.
    let mut cycles = super::BTreeSet::new();
    for types in [true, false] {
        for file in &pkg.files {
            let mut c = Checker {
                defining: None,
                locals: &[],
                bindings: None,
                e,
                pkg,
                file,
                dots: file.dot_imports(e),
                checks: &mut checks,
                names,
                bounds: Rc::default(),
                errors,
                delayed: &mut delayed,
                iota: None,
                in_argument: false,
                inherited: None,
            };
            for decl in &file.ast.decls {
                if matches!(
                    decl,
                    Decl::Gen {
                        tok: Token::Type,
                        ..
                    }
                ) != types
                {
                    continue;
                }
                match decl {
                    Decl::Gen { tok, specs, .. } => c.package_specs(*tok, specs),
                    Decl::Func {
                        recv,
                        name,
                        typ,
                        body,
                        ..
                    } => {
                        c.bounds = Rc::default();
                        if let Some(recv) = recv
                            && let Some(t) = recv.list.first().and_then(|f| f.typ.as_ref())
                        {
                            c.receiver(t);
                        }
                        c.parameters(typ.type_params.as_ref());
                        c.signature(typ);
                        // go/types.funcDecl checks the declaration's own type
                        // parameters, even when function bodies are ignored.
                        if body.is_none()
                            && typ.type_params.as_ref().is_some_and(|p| p.num_fields() > 0)
                        {
                            c.error(name.pos(), "generic function is missing function body");
                        }
                    }
                    Decl::Bad { .. } => {}
                }
            }
        }
        if types {
            super::cycles::check_bounds(pkg, &mut checks, errors);
        } else {
            super::initializers::mark_cycles(pkg, &mut checks);
        }
        run_checks(
            e,
            pkg,
            &mut checks,
            &cycles,
            delayed.extract_if(.., |t| !t.deferred() || !types && t.argument.is_some()),
            errors,
        );
        if types {
            let mut storage;
            (cycles, storage) = super::cycles::check_declarations(pkg, &checks, errors);
            delayed.retain_mut(|task| task.prepare_storage(&mut storage));
            checks.invalid.extend(&cycles);
        }
    }
    let init_cycles = super::initializers::check(e, pkg, &checks, names, errors);
    run_checks(e, pkg, &mut checks, &cycles, delayed, errors);
    errors.extend(init_cycles);
}

fn run_checks<'a>(
    e: &Extractor<'_>,
    pkg: &Package,
    checks: &mut Checks,
    cycles: &super::BTreeSet<*const Expr>,
    tasks: impl IntoIterator<Item = constraints::Pending<'a>>,
    errors: &mut Vec<String>,
) {
    // Inherited constants reuse the same expression nodes. A failed
    // conversion at one iota must not invalidate a later declaration.
    let mut previous = None;
    let mut inherited_invalid = super::BTreeSet::new();
    for task in tasks {
        let invalid = if task.inherited.is_some() {
            if previous != task.inherited {
                inherited_invalid.clone_from(cycles);
            }
            &mut inherited_invalid
        } else {
            &mut checks.invalid
        };
        previous = task.inherited;
        let diagnostics = match task.argument {
            Some(arg) => checks
                .argument_errors
                .entry((std::ptr::from_ref(arg), task.inherited))
                .or_default(),
            None => &mut *errors,
        };
        task.run(e, pkg, invalid, &mut checks.unused_args, diagnostics, None);
    }
}

// A tuple result or range variable can refer to an imported package or
// instantiated type parameters. Its type expression alone loses that scope.
#[derive(Clone)]
pub(in crate::getgo) enum Initializer<'a> {
    Expression(&'a Expr),
    Inferred(Rc<Ty<'a>>),
}

impl<'a> Initializer<'a> {
    fn inferred(ty: &Ty<'a>) -> Self {
        // Each reference has the lexical bindings visible at that use.
        // Retaining the entire old map here would keep every past scope.
        let mut ty = ty.clone();
        ty.bindings = None;
        Self::Inferred(Rc::new(ty))
    }
}

pub(super) struct Local<'a> {
    kind: &'static str,
    pub(super) id: &'a super::Ident,
    pub(super) typ: Option<&'a Expr>,
    init: Option<Initializer<'a>>,
    used: bool,
    pub(super) type_spec: Option<&'a Spec>,
    constant: Option<crate::getgo::render::LocalConstant<'a>>,
}

// An import alias can be shadowed in a block. For a dot import the
// unqualified name itself is the one that must be resolved locally first.
fn import_base(x: &Expr) -> &Expr {
    match x.unparen() {
        Expr::Selector { x, .. } => x,
        x => x,
    }
}

impl Local<'_> {
    fn lookup<'b>(locals: &'b [Self], x: &Expr) -> Option<&'b Self> {
        let Expr::Ident(n) = x.unparen() else {
            return None;
        };
        locals
            .iter()
            .rev()
            .find(|l| l.id.name == n.name && n.name != "_")
    }
}

struct Checker<'a, 'b> {
    defining: Option<&'a Spec>,
    locals: &'b [Local<'a>],
    bindings: Option<Bindings<'a>>,
    in_argument: bool,
    iota: Option<usize>,
    inherited: Option<token::Pos>,
    e: &'a Extractor<'a>,
    pkg: &'a Package,
    file: &'a File,
    dots: Vec<&'a Package>,
    bounds: Rc<constraints::Bounds<'a>>,
    checks: &'b mut Checks,
    names: &'b super::Names<'b>,
    errors: &'b mut Vec<String>,
    delayed: &'b mut Vec<constraints::Pending<'a>>,
}

pub(super) fn function<'a>(pkg: &'a Package, name: &str) -> Option<(&'a File, &'a FuncType)> {
    for file in &pkg.files {
        for d in &file.ast.decls {
            match d {
                Decl::Func {
                    recv: None,
                    name: n,
                    typ,
                    ..
                } if n.name == name => return Some((file, typ)),
                Decl::Gen {
                    tok: Token::Var,
                    specs,
                    ..
                } => {
                    for spec in specs {
                        let Spec::Value {
                            names, typ, values, ..
                        } = spec
                        else {
                            continue;
                        };
                        let Some(i) = names.iter().position(|id| id.name == name) else {
                            continue;
                        };
                        return match typ.as_ref().or_else(|| values.get(i)).map(Expr::unparen) {
                            Some(Expr::FuncType(sig) | Expr::FuncLit { typ: sig, .. }) => {
                                Some((file, sig))
                            }
                            _ => None,
                        };
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn parameter_declarations(owner: &File, list: &FieldList) -> String {
    list.list
        .chunk_by(|x, y| {
            x.typ.as_ref().map(|t| owner.text(t)) == y.typ.as_ref().map(|t| owner.text(t))
        })
        .filter_map(|fields| {
            let typ = owner.operand_text(fields.first()?.typ.as_ref()?);
            let names = fields
                .iter()
                .flat_map(|f| &f.names)
                .map(|id| id.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Some(format!("{names} {typ}"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn index_pos(expr: &Expr) -> Option<token::Pos> {
    match expr {
        Expr::Index { lbrack, .. } | Expr::IndexList { lbrack, .. } => Some(*lbrack),
        _ => None,
    }
}

fn numeric_builtin(name: &str) -> bool {
    matches!(name, "complex" | "real" | "imag" | "min" | "max")
}

impl<'a> Checker<'a, '_> {
    fn error(&mut self, pos: token::Pos, msg: impl std::fmt::Display) {
        let pos = self.inherited.unwrap_or(pos);
        self.errors
            .push(format!("{}: {msg}", self.file.positions.position(pos)));
    }

    fn require_version(
        &mut self,
        pos: token::Pos,
        minor: u32,
        feature: impl std::fmt::Display,
    ) -> bool {
        if let Some(msg) = self.file.version_error(self.pkg, minor, feature) {
            self.error(pos, msg);
            return false;
        }
        true
    }

    fn package_specs(&mut self, tok: Token, specs: &'a [Spec]) {
        let mut last = (None, &[][..]);
        for (i, spec) in specs.iter().enumerate() {
            self.iota = (tok == Token::Const).then_some(i);
            if let Spec::Value {
                names, typ, values, ..
            } = spec
            {
                if tok != Token::Const || typ.is_some() || !values.is_empty() {
                    last = (typ.as_ref(), values.as_slice());
                }
                self.declaration(names, last.0, last.1, tok);
            } else {
                // validType is registered before the checks of the RHS.
                if let Spec::Type {
                    typ,
                    assign: token::NO_POS,
                    ..
                } = spec
                {
                    self.defer(constraints::Check::Storage(
                        std::ptr::from_ref(typ),
                        Vec::new(),
                    ));
                }
                self.spec(spec);
            }
        }
        self.iota = None;
    }

    fn spec(&mut self, spec: &'a Spec) {
        let Spec::Type {
            type_params,
            typ,
            assign,
            ..
        } = spec
        else {
            return;
        };
        let alias = *assign != token::NO_POS && type_params.is_some();
        if alias && !self.checks.aliases.insert(std::ptr::from_ref(typ)) {
            return;
        }
        if self.locals.is_empty() {
            self.bounds = Rc::default();
        }
        // A generic alias has one version requirement, even before Go 1.9.
        if let Some(first) = type_params.as_ref().and_then(|p| p.list.first()) {
            if alias {
                self.require_version(first.pos(), 23, "generic type alias");
            } else {
                self.require_version(first.pos(), 18, "type parameter");
            }
        } else if (*assign == token::NO_POS || self.require_version(*assign, 9, "type alias"))
            && self.file.go_minor(self.pkg).is_some_and(|v| v < 18)
        {
            self.defer(constraints::Check::ImportedConstraint(typ));
        }
        self.parameters(type_params.as_ref());
        let before = self.errors.len();
        if self.parameter(typ) {
            let msg = if alias {
                "cannot use type parameter declared in alias declaration as RHS"
            } else {
                "cannot use a type parameter as RHS in type declaration"
            };
            self.error(typ.pos(), msg);
        } else {
            self.defining = Some(spec);
            self.typ(typ);
            self.defining = None;
        }
        // A composite still denotes a type if an element is invalid.
        // An unresolved name or instantiation invalidates the alias itself.
        if alias
            && self.errors.len() != before
            && matches!(
                typ.unparen(),
                Expr::Ident(_)
                    | Expr::Selector { .. }
                    | Expr::Index { .. }
                    | Expr::IndexList { .. }
            )
        {
            self.checks.invalid.insert(std::ptr::from_ref(typ));
        }
    }

    // Check forward references in the declaration's file and parameter scope.
    fn invalid_alias(&mut self, file: &'a File, spec: &'a Spec) -> bool {
        let Spec::Type {
            type_params: Some(_),
            typ,
            assign,
            ..
        } = spec
        else {
            return false;
        };
        if *assign == token::NO_POS {
            return false;
        }
        let key = std::ptr::from_ref(typ);
        if !self.checks.aliases.contains(&key) {
            let mut checker = Checker {
                defining: None,
                locals: &[],
                bindings: None,
                file,
                dots: file.dot_imports(self.e),
                bounds: Rc::default(),
                iota: None,
                in_argument: false,
                inherited: None,
                checks: self.checks,
                errors: self.errors,
                delayed: self.delayed,
                ..*self
            };
            stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || checker.spec(spec));
        }
        self.checks.invalid.contains(&key)
    }

    fn value_dependency(&mut self, name: &str) {
        if self.checks.package_complete
            || self.bounds.contains_key(name)
            || !self.names.contains_key(name)
        {
            return;
        }
        let Some(binding) = self.pkg.value_decl(name) else {
            return;
        };
        if self
            .checks
            .checked_values
            .contains(&std::ptr::from_ref(binding.name))
        {
            return;
        }
        let Some(init) = binding.initializer else {
            return;
        };
        let mut errors = Vec::new();
        let mut checker = Checker {
            defining: None,
            locals: &[],
            bindings: None,
            file: binding.file,
            dots: binding.file.dot_imports(self.e),
            iota: (binding.token == Token::Const).then_some(binding.index),
            in_argument: false,
            inherited: None,
            bounds: Rc::default(),
            checks: self.checks,
            delayed: self.delayed,
            errors: &mut errors,
            ..*self
        };
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            checker.declaration(
                binding.names,
                binding.typ,
                std::slice::from_ref(init),
                binding.token,
            );
        });
        for msg in errors {
            self.defer(constraints::Check::Error(msg));
        }
    }

    fn declaration(
        &mut self,
        names: &'a [super::Ident],
        typ: Option<&'a Expr>,
        values: &'a [Expr],
        tok: Token,
    ) {
        use constraints::Check;
        // A declared type or initializer can refer to this declaration again.
        // Mark every name before resolving dependencies, including tuple results.
        let mut checked = Vec::new();
        for (i, name) in names.iter().enumerate() {
            if !self.checks.checked_values.insert(std::ptr::from_ref(name)) {
                checked.push(i);
            }
        }
        if checked.len() == names.len() {
            return;
        }
        self.bounds = Rc::default();
        let before_type = self.errors.len();
        if let Some(t) = typ {
            if tok == Token::Const {
                self.typ(t);
                let mut ty = self.ty(t);
                ty.invalid = Some(&self.checks.invalid);
                // go/types.constDecl stops before the initializer for any
                // invalid constant type. Only a valid underlying type needs
                // a new diagnostic at the declaration.
                let invalid = ty.invalid_underlying();
                if invalid || !constraints::constant_type(&ty) {
                    if !invalid && self.errors.len() == before_type {
                        self.error(t.pos(), format!("invalid constant type {}", ty.text()));
                    }
                    self.checks
                        .invalid_const
                        .extend(values.iter().map(std::ptr::from_ref));
                    return;
                }
            } else {
                self.var_type(t);
            }
        }
        let valid_type = self.errors.len() == before_type;
        let count = if tok == Token::Var && values.len() == 1 {
            names.len()
        } else {
            1
        };
        for (i, value) in values.iter().enumerate() {
            let Some(name) = names.get(i) else { break };
            if checked.contains(&i) {
                continue;
            }
            self.inherited = (value.pos() < name.pos()).then(|| name.pos());
            let start = self.delayed.len();
            let before = self.errors.len();
            let outer = self.in_argument;
            self.in_argument |= tok == Token::Const;
            self.initializer(value);
            self.in_argument = outer;
            let invalid = tok == Token::Const && self.defer_operand_errors(value, before);
            if !invalid && self.errors.len() == before && valid_type {
                if tok == Token::Var
                    && matches!(
                        value.unparen(),
                        Expr::Ident(_)
                            | Expr::Selector { .. }
                            | Expr::Index { .. }
                            | Expr::IndexList { .. }
                    )
                {
                    // Reverse inference precedes checks on the instantiated constraints.
                    let assignment = self.pending(Check::Assignment(&name.name, typ, value));
                    self.delayed.insert(start, assignment);
                }
                self.defer(Check::Init(value, typ, tok, count));
            }
            self.inherited = None;
        }
    }

    fn fields(&mut self, list: &'a FieldList) {
        for f in &list.list {
            if let Some(t) = &f.typ {
                self.var_type(t);
            }
        }
    }

    fn parameters(&mut self, list: Option<&'a FieldList>) {
        if let Some(list) = list {
            Rc::make_mut(&mut self.bounds)
                .extend(constraints::parameters(list).map(|(n, x)| (n, (self.pkg, self.file, x))));
            for f in &list.list {
                if let Some(t) = &f.typ {
                    if self.parameter(t) {
                        self.error(t.pos(), "cannot use a type parameter as constraint");
                    } else {
                        self.typ(t);
                    }
                }
            }
        }
    }

    fn signature(&mut self, typ: &'a FuncType) {
        self.fields(&typ.params);
        if let Some(results) = &typ.results {
            self.fields(results);
        }
    }

    fn receiver(&mut self, typ: &'a Expr) {
        let t = match typ.unparen() {
            Expr::Star { x, .. } => x.unparen(),
            t => t,
        };
        let (base, args) = application(t);
        if args.is_empty() {
            self.var_type(t);
            return;
        }
        // Receiver arguments declare new parameters. They do not refer to
        // types in the package, even when they have the same names.
        for arg in args {
            if !matches!(arg, Expr::Ident(_)) {
                self.error(
                    arg.pos(),
                    format!(
                        "receiver type parameter {} must be an identifier",
                        self.file.operand_text(arg)
                    ),
                );
            }
        }
        let Expr::Ident(n) = base else { return };
        let Some((owner, Spec::Type { type_params, .. })) = self.pkg.type_spec(&n.name) else {
            self.typ(base);
            return;
        };
        if let Some(list) = type_params {
            for ((_, bound), arg) in constraints::parameters(list).zip(args) {
                if let Expr::Ident(n) = arg {
                    Rc::make_mut(&mut self.bounds).insert(&n.name, (self.pkg, owner, bound));
                }
            }
        }
        let want = type_params.as_ref().map_or(0, FieldList::num_fields);
        let got = args.len();
        if want == 0 {
            self.error(n.pos(), format!("{} is not a generic type", n.name));
        } else if want != got {
            let suffix = if got == 1 { "" } else { "s" };
            let msg = format!(
                "receiver declares {got} type parameter{suffix}, but receiver base type declares {want}"
            );
            self.error(n.pos(), msg);
        }
        if want > 0 {
            self.require_version(base.pos(), 18, "type instantiation");
        }
    }

    fn typ(&mut self, t: &'a Expr) {
        match t {
            Expr::Ident(_)
            | Expr::Selector { .. }
            | Expr::Index { .. }
            | Expr::IndexList { .. } => {
                if let Some(pos) = index_pos(t) {
                    self.require_version(pos, 18, "type instantiation");
                }
                let before = self.errors.len();
                self.named(t);
                if before != self.errors.len() {
                    self.checks.invalid.insert(std::ptr::from_ref(t));
                }
                if matches!(t, Expr::Index { .. } | Expr::IndexList { .. }) {
                    self.checks
                        .applications
                        .insert(std::ptr::from_ref(t), before == self.errors.len());
                }
            }
            Expr::Paren { x, .. } => self.typ(x),
            Expr::Binary { .. } | Expr::Unary { .. } => self.union(t),
            // A pointer to an invalid type is itself invalid (go/types.typexpr).
            // Collection types retain their shape when an element is invalid.
            Expr::Star { x, .. } => {
                self.var_type(x);
                if self
                    .checks
                    .invalid
                    .contains(&std::ptr::from_ref(x.unparen()))
                {
                    self.checks.invalid.insert(std::ptr::from_ref(t));
                }
            }
            Expr::Ellipsis { elt: Some(x), .. } | Expr::ChanType { value: x, .. } => {
                self.var_type(x);
            }
            Expr::ArrayType { elt, len, .. } => {
                if let Some(len) = len {
                    let before = self.errors.len();
                    self.array_length(len);
                    if self.errors.len() != before {
                        self.checks.invalid.insert(std::ptr::from_ref(len.as_ref()));
                    }
                }
                self.var_type(elt);
            }
            Expr::MapType { key, value, .. } => {
                let before = self.errors.len();
                self.var_type(key);
                if self.errors.len() == before {
                    self.defer(constraints::Check::Key(key));
                }
                self.var_type(value);
            }
            Expr::StructType { fields, .. } => self.fields(fields),
            Expr::InterfaceType { methods, .. } => {
                for field in &methods.list {
                    if let Some(t) = &field.typ {
                        if field.names.is_empty() {
                            self.union(t);
                        } else {
                            self.typ(t);
                        }
                    }
                }
            }
            Expr::FuncType(sig) => self.signature(sig),
            // The parser already diagnosed the malformed type.
            Expr::Bad { .. } => {
                self.checks.invalid.insert(std::ptr::from_ref(t));
            }
            _ => self.error(
                t.pos(),
                format!("expected type, found {}", self.file.text(t)),
            ),
        }
    }

    fn unqualified(&self, name: &str) -> &'a Package {
        if exported(name)
            && let Some(pkg) = self.dots.iter().copied().find(|p| {
                p.type_spec(name).is_some()
                    || function(p, name).is_some()
                    || p.value_decl(name).is_some()
            })
        {
            return pkg;
        }
        self.pkg
    }

    fn named(&mut self, t: &'a Expr) {
        let (base, _) = application(t);
        if self.parameter(base) {
            self.arity(t, None);
            return;
        }
        if let Expr::Selector { x, sel } = base
            && (self.parameter(x) || Local::lookup(self.locals, x).is_some())
        {
            self.error(
                sel.pos(),
                format!("{} is not a type", self.file.operand_text(base)),
            );
            return;
        }
        if let Some(local) = Local::lookup(self.locals, base) {
            if let Some(Spec::Type { type_params, .. }) = local.type_spec {
                self.arity(t, type_params.as_ref().map(|p| (self.pkg, self.file, p)));
            } else {
                self.error(
                    base.pos(),
                    format!("{} ({}) is not a type", local.id.name, local.kind),
                );
            }
            return;
        }
        if let Some(name) = self.file.unsafe_member(base) {
            if name == "Pointer" {
                self.arity(t, None);
            } else {
                self.error(
                    base.pos(),
                    format!(
                        "{} ({}) is not a type",
                        self.file.operand_text(base),
                        if matches!(base, Expr::Ident(_)) {
                            "built-in function"
                        } else {
                            "built-in"
                        }
                    ),
                );
            }
            return;
        }
        let (pkg, n) = match base {
            Expr::Ident(n) => {
                if n.name == "_" {
                    self.error(n.pos(), "cannot use _ as value or type");
                    return;
                }
                (self.unqualified(&n.name), n)
            }
            Expr::Selector { x, sel } => {
                let Some(path) = self.file.imports.get(self.file.text(x)) else {
                    let receiver = x.unparen();
                    let name = self.file.text(receiver);
                    if name != "C" || self.pkg.cgo_files.is_empty() {
                        if self.bounds.contains_key(name)
                            || self.pkg.value_decl(name).is_some()
                            || function(self.unqualified(name), name).is_some()
                            || self.is_type_operand(x)
                            || matches!(name, "true" | "false" | "nil")
                        {
                            self.error(
                                sel.pos(),
                                format!("{} is not a type", self.file.operand_text(base)),
                            );
                        } else if super::initializers::is_builtin(name) {
                            self.error(
                                sel.pos(),
                                format!(
                                    "invalid use of {} (built-in) in selector expression",
                                    self.file.operand_text(x)
                                ),
                            );
                        } else if name == "_" {
                            self.error(receiver.pos(), "cannot use _ as value or type");
                        } else if name == "iota" {
                            self.error(
                                receiver.pos(),
                                "cannot use iota outside constant declaration",
                            );
                        } else {
                            self.error(receiver.pos(), format!("undefined: {name}"));
                        }
                    }
                    return;
                };
                let Some(pkg) = self.e.packages.get(path) else {
                    return;
                };
                if path == "unsafe" {
                    self.error(sel.pos(), self.file.unknown_unsafe_member(base, &sel.name));
                    return;
                }
                if pkg.files.is_empty() {
                    return;
                }
                (pkg, sel)
            }
            _ => {
                self.typ(base);
                return;
            }
        };
        if let Some((file, spec @ Spec::Type { type_params, .. })) = pkg.type_spec(&n.name) {
            if !std::ptr::eq(pkg, self.pkg) && !exported(&n.name) {
                self.unexported_member(n, pkg);
            } else {
                let expr = if std::ptr::eq(pkg, self.pkg) && self.invalid_alias(file, spec) {
                    self.checks.invalid.insert(std::ptr::from_ref(t));
                    base
                } else {
                    t
                };
                self.arity(expr, type_params.as_ref().map(|p| (pkg, file, p)));
            }
            return;
        }
        let local = std::ptr::eq(pkg, self.pkg);
        if local
            && !self.names.contains_key(n.name.as_str())
            && !self.file.imports.contains_key(&n.name)
            && (n.name == "comparable" || self.e.target.basic(&n.name).is_some())
        {
            if matches!(n.name.as_str(), "any" | "comparable")
                && !self.require_version(n.pos(), 18, format_args!("predeclared {}", n.name))
            {
                self.checks.invalid.insert(std::ptr::from_ref(t));
                return;
            }
            self.arity(t, None);
            return;
        }
        let source = self.file.text(base);
        let kind = if local && self.file.imports.contains_key(&n.name) {
            Some("package name")
        } else {
            pkg.files
                .iter()
                .flat_map(|f| &f.ast.decls)
                .find(|d| super::package_names(d).any(|id| id.name == n.name))
                .map(|d| match d {
                    Decl::Func { .. } => "function",
                    Decl::Gen {
                        tok: Token::Const, ..
                    } => "constant",
                    _ => "package-level variable",
                })
        };
        let kind = kind.or_else(|| match n.name.as_str() {
            "nil" if local => Some("untyped nil"),
            "iota" | "true" | "false" if local => Some("constant"),
            name if local && super::initializers::is_builtin(name) => Some("built-in function"),
            _ => None,
        });
        if let Some(kind) = kind {
            // A qualified operand is evaluated before rejecting its use
            // as a type. Bare names use the declaration category instead.
            if !local && matches!(base, Expr::Selector { .. }) {
                if !exported(&n.name) {
                    self.error(
                        n.pos(),
                        format!("name {} not exported by package {}", n.name, pkg.name),
                    );
                }
                if let Some(operand) = self.ty(base).imported_operand() {
                    self.error(base.pos(), format!("{operand} is not a type"));
                    return;
                }
            }
            self.error(base.pos(), format!("{source} ({kind}) is not a type"));
        } else if !local
            && let Some(other) = super::initializers::exports(pkg)
                .find(|other| cuecue_stdlib::text::equal_fold(other, &n.name))
        {
            self.error(n.pos(), format!("undefined: {source} (but have {other})"));
        } else {
            self.error(n.pos(), format!("undefined: {source}"));
        }
    }

    fn arity(&mut self, t: &'a Expr, params: Option<(&'a Package, &'a File, &'a FieldList)>) {
        let (base, args) = application(t);
        let source = self.file.text(base);
        let Some((pkg, owner, list)) = params else {
            if !args.is_empty() {
                let expr = self.file.operand_text(t);
                self.error(
                    base.pos(),
                    format!("invalid operation: {expr} ({source} is not a generic type)"),
                );
            }
            return;
        };
        if args.is_empty() {
            let params = parameter_declarations(owner, list);
            let name = if std::ptr::eq(pkg, self.pkg) {
                source.to_owned()
            } else {
                let local = super::embedded(base).map_or(source, |n| n.name.as_str());
                format!("{}.{local}", pkg.name)
            };
            self.error(
                base.pos(),
                format!("cannot use generic type {name}[{params}] without instantiation"),
            );
            return;
        }
        let before = self.errors.len();
        for arg in args {
            self.var_type(arg);
        }
        if before == self.errors.len()
            && !args.iter().any(|arg| {
                self.checks
                    .invalid
                    .contains(&std::ptr::from_ref(arg.unparen()))
            })
        {
            self.defer(constraints::Check::TypeArguments(pkg, owner, list, t));
        }
    }

    // A subscript is a type application only when the base denotes
    // a type or generic function. A value index can itself contain a call.
    fn indexed(&mut self, expr: &'a Expr, called: bool) -> bool {
        let (base, args) = application(expr);
        if args.is_empty() {
            return false;
        }
        if let Some(local) = Local::lookup(self.locals, import_base(base)) {
            if matches!(base, Expr::Selector { .. }) || local.type_spec.is_none() {
                return false;
            }
            self.typ(expr);
            return true;
        }
        let (pkg, n) = match base {
            Expr::Ident(n) => (self.unqualified(&n.name), n),
            Expr::Selector { x, sel } => {
                let Some(pkg) = self
                    .file
                    .imports
                    .get(self.file.text(x))
                    .and_then(|path| self.e.packages.get(path))
                else {
                    return false;
                };
                (pkg, sel)
            }
            _ => return false,
        };
        if pkg.type_spec(&n.name).is_some() {
            self.typ(expr);
            return true;
        }
        let Some((owner, params)) =
            function(pkg, &n.name).and_then(|(file, f)| Some((file, f.type_params.as_ref()?)))
        else {
            return false;
        };
        let pos = index_pos(expr).expect("type arguments have a bracket");
        if !called {
            self.require_version(pos, 18, "function instantiation");
        }
        let before = self.errors.len();
        // The initializer pass treats a type application as one node.
        // Resolve names inside invalid type arguments here as well.
        let outer = std::mem::replace(&mut self.in_argument, true);
        for arg in args {
            self.type_argument(arg);
        }
        self.in_argument = outer;
        let got = args.len();
        let want = params.num_fields();
        // go/types checks a call at the first excess type argument, and
        // a function value at the last. Fewer arguments can be inferred.
        if got > want && self.errors.len() == before {
            let at = if called { want } else { got - 1 };
            self.error(
                args[at].pos(),
                format!("got {got} type arguments but want {want}"),
            );
        } else if before == self.errors.len() && got == want {
            // A version error does not invalidate the signature. The
            // call must still check its arguments against the instance.
            if called
                && let Some(message) =
                    self.file
                        .version_error(self.pkg, 18, "function instantiation")
            {
                let at = self.file.positions.position(self.inherited.unwrap_or(pos));
                self.defer(constraints::Check::Error(format!("{at}: {message}")));
            }
            self.defer(constraints::Check::Arguments(pkg, owner, params, args));
        }
        self.checks
            .applications
            .insert(std::ptr::from_ref(expr), before == self.errors.len());
        true
    }

    // A non-function has no call arguments. A non-interface has no
    // asserted type. Only check these operands after the base succeeds.
    fn guard_checks(&mut self, start: usize, base: &'a Expr) {
        for task in &mut self.delayed[start..] {
            task.guard.get_or_insert(base);
        }
    }

    // Keep diagnostics from name resolution next to the type checks for
    // the same operand, before checking the next argument.
    fn defer_operand_errors(&mut self, operand: &'a Expr, start: usize) -> bool {
        if start == self.errors.len() {
            return false;
        }
        let errors = self.errors.split_off(start);
        self.defer(constraints::Check::InvalidOperand(operand, errors));
        true
    }

    fn initializer(&mut self, x: &'a Expr) {
        self.initializer_usage(x, "value");
    }

    fn builtin_name<'x>(&self, fun: &'x Expr) -> Option<&'x str> {
        if Local::lookup(self.locals, import_base(fun)).is_some() {
            return None;
        }
        self.pkg
            .builtin(fun)
            .or_else(|| self.file.unsafe_builtin(fun))
    }

    fn is_type_operand(&self, x: &Expr) -> bool {
        if let Some(local) = Local::lookup(self.locals, operand::type_base(x)) {
            return local.type_spec.is_some();
        }
        Local::lookup(self.locals, import_base(operand::type_base(x))).is_none()
            && is_type(self.e, self.pkg, self.file, &self.bounds, x)
    }

    fn builtin_operand(&self, x: &Expr) -> bool {
        self.builtin_name(x)
            .is_some_and(|name| !self.file.imports.contains_key(name))
    }

    fn initializer_usage(&mut self, x: &'a Expr, usage: &'static str) {
        crate::go::ast::inspect_exprs(x, &mut |expr| {
            if self.operand_name_error(expr, usage) {
                return false;
            }
            if usage == "value"
                && self.file.unsafe_builtin(expr).is_some()
                && Local::lookup(self.locals, import_base(expr)).is_none()
            {
                self.error(
                    expr.pos(),
                    format!("{} (built-in) must be called", self.file.operand_text(expr)),
                );
                return false;
            }
            if self.is_type_operand(expr) {
                self.type_operand(expr, true);
                return false;
            }
            match expr {
                Expr::BasicLit(lit)
                    if matches!(lit.kind, Token::Int | Token::Float | Token::Imag) =>
                {
                    // go/types.basicLit limits the spelling before converting it.
                    if lit.value.len() > 10_000 {
                        self.error(
                            expr.pos(),
                            format!(
                                "excessively long constant: {}... ({} chars)",
                                &lit.value[..10],
                                lit.value.len()
                            ),
                        );
                        self.checks.invalid.insert(std::ptr::from_ref(expr));
                    } else if lit.kind != Token::Int
                        && crate::getgo::render::malformed_float(&lit.value)
                    {
                        self.error(expr.pos(), format!("malformed constant: {}", lit.value));
                        self.checks.invalid.insert(std::ptr::from_ref(expr));
                    } else if lit.kind == Token::Int && lit.value.len() > 512 / 4 {
                        // Each digit contributes at most four bits.
                        self.defer(constraints::Check::Expression(expr));
                    }
                }
                // Reference resolution reports the invalid use of iota.
                Expr::Ident(id)
                    if id.name == "iota"
                        && self.iota.is_none()
                        && !self.names.contains_key("iota") =>
                {
                    self.checks.invalid.insert(std::ptr::from_ref(expr));
                }
                Expr::Ident(id) if Local::lookup(self.locals, expr).is_none() => {
                    self.value_dependency(&id.name);
                }
                Expr::CompositeLit { typ, elts, .. } => {
                    if let Some(t) = typ {
                        self.composite_literal(expr, t, elts);
                    } else {
                        let before = self.errors.len();
                        self.error(expr.pos(), "missing type in composite literal");
                        self.defer_operand_errors(expr, before);
                        self.use_literal_values(expr);
                    }
                }
                Expr::FuncLit { typ, body } => {
                    self.signature(typ);
                    if !body.list.is_empty() {
                        self.defer(constraints::Check::Body(typ, body));
                    }
                }
                Expr::Selector { x, sel } if self.builtin_operand(x) => {
                    self.error(
                        sel.pos(),
                        format!(
                            "invalid use of {} (built-in) in selector expression",
                            self.file.operand_text(x)
                        ),
                    );
                }
                Expr::Star { x, .. } if self.builtin_operand(x) => {
                    self.error(
                        x.pos(),
                        format!(
                            "invalid operation: cannot indirect {} (built-in)",
                            self.file.operand_text(x)
                        ),
                    );
                }
                Expr::Selector { x, .. } => {
                    // A type before a selector denotes a method expression.
                    if self.package_selector(expr) {
                        return false;
                    }
                    self.value_or_type(x);
                    self.defer(constraints::Check::Expression(expr));
                }
                Expr::Star { x, .. } | Expr::Unary { x, .. } => {
                    if matches!(expr, Expr::Star { .. }) {
                        self.value_or_type(x);
                    } else {
                        self.initializer(x);
                    }
                    self.defer(constraints::Check::Expression(expr));
                }
                Expr::Binary { x, y, .. } => {
                    self.initializer(x);
                    self.initializer(y);
                    let mut check = self.pending(constraints::Check::Expression(expr));
                    // Package-level name resolution visits the left operand
                    // before emitting diagnostics for the right operand.
                    if !self.in_argument && self.unresolved_root(x).is_some() {
                        check.argument = Some(y);
                    }
                    self.delayed.push(check);
                }
                Expr::TypeAssert { x, typ, .. } => {
                    self.initializer(x);
                    let before = self.errors.len();
                    let start = self.delayed.len();
                    if let Some(t) = typ {
                        self.var_type(t);
                    }
                    self.guard_checks(start, expr);
                    let errors = self.errors.split_off(before);
                    let check = self.pending(constraints::Check::Assertion(expr, errors));
                    self.delayed.insert(start, check);
                }
                Expr::Call {
                    fun,
                    args,
                    ellipsis,
                    ..
                } => {
                    let before = self.errors.len();
                    if self.is_type_operand(fun) {
                        self.type_operand(fun, false);
                        if self.errors.len() == before {
                            for arg in args {
                                if args.len() == 1 {
                                    self.initializer(arg);
                                } else {
                                    self.value_or_type(arg);
                                }
                            }
                            if self.errors.len() == before {
                                self.defer(constraints::Check::Conversion(expr));
                            }
                        }
                        return false;
                    }
                    let indexed = self.indexed(fun.unparen(), true);
                    if !indexed {
                        self.value_or_type(fun);
                    }
                    // An invalid callee still requires name and type
                    // resolution in every argument (go/types.Checker.use).
                    if self.unresolved_root(fun).is_some() {
                        self.defer_operand_errors(fun, before);
                        for arg in args {
                            let start = self.delayed.len();
                            let at = self.errors.len();
                            self.use_operand(arg);
                            if matches!(
                                arg.unparen(),
                                Expr::Unary { .. } | Expr::Binary { .. } | Expr::BasicLit(_)
                            ) {
                                self.defer(constraints::Check::BuiltinArgument(arg));
                            }
                            if !self.in_argument {
                                self.defer_operand_errors(arg, at);
                                for task in &mut self.delayed[start..] {
                                    task.argument.get_or_insert(arg);
                                }
                            }
                        }
                        return false;
                    }
                    let builtin = self.builtin_name(fun);
                    if *ellipsis != token::NO_POS
                        && let Some(name) = builtin
                        && name != "append"
                    {
                        self.error(
                            *ellipsis,
                            format!("invalid operation: invalid use of ... with built-in {name}"),
                        );
                        // The call has no result type, but go/types still
                        // checks the names and types of the operands.
                        self.checks.invalid.insert(std::ptr::from_ref(expr));
                        for arg in args {
                            self.use_operand(arg);
                        }
                        return false;
                    }
                    if matches!(builtin, Some("new" | "Offsetof")) {
                        // These built-ins check arity before evaluating any operands.
                        let [arg] = args.as_slice() else {
                            self.checks
                                .unused_args
                                .extend(args.iter().map(std::ptr::from_ref));
                            self.defer(constraints::Check::Builtin(expr, usage));
                            return false;
                        };
                        if builtin == Some("new") {
                            self.new_arg(arg, expr);
                        } else if let Expr::Selector { x, .. } = arg.unparen() {
                            // Offsetof resolves only the receiver of a field selector.
                            self.initializer(x);
                            if before == self.errors.len() {
                                self.defer(constraints::Check::Builtin(expr, usage));
                            }
                        } else {
                            self.defer(constraints::Check::Builtin(expr, usage));
                            self.value_or_type(arg);
                        }
                        return false;
                    }
                    if builtin == Some("make") {
                        self.make(expr);
                        return false;
                    }
                    let invalid = self.errors.len() != before;
                    let check_callee = builtin.is_none() && !indexed && !invalid;
                    if check_callee {
                        self.defer(constraints::Check::Expression(expr));
                    }
                    let arg_start = self.delayed.len();
                    let outer = std::mem::replace(&mut self.in_argument, true);
                    for arg in args {
                        if invalid {
                            self.value_or_type(arg);
                            continue;
                        }
                        self.initializer(arg);
                        if self.defer_operand_errors(arg, before) {
                            continue;
                        }
                        if builtin.is_some() && args.len() > 1 {
                            // Only a sole argument can expand a tuple. Diagnose
                            // each operand before processing the next one.
                            self.defer(constraints::Check::BuiltinArgument(arg));
                        } else if builtin.is_none() && matches!(arg.unparen(), Expr::Call { .. }) {
                            self.defer(constraints::Check::CallArgument(arg, args.len() == 1));
                        }
                    }
                    self.in_argument = outer;
                    if check_callee {
                        self.guard_checks(arg_start, expr);
                    }
                    if builtin.is_none() && !invalid {
                        // An invalid operand still counts for arity. Other operands
                        // can be checked against a known parameter list.
                        self.defer(constraints::Check::Call(expr));
                    } else if !invalid {
                        // The builtin check propagates invalid arguments to
                        // the result before its enclosing statement uses it.
                        self.defer(constraints::Check::Builtin(expr, usage));
                    }
                }
                Expr::Index { .. } | Expr::IndexList { .. } => {
                    if !self.indexed(expr, false) {
                        let (base, _) = application(expr);
                        if self.builtin_operand(base) {
                            self.error(
                                base.pos(),
                                format!("cannot index {} (built-in)", self.file.operand_text(base)),
                            );
                            return false;
                        }
                        self.value_or_type(base);
                        self.subscript_inputs(expr);
                    }
                }
                Expr::Slice { x, .. } => {
                    self.initializer(x);
                    self.subscript_inputs(expr);
                }
                _ => return true,
            }
            false
        });
    }
}
