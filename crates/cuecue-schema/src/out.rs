//! Building CUE syntax: thin constructors over [`cuecue_format::Tree`] mirroring Go's `ast.New*`
//! helpers, import bookkeeping (Go's `astutil.Sanitize` as far as generated schemas need it) and
//! printing with `cue fmt`'s printer.

use std::collections::{HashMap, HashSet};

use cuecue_format::{
    Comment, Constraint, FieldData, FormatOptions, Node, NodeId, Pos, RelPos, Tree,
};
use cuecue_syntax::lexer::TokenKind as T;

use crate::lit;

/// Called for each identifier with the label scopes around it.
type RefVisitor<'a> = dyn FnMut(&Out, NodeId, &[HashSet<String>]) + 'a;

/// A syntax tree under construction.
#[derive(Debug)]
pub(crate) struct Out {
    pub(crate) t: Tree<'static>,
    /// Identifiers that refer to an imported package, with its import path (Go's
    /// `ast.Ident.Node` pointing at an `ast.ImportSpec`).
    imports: HashMap<NodeId, String>,
}

/// Go's `token.Pos` set by `ast.SetPos` from a value in another file: a valid position with
/// no layout hint of its own.
// ponytail: cuecue-format has no public constructor for a valid position without a RelPos
// (`Pos::scanned` is crate-private), so `Elided` stands in on struct braces, the one place where
// validity matters; it also marks the struct as having a hint, which Go's does not.
pub(crate) const VALID: Pos = Pos::rel_only(RelPos::Elided);

impl Default for Out {
    fn default() -> Self {
        Out {
            t: Tree::new(""),
            imports: HashMap::new(),
        }
    }
}

#[allow(clippy::unused_self)]
impl Out {
    pub(crate) fn push(&mut self, n: Node) -> NodeId {
        self.t.push(n)
    }

    pub(crate) fn node(&self, id: NodeId) -> &Node {
        self.t.node(id)
    }

