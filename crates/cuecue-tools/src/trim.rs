//! Go's `tools/trim` (`trimv3.go`): removes the declarations of a package that evaluation shows
//! to be implied by others.
//!
//! The analysis reads conjuncts from the evaluator ([`cuecue::Context::leaf_conjuncts`] and
//! friends) and keeps its per-node state (Go's `nodeMeta`) by syntax node. Conjunct sources
//! ([`Src`]: file, start offset, node kind) are matched to the nodes of the files' trees by the
//! same key, taking the outermost node where nested nodes share it.

use std::collections::{HashMap, HashSet};

use cuecue::{Conjunct, Context, Src, SrcKind, Value};
use cuecue_format::{Constraint, Node, NodeId, Tree};

use crate::astinternal::start_pos;
use crate::astutil;
use crate::{Error, SourceFile};

/// A file of the instance being trimmed.
#[derive(Debug)]
pub struct TrimFile<'f, 'a> {
    /// The loader's path ([`Src::file`]).
    pub path: &'f str,
    pub file: &'f mut SourceFile<'a>,
    /// Whether to rewrite it (Go: the file lies in the instance's directory).
    pub trim: bool,
}

/// A file's nodes by (offset, kind).
type FileSrcs = HashMap<(u32, SrcKind), NodeId>;

/// Go's `nodeMeta`.
#[derive(Debug, Default)]
struct Meta {
    /// The file and node, `None` for nodes of files outside the instance.
    node: Option<(usize, NodeId)>,
    /// Go's `src.Pos()` for ordering: (file path, offset).
    pos: (String, u32),
    parent: Option<usize>,
    /// Syntax children that keepAllChildren must also mark.
    children: Vec<usize>,
    required: bool,
    ignore: bool,
    has_embedding: bool,
    required_by: Vec<usize>,
    seen: usize,
    reads: Vec<Value>,
}

struct Pending {
    v: Value,
    winners: Vec<usize>,
    conjuncts: Vec<(Conjunct, usize, bool)>,
}

struct Trimmer<'c> {
    ctx: &'c mut Context,
    metas: Vec<Meta>,
    by_node: HashMap<(usize, NodeId), usize>,
    /// Per file path: (offset, kind) to the outermost node.
    srcs: HashMap<String, (usize, FileSrcs)>,
    by_src: HashMap<Src, usize>,
    pending: Vec<Pending>,
    undecided: Vec<Vec<usize>>,
}

/// Go's `trim.Files`: trims `files`, the files of the instance whose value is `root`.
///
/// # Errors
/// The errors of sanitizing the trimmed files.
pub fn files(
    ctx: &mut Context,
    root: Value,
    files: &mut [TrimFile<'_, '_>],
) -> Result<(), Vec<Error>> {
    files_with_imports(ctx, root, files, std::iter::empty())
}

/// Trim the instance files. Imported files supply the syntax of referenced
/// declarations for Go's `keepAllChildren` but are never rewritten.
///
/// # Errors
/// Returns parse errors in dependencies and errors sanitizing the trimmed files.
pub fn files_with_imports<'a>(
    ctx: &mut Context,
    root: Value,
    files: &mut [TrimFile<'_, '_>],
    imports: impl Iterator<Item = &'a cuecue::Instance>,
) -> Result<(), Vec<Error>> {
    let mut t = Trimmer::new(ctx);
    for (i, f) in files.iter().enumerate() {
        t.index(i, f);
    }
    // Only the instance files participate in findStaticDependencies.
    // Walk each dependency once even when several packages import it.
    let mut pending: Vec<_> = imports.collect();
    let mut visited = HashSet::new();
    let mut indexed = HashSet::new();
    while let Some(inst) = pending.pop() {
        if !visited.insert(std::ptr::from_ref(inst)) {
            continue;
        }
        pending.extend(inst.imports.iter().map(|(_, dep)| dep.as_ref()));
        for file in &inst.files {
            if t.srcs.contains_key(&file.path) || !indexed.insert(&file.path) {
                continue;
            }
            let source =
                SourceFile::parse(&file.src, file.language_version.as_deref()).map_err(|ds| {
                    ds.into_iter()
                        .map(|d| Error::new(format!("{}: {}", file.path, d.message)))
                        .collect::<Vec<_>>()
                })?;
            t.index_import(&file.path, &source);
        }
    }
    t.find_static_dependencies(files);
    t.find_patterns(root);
    t.find_disjunctions(root);
    t.find_redundancies(root, false);
    t.solve_pending();
    t.solve_undecideds();
    t.trim(files)
}

