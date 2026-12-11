//! A port of Go's `cue/ast/astutil` (and the `cue/ast` helpers it relies on) over the
//! formatter's [`Tree`].
//!
//! Go's `ast.Ident` carries `Node` and `Scope`, the declaration a reference resolves to and
//! the scope it is in, set by the parser's resolution pass. Here they live in [`Refs`], keyed
//! by the identifier's node.

mod apply;
mod resolve;
mod sanitize;

use std::collections::HashMap;

use cuecue_format::{Node, NodeId, Pos, RelPos, Tree};
use cuecue_syntax::lexer::TokenKind as T;

pub use apply::{Cursor, Visit, apply};
pub use resolve::resolve;
pub use sanitize::sanitize_files;

/// The sentinel `Node` of an identifier made by Go's `ast.NewPredeclared`.
pub const PREDECLARED: NodeId = NodeId(u32::MAX);

/// Go's `Ident.Node` and `Ident.Scope` of the identifiers of a tree.
#[derive(Clone, Debug, Default)]
pub struct Refs {
    node: HashMap<NodeId, NodeId>,
    scope: HashMap<NodeId, NodeId>,
}

impl Refs {
    /// What the identifier `id` refers to, if resolved ([`PREDECLARED`] for a predeclared one).
    pub fn node(&self, id: NodeId) -> Option<NodeId> {
        self.node.get(&id).copied()
    }

    pub fn set_node(&mut self, id: NodeId, n: Option<NodeId>) {
        match n {
            Some(n) => self.node.insert(id, n),
            None => self.node.remove(&id),
        };
    }

    /// The scope the reference `id` resolves in, if any.
    pub fn scope(&self, id: NodeId) -> Option<NodeId> {
        self.scope.get(&id).copied()
    }

    pub fn set_scope(&mut self, id: NodeId, n: Option<NodeId>) {
        match n {
            Some(n) => self.scope.insert(id, n),
            None => self.scope.remove(&id),
        };
    }

    /// Adds the resolution `from` holds for the nodes `map` copied into this tree, as Go's
    /// nodes keep theirs when moved into another file.
    pub fn extend_mapped(&mut self, from: &Refs, map: &HashMap<NodeId, NodeId>) {
        // A node left behind has no id in this tree.
        let at = |n: &NodeId| {
            if *n == PREDECLARED {
                Some(*n)
            } else {
                map.get(n).copied()
            }
        };
        for (k, v) in &from.node {
            if let (Some(&k), Some(v)) = (map.get(k), at(v)) {
                self.node.insert(k, v);
            }
        }
        for (k, v) in &from.scope {
            if let (Some(&k), Some(v)) = (map.get(k), at(v)) {
                self.scope.insert(k, v);
            }
        }
    }

    /// Points every reference to a key of `m` at its value (Go's fix-up after `Apply`).
    pub(crate) fn remap(&mut self, m: &HashMap<NodeId, NodeId>) {
        for v in self.node.values_mut() {
            if let Some(&n) = m.get(v) {
                *v = n;
            }
        }
    }
}

/// The name of an identifier node.
pub fn ident_name<'t>(t: &'t Tree<'_>, id: NodeId) -> Option<&'t str> {
    match t.node(id) {
        Node::Ident { name, .. } => Some(t.text(*name)),
        _ => None,
    }
}

/// Renames an identifier node.
pub fn set_ident_name(t: &mut Tree<'_>, id: NodeId, name: &str) {
    let s = t.intern(name);
    if let Node::Ident { name, .. } = t.node_mut(id) {
        *name = s;
    }
}

/// Go's `ast.NewIdent`: an identifier without position.
pub fn new_ident(t: &mut Tree<'_>, name: &str) -> NodeId {
    let name = t.intern(name);
    t.push(Node::Ident {
        pos: Pos::NONE,
        name,
    })
}

/// Go's `ast.NewPredeclared`.
pub fn new_predeclared(t: &mut Tree<'_>, refs: &mut Refs, name: &str) -> NodeId {
    let id = new_ident(t, name);
    refs.set_node(id, Some(PREDECLARED));
    id
}

/// Go's `ast.NewString`.
pub fn new_string(t: &mut Tree<'_>, s: &str) -> NodeId {
    let value = t.intern(&cuecue_syntax::literal::quote(s));
    t.push(Node::BasicLit {
        pos: Pos::NONE,
        kind: T::String,
        value,
    })
}