    pub(crate) fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.t.node_mut(id)
    }

    pub(crate) fn ident(&mut self, name: &str) -> NodeId {
        let name = self.t.intern(name);
        self.push(Node::Ident {
            pos: Pos::NONE,
            name,
        })
    }

    /// An identifier referring to the package imported as `path`.
    pub(crate) fn import_ident(&mut self, qualifier: &str, path: &str) -> NodeId {
        let id = self.ident(qualifier);
        self.imports.insert(id, path.to_owned());
        id
    }

    /// `pkg.Name` for a standard-library package.
    pub(crate) fn pkg_sel(&mut self, pkg: &str, name: &str) -> NodeId {
        let x = self.import_ident(pkg, pkg);
        self.sel(x, name)
    }

    pub(crate) fn lit(&mut self, kind: T, text: &str) -> NodeId {
        let value = self.t.intern(text);
        self.push(Node::BasicLit {
            pos: Pos::NONE,
            kind,
            value,
        })
    }

    /// Go's `ast.NewString`.
    pub(crate) fn string(&mut self, s: &str) -> NodeId {
        let q = lit::quote(s);
        self.lit(T::String, &q)
    }

    pub(crate) fn int(&mut self, n: impl std::fmt::Display) -> NodeId {
        self.lit(T::Int, &n.to_string())
    }

    pub(crate) fn null(&mut self) -> NodeId {
        self.lit(T::Null, "null")
    }

    pub(crate) fn top(&mut self) -> NodeId {
        self.ident("_")
    }

    /// Go's `&ast.StructLit{Elts: elts}` (no brace positions).
    pub(crate) fn struct_raw(&mut self, elts: Vec<NodeId>) -> NodeId {
        self.push(Node::Struct {
            hash: Pos::NONE,
            lbrace: Pos::NONE,
            elts,
            rbrace: Pos::NONE,
        })
    }

    /// Go's `ast.NewStruct`, which sets `Lbrace` to `token.NoSpace.Pos()`.
    pub(crate) fn struct_(&mut self, elts: Vec<NodeId>) -> NodeId {
        self.push(Node::Struct {
            hash: Pos::NONE,
            lbrace: Pos::rel_only(RelPos::NoSpace),
            elts,
            rbrace: Pos::NONE,
        })
    }

    pub(crate) fn list(&mut self, elts: Vec<NodeId>) -> NodeId {
        self.push(Node::List {
            hash: Pos::NONE,
            lbrack: Pos::NONE,
            elts,
            rbrack: Pos::NONE,
        })
    }

    pub(crate) fn ellipsis(&mut self, ty: Option<NodeId>) -> NodeId {
        self.push(Node::Ellipsis { pos: Pos::NONE, ty })
    }

    pub(crate) fn call(&mut self, fun: NodeId, args: Vec<NodeId>) -> NodeId {
        self.push(Node::Call {
            fun,
            lparen: Pos::NONE,
            args,
            labels: Vec::new(),
            ellipsis: Pos::NONE,
            rparen: Pos::NONE,
        })
    }

    pub(crate) fn call_ident(&mut self, name: &str, args: Vec<NodeId>) -> NodeId {
        let f = self.ident(name);
        self.call(f, args)
    }

    pub(crate) fn sel(&mut self, x: NodeId, name: &str) -> NodeId {
        let sel = self.ident(name);
        self.push(Node::Selector { x, sel })
    }

    pub(crate) fn sel_label(&mut self, x: NodeId, sel: NodeId) -> NodeId {
        self.push(Node::Selector { x, sel })
    }

    pub(crate) fn index(&mut self, x: NodeId, i: usize) -> NodeId {
        let index = self.int(i);
        self.push(Node::Index {
            x,
            lbrack: Pos::NONE,
            index,
            rbrack: Pos::NONE,
        })
    }

    pub(crate) fn unary(&mut self, op: T, x: NodeId) -> NodeId {
        self.push(Node::Unary {
            pos: Pos::NONE,
            op,
            x,
        })
    }

    pub(crate) fn binary(&mut self, op: T, x: NodeId, y: NodeId) -> NodeId {
        self.push(Node::Binary {
            x,
            pos: Pos::NONE,
            op,
            y,
        })
    }

    /// Go's `ast.NewBinExpr`: a left-associative chain, `None` for no operands.
    pub(crate) fn bin(&mut self, op: T, xs: &[NodeId]) -> Option<NodeId> {
        let (&first, rest) = xs.split_first()?;
        Some(rest.iter().fold(first, |x, &y| self.binary(op, x, y)))
    }

    pub(crate) fn field(&mut self, label: NodeId, c: Constraint, value: NodeId) -> NodeId {
        self.push(Node::Field(FieldData {
            label: Some(label),
            constraint: c,
            value: Some(value),
            ..FieldData::default()
        }))
    }

    pub(crate) fn embed(&mut self, expr: NodeId) -> NodeId {
        self.push(Node::Embed { expr })
    }

    pub(crate) fn attr(&mut self, text: &str) -> NodeId {
        let text = self.t.intern(text);
        self.push(Node::Attribute {
            pos: Pos::NONE,
            text,
        })
    }

    /// Go's `internal.NewComment(true, s)`: a doc comment, wrapping lines past 100 columns.
    pub(crate) fn doc_comment(&mut self, s: &str) -> Option<NodeId> {
        if s.is_empty() {
            return None;
        }
        let mut lines: Vec<String> = Vec::new();
        for line in s.split_inclusive('\n') {
            let words: Vec<&str> = line.split_whitespace().collect();
            let joined = words.join(" ");
            if words.is_empty() {
                lines.push("//".into());
            } else if joined.chars().count() + 3 <= 100 {
                lines.push(format!("// {joined}"));
            } else {
                let mut count = 2;
                let mut buf = String::from("//");
                for w in words {
                    let n = w.chars().count() + 1;
                    if count + n > 80 && count > 3 {
                        lines.push(std::mem::replace(&mut buf, "//".into()));
                        count = 3;
                    }
                    buf.push(' ');
                    buf.push_str(w);
                    count += n;
                }
                lines.push(buf);
            }
        }
        if lines.last().is_some_and(|l| l == "//") {
            lines.pop();
        }
        let list = lines
            .iter()
            .map(|l| Comment {
                slash: Pos::NONE,
                text: self.t.intern(l),
            })
            .collect();
        Some(self.push(Node::CommentGroup {
            doc: true,
            line: false,
            position: 0,
            list,
        }))
    }

    pub(crate) fn set_comments(&mut self, n: NodeId, cgs: Vec<NodeId>) {
        self.t.set_comments(n, cgs);
    }

    pub(crate) fn comments(&self, n: NodeId) -> Vec<NodeId> {
        self.t.comments(n).to_vec()
    }

    /// Go's `ast.SetRelPos`.
    pub(crate) fn set_rel(&mut self, n: NodeId, rel: RelPos) {
        self.t.set_rel(n, rel);
    }

    /// Go's `setPos`: the node gets a position from the input, without a layout hint. Only a
    /// struct's brace tells a valid position from none (it keeps the braces), so other first
    /// tokens just lose their hint.
    pub(crate) fn set_pos(&mut self, n: NodeId) {
        let first = self.first_token(n);
        match self.t.node_mut(first) {
            Node::Struct { lbrace: p, .. } => *p = VALID,
            _ => self.t.set_rel(first, RelPos::None),
        }
    }

    /// The node holding the first token of `n` (Go's `pos()` chain).
    fn first_token(&self, mut n: NodeId) -> NodeId {
        loop {
            match self.t.node(n) {
                Node::Struct { lbrace, elts, .. } if *lbrace == Pos::NONE && !elts.is_empty() => {
                    n = elts[0];
                }
                Node::Binary { x, .. }
                | Node::Selector { x, .. }
                | Node::Index { x, .. }
                | Node::Postfix { x, .. }
                | Node::Call { fun: x, .. }
                | Node::Embed { expr: x }
                | Node::Alias { ident: x, .. } => n = *x,
                Node::Field(f) => match f.label {
                    Some(l) => n = l,
                    None => return n,
                },
                Node::Comprehension { clauses, .. } if !clauses.is_empty() => n = clauses[0],
                _ => return n,
            }
        }
    }

    /// Go's `ast.SetRelPos(n, token.NoRelPos)`: a valid position stays valid.
    pub(crate) fn clear_rel(&mut self, n: NodeId) {
        let rel = if self.t.pos(n) == VALID {
            VALID.rel()
        } else {
            RelPos::None
        };
        self.t.set_rel(n, rel);
    }

    pub(crate) fn is_top(&self, n: NodeId) -> bool {
        matches!(self.t.node(n), Node::Ident { name, .. } if self.t.text(*name) == "_")
    }

    pub(crate) fn ident_name(&self, n: NodeId) -> Option<&str> {
        match self.t.node(n) {
            Node::Ident { name, .. } => Some(self.t.text(*name)),
            _ => None,
        }
    }

    /// Go's `ast.LabelName` for identifier and string labels.
    pub(crate) fn label_name(&self, label: NodeId) -> Option<String> {
        match self.t.node(label) {
            Node::Ident { name, .. } => Some(self.t.text(*name).to_owned()),
            Node::BasicLit {
                kind: T::String,
                value,
                ..
            } => cuecue_syntax::literal::unquote(self.t.text(*value))
                .ok()?
                .into_string()
                .ok(),
            Node::Alias { expr, .. } => self.label_name(*expr),
            _ => None,
        }
    }

    pub(crate) fn struct_elts(&self, n: NodeId) -> Option<&Vec<NodeId>> {
        match self.t.node(n) {
            Node::Struct { elts, .. } => Some(elts),
            _ => None,
        }
    }

    pub(crate) fn struct_elts_mut(&mut self, n: NodeId) -> Option<&mut Vec<NodeId>> {
        match self.t.node_mut(n) {
            Node::Struct { elts, .. } => Some(elts),
            _ => None,
        }
    }

    /// Adds import declarations for the packages referenced by identifiers under `file`, in
    /// order of first reference, renaming any import whose name is taken by another import or
    /// by a field in scope (Go's `astutil.Sanitize`, as far as generated schemas need it).
    pub(crate) fn sanitize(&mut self, file: NodeId) {
        let mut names: HashSet<String> = HashSet::new();
        self.collect_names(file, &mut names);
        let mut by_path: HashMap<String, String> = HashMap::new();
        let mut taken: HashMap<String, String> = HashMap::new();
        let mut order: Vec<(String, Option<String>)> = Vec::new();
        let mut renames: Vec<(NodeId, String)> = Vec::new();
        let mut scopes: Vec<HashSet<String>> = Vec::new();
        self.visit_refs(file, &mut scopes, &mut |o, id, scopes| {
            let Some(path) = o.imports.get(&id) else {
                return;
            };
            let qual = o.ident_name(id).unwrap_or_default().to_owned();
            if let Some(name) = by_path.get(path) {
                if *name != qual {
                    renames.push((id, name.clone()));
                }
                return;
            }
            let shadowed = scopes.iter().any(|s| s.contains(&qual));
            let name = if shadowed || taken.contains_key(&qual) {
                let mut i = 1;
                loop {
                    let n = format!("{qual}_{i}");
                    if !names.contains(&n) && !taken.contains_key(&n) {
                        break n;
                    }
                    i += 1;
                }
            } else {
                qual.clone()
            };
            names.insert(name.clone());
            taken.insert(name.clone(), path.clone());
            by_path.insert(path.clone(), name.clone());
            let alias = (name != qual).then(|| name.clone());
            if alias.is_some() {
                renames.push((id, name));
            }
            order.push((path.clone(), alias));
        });
        for (id, name) in renames {
            let s = self.t.intern(&name);
            if let Node::Ident { name, .. } = self.t.node_mut(id) {
                *name = s;
            }
        }
        if order.is_empty() {
            return;
        }
        let specs = order
            .into_iter()
            .map(|(path, alias)| {
                let name = alias.map(|a| self.ident(&a));
                let path = self.string(&path);
                self.push(Node::ImportSpec { name, path })
            })
            .collect();
        let decl = self.push(Node::ImportDecl {
            import: Pos::rel_only(RelPos::NewSection),
            lparen: Pos::NONE,
            specs,
            rparen: Pos::NONE,
        });
        if let Node::File { decls } = self.t.node(file) {
            let p = decls
                .iter()
                .rposition(|&d| {
                    matches!(
                        self.t.node(d),
                        Node::Package { .. } | Node::CommentGroup { .. }
                    )
                })
                .map_or(0, |i| i + 1);
            if let Node::File { decls } = self.t.node_mut(file) {
                decls.insert(p, decl);
            }
        }
    }

    fn collect_names(&self, n: NodeId, names: &mut HashSet<String>) {
        let mut stack = vec![n];
        let mut kids = Vec::new();
        while let Some(n) = stack.pop() {
            match self.t.node(n) {
                Node::Field(f) => {
                    if let Some(l) = f.label
                        && let Node::Ident { name, .. } = self.t.node(l)
                    {
                        names.insert(self.t.text(*name).to_owned());
                    }
                }
                Node::Ident { name, .. } if self.imports.contains_key(&n) => {
                    names.insert(self.t.text(*name).to_owned());
                }
                _ => {}
            }
            kids.clear();
            self.children(n, &mut kids);
            stack.extend(kids.iter().rev());
        }
    }

    /// Walks `n` in source order, calling `f` for every identifier with the labels of the
    /// enclosing structs in scope.
    fn visit_refs(&self, n: NodeId, scopes: &mut Vec<HashSet<String>>, f: &mut RefVisitor<'_>) {
        match self.t.node(n) {
            Node::Ident { .. } => f(self, n, scopes),
            Node::Struct { elts, .. } | Node::File { decls: elts } => {
                let scope = elts
                    .iter()
                    .filter_map(|&d| match self.t.node(d) {
                        Node::Field(fd) => fd.label.and_then(|l| self.ident_name(l)),
                        _ => None,
                    })
                    .map(str::to_owned)
                    .collect();
                scopes.push(scope);
                for &e in elts {
                    self.visit_refs(e, scopes, f);
                }
                scopes.pop();
            }
            Node::Field(fd) => {
                // Labels are not references, except inside a pattern constraint.
                if let Some(l) = fd.label
                    && !matches!(self.t.node(l), Node::Ident { .. } | Node::BasicLit { .. })
                {
                    self.visit_refs(l, scopes, f);
                }
                if let Some(v) = fd.value {
                    self.visit_refs(v, scopes, f);
                }
            }
            Node::Selector { x, .. } => self.visit_refs(*x, scopes, f),
            _ => {
                let mut kids = Vec::new();
                self.children(n, &mut kids);
                for k in kids {
                    self.visit_refs(k, scopes, f);
                }
            }
        }
    }

    fn children(&self, n: NodeId, out: &mut Vec<NodeId>) {
        match self.t.node(n) {
            Node::Field(f) => out.extend(f.label.into_iter().chain(f.value)),
            Node::Struct { elts, .. } | Node::List { elts, .. } | Node::File { decls: elts } => {
                out.extend_from_slice(elts);
            }
            Node::Ellipsis { ty, .. } => out.extend(*ty),
            Node::Paren { x, .. } | Node::Unary { x, .. } | Node::Postfix { x, .. } => out.push(*x),
            Node::Selector { x, sel } => out.extend([*x, *sel]),
            Node::Index { x, index, .. } => out.extend([*x, *index]),
            Node::Call { fun, args, .. } => {
                out.push(*fun);
                out.extend_from_slice(args);
            }
            Node::Binary { x, y, .. } => out.extend([*x, *y]),
            Node::Embed { expr } => out.push(*expr),
            Node::Comprehension { clauses, value, .. } => {
                out.extend_from_slice(clauses);
                out.push(*value);
            }
            Node::If { cond, .. } => out.push(*cond),
            Node::Alias { ident, expr } => out.extend([*ident, *expr]),
            _ => {}
        }
    }

    /// Prints `root` like `cue fmt`.
    pub(crate) fn print(&mut self, root: NodeId) -> String {
        let opts = FormatOptions {
            simplify: true,
            ..FormatOptions::default()
        };
        cuecue_format::print(&mut self.t, root, &opts)
    }
}
