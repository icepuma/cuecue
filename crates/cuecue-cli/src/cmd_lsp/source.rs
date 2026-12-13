//! Source scopes used by the editor. An incomplete value still binds its label.
//! Lexical lookup sees enclosing scopes, while selectors follow only members.
mod data;
mod embed;
mod index;
use super::session::{Session, range};
use cuecue_load::FileKind;
use cuecue_syntax::{
    FileId, Span,
    ast::{Ast, BinaryOp, Clause, Decl, ExprId, ExprKind as E, Label, Slice, UnaryOp},
    literal, scope,
};
use index::Role;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

type Id = usize;

#[derive(Default)]
struct Node {
    parent: Option<Id>,
    vars: HashMap<String, Id>,
    fields: HashMap<String, Id>,
    links: Vec<Id>,
    edge: Option<Edge>,
    owner: Option<Id>,
    ellipsis: Option<Id>,
}

// A path starts at a lexical binding or an import. Each subsequent
// selector must resolve against the preceding value, not its parent.
enum Edge {
    Name(Id, String),
    Member(Id, String),
    Call(Id, Id),
}

impl Node {
    fn member(&self, name: &str) -> Option<Id> {
        // Ellipses constrain missing members, never function parameters.
        self.fields.get(name).copied().or(if name == "__params" {
            None
        } else {
            self.ellipsis
        })
    }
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
struct Graph<'a> {
    encoding: Option<FileKind>,
    index: Option<index::Index<'a>>,
    workspace: HashMap<String, &'a cuecue::Instance>,
    nodes: Vec<Node>,
    cursor: Cursor,
    invalid_import: bool,
    // Suggestions include quoted labels, but only from the current file.
    labels: HashMap<Id, Vec<(String, Id)>>,
    signatures: HashMap<Id, String>,
    packages: HashMap<String, Id>,
    parents: HashMap<Id, (Id, String)>,
    targets: HashMap<(Id, u32), Id>,
    data: HashMap<String, Id>,
    embedders: HashMap<Id, Vec<Id>>,
    documents: Vec<cuecue_encoding::Data<'a>>,
    values: HashMap<Id, (usize, cuecue_encoding::NodeId)>,
}

