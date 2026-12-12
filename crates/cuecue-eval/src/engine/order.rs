//! Field order of a struct, as Go's `internal/core/toposort` computes it.
//!
//! Every struct literal unified into the vertex ([`StructRec`]) contributes edges between its
//! consecutive fields. Literals are visited in source order (by the position of the reference
//! that brought them in, if any); literals unified explicitly (`a & b`) at the same level share
//! a starting point. The resulting graph is sorted topologically, strongly connected components
//! together, ties broken by name (indices first).

use std::cmp::Ordering;
use std::collections::VecDeque;

use crate::engine::Engine;
use crate::hash::{FxMap, FxSet};
use crate::ir::{Decl, ExprId, Ir, Pos};
use crate::label::Label;
use crate::store::{ConjExpr, StructRec, VertexId};

struct Meta {
    rec: StructRec,
    pos: Pos,
    explicit: bool,
    has_dyn: bool,
}

#[derive(Default)]
struct Graph {
    /// Go's `GraphBuilder.allowEdges`: off under `sortfields`, leaving only the name order.
    allow_edges: bool,
    labels: Vec<Label>,
    index: FxMap<Label, usize>,
    /// Struct literal that placed the node, if any.
    owner: Vec<Option<usize>>,
    edges: Vec<Vec<usize>>,
    edge_set: FxSet<(usize, usize)>,
    /// Edges requested, also those that exist (Go's `Stats::order_edges`).
    requested: i64,
}

impl Graph {
    fn node(&mut self, l: Label) -> usize {
        if let Some(&i) = self.index.get(&l) {
            return i;
        }
        let i = self.labels.len();
        self.labels.push(l);
        self.owner.push(None);
        self.edges.push(Vec::new());
        self.index.insert(l, i);
        i
    }

    fn edge(&mut self, from: Label, to: Label) {
        self.requested += 1;
        let (a, b) = (self.node(from), self.node(to));
        if self.allow_edges && self.edge_set.insert((a, b)) {
            self.edges[a].push(b);
        }
    }
}

impl Engine {
    /// The arcs of `v` in export order.
    pub(crate) fn field_order(&mut self, v: VertexId) -> Vec<VertexId> {
        let arcs = self.store.v(v).arcs.clone();
        let recs = self
            .store
            .v(v)
            .extra
            .as_ref()
            .map_or_else(Vec::new, |e| e.structs.clone());
        // A single literal orders at most one field: Go requests no edges for it.
        if recs.is_empty() || (arcs.len() <= 1 && recs.len() <= 1) {
            return arcs;
        }
        let labels = self.sorted_labels(v, &arcs, recs);
        let mut by_label: FxMap<Label, VertexId> =
            arcs.iter().map(|&a| (self.store.v(a).label, a)).collect();
        let mut out: Vec<VertexId> = labels
            .into_iter()
            .filter_map(|l| by_label.remove(&l))
            .collect();
        // Arcs the sort does not know keep their place at the end.
        out.extend(
            arcs.into_iter()
                .filter(|a| by_label.contains_key(&self.store.v(*a).label)),
        );
        out
    }