/// Go's `ast.NewStringLabel`.
pub fn new_string_label(t: &mut Tree<'_>, name: &str) -> NodeId {
    if name.starts_with(['#', '_']) || !cuecue_syntax::literal::is_valid_ident(name) {
        new_string(t, name)
    } else {
        new_ident(t, name)
    }
}

/// Go's `ast.NewCall`.
pub fn new_call(t: &mut Tree<'_>, fun: NodeId, args: Vec<NodeId>) -> NodeId {
    t.push(Node::Call {
        fun,
        lparen: Pos::NONE,
        args,
        labels: Vec::new(),
        ellipsis: Pos::NONE,
        rparen: Pos::NONE,
    })
}

/// Go's `ast.NewSel(x, sel)`.
pub fn new_sel(t: &mut Tree<'_>, x: NodeId, sel: &str) -> NodeId {
    let sel = new_ident(t, sel);
    t.push(Node::Selector { x, sel })
}

/// Go's `ast.NewList`.
pub fn new_list(t: &mut Tree<'_>, elts: Vec<NodeId>) -> NodeId {
    t.push(Node::List {
        hash: Pos::NONE,
        lbrack: Pos::NONE,
        elts,
        rbrack: Pos::NONE,
    })
}

/// A struct literal without positions holding `elts`.
pub fn new_struct(t: &mut Tree<'_>, elts: Vec<NodeId>) -> NodeId {
    t.push(Node::Struct {
        hash: Pos::NONE,
        lbrace: Pos::NONE,
        elts,
        rbrace: Pos::NONE,
    })
}

/// Go's `ast.Comments(n)`, copied.
pub fn comments(t: &Tree<'_>, n: NodeId) -> Vec<NodeId> {
    t.comments(n).to_vec()
}

/// Go's `astutil.CopyComments`.
pub fn copy_comments(t: &mut Tree<'_>, to: NodeId, from: NodeId) {
    let cs = comments(t, from);
    t.set_comments(to, cs);
}

/// Go's `astutil.CopyMeta`: comments and position.
pub fn copy_meta(t: &mut Tree<'_>, to: NodeId, from: NodeId) {
    copy_comments(t, to, from);
    let p = t.pos(from);
    t.set_pos(to, p);
}

/// Go's `ast.SetRelPos(n, token.NoRelPos)` and friends.
pub fn set_rel(t: &mut Tree<'_>, n: NodeId, rel: RelPos) {
    t.set_rel(n, rel);
}

/// Why [`label_name`] has no name for a label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabelError {
    /// A pattern, a dynamic label or an interpolation (Go's `ErrIsExpression`).
    Expression,
    /// An identifier or string that is not valid.
    Invalid,
}

/// Go's `ast.LabelName`: the name of a label and whether it is an identifier, which binds the
/// field in its scope.
pub fn label_name(t: &Tree<'_>, mut l: NodeId) -> Result<(String, bool), LabelError> {
    if let Node::Alias { expr, .. } = t.node(l) {
        l = *expr;
    }
    match t.node(l) {
        Node::List { .. } => Err(LabelError::Invalid),
        Node::Ident { name, .. } => {
            let name = t.text(*name);
            if cuecue_syntax::literal::is_valid_ident(name) {
                Ok((name.to_owned(), true))
            } else {
                Err(LabelError::Invalid)
            }
        }
        Node::BasicLit { kind, value, .. } => match kind {
            T::String => go_unquote(t.text(*value))
                .map(|s| (s, false))
                .ok_or(LabelError::Invalid),
            T::Null | T::True | T::False => Ok((t.text(*value).to_owned(), true)),
            _ => Err(LabelError::Expression),
        },
        _ => Err(LabelError::Expression),
    }
}

/// Go's `strconv.Unquote` for the double-quoted single-line strings a label may be.
fn go_unquote(lit: &str) -> Option<String> {
    if !lit.starts_with('"') || lit.starts_with("\"\"\"") {
        return None;
    }
    cuecue_syntax::literal::unquote(lit)
        .ok()?
        .into_string()
        .ok()
}

/// Go's `internal.IsDef`.
pub fn is_def(name: &str) -> bool {
    name.starts_with('#') || name.starts_with("_#")
}

/// Go's `internal.IsDefOrHidden`.
pub fn is_def_or_hidden(name: &str) -> bool {
    name.starts_with(['#', '_'])
}

/// The identifier of a label, looking through an old-style alias.
fn label_ident<'t>(t: &'t Tree<'_>, mut l: NodeId) -> Option<&'t str> {
    if let Node::Alias { expr, .. } = t.node(l) {
        l = *expr;
    }
    ident_name(t, l)
}

