//! Source scopes used by the editor. An incomplete value still binds its label.
//! Lexical lookup sees enclosing scopes, while selectors follow only members.
use super::session::{Session, range};
use cuecue_syntax::{
    FileId, Span,
    ast::{Ast, BinaryOp, Clause, Decl, ExprId, ExprKind as E, Label, Slice, UnaryOp},
    literal, scope,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

type Id = usize;

#[derive(Default)]
struct Node {
    parent: Option<Id>,
    vars: HashMap<String, Id>,
    fields: HashMap<String, Id>,
    links: Vec<Id>,
    edge: Option<Edge>,
    owner: Option<Id>,
}

// A path starts at a lexical binding or an import. Each subsequent
// selector must resolve against the preceding value, not its parent.
enum Edge {
    Name(Id, String),
    Member(Id, String),
    Builtin(String),
}

#[derive(Default)]
struct Cursor {
    start: usize,
    vars: Option<Id>,
    fields: Option<Id>,
    suffix: bool,
    receiver: Option<Id>,
}

#[derive(Default)]
struct Graph {
    nodes: Vec<Node>,
    cursor: Cursor,
    invalid_import: bool,
    packages: HashMap<String, Id>,
}

impl Graph {
    fn new_node(&mut self, parent: Option<Id>) -> Id {
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent,
            ..Node::default()
        });
        id
    }

    fn bind(&mut self, scope: Id, name: &str) -> Id {
        if let Some(&v) = self.nodes[scope].vars.get(name) {
            return v;
        }
        let v = self.new_node(None);
        self.nodes[scope].vars.insert(name.to_owned(), v);
        v
    }

    fn lookup(&self, mut scope: Id, name: &str) -> Option<Id> {
        loop {
            let n = &self.nodes[scope];
            if name == "self"
                && let Some(owner) = n.owner
            {
                return Some(owner);
            }
            if let Some(v) = n.vars.get(name) {
                return Some(*v);
            }
            if let Some(v) = n.fields.get(name) {
                return Some(*v);
            }
            scope = n.parent?;
        }
    }

    // Follow each reference once per remaining selector path. This includes
    // alternatives and embeddings without evaluating a possibly cyclic value.
    fn members(&self, root: Id) -> BTreeMap<String, String> {
        let mut names = BTreeMap::new();
        let mut todo = vec![(root, Vec::<(Id, &str)>::new())];
        let mut seen = HashSet::new();
        while let Some((id, mut path)) = todo.pop() {
            if !seen.insert((id, path.clone())) {
                continue;
            }
            let n = &self.nodes[id];
            todo.extend(n.links.iter().map(|&v| (v, path.clone())));
            match &n.edge {
                Some(Edge::Name(scope, name)) => {
                    if let Some(v) = self.lookup(*scope, name) {
                        todo.push((v, path.clone()));
                    }
                }
                Some(Edge::Member(base, name))
                    if !path.iter().any(|&(selector, _)| selector == id) =>
                {
                    let mut next = path.clone();
                    next.push((id, name));
                    todo.push((*base, next));
                }
                Some(Edge::Builtin(module)) if path.is_empty() => {
                    names.extend(super::builtins::members(module));
                }
                _ => (),
            }
            if let Some((_, key)) = path.pop() {
                if let Some(&v) = n.fields.get(key) {
                    todo.push((v, path));
                }
            } else {
                for name in n.fields.keys() {
                    names.entry(name.clone()).or_default();
                }
            }
        }
        names
    }

    fn package(&mut self, pkg: &cuecue::Instance, active: &str, at: usize) -> Id {
        let key = pkg.key();
        if let Some(&id) = self.packages.get(&key) {
            return id;
        }
        let root = self.new_node(None);
        self.packages.insert(key, root);
        for f in pkg.files.iter().chain(&pkg.invalid_files) {
            self.file(
                root,
                Some(pkg),
                &f.parsed.ast,
                &f.src,
                (f.path == active).then_some(at),
            );
        }
        root
    }

    fn file(
        &mut self,
        root: Id,
        pkg: Option<&cuecue::Instance>,
        ast: &Ast,
        src: &str,
        at: Option<usize>,
    ) {
        let file = self.new_node(Some(root));
        for spec in &ast[ast.file.imports] {
            let Some(path) = scope::go_unquote(spec.path.text(src)) else {
                self.invalid_import |= at.is_some();
                continue;
            };
            let name = spec.name.map_or_else(
                || scope::import_qualifier(&path),
                |id| ast.name(id.name).to_owned(),
            );
            if name.is_empty() || name == "_" {
                continue;
            }
            let target = if let Some((_, import)) =
                pkg.and_then(|p| p.imports.iter().find(|(k, _)| *k == path))
            {
                self.package(import, "", 0)
            } else {
                let id = self.new_node(None);
                self.nodes[id].edge = Some(Edge::Builtin(path));
                id
            };
            self.nodes[file].vars.insert(name, target);
        }
        let source = Source { ast, src, at };
        if let Some(pos) = at {
            self.cursor = Cursor {
                start: pos,
                fields: Some(root),
                vars: None,
                ..Cursor::default()
            };
            if ast.file.package.is_some_and(|p| pos <= p.span.end as usize)
                || ast[ast.file.imports]
                    .iter()
                    .any(|s| source.contains(s.span))
            {
                self.cursor = Cursor::default();
            }
        }
        source.decls(self, root, file, ast.file.decls);
    }

    fn items(&self, src: &str, at: usize) -> Value {
        let mut items = BTreeMap::new();
        let c = &self.cursor;
        let edit = range(src, c.start, at);
        let mut add = |name: &str, kind: u8, suffix: bool, detail: &str| {
            if name.starts_with("__") {
                return;
            }
            let label = if literal::is_valid_ident(name) {
                name.to_owned()
            } else {
                literal::go_quote(name)
            };
            let kind = if detail.is_empty() { kind } else { 3 };
            let text = if suffix {
                format!("{label}: ")
            } else {
                label.clone()
            };
            let mut item =
                json!({"label":label,"kind":kind,"textEdit":{"range":edit,"newText":text}});
            if !detail.is_empty() {
                item["detail"] = json!(detail);
            }
            items.insert((label, kind), item);
        };
        let mut scope = c.vars;
        while let Some(id) = scope {
            for name in self.nodes[id].vars.keys() {
                add(name, 6, false, "");
            }
            scope = self.nodes[id].parent;
        }
        for (root, kind) in [(c.fields, 5), (c.receiver, 6)] {
            if let Some(id) = root {
                for (name, detail) in self.members(id) {
                    add(&name, kind, c.suffix, &detail);
                }
            }
        }
        json!({"isIncomplete":false,"items":items.into_values().collect::<Vec<_>>()})
    }
}

