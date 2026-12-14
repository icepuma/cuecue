//! Package initializer dependencies. Function bodies are already purged by
//! get go, so only references in the declaration syntax participate here.
use super::{
    BTreeMap, BTreeSet, Decl, Expr, Extractor, File, Ident, Package, Spec, Token, ast, exported,
    package_names,
};

struct Node<'a> {
    file: &'a File,
    name: &'a Ident,
    inferred: bool,
    constant: bool,
    expr: &'a Expr,
    deps: BTreeSet<usize>,
}

fn declarations(pkg: &Package) -> (Vec<Node<'_>>, BTreeMap<&str, usize>) {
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
                        inferred: typ.is_none(),
                        constant,
                        expr,
                        deps: BTreeSet::new(),
                    });
                }
            }
        }
    }
    (nodes, ids)
}

// Go's objDecl marks an inferred variable or constant invalid on recursive entry.
// Do this before deferred operand checks so a builtin's known result type
// cannot supply the type of its own argument. Explicit types stay usable.
pub(super) fn mark_cycles(pkg: &Package, checks: &mut super::types::Checks) {
    let (mut nodes, ids) = declarations(pkg);
    let mut uses = vec![Vec::new(); nodes.len()];
    for node in &mut nodes {
        visit(node.expr, node.file, checks, false, &mut |expr, _| {
            if let Expr::Ident(id) = expr
                && let Some(&j) = ids.get(id.name.as_str())
            {
                node.deps.insert(j);
                uses[j].push(std::ptr::from_ref(expr));
            }
            true
        });
    }
    let mut entered = vec![false; nodes.len()];
    let mut active = vec![None; nodes.len()];
    for start in 0..nodes.len() {
        if entered[start] {
            continue;
        }
        let mut path = vec![(start, nodes[start].deps.iter())];
        entered[start] = true;
        active[start] = Some(0);
        while let Some((current, edges)) = path.last_mut() {
            let Some(&next) = edges.next() else {
                active[*current] = None;
                path.pop();
                continue;
            };
            if let Some(first) = active[next] {
                for (i, _) in &path[first..] {
                    if nodes[*i].inferred {
                        checks.invalid.extend(uses[*i].drain(..));
                    }
                }
            } else if !entered[next] {
                entered[next] = true;
                active[next] = Some(path.len());
                path.push((next, nodes[next].deps.iter()));
            }
        }
    }
}

pub(super) fn check(
    e: &Extractor<'_>,
    pkg: &Package,
    checks: &super::types::Checks,
    names: &super::Names<'_>,
    errors: &mut Vec<String>,
) -> Vec<String> {
    let (mut nodes, ids) = declarations(pkg);
    let mut users = vec![Vec::new(); nodes.len()];
    for i in 0..nodes.len() {
        let (prior, rest) = nodes.split_at_mut(i);
        let node = &mut rest[0];
        // var a,b = f() checks one expression for both names. A reference
        // to b while checking a triggers a separate, recursive check of b.
        if !node.constant
            && let Some(prev) = prior.last()
            && std::ptr::eq(prev.expr, node.expr)
        {
            node.deps.clone_from(&prev.deps);
        } else {
            let start = errors.len();
            let refs = references(e, pkg, checks, node, &ids, names, errors);
            if !node.constant && start < errors.len() {
                // A reference to another name in the declaration starts checking
                // the same expression at that point. Each name is entered once.
                let resumes: Vec<_> = refs
                    .into_iter()
                    .filter(|&(j, _)| j > i && std::ptr::eq(rest[j - i].expr, rest[0].expr))
                    .map(|(_, at)| at - start)
                    .collect();
                if !resumes.is_empty() {
                    let messages = errors.split_off(start);
                    for &at in &resumes {
                        errors.extend_from_slice(&messages[..at]);
                    }
                    errors.extend_from_slice(&messages);
                    for at in resumes.into_iter().rev() {
                        errors.extend_from_slice(&messages[at..]);
                    }
                }
            }
        }
        for &j in &rest[0].deps {
            users[j].push(i);
        }
    }
    // Report initialization cycles after deferred type checks.
    let mut cycles = Vec::new();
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
            report_cycle(&nodes, i, &mut cycles);
        }
        for &j in &users[i] {
            let var = !nodes[j].constant;
            if queue.remove(&(var, pending[j], j)) {
                pending[j] -= 1;
                queue.insert((var, pending[j], j));
            }
        }
    }
    cycles
}

