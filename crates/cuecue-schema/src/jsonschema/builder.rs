//! A port of Go's `encoding/jsonschema/internal/structbuilder`: builds the output file from
//! values put at CUE paths, and hands out references to those paths.

use std::collections::HashMap;

use cuecue_format::{Constraint, Node, NodeId, RelPos};
use cuecue_syntax::lexer::TokenKind as T;

use crate::out::Out;
use crate::path::{CuePath, Selector};

#[derive(Debug, Default)]
struct Entry {
    value: Option<NodeId>,
    /// Go's `seq`: the node's order when created from base data, else 0. Base nodes come
    /// first, in that order, and render as nested struct literals.
    seq: usize,
    comment: Option<NodeId>,
    entries: HashMap<Selector, usize>,
}

/// The file being built (Go's `structbuilder.Builder`).
#[derive(Debug)]
pub(crate) struct Builder {
    nodes: Vec<Entry>,
    root_refs: bool,
    /// The identifiers starting references made by [`Builder::get_ref`]; [`Builder::syntax`]
    /// links each to the top-level field it names (Go's `refIdents` and `rootRefIdents`).
    ref_idents: Vec<NodeId>,
    /// While base data is added: new nodes get a sequence number.
    seeding: bool,
    seq: usize,
}

/// Base data for [`Builder::add_base`] (Go's `Config.Base`, restricted to what it accepts):
/// struct and list literals of fields, `_` placeholders and opaque leaves.
#[derive(Debug, Clone)]
pub(crate) enum Base {
    Struct(Vec<(String, Base)>),
    List(Vec<Base>),
    /// `_`: a position a schema may be put at.
    Hole,
    /// Plain data, rendered by the `leaf` function given to [`Builder::add_base`].
    Leaf(crate::jsonschema::doc::V),
}

/// Renders a [`Base::Leaf`].
pub(crate) type LeafFn<'a> = dyn Fn(&mut Out, crate::jsonschema::doc::V) -> NodeId + 'a;

const ROOT_IDENT: &str = "_schema";

impl Default for Builder {
    fn default() -> Self {
        Builder {
            nodes: vec![Entry::default()],
            root_refs: false,
            ref_idents: Vec::new(),
            seeding: false,
            seq: 0,
        }
    }
}

/// Go's `labelForSelector`.
pub(crate) fn label_for_selector(o: &mut Out, sel: &Selector) -> Result<NodeId, String> {
    match sel {
        Selector::Index(_) => Err(format!(
            "cannot form label for selector {sel:?} with type IndexLabel"
        )),
        Selector::Str(_) if !sel.is_ident_label() => Ok(o.lit(T::String, &sel.to_string())),
        _ => Ok(o.ident(&sel.unquoted())),
    }
}

/// Go's `PathRefSyntax`: selects `path` from `root`.
pub(crate) fn path_ref(o: &mut Out, path: &[Selector], root: NodeId) -> Result<NodeId, String> {
    let mut x = root;
    for s in path {
        x = match s {
            Selector::Index(i) => o.index(x, *i),
            _ => {
                let l = label_for_selector(o, s)?;
                o.sel_label(x, l)
            }
        };
    }
    Ok(x)
}

impl Builder {
    fn entry(&mut self, path: &CuePath) -> usize {
        let mut n = 0;
        for s in path.selectors() {
            n = match self.nodes[n].entries.get(s) {
                Some(&c) => c,
                None => {
                    let c = self.nodes.len();
                    let mut e = Entry::default();
                    if self.seeding {
                        self.seq += 1;
                        e.seq = self.seq;
                    }
                    self.nodes.push(e);
                    self.nodes[n].entries.insert(s.clone(), c);
                    c
                }
            };
        }
        n
    }

    /// Go's `AddBase`: seeds the builder with `base`, keeping its field order. A `_`
    /// placeholder records a position without a value.
    pub(crate) fn add_base(
        &mut self,
        o: &mut Out,
        base: &[(String, Base)],
        leaf: &LeafFn<'_>,
    ) -> Result<(), String> {
        self.seeding = true;
        let mut path = Vec::new();
        let r = base
            .iter()
            .try_for_each(|(k, v)| self.add_base_field(o, leaf, &mut path, k, v));
        self.seeding = false;
        r
    }

    fn add_base_field(
        &mut self,
        o: &mut Out,
        leaf: &LeafFn<'_>,
        path: &mut Vec<Selector>,
        name: &str,
        v: &Base,
    ) -> Result<(), String> {
        path.push(Selector::Str(name.to_owned()));
        let r = self.add_base_expr(o, leaf, path, v);
        path.pop();
        r
    }