fn src_key(t: &Tree<'_>, id: NodeId) -> Option<(u32, SrcKind)> {
    let kind = match t.node(id) {
        Node::Field(_) => SrcKind::Field,
        Node::Ident { .. } => SrcKind::Ident,
        Node::BasicLit { .. } => SrcKind::Literal,
        Node::Interpolation { .. } => SrcKind::Interpolation,
        Node::Struct { .. } => SrcKind::StructLit,
        Node::List { .. } => SrcKind::ListLit,
        Node::Selector { .. } => SrcKind::Selector,
        Node::Index { .. } => SrcKind::Index,
        Node::Slice { .. } => SrcKind::Slice,
        Node::Call { .. } => SrcKind::Call,
        Node::Unary { .. } => SrcKind::Unary,
        Node::Binary { .. } => SrcKind::Binary,
        Node::Bottom { .. } => SrcKind::Other,
        // A comprehension is known by its body.
        Node::Comprehension { value, .. } => {
            return start_pos(t, *value)
                .offset()
                .map(|o| (o, SrcKind::Comprehension));
        }
        _ => return None,
    };
    start_pos(t, id).offset().map(|o| (o, kind))
}

impl<'c> Trimmer<'c> {
    fn new(ctx: &'c mut Context) -> Self {
        Self {
            ctx,
            metas: Vec::new(),
            by_node: HashMap::new(),
            srcs: HashMap::new(),
            by_src: HashMap::new(),
            pending: Vec::new(),
            undecided: Vec::new(),
        }
    }

    /// Records the nodes of file `i` by source key, outermost first.
    fn index(&mut self, i: usize, f: &TrimFile<'_, '_>) {
        let mut m = HashMap::new();
        let mut stack = vec![f.file.root];
        let t = &f.file.tree;
        let mut kids = Vec::new();
        while let Some(id) = stack.pop() {
            if let Some(k) = src_key(t, id) {
                m.entry(k).or_insert(id);
            }
            kids.clear();
            t.children(id, &mut kids);
            stack.extend(kids.iter().rev());
        }
        self.srcs.insert(f.path.to_owned(), (i, m));
    }

    /// Imported declarations need the syntax descendants of each source.
    /// No dependency edges or rewrite targets are created for them.
    fn index_import(&mut self, path: &str, file: &SourceFile<'_>) {
        let mut stack = vec![(file.root, None::<usize>)];
        let mut children = Vec::new();
        while let Some((id, mut parent)) = stack.pop() {
            if let Some((offset, kind)) = src_key(&file.tree, id) {
                let src = Src {
                    file: path.to_owned(),
                    offset,
                    kind,
                };
                // In a.b[0].c both selectors have the same source key.
                // Keep distinct nodes and resolve the key to the outer selector.
                let index = self.metas.len();
                self.metas.push(Meta {
                    pos: (src.file.clone(), offset),
                    ..Meta::default()
                });
                self.by_src.entry(src).or_insert(index);
                if let Some(p) = parent {
                    self.metas[p].children.push(index);
                }
                parent = Some(index);
            }
            children.clear();
            file.tree.children(id, &mut children);
            stack.extend(children.iter().rev().map(|&child| (child, parent)));
        }
    }

    /// Go's `getNodeMeta` for a node of a file.
    fn meta(&mut self, files: &[TrimFile<'_, '_>], file: usize, id: NodeId) -> usize {
        if let Some(&m) = self.by_node.get(&(file, id)) {
            return m;
        }
        let off = start_pos(&files[file].file.tree, id).offset().unwrap_or(0);
        self.metas.push(Meta {
            node: Some((file, id)),
            pos: (files[file].path.to_owned(), off),
            ..Meta::default()
        });
        let m = self.metas.len() - 1;
        self.by_node.insert((file, id), m);
        m
    }

