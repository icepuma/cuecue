//! Declarations and lexical references shared by hover and navigation.
mod hover;
mod navigation;
use super::{Edge, Graph, Id};
use cuecue_syntax::{
    ParseResult, Span,
    ast::{Decl, ExprId, ExprKind as E},
};
pub(super) use navigation::Role;
use std::{collections::HashMap, sync::Arc};
struct File<'a> {
    builtin: bool,
    path: String,
    src: &'a str,
    parsed: Option<Arc<ParseResult>>,
    nodes: Vec<Option<Id>>,
    chain_heads: HashMap<usize, usize>,
    at: Option<usize>,
}

impl File<'_> {
    fn ast(&self) -> &cuecue_syntax::ast::Ast {
        &self
            .parsed
            .as_ref()
            .expect("CUE declaration has a syntax tree")
            .ast
    }
}

#[derive(Clone, Copy)]
struct Declaration {
    file: usize,
    value: ExprId,
    start: u32,
}

#[derive(Default)]
pub(super) struct Index<'a> {
    sites: Option<Vec<navigation::Site>>,
    embeds: Vec<navigation::EmbedSite<'a>>,
    files: Vec<File<'a>>,
    decls: HashMap<Id, Vec<Declaration>>,
    packages: HashMap<Id, Vec<usize>>,

    pub(super) glob: Vec<(&'a str, Id)>,
    pub(super) field: Option<Id>,
    pub(super) list_constraint: Option<Id>,
    pub(super) reference: Option<Id>,
    pub(super) definition: Option<Id>,
}

impl<'a> Index<'a> {
    pub(super) fn new(navigation: bool) -> Self {
        Self {
            sites: navigation.then(Vec::new),
            ..Self::default()
        }
    }

    pub(super) fn navigating(&self) -> bool {
        self.sites.is_some()
    }

    pub(super) fn file(
        &mut self,
        path: &str,
        src: &'a str,
        parsed: Option<&Arc<ParseResult>>,
        at: Option<usize>,
        root: Id,
        builtin: bool,
    ) -> usize {
        let file = self.files.len();
        self.packages.entry(root).or_default().push(file);
        self.files.push(File {
            builtin,
            path: path.to_owned(),
            src,
            parsed: parsed.cloned(),
            nodes: if self.sites.is_some() {
                Vec::new()
            } else {
                vec![None; parsed.map_or(0, |p| p.ast.expr_count())]
            },
            chain_heads: HashMap::new(),
            at,
        });
        if let Some(label) = parsed.and_then(|p| p.ast.file.package) {
            self.site(file, label.span, root, Role::Declaration);
        }
        file
    }
    pub(super) fn site(&mut self, file: usize, span: Span, node: Id, role: Role) {
        if let Some(sites) = &mut self.sites
            && span.start < span.end
        {
            sites.push(navigation::Site {
                file,
                span,
                node,
                role,
            });
        }
    }
    pub(super) fn declare(&mut self, node: Id, file: usize, value: ExprId, start: u32) {
        if self.sites.is_some() {
            return;
        }
        self.decls
            .entry(node)
            .or_default()
            .push(Declaration { file, value, start });
        let f = &mut self.files[file];
        let ast = f.ast();
        if f.chain(value)
            && let E::Struct { decls, .. } = ast[value].kind
            && let Some(Decl::Field(child)) = ast[decls].first()
        {
            let start = start as usize;
            let head = f.chain_heads.get(&start).copied().unwrap_or(start);
            let child_start = child.span.start as usize;
            f.chain_heads.insert(child_start, head);
        }
    }

    pub(super) fn expression(&mut self, file: usize, x: ExprId, node: Id, pos: Option<usize>) {
        if self.sites.is_some() {
            let ast = self.files[file].ast();
            let span = match ast[x].kind {
                E::Ident(_) => ast[x].span,
                E::Selector { sel, .. } => sel.span,
                E::Index { index, .. } if matches!(ast[index].kind, E::String | E::Int) => {
                    ast[index].span
                }
                _ => return,
            };
            if pos.is_some_and(|at| (span.start as usize..=span.end as usize).contains(&at)) {
                self.reference = Some(node);
            }
            self.site(file, span, node, Role::Reference);
            return;
        }
        let f = &mut self.files[file];
        f.nodes[x.0 as usize] = Some(node);
        let ast = f.ast();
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
}
impl Graph<'_> {
    fn resolve(&self, node: Id) -> Vec<Id> {
        match &self.nodes[node].edge {
            Some(Edge::Name(scope, name)) => self
                .lookup(*scope, name)
                .map_or_else(Vec::new, |v| self.unified(v)),
            Some(Edge::Member(base, name)) => self.select(&[*base], name),
            _ => Vec::new(),
        }
    }
    pub(super) fn select(&self, roots: &[Id], name: &str) -> Vec<Id> {
        let mut found = Vec::new();
        for &root in roots {
            for parent in self.expand(root) {
                if let Some(id) = self.nodes[parent].member(name)
                    && !found.contains(&id)
                {
                    found.push(id);
                }
            }
        }
        found
    }
}