// Type positions are checked separately in types.rs. The outer array
// keeps its keys, but a keyed struct field is not a value reference.
fn visit(
    expr: &Expr,
    file: &File,
    checks: &super::types::Checks,
    in_bound: bool,
    f: &mut dyn FnMut(&Expr, bool) -> bool,
) {
    ast::inspect_exprs(expr, &mut |x| match x {
        _ if checks.unused_args.contains(&std::ptr::from_ref(x)) || !f(x, in_bound) => false,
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
                visit(base, file, checks, in_bound, f);
            }
            false
        }
        Expr::CompositeLit { typ, elts, .. } => {
            if let Some(t) = typ {
                visit_bounds(t, file, checks, f);
            }
            for elt in elts {
                visit(elt, file, checks, in_bound, f);
            }
            false
        }
        Expr::FuncLit { .. } => false,
        Expr::FuncType(_)
        | Expr::InterfaceType { .. }
        | Expr::StructType { .. }
        | Expr::MapType { .. }
        | Expr::ArrayType { .. }
        | Expr::ChanType { .. } => {
            visit_bounds(x, file, checks, f);
            false
        }
        Expr::TypeAssert { x, .. } => {
            visit(x, file, checks, in_bound, f);
            false
        }
        _ => true,
    });
}

// Type checking already diagnoses bound operands. Only their value
// dependencies belong here. array_length excludes bare nonconstants.
fn visit_bounds(
    typ: &Expr,
    file: &File,
    checks: &super::types::Checks,
    f: &mut dyn FnMut(&Expr, bool) -> bool,
) {
    ast::inspect_exprs(typ, &mut |t| {
        if let Expr::ArrayType { len, elt, .. } = t {
            if let Some(n) = len
                && !matches!(n.as_ref(), Expr::Ellipsis { .. })
            {
                visit(n, file, checks, true, f);
            }
            visit_bounds(elt, file, checks, f);
            return false;
        }
        true
    });
}

pub(super) fn members(pkg: &Package) -> impl Iterator<Item = &str> {
    pkg.files
        .iter()
        .flat_map(|f| &f.ast.decls)
        .flat_map(package_names)
        .map(|id| id.name.as_str())
}

pub(super) fn exports(pkg: &Package) -> impl Iterator<Item = &str> {
    members(pkg).filter(|name| exported(name))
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
) -> Vec<(usize, usize)> {
    let mut refs = Vec::new();
    if checks
        .invalid_const
        .contains(&std::ptr::from_ref(node.expr))
    {
        return refs;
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
    let inherited = (node.expr.pos() < node.name.pos()).then(|| node.name.pos());
    visit(node.expr, file, checks, false, &mut |expr, in_bound| {
        let key = std::ptr::from_ref(expr);
        if !in_bound && let Some(messages) = checks.argument_errors.get(&(key, inherited)) {
            errors.extend_from_slice(messages);
        }
        if checks.applications.contains_key(&key) {
            return false;
        }
        if let Expr::Selector { x, .. } = expr
            && matches!(x.as_ref(), Expr::Ident(id) if file.imports.contains_key(&id.name))
        {
            // The type checker resolved this package member as an operand.
            return false;
        }
        let Expr::Ident(id) = expr else {
            return true;
        };
        let name = id.name.as_str();
        if let Some(&j) = ids.get(name) {
            if node.deps.insert(j) {
                refs.push((j, errors.len()));
            }
            return false;
        }
        if in_bound || file.imports.contains_key(name) || declared(pkg, file, &dots, names, name) {
            return false;
        }
        let direct =
            node.expr.unparen().pos() == id.pos() && matches!(node.expr.unparen(), Expr::Ident(_));
        let Some((at, message)) = name_error(e, file, expr, node.constant, direct) else {
            return false;
        };
        errors.push(format!("{}: {message}", position(at)));
        false
    });
    refs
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