    /// Go's `getNodeMeta` for a conjunct's source.
    fn meta_src(&mut self, src: &Src) -> usize {
        if let Some(&m) = self.by_src.get(src) {
            return m;
        }
        let node = self
            .srcs
            .get(&src.file)
            .and_then(|(i, m)| Some((*i, *m.get(&(src.offset, src.kind))?)));
        let m = if let Some(n) = node
            && let Some(&m) = self.by_node.get(&n)
        {
            m
        } else {
            self.metas.push(Meta {
                node,
                pos: (src.file.clone(), src.offset),
                ..Meta::default()
            });
            let m = self.metas.len() - 1;
            if let Some(n) = node {
                self.by_node.insert(n, m);
            }
            m
        };
        self.by_src.insert(src.clone(), m);
        m
    }

    fn add_required_by(&mut self, nm: usize, e: usize) {
        if !self.metas[nm].required_by.contains(&e) {
            self.metas[nm].required_by.push(e);
        }
    }

    /// Go's `isRequiredBy`.
    fn is_required_by(&self, a: usize, b: usize) -> bool {
        if a == b {
            return true;
        }
        let mut seen = vec![a];
        let mut stack = vec![a];
        while let Some(x) = stack.pop() {
            for &e in self.metas[x].required_by.iter().rev() {
                if e == b {
                    return true;
                }
                if !seen.contains(&e) {
                    seen.push(e);
                    stack.push(e);
                }
            }
        }
        false
    }

    /// Go's `isRequired`, which records what it finds required.
    fn is_required(&mut self, nm: usize) -> bool {
        if self.metas[nm].required {
            return true;
        }
        if self.metas[nm].required_by.is_empty() {
            return false;
        }
        let mut seen = vec![nm];
        self.is_required_rec(nm, &mut seen)
    }

    fn is_required_rec(&mut self, nm: usize, seen: &mut Vec<usize>) -> bool {
        if self.metas[nm].required {
            return true;
        }
        for i in 0..self.metas[nm].required_by.len() {
            let e = self.metas[nm].required_by[i];
            if seen.contains(&e) {
                continue;
            }
            seen.push(e);
            if self.is_required_rec(e, seen) {
                self.metas[nm].required = true;
                return true;
            }
        }
        false
    }

    fn is_embedded(&self, mut nm: Option<usize>) -> bool {
        while let Some(m) = nm {
            if self.metas[m].has_embedding {
                return true;
            }
            nm = self.metas[m].parent;
        }
        false
    }

    /// Go's `comprehensionDependsOn`.
    fn comprehension_depends_on(&self, mut nm: Option<usize>, v: Value) -> bool {
        while let Some(m) = nm {
            let reads = &self.metas[m].reads;
            if !reads.is_empty() {
                let mut u = Some(v);
                while let Some(x) = u {
                    if reads.contains(&x) {
                        return true;
                    }
                    u = self.ctx.parent(x);
                }
            }
            nm = self.metas[m].parent;
        }
        false
    }

    /// Go's `isAncestorOf`.
    fn is_ancestor_of(&self, a: Option<usize>, b: usize) -> bool {
        let Some(a) = a else { return false };
        let mut b = Some(b);
        while let Some(x) = b {
            if x == a {
                return true;
            }
            b = self.metas[x].parent;
        }
        false
    }

    /// Go's `findStaticDependencies`.
    fn find_static_dependencies(&mut self, files: &[TrimFile<'_, '_>]) {
        for i in 0..files.len() {
            let mut ancestors = Vec::new();
            let mut calls = 0;
            self.walk_static(files, i, files[i].file.root, &mut ancestors, &mut calls);
        }
    }

