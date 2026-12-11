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
    comment: Option<NodeId>,
    entries: HashMap<Selector, usize>,
}

/// The file being built (Go's `structbuilder.Builder`).
#[derive(Debug)]
pub(crate) struct Builder {
    nodes: Vec<Entry>,
    root_refs: bool,
}

const ROOT_IDENT: &str = "_schema";

impl Default for Builder {
    fn default() -> Self {
        Builder {
            nodes: vec![Entry::default()],
            root_refs: false,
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
                    self.nodes.push(Entry::default());
                    self.nodes[n].entries.insert(s.clone(), c);
                    c
                }
            };
        }
        n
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
            return Ok(o.ident(ROOT_IDENT));
        };
        let base = label_for_selector(o, first)?;
        if !matches!(o.node(base), Node::Ident { .. }) {
            return Err(format!(
                "initial element of path \"{path}\" must be expressed as an identifier"
            ));
        }
        path_ref(o, rest, base)
    }

    /// Go's `Syntax`: the file's declarations, and its doc comment.
    pub(crate) fn syntax(&self, o: &mut Out) -> Result<(Vec<NodeId>, Option<NodeId>), String> {
        let mut decls = Vec::new();
        let mut path = Vec::new();
        self.append_decls(o, 0, &mut path, &mut decls)?;
        let decls = if self.root_refs {
            let root_expr = expr_from_decls(o, decls);
            let r = o.ident(ROOT_IDENT);
            let embed = o.embed(r);
            let label = o.ident(ROOT_IDENT);
            let f = o.field(label, Constraint::None, root_expr);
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
        let mut sels: Vec<(&Selector, usize)> = e.entries.iter().map(|(s, &c)| (s, c)).collect();
        sels.sort_by(|a, b| a.0.cmp_go(b.0));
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