struct Source<'a> {
    ast: &'a Ast,
    src: &'a str,
    at: Option<usize>,
}
impl Source<'_> {
    fn contains(&self, s: Span) -> bool {
        self.at
            .is_some_and(|at| (s.start as usize..=s.end as usize).contains(&at))
    }

    // Go has no End position for a missing closer, except that an
    // unfinished struct extends through its final declaration.
    fn end(&self, mut x: ExprId) -> Option<u32> {
        let a = self.ast;
        loop {
            let decls = match a[x].kind {
                E::Binary { y, .. } | E::Unary { x: y, .. } | E::Alias { expr: y, .. } => {
                    x = y;
                    continue;
                }
                E::Struct { decls, .. }
                    if a.is_unclosed(x)
                        || !a[x].span.text(self.src).starts_with('{')
                            && !a[x].span.text(self.src).starts_with("#{") =>
                {
                    decls
                }
                _ if a.is_unclosed(x) => return None,
                _ => return Some(a[x].span.end),
            };
            x = match *a[decls].last()? {
                Decl::Field(f) => f.value,
                Decl::Embed(e) | Decl::Comprehension(e) | Decl::Let { expr: e, .. } => e,
                Decl::Attribute(t) => return Some(t.span.end),
                Decl::Ellipsis(span) | Decl::Bad(span) => return Some(span.end),
                _ => return None,
            };
        }
    }

    fn decls(&self, graph: &mut Graph, target: Id, scope: Id, decls: Slice<Decl>) {
        let ast = self.ast;
        for decl in &ast[decls] {
            match *decl {
                Decl::Field(f) => {
                    let label = match f.label {
                        Label::Ident(i) => Some(ast.name(i.name).to_owned()),
                        Label::String(e) => scope::go_unquote(ast[e].span.text(self.src)),
                        _ => None,
                    };
                    let node = if let Some(name) = label {
                        let id = if let Some(&id) = graph.nodes[target].fields.get(&name) {
                            id
                        } else {
                            let id = graph.new_node(None);
                            graph.nodes[target].fields.insert(name.clone(), id);
                            id
                        };
                        graph.nodes[scope].vars.insert(name, id);
                        id
                    } else {
                        graph.new_node(None)
                    };
                    if let Some(alias) = f.alias.or(f.postfix_alias.map(|p| p.field)) {
                        graph.nodes[scope]
                            .vars
                            .insert(ast.name(alias.name).to_owned(), node);
                    }
                    let inside = self.at.filter(|&at| {
                        at >= f.span.start as usize
                            && (self.end(f.value).is_some_and(|end| at <= end as usize)
                                || ast[f.attrs].iter().any(|t| self.contains(t.span)))
                    });
                    if let Some(at) = inside {
                        let mut cursor = Cursor {
                            start: at,
                            ..Cursor::default()
                        };
                        match f.label {
                            Label::String(i) if self.contains(ast[i].span) => {
                                cursor.start = ast[i].span.start as usize;
                                cursor.vars = Some(scope);
                            }
                            Label::Ident(i) if self.contains(i.span) => {
                                cursor.start = i.span.start as usize;
                                cursor.fields = Some(target);
                            }
                            _ if at == f.span.start as usize => {
                                cursor.fields = Some(target);
                                cursor.suffix = true;
                            }
                            _ if at <= ast[f.value].span.start as usize
                                && self.src[f.span.start as usize..at].contains(':') =>
                            {
                                cursor.vars = Some(scope);
                                cursor.fields = Some(node);
                                cursor.suffix = true;
                            }
                            _ => (),
                        }
                        graph.cursor = cursor;
                    }
                    if let Label::Dynamic(e) | Label::Pattern(e) | Label::String(e) = f.label
                        && !matches!(ast[e].kind, E::String)
                    {
                        self.expr(graph, scope, e, None);
                    }
                    let e = Source {
                        at: inside,
                        ..*self
                    }
                    .expr(graph, scope, f.value, Some(node));
                    graph.nodes[node].links.push(e);
                }
                Decl::Embed(x) | Decl::Comprehension(x) => {
                    let e = self.expr(graph, scope, x, Some(target));
                    graph.nodes[target].links.push(e);
                }
                Decl::Let { ident, expr, .. } => {
                    let node = graph.bind(scope, ast.name(ident.name));
                    let e = self.expr(graph, scope, expr, None);
                    graph.nodes[node].links.push(e);
                }
                Decl::Attribute(attr) if self.contains(attr.span) => {
                    graph.cursor = Cursor::default();
                }
                _ => (),
            }
        }
    }

    fn expr(&self, graph: &mut Graph, scope: Id, x: ExprId, field: Option<Id>) -> Id {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            self.visit(graph, scope, x, field)
        })
    }

    fn visit(&self, graph: &mut Graph, scope: Id, x: ExprId, field: Option<Id>) -> Id {
        let ast = self.ast;
        let node = graph.new_node(None);
        let expr = ast[x];
        let pos = self.at.filter(|_| self.contains(expr.span));
        if let Some(at) = pos {
            graph.cursor = Cursor {
                start: at,
                vars: Some(scope),
                ..Cursor::default()
            };
        }
        match expr.kind {
            E::Ident(name) => {
                graph.nodes[node].edge = Some(Edge::Name(scope, ast.name(name).to_owned()));
                if pos.is_some() {
                    graph.cursor.start = expr.span.start as usize;
                    graph.cursor.fields = field;
                    graph.cursor.suffix = true;
                }
            }
            E::Struct { decls, .. } => {
                let owner = field.unwrap_or(node);
                graph.nodes[node].owner = Some(owner);
                if let Some(at) = pos {
                    if at == expr.span.end as usize && expr.span.text(self.src).ends_with('}') {
                        graph.cursor = Cursor::default();
                    } else {
                        graph.cursor.fields = Some(owner);
                        graph.cursor.suffix = at == expr.span.start as usize;
                    }
                }
                graph.nodes[node].parent = Some(scope);
                self.decls(graph, owner, node, decls);
            }
            E::Selector { x, sel, quoted } => {
                let base = self.expr(graph, scope, x, None);
                let name = ast.name(sel.name);
                graph.nodes[node].edge = Some(Edge::Member(
                    base,
                    if quoted {
                        scope::go_unquote(name).unwrap_or_default()
                    } else {
                        name.to_owned()
                    },
                ));
                if let Some(at) = self.at
                    && at > ast[x].span.end as usize
                    && at <= sel.span.end as usize
                {
                    graph.cursor = Cursor {
                        start: at.min(sel.span.start as usize),
                        receiver: Some(base),
                        ..Cursor::default()
                    };
                }
            }
            E::Index { x, index } => {
                let base = self.expr(graph, scope, x, None);
                let key = ast[index].span.text(self.src);
                if matches!(ast[index].kind, E::String | E::Int) {
                    graph.nodes[node].edge = Some(Edge::Member(
                        base,
                        scope::go_unquote(key).unwrap_or_else(|| format!("__{key}")),
                    ));
                    if self.contains(ast[index].span) {
                        graph.cursor = Cursor {
                            start: ast[index].span.start as usize,
                            receiver: Some(base),
                            ..Cursor::default()
                        };
                    }
                } else {
                    self.expr(graph, scope, index, None);
                }
            }
            E::List { elems, .. } => {
                for (i, &e) in ast[elems].iter().enumerate() {
                    let slot = graph.new_node(None);
                    let child = self.expr(graph, scope, e, Some(slot));
                    graph.nodes[slot].links.push(child);
                    graph.nodes[node].fields.insert(format!("__{i}"), slot);
                }
            }
            E::Unary {
                op: UnaryOp::Default,
                x: e,
            }
            | E::Paren(e)
            | E::Optional(e)
            | E::Open(e)
            | E::Alias { expr: e, .. }
            | E::Ellipsis(Some(e)) => {
                let child = self.expr(graph, scope, e, field);
                graph.nodes[node].links.push(child);
            }
            E::Unary { x, .. } => {
                self.expr(graph, scope, x, None);
            }
            E::Binary { op, x, y } => {
                let joined = matches!(op, BinaryOp::Or | BinaryOp::And);
                for e in [x, y] {
                    let child = self.expr(graph, scope, e, if joined { field } else { None });
                    if joined {
                        graph.nodes[node].links.push(child);
                    }
                }
            }
            E::Call { func, args, .. } => {
                self.expr(graph, scope, func, None);
                for arg in &ast[args] {
                    self.expr(graph, scope, arg.value, None);
                }
            }
            E::Slice { x, lo, hi } => {
                for e in [Some(x), lo, hi].into_iter().flatten() {
                    self.expr(graph, scope, e, None);
                }
            }
            E::Interpolation { exprs, .. } => {
                if pos.is_some() {
                    graph.cursor = Cursor::default();
                }
                for &e in &ast[exprs] {
                    self.expr(graph, scope, e, None);
                }
            }
            E::Comprehension(c) => {
                let mut local = scope;
                for clause in &ast[c.clauses] {
                    let (key, value, source) = match *clause {
                        Clause::For {
                            key, value, source, ..
                        } => (key, Some(value), source),
                        Clause::Let { ident, expr, .. }
                        | Clause::Try {
                            binding: Some((ident, expr)),
                            ..
                        } => (None, Some(ident), expr),
                        Clause::If { condition, .. } => (None, None, condition),
                        _ => continue,
                    };
                    let source = self.expr(graph, local, source, None);
                    local = graph.new_node(Some(local));
                    if let Some(k) = key {
                        graph.bind(local, ast.name(k.name));
                    }
                    if let Some(i) = value {
                        let target = graph.bind(local, ast.name(i.name));
                        if matches!(clause, Clause::Let { .. }) {
                            graph.nodes[target].links.push(source);
                        }
                    }
                }
                let body = self.expr(graph, local, c.value, field);
                graph.nodes[node].links.push(body);
                if let Some(other) = c.fallback {
                    let e = self.expr(graph, scope, other, field);
                    graph.nodes[node].links.push(e);
                }
            }
            E::Func(f) => {
                let local = graph.new_node(Some(scope));
                for p in &ast[f.params] {
                    if let Some(label) = p.label {
                        graph.bind(local, ast.name(label.name));
                        if self.contains(label.span) {
                            graph.cursor = Cursor::default();
                        }
                    }
                    self.expr(graph, local, p.value, None);
                    if let Some(d) = p.default {
                        self.expr(graph, local, d, None);
                    }
                }
                for e in [f.ret, f.body].into_iter().flatten() {
                    self.expr(graph, local, e, None);
                }
            }
            E::Bad | E::String | E::Int | E::Float | E::Bool(_) | E::Null | E::Bottom
                if pos.is_some_and(|at| at < expr.span.end as usize) =>
            {
                graph.cursor = Cursor::default();
            }
            _ => (),
        }
        node
    }
}

impl Session {
    pub(super) fn completion(&self, uri: &str, src: &str, at: usize) -> Value {
        let mut graph = Graph::default();
        if let Ok(pkg) = self.source_package(uri, src)
            && let Some(instance) = &pkg.instance
        {
            graph.package(instance, &pkg.key, at);
        } else {
            let parsed = cuecue_syntax::parse_file(src, FileId(0));
            let root = graph.new_node(None);
            graph.file(root, None, &parsed.ast, src, Some(at));
        }
        if graph.invalid_import {
            return Value::Null;
        }
        graph.items(src, at)
    }
}