    fn sorted_labels(
        &mut self,
        v: VertexId,
        arcs: &[VertexId],
        recs: Vec<StructRec>,
    ) -> Vec<Label> {
        // Literals, embeddings and the references literals came through (by their
        // expression) to the literals holding them; Go's `nodeToStructMetas`.
        let mut nodes: FxMap<ExprId, Vec<usize>> = FxMap::default();
        // Field, pattern and let declarations (by their value) to the literals holding them:
        // Go keys these by the declaration, apart from a literal that is the value.
        let mut fields: FxMap<ExprId, Vec<usize>> = FxMap::default();
        let mut dyn_values: FxSet<ExprId> = FxSet::default();
        let mut metas: Vec<Meta> = Vec::with_capacity(recs.len());
        for (i, rec) in recs.into_iter().enumerate() {
            nodes.entry(rec.lit).or_default().push(i);
            for d in &self.prog.strukt(rec.sid).decls {
                match d {
                    Decl::Field { value, .. } | Decl::Pattern { value, .. } => {
                        fields.entry(*value).or_default().push(i);
                    }
                    Decl::Dynamic { value, .. } => {
                        dyn_values.insert(*value);
                        fields.entry(*value).or_default().push(i);
                    }
                    Decl::Embed(x) => nodes.entry(*x).or_default().push(i),
                    Decl::Comprehension(_) | Decl::Ellipsis => {}
                }
            }
            for &(_, id) in self.prog.struct_lets(rec.sid) {
                fields.entry(self.prog.let_expr(id)).or_default().push(i);
            }
            metas.push(Meta {
                pos: self.prog.pos(rec.lit),
                rec,
                explicit: false,
                has_dyn: false,
            });
        }

        // Positions: a literal sits at its last field, or at the reference it came through.
        // Go walks the arcs, its let arcs among them where `scheduleStruct` inserted them.
        let let_arcs = self
            .store
            .v(v)
            .extra
            .as_ref()
            .map_or_else(Vec::new, |e| e.let_arcs.clone());
        // One arc per let, holding the conjuncts of every literal writing it.
        let first = |id| let_arcs.iter().position(|l: &(_, u32, _)| l.0 == id);
        let mut let_arcs_sorted = let_arcs.clone();
        let_arcs_sorted.sort_by_key(|l| (l.1, first(l.0)));
        let let_arcs = let_arcs_sorted;
        let mut lets = let_arcs.iter().peekable();
        let mut graph = Graph {
            allow_edges: !self.sort_fields,
            ..Graph::default()
        };
        let mut dyn_labels: FxMap<ExprId, VecDeque<Label>> = FxMap::default();
        let mut place = |e: ExprId, p: Pos, via: Option<ExprId>, metas: &mut Vec<Meta>| {
            let Some(ms) = fields.get(&e).cloned() else {
                return;
            };
            for &m in &ms {
                metas[m].pos = p;
            }
            if let Some(r) = via {
                let entry = nodes.entry(r).or_default();
                for m in ms {
                    if !entry.contains(&m) {
                        entry.push(m);
                    }
                }
                let rp = self.prog.pos(r);
                if !rp.is_none() {
                    for &m in &nodes[&r] {
                        metas[m].pos = rp;
                    }
                }
            }
        };
        for (i, &a) in arcs.iter().enumerate() {
            while let Some(&&(id, _, via)) = lets.peek().filter(|l| l.1 as usize <= i) {
                lets.next();
                place(
                    self.prog.let_expr(id),
                    self.prog.let_pos[id.0 as usize],
                    via,
                    &mut metas,
                );
            }
            let label = self.store.v(a).label;
            graph.node(label);
            for c in &self.store.v(a).conjuncts {
                let ConjExpr::Expr(e) = c.expr else { continue };
                if dyn_values.contains(&e) {
                    dyn_labels.entry(e).or_default().push_back(label);
                }
                place(e, self.prog.pos(e), c.close.via, &mut metas);
            }
        }
        for &(id, _, via) in lets {
            place(
                self.prog.let_expr(id),
                self.prog.let_pos[id.0 as usize],
                via,
                &mut metas,
            );
        }
        for m in &mut metas {
            m.has_dyn = self.prog.strukt(m.rec.sid).decls.iter().any(
                |d| matches!(d, Decl::Dynamic { value, .. } if dyn_labels.contains_key(value)),
            );
        }

        // Literals that are operands of `&` are unified explicitly.
        let mut work: Vec<ExprId> = self
            .store
            .v(v)
            .conjuncts
            .iter()
            .filter_map(|c| match c.expr {
                ConjExpr::Expr(e) => Some(e),
                ConjExpr::Value(..) => None,
            })
            .collect();
        for m in &metas {
            for d in &self.prog.strukt(m.rec.sid).decls {
                if let Decl::Embed(x) = d {
                    work.push(*x);
                }
            }
        }
        while let Some(e) = work.pop() {
            if let Ir::Unify(x, y) = self.prog.ir(e) {
                for z in [*x, *y] {
                    for &m in nodes.get(&z).map_or(&[][..], Vec::as_slice) {
                        metas[m].explicit = true;
                    }
                    work.push(z);
                }
            }
        }

        let mut roots: Vec<usize> = (0..metas.len()).collect();
        roots.sort_by(|&a, &b| {
            metas[a]
                .pos
                .cmp(&metas[b].pos)
                .then(metas[a].has_dyn.cmp(&metas[b].has_dyn))
        });

        // Batches of literals that start from the same fields.
        let batch_explicit =
            |b: &[usize], metas: &[Meta]| b.len() > 1 || (b.len() == 1 && metas[b[0]].explicit);
        let mut batches: Vec<Vec<usize>> = Vec::new();
        let mut batch: Vec<usize> = Vec::new();
        let push_batch = |batches: &mut Vec<Vec<usize>>, b: Vec<usize>, metas: &[Meta]| {
            if b.is_empty() {
                return;
            }
            if let Some(prev) = batches.last_mut()
                && batch_explicit(&b, metas)
                && batch_explicit(prev, metas)
                && metas[b[0]].pos.file == metas[prev[0]].pos.file
            {
                prev.extend(b);
            } else {
                batches.push(b);
            }
        };
        let mut i = 0;
        while i < roots.len() {
            let mut end = i + 1;
            let comp = metas[roots[i]].rec.comp;
            if comp != 0 {
                while end < roots.len() && metas[roots[end]].rec.comp == comp {
                    end += 1;
                }
            }
            for _ in 0..=metas[roots[i]].rec.repeats {
                for &r in &roots[i..end] {
                    if batch.is_empty()
                        || (metas[batch[0]].pos == metas[r].pos && !metas[r].has_dyn)
                    {
                        batch.push(r);
                    } else {
                        push_batch(&mut batches, std::mem::take(&mut batch), &metas);
                        batch.push(r);
                    }
                }
            }
            i = end;
        }
        push_batch(&mut batches, batch, &metas);

        let mut previous: Vec<Label> = Vec::new();
        let mut prev_file: Option<u32> = None;
        for batch in &batches {
            let explicit = batch_explicit(batch, &metas);
            let file = metas[batch[0]].pos.file;
            if prev_file.is_some_and(|f| f != file) {
                previous.clear();
            }
            let mut next = Vec::new();
            for &m in batch {
                metas[m].explicit = explicit;
                match self.add_edges(&mut graph, &previous, m, &metas, &mut dyn_labels) {
                    Some(l) => next.push(l),
                    None => next.extend_from_slice(&previous),
                }
            }
            next.sort();
            next.dedup();
            previous = next;
            prev_file = Some(file);
        }
        self.stats.counts.order_edges += graph.requested;
        self.sort_graph(&graph)
    }