    fn walk_static(
        &mut self,
        files: &[TrimFile<'_, '_>],
        file: usize,
        id: NodeId,
        ancestors: &mut Vec<usize>,
        calls: &mut usize,
    ) {
        let t = &files[file].file.tree;
        let nm = self.meta(files, file, id);
        if let Node::Field(f) = t.node(id)
            && matches!(f.constraint, Constraint::Optional | Constraint::Required)
        {
            self.metas[nm].ignore = true;
            self.metas[nm].required = true;
        }
        if let Some(&parent) = ancestors.last() {
            self.add_required_by(parent, nm);
            self.metas[nm].parent = Some(parent);
            self.metas[parent].children.push(nm);
        }
        ancestors.push(nm);
        let call = matches!(t.node(id), Node::Call { .. });
        if call {
            *calls += 1;
        }
        if *calls > 0 {
            // As soon as we're in the arguments of a call, no simplification.
            self.metas[nm].required = true;
        }
        if matches!(t.node(id), Node::Embed { .. })
            && let Some(p) = self.metas[nm].parent
        {
            self.metas[p].has_embedding = true;
        }
        let mut kids = Vec::new();
        t.children(id, &mut kids);
        for k in kids {
            self.walk_static(files, file, k, ancestors, calls);
        }
        if call {
            *calls -= 1;
        }
        ancestors.pop();
    }

    fn ignore(&mut self, src: &Src) {
        let nm = self.meta_src(src);
        self.metas[nm].ignore = true;
        self.metas[nm].required = true;
    }

    /// Go's `findPatterns`.
    fn find_patterns(&mut self, root: Value) {
        let mut work = std::collections::VecDeque::from([root]);
        while let Some(v) = work.pop_front() {
            for p in self.ctx.pattern_constraints(v) {
                for c in self.ctx.leaf_conjuncts(p) {
                    if let Some(src) = &c.field {
                        self.ignore(src);
                    }
                }
            }
            work.extend(self.ctx.arcs(v));
            work.extend(self.ctx.base_vertex(v));
        }
    }

    /// Go's `findDisjunctions`.
    fn find_disjunctions(&mut self, root: Value) {
        let mut branches = Vec::new();
        let mut seen: Vec<Value> = Vec::new();
        let mut work = std::collections::VecDeque::from([root]);
        while let Some(v) = work.pop_front() {
            if seen.contains(&v) {
                continue;
            }
            seen.push(v);
            branches.extend(self.ctx.disjunction_branches(v));
            work.extend(self.ctx.arcs(v));
            work.extend(self.ctx.base_vertex(v));
        }
        seen.clear();
        let mut work = std::collections::VecDeque::from(branches);
        while let Some(v) = work.pop_front() {
            if seen.contains(&v) {
                continue;
            }
            seen.push(v);
            for c in self.ctx.leaf_conjuncts(v) {
                if let Some(src) = &c.field {
                    self.ignore(src);
                }
                for (_, to) in self.ctx.resolved_references(&c.conjunct) {
                    work.extend(self.ctx.arcs(to));
                }
            }
            work.extend(self.ctx.arcs(v));
        }
    }

    /// Go's `keepAllChildren`.
    fn keep_all_children(&mut self, nm: usize) {
        let mut stack = vec![nm];
        while let Some(m) = stack.pop() {
            self.metas[m].required = true;
            stack.extend_from_slice(&self.metas[m].children);
        }
    }

