//! What the old semantics closed that the rewrite must leave alone: fields reached through
//! comprehensions (Go's `oldClosedCompFields`) and guards reading a literal through an alias
//! (Go's `guardsThroughAliases`).

use std::collections::{HashMap, HashSet};

use cuecue_format::{Node, NodeId, Tree};

use crate::astutil::{Refs, label_name};

/// Go's `guardThroughAliases`: the first comprehension inside `s` with a clause that reads
/// `s`, or a field of it, through one of `aliases`, directly or through a let.
pub(super) fn guard_through_aliases(
    t: &Tree<'_>,
    refs: &Refs,
    s: NodeId,
    aliases: &[NodeId],
) -> Option<NodeId> {
    if aliases.is_empty() {
        return None;
    }
    let mut lets = HashSet::new();
    loop {
        let mut found = Vec::new();
        t.walk(
            s,
            &mut |t, n| {
                if let Node::Let { expr, .. } = t.node(n)
                    && !lets.contains(&n)
                    && reads_into(t, refs, *expr, s, aliases, &lets)
                {
                    found.push(n);
                }
                true
            },
            &mut |_, _| {},
        );
        // Go adds each let as it is found; one found later in the same walk is found again
        // by the next walk, so collecting them per walk reaches the same set.
        if found.is_empty() {
            break;
        }
        lets.extend(found);
    }
    let mut comps = Vec::new();
    t.walk(
        s,
        &mut |t, n| {
            if let Node::Comprehension { clauses, .. } = t.node(n)
                && clauses
                    .iter()
                    .any(|&cl| reads_into(t, refs, cl, s, aliases, &lets))
            {
                comps.push(n);
            }
            true
        },
        &mut |_, _| {},
    );
    comps.first().copied()
}

/// Go's `readsInto`: whether `n` holds a reference to one of `lets`, or a selector path
/// through one of `aliases` that reaches `s`.
fn reads_into(
    t: &Tree<'_>,
    refs: &Refs,
    n: NodeId,
    s: NodeId,
    aliases: &[NodeId],
    lets: &HashSet<NodeId>,
) -> bool {
    let mut found = false;
    t.walk(
        n,
        &mut |t, n| {
            if found {
                return false;
            }
            let mut labels: Vec<String> = Vec::new();
            let mut x = n;
            while let Node::Selector { x: inner, sel } = t.node(x) {
                let Ok((name, _)) = label_name(t, *sel) else {
                    return true;
                };
                labels.insert(0, name);
                x = *inner;
            }
            if !matches!(t.node(x), Node::Ident { .. }) {
                return true;
            }
            let Some(node) = refs.node(x) else {
                return true;
            };
            if lets.contains(&node) {
                found = true;
                return false;
            }
            for &a in aliases {
                if node == a
                    && let Node::Alias { expr, .. } = t.node(a)
                    && reaches(t, *expr, &labels, s)
                {
                    found = true;
                    return false;
                }
            }
            // The path is settled; its parts need no second look.
            false
        },
        &mut |_, _| {},
    );
    found
}

/// Go's `reaches`: whether following `labels` from `expr`, as a selector does, passes
/// through `s`.
fn reaches(t: &Tree<'_>, expr: NodeId, labels: &[String], s: NodeId) -> bool {
    if expr == s {
        return true;
    }
    match t.node(expr) {
        Node::Paren { x, .. } | Node::Unary { x, .. } => reaches(t, *x, labels, s),
        Node::Binary { x, y, .. } => reaches(t, *x, labels, s) || reaches(t, *y, labels, s),
        Node::Alias { expr, .. } => reaches(t, *expr, labels, s),
        Node::Call { fun, args, .. } => {
            matches!(
                crate::astutil::ident_name(t, *fun),
                Some("close" | "__closeAll" | "__reclose")
            ) && args.len() == 1
                && reaches(t, args[0], labels, s)
        }
        Node::Struct { elts, .. } => elts.iter().any(|&d| match t.node(d) {
            Node::Embed { expr } => reaches(t, *expr, labels, s),
            Node::Comprehension { value, .. } => reaches(t, *value, labels, s),
            Node::Field(f) => {
                !labels.is_empty()
                    && f.label
                        .and_then(|l| label_name(t, l).ok())
                        .is_some_and(|(name, _)| name == labels[0])
                    && f.value.is_some_and(|v| reaches(t, v, &labels[1..], s))
            }
            _ => false,
        }),
        _ => false,
    }
}

/// A field declaration landing in a struct, with the widening group it arrives through.
#[derive(Clone, Copy)]
struct GroupField {
    field: NodeId,
    group: usize,
}

const OUTER_GROUP: usize = 0;

struct Closed<'t, 'a> {
    t: &'t Tree<'a>,
    inlined: HashSet<NodeId>,
    comp_root: HashSet<NodeId>,
    nested: HashSet<NodeId>,
    result: HashSet<NodeId>,
    group: usize,
}

impl Closed<'_, '_> {
    fn mark_inlined(&mut self, decls: &[NodeId]) {
        for &d in decls {
            let v = match self.t.node(d) {
                Node::Embed { expr } => *expr,
                Node::Comprehension { value, .. } => *value,
                _ => continue,
            };
            if matches!(self.t.node(v), Node::Struct { .. }) {
                self.inlined.insert(v);
            }
        }
    }

    fn struct_elts(&self, n: NodeId) -> Option<Vec<NodeId>> {
        match self.t.node(n) {
            Node::Struct { elts, .. } => Some(elts.clone()),
            _ => None,
        }
    }