    fn add_edges(
        &self,
        g: &mut Graph,
        previous: &[Label],
        m: usize,
        metas: &[Meta],
        dyn_labels: &mut FxMap<ExprId, VecDeque<Label>>,
    ) -> Option<Label> {
        let meta = &metas[m];
        let mut last: Option<Label> = None;
        for d in &self.prog.strukt(meta.rec.sid).decls {
            let label = match d {
                Decl::Field { label, .. } => *label,
                Decl::Dynamic { value, .. } => {
                    match dyn_labels.get_mut(value).and_then(VecDeque::pop_front) {
                        Some(l) => l,
                        None => continue,
                    }
                }
                _ => continue,
            };
            let existing = g.index.get(&label).copied();
            if let Some(n) = existing {
                if g.owner[n] == Some(m) {
                    continue;
                }
                if let Some(o) = g.owner[n]
                    && !meta.explicit
                    && !meta.pos.is_none()
                    && metas[o].pos.file == meta.pos.file
                {
                    continue;
                }
            }
            let n = g.node(label);
            g.owner[n] = Some(m);
            match last {
                Some(l) => g.edge(l, label),
                None => {
                    for &p in previous {
                        g.edge(p, label);
                    }
                }
            }
            last = Some(label);
        }
        last
    }

    fn cmp_label(&self, a: Label, b: Label) -> Ordering {
        match (a.as_index(), b.as_index()) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.name(&self.int).cmp(&b.name(&self.int)),
        }
    }

    /// Topological order of the strongly connected components, ready components by name.
    fn sort_graph(&self, g: &Graph) -> Vec<Label> {
        let comps = sccs(&g.edges);
        let n_comp = comps.iter().map(|&c| c + 1).max().unwrap_or(0);
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); n_comp];
        for (node, &c) in comps.iter().enumerate() {
            members[c].push(node);
        }
        for m in &mut members {
            m.sort_by(|&a, &b| self.cmp_label(g.labels[a], g.labels[b]));
        }
        let mut out_edges: Vec<Vec<usize>> = vec![Vec::new(); n_comp];
        let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); n_comp];
        for (a, outs) in g.edges.iter().enumerate() {
            for &b in outs {
                let (ca, cb) = (comps[a], comps[b]);
                if ca != cb && !out_edges[ca].contains(&cb) {
                    out_edges[ca].push(cb);
                    incoming[cb].push(ca);
                }
            }
        }
        let cmp_comp = |a: &usize, b: &usize| {
            let (x, y) = (&members[*a], &members[*b]);
            for (p, q) in x.iter().zip(y) {
                let o = self.cmp_label(g.labels[*p], g.labels[*q]);
                if o != Ordering::Equal {
                    return o;
                }
            }
            x.len().cmp(&y.len())
        };
        let mut ready: Vec<usize> = (0..n_comp).filter(|&c| incoming[c].is_empty()).collect();
        ready.sort_by(cmp_comp);
        let mut visited = vec![false; n_comp];
        let mut out = Vec::with_capacity(g.labels.len());
        let mut count = 0;
        while count < n_comp {
            if ready.is_empty() {
                // Not reachable for a DAG of components; keep every label anyway.
                for c in 0..n_comp {
                    if !visited[c] {
                        visited[c] = true;
                        out.extend(members[c].iter().map(|&n| g.labels[n]));
                    }
                }
                break;
            }
            let c = ready.remove(0);
            if visited[c] {
                continue;
            }
            visited[c] = true;
            count += 1;
            out.extend(members[c].iter().map(|&n| g.labels[n]));
            let mut pushed = false;
            for &next in &out_edges[c] {
                if incoming[next].iter().all(|&r| visited[r]) {
                    ready.push(next);
                    pushed = true;
                }
            }
            if pushed {
                ready.sort_by(cmp_comp);
            }
        }
        out
    }
}

