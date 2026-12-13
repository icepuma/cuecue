//! Source declarations and references for hover. A field's value comes from
//! its declarations across the expansion of its parent. Expanding the field
//! itself would turn alternatives into conjuncts.
use super::super::{hover_format, package::Package};
use super::{Edge, Graph, Id, Session, range};
use cuecue_syntax::{
    ParseResult,
    ast::{BinaryOp, Decl, ExprId, ExprKind as E},
    scope::{AstNode, AstScope, ScopeTree},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::Arc,
};

struct File<'a> {
    path: String,
    src: &'a str,
    parsed: Arc<ParseResult>,
    nodes: Vec<Option<Id>>,
    chain_heads: HashMap<usize, usize>,
    at: Option<usize>,
}

#[derive(Clone, Copy)]
struct Declaration {
    file: usize,
    value: ExprId,
    start: u32,
}

#[derive(Default)]
pub(super) struct Index<'a> {
    files: Vec<File<'a>>,
    decls: HashMap<Id, Vec<Declaration>>,
    packages: HashMap<Id, Vec<usize>>,
    pub(super) parents: HashMap<Id, (Id, String)>,
    pub(super) field: Option<Id>,
    pub(super) reference: Option<Id>,
    pub(super) definition: Option<Id>,
}

impl<'a> Index<'a> {
    pub(super) fn file(
        &mut self,
        path: &str,
        src: &'a str,
        parsed: &Arc<ParseResult>,
        at: Option<usize>,
        root: Id,
    ) -> usize {
        let file = self.files.len();
        self.packages.entry(root).or_default().push(file);
        self.files.push(File {
            path: path.to_owned(),
            src,
            parsed: Arc::clone(parsed),
            nodes: vec![None; parsed.ast.expr_count()],
            chain_heads: HashMap::new(),
            at,
        });
        file
    }
    pub(super) fn declare(&mut self, node: Id, file: usize, value: ExprId, start: u32) {
        self.decls
            .entry(node)
            .or_default()
            .push(Declaration { file, value, start });
        let f = &mut self.files[file];
        let ast = &f.parsed.ast;
        if f.chain(value)
            && let E::Struct { decls, .. } = ast[value].kind
            && let Some(Decl::Field(child)) = ast[decls].first()
        {
            let start = start as usize;
            let head = f.chain_heads.get(&start).copied().unwrap_or(start);
            f.chain_heads.insert(child.span.start as usize, head);
        }
    }

    pub(super) fn expression(&mut self, file: usize, x: ExprId, node: Id, pos: Option<usize>) {
        let f = &mut self.files[file];
        f.nodes[x.0 as usize] = Some(node);
        let ast = &f.parsed.ast;
        let Some(at) = pos else { return };
        match ast[x].kind {
            E::Ident(_) | E::Selector { .. } | E::Index { .. } => self.reference = Some(node),
            E::Call { func, .. } if at > ast[func].span.end as usize => self.field = None,
            E::Interpolation { exprs, .. }
                if ast[exprs].iter().any(|e| {
                    let s = ast[*e].span;
                    (s.start as usize..=s.end as usize).contains(&at)
                }) =>
            {
                self.field = None;
            }
            E::Func(_) => self.field = None,
            _ => (),
        }
    }

    fn unified(&self, g: &Graph, id: Id) -> Vec<Id> {
        let mut path = Vec::new();
        let mut root = id;
        while let Some((parent, name)) = self.parents.get(&root) {
            path.push(name);
            root = *parent;
        }
        let mut nodes = vec![root];
        for name in path.into_iter().rev() {
            nodes = g.select(&nodes, name);
        }
        if !nodes.contains(&id) {
            nodes.push(id);
        }
        nodes
    }

    fn resolve(&self, g: &Graph, node: Id) -> Vec<Id> {
        match &g.nodes[node].edge {
            Some(Edge::Name(scope, name)) => g
                .lookup(*scope, name)
                .map_or_else(Vec::new, |v| self.unified(g, v)),
            Some(Edge::Member(base, name)) => g.select(&[*base], name),
            _ => Vec::new(),
        }
    }