impl<'a> Graph<'a> {
    fn navigating(&self) -> bool {
        self.index.as_ref().is_some_and(index::Index::navigating)
    }
    fn site(&mut self, file: usize, span: Span, node: Id, role: Role) {
        if let Some(index) = &mut self.index {
            index.site(file, span, node, role);
        }
    }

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
            scope = n.parent?;
        }
    }

    // Follow each reference once per remaining selector path. This includes
    // alternatives and embeddings without evaluating a possibly cyclic value.
    fn expand(&self, root: Id) -> Vec<Id> {
        let mut nodes = Vec::new();
        let mut todo = vec![(root, Vec::<Id>::new())];
        let mut seen = HashSet::new();
        while let Some((id, mut path)) = todo.pop() {
            if !seen.insert((id, path.clone())) {
                continue;
            }
            let n = &self.nodes[id];
            todo.extend(n.links.iter().map(|&v| (v, path.clone())));
            if let Some(Edge::Member(base, _) | Edge::Call(base, _)) = &n.edge
                && !path.contains(&id)
            {
                let mut next = path.clone();
                next.push(id);
                todo.push((*base, next));
            }
            if let Some(Edge::Name(scope, name)) = &n.edge {
                if let Some(v) = self.lookup(*scope, name) {
                    todo.push((v, path.clone()));
                } else if name == "close"
                    && let Some(&call) = path.last()
                    && let Some(Edge::Call(_, argument)) = self.nodes[call].edge
                {
                    // Only the predeclared close preserves its argument. Follow
                    // aliases and respect a local declaration named close.
                    path.pop();
                    todo.push((argument, path));
                    continue;
                }
            }
            if let Some(selector) = path.pop() {
                if let Some(Edge::Member(_, key)) = &self.nodes[selector].edge
                    && let Some(v) = n.member(key)
                {
                    todo.push((v, path));
                }
            } else {
                nodes.push(id);
            }
        }
        nodes
    }

    fn members(&self, root: Id) -> BTreeMap<String, String> {
        let mut names = BTreeMap::<String, String>::new();
        for id in self.expand(root) {
            for (name, target) in &self.nodes[id].fields {
                if !name.starts_with("__") {
                    let detail = names.entry(name.clone()).or_default();
                    if let Some(sig) = self.signatures.get(target) {
                        detail.clone_from(sig);
                    }
                }
            }
        }
        names
    }

    fn builtin(&mut self, path: &str) -> Id {
        if let Some(&id) = self.packages.get(path) {
            return id;
        }
        let id = self.new_node(None);
        self.packages.insert(path.to_owned(), id);
        if let Some(src) = cuecue::builtin_source(path) {
            let parsed = cuecue_syntax::parse_file(src, FileId(0));
            self.file(
                id,
                None,
                &Arc::new(parsed),
                src,
                None,
                &format!("cue-stdlib/{path}.cue"),
            );
        }
        id
    }

    fn package(&mut self, pkg: &'a cuecue::Instance, active: &str, at: usize) -> Id {
        let key = pkg.key();
        let pkg = self.workspace.get(&key).copied().unwrap_or(pkg);
        if let Some(&id) = self.packages.get(&key) {
            return id;
        }
        let root = self.new_node(None);
        self.packages.insert(key, root);
        for f in &pkg.files {
            self.file(
                root,
                Some(pkg),
                &f.parsed,
                &f.src,
                (f.path == active).then_some(at),
                &f.path,
            );
        }
        root
    }

    fn file(
        &mut self,
        root: Id,
        pkg: Option<&'a cuecue::Instance>,
        parsed: &Arc<cuecue_syntax::ParseResult>,
        src: &'a str,
        at: Option<usize>,
        path: &str,
    ) {
        let ast = &parsed.ast;
        let index = self.index.as_mut().map_or(0, |h| {
            h.file(
                path,
                src,
                Some(parsed),
                at,
                root,
                pkg.is_none() && at.is_none() && !self.data.contains_key(path),
            )
        });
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
            let target = if let Some(import) = pkg.and_then(|p| p.import(&path)) {
                self.package(import, "", 0)
            } else {
                self.builtin(&path)
            };
            if let Some(h) = &mut self.index
                && at.is_some_and(|p| {
                    (spec.span.start as usize..=spec.span.end as usize).contains(&p)
                })
            {
                h.definition = Some(target);
            }
            let binding = if self.navigating() {
                let id = self.new_node(None);
                self.nodes[id].links.push(target);
                self.site(index, spec.span, target, Role::ImportPath);
                self.site(
                    index,
                    spec.name.map_or(spec.path, |n| n.span),
                    id,
                    Role::Import(target),
                );
                id
            } else {
                target
            };
            self.nodes[file].vars.insert(name, binding);
        }
        let source = Source {
            file,
            index,
            ast,
            src,
            at,
        };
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
        if let Some(pkg) = pkg {
            for embed in &pkg.embeds {
                if pkg.files[embed.file].path == path
                    && let Ok(value) = &embed.value
                {
                    let target = self
                        .targets
                        .remove(&(file, embed.attr.start))
                        .unwrap_or(root);
                    self.attach(target, index, embed.attr, value, at);
                }
            }
        }
    }

    fn items(&self, src: &str, at: usize) -> Value {
        let mut items = BTreeMap::new();
        let c = &self.cursor;
        let edit = range(src, c.start, at);
        let mut add = |name: &str, kind: u8, suffix: bool, detail: &str| {
            if name.starts_with("__") {
                return;
            }
            let label = if self.encoding != Some(FileKind::Json) && literal::is_valid_ident(name) {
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
        // Data files cannot reference variables or select their members.
        let data = matches!(self.encoding, Some(FileKind::Json | FileKind::Yaml));
        let mut scope = if data { None } else { c.vars };
        let mut visible = HashSet::new();
        while let Some(id) = scope {
            let Some(parent) = self.nodes[id].parent else {
                break;
            };
            let labels = self
                .labels
                .get(&id)
                .into_iter()
                .flatten()
                .map(|(k, v)| (k, v));
            for (name, target) in self.nodes[id].vars.iter().chain(labels) {
                if visible.insert(name) {
                    let detail = self.signatures.get(target).map_or("", String::as_str);
                    add(name, 6, false, detail);
                }
            }
            scope = Some(parent);
        }
        for (root, kind) in [(c.fields, 5), (if data { None } else { c.receiver }, 6)] {
            if let Some(id) = root {
                for owner in self.unified(id).into_iter().chain(self.schemas(id)) {
                    for (name, detail) in self.members(owner) {
                        add(&name, kind, c.suffix, &detail);
                    }
                }
            }
        }
        json!({"isIncomplete":false,"items":items.into_values().collect::<Vec<_>>()})
    }
}

struct Source<'a> {
    file: Id,
    index: usize,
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
                E::Func(f) if f.body.or(f.ret).is_some() => {
                    x = f.body.or(f.ret)?;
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
                    let data_ident = graph.encoding == Some(FileKind::Json)
                        && label.as_deref().is_some_and(literal::is_valid_ident);
                    let node = if let Some(name) = label {
                        let id = graph.child(target, &name);
                        // File-level identifiers are visible throughout the package.
                        // A quoted field supports selection but has no lexical binding.
                        let package = graph.nodes[scope].parent == Some(target);
                        let ident = matches!(f.label, Label::Ident(_));
                        if (package || !ident) && self.at.is_some() && graph.index.is_none() {
                            graph
                                .labels
                                .entry(scope)
                                .or_default()
                                .push((name.clone(), id));
                        }
                        if ident {
                            let lexical = if package { target } else { scope };
                            graph.nodes[lexical].vars.insert(name, id);
                        }
                        id
                    } else {
                        graph.new_node(None)
                    };
                    match f.label {
                        Label::Ident(i) => graph.site(self.index, i.span, node, Role::Declaration),
                        Label::String(e) if matches!(ast[e].kind, E::String) => {
                            graph.site(self.index, ast[e].span, node, Role::Declaration);
                        }
                        _ => (),
                    }
                    if let Some(alias) = f.alias.or(f.postfix_alias.map(|p| p.field)) {
                        graph.site(self.index, alias.span, node, Role::Alias);
                        graph.nodes[scope]
                            .vars
                            .insert(ast.name(alias.name).to_owned(), node);
                    }
                    if signature(ast, f.value) {
                        graph
                            .signatures
                            .entry(node)
                            .or_insert_with(|| cuecue_format::format_expr(ast, self.src, f.value));
                    }
                    let inside = self.at.filter(|&at| {
                        at >= f.span.start as usize
                            && (self.end(f.value).is_some_and(|end| at <= end as usize)
                                || ast[f.attrs].iter().any(|t| self.contains(t.span)))
                    });
                    if let Some(h) = &mut graph.index {
                        h.declare(node, self.index, f.value, f.span.start);
                        if inside.is_some() {
                            h.field = matches!(f.label, Label::Ident(_) | Label::String(_))
                                .then_some(node);
                            h.definition = if inside.is_some_and(|at| {
                                at < ast[f.value].span.start as usize
                                    && !self.src[f.span.start as usize..at].contains(':')
                            }) {
                                Some(node)
                            } else {
                                None
                            };
                        }
                    }
                    if let Some(at) = inside {
                        let mut cursor = Cursor {
                            start: at,
                            ..Cursor::default()
                        };
                        match f.label {
                            Label::String(i) if self.contains(ast[i].span) => {
                                let span = ast[i].span;
                                cursor.start = span.start as usize;
                                if data_ident && at < span.end as usize {
                                    cursor.fields = Some(target);
                                } else if graph.encoding == Some(FileKind::Json)
                                    && at == cursor.start
                                {
                                    cursor.fields = Some(target);
                                    cursor.suffix = true;
                                } else {
                                    cursor.vars = Some(scope);
                                }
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
                        let expr = if let E::Alias { expr, .. } = ast[e].kind {
                            expr
                        } else {
                            e
                        };
                        self.expr(graph, scope, expr, None);
                    }
                    let key_alias = if let Label::Pattern(e) = f.label
                        && let E::Alias { ident, .. } = ast[e].kind
                    {
                        Some(ident)
                    } else {
                        f.postfix_alias.and_then(|a| a.label)
                    };
                    let scope = if let Some(k) = key_alias
                        && ast.name(k.name) != "_"
                    {
                        let local = graph.new_node(Some(scope));
                        let key = graph.bind(local, ast.name(k.name));
                        graph.site(self.index, k.span, key, Role::Declaration);
                        local
                    } else {
                        scope
                    };
                    let e = Source {
                        at: inside,
                        ..*self
                    }
                    .expr(graph, scope, f.value, Some(node));
                    graph.nodes[node].links.push(e);
                    for attr in &ast[f.attrs] {
                        if attr.name(self.src) == "embed" {
                            graph.targets.insert((self.file, attr.span.start), node);
                        }
                        if self.contains(attr.span) {
                            graph.cursor = if inside == Some(attr.span.end as usize) {
                                Cursor {
                                    start: attr.span.end as usize,
                                    vars: Some(scope),
                                    ..Cursor::default()
                                }
                            } else {
                                Cursor::default()
                            };
                        }
                    }
                }
                Decl::Embed(x) | Decl::Comprehension(x) => {
                    let e = self.expr(graph, scope, x, Some(target));
                    graph.nodes[target].links.push(e);
                }
                Decl::Let { ident, expr, .. } => {
                    let node = graph.bind(scope, ast.name(ident.name));
                    graph.site(self.index, ident.span, node, Role::Declaration);
                    if let Some(h) = &mut graph.index {
                        h.declare(node, self.index, expr, ident.span.start);
                        if self.contains(ast[expr].span) {
                            h.field = None;
                        }
                    }
                    let e = self.expr(graph, scope, expr, None);
                    graph.nodes[node].links.push(e);
                }
                Decl::Attribute(attr) if attr.name(self.src) == "embed" => {
                    graph.targets.insert((self.file, attr.span.start), target);
                    if self.contains(attr.span) {
                        graph.cursor = if self.at == Some(attr.span.end as usize) {
                            Cursor {
                                start: attr.span.end as usize,
                                fields: Some(target),
                                vars: graph.nodes[scope].parent,
                                ..Cursor::default()
                            }
                        } else {
                            Cursor::default()
                        };
                    }
                }
                Decl::Attribute(attr) if self.contains(attr.span) => {
                    graph.cursor = Cursor::default();
                }
                _ => (),
            }
        }
    }

    // A selector owns the gap after its separator through the next
    // separator. Only the actual name is editable.
    fn path_cursor(
        &self,
        graph: &mut Graph,
        whole: Span,
        (x, base): (ExprId, Id),
        (token, member): (Span, Id),
    ) {
        let from = self.ast[x].span.end as usize;
        if let Some(at) = self.at
            && at > from
            && at <= whole.end as usize
            && let Some(h) = &mut graph.index
            && h.navigating()
        {
            let Some(gap) = self.src.get(from..token.start as usize) else {
                return;
            };
            let separator = cuecue_syntax::lexer::Scanner::new(gap, FileId(0)).scan();
            h.reference = Some(if at <= from + separator.span.start as usize {
                base
            } else {
                member
            });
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
        if let Some(h) = &mut graph.index {
            h.expression(self.index, x, node, pos);
        }
        if let Some(at) = self.at
            && (pos.is_some()
                || (at < expr.span.start as usize
                    && ast
                        .function_start(x)
                        .is_some_and(|start| start as usize <= at)))
        {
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
                        graph.cursor.suffix = at == expr.span.start as usize
                            && !(graph.encoding == Some(FileKind::Json)
                                && graph.nodes[scope].parent == field);
                    }
                }
                graph.nodes[node].parent = Some(scope);
                self.decls(graph, owner, node, decls);
            }
            E::Selector { x, sel, quoted } => {
                let base = self.expr(graph, scope, x, None);
                self.path_cursor(graph, expr.span, (x, base), (sel.span, node));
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
                    self.path_cursor(graph, expr.span, (x, base), (ast[index].span, node));
                    graph.nodes[node].edge = Some(Edge::Member(
                        base,
                        scope::go_unquote(key).unwrap_or_else(|| format!("__{key}")),
                    ));
                    if self.at.is_some_and(|p| {
                        (ast[index].span.start as usize..=expr.span.end as usize).contains(&p)
                    }) {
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
                    if matches!(ast[e].kind, E::Ellipsis(_)) {
                        let child = self.expr(graph, scope, e, Some(slot));
                        graph.nodes[slot].links.push(child);
                        graph.nodes[node].ellipsis = Some(slot);
                        continue;
                    }
                    let name = format!("__{i}");
                    graph
                        .parents
                        .insert(slot, (field.unwrap_or(node), name.clone()));
                    if let Some(h) = &mut graph.index {
                        // Go represents a list slot with the synthetic identifier __N.
                        let start = ast[e].span.start;
                        let len = u32::try_from(name.len()).unwrap_or_default();
                        h.site(
                            self.index,
                            Span::new(start, start.saturating_add(len)),
                            slot,
                            Role::Element,
                        );
                        h.declare(slot, self.index, e, ast[e].span.start);
                        if self.contains(ast[e].span) {
                            h.field = Some(slot);
                        }
                    }
                    let child = self.expr(graph, scope, e, Some(slot));
                    graph.nodes[slot].links.push(child);
                    graph.nodes[node].fields.insert(name, slot);
                }
            }
            E::Unary {
                op: UnaryOp::Default,
                x: e,
            }
            | E::Paren(e)
            | E::Optional(e)
            | E::Open(e)
            | E::Ellipsis(Some(e)) => {
                let child = self.expr(graph, scope, e, field);
                graph.nodes[node].links.push(child);
            }
            E::Alias { ident, expr } => {
                let local = graph.new_node(Some(scope));
                let alias = graph.bind(local, ast.name(ident.name));
                graph.site(self.index, ident.span, alias, Role::Declaration);
                graph.nodes[alias].links.push(field.unwrap_or(node));
                let child = self.expr(graph, local, expr, field);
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
                        // The sibling operand also covers the active list slot.
                        // Hover includes both the list constraint and the slot.
                        if pos.is_some()
                            && matches!(ast[e].kind, E::List { .. })
                            && let Some(h) = &mut graph.index
                            && let Some(active) = h.field
                            && graph.nodes[child].fields.values().any(|&v| v == active)
                        {
                            h.list_constraint = field;
                        }
                    }
                }
                // Both operands share the field's scope. Only the start
                // of the whole value can introduce another field chain.
                if joined && let Some(at) = pos {
                    if at == expr.span.start as usize
                        && field.is_some()
                        && graph.cursor.vars.is_some()
                    {
                        graph.cursor.fields = field;
                        graph.cursor.suffix = true;
                    } else if at == ast[y].span.start as usize
                        && matches!(ast[y].kind, E::Struct { .. })
                    {
                        graph.cursor.suffix = false;
                    } else if at > ast[x].span.end as usize
                        && at < ast[y].span.start as usize
                        && matches!(ast[x].kind, E::Struct { .. })
                        && matches!(ast[y].kind, E::Struct { .. })
                    {
                        graph.cursor = Cursor::default();
                    }
                }
            }
            E::Call {
                func,
                args,
                partial,
            } => {
                let callee = self.expr(graph, scope, func, None);
                if partial {
                    graph.nodes[node].links.push(callee);
                }
                for arg in &ast[args] {
                    if let Some(label) = arg.label
                        && (self.contains(label.span)
                            || (graph.navigating() && !ast.is_unclosed(x)))
                    {
                        let params = graph.new_node(None);
                        graph.nodes[params].edge =
                            Some(Edge::Member(callee, "__params".to_owned()));
                        if let Some(h) = &mut graph.index {
                            let key = graph.nodes.len();
                            graph.nodes.push(Node {
                                edge: Some(Edge::Member(params, ast.name(label.name).to_owned())),
                                ..Node::default()
                            });
                            h.site(self.index, label.span, key, Role::Reference);
                            if self.contains(label.span) {
                                h.reference = Some(key);
                            }
                        }
                        graph.cursor = Cursor {
                            receiver: Some(params),
                            start: label.span.start as usize,
                            ..Cursor::default()
                        };
                    }
                    let slot = graph.new_node(None);
                    let value = self.expr(graph, scope, arg.value, Some(slot));
                    graph.nodes[slot].links.push(value);
                    if ast[args].len() == 1 {
                        graph.nodes[node].edge = Some(Edge::Call(callee, slot));
                    }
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
                    if let Some(h) = &mut graph.index
                        && self.contains(ast[source].span)
                    {
                        h.field = None;
                    }
                    let source = self.expr(graph, local, source, None);
                    local = graph.new_node(Some(local));
                    if let Some(k) = key {
                        let target = graph.bind(local, ast.name(k.name));
                        graph.site(self.index, k.span, target, Role::Declaration);
                    }
                    if let Some(i) = value {
                        let target = graph.bind(local, ast.name(i.name));
                        graph.site(self.index, i.span, target, Role::Declaration);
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
                if let Some(at) = self.at
                    && at >= expr.span.start as usize
                    && self.end(x).is_some_and(|end| at < end as usize)
                {
                    graph.cursor = Cursor::default();
                }
                graph.nodes[node]
                    .fields
                    .insert("__params".to_owned(), local);
                if graph.index.is_some() {
                    graph
                        .parents
                        .insert(local, (field.unwrap_or(node), "__params".to_owned()));
                }
                for p in &ast[f.params] {
                    let value = self.expr(graph, local, p.value, None);
                    if let Some(h) = &mut graph.index
                        && let Some(label) = p.label
                    {
                        graph
                            .parents
                            .insert(value, (local, ast.name(label.name).to_owned()));
                        h.site(self.index, label.span, value, Role::Declaration);
                        if let Some(alias) = p.alias {
                            h.site(self.index, alias.field.span, value, Role::Alias);
                        }
                        h.declare(value, self.index, p.value, label.span.start);
                        if self.contains(label.span) {
                            h.field = Some(value);
                            h.definition = Some(value);
                        }
                    }
                    if let Some(label) = p.label
                        && ast.name(label.name) != "_"
                    {
                        graph.nodes[local]
                            .fields
                            .insert(ast.name(label.name).to_owned(), value);
                    }
                    let alias = p.alias.map(|a| a.field);
                    if let Some(binding) = alias.filter(|a| ast.name(a.name) != "_").or(p.label)
                        && ast.name(binding.name) != "_"
                    {
                        graph.nodes[local]
                            .vars
                            .insert(ast.name(binding.name).to_owned(), value);
                    }
                    if p.label.is_some_and(|l| self.contains(l.span))
                        || p.alias.is_some_and(|a| self.contains(a.span))
                    {
                        graph.cursor = Cursor::default();
                    }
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
    pub(super) fn source_query(
        &self,
        uri: &str,
        src: &str,
        at: usize,
        method: &str,
        params: &Value,
    ) -> Value {
        let completion = method == "textDocument/completion";
        let navigation = !completion && method != "textDocument/hover";
        let mut graph = Graph {
            encoding: FileKind::of_path(uri),
            index: (!completion).then(|| index::Index::new(navigation)),
            ..Graph::default()
        };
        let data = matches!(graph.encoding, Some(FileKind::Yaml | FileKind::Json));
        let package = self.source_package(uri, src).ok();
        // Prefer the complete workspace package over a narrower imported
        // instance. The latter can omit test and tool files.
        let workspace = if (data
            || matches!(method, "textDocument/references" | "textDocument/rename"))
            && let Some(pkg) = &package
        {
            let Ok(instances) = pkg.workspace(self) else {
                return Value::Null;
            };
            instances
        } else {
            Vec::new()
        };
        graph.workspace = workspace.iter().map(|pkg| (pkg.key(), pkg)).collect();
        if let Some(pkg) = &package
            && let Some(instance) = &pkg.instance
        {
            graph.package(instance, &pkg.key, at);
        } else {
            let root = graph.new_node(None);
            let path = package.as_ref().map_or(uri, |pkg| pkg.key.as_str());
            if data {
                graph.data.insert(path.to_owned(), root);
            }
            if graph.encoding == Some(FileKind::Yaml) {
                if data::yaml(&mut graph, root, path, src, at).is_none() {
                    return Value::Null;
                }
            } else if data
                && !completion
                && let Ok(doc) = cuecue_encoding::json::decode(src, FileId(0))
            {
                let file = graph
                    .index
                    .as_mut()
                    .map_or(0, |h| h.file(path, src, None, Some(at), root, false));
                graph.add_data(root, file, FileKind::Json, doc, 0, (Some(at), None));
            } else {
                let parsed = self.parse_document(uri, src);
                graph.file(root, None, &Arc::new(parsed), src, Some(at), path);
            }
        }
        for pkg in &workspace {
            graph.package(pkg, "", 0);
        }
        if graph.invalid_import && !navigation {
            return Value::Null;
        }
        if let Some(h) = &graph.index {
            if navigation {
                return h
                    .navigate(&graph, self, package.as_ref(), method, params)
                    .unwrap_or(Value::Null);
            }
            return h.result(&graph, self, package.as_ref());
        }
        graph.items(src, at)
    }
}

// A validator has both a constraint form and an ordinary function form.
// Go's builtinSig renders the entire disjunction if either side is a function.
fn signature(ast: &Ast, expr: ExprId) -> bool {
    match ast[expr].kind {
        E::Func(_) => true,
        E::Paren(x) => signature(ast, x),
        E::Binary {
            op: BinaryOp::Or,
            x,
            y,
        } => signature(ast, x) || signature(ast, y),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::Graph;
    fn members(path: &str) -> std::collections::BTreeMap<String, String> {
        let mut graph = Graph::default();
        let package = graph.builtin(path);
        graph.members(package)
    }

    #[test]
    fn function_scopes_and_call_labels() {
        let session = super::Session::default();
        let complete = |marked: &str| {
            let at = marked.find('‸').expect("cursor");
            let src = marked.replace('‸', "");
            session.source_query(
                "untitled:test",
                &src,
                at,
                "textDocument/completion",
                &serde_json::Value::Null,
            )["items"]
                .clone()
        };
        let prefix = "@experiment(functions)\nf: func(x: int, by: int = 2) -> int: x * by\ng: f\n";
        let args = complete(&format!("{prefix}r: g(b‸y: 2, x: 4)"));
        assert_eq!(args.as_array().map(Vec::len), Some(2));
        for (i, label) in ["by", "x"].iter().enumerate() {
            assert_eq!(
                args[i],
                serde_json::json!({"label":label,"kind":6,"textEdit":{"newText":label,"range":{
                    "start":{"line":3,"character":5},"end":{"line":3,"character":6}
                }}})
            );
        }
        let items = complete(&format!("{prefix}r: f‸"));
        assert_eq!(items[0]["kind"], 3);
        assert_eq!(
            items[0]["detail"],
            "func(x: int, by: int = 2) -> int: x * by"
        );
        for text in [
            "func(x:‸ int)",
            "func(x: int =‸ 2)",
            "func(x: int) ->‸ int",
            "func(x: int) -> int:‸ x",
            "func(x: int) -> int: ‸",
        ] {
            let items = complete(&format!("@experiment(functions)\nf: {text}"));
            assert_eq!(items[1]["label"], "x", "{text}: {items}");
        }
        for text in [
            "fu‸nc()",
            "func(‸)",
            "func(x: int,‸ y: int)",
            "func(x: int) -‸> int",
        ] {
            assert_eq!(
                complete(&format!("@experiment(functions)\nf: {text}")),
                serde_json::json!([]),
                "{text}"
            );
        }
    }

    #[test]
    fn completion_resolves_predeclared_close_through_bindings() {
        let session = super::Session::default();
        for (binding, expected) in [
            ("let f = close", true),
            ("f: (close)", true),
            ("close: func(x: _): 1\nf: close", false),
        ] {
            let text = format!("@experiment(functions)\n{binding}\nx: f({{a:1}}).");
            let result = session.source_query(
                "untitled:test",
                &text,
                text.len(),
                "textDocument/completion",
                &serde_json::Value::Null,
            );
            assert_eq!(result["items"][0]["label"] == "a", expected, "{binding}");
        }
    }

    #[test]
    fn editor_signatures_include_validator_forms() {
        let strings = members("strings");
        assert_eq!(strings.len(), 34);
        assert_eq!(strings["Compare"], "func(a: string, b: string) -> int");
        assert_eq!(
            strings["MinRunes"],
            "(func(min: int) -> validator(string)) | (func(s: string, min: int) -> bool)"
        );
        let net = members("net");
        assert_eq!(net["IP"], "validator(#IP) | (func(ip: #IP) -> bool)");
        assert_eq!(net["#IP"], "");
        assert_eq!(net["IPv4len"], "");
        assert_eq!(members("tool")["Command"], "");
        assert_eq!(members("encoding/openapi")["#Info"], "");
    }
}
