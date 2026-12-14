//! Method sets for Go constraint satisfaction.
use super::{Ty, TypeFormat};
use crate::getgo::{
    Decl, Expr, FieldList,
    check::{application, embedded},
    exported,
};
use crate::go::{
    ast::{Field, FuncType, Ident},
    token::NO_POS,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::LazyLock,
};

// go/types orders exported methods first, then private methods by name
// and package. Include the package before merging embedded method sets.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum MethodId<'a> {
    Exported(&'a str),
    Private(&'a str, &'a str),
}

impl<'a> MethodId<'a> {
    pub(super) fn new(name: &'a str, path: &'a str) -> Self {
        if exported(name) {
            Self::Exported(name)
        } else {
            Self::Private(name, path)
        }
    }

    pub(super) fn name(self) -> &'a str {
        match self {
            Self::Exported(name) | Self::Private(name, _) => name,
        }
    }
}

pub(super) type Methods<'a> = BTreeMap<MethodId<'a>, Ty<'a>>;

// Parameter names and grouping do not participate in signature identity.
pub(super) fn signature<'a>(owner: &Ty<'a>, sig: &'a FuncType, canonical: bool) -> String {
    format_signature(
        owner,
        sig,
        if canonical {
            TypeFormat::Identity
        } else {
            TypeFormat::Text
        },
        &[],
    )
}

pub(super) fn format_signature<'a>(
    owner: &Ty<'a>,
    sig: &'a FuncType,
    mode: TypeFormat,
    trail: &[*const Expr],
) -> String {
    let canonical = mode.canonical();
    let types = |list: &'a FieldList| {
        let mut out = Vec::new();
        for f in &list.list {
            let Some(t) = &f.typ else { continue };
            let (prefix, t) = match t {
                Expr::Ellipsis { elt: Some(x), .. } => ("...", x.as_ref()),
                _ => ("", t),
            };
            let ty = owner.at(t);
            let name = ty.format_type(mode, trail);
            let text = format!("{prefix}{name}");
            if canonical || mode == TypeFormat::Method || f.names.is_empty() {
                out.extend(std::iter::repeat_n(text, f.names.len().max(1)));
            } else {
                out.extend(f.names.iter().map(|n| format!("{} {text}", n.name)));
            }
        }
        out
    };
    let mut params = types(&sig.params);
    if let Some(recv) = &owner.receiver {
        let (ty, name) = recv.as_ref();
        let text = if canonical || mode == TypeFormat::Method {
            ty.format_type(mode, trail)
        } else if sig.params.list.first().is_some_and(|p| !p.names.is_empty()) {
            format!("{name} {}", ty.text())
        } else {
            ty.text()
        };
        params.insert(0, text);
    }
    let mut s = format!("({})", params.join(", "));
    if let Some(results) = &sig.results {
        match types(results).as_slice() {
            [] => (),
            [one] if canonical || results.list[0].names.is_empty() => {
                s.push(' ');
                s.push_str(one);
            }
            many => {
                s.push_str(" (");
                s.push_str(&many.join(", "));
                s.push(')');
            }
        }
    }
    s
}

/// Go identifies unnamed interfaces by their method sets. Type strings
/// instead show the explicit methods in name order, then the embedded types.
pub(super) fn interface<'a>(
    ty: &Ty<'a>,
    fields: &'a FieldList,
    mode: TypeFormat,
    trail: &[*const Expr],
) -> Option<String> {
    let mut rows = Vec::new();
    if mode.canonical() {
        // An embedded interface may refer to this interface through a
        // method parameter or result. Record the recursive edge once.
        let id = std::ptr::from_ref(ty.x);
        if let Some(i) = trail.iter().position(|&x| x == id) {
            return Some(format!("@{i}"));
        }
        let set = ty.set();
        if set.terms.is_some() || set.comparable {
            // A constraint's type terms also participate in its identity.
            return None;
        }
        let mut path = trail.to_vec();
        path.push(id);
        for (id, field) in set.methods {
            let method = Method::from_field(id.name(), &field)?;
            let sig = format_signature(&method.owner, method.sig, mode, &path);
            rows.push(match id {
                MethodId::Exported(name) => format!("{name}{sig}"),
                MethodId::Private(name, pkg) => format!("{pkg}.{name}{sig}"),
            });
        }
    } else {
        let mut embedded = Vec::new();
        for field in &fields.list {
            let x = field.typ.as_ref()?;
            if let Some(name) = field.names.first() {
                let Expr::FuncType(sig) = x else { return None };
                rows.push(format!(
                    "{}{}",
                    name.name,
                    format_signature(ty, sig, mode, trail)
                ));
            } else {
                embedded.push(ty.at(x).format_type(mode, trail));
            }
        }
        rows.sort();
        rows.extend(embedded);
    }
    Some(format!("interface{{{}}}", rows.join("; ")))
}