    fn add_base_expr(
        &mut self,
        o: &mut Out,
        leaf: &LeafFn<'_>,
        path: &mut Vec<Selector>,
        e: &Base,
    ) -> Result<(), String> {
        let value = match e {
            Base::Struct(elts) if !elts.is_empty() => {
                self.entry(&CuePath(path.clone()));
                return elts
                    .iter()
                    .try_for_each(|(k, v)| self.add_base_field(o, leaf, path, k, v));
            }
            Base::List(elts) if !elts.is_empty() => {
                self.entry(&CuePath(path.clone()));
                for (i, x) in elts.iter().enumerate() {
                    path.push(Selector::Index(i));
                    let r = self.add_base_expr(o, leaf, path, x);
                    path.pop();
                    r?;
                }
                return Ok(());
            }
            Base::Hole => {
                self.entry(&CuePath(path.clone()));
                return Ok(());
            }
            // An empty struct or list is kept as a leaf value.
            Base::Struct(_) => o.struct_(Vec::new()),
            Base::List(_) => o.list(Vec::new()),
            Base::Leaf(x) => leaf(o, *x),
        };
        let p = CuePath(path.clone());
        if !self.put(&p, value, None) {
            return Err(format!("duplicate value in base data at {p}"));
        }
        Ok(())
    }

    /// Go's `Put`: false if the path already has a value.
    pub(crate) fn put(&mut self, path: &CuePath, value: NodeId, comment: Option<NodeId>) -> bool {
        let e = self.entry(path);
        let e = &mut self.nodes[e];
        if e.value.is_some() {
            return false;
        }
        e.value = Some(value);
        if e.comment.is_none() {
            e.comment = comment;
        }
        true
    }

    /// Go's `GetRef`.
    pub(crate) fn get_ref(&mut self, o: &mut Out, path: &CuePath) -> Result<NodeId, String> {
        let Some((first, rest)) = path.selectors().split_first() else {
            self.root_refs = true;
            let r = o.ident(ROOT_IDENT);
            self.ref_idents.push(r);
            return Ok(r);
        };
        let base = label_for_selector(o, first)?;
        if !matches!(o.node(base), Node::Ident { .. }) {
            return Err(format!(
                "initial element of path \"{path}\" must be expressed as an identifier"
            ));
        }
        self.ref_idents.push(base);
        path_ref(o, rest, base)
    }

    /// Go's `Syntax`: the file's declarations, and its doc comment.
    pub(crate) fn syntax(&self, o: &mut Out) -> Result<(Vec<NodeId>, Option<NodeId>), String> {
        let mut decls = Vec::new();
        let mut path = Vec::new();
        self.append_decls(o, 0, &mut path, &mut decls)?;
        // Go fixes up references once the fields exist: each to the top-level field it
        // names, a reference to the root to the field holding the root expression.
        let root_ref = |o: &Out, id: NodeId| o.ident_name(id) == Some(ROOT_IDENT);
        for &d in &decls {
            let Node::Field(f) = o.node(d) else { continue };
            let Some(name) = f.label.and_then(|l| o.ident_name(l)).map(str::to_owned) else {
                continue;
            };
            for &id in &self.ref_idents {
                if !root_ref(o, id) && o.ident_name(id) == Some(name.as_str()) {
                    o.link(id, d);
                }
            }
        }
        let decls = if self.root_refs {
            let root_expr = expr_from_decls(o, decls);
            let r = o.ident(ROOT_IDENT);
            let embed = o.embed(r);
            let label = o.ident(ROOT_IDENT);
            let f = o.field(label, Constraint::None, root_expr);
            for &id in &self.ref_idents {
                if root_ref(o, id) {
                    o.link(id, f);
                }
            }
            vec![embed, f]
        } else {
            decls
        };
        let comment = self.nodes[0].comment;
        if let Some(c) = comment
            && let Node::CommentGroup { doc, .. } = o.node_mut(c)
        {
            *doc = false;
        }
        Ok((decls, comment))
    }

    fn append_decls(
        &self,
        o: &mut Out,
        n: usize,
        path: &mut Vec<Selector>,
        decls: &mut Vec<NodeId>,
    ) -> Result<(), String> {
        let e = &self.nodes[n];
        let num_index = e
            .entries
            .keys()
            .filter(|s| matches!(s, Selector::Index(_)))
            .count();
        if num_index > 0 {
            if num_index < e.entries.len() {
                return Err(format!(
                    "at path {}: cannot mix list-index and field entries",
                    CuePath(path.clone())
                ));
            }
            if e.value.is_some() {
                return Err(format!(
                    "cannot combine value and list elements at path {}",
                    CuePath(path.clone())
                ));
            }
            let list = self.list_syntax(o, n)?;
            return append_field(o, decls, path, list, e.comment);
        }
        if e.seq != 0 {
            return self.append_base_decls(o, n, path, decls);
        }
        let sels = self.sorted_entries(n);
        match e.value {
            Some(v) if !sels.is_empty() => {
                let mut inner = Vec::new();
                append_field(o, &mut inner, &[], v, e.comment)?;
                let mut ipath = Vec::new();
                for (s, c) in sels {
                    ipath.push(s.clone());
                    self.append_decls(o, c, &mut ipath, &mut inner)?;
                    ipath.pop();
                }
                let x = expr_from_decls(o, inner);
                append_field(o, decls, path, x, e.comment)
            }
            _ => {
                if let Some(v) = e.value {
                    append_field(o, decls, path, v, e.comment)?;
                }
                for (s, c) in sels {
                    path.push(s.clone());
                    self.append_decls(o, c, path, decls)?;
                    path.pop();
                }
                Ok(())
            }
        }
    }