    /// Go's `findRedundancies`.
    fn find_redundancies(&mut self, v: Value, mut keep_all: bool) {
        let v = self.ctx.deref_disjunct(v);
        let is_disjunct = self.ctx.is_disjunction(v);
        let structs = self.ctx.struct_sources(v);
        for src in &structs {
            let nm = self.meta_src(src);
            self.metas[nm].seen += 1;
            keep_all = keep_all || self.is_embedded(Some(nm));
            if !is_disjunct {
                continue;
            }
            let Some(v1) = self.ctx.struct_conjunct_vertex(v, src) else {
                continue;
            };
            self.find_redundancies(v1, keep_all);
        }
        if keep_all {
            for src in &structs {
                let nm = self.meta_src(src);
                self.keep_all_children(nm);
            }
        }
        for p in self.ctx.pattern_constraints(v) {
            self.find_redundancies(p, keep_all);
        }

        let arcs = self.ctx.arcs(v);
        let mut node_metas = Vec::new();
        let mut winners = Vec::new();
        let mut default_winners = Vec::new();
        let mut conjuncts = Vec::new();
        for info in self.ctx.leaf_conjuncts(v) {
            let Some(src) = &info.field else { continue };
            let nm = self.meta_src(src);
            self.metas[nm].seen += 1;
            // Redundant structs are replaced with `_`: keep an empty one's emptiness.
            if let Some(e) = &info.expr
                && arcs.is_empty()
                && matches!(e.kind, SrcKind::StructLit | SrcKind::ListLit)
            {
                let enm = self.meta_src(e);
                self.add_required_by(enm, nm);
            }
            let c = info.conjunct;
            if !self.metas[nm].ignore {
                node_metas.push(nm);
                conjuncts.push((c.clone(), nm, false));
                // A conjunct from a comprehension reading this vertex cannot win.
                if !self.comprehension_depends_on(Some(nm), v) {
                    if self.ctx.equally_specific(v, std::slice::from_ref(&c)) {
                        winners.push(nm);
                    }
                    if info.default_branches > 0 {
                        let ds = self.ctx.default_branches(&c);
                        let matching = ds
                            .iter()
                            .filter(|d| self.ctx.equally_specific(v, std::slice::from_ref(d)))
                            .count();
                        if !ds.is_empty() && ds.len() == matching {
                            default_winners.push(nm);
                        }
                    }
                }
            }
            for (src, reads) in self.ctx.comprehensions(&c) {
                self.link_comprehension(&src, reads);
            }
            self.link_resolvers(&c, Some(nm));
        }

        if keep_all {
            for d in node_metas {
                self.metas[d].required = true;
            }
        } else {
            if !default_winners.is_empty() {
                // Every default of a disjunction is as specific as the vertex: the other
                // winners need not be kept.
                winners = default_winners;
            }
            if winners.is_empty() {
                for d in node_metas {
                    self.metas[d].required = true;
                }
            } else {
                for c in &mut conjuncts {
                    c.2 = winners.contains(&c.1);
                }
                self.pending.push(Pending {
                    v,
                    winners,
                    conjuncts,
                });
            }
        }

        for a in arcs {
            self.find_redundancies(a, keep_all);
        }
        if let Some(b) = self.ctx.base_vertex(v) {
            self.find_redundancies(b, keep_all);
        }
    }

    /// Go's `linkResolvers`: if a conjunct a reference resolves to survives, the reference
    /// survives; and a field found by resolution within the scope of `orig` is required by it.
    fn link_resolvers(&mut self, c: &Conjunct, orig: Option<usize>) {
        for (resolver, to) in self.ctx.resolved_references(c) {
            self.link_target(&resolver, to, orig);
        }
    }

    fn link_target(&mut self, resolver: &Src, to: Value, orig: Option<usize>) {
        for tc in self.ctx.leaf_conjuncts(to) {
            let Some(src) = &tc.field else { continue };
            let to_nm = self.meta_src(src);
            let r_nm = self.meta_src(resolver);
            self.add_required_by(r_nm, to_nm);
            if let Some(o) = orig
                && self.is_ancestor_of(self.metas[to_nm].parent, o)
            {
                self.add_required_by(to_nm, o);
            }
        }
    }

    /// Go's `linkStructComprehension`: links the references in the comprehension's clauses
    /// with the comprehension as origin, recording what it reads.
    fn link_comprehension(&mut self, src: &Src, reads: Vec<(Src, Value)>) {
        let nm = self.meta_src(src);
        for (resolver, to) in reads {
            if !self.metas[nm].reads.contains(&to) {
                self.metas[nm].reads.push(to);
            }
            self.link_target(&resolver, to, Some(nm));
        }
    }

    fn has_required(&mut self, nms: &[usize]) -> bool {
        nms.iter().any(|&d| self.is_required(d))
    }

    /// Go's `solvePending`.
    fn solve_pending(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        for p in pending {
            if self.has_required(&p.winners) {
                continue;
            }
            let mut required = Vec::new();
            for (c, nm, winner) in &p.conjuncts {
                if !winner
                    && self.is_required(*nm)
                    && !self.comprehension_depends_on(Some(*nm), p.v)
                {
                    required.push(c.clone());
                }
            }
            if !required.is_empty() && self.ctx.equally_specific(p.v, &required) {
                continue;
            }
            if p.winners.len() == 1 {
                self.metas[p.winners[0]].required = true;
            } else {
                self.undecided.push(p.winners);
            }
        }
    }

