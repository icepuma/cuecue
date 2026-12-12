//! Building CUE syntax: thin constructors over [`cuecue_format::Tree`] mirroring Go's `ast.New*`
//! helpers, import bookkeeping (Go's `astutil.Sanitize` as far as generated schemas need it) and
//! printing with `cue fmt`'s printer.

use std::collections::{HashMap, HashSet};

use cuecue_format::{
    Comment, Constraint, FieldData, FormatOptions, Node, NodeId, Pos, RelPos, Tree,
};
use cuecue_syntax::lexer::TokenKind as T;

use crate::lit;

/// The input offset of output text that has no position (Go's `token.NoPos`).
pub(crate) const NOPOS: u32 = u32::MAX;

/// Called for each identifier with the label scopes around it.
type RefVisitor<'a> = dyn FnMut(&Out, NodeId, &[HashMap<String, NodeId>]) + 'a;

/// A syntax tree under construction.
#[derive(Debug)]
pub(crate) struct Out {
    pub(crate) t: Tree<'static>,
    /// Identifiers that refer to an imported package, with its import path (Go's
    /// `ast.Ident.Node` pointing at an `ast.ImportSpec`).
    imports: HashMap<NodeId, String>,
    /// Identifiers that refer to a field, with that field (Go's `ast.Ident.Node` pointing at
    /// the field's value), for [`Out::sanitize`] to unshadow.
    links: HashMap<NodeId, NodeId>,
    /// Nodes decoded from an input value, with the value's offset in the input.
    marks: Vec<(NodeId, u32)>,
}

/// Go's `token.Pos` set by `ast.SetPos` from a value in another file: a valid position with
/// no layout hint of its own.
pub(crate) const VALID: Pos = Pos::scanned(0, RelPos::None, false);

