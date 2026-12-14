//! Go's `astutil.Sanitize`: rewrites a file so that every identifier refers to what its
//! `Node` says, adding imports for references to packages, renaming references shadowed by
//! a declaration in between, and dropping unreferenced imports.

use std::collections::{HashMap, HashSet};

use cuecue_format::{FieldData, Node, NodeId, Pos, RelPos};

use cuecue_syntax::scope::Hooks;

use super::resolve::{Ctx, Entry, ScopeId, Walker, is_import_spec, real};
use super::{
    PREDECLARED, copy_meta, ident_name, import_decls, insert_import, new_ident, parse_import_spec,
    set_ident_name,
};
use crate::{Error, SourceFile};

/// Go's `astinternal.UniqueNamer`.
#[derive(Debug, Default)]
struct UniqueNamer {
    next: HashMap<String, usize>,
}

impl UniqueNamer {
    fn name(&mut self, base: &str, taken: impl Fn(&str) -> bool) -> String {
        let start = self.next.get(base).copied().unwrap_or(0);
        let mut i = start;
        loop {
            let name = if i > 0 {
                format!("{base}_{i}")
            } else {
                base.to_owned()
            };
            if taken(&name) {
                i += 1;
                continue;
            }
            if i > start {
                self.next.insert(base.to_owned(), i);
            }
            return name;
        }
    }
}

