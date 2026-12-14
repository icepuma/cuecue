//! Type cycles, following go/types' directCycles, validCycle and validType.
//! An alias must expand finitely even behind a pointer. A defined type only
//! needs to have finite storage and a finite list of embedded interfaces.
use super::types::{Checks, Local};
use crate::getgo::{Decl, Expr, FieldList, File, Package, Spec, ast::Ident, token};
use std::collections::{BTreeMap, BTreeSet};

struct Definition<'a> {
    file: &'a File,
    // A block declaration sees its own name and the locals before it.
    locals: Option<&'a [Local<'a>]>,
    name: &'a Ident,
    alias: bool,
    params: Option<&'a FieldList>,
    rhs: &'a Expr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    Direct,
    Aliases,
    Inline,
}

struct Frame<'a> {
    id: usize,
    // Instantiation site and its enclosing type. A parameter is evaluated
    // in the caller, so Box[Box[int]] is not a recursive definition.
    parent: Option<usize>,
    site: Option<&'a Expr>,
}

// The checker discovers an invalid type while following a declaration's
// dependencies. Report it when go/types would validate that root.
pub(super) type StorageErrors = BTreeMap<*const Expr, (*const Expr, Vec<String>)>;

struct Checker<'a> {
    pkg: Option<&'a Package>,
    checks: &'a Checks,
    defs: Vec<Definition<'a>>,
    names: BTreeMap<&'a str, usize>,
    pass: Pass,
    path: Vec<Frame<'a>>,
    done: BTreeSet<usize>,
    invalid: BTreeSet<usize>,
    storage: StorageErrors,
}

fn package<'a>(pkg: &'a Package, checks: &'a Checks) -> Checker<'a> {
    let mut checker = Checker::new(None, checks);
    for file in &pkg.files {
        for decl in &file.ast.decls {
            if let Decl::Gen { specs, .. } = decl {
                for spec in specs {
                    checker.add(file, spec, None);
                }
            }
        }
    }
    checker
}

pub(super) fn check_bounds(pkg: &Package, checks: &mut Checks, errors: &mut Vec<String>) {
    if checks.literal_types.is_empty() {
        return;
    }
    let mut checker = package(pkg, checks);
    let mut invalid = BTreeSet::new();
    let mut resolved = vec![None; checker.defs.len()];
    // Go resolves defined types first, followed by aliases.
    for alias in [false, true] {
        for id in 0..checker.defs.len() {
            if checker.defs[id].alias == alias {
                checker.bounds(id, &mut resolved, &mut invalid, errors);
            }
        }
    }
    checks.invalid.extend(invalid);
}

pub(super) fn check_declarations(
    pkg: &Package,
    checks: &Checks,
    errors: &mut Vec<String>,
) -> (BTreeSet<*const Expr>, StorageErrors) {
    let mut checker = package(pkg, checks);
    checker.run([Pass::Direct, Pass::Aliases], errors);
    let invalid = checker.invalid_types();
    checker.run([Pass::Inline], errors);
    (invalid, checker.storage)
}