    /// Go's `appendBaseDecls`: a node from base data, as one field holding its contents in
    /// base order, rather than flattened path declarations.
    fn append_base_decls(
        &self,
        o: &mut Out,
        n: usize,
        path: &mut Vec<Selector>,
        decls: &mut Vec<NodeId>,
    ) -> Result<(), String> {
        let e = &self.nodes[n];
        if e.entries.is_empty() {
            // A placeholder position that nothing was put into.
            let v = e.value.unwrap_or_else(|| o.top());
            return append_field(o, decls, path, v, e.comment);
        }
        if e.entries.len() == 1 && e.value.is_none() {
            // A single entry reads best as part of a flattened path (a: b: c: value).
            if let Some((s, &c)) = e.entries.iter().next() {
                path.push(s.clone());
                let r = self.append_decls(o, c, path, decls);
                path.pop();
                return r;
            }
        }
        let mut inner = Vec::new();
        if let Some(v) = e.value {
            append_decls_expr(o, &mut inner, v);
        }
        let mut ipath = Vec::new();
        for (s, c) in self.sorted_entries(n) {
            ipath.push(s.clone());
            self.append_decls(o, c, &mut ipath, &mut inner)?;
            ipath.pop();
        }
        // Leave the layout of the fields to the formatter.
        for &d in &inner {
            o.clear_rel(d);
        }
        let st = o.struct_raw(inner);
        append_field(o, decls, path, st, e.comment)
    }

    /// Go's `sortedEntries`: entries from base data first, in base order, then the rest in
    /// selector order.
    fn sorted_entries(&self, n: usize) -> Vec<(&Selector, usize)> {
        let e = &self.nodes[n];
        let mut sels: Vec<(&Selector, usize)> = e.entries.iter().map(|(s, &c)| (s, c)).collect();
        sels.sort_by(|a, b| {
            let (s1, s2) = (self.nodes[a.1].seq, self.nodes[b.1].seq);
            match (s1 != 0, s2 != 0) {
                (true, true) => s1.cmp(&s2),
                (true, false) => std::cmp::Ordering::Less,
                (false, true) => std::cmp::Ordering::Greater,
                (false, false) => a.0.cmp_go(b.0),
            }
        });
        sels
    }

    fn list_syntax(&self, o: &mut Out, n: usize) -> Result<NodeId, String> {
        let e = &self.nodes[n];
        let max = e
            .entries
            .keys()
            .filter_map(|s| match s {
                Selector::Index(i) => Some(*i),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let mut elts: Vec<NodeId> = (0..=max).map(|_| o.top()).collect();
        for (s, &c) in &e.entries {
            let Selector::Index(i) = s else { continue };
            let mut d = Vec::new();
            self.append_decls(o, c, &mut Vec::new(), &mut d)?;
            if d.is_empty() {
                continue;
            }
            for &x in &d {
                o.clear_rel(x);
            }
            let x = expr_from_decls(o, d);
            o.clear_rel(x);
            elts[*i] = x;
        }
        Ok(o.list(elts))
    }
}

fn expr_from_decls(o: &mut Out, decls: Vec<NodeId>) -> NodeId {
    if let [d] = decls[..]
        && let Node::Embed { expr } = *o.node(d)
    {
        return expr;
    }
    o.struct_raw(decls)
}

/// Go's `appendDeclsExpr`.
fn append_decls_expr(o: &mut Out, decls: &mut Vec<NodeId>, expr: NodeId) {
    if let Some(elts) = o.struct_elts(expr) {
        decls.extend_from_slice(elts);
    } else {
        let e = o.embed(expr);
        o.set_rel(e, RelPos::NewSection);
        decls.push(e);
    }
}

/// Go's `appendField`.
fn append_field(
    o: &mut Out,
    decls: &mut Vec<NodeId>,
    path: &[Selector],
    v: NodeId,
    comment: Option<NodeId>,
) -> Result<(), String> {
    if path.is_empty() {
        append_decls_expr(o, decls, v);
        return Ok(());
    }
    let elt = expr_at_path(o, path, v)?;
    if let Some(c) = comment {
        o.set_comments(elt, vec![c]);
    }
    o.set_rel(elt, RelPos::NewSection);
    decls.push(elt);
    Ok(())
}

/// Go's `exprAtPath`, returning the outermost field.
fn expr_at_path(o: &mut Out, path: &[Selector], mut x: NodeId) -> Result<NodeId, String> {
    let mut field = x;
    for (i, s) in path.iter().enumerate().rev() {
        let label = label_for_selector(o, s)?;
        o.set_rel(
            label,
            if i == 0 {
                RelPos::Newline
            } else {
                RelPos::Blank
            },
        );
        field = o.field(label, Constraint::None, x);
        if i > 0 {
            x = o.struct_raw(vec![field]);
        }
    }
    Ok(field)
}
