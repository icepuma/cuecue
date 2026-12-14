//! Package initializer dependencies. Function bodies are already purged by
//! get go, so only references in the declaration syntax participate here.
use super::{
    BTreeMap, BTreeSet, Decl, Expr, Extractor, File, Ident, Package, Spec, Token, ast, exported,
    package_names,
};

struct Node<'a> {
    file: &'a File,
    name: &'a Ident,
    constant: bool,
    expr: &'a Expr,
    deps: BTreeSet<usize>,
}

pub(super) fn check(
    e: &Extractor<'_>,
    pkg: &Package,
    checks: &super::types::Checks,
    names: &super::Names<'_>,
    errors: &mut Vec<String>,
) {
    let mut nodes = Vec::new();
    let mut ids = BTreeMap::new();
    for file in &pkg.files {
        for d in &file.ast.decls {
            let Decl::Gen { tok, specs, .. } = d else {
                continue;
            };
            let constant = *tok == Token::Const;
            let mut last = &[][..];
            for spec in specs {
                let Spec::Value {
                    names, typ, values, ..
                } = spec
                else {
                    continue;
                };
                if !constant || !values.is_empty() || typ.is_some() {
                    last = values;
                }
                for (i, name) in names.iter().enumerate() {
                    let Some(expr) = last.get(if !constant && last.len() == 1 { 0 } else { i })
                    else {
                        continue;
                    };
                    if name.name != "_" {
                        ids.entry(name.name.as_str()).or_insert(nodes.len());
                    }
                    nodes.push(Node {
                        file,
                        name,
                        constant,
                        expr,
                        deps: BTreeSet::new(),
                    });
                }
            }
        }
    }
    let mut users = vec![Vec::new(); nodes.len()];
    for i in 0..nodes.len() {
        let (prior, rest) = nodes.split_at_mut(i);
        let node = &mut rest[0];
        // var a,b = f() checks one expression for both names. A reference
        // to b while checking a triggers a separate, recursive check of b.
        if !node.constant
            && let Some(prev) = prior.last()
            && std::ptr::eq(prev.expr, node.expr)
            && !prev.deps.contains(&i)
        {
            node.deps.clone_from(&prev.deps);
        } else {
            references(e, pkg, checks, node, &ids, names, errors);
        }
        for &j in &node.deps {
            users[j].push(i);
        }
    }
    // go/types.initOrder prioritizes constants, then the fewest unresolved
    // dependencies, then source order. Keep the original edges for traces.
    let mut queue: BTreeSet<_> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (!n.constant, n.deps.len(), i))
        .collect();
    let mut pending: Vec<_> = nodes.iter().map(|n| n.deps.len()).collect();
    while let Some((_, count, i)) = queue.pop_first() {
        if count > 0 {
            report_cycle(&nodes, i, errors);
        }
        for &j in &users[i] {
            let var = !nodes[j].constant;
            if queue.remove(&(var, pending[j], j)) {
                pending[j] -= 1;
                queue.insert((var, pending[j], j));
            }
        }
    }
}

// Type positions are checked separately in types.rs. The outer array
// keeps its keys, but a keyed struct field is not a value reference.
fn visit(
    expr: &Expr,
    file: &File,
    checks: &super::types::Checks,
    f: &mut dyn FnMut(&Expr) -> bool,
) {
    ast::inspect_exprs(expr, &mut |x| match x {
        _ if checks.unused_args.contains(&std::ptr::from_ref(x)) => false,
        Expr::Call {
            fun,
            args,
            ellipsis: crate::go::token::NO_POS,
            ..
        } if file.unsafe_builtin(fun) == Some("Offsetof") => {
            if let [arg] = args.as_slice() {
                let base = match arg.unparen() {
                    Expr::Selector { x, .. } => x.as_ref(),
                    _ => arg,
                };
                visit(base, file, checks, f);
            }
            false
        }
        Expr::CompositeLit { elts, .. } => {
            for elt in elts {
                visit(elt, file, checks, f);
            }
            false
        }
        Expr::FuncLit { .. }
        | Expr::FuncType(_)
        | Expr::InterfaceType { .. }
        | Expr::StructType { .. }
        | Expr::MapType { .. }
        | Expr::ChanType { .. } => false,
        Expr::TypeAssert { x, .. } => {
            visit(x, file, checks, f);
            false
        }
        Expr::ArrayType { len, .. } => {
            if let Some(len) = len {
                visit(len, file, checks, f);
            }
            false
        }
        _ => f(x),
    });
}

fn exports(pkg: &Package) -> impl Iterator<Item = &str> {
    pkg.files
        .iter()
        .flat_map(|f| &f.ast.decls)
        .flat_map(package_names)
        .map(|id| id.name.as_str())
        .filter(|name| exported(name))
}

pub(super) fn declared(
    pkg: &Package,
    file: &File,
    dots: &[&Package],
    names: &super::Names<'_>,
    name: &str,
) -> bool {
    names.contains_key(name)
        || (name == "C" && pkg.cgo_files.contains(&file.name))
        || (exported(name)
            && dots.iter().any(|dep| {
                dep.import_path == "unsafe" && super::UNSAFE_MEMBERS.contains(&name)
                    || exports(dep).any(|n| n == name)
            }))
}

pub(super) fn is_builtin(name: &str) -> bool {
    matches!(
        name,
        "append"
            | "cap"
            | "clear"
            | "close"
            | "complex"
            | "copy"
            | "delete"
            | "imag"
            | "len"
            | "make"
            | "max"
            | "min"
            | "new"
            | "panic"
            | "print"
            | "println"
            | "real"
            | "recover"
    )
}