    pub(super) fn result(&self, g: &Graph, session: &Session, package: Option<&Package>) -> Value {
        let refs = self.reference.map_or_else(Vec::new, |v| self.resolve(g, v));
        let definitions = self
            .definition
            .map_or_else(|| refs.clone(), |id| self.unified(g, id));
        let mut docs = BTreeMap::new();
        for id in &definitions {
            if self.reference.is_none()
                && let Some(files) = self.packages.get(id)
            {
                for &file in files {
                    let input = &self.files[file];
                    if let Some(label) = input.parsed.ast.file.package {
                        let prefix = &input.src[..label.span.start as usize];
                        if let Some(start) = prefix.rfind("package") {
                            input.document(start, session, package, &mut docs);
                        }
                    }
                }
            }
            for d in self.decls.get(id).into_iter().flatten() {
                let file = &self.files[d.file];
                if !file.chain(d.value) {
                    file.document(d.start as usize, session, package, &mut docs);
                }
            }
        }
        let mut parts: Vec<String> = docs.into_values().collect();
        if let Some(sig) = definitions.iter().find_map(|v| g.signatures.get(v)) {
            parts.insert(0, format!("```cue\n{sig}\n```"));
        } else {
            let targets = self.field.map_or(refs, |id| self.unified(g, id));
            let mut r = Renderer {
                index: self,
                graph: g,
                seen: HashSet::new(),
                budget: 257,
                inlined: 0,
            };
            let text = r.render(targets, 0);
            if r.budget < 0 {
                parts.push("Unified with: (expression too big)".into());
            } else if !text.src.is_empty() {
                let value = hover_format::format(&text.src);
                parts.push(if value.contains('\n') {
                    format!("Unified with:\n```cue\n{value}\n```")
                } else {
                    format!("Unified with: `{value}`")
                });
            }
        }
        if parts.is_empty() {
            Value::Null
        } else {
            json!({"contents":{"kind":"markdown","value":parts.join("\n\n")},"range":range("",0,0)})
        }
    }
}

impl Graph<'_> {
    fn select(&self, roots: &[Id], name: &str) -> Vec<Id> {
        let mut found = Vec::new();
        for &root in roots {
            for parent in self.expand(root) {
                if let Some(&id) = self.nodes[parent].fields.get(name)
                    && !found.contains(&id)
                {
                    found.push(id);
                }
            }
        }
        found
    }
}