/// Go's `internal.IsDefinition` of a label.
pub fn is_definition_label(t: &Tree<'_>, l: NodeId) -> bool {
    label_ident(t, l).is_some_and(is_def)
}

/// Go's `internal.IsRegularField`.
pub fn is_regular_field(t: &Tree<'_>, field: NodeId) -> bool {
    let Node::Field(f) = t.node(field) else {
        return true;
    };
    f.label
        .and_then(|l| label_ident(t, l))
        .is_none_or(|n| !n.starts_with(['#', '_']))
}

/// The position of the token `tok` that follows `after` in the tree's source, where Go's
/// parser records a position the [`Tree`] does not keep; invalid if `after` is invalid or the
/// token is not there.
pub fn tok_after(t: &Tree<'_>, after: Pos, tok: &str) -> Pos {
    let Some(off) = after.offset() else {
        return Pos::NONE;
    };
    let src = t.source();
    let b = src.as_bytes();
    let mut i = off as usize;
    loop {
        match b.get(i) {
            Some(b' ' | b'\t' | b'\r' | b'\n') => i += 1,
            Some(b'/') if b.get(i + 1) == Some(&b'/') => {
                while !matches!(b.get(i), None | Some(b'\n')) {
                    i += 1;
                }
            }
            _ => break,
        }
    }
    if !src.get(i..).is_some_and(|s| s.starts_with(tok)) {
        return Pos::NONE;
    }
    #[allow(clippy::cast_possible_truncation)]
    let i = i as u32;
    let rel = match cuecue_syntax::RelPos::of(src, i) {
        cuecue_syntax::RelPos::NoSpace => RelPos::NoSpace,
        cuecue_syntax::RelPos::Blank => RelPos::Blank,
        cuecue_syntax::RelPos::Newline => RelPos::Newline,
        cuecue_syntax::RelPos::NewSection => RelPos::NewSection,
    };
    Pos::scanned(i, rel, false)
}

/// The `(` of a parenthesized postfix alias `~(X)` or `~(K,V)`.
pub fn postfix_alias_lparen(t: &Tree<'_>, tilde: Pos) -> Pos {
    tok_after(t, tilde.offset_by(1), "(")
}

/// The `)` of a parenthesized postfix alias.
pub fn postfix_alias_rparen(t: &Tree<'_>, tilde: Pos, field: NodeId) -> Pos {
    if postfix_alias_lparen(t, tilde).is_valid() {
        tok_after(t, end_pos(t, field), ")")
    } else {
        Pos::NONE
    }
}