/// Tarjan's strongly connected components: the component index of each node.
fn sccs(edges: &[Vec<usize>]) -> Vec<usize> {
    let n = edges.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut comp = vec![usize::MAX; n];
    let mut next_index = 0;
    let mut next_comp = 0;
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        // Iterative DFS: (node, next edge to visit).
        let mut dfs = vec![(root, 0)];
        index[root] = next_index;
        low[root] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut ei)) = dfs.last_mut() {
            if let Some(&w) = edges[v].get(*ei) {
                *ei += 1;
                if index[w] == usize::MAX {
                    index[w] = next_index;
                    low[w] = next_index;
                    next_index += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    dfs.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            dfs.pop();
            if let Some(&(u, _)) = dfs.last() {
                low[u] = low[u].min(low[v]);
            }
            if low[v] == index[v] {
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    comp[w] = next_comp;
                    if w == v {
                        break;
                    }
                }
                next_comp += 1;
            }
        }
    }
    comp
}

#[cfg(test)]
mod tests {
    use super::sccs;

    #[test]
    fn components() {
        // 0 -> 1 -> 2 -> 1, 3 alone
        let c = sccs(&[vec![1], vec![2], vec![1], vec![]]);
        assert_eq!(c[1], c[2]);
        assert_ne!(c[0], c[1]);
        assert_ne!(c[3], c[0]);
    }
}