pub(super) struct Method<'a> {
    pub(super) name: &'a str,
    pub(super) receiver_name: &'a str,
    pub(super) owner: Ty<'a>,
    pub(super) sig: &'a FuncType,
}

impl<'a> Method<'a> {
    fn from_field(name: &'a str, field: &Ty<'a>) -> Option<Self> {
        // The predeclared error interface has no source declaration. Its
        // result is the predeclared string, even when a local type hides it.
        static ERROR_METHOD: LazyLock<FuncType> = LazyLock::new(|| FuncType {
            func: NO_POS,
            type_params: None,
            params: FieldList::default(),
            results: Some(FieldList {
                list: vec![Field {
                    doc: None,
                    names: Vec::new(),
                    typ: Some(Expr::Ident(Ident {
                        name_pos: NO_POS,
                        name: "string".into(),
                    })),
                    tag: None,
                    comment: None,
                }],
                ..FieldList::default()
            }),
        });
        let (owner, sig) = match field.x {
            Expr::FuncType(sig) => (field.clone(), sig.as_ref()),
            Expr::Ident(n) if n.name == "error" => {
                (field.rebind(field.pkg, field.file, field.x), &*ERROR_METHOD)
            }
            _ => return None,
        };
        Some(Self {
            name,
            receiver_name: "_",
            owner,
            sig,
        })
    }

    fn diagnostic_signature(&self) -> String {
        format_signature(&self.owner, self.sig, TypeFormat::Method, &[])
    }

    fn failure(&self, have: Option<Self>) -> Option<String> {
        let name = self.name;
        let missing = format!("(missing method {name})");
        let Some(have) = have else {
            return Some(missing);
        };
        let cause = if have.name != name {
            missing
        } else if !exported(name) && have.owner.pkg.import_path != self.owner.pkg.import_path {
            return Some(format!("(unexported method {name})"));
        } else if signature(&have.owner, have.sig, true) != signature(&self.owner, self.sig, true) {
            format!("(wrong type for method {name})")
        } else {
            return None;
        };
        Some(format!(
            "{cause}\n\t\thave {}{}\n\t\twant {name}{}",
            have.name,
            have.diagnostic_signature(),
            self.diagnostic_signature()
        ))
    }
}

pub(super) fn missing_in_set<'a>(
    available: &Methods<'a>,
    required: &Methods<'a>,
) -> Option<String> {
    required.iter().find_map(|(&id, field)| {
        let name = id.name();
        let want = Method::from_field(name, field)?;
        want.failure(
            available
                .get(&id)
                .and_then(|ty| Method::from_field(name, ty)),
        )
    })
}

pub(super) struct FieldPath<'a> {
    pub(super) ids: Vec<&'a Ident>,
    pub(super) package: &'a str,
}

pub(super) enum Selection<'a> {
    Field(FieldPath<'a>, Ty<'a>, bool),
    Pointer,
    Ambiguous,
    Method(Method<'a>),
}

fn declared<'a>(
    ty: &Ty<'a>,
    indirect: bool,
    matches: impl Fn(&str, &str) -> bool,
) -> Option<Selection<'a>> {
    let (pkg, base) = ty.named()?;
    for file in &pkg.files {
        for decl in &file.ast.decls {
            let Decl::Func {
                recv: Some(recv),
                name,
                typ,
                ..
            } = decl
            else {
                continue;
            };
            if !matches(&name.name, &pkg.import_path) {
                continue;
            }
            let Some(rx) = recv.list.first().and_then(|f| f.typ.as_ref()) else {
                continue;
            };
            let receiver = ty.rebind(pkg, file, rx).expand(true);
            let pointer = matches!(receiver.x, Expr::Star { .. });
            let receiver = match receiver.x {
                Expr::Star { x, .. } => receiver.at(x).expand(true),
                _ => receiver,
            };
            if !receiver
                .named()
                .is_some_and(|(p, n)| n == base && p.import_path == pkg.import_path)
            {
                continue;
            }
            if pointer && !indirect {
                return Some(Selection::Pointer);
            }
            // A generic receiver can rename its type parameters.
            let mut owner = ty.rebind(pkg, file, rx);
            for (p, arg) in application(receiver.x).1.iter().zip(application(ty.x).1) {
                if let Expr::Ident(id) = p {
                    Rc::make_mut(&mut owner.args).insert(&id.name, ty.at(arg));
                }
            }
            return Some(Selection::Method(Method {
                name: &name.name,
                receiver_name: recv
                    .list
                    .first()
                    .and_then(|f| f.names.first())
                    .map_or("_", |id| id.name.as_str()),
                owner,
                sig: typ,
            }));
        }
    }
    None
}