    /// Go's `collect`: flattens the declarations landing in one struct into its fields, and
    /// reports whether one of them may declare a field that cannot be named.
    fn collect(&mut self, decls: &[NodeId], g: usize, fields: &mut Vec<GroupField>) -> bool {
        let mut ambiguous = false;
        for &d in decls {
            match self.t.node(d) {
                Node::Field(f) => {
                    if f.label.is_none_or(|l| label_name(self.t, l).is_err()) {
                        ambiguous = true;
                        continue;
                    }
                    fields.push(GroupField { field: d, group: g });
                }
                Node::Embed { expr } => match self.struct_elts(*expr) {
                    Some(e) => ambiguous = self.collect(&e, g, fields) || ambiguous,
                    None => ambiguous = true,
                },
                Node::Comprehension { value, .. } => match self.struct_elts(*value) {
                    Some(e) => {
                        self.group += 1;
                        let g = self.group;
                        ambiguous = self.collect(&e, g, fields) || ambiguous;
                    }
                    None => ambiguous = true,
                },
                Node::Ellipsis { .. }
                | Node::Alias { .. }
                | Node::Let { .. }
                | Node::Attribute { .. }
                | Node::CommentGroup { .. }
                | Node::Package { .. }
                | Node::ImportDecl { .. } => {}
                _ => ambiguous = true,
            }
        }
        ambiguous
    }

    /// Go's `decide`.
    fn decide(&mut self, fields: &[GroupField], ambiguous: bool) {
        let mut by_name: HashMap<String, Vec<GroupField>> = HashMap::new();
        let mut names = Vec::new();
        for gf in fields {
            let label = match self.t.node(gf.field) {
                Node::Field(f) => f.label,
                _ => None,
            };
            let name = label
                .and_then(|l| label_name(self.t, l).ok())
                .map_or_else(String::new, |(n, _)| n);
            if !by_name.contains_key(&name) {
                names.push(name.clone());
            }
            by_name.entry(name).or_default().push(*gf);
        }
        for name in names {
            let decls = by_name[&name].clone();
            let mut via_comp = false;
            for gf in &decls {
                if gf.group == OUTER_GROUP {
                    continue;
                }
                via_comp = true;
                if ambiguous {
                    continue;
                }
                let widened = decls.iter().any(|other| {
                    other.group != gf.group
                        && declares_fields(self.t, field_value(self.t, other.field))
                });
                if !widened {
                    self.result.insert(gf.field);
                }
            }
            if !via_comp {
                continue;
            }
            let mut sub = Vec::new();
            let mut sub_ambiguous = ambiguous;
            for gf in &decls {
                let v = field_value(self.t, gf.field);
                let Some(e) = v.and_then(|v| self.struct_elts(v)) else {
                    sub_ambiguous = true;
                    continue;
                };
                if let Some(v) = v {
                    self.nested.insert(v);
                }
                sub_ambiguous = self.collect(&e, gf.group, &mut sub) || sub_ambiguous;
            }
            if !sub.is_empty() {
                self.decide(&sub, sub_ambiguous);
            }
        }
    }

    fn visit(&mut self, n: NodeId) {
        match self.t.node(n) {
            Node::File { decls } => {
                let decls = decls.clone();
                self.mark_inlined(&decls);
                let mut top = Vec::new();
                self.collect(&decls, OUTER_GROUP, &mut top);
                self.decide(&top, true);
            }
            Node::Comprehension { value, .. } => {
                if matches!(self.t.node(*value), Node::Struct { .. })
                    && !self.inlined.contains(value)
                {
                    self.comp_root.insert(*value);
                }
            }
            Node::Struct { elts, .. } => {
                let elts = elts.clone();
                self.mark_inlined(&elts);
                if self.inlined.contains(&n) || self.nested.contains(&n) {
                    return;
                }
                let mut g = OUTER_GROUP;
                if self.comp_root.contains(&n) {
                    self.group += 1;
                    g = self.group;
                }
                let mut fields = Vec::new();
                let before = self.group;
                let ambiguous = self.collect(&elts, g, &mut fields);
                if g != OUTER_GROUP || self.group != before {
                    self.decide(&fields, ambiguous);
                }
            }
            _ => {}
        }
    }
}

fn field_value(t: &Tree<'_>, f: NodeId) -> Option<NodeId> {
    match t.node(f) {
        Node::Field(fd) => fd.value,
        _ => None,
    }
}

/// Go's `declaresFields`: whether `expr`, as another conjunct of a closed field, may declare
/// a field of its own. Only a struct literal with no declarations at all cannot.
fn declares_fields(t: &Tree<'_>, expr: Option<NodeId>) -> bool {
    let Some(Node::Struct { elts, .. }) = expr.map(|e| t.node(e)) else {
        return true;
    };
    elts.iter()
        .any(|&d| !matches!(t.node(d), Node::Attribute { .. }))
}

/// Go's `oldClosedCompFields`: the fields reached through a comprehension body that the
/// pre-v0.18.0 semantics closed.
pub(super) fn old_closed_comp_fields(t: &Tree<'_>, file: NodeId) -> HashSet<NodeId> {
    let mut c = Closed {
        t,
        inlined: HashSet::new(),
        comp_root: HashSet::new(),
        nested: HashSet::new(),
        result: HashSet::new(),
        group: OUTER_GROUP,
    };
    // Preorder, so a struct is classified by its parent before it is reached.
    let mut order = Vec::new();
    t.walk(
        file,
        &mut |_, n| {
            order.push(n);
            true
        },
        &mut |_, _| {},
    );
    for n in order {
        c.visit(n);
    }
    c.result
}