impl File<'_> {
    fn chain(&self, x: ExprId) -> bool {
        let e = self.parsed.ast[x];
        matches!(e.kind, E::Struct { .. })
            && !e.span.text(self.src).starts_with('{')
            && !e.span.text(self.src).starts_with("#{")
    }

    fn comment(&self, start: usize) -> Option<&str> {
        let comments = self.parsed.ast.comments();
        let i = comments.partition_point(|g| g.span.end as usize <= start);
        let group = comments.get(i.checked_sub(1)?)?;
        let gap = &self.src[group.span.end as usize..start];
        if !gap.trim().is_empty() || gap.matches('\n').count() != 1 {
            return None;
        }
        let head = self.src[..group.span.start as usize].rsplit('\n').next()?;
        head.trim().is_empty().then(|| group.span.text(self.src))
    }

    fn document(
        &self,
        start: usize,
        session: &Session,
        package: Option<&Package>,
        docs: &mut BTreeMap<(bool, String, usize), String>,
    ) {
        // A doc group above a field chain documents its last label.
        let head = self.chain_heads.get(&start).copied().unwrap_or(start);
        let Some(comment) = self.comment(head) else {
            return;
        };
        let text = comment
            .lines()
            .map(|line| {
                let line = line.trim_start().strip_prefix("//").unwrap_or(line);
                line.strip_prefix(' ').unwrap_or(line).trim_end()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = text.trim_matches('\n');
        if text.is_empty() {
            return;
        }
        let line = 1 + self.src[..start].matches('\n').count();
        let path = &self.path;
        let uri = if path.starts_with("cue-stdlib/") {
            let Ok(cwd) = std::env::current_dir() else {
                return;
            };
            let full = cwd.join(path);
            let name = full
                .to_string_lossy()
                .split('/')
                .map(cuecue_stdlib::net::path_escape)
                .collect::<Vec<_>>()
                .join("/");
            format!("file://{name}")
        } else if path.starts_with("file://") {
            path.clone()
        } else if let Some(p) = package {
            p.uri(path, session)
        } else {
            return;
        };
        let name = Path::new(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        docs.insert(
            (self.at.is_some(), path.clone(), start),
            format!("{text}\n([{name} line {line}]({uri}#L{line}))"),
        );
    }
}

#[derive(Default)]
struct Text {
    src: String,
    op: Option<BinaryOp>,
}

struct Renderer<'g, 'a> {
    index: &'g Index<'a>,
    graph: &'g Graph<'a>,
    seen: HashSet<Id>,
    budget: i32,
    inlined: usize,
}

impl Renderer<'_, '_> {
    fn render(&mut self, targets: Vec<Id>, depth: usize) -> Text {
        let ids: Vec<_> = targets
            .into_iter()
            .filter(|id| self.seen.insert(*id))
            .collect();
        let mut decls: Vec<_> = ids
            .iter()
            .flat_map(|id| self.index.decls.get(id).into_iter().flatten().copied())
            .collect();
        decls.sort_by_key(|d| (&self.index.files[d.file].path, d.start));
        let mut parts = Vec::new();
        for d in decls {
            let file = &self.index.files[d.file];
            let ast = &file.parsed.ast;
            let value = ast[d.value];
            if matches!(value.kind, E::Bad) {
                continue;
            }
            let current = file
                .at
                .is_some_and(|at| (d.start as usize..=value.span.end as usize).contains(&at));
            let mut work = vec![d.value];
            while let Some(expr) = work.pop() {
                if self.budget < 0 {
                    break;
                }
                if current
                    && let E::Binary {
                        op: BinaryOp::And,
                        x,
                        y,
                    } = ast[expr].kind
                {
                    work.extend([y, x]);
                    continue;
                }
                let before = self.inlined;
                let mut text = self.copy(d.file, expr, depth, true);
                if current && before == self.inlined {
                    continue;
                }
                if file.chain(expr) {
                    let comment = file.comment(d.start as usize);
                    text.src = if let Some(doc) = comment {
                        format!("{{\n{doc}\n{}\n}}", text.src)
                    } else {
                        format!("{{{}}}", text.src)
                    };
                }
                parts.push(text);
            }
        }
        for id in ids {
            self.seen.remove(&id);
        }
        if parts.len() <= 1 {
            return parts.pop().unwrap_or_default();
        }
        self.budget -= i32::try_from(parts.len() - 1).unwrap_or(i32::MAX);
        let src = parts
            .into_iter()
            .map(|t| {
                if t.op == Some(BinaryOp::Or) {
                    format!("({})", t.src)
                } else {
                    t.src
                }
            })
            .collect::<Vec<_>>()
            .join(" & ");
        Text {
            src,
            op: Some(BinaryOp::And),
        }
    }

    fn copy(&mut self, file: usize, x: ExprId, depth: usize, inline: bool) -> Text {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
            self.copy_inner(file, x, depth, inline)
        })
    }

    fn copy_inner(&mut self, file: usize, x: ExprId, depth: usize, inline: bool) -> Text {
        if self.budget < 0 {
            return Text::default();
        }
        let input = &self.index.files[file];
        let ast = &input.parsed.ast;
        let expr = ast[x];
        let kind = expr.kind;
        if inline
            && depth <= 3
            && matches!(kind, E::Ident(_) | E::Selector { .. } | E::Index { .. })
            && let Some(id) = input.nodes[x.0 as usize]
        {
            let targets = self.index.resolve(self.graph, id);
            let rendered = self.render(targets, depth);
            if !rendered.src.is_empty() {
                self.inlined += 1;
                return rendered;
            }
        }
        self.budget -= 1;
        let mut text = Text {
            src: String::new(),
            op: if let E::Binary { op, .. } = kind {
                Some(op)
            } else {
                None
            },
        };
        let depth = depth + usize::from(matches!(kind, E::Struct { .. } | E::List { .. }));
        let tree = AstScope {
            ast,
            src: input.src,
        };
        let mut nodes = Vec::new();
        tree.children(AstNode::Expr(x), &mut nodes);
        nodes.reverse();
        let mut start = expr.span.start as usize;
        let end = expr.span.end as usize;
        while let Some(node) = nodes.pop() {
            if self.budget < 0 {
                return Text::default();
            }
            let AstNode::Expr(child) = node else {
                self.budget -= 1;
                let pos = nodes.len();
                tree.children(node, &mut nodes);
                nodes[pos..].reverse();
                continue;
            };
            let span = ast[child].span;
            if (span.start as usize) < start || span.end as usize > end {
                continue;
            }
            let before = self.inlined;
            let replace = inline
                && !matches!(kind, E::Func(_))
                && !matches!(kind,E::Call{func,..} if func==child);
            let piece = self.copy(file, child, depth, replace);
            text.src.push_str(&input.src[start..span.start as usize]);
            if before != self.inlined
                && piece.op.is_some()
                && matches!(
                    kind,
                    E::Binary { .. }
                        | E::Unary { .. }
                        | E::Selector { .. }
                        | E::Index { .. }
                        | E::Slice { .. }
                )
                && matches!(
                    ast[child].kind,
                    E::Ident(_) | E::Selector { .. } | E::Index { .. }
                )
            {
                self.budget -= 1;
                text.src.push('(');
                text.src.push_str(&piece.src);
                text.src.push(')');
            } else {
                text.src.push_str(&piece.src);
            }
            start = span.end as usize;
        }
        text.src.push_str(&input.src[start..end]);
        text
    }
}