fn lookup<'a>(actual: &Ty<'a>, want: &Method<'a>, fold: bool) -> Option<Selection<'a>> {
    select(actual, false, |name, pkg| {
        if fold {
            cuecue_stdlib::text::equal_fold(name, want.name)
        } else {
            name == want.name && (exported(name) || pkg == want.owner.pkg.import_path)
        }
    })
}

// Search one embedding depth at a time. Two paths at the same depth
// can make a selector ambiguous, even if they reach the same declaration.
// An addressable receiver permits the same pointer methods as &receiver.
pub(super) fn select<'a>(
    actual: &Ty<'a>,
    addressable: bool,
    matches: impl Fn(&str, &str) -> bool + Copy,
) -> Option<Selection<'a>> {
    // A selected method is a function. Its receiver syntax cannot
    // contribute fields or methods to that function.
    if actual.signature.is_some() {
        return None;
    }
    let mut level = vec![(actual.clone(), addressable, Vec::new())];
    let mut seen = BTreeSet::new();
    while !level.is_empty() {
        let mut next = Vec::new();
        let mut found = None;
        let mut current = BTreeMap::new();
        for (ty, mut indirect, parents) in level {
            let mut ty = ty.expand(true);
            if let Expr::Star { x, .. } = ty.x.unparen() {
                indirect = true;
                ty = ty.at(x).expand(true);
                if ty.underlying().interface() {
                    continue;
                }
            }
            if let Some((pkg, name)) = ty.named() {
                let id = (pkg.import_path.as_str(), name);
                if seen.contains(&id) {
                    continue;
                }
                // More than two paths add no information about ambiguity.
                let paths = current.entry(id).or_insert(0);
                if *paths == 2 {
                    continue;
                }
                *paths += 1;
            }
            let mut hit = declared(&ty, indirect, matches);
            if hit.is_none() {
                let base = ty.underlying();
                match base.x.unparen() {
                    Expr::StructType { fields, .. } => {
                        for f in &fields.list {
                            let Some(t) = &f.typ else { continue };
                            let embed = f.names.is_empty().then_some(t);
                            if let Some(id) = f
                                .names
                                .iter()
                                .chain(embed.and_then(embedded))
                                .find(|id| matches(&id.name, &base.pkg.import_path))
                            {
                                let mut ids = parents;
                                ids.push(id);
                                let path = FieldPath {
                                    ids,
                                    package: &base.pkg.import_path,
                                };
                                hit = Some(Selection::Field(path, base.at(t), indirect));
                                break;
                            }
                            if let Some(x) = embed
                                && let Some(id) = embedded(x)
                            {
                                let mut path = parents.clone();
                                path.push(id);
                                next.push((base.at(x), indirect, path));
                            }
                        }
                    }
                    _ if base.interface() => {
                        hit = base
                            .set()
                            .methods
                            .into_iter()
                            .find(|(id, field)| matches(id.name(), &field.pkg.import_path))
                            .and_then(|(id, field)| Method::from_field(id.name(), &field))
                            .map(Selection::Method);
                    }
                    _ => (),
                }
            }
            if let Some(sel) = hit
                && found.replace(sel).is_some()
            {
                return Some(Selection::Ambiguous);
            }
        }
        if found.is_some() {
            return found;
        }
        seen.extend(current.into_keys());
        level = next;
    }
    None
}

pub(super) fn implementation<'a>(
    actual: &Ty<'a>,
    name: &'a str,
    field: &Ty<'a>,
) -> Option<(Ty<'a>, &'a FuncType)> {
    let want = Method::from_field(name, field)?;
    let Selection::Method(have) = lookup(actual, &want, false)? else {
        return None;
    };
    Some((have.owner, have.sig))
}

pub(super) fn missing<'a>(actual: &Ty<'a>, required: &Methods<'a>) -> Option<String> {
    required.iter().find_map(|(&id, field)| {
        let name = id.name();
        let want = Method::from_field(name, field)?;
        let resolved = actual.expand(true);
        if let Expr::Star { x, .. } = resolved.x
            && resolved.at(x).underlying().interface()
        {
            return Some(format!(
                "(type {} is pointer to interface, not interface)",
                actual.text()
            ));
        }
        match lookup(actual, &want, false) {
            Some(Selection::Field(..)) => Some(format!(
                "({}.{name} is a field, not a method)",
                actual.text()
            )),
            Some(Selection::Ambiguous) => {
                Some(format!("(ambiguous selector {}.{name})", actual.text()))
            }
            Some(Selection::Pointer) => Some(format!("(method {name} has pointer receiver)")),
            Some(Selection::Method(have)) => want.failure(Some(have)),
            None => want.failure(match lookup(actual, &want, true) {
                Some(Selection::Method(have)) => Some(have),
                _ => None,
            }),
        }
    })
}