    fn pos_cmp(&self, a: usize, b: usize) -> std::cmp::Ordering {
        let (fa, oa) = &self.metas[a].pos;
        let (fb, ob) = &self.metas[b].pos;
        // Go's `Pos.Compare`: absolute paths first, then by name and offset.
        (fa == "-", fa, oa).cmp(&(fb == "-", fb, ob))
    }

    /// Go's `nodeMetas.sort`.
    fn sort_set(&self, nms: &mut [usize]) {
        let less = |&a: &usize, &b: &usize| {
            if self.is_required_by(a, b) {
                return true;
            }
            if self.is_required_by(b, a) {
                return false;
            }
            let (sa, sb) = (self.metas[a].seen, self.metas[b].seen);
            if sa != sb {
                return sa > sb;
            }
            self.pos_cmp(a, b).is_lt()
        };
        cuecue_eval::go_sort(nms, less);
    }

    fn seen_sum(&self, nms: &[usize]) -> usize {
        nms.iter().map(|&d| self.metas[d].seen).sum()
    }

    /// Go's `solveUndecideds`.
    fn solve_undecideds(&mut self) {
        let mut undecided = std::mem::take(&mut self.undecided);
        if undecided.is_empty() {
            return;
        }
        for ds in &mut undecided {
            self.sort_set(ds);
            if self.has_required(ds) {
                ds.clear();
            }
        }
        cuecue_eval::go_sort(&mut undecided, |a: &Vec<usize>, b: &Vec<usize>| {
            let (sa, sb) = (self.seen_sum(a), self.seen_sum(b));
            if sa != sb {
                return sa > sb;
            }
            if a.len() != b.len() {
                return a.len() > b.len();
            }
            for (&x, &y) in a.iter().zip(b) {
                let c = self.pos_cmp(x, y);
                if c.is_ne() {
                    return c.is_lt();
                }
            }
            false
        });
        for nms in undecided {
            if nms.is_empty() {
                break;
            }
            if self.has_required(&nms) {
                continue;
            }
            self.metas[nms[0]].required = true;
        }
    }

    /// Go's `trim`: deletes or simplifies the nodes not found to be required.
    fn trim(&mut self, files: &mut [TrimFile<'_, '_>]) -> Result<(), Vec<Error>> {
        for (i, f) in files.iter_mut().enumerate() {
            if !f.trim {
                continue;
            }
            let sf = &mut *f.file;
            let mut before = |c: &mut astutil::Cursor<'_, '_>| {
                let n = c.node();
                let Some(&d) = self.by_node.get(&(i, n)) else {
                    return true;
                };
                if self.is_required(d) || self.metas[d].seen == 0 {
                    return true;
                }
                // The cursor only deletes from files and structs; elsewhere the node is
                // replaced with top.
                let parent = self.metas[d].parent.and_then(|p| self.metas[p].node);
                match parent.map(|(_, p)| c.tree.node(p)) {
                    Some(Node::File { .. } | Node::Struct { .. }) => c.delete(),
                    Some(Node::Comprehension { value, .. }) if value == &n => {
                        let s = astutil::new_struct(c.tree, Vec::new());
                        c.replace(s);
                    }
                    _ => {
                        let top = astutil::new_ident(c.tree, "_");
                        c.replace(top);
                    }
                }
                true
            };
            sf.root = astutil::apply(&mut sf.tree, &mut sf.refs, sf.root, Some(&mut before), None);
            astutil::sanitize_files(&mut [sf])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_selectors_with_the_same_start_have_distinct_children() {
        let file = SourceFile::parse("x: a.b[0].c", None).expect("valid selector");
        let mut ctx = Context::new();
        let mut t = Trimmer::new(&mut ctx);
        t.index_import("dep.cue", &file);
        let outer = t.by_src[&Src {
            file: "dep.cue".into(),
            offset: 3,
            kind: SrcKind::Selector,
        }];
        let index = t.metas[outer].children[0];
        let inner = t.metas[index].children[0];
        assert_ne!(outer, inner);
        t.keep_all_children(outer);
        assert!(t.metas[inner].required);
    }
}