/// Go's `n.End()`: the position just past the node's last token.
pub fn end_pos(t: &Tree<'_>, id: NodeId) -> Pos {
    #[allow(clippy::cast_possible_truncation)]
    let len = |s: &str| s.len() as u32;
    match t.node(id) {
        Node::CommentGroup { list, .. } => list
            .last()
            .map_or(Pos::NONE, |c| c.slash.offset_by(len(t.text(c.text)))),
        Node::Attribute { pos, text } => pos.offset_by(len(t.text(*text))),
        Node::Field(f) => match f.attrs.last() {
            Some(&a) => end_pos(t, a),
            None => f.value.map_or(Pos::NONE, |v| end_pos(t, v)),
        },
        Node::FuncParam(f) => {
            if let Some(&a) = f.attrs.last() {
                end_pos(t, a)
            } else if let Some(d) = f.default {
                end_pos(t, d)
            } else if let Some(v) = f.value {
                end_pos(t, v)
            } else if let Some(a) = f.alias {
                end_pos(t, a)
            } else {
                f.label.map_or(Pos::NONE, |l| end_pos(t, l))
            }
        }
        Node::Alias { expr, .. } | Node::Let { expr, .. } | Node::Embed { expr } => {
            end_pos(t, *expr)
        }
        Node::PostfixAlias { tilde, field, .. } => {
            let rparen = postfix_alias_rparen(t, *tilde, *field);
            if rparen.is_valid() {
                rparen.offset_by(1)
            } else {
                end_pos(t, *field)
            }
        }
        Node::Comprehension {
            value, fallback, ..
        } => end_pos(t, fallback.unwrap_or(*value)),
        Node::BadExpr { to, .. } | Node::BadDecl { to, .. } => *to,
        Node::Ident { pos, name } => pos.offset_by(len(t.text(*name))),
        Node::BasicLit { pos, value, .. } => pos.offset_by(len(t.text(*value))),
        Node::Interpolation { elts } => elts.last().map_or(Pos::NONE, |&e| end_pos(t, e)),
        Node::Func {
            func,
            lparen,
            params,
            ellipsis,
            rparen,
            ret,
            body,
        } => {
            if let Some(x) = body.or(*ret) {
                end_pos(t, x)
            } else if rparen.is_valid() {
                rparen.offset_by(1)
            } else if let Some(&p) = params.last() {
                end_pos(t, p)
            } else if ellipsis.is_valid() {
                ellipsis.offset_by(3)
            } else if lparen.is_valid() {
                lparen.offset_by(1)
            } else if func.is_valid() {
                func.offset_by(4)
            } else {
                Pos::NONE
            }
        }
        Node::Struct {
            lbrace,
            elts,
            rbrace,
            ..
        } => {
            if *lbrace == Pos::NONE && !elts.is_empty() {
                end_pos(t, elts[elts.len() - 1])
            } else {
                rbrace.offset_by(1)
            }
        }
        Node::List { rbrack, .. } | Node::Index { rbrack, .. } | Node::Slice { rbrack, .. } => {
            rbrack.offset_by(1)
        }
        Node::Ellipsis { pos, ty } => ty.map_or_else(|| pos.offset_by(3), |ty| end_pos(t, ty)),
        Node::Try { pos, expr, .. } => expr.map_or_else(|| pos.offset_by(3), |e| end_pos(t, e)),
        Node::For { source, .. } => end_pos(t, *source),
        Node::If { cond, .. } => end_pos(t, *cond),
        Node::Fallback { body, .. } => end_pos(t, *body),
        Node::Paren { rparen, .. } | Node::Call { rparen, .. } => rparen.offset_by(1),
        Node::Selector { sel, .. } => end_pos(t, *sel),
        Node::Unary { x, .. } => end_pos(t, *x),
        Node::Binary { y, .. } => end_pos(t, *y),
        Node::Postfix { op, pos, .. } => pos.offset_by(if *op == T::Ellipsis { 3 } else { 1 }),
        Node::Bottom { pos } => pos.offset_by(1),
        Node::ImportSpec { path, .. } => end_pos(t, *path),
        Node::ImportDecl { rparen, specs, .. } => {
            if rparen.is_valid() {
                rparen.offset_by(1)
            } else {
                specs.first().map_or(Pos::NONE, |&s| end_pos(t, s))
            }
        }
        Node::Package { name, .. } => end_pos(t, *name),
        Node::File { decls } => decls.last().map_or(Pos::NONE, |&d| end_pos(t, d)),
    }
}

/// Go's `astutil.ImportInfo`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportInfo {
    /// The identifier used to refer to the import.
    pub ident: String,
    /// The full import path, including the qualifier.
    pub id: String,
}

/// Go's `ast.ParseImportPath(p).Qualifier`.
pub fn import_qualifier(p: &str) -> String {
    if let Some(i) = p.rfind(['/', ':'])
        && p.as_bytes()[i] == b':'
    {
        return p[i + 1..].to_owned();
    }
    let path = match p.split_once('@') {
        Some((path, v)) if !v.is_empty() => path,
        _ => p,
    };
    let q = path.rsplit_once('/').map_or(path, |(_, q)| q);
    if !cuecue_syntax::literal::is_valid_ident(q) || q.starts_with('#') || q == "_" {
        return String::new();
    }
    q.to_owned()
}

/// Go's `astutil.ParseImportSpec`.
pub fn parse_import_spec(t: &Tree<'_>, spec: NodeId) -> Option<ImportInfo> {
    let Node::ImportSpec { name, path } = t.node(spec) else {
        return None;
    };
    let Node::BasicLit { value, .. } = t.node(*path) else {
        return None;
    };
    let id = go_unquote(t.text(*value))?;
    let ident = match name {
        Some(n) => ident_name(t, *n).unwrap_or_default().to_owned(),
        None => import_qualifier(&id),
    };
    Some(ImportInfo { ident, id })
}

/// Go's `ast.NewImport(name, path)`.
pub fn new_import(t: &mut Tree<'_>, name: Option<&str>, path: &str) -> NodeId {
    let name = name.map(|n| new_ident(t, n));
    let path = new_string(t, path);
    t.push(Node::ImportSpec { name, path })
}

