//! Package type cycles, following go/types' directCycles, validCycle and validType.
//! An alias must expand finitely even behind a pointer. A defined type only
//! needs to have finite storage and a finite list of embedded interfaces.
use crate::getgo::{Decl, Expr, FieldList, File, Package, Spec, ast::Ident, token};
use std::collections::{BTreeMap, BTreeSet};

struct Definition<'a> {
    file: &'a File,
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

struct Checker<'a> {
    applications: &'a super::types::Applications,
    defs: Vec<Definition<'a>>,
    names: BTreeMap<&'a str, usize>,
    pass: Pass,
    path: Vec<Frame<'a>>,
    done: BTreeSet<usize>,
    invalid: BTreeSet<usize>,
}

pub(super) fn check(
    pkg: &Package,
    applications: &super::types::Applications,
    errors: &mut Vec<String>,
) -> BTreeSet<*const Expr> {
    let specs = pkg.files.iter().flat_map(|file| {
        file.ast
            .decls
            .iter()
            .filter_map(|decl| match decl {
                Decl::Gen { specs, .. } => Some(specs),
                _ => None,
            })
            .flatten()
            .map(move |spec| (file, spec))
    });
    check_specs(specs, applications, errors)
}

// Package types share one scope. In a block, only the current declaration
// can refer to itself because the next name is not in scope yet.
pub(super) fn check_specs<'a>(
    specs: impl IntoIterator<Item = (&'a File, &'a Spec)>,
    applications: &super::types::Applications,
    errors: &mut Vec<String>,
) -> BTreeSet<*const Expr> {
    let mut defs = Vec::new();
    let mut names = BTreeMap::new();
    for (file, spec) in specs {
        let Spec::Type {
            name,
            assign,
            type_params,
            typ,
            ..
        } = spec
        else {
            continue;
        };
        if name.name == "_" {
            continue;
        }
        names.entry(name.name.as_str()).or_insert(defs.len());
        defs.push(Definition {
            file,
            name,
            alias: *assign != token::NO_POS,
            params: type_params.as_ref(),
            rhs: typ,
        });
    }
    let mut checker = Checker {
        applications,
        defs,
        names,
        pass: Pass::Direct,
        path: Vec::new(),
        done: BTreeSet::new(),
        invalid: BTreeSet::new(),
    };
    for pass in [Pass::Direct, Pass::Aliases, Pass::Inline] {
        checker.pass = pass;
        checker.done.clear();
        for id in 0..checker.defs.len() {
            if pass == Pass::Inline && checker.defs[id].alias {
                continue;
            }
            checker.visit(id, None, None, errors);
        }
    }
    checker
        .invalid
        .iter()
        .map(|&id| std::ptr::from_ref(checker.defs[id].rhs))
        .collect()
}

impl<'a> Checker<'a> {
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
                self.names
                    .get(n.name.as_str())
                    .copied()
                    .is_none_or(|id| self.visit(id, Some(owner), None, errors))
            }
            Expr::Index { x, .. } | Expr::IndexList { x, .. } => {
                if self.applications.get(&std::ptr::from_ref(expr)) == Some(&false) {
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
                    && let Some(&id) = self.names.get(n.name.as_str())
                {
                    return self.visit(id, Some(owner), Some(expr), errors);
                }
                true
            }
            Expr::ArrayType { len, elt, .. } if len.is_some() || aliases => {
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
        let entries: Vec<_> = cycle
            .iter()
            .map(|frame| {
                let d = &self.defs[frame.id];
                if let (Some(caller), Some(x)) = (frame.parent, frame.site) {
                    let file = self.defs[self.path[caller].id].file;
                    (file.positions.position(x.pos()), file.expression(x))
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