/// Go's `token.Lookup(name).IsKeyword()`.
fn is_keyword(name: &str) -> bool {
    matches!(
        name,
        "if" | "else"
            | "for"
            | "in"
            | "let"
            | "try"
            | "fallback"
            | "otherwise"
            | "func"
            | "true"
            | "false"
            | "null"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Collects the names in use and the declarations referenced.
    Mark,
    /// Rewrites the references.
    Handle,
}

struct Sanitizer {
    file: NodeId,
    file_scope: ScopeId,
    postfix_aliases: bool,
    pass: Pass,
    names: HashSet<String>,
    namer: UniqueNamer,
    pkg_names: HashSet<String>,
    referenced: HashSet<Option<NodeId>>,
    alt_map: HashMap<NodeId, String>,
    import_map: HashMap<String, NodeId>,
    keyword_alts: HashMap<NodeId, String>,
}

/// Go's `declIdent`: the identifier declaring the name of an entry, for a let clause or a
/// postfix alias.
fn decl_ident(w: &Walker<'_, '_, '_>, e: Entry) -> Option<NodeId> {
    let link = e.link?;
    match real(w.t.tree, link)? {
        Node::Let { ident, .. } => Some(*ident),
        Node::PostfixAlias { label, field, .. } => {
            if e.field.is_some() {
                *label
            } else {
                Some(*field)
            }
        }
        _ => None,
    }
}

impl Sanitizer {
    fn unique_name(&mut self, base: &str) -> String {
        let names = &self.names;
        let name = self.namer.name(base, |n| n == base || names.contains(n));
        self.names.insert(name.clone());
        name
    }

    fn add_rename(&mut self, base: &str, n: NodeId) -> (String, bool) {
        if let Some(name) = self.alt_map.get(&n) {
            return (name.clone(), false);
        }
        let name = self.unique_name(base);
        self.alt_map.insert(n, name.clone());
        (name, true)
    }

    fn add_import(&mut self, w: &mut Walker<'_, '_, '_>, spec: NodeId) -> NodeId {
        let spec = insert_import(w.t.tree, self.file, spec);
        self.referenced.insert(Some(spec));
        spec
    }

    /// Go's `unshadow`: binds `base`, as `link` declares it in `parent`, to a unique name
    /// with a let clause, and returns that name.
    fn unshadow(
        &mut self,
        w: &mut Walker<'_, '_, '_>,
        parent: Option<NodeId>,
        base: &str,
        link: NodeId,
    ) -> String {
        if let Some(name) = self.alt_map.get(&link) {
            return name.clone();
        }
        let name = self.unique_name(base);
        self.alt_map.insert(link, name.clone());
        let ident = new_ident(w.t.tree, &name);
        let expr = new_ident(w.t.tree, base);
        let let_ = w.t.tree.push(Node::Let {
            pos: Pos::NONE,
            ident,
            expr,
        });
        let decls = match parent.map(|p| w.t.tree.node(p)) {
            Some(Node::File { decls } | Node::Struct { elts: decls, .. }) => decls.clone(),
            _ => return name,
        };
        let i = decls
            .iter()
            .position(|&d| {
                d == link
                    || matches!(w.t.tree.node(d), Node::Field(f) if f.label == Some(link) || f.alias == Some(link))
            })
            .unwrap_or(decls.len());
        if i > 0 {
            w.t.tree.set_rel(let_, RelPos::NewSection);
        }
        if let Some(Node::File { decls } | Node::Struct { elts: decls, .. }) =
            parent.map(|p| w.t.tree.node_mut(p))
        {
            decls.insert(i, let_);
        }
        name
    }

    /// Go's `bindField`: binds the field `x` labelled `y` to `name`.
    fn bind_field(&self, w: &mut Walker<'_, '_, '_>, x: NodeId, y: NodeId, name: &str) {
        let ident = new_ident(w.t.tree, name);
        let has_alias = matches!(
            w.t.tree.node(x),
            Node::Field(FieldData { alias: Some(_), .. })
        );
        if !has_alias && !self.postfix_aliases {
            copy_meta(w.t.tree, ident, y);
            w.t.tree.set_rel(y, RelPos::None);
            w.t.tree.set_comments(y, Vec::new());
            let a = w.t.tree.push(Node::Alias { ident, expr: y });
            if let Node::Field(f) = w.t.tree.node_mut(x) {
                f.label = Some(a);
            }
            return;
        }
        w.t.tree.set_rel(ident, RelPos::NoSpace);
        if has_alias {
            let Node::Field(FieldData { alias: Some(a), .. }) = w.t.tree.node(x) else {
                return;
            };
            let a = *a;
            if let Node::PostfixAlias { field, .. } = w.t.tree.node_mut(a) {
                *field = ident;
            }
        } else {
            let a = w.t.tree.push(Node::PostfixAlias {
                tilde: Pos::NONE,
                label: None,
                field: ident,
            });
            if let Node::Field(f) = w.t.tree.node_mut(x) {
                f.alias = Some(a);
            }
        }
    }

    fn rename(w: &mut Walker<'_, '_, '_>, n: NodeId, name: &str) {
        set_ident_name(w.t.tree, n, name);
    }

    /// Go's `markUsed`.
    fn mark_used(&mut self, w: &mut Walker<'_, '_, '_>, s: ScopeId, n: NodeId) -> bool {
        if let Some(node) = w.t.refs.node(n) {
            if is_import_spec(w.t.tree, Some(node))
                && let Some(info) = parse_import_spec(w.t.tree, node)
            {
                self.names.insert(info.ident);
            }
            return false;
        }
        let name = ident_name(w.t.tree, n).unwrap_or_default().to_owned();
        let (_, _, e) = w.lookup(s, &name);
        self.referenced.insert(e.link);
        true
    }

    /// Go's `handleIdent`.
    fn handle_ident(&mut self, w: &mut Walker<'_, '_, '_>, s: ScopeId, n: NodeId) -> bool {
        let name = ident_name(w.t.tree, n).unwrap_or_default().to_owned();
        let n_node = w.t.refs.node(n);
        if !self.keyword_alts.is_empty() {
            let e = match n_node {
                Some(nn) => w
                    .resolve_scope(Some(s), &name, nn)
                    .map_or_else(Entry::default, |r| r.1),
                None => w.lookup(s, &name).2,
            };
            if let Some(alt) = decl_ident(w, e).and_then(|i| self.keyword_alts.get(&i)) {
                let alt = alt.clone();
                Self::rename(w, n, &alt);
                w.t.refs.set_scope(n, None);
                return true;
            }
        }
        let Some(n_node) = n_node else {
            return true;
        };
        let (_, _, e) = w.lookup(s, &name);
        let Some(node) = e.node else {
            if n_node == PREDECLARED {
                if self.pkg_names.contains(&name) {
                    Self::rename(w, n, &format!("__{name}"));
                }
                w.t.refs.set_scope(n, None);
                return true;
            }
            if !is_import_spec(w.t.tree, Some(n_node)) {
                w.t.refs.set_node(n, None);
                w.t.refs.set_scope(n, None);
                return false;
            }
            self.add_import(w, n_node);
            let info = parse_import_spec(w.t.tree, n_node).unwrap_or_default();
            let fs = self.file_scope;
            w.insert(self, fs, &info.ident, Some(n_node), Some(n_node), None);
            return true;
        };
        if is_import_spec(w.t.tree, Some(n_node)) {
            let xi = parse_import_spec(w.t.tree, n_node).unwrap_or_default();
            if is_import_spec(w.t.tree, Some(node)) {
                let yi = parse_import_spec(w.t.tree, node).unwrap_or_default();
                if xi.id == yi.id {
                    self.referenced.insert(Some(node));
                    w.t.refs.set_node(n, Some(n_node));
                    w.t.refs.set_scope(n, None);
                    return false;
                }
            }
            let spec = if let Some(&spec) = self.import_map.get(&xi.id) {
                spec
            } else {
                let name = self.unique_name(&xi.ident);
                let Node::ImportSpec { path, .. } = *w.t.tree.node(n_node) else {
                    return false;
                };
                let ident = new_ident(w.t.tree, &name);
                let new = w.t.tree.push(Node::ImportSpec {
                    name: Some(ident),
                    path,
                });
                let spec = self.add_import(w, new);
                self.import_map.insert(xi.id.clone(), spec);
                let fs = self.file_scope;
                w.insert(self, fs, &name, Some(spec), Some(spec), None);
                spec
            };
            let info = parse_import_spec(w.t.tree, spec).unwrap_or_default();
            Self::rename(w, n, &info.ident);
            w.t.refs.set_node(n, Some(spec));
            w.t.refs.set_scope(n, None);
            return false;
        }
        if node == n_node {
            return true;
        }
        if n_node == PREDECLARED {
            Self::rename(w, n, &format!("__{name}"));
            w.t.refs.set_scope(n, None);
            return false;
        }
        let Some((parent, e)) = w.resolve_scope(Some(s), &name, n_node) else {
            let file = self.file;
            let alt = self.unshadow(w, Some(file), &name, n);
            Self::rename(w, n, &alt);
            w.t.refs.set_node(n, None);
            w.t.refs.set_scope(n, None);
            return false;
        };
        let Some(link) = e.link else {
            return false;
        };
        let alt = match w.t.tree.node(link).clone() {
            Node::Field(f) => {
                if let Some(name) = self.alt_map.get(&link) {
                    name.clone()
                } else if let Some(a) = f.alias
                    && let Node::PostfixAlias { field, .. } = *w.t.tree.node(a)
                    && let Some(fname) = ident_name(w.t.tree, field).map(str::to_owned)
                    && fname != "_"
                {
                    self.unshadow(w, parent, &fname, a)
                } else {
                    let Some(label) = f.label else { return false };
                    match *w.t.tree.node(label) {
                        Node::Alias { ident, .. } => {
                            let base = ident_name(w.t.tree, ident).unwrap_or_default().to_owned();
                            self.unshadow(w, parent, &base, label)
                        }
                        Node::Ident { .. } => {
                            let base = ident_name(w.t.tree, label).unwrap_or_default().to_owned();
                            let (name, is_new) = self.add_rename(&base, link);
                            if is_new {
                                self.bind_field(w, link, label, &name);
                            }
                            name
                        }
                        _ => return false,
                    }
                }
            }
            Node::Let { ident, .. } | Node::Alias { ident, .. } => {
                let base = ident_name(w.t.tree, ident).unwrap_or_default().to_owned();
                self.unshadow(w, parent, &base, link)
            }
            Node::PostfixAlias { .. } => self.unshadow(w, parent, &name, link),
            _ => return false,
        };
        Self::rename(w, n, &alt);
        w.t.refs.set_node(n, None);
        w.t.refs.set_scope(n, None);
        true
    }

    /// Go's `renameKeyword`.
    fn rename_keyword(&mut self, w: &Walker<'_, '_, '_>, name: &str, e: Entry) {
        let Some(id) = decl_ident(w, e) else { return };
        if !is_keyword(name) {
            return;
        }
        let alt = self.unique_name(name);
        self.keyword_alts.insert(id, alt.clone());
        if let Some(link) = e.link
            && let Some(Node::PostfixAlias { field, .. }) = real(w.t.tree, link)
            && *field == id
            && let Some(node) = e.node
        {
            self.alt_map.insert(node, alt);
        }
    }

    /// Go's `cleanImports`.
    fn clean_imports(&self, w: &mut Walker<'_, '_, '_>) {
        let decls = import_decls(w.t.tree, self.file);
        for &d in &decls {
            if let Node::ImportDecl { specs, .. } = w.t.tree.node_mut(d) {
                specs.retain(|s| self.referenced.contains(&Some(*s)));
            }
        }
        if let Some(&d) = decls.first() {
            w.t.tree.set_rel(d, RelPos::NewSection);
        }
    }
}

impl Hooks<Ctx<'_, '_>> for Sanitizer {
    fn ident(&mut self, w: &mut Walker<'_, '_, '_>, s: ScopeId, n: NodeId) -> bool {
        match self.pass {
            Pass::Mark => self.mark_used(w, s, n),
            Pass::Handle => self.handle_ident(w, s, n),
        }
    }

    fn name(&mut self, w: &Walker<'_, '_, '_>, name: &str, e: Entry) {
        match self.pass {
            Pass::Mark => {
                self.names.insert(name.to_owned());
            }
            Pass::Handle => self.rename_keyword(w, name, e),
        }
    }
}

/// The name a top-level field declares (Go's `labelName` of the sanitizer).
fn top_label_name(f: &SourceFile<'_>, field: &FieldData) -> Option<String> {
    let l = field.label?;
    match f.tree.node(l) {
        Node::Ident { name, .. } => Some(f.tree.text(*name).to_owned()),
        Node::Alias { expr, .. } => ident_name(&f.tree, *expr).map(str::to_owned),
        _ => None,
    }
}

/// Go's `astutil.SanitizeFiles`: sanitizes the files of one package, so that a name the
/// sanitizer picks is not one a sibling file declares at the top level.
///
/// # Errors
/// The errors of the scope analysis, positioned in their files.
pub fn sanitize_files(files: &mut [&mut SourceFile<'_>]) -> Result<(), Vec<Error>> {
    let mut names = HashSet::new();
    for f in files.iter() {
        for &d in f.decls() {
            if let Node::Field(fd) = f.tree.node(d)
                && let Some(n) = top_label_name(f, fd)
                && !n.is_empty()
            {
                names.insert(n);
            }
        }
    }
    let mut errs = Vec::new();
    for (i, f) in files.iter_mut().enumerate() {
        for (pos, msg) in sanitize(f, &names) {
            errs.push(Error {
                file: Some(i),
                offset: pos.offset(),
                msg,
            });
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// Go's `requiresPostfixAliases`.
fn requires_postfix_aliases(f: &SourceFile<'_>) -> bool {
    f.experiments.language_version().is_empty() || f.experiments.alias_v2
}

fn sanitize(f: &mut SourceFile<'_>, names: &HashSet<String>) -> Vec<(Pos, String)> {
    let mut z = Sanitizer {
        file: f.root,
        file_scope: 0,
        postfix_aliases: requires_postfix_aliases(f),
        pass: Pass::Mark,
        names: names.clone(),
        namer: UniqueNamer::default(),
        pkg_names: names.clone(),
        referenced: HashSet::new(),
        alt_map: HashMap::new(),
        import_map: HashMap::new(),
        keyword_alts: HashMap::new(),
    };
    let root = f.root;
    let mut c = Ctx {
        tree: &mut f.tree,
        refs: &mut f.refs,
    };
    let mut w = Walker::new(&mut c);
    let s = w.root();
    w.walk(&mut z, root, s);
    if !w.errs.is_empty() {
        return positioned(&w);
    }
    let mut w = Walker::new(w.t);
    z.pass = Pass::Handle;
    z.file_scope = w.root();
    let s = z.file_scope;
    w.walk(&mut z, root, s);
    for (id, name) in &z.keyword_alts {
        set_ident_name(w.t.tree, *id, name);
    }
    if !w.errs.is_empty() {
        return positioned(&w);
    }
    z.clean_imports(&mut w);
    Vec::new()
}

/// The errors of a scope walk, at their positions.
fn positioned(w: &Walker<'_, '_, '_>) -> Vec<(Pos, String)> {
    w.errs
        .iter()
        .map(|(n, m)| (w.t.tree.pos(*n), m.clone()))
        .collect()
}