/// Go's `File.ImportDecls`: the import declarations of the preamble.
pub fn import_decls(t: &Tree<'_>, file: NodeId) -> Vec<NodeId> {
    let Node::File { decls } = t.node(file) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &d in decls {
        match t.node(d) {
            Node::CommentGroup { .. } | Node::Package { .. } | Node::Attribute { .. } => {}
            Node::ImportDecl { .. } => out.push(d),
            _ => break,
        }
    }
    out
}

/// Go's `File.ImportSpecs`.
pub fn import_specs(t: &Tree<'_>, file: NodeId) -> Vec<NodeId> {
    import_decls(t, file)
        .into_iter()
        .flat_map(|d| match t.node(d) {
            Node::ImportDecl { specs, .. } => specs.clone(),
            _ => Vec::new(),
        })
        .collect()
}

/// Go's `Attribute.Split`: the attribute's name and body.
pub fn attr_split<'t>(t: &'t Tree<'_>, attr: NodeId) -> (&'t str, &'t str) {
    let Node::Attribute { text, .. } = t.node(attr) else {
        return ("", "");
    };
    let s = t.text(*text);
    match (s.strip_prefix('@'), s.ends_with(')'), s.split_once('(')) {
        (Some(_), true, Some((name, body))) => (&name[1..], &body[..body.len() - 1]),
        _ => ("", ""),
    }
}

/// Go's `internal.VersionAttr`: the file's `@version` attribute, if any.
pub fn version_attr(t: &Tree<'_>, file: NodeId) -> Option<NodeId> {
    let Node::File { decls } = t.node(file) else {
        return None;
    };
    for &d in decls {
        match t.node(d) {
            Node::CommentGroup { .. } => {}
            Node::Attribute { .. } => {
                if attr_split(t, d).0 == "version" {
                    return Some(d);
                }
            }
            _ => return None,
        }
    }
    None
}

/// Go's unexported `insertImport`: adds `spec` to the file's imports unless an import of the
/// same path under the same name exists, and returns the spec the file now holds.
pub(crate) fn insert_import(t: &mut Tree<'_>, file: NodeId, spec: NodeId) -> NodeId {
    let x = parse_import_spec(t, spec).unwrap_or_default();
    let decls = match t.node(file) {
        Node::File { decls } => decls.clone(),
        _ => return spec,
    };
    let mut imports = None;
    let mut orig = None;
    let mut p = 0;
    for (i, &d) in decls.iter().enumerate() {
        match t.node(d) {
            Node::Package { .. } | Node::CommentGroup { .. } => p = i + 1,
            Node::Attribute { .. } => {}
            Node::ImportDecl { specs, .. } => {
                p = i + 1;
                imports = Some(d);
                for &s in specs {
                    let y = parse_import_spec(t, s).unwrap_or_default();
                    if y.id != x.id {
                        continue;
                    }
                    orig = Some(s);
                    if x.ident.is_empty() || y.ident == x.ident {
                        return s;
                    }
                }
            }
            _ => break,
        }
    }
    let imports = imports.unwrap_or_else(|| {
        let d = t.push(Node::ImportDecl {
            import: Pos::NONE,
            lparen: Pos::NONE,
            specs: Vec::new(),
            rparen: Pos::NONE,
        });
        if let Node::File { decls } = t.node_mut(file) {
            decls.insert(p, d);
        }
        d
    });
    let spec = clone_import_spec(t, spec);
    if let Some(o) = orig {
        copy_comments(t, spec, o);
    }
    if let Node::ImportDecl { specs, .. } = t.node_mut(imports) {
        specs.push(spec);
    }
    spec
}

/// Go's `ast.Clone` of an import spec.
fn clone_import_spec(t: &mut Tree<'_>, spec: NodeId) -> NodeId {
    let Node::ImportSpec { name, path } = t.node(spec).clone() else {
        return spec;
    };
    let name = name.map(|n| {
        let c = t.node(n).clone();
        let id = t.push(c);
        copy_comments(t, id, n);
        id
    });
    let c = t.node(path).clone();
    let path2 = t.push(c);
    copy_comments(t, path2, path);
    let id = t.push(Node::ImportSpec { name, path: path2 });
    copy_comments(t, id, spec);
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualifiers() {
        assert_eq!(import_qualifier("list"), "list");
        assert_eq!(import_qualifier("example.com/foo/bar"), "bar");
        assert_eq!(import_qualifier("example.com/foo:baz"), "baz");
        assert_eq!(import_qualifier("example.com/foo@v1"), "foo");
        assert_eq!(import_qualifier("example.com/foo-bar"), "");
    }
}