pub(super) fn check_local(
    pkg: &Package,
    file: &File,
    locals: &mut [Local<'_>],
    spec: &Spec,
    checks: &Checks,
    errors: &mut Vec<String>,
) -> bool {
    // A blank or rejected declaration did not enter the scope. Its RHS
    // still resolves names, but it cannot introduce a new cycle.
    let Some((current, earlier)) = locals.split_last_mut() else {
        return false;
    };
    if !current.type_spec.is_some_and(|s| std::ptr::eq(s, spec)) {
        return false;
    }
    let mut checker = Checker::new(Some(pkg), checks);
    let Some(root) = checker.add(file, spec, Some(earlier)) else {
        return false;
    };
    checker.run([Pass::Direct, Pass::Aliases, Pass::Inline], errors);
    let invalid = checker.invalid.contains(&root);
    if invalid {
        current.typ = None;
    }
    invalid
}

impl<'a> Checker<'a> {
    fn invalid_types(&self) -> BTreeSet<*const Expr> {
        self.invalid
            .iter()
            .map(|&id| std::ptr::from_ref(self.defs[id].rhs))
            .collect()
    }

    fn new(pkg: Option<&'a Package>, checks: &'a Checks) -> Self {
        Self {
            pkg,
            checks,
            defs: Vec::new(),
            names: BTreeMap::new(),
            pass: Pass::Direct,
            path: Vec::new(),
            done: BTreeSet::new(),
            invalid: BTreeSet::new(),
            storage: StorageErrors::new(),
        }
    }

    fn add(
        &mut self,
        file: &'a File,
        spec: &'a Spec,
        locals: Option<&'a [Local<'a>]>,
    ) -> Option<usize> {
        let Spec::Type {
            name,
            assign,
            type_params,
            typ,
            ..
        } = spec
        else {
            return None;
        };
        if name.name == "_" {
            return None;
        }
        let id = self.defs.len();
        if self.checks.invalid.contains(&std::ptr::from_ref(typ))
            || matches!(typ.unparen(), Expr::ArrayType { len: Some(len), .. }
                if self.checks.invalid.contains(&std::ptr::from_ref(len.as_ref())))
        {
            self.invalid.insert(id);
        }
        if locals.is_none() {
            self.names.entry(name.name.as_str()).or_insert(id);
        }
        self.defs.push(Definition {
            file,
            locals,
            name,
            alias: *assign != token::NO_POS,
            params: type_params.as_ref(),
            rhs: typ,
        });
        Some(id)
    }

    // Follow the type declaration's lexical scope, not the instantiation
    // site. Instantiate prior definitions only when the current RHS uses them.
    fn resolve(&mut self, owner: usize, name: &str) -> Option<usize> {
        let id = self.path[owner].id;
        let def = &self.defs[id];
        if let Some(locals) = def.locals {
            if def.name.name == name {
                return Some(id);
            }
            if let Some(i) = locals.iter().rposition(|l| l.id.name == name) {
                let local = &locals[i];
                let spec = local.type_spec?;
                local.typ?;
                if let Some(id) = self
                    .defs
                    .iter()
                    .position(|d| std::ptr::eq(d.name, local.id))
                {
                    return Some(id);
                }
                return self.add(def.file, spec, Some(&locals[..i]));
            }
        }
        if let Some(&id) = self.names.get(name) {
            return Some(id);
        }
        let (file, spec) = self.pkg?.type_spec(name)?;
        self.add(file, spec, None)
    }

    // Naming a type can leave its declaration pending. Constructing a
    // literal requires the underlying type at that point in the path.
    fn bounds(
        &mut self,
        id: usize,
        resolved: &mut [Option<usize>],
        invalid: &mut BTreeSet<*const Expr>,
        errors: &mut Vec<String>,
    ) -> usize {
        if let Some(target) = resolved[id] {
            return target;
        }
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            // Expose the name before resolving its RHS. A forward reference
            // through a chain of type declarations can point back to this name.
            resolved[id] = Some(id);
            self.path.push(Frame {
                id,
                parent: self.path.len().checked_sub(1),
                site: None,
            });
            let rhs = self.defs[id].rhs;
            let mut target = id;
            if let Expr::Ident(n) = rhs.unparen()
                && let Some(&next) = self.names.get(n.name.as_str())
            {
                target = self.bounds(next, resolved, invalid, errors);
            }
            if let Some(deps) = self.checks.literal_types.get(&std::ptr::from_ref(rhs)) {
                for (literal, name) in deps {
                    let Some(&next) = self.names.get(name.as_str()) else {
                        continue;
                    };
                    let base = self.bounds(next, resolved, invalid, errors);
                    if let Some(start) = self.path.iter().position(|f| f.id == base) {
                        self.report(start, errors);
                    } else if !invalid.contains(&std::ptr::from_ref(self.defs[base].rhs)) {
                        continue;
                    }
                    invalid.insert(*literal);
                    if matches!(rhs.unparen(), Expr::ArrayType { len: Some(_), .. }) {
                        invalid.insert(std::ptr::from_ref(rhs));
                    }
                }
            }
            self.path.pop();
            resolved[id] = Some(target);
            target
        })
    }

    fn run(&mut self, passes: impl IntoIterator<Item = Pass>, errors: &mut Vec<String>) {
        // Definitions reached during a local check are not fresh roots.
        let roots = self.defs.len();
        for pass in passes {
            self.pass = pass;
            self.done.clear();
            for id in 0..roots {
                if pass == Pass::Inline && self.defs[id].alias {
                    continue;
                }
                self.visit(id, None, None, errors);
            }
        }
    }

    fn visit(
        &mut self,
        id: usize,
        parent: Option<usize>,
        site: Option<&'a Expr>,
        errors: &mut Vec<String>,
    ) -> bool {
        if self.invalid.contains(&id)
            || (self.pass == Pass::Aliases && !self.defs[id].alias)
            || (site.is_none() && self.done.contains(&id))
        {
            return true;
        }
        let mut enclosing = parent;
        while let Some(i) = enclosing {
            let frame = &self.path[i];
            if frame.id == id && frame.site.is_some() == site.is_some() {
                self.report(i, errors);
                return false;
            }
            enclosing = frame.parent;
        }
        let rhs = self.defs[id].rhs;
        self.path.push(Frame { id, parent, site });
        let ok = self.walk(self.path.len() - 1, rhs, errors);
        self.path.pop();
        if ok && site.is_none() {
            self.done.insert(id);
        }
        ok
    }

    fn walk(&mut self, owner: usize, expr: &'a Expr, errors: &mut Vec<String>) -> bool {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            self.walk_type(owner, expr, errors)
        })
    }

    fn walk_type(&mut self, owner: usize, expr: &'a Expr, errors: &mut Vec<String>) -> bool {
        let aliases = self.pass == Pass::Aliases;
        if self.pass == Pass::Direct && !matches!(expr, Expr::Ident(_)) {
            return true;
        }
        match expr {
            Expr::Ident(n) => {
                let frame = &self.path[owner];
                let def = &self.defs[frame.id];
                if let Some(i) = def
                    .params
                    .into_iter()
                    .flat_map(|p| &p.list)
                    .flat_map(|f| &f.names)
                    .position(|p| p.name == n.name)
                {
                    if let (Some(caller), Some(site)) = (frame.parent, frame.site)
                        && let Some(arg) = super::application(site).1.get(i)
                    {
                        return self.walk(caller, arg, errors);
                    }
                    return true;
                }
                self.resolve(owner, &n.name).is_none_or(|id| {
                    // A generic name without type arguments is not a type.
                    // Alias checks also visit the base of each application.
                    (!aliases && self.defs[id].params.is_some())
                        || self.visit(id, Some(owner), None, errors)
                })
            }
            Expr::Index { x, .. } | Expr::IndexList { x, .. } => {
                if self.checks.applications.get(&std::ptr::from_ref(expr)) == Some(&false) {
                    return true;
                }
                if aliases {
                    return self.walk(owner, x, errors)
                        && super::application(expr)
                            .1
                            .iter()
                            .all(|arg| self.walk(owner, arg, errors));
                }
                if let Expr::Ident(n) = x.unparen()
                    && let Some(id) = self.resolve(owner, &n.name)
                {
                    return self.visit(id, Some(owner), Some(expr), errors);
                }
                true
            }
            Expr::ArrayType { len, elt, .. } if len.is_some() || aliases => {
                // An invalid length leaves an incomplete array. Its element
                // cannot introduce a storage cycle.
                if !aliases
                    && len
                        .as_deref()
                        .is_some_and(|n| self.checks.invalid.contains(&std::ptr::from_ref(n)))
                {
                    return true;
                }
                self.walk(owner, elt, errors)
            }
            Expr::Paren { x, .. } | Expr::Unary { x, .. } => self.walk(owner, x, errors),
            Expr::Binary { x, y, .. } => self.walk(owner, x, errors) && self.walk(owner, y, errors),
            Expr::StructType { fields, .. }
            | Expr::InterfaceType {
                methods: fields, ..
            } => self.fields(owner, fields, errors),
            Expr::MapType { key, value, .. } if aliases => {
                self.walk(owner, key, errors) && self.walk(owner, value, errors)
            }
            Expr::Star { x, .. }
            | Expr::ChanType { value: x, .. }
            | Expr::Ellipsis { elt: Some(x), .. }
                if aliases =>
            {
                self.walk(owner, x, errors)
            }
            Expr::FuncType(t) if aliases => {
                self.fields(owner, &t.params, errors)
                    && t.results
                        .as_ref()
                        .is_none_or(|r| self.fields(owner, r, errors))
            }
            _ => true,
        }
    }

    fn fields(&mut self, owner: usize, fields: &'a FieldList, errors: &mut Vec<String>) -> bool {
        fields
            .list
            .iter()
            .filter_map(|f| f.typ.as_ref())
            .all(|x| self.walk(owner, x, errors))
    }

    fn report(&mut self, start: usize, errors: &mut Vec<String>) {
        let mut cycle: Vec<_> = self.path[start..]
            .iter()
            .filter(|f| self.pass != Pass::Inline || !self.defs[f.id].alias)
            .collect();
        if self.pass != Pass::Inline
            && let Some((i, _)) = cycle.iter().enumerate().min_by_key(|(_, f)| f.id)
        {
            cycle.rotate_left(i);
        }
        let Some(first) = cycle.first() else { return };
        self.invalid.insert(first.id);
        // Package declarations and preceding locals have already been checked.
        if self.pkg.is_some() && first.id != self.path[0].id {
            return;
        }
        let errors = if self.pkg.is_none() && self.pass == Pass::Inline {
            let root = self.defs[self.path[0].id].rhs;
            let invalid = self.defs[first.id].rhs;
            &mut self
                .storage
                .entry(std::ptr::from_ref(root))
                .or_insert_with(|| (std::ptr::from_ref(invalid), Vec::new()))
                .1
        } else {
            errors
        };
        let entries: Vec<_> = cycle
            .iter()
            .map(|frame| {
                let d = &self.defs[frame.id];
                if let (Some(caller), Some(x)) = (frame.parent, frame.site) {
                    let file = self.defs[self.path[caller].id].file;
                    (file.positions.position(x.pos()), file.operand_text(x))
                } else {
                    (d.file.positions.position(d.name.pos()), d.name.name.clone())
                }
            })
            .collect();
        let (pos, name) = &entries[0];
        if entries.len() == 1 {
            errors.push(format!(
                "{pos}: invalid recursive type: {name} refers to itself"
            ));
        } else {
            errors.push(format!("{pos}: invalid recursive type {name}"));
            for (i, (pos, name)) in entries.iter().enumerate() {
                errors.push(format!(
                    "{pos}: \t{name} refers to {}",
                    entries[(i + 1) % entries.len()].1
                ));
            }
        }
    }
}