impl Package {
    // A package declaration takes precedence over the universe block.
    // Methods have their own namespace and cannot shadow a builtin here.
    pub(in crate::getgo) fn declares(&self, name: &str) -> bool {
        self.files
            .iter()
            .flat_map(|f| &f.ast.decls)
            .flat_map(package_names)
            .any(|n| n.name == name)
    }

    pub(in crate::getgo) fn builtin<'b>(&self, fun: &'b Expr) -> Option<&'b str> {
        let Expr::Ident(id) = fun.unparen() else {
            return None;
        };
        let name = id.name.as_str();
        (is_builtin(name) && !self.declares(name)).then_some(name)
    }
}

pub(super) fn predeclared(e: &Extractor<'_>, name: &str) -> bool {
    matches!(name, "true" | "false" | "nil" | "iota" | "comparable")
        || is_builtin(name)
        || e.target.basic(name).is_some()
}

// Diagnose identifiers that are not declared in the file or package.
pub(super) fn name_error(
    e: &Extractor<'_>,
    file: &File,
    expr: &Expr,
    constant: bool,
    value: bool,
) -> Option<(crate::go::token::Pos, String)> {
    let Expr::Ident(id) = expr.unparen() else {
        return None;
    };
    let name = id.name.as_str();
    let message = match name {
        "_" => "cannot use _ as value or type".to_owned(),
        "iota" if !constant => "cannot use iota outside constant declaration".to_owned(),
        n if is_builtin(n) => {
            if !value {
                return None;
            }
            return Some((
                expr.pos(),
                format!("{} (built-in) must be called", file.operand_text(expr)),
            ));
        }
        n if predeclared(e, n) => return None,
        _ => format!("undefined: {name}"),
    };
    Some((id.pos(), message))
}

fn references(
    e: &Extractor<'_>,
    pkg: &Package,
    checks: &super::types::Checks,
    node: &mut Node<'_>,
    ids: &BTreeMap<&str, usize>,
    names: &super::Names<'_>,
    errors: &mut Vec<String>,
) {
    if checks
        .invalid_const
        .contains(&std::ptr::from_ref(node.expr))
    {
        return;
    }
    let file = node.file;
    let dots = file.dot_imports(e);
    // Go reports inherited initializer errors at the new identifier.
    let position = |p| {
        file.positions
            .position(if node.expr.pos() < node.name.pos() {
                node.name.pos()
            } else {
                p
            })
    };
    visit(node.expr, file, checks, &mut |expr| {
        let key = std::ptr::from_ref(expr);
        if checks.applications.contains_key(&key) {
            return false;
        }
        if let Expr::Selector { x, sel } = expr
            && let Expr::Ident(id) = x.as_ref()
            && let Some(path) = file.imports.get(&id.name)
        {
            let Some(dep) = e.packages.get(path) else {
                return false;
            };
            if path == "unsafe" && file.unsafe_member(expr).is_none() {
                errors.push(format!(
                    "{}: {}",
                    position(sel.pos()),
                    file.unknown_unsafe_member(expr, &sel.name)
                ));
                return false;
            }
            if dep.files.is_empty() || path == "C" {
                return false;
            }
            let mut hint = String::new();
            for n in exports(dep) {
                if n == sel.name {
                    return false;
                }
                if n.eq_ignore_ascii_case(&sel.name) {
                    hint = format!(" (but have {n})");
                }
            }
            errors.push(format!(
                "{}: undefined: {}.{}{hint}",
                position(sel.pos()),
                id.name,
                sel.name
            ));
            return false;
        }
        if let Some((pos, message)) =
            super::types::selector_error(e, pkg, file, expr, &checks.invalid)
        {
            errors.push(format!("{}: {message}", position(pos)));
        }
        let Expr::Ident(id) = expr else {
            return true;
        };
        let name = id.name.as_str();
        if let Some(&j) = ids.get(name) {
            node.deps.insert(j);
            return false;
        }
        if name != "_" && file.imports.contains_key(name) {
            errors.push(format!(
                "{}: use of package {name} not in selector",
                position(id.pos())
            ));
            return false;
        }
        if declared(pkg, file, &dots, names, name) {
            return false;
        }
        let direct =
            node.expr.unparen().pos() == id.pos() && matches!(node.expr.unparen(), Expr::Ident(_));
        let Some((at, message)) = name_error(e, file, expr, node.constant, direct) else {
            return false;
        };
        errors.push(format!("{}: {message}", position(at)));
        if let Some(args) = checks.argument_errors.get(&std::ptr::from_ref(expr)) {
            errors.extend_from_slice(args);
        }
        false
    });
}

fn report_cycle(nodes: &[Node<'_>], start: usize, errors: &mut Vec<String>) {
    // A dependent may be removed before its cycle. Only diagnose paths
    // returning to the removed declaration, in dependency source order.
    let mut seen = BTreeSet::from([start]);
    let mut path = vec![(start, nodes[start].deps.iter())];
    while let Some((_, edges)) = path.last_mut() {
        let Some(&next) = edges.next() else {
            path.pop();
            continue;
        };
        if next == start {
            let first = &nodes[start];
            let name = &first.name.name;
            let pos = first.file.positions.position(first.name.pos());
            if path.len() == 1 {
                errors.push(format!(
                    "{pos}: initialization cycle: {name} refers to itself"
                ));
            } else {
                errors.push(format!("{pos}: initialization cycle for {name}"));
                for (i, (idx, _)) in path.iter().enumerate() {
                    let node = &nodes[*idx];
                    let next = &nodes[path[(i + 1) % path.len()].0];
                    errors.push(format!(
                        "{}: \t{} refers to {}",
                        node.file.positions.position(node.name.pos()),
                        node.name.name,
                        next.name.name
                    ));
                }
            }
            return;
        }
        if seen.insert(next) {
            path.push((next, nodes[next].deps.iter()));
        }
    }
}
