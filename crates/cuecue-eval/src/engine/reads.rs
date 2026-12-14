//! Top-level reads observed during evaluation. Recording never forces a lookup.

use std::collections::{BTreeMap, BTreeSet};

use super::Engine;
use crate::ir::{Decl, Ir, ListElem};
use crate::store::{ConjExpr, KindExpr, Status, Store};
use crate::value::Value;
use crate::{Label, Runtime, VertexId};

/// Dependencies for one evaluation. Labels belong to the runtime that recorded them.
/// `None` on either side denotes the package itself, e.g. a top-level comprehension
/// or an iteration over all fields of the root.
#[derive(Clone, Debug, Default)]
pub struct FieldReads {
    // Only a recording covering the full evaluation can be used for reuse.
    recorded: Option<VertexId>,
    readers: BTreeMap<Option<Label>, BTreeSet<Option<Label>>>,
}

impl FieldReads {
    /// Direct inputs of a field or of package-level tasks. Missing fields count as reads.
    pub fn inputs(&self, reader: Option<Label>) -> impl Iterator<Item = Option<Label>> {
        self.readers
            .iter()
            .filter_map(move |(&input, readers)| readers.contains(&reader).then_some(input))
    }

    /// Changed labels and every field that depends on them, directly or indirectly.
    /// Returns `None` if a package-level task needs to run again. Changes outside
    /// individual fields (e.g. new imports or top-level embeddings) already require
    /// a package rebuild and cannot be decided from this graph.
    pub fn affected(&self, changed: impl IntoIterator<Item = Label>) -> Option<BTreeSet<Label>> {
        let mut affected: BTreeSet<_> = changed.into_iter().collect();
        if affected.is_empty() {
            return Some(affected);
        }
        let mut work: Vec<_> = affected.iter().copied().map(Some).collect();
        // A field that read the entire root depends even on newly added labels.
        work.push(None);
        while let Some(input) = work.pop() {
            if let Some(readers) = self.readers.get(&input) {
                for &reader in readers {
                    let label = reader?;
                    if affected.insert(label) {
                        work.push(reader);
                    }
                }
            }
        }
        Some(affected)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Tracking {
    root: VertexId,
    // Outer None means no task is running (a host lookup).
    reader: Option<Option<Label>>,
    reads: FieldReads,
}

impl Runtime {
    /// Start a new recording for a fresh root before evaluating it. Previously
    /// evaluated fields are not replayed. A new recording replaces the old one.
    pub fn begin_field_tracking(&mut self, root: VertexId) {
        self.eng.tracking = Some(Box::new(Tracking {
            root,
            reader: None,
            reads: FieldReads {
                recorded: (self.eng.store.v(root).status == Status::Unprocessed).then_some(root),
                ..FieldReads::default()
            },
        }));
    }

    /// Stop recording and return the observed reads, if recording was enabled.
    pub fn finish_field_tracking(&mut self) -> Option<FieldReads> {
        let mut t = self.eng.tracking.take()?;
        if self.eng.store.v(t.root).status != Status::Final {
            t.reads.recorded = None;
        }
        Some(t.reads)
    }

    /// Reuse completed fields from a previous evaluation in this runtime. Call
    /// after [`Self::begin_field_tracking`] and before evaluating the new root.
    /// Returns the labels that did not have to run again.
    ///
    /// The caller must report every changed declaration, including additions
    /// and removals. A change to package scope, imports, tags, language version
    /// or name resolution requires a fresh evaluation instead.
    pub fn reuse_fields(
        &mut self,
        previous_root: VertexId,
        root: VertexId,
        previous: &FieldReads,
        changed: impl IntoIterator<Item = Label>,
    ) -> BTreeSet<Label> {
        let eng = &mut self.eng;
        let mut reused = BTreeSet::new();
        if previous.recorded != Some(previous_root)
            || eng.tracking.as_ref().is_none_or(|t| t.root != root)
            || eng.store.v(root).status != Status::Unprocessed
            || !eng.static_fields(previous_root)
            || !eng.static_fields(root)
        {
            return reused;
        }
        let Some(affected) = previous.affected(changed) else {
            return reused;
        };
        // Build fresh arcs with this generation's provenance and environments.
        // Static field declarations do not evaluate their child expressions.
        eng.expand(root);
        for i in 0..eng.store.v(root).arcs.len() {
            let field = eng.store.v(root).arcs[i];
            let label = eng.store.v(field).label;
            if !affected.contains(&label)
                && let Some(old) = eng.store.arc(previous_root, label)
                && eng.reuse_field(old, field)
            {
                reused.insert(label);
            }
        }
        // A reused leaf never runs its tasks. Preserve the whole field's reads
        // even when other leaves still need evaluation.
        if let Some(t) = &mut eng.tracking {
            for (&input, readers) in &previous.readers {
                for &label in readers.iter().flatten() {
                    if reused.contains(&label) {
                        t.reads
                            .readers
                            .entry(input)
                            .or_default()
                            .insert(Some(label));
                    }
                }
            }
        }
        reused
    }
}

impl Tracking {
    // Map a nested vertex to its top-level label. Disjunction overlays are
    // transparent. Let vertices have their own labels, separate from list indices.
    fn field(&self, store: &Store, mut v: VertexId) -> Option<Option<Label>> {
        // An inline expression runs for its caller. Its child labels are
        // ephemeral and cannot serve as dependency keys in the next build.
        if store.v(v).in_temp {
            return None;
        }
        let mut field = None;
        while v != self.root {
            let node = store.v(v);
            if let Some(label) = node.extra.as_ref().and_then(|e| e.let_label) {
                field = Some(label);
            } else if !node.is_disjunct {
                field = Some(node.label);
            } else if node.parent == Some(self.root) {
                // A function or try expression has an anonymous frame.
                return None;
            }
            v = node.parent?;
        }
        Some(field)
    }
}

impl Engine {
    // A root producer, pattern or embedding can change fields other than
    // the one whose declaration changed.
    fn static_fields(&self, root: VertexId) -> bool {
        self.store.v(root).conjuncts.iter().all(|c| {
            let ConjExpr::Expr(e) = c.expr else {
                return false;
            };
            let Ir::Struct(sid) = self.prog.ir(e) else {
                return false;
            };
            !self.prog.struct_lets.contains_key(sid)
                && self
                    .prog
                    .strukt(*sid)
                    .decls
                    .iter()
                    .all(|d| matches!(d, Decl::Field { .. }))
        })
    }

    fn static_container(&self, v: VertexId) -> bool {
        if let [c] = self.store.v(v).conjuncts.as_slice()
            && let ConjExpr::Expr(e) = c.expr
            && let Ir::List { elems, .. } = self.prog.ir(e)
        {
            return elems.iter().all(|item| matches!(item, ListElem::Expr(_)));
        }
        self.static_fields(v)
    }

    // Rebuild containers in the new generation so that environments, closure
    // groups and positions stay local. Expanding static declarations creates
    // arcs without running the leaf expressions. Finalization still checks
    // the whole container, including any leaves we could not reuse.
    fn reuse_field(&mut self, old: VertexId, field: VertexId) -> bool {
        let src = self.store.v(old);
        let dst = self.store.v(field);
        if src.status != Status::Final
            || dst.status != Status::Unprocessed
            || src.arc_type != dst.arc_type
            || src.forward.is_some()
            || self.fault(old).is_some()
            || src.is_disjunction
        {
            return false;
        }
        if src.is_struct || src.is_list {
            if src.arcs.is_empty() || !self.static_container(old) || !self.static_container(field) {
                return false;
            }
            self.expand(field);
            let mut reused = false;
            for i in 0..self.store.v(field).arcs.len() {
                let child = self.store.v(field).arcs[i];
                if let Some(prior) = self.store.arc(old, self.store.v(child).label) {
                    reused |= super::grow_stack(|| self.reuse_field(prior, child));
                }
            }
            return reused;
        }
        // Only a direct contributor has an unambiguous corresponding position.
        let ([from], [to]) = (src.conjuncts.as_slice(), dst.conjuncts.as_slice()) else {
            return false;
        };
        let (ConjExpr::Expr(x), ConjExpr::Expr(y)) = (&from.expr, &to.expr) else {
            return false;
        };
        let Some(
            value
            @ (Value::Null | Value::Bool(_) | Value::Num(_) | Value::Str(_) | Value::Bytes(_)),
        ) = &src.scalar
        else {
            return false;
        };
        if !src.constraints().is_empty()
            || src.kind_expr != KindExpr::Scalar
            || src.pos != [self.prog.pos(*x)]
            || src.scalar_pos != self.prog.pos(*x)
            || src.kind_pos != src.scalar_pos
            || src.kind_def != from.close.def.id
            || src.scalar_def != from.close.def.id
        {
            return false;
        }
        let known = src.fields_known;
        self.meet(field, value.clone(), self.prog.pos(*y), to.close.def.id);
        if self.stop_reason().is_some() {
            return false;
        }
        let fresh = self.store.vm(field);
        fresh.fields_known = known;
        fresh.status = Status::Final;
        true
    }

    /// A temporary expression belongs to its caller. A task forced by a
    /// lookup inside that expression must instead record its own inputs.
    pub(super) fn with_reader<R>(&mut self, v: VertexId, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(t) = &mut self.tracking else {
            return f(self);
        };
        let Some(reader) = t.field(&self.store, v) else {
            return f(self);
        };
        let outer = t.reader.replace(reader);
        let result = f(self);
        if let Some(t) = &mut self.tracking {
            t.reader = outer;
        }
        result
    }

    pub(super) fn record_read(&mut self, base: VertexId, label: Option<Label>) {
        let Some(t) = &mut self.tracking else { return };
        let Some(reader) = t.reader else { return };
        let Some(field) = t.field(&self.store, base) else {
            return;
        };
        let input = field.or(label);
        if input.is_some() && input == reader {
            return;
        }
        t.reads.readers.entry(input).or_default().insert(reader);
    }
}