impl Default for Out {
    fn default() -> Self {
        Out {
            t: Tree::new(""),
            imports: HashMap::new(),
            links: HashMap::new(),
            marks: Vec::new(),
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

    /// Go's `setPos`: the node gets a position from the input, without a layout hint. Only
    /// brackets tell a scanned position from none (braces are kept, a one-element list loses
    /// its trailing comma), so other first tokens just lose their hint.
    pub(crate) fn set_pos(&mut self, n: NodeId) {
        let first = self.first_token(n);
        match self.t.node_mut(first) {
            Node::Struct { lbrace: p, .. } | Node::List { lbrack: p, .. } => *p = VALID,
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

    /// Go's `ast.SetRelPos(n, token.NoRelPos)`.
    pub(crate) fn clear_rel(&mut self, n: NodeId) {
        self.t.set_rel(n, RelPos::None);
    }

    pub(crate) fn is_top(&self, n: NodeId) -> bool {
        matches!(self.t.node(n), Node::Ident { name, .. } if self.t.text(*name) == "_")
    }

    /// Records that the identifier `ident` refers to `field`.
    pub(crate) fn link(&mut self, ident: NodeId, field: NodeId) {
        self.links.insert(ident, field);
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
        // Fields given an alias for a reference shadowed where it is used (Go's `altMap`).
        let mut aliased: Vec<(NodeId, String)> = Vec::new();
        let mut scopes: Vec<HashMap<String, NodeId>> = Vec::new();
        self.visit_refs(file, &mut scopes, &mut |o, id, scopes| {
            if let Some(&field) = o.links.get(&id) {
                let qual = o.ident_name(id).unwrap_or_default();
                let found = scopes.iter().rev().find_map(|s| s.get(qual));
                if found.is_none_or(|&d| d == field) {
                    return;
                }
                let name = if let Some((_, n)) = aliased.iter().find(|(f, _)| *f == field) {
                    n.clone()
                } else {
                    let n = unique_name(qual, &names, &taken);
                    names.insert(n.clone());
                    aliased.push((field, n.clone()));
                    n
                };
                renames.push((id, name));
                return;
            }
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
            let shadowed = scopes.iter().any(|s| s.contains_key(&qual));
            let name = if shadowed || taken.contains_key(&qual) {
                unique_name(&qual, &names, &taken)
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
        // Go's `bindField`, in the postfix form: the file states no language version, so
        // the current one, with aliasv2, applies.
        for (field, name) in aliased {
            let ident = self.ident(&name);
            let alias = self.push(Node::PostfixAlias {
                tilde: Pos::NONE,
                label: None,
                field: ident,
            });
            if let Node::Field(f) = self.t.node_mut(field) {
                f.alias = Some(alias);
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
    fn visit_refs(
        &self,
        n: NodeId,
        scopes: &mut Vec<HashMap<String, NodeId>>,
        f: &mut RefVisitor<'_>,
    ) {
        match self.t.node(n) {
            Node::Ident { .. } => f(self, n, scopes),
            Node::Struct { elts, .. } | Node::File { decls: elts } => {
                let scope = elts
                    .iter()
                    .filter_map(|&d| match self.t.node(d) {
                        Node::Field(fd) => fd
                            .label
                            .and_then(|l| self.ident_name(l))
                            .map(|l| (l.to_owned(), d)),
                        _ => None,
                    })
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
    /// The most recent input position assigned to a generated node.
    pub(crate) fn input_offset(&self, n: NodeId) -> Option<u32> {
        self.marks
            .iter()
            .rev()
            .find_map(|&(id, off)| (id == n).then_some(off))
    }

    /// Records that `n` was decoded from the input value at offset `input`.
    pub(crate) fn mark(&mut self, n: NodeId, input: u32) {
        self.marks.push((n, input));
    }

    /// The number of `//` lines the printed `file` starts with that are its own comment: Go's
    /// generators give a schema's title and description to the file, to its package clause,
    /// or as a comment declaration before the others.
    pub(crate) fn head_lines(&self, file: NodeId) -> usize {
        let lines = |cgs: &[NodeId]| -> usize {
            cgs.iter()
                .map(|&cg| match self.t.node(cg) {
                    Node::CommentGroup { list, .. } => list.len(),
                    _ => 0,
                })
                .sum()
        };
        let mut n = lines(self.t.comments(file));
        if let Node::File { decls } = self.t.node(file)
            && let Some(&d) = decls.first()
        {
            n += match self.t.node(d) {
                Node::CommentGroup { .. } => lines(&[d]),
                Node::Package { .. } => lines(self.t.comments(d)),
                _ => 0,
            };
        }
        n
    }

    /// Like [`Out::print`], plus where the marked nodes are: pairs of an offset in the output
    /// (the node's first token) and the offset in the input it was decoded from, ordered by
    /// output offset; other text maps to [`NOPOS`]. Empty if the tokens of the output cannot
    /// be matched with the tree.
    pub(crate) fn print_with_map(&mut self, root: NodeId) -> (String, Vec<(u32, u32)>) {
        let text = self.print(root);
        // The printer keeps the tree's leaves (identifiers, literals, attributes) in order,
        // one token each: match them with the tokens of the output.
        let mut leaves = Vec::new();
        self.leaves(root, &mut leaves);
        let (tokens, _) = cuecue_syntax::lexer::tokenize(&text, cuecue_syntax::FileId(0));
        let tokens: Vec<_> = tokens
            .into_iter()
            .filter(|t| {
                t.kind != cuecue_syntax::lexer::TokenKind::Comment && !t.is_inserted_comma()
            })
            .collect();
        // Indexes in `tokens` of the leaf tokens.
        let starts: Vec<usize> = (0..tokens.len())
            .filter(|&i| {
                use cuecue_syntax::lexer::TokenKind as K;
                let t = tokens[i];
                matches!(
                    t.kind,
                    K::Ident
                        | K::Int
                        | K::Float
                        | K::String
                        | K::Bottom
                        | K::Attribute
                        | K::True
                        | K::False
                        | K::Null
                )
            })
            .collect();
        if starts.len() != leaves.len() {
            return (text, Vec::new());
        }
        // Per marked node: its first token, found from its first leaf and the tokens printed
        // before that leaf (`>=` of `>=5`, `[` of a list). The first mark of a token wins.
        let leaf_token: HashMap<NodeId, usize> = leaves.iter().copied().zip(starts).collect();
        let mut at: HashMap<u32, u32> = HashMap::new();
        for &(n, input) in &self.marks {
            let mut l = Vec::new();
            self.leaves(n, &mut l);
            if let Some(&i) = l.first().and_then(|f| leaf_token.get(f)) {
                let k = self.tokens_before_leaf(n);
                at.entry(tokens[i.saturating_sub(k)].span.start)
                    .or_insert(input);
            }
        }
        // Every other token has no position, as its node has none in Go: it must not take
        // the position of the marked text before it.
        for t in &tokens {
            at.entry(t.span.start).or_insert(NOPOS);
        }
        let mut map: Vec<(u32, u32)> = at.into_iter().collect();
        map.sort_unstable();
        // Consecutive tokens without a position are one stretch.
        map.dedup_by(|b, a| a.1 == NOPOS && b.1 == NOPOS);
        (text, map)
    }

    /// How many tokens of `n` precede its first leaf: unary operators and opening brackets.
    fn tokens_before_leaf(&self, mut n: NodeId) -> usize {
        let mut k = 0;
        loop {
            match self.t.node(n) {
                Node::Unary { x, .. } | Node::Paren { x, .. } => {
                    k += 1;
                    n = *x;
                }
                Node::List { elts, .. } if !elts.is_empty() => {
                    k += 1;
                    n = elts[0];
                }
                Node::Binary { x, .. } | Node::Call { fun: x, .. } | Node::Selector { x, .. } => {
                    n = *x;
                }
                _ => return k,
            }
        }
    }

    /// The leaf nodes under `n` in source order; `package` and `import` keywords count as
    /// leaves of their declarations (they lex as identifiers).
    fn leaves(&self, n: NodeId, out: &mut Vec<NodeId>) {
        let go = |x: &Option<NodeId>, out: &mut Vec<NodeId>| {
            if let Some(x) = x {
                self.leaves(*x, out);
            }
        };
        match self.t.node(n) {
            Node::Ident { .. }
            | Node::BasicLit { .. }
            | Node::Bottom { .. }
            | Node::Attribute { .. }
            | Node::Interpolation { .. } => out.push(n),
            Node::BadExpr { .. } | Node::BadDecl { .. } | Node::CommentGroup { .. } => {}
            Node::Field(f) | Node::FuncParam(f) => {
                go(&f.alias, out);
                go(&f.label, out);
                go(&f.value, out);
                go(&f.default, out);
                for &a in &f.attrs {
                    self.leaves(a, out);
                }
            }
            Node::Struct { elts, .. } | Node::List { elts, .. } => {
                for &e in elts {
                    self.leaves(e, out);
                }
            }
            Node::File { decls: xs } | Node::ImportDecl { specs: xs, .. } => {
                if matches!(self.t.node(n), Node::ImportDecl { .. }) {
                    out.push(n);
                }
                for &e in xs {
                    self.leaves(e, out);
                }
            }
            Node::Package { name, .. } => {
                out.push(n);
                self.leaves(*name, out);
            }
            Node::Func {
                params, ret, body, ..
            } => {
                for &p in params {
                    self.leaves(p, out);
                }
                go(ret, out);
                go(body, out);
            }
            Node::Ellipsis { ty, .. } => go(ty, out),
            Node::For {
                key, value, source, ..
            } => {
                go(key, out);
                self.leaves(*value, out);
                self.leaves(*source, out);
            }
            Node::If { cond: x, .. }
            | Node::Fallback { body: x, .. }
            | Node::Paren { x, .. }
            | Node::Unary { x, .. }
            | Node::Postfix { x, .. }
            | Node::Embed { expr: x } => self.leaves(*x, out),
            Node::Let { ident, expr, .. } | Node::Alias { ident, expr } => {
                self.leaves(*ident, out);
                self.leaves(*expr, out);
            }
            Node::Try { ident, expr, .. } => {
                go(ident, out);
                go(expr, out);
            }
            Node::Selector { x, sel: y }
            | Node::Index { x, index: y, .. }
            | Node::Binary { x, y, .. } => {
                self.leaves(*x, out);
                self.leaves(*y, out);
            }
            Node::Slice { x, low, high, .. } => {
                self.leaves(*x, out);
                go(low, out);
                go(high, out);
            }
            Node::Call { fun, args, .. } => {
                self.leaves(*fun, out);
                for &a in args {
                    self.leaves(a, out);
                }
            }
            Node::PostfixAlias { label, field, .. } => {
                go(label, out);
                self.leaves(*field, out);
            }
            Node::ImportSpec { name, path } => {
                go(name, out);
                self.leaves(*path, out);
            }
            Node::Comprehension {
                clauses,
                value,
                fallback,
            } => {
                for &c in clauses {
                    self.leaves(c, out);
                }
                self.leaves(*value, out);
                go(fallback, out);
            }
        }
    }

    pub(crate) fn print(&mut self, root: NodeId) -> String {
        let opts = FormatOptions {
            simplify: true,
            ..FormatOptions::default()
        };
        cuecue_format::print(&mut self.t, root, &opts)
    }
}

/// Go's `sanitizer.uniqueName`: `base_1`, `base_2`, ... whichever is first free.
fn unique_name(base: &str, names: &HashSet<String>, taken: &HashMap<String, String>) -> String {
    let mut i = 1;
    loop {
        let n = format!("{base}_{i}");
        if !names.contains(&n) && !taken.contains_key(&n) {
            return n;
        }
        i += 1;
    }
}
