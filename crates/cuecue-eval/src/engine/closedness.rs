//! Closedness with group ids (the "definition-ID set" design).
//!
//! Every conjunct carries a [`CloseCtx`]. A *group* is one closing point: a definition, a
//! `close()` call or a `#{}` literal. Groups form a tree: a group referenced from inside another
//! one (an embedded or unified definition) is *nested* under it. A struct literal evaluated in
//! group `g` declares its labels, patterns and `...` in `g` and in every ancestor of `g`.
//!
//! A vertex records, per group that reaches it, what that group allows ([`Allowed`]). A regular
//! field is allowed only if every group of the vertex allows it. Hidden fields and definitions
//! are exempt. Group ids of child fields are derived deterministically (`child`), so all
//! declarations of a definition for the same field land in the same group.

use crate::engine::Engine;
use crate::error::Bottom;
use crate::hash::FxMap;
use crate::ir::Pos;
use crate::label::Label;
use crate::store::{Allowed, CloseCtx, DefId, GroupId, VertexId};

#[derive(Debug, Clone, Copy)]
struct Node {
    parent: GroupId,
    scope: Scope,
    /// The closing instance the group belongs to: itself for a definition, `close()` or
    /// nested copy of one, the instance's group for its fields (Go's defID).
    base: GroupId,
}

/// How a value closes (Go's `adt.Closing`), ordered by strength.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Closing {
    No,
    Once,
    Recursively,
}

#[derive(Debug, Clone, Copy)]
enum Scope {
    /// A closed literal closes one level but preserves an enclosing definition.
    Literal,
    /// The operands of a spread conjunction constrain one another.
    Spread,
    Closed(Closing),
    /// A spread can strengthen this scope after fields have been scheduled.
    Reclose(Closing),
}

/// The group tree.
#[derive(Debug, Clone)]
pub(crate) struct Groups {
    nodes: Vec<Node>,
    child: FxMap<(GroupId, Label), GroupId>,
    nest: FxMap<(GroupId, GroupId), GroupId>,
    // A field declared in the opposite embedding satisfies a requirement
    // inside this one (Go injectEmbedNode and hasEvidenceForOne).
    opposite: FxMap<GroupId, GroupId>,
    def_roots: FxMap<(u32, Label), GroupId>,
}

impl Default for Groups {
    fn default() -> Self {
        Groups {
            // Index 0 is GroupId::NONE.
            nodes: vec![Node {
                parent: GroupId::NONE,
                scope: Scope::Closed(Closing::No),
                base: GroupId::NONE,
            }],
            child: FxMap::default(),
            nest: FxMap::default(),
            opposite: FxMap::default(),
            def_roots: FxMap::default(),
        }
    }
}

impl Groups {
    fn add(&mut self, parent: GroupId, scope: Scope) -> GroupId {
        let id = GroupId(u32::try_from(self.nodes.len()).unwrap_or(u32::MAX));
        self.nodes.push(Node {
            parent,
            scope,
            base: id,
        });
        id
    }

    /// Whether `g` is a field's group within a closing instance (not the instance itself).
    pub(crate) fn is_inherited(&self, g: GroupId) -> bool {
        !g.is_none() && self.base(g) != g
    }

    fn base(&self, g: GroupId) -> GroupId {
        self.nodes
            .get(g.0 as usize)
            .map_or(GroupId::NONE, |n| n.base)
    }

    /// Whether `g` or one of its ancestors belongs to closing instance `base`.
    fn reaches_base(&self, g: GroupId, base: GroupId) -> bool {
        self.ancestors(g).any(|id| self.base(id) == base)
    }

    /// A fresh group (for `close()`: not recursive).
    pub(crate) fn fresh(&mut self, recursive: bool) -> GroupId {
        self.add(
            GroupId::NONE,
            Scope::Closed(if recursive {
                Closing::Recursively
            } else {
                Closing::Once
            }),
        )
    }

    pub(crate) fn closed_literal(&mut self, parent: GroupId) -> GroupId {
        self.add(parent, Scope::Literal)
    }

    pub(super) fn spread(&mut self, parent: GroupId) -> GroupId {
        self.add(parent, Scope::Spread)
    }

    pub(super) fn is_spread(&self, g: GroupId) -> bool {
        matches!(self.nodes[g.0 as usize].scope, Scope::Spread)
    }

    pub(super) fn scope(&mut self, parent: GroupId, closing: Closing, reclose: bool) -> GroupId {
        self.add(
            parent,
            if reclose {
                Scope::Reclose(closing)
            } else {
                Scope::Closed(closing)
            },
        )
    }

    fn strength(&self, g: GroupId) -> Closing {
        let base = self.base(g);
        match self.nodes[base.0 as usize].scope {
            Scope::Literal => Closing::Once,
            Scope::Spread => Closing::No,
            Scope::Reclose(c) if g != base && c != Closing::Recursively => Closing::No,
            Scope::Closed(c) | Scope::Reclose(c) => c,
        }
    }

    pub(crate) fn active(&self, g: GroupId) -> bool {
        self.strength(g) != Closing::No
    }

    /// The strongest closing in the chain, including active spreads.
    pub(crate) fn closing(&self, g: GroupId) -> Closing {
        self.ancestors(g)
            .map(|id| self.strength(id))
            .max()
            .unwrap_or(Closing::No)
    }

    pub(crate) fn closes_once(&self, g: GroupId) -> bool {
        !g.is_none() && self.strength(g) == Closing::Once
    }

    pub(crate) fn parent(&self, g: GroupId) -> GroupId {
        self.nodes
            .get(g.0 as usize)
            .map_or(GroupId::NONE, |n| n.parent)
    }

    /// The child's group also enforces every enclosing requirement.
    pub(super) fn includes(&self, child: GroupId, outer: GroupId) -> bool {
        outer.is_none() || self.ancestors(child).any(|id| id == outer)
    }

    /// The group of field `label` of a value in group `g`.
    pub(crate) fn child(&mut self, g: GroupId, label: Label) -> GroupId {
        if g.is_none() {
            return GroupId::NONE;
        }
        let node = self.nodes[g.0 as usize];
        match node.scope {
            Scope::Literal | Scope::Spread => return self.child(node.parent, label),
            // Preserve child declarations before a recursive spread is known.
            Scope::Closed(Closing::Recursively) | Scope::Reclose(_) => {}
            Scope::Closed(_) => return GroupId::NONE,
        }
        if let Some(&c) = self.child.get(&(g, label)) {
            return c;
        }
        let parent = self.child(node.parent, label);
        let c = self.add(parent, node.scope);
        self.nodes[c.0 as usize].base = node.base;
        self.child.insert((g, label), c);
        c
    }

    /// `g` nested under `p`.
    pub(crate) fn nest(&mut self, g: GroupId, p: GroupId) -> GroupId {
        if g.is_none() {
            return p;
        }
        if p.is_none() || g == p {
            return g;
        }
        if let Some(&n) = self.nest.get(&(g, p)) {
            return n;
        }
        let node = self.nodes[g.0 as usize];
        let parent = if node.parent.is_none() {
            p
        } else {
            self.nest(node.parent, p)
        };
        let n = self.add(parent, node.scope);
        self.nest.insert((g, p), n);
        if node.base != g {
            let b = self.nest(node.base, p);
            self.nodes[n.0 as usize].base = b;
        }
        n
    }

    /// The group of a definition field declared in vertex `site`: every declaration of the
    /// definition in that vertex closes it together.
    pub(crate) fn def_root(&mut self, site: u32, label: Label) -> GroupId {
        if let Some(&g) = self.def_roots.get(&(site, label)) {
            return g;
        }
        let g = self.fresh(true);
        self.def_roots.insert((site, label), g);
        g
    }

    pub(crate) fn open_pair(&mut self) -> [GroupId; 2] {
        let a = self.fresh(true);
        let b = self.fresh(true);
        self.opposite.insert(a, b);
        self.opposite.insert(b, a);
        [a, b]
    }

    pub(crate) fn is_embedding(&self, g: GroupId) -> bool {
        self.ancestors(g).any(|id| self.opposite.contains_key(&id))
    }

    /// The group and its ancestors. Parents are created before their children.
    fn ancestors(&self, g: GroupId) -> impl Iterator<Item = GroupId> + '_ {
        std::iter::successors(Some(g), |&id| Some(self.parent(id))).take_while(|id| !id.is_none())
    }

    /// Collect the chain before updating the evaluator.
    fn chain(&self, g: GroupId) -> Vec<GroupId> {
        self.ancestors(g).collect()
    }
}

fn insert_unique<T: Eq>(items: &mut Vec<T>, item: T) -> bool {
    if items.contains(&item) {
        return false;
    }
    items.push(item);
    true
}

impl Engine {
    /// Go's addConjuncts gives each vertex its own outer scope so a closed
    /// embedding in one input cannot admit fields declared by another.
    pub(crate) fn split_scope(&mut self, dst: VertexId, mut close: CloseCtx) -> CloseCtx {
        close.group = self.groups.scope(close.group, Closing::No, false);
        close.def = self.new_def(close.def, Pos::NONE);
        close.def.outer = close.def.id;
        close.def.stat = self.stat_split_scope(dst, close.def.stat);
        close
    }

    /// The closedness context for a field `label` declared by a conjunct in `ctx` inside struct
    /// literal `site`.
    pub(crate) fn child_ctx(&mut self, ctx: CloseCtx, label: Label, site: u32) -> CloseCtx {
        let mut group = self.groups.child(ctx.group, label);
        if label.is_def() && !ctx.open {
            // Declarations of one definition close it together. Inherited
            // requirements still constrain fields from other declarations.
            let root = self.groups.def_root(site, label);
            group = self.groups.nest(group, root);
        }
        CloseCtx {
            scope: crate::store::RefScope::Local,
            group,
            // Go's subField keeps the enclosing embedding.
            ..ctx
        }
    }

    /// A new `DefId` below `parent`, at `pos` (Go's `getNextDefID` with the parent link of
    /// `addReplacement`).
    pub(crate) fn new_def(&mut self, parent: DefId, pos: Pos) -> DefId {
        let id = u32::try_from(self.defs.len()).unwrap_or(0);
        if id != 0 {
            self.defs.push((parent.id, pos));
        }
        DefId { id, ..parent }
    }

    /// The positions along the chain of `def`, innermost first (Go's
    /// `posInfo.AncestorPositions`).
    pub(crate) fn def_positions(&self, def: u32, out: &mut Vec<Pos>) {
        let mut d = def;
        while d != 0 {
            let (parent, pos) = self.defs[d as usize];
            if !pos.is_none() && !out.contains(&pos) {
                out.push(pos);
            }
            d = parent;
        }
    }

    /// The context of a conjunct `inner` copied through a reference made in context `outer`.
    pub(crate) fn combine_ctx(&mut self, inner: CloseCtx, outer: CloseCtx) -> CloseCtx {
        if outer.open {
            return CloseCtx {
                from_def: inner.from_def || outer.from_def,
                via: outer.via.or(inner.via),
                def: if outer.def.id != 0 {
                    outer.def
                } else {
                    inner.def
                },
                ..outer
            };
        }
        // A field of a closing instance that already encloses the reference site (`#F: {k: V,
        // a: #W & k}`) adds no requirement of its own: Go keeps its defID, which the fields
        // declared at the site satisfy. A reference to the definition itself (the instance's
        // root group) still starts a new one.
        let base = self.groups.base(inner.group);
        let group = if outer.scope != crate::store::RefScope::External
            && base != inner.group
            && self.groups.reaches_base(outer.group, base)
        {
            outer.group
        } else {
            self.groups.nest(inner.group, outer.group)
        };
        CloseCtx {
            scope: crate::store::RefScope::Local,
            group,
            from_def: inner.from_def || outer.from_def,
            open: inner.open,
            via: outer.via.or(inner.via),
            // Go's `scheduleVertexConjuncts`: the conjuncts take the reference's cycle info.
            cycle: outer.cycle,
            refs: outer.refs,
            // Keep the relationship between sibling embeddings when a
            // selection copies their fields to a new reference site.
            def: if outer.def.id == 0 {
                // A generated value can introduce a resolver without a
                // source position. Keep its identity for the copied fields.
                DefId {
                    stat: outer.def.stat,
                    ..inner.def
                }
            } else if inner.def.embedding != 0 && outer.def.embedding == 0 && !inner.group.is_none()
            {
                DefId {
                    id: outer.def.id,
                    ..inner.def
                }
            } else {
                outer.def
            },
        }
    }

    fn allowed_entry(&mut self, v: VertexId, g: GroupId) -> &mut Allowed {
        let ex = self.store.vm(v).extra();
        let i = if let Some(i) = ex.allowed.iter().position(|a| a.group == g) {
            i
        } else {
            if ex.allowed.len() < 2 {
                ex.allowed.reserve_exact(1);
            }
            ex.allowed.push(Allowed {
                group: g,
                ..Allowed::default()
            });
            ex.allowed.len() - 1
        };
        &mut ex.allowed[i]
    }

    /// Registers group `g` (and its ancestors) as applying to `v`.
    pub(crate) fn ensure_groups(&mut self, v: VertexId, g: GroupId) {
        for g in self.groups.chain(g) {
            self.allowed_entry(v, g);
        }
    }

    /// Go's mergeCloseInfo. Equal partial values can have field declarations
    /// from different disjuncts. Merge the evidence for each common requirement.
    pub(super) fn merge_close_info(&mut self, v: VertexId, other: VertexId) {
        if v == other {
            return;
        }
        for mut a in self.store.v(other).allowed().to_vec() {
            if !self.store.v(v).allowed().iter().any(|b| b.group == a.group) {
                continue;
            }
            // Pattern indices are local to the vertex. Locate the same
            // declaration in the new product before copying its permission.
            a.patterns.retain_mut(|i| {
                let p = &self.store.v(other).patterns()[*i as usize];
                let Some(idx) = self
                    .store
                    .v(v)
                    .patterns()
                    .iter()
                    .position(|q| p.filter == q.filter && p.value == q.value)
                else {
                    return false;
                };
                *i = u32::try_from(idx).unwrap_or(u32::MAX);
                true
            });
            self.add_allowed(v, a.group, &a);
        }
        for child in self.store.v(v).arcs.clone() {
            let Some(source) = self.store.arc(other, self.store.v(child).label) else {
                continue;
            };
            let src = self.store.v(source);
            let source = if src.allowed().is_empty() && src.arcs.is_empty() {
                let Some(prev) = src.extra.as_ref().and_then(|e| e.previous) else {
                    continue;
                };
                prev
            } else {
                source
            };
            if self.store.v(child).status == crate::store::Status::Unprocessed {
                self.store.vm(child).extra().previous = Some(source);
            } else {
                crate::engine::grow_stack(|| self.merge_close_info(child, source));
            }
        }
    }

    /// A disjunct overlays the original field. Only actual fields inherit
    /// requirements from their parent, not inline expressions or let bindings.
    pub(super) fn field_parent(&self, mut field: VertexId) -> Option<VertexId> {
        while self.store.v(field).has_choices() {
            field = self.store.v(field).parent?;
        }
        let x = self.store.v(field);
        let parent = x.parent?;
        (self.store.arc(parent, x.label) == Some(field)).then_some(parent)
    }

    /// Repeated references share field declarations. Copying a declaration
    /// into a nested group can supply evidence for an earlier reference via
    /// its parent. Stop when no group gains a label, pattern or ellipsis.
    pub(super) fn resolve_aliases(&mut self, v: VertexId, mut aliases: Vec<(GroupId, GroupId)>) {
        // Reusing a reference also reuses its declarations below this field.
        // Project both sides through the same child scopes as the declarations.
        let label = self.store.v(v).label;
        if let Some(parent) = self.field_parent(v)
            && let Some(checks) = self.store.v(parent).checks()
        {
            for &(new, old) in &checks.aliases {
                let new = self.groups.child(new, label);
                let old = self.groups.child(old, label);
                if new != old && !new.is_none() && !old.is_none() {
                    insert_unique(&mut aliases, (new, old));
                }
            }
        }
        if aliases.is_empty() {
            return;
        }
        loop {
            let mut changed = false;
            for &(new, old) in &aliases {
                if let Some(a) = self
                    .store
                    .v(v)
                    .allowed()
                    .iter()
                    .find(|a| a.group == old)
                    .cloned()
                {
                    changed |= self.add_allowed(v, new, &a);
                }
            }
            if !changed || aliases.len() <= 1 {
                break;
            }
        }
        self.store.vm(v).checks_mut().aliases = aliases;
    }

    pub(super) fn add_allowed(&mut self, v: VertexId, new: GroupId, a: &Allowed) -> bool {
        let mut changed = false;
        for g in self.groups.chain(new) {
            let dst = self.allowed_entry(v, g);
            for &label in &a.labels {
                changed |= insert_unique(&mut dst.labels, label);
            }
            for &pattern in &a.patterns {
                changed |= insert_unique(&mut dst.patterns, pattern);
            }
            changed |= a.open && !dst.open;
            dst.open |= a.open;
        }
        changed
    }

    pub(crate) fn declare_label(&mut self, v: VertexId, g: GroupId, label: Label) {
        for g in self.groups.chain(g) {
            insert_unique(&mut self.allowed_entry(v, g).labels, label);
        }
    }

    pub(crate) fn declare_pattern(&mut self, v: VertexId, g: GroupId, idx: u32) {
        for g in self.groups.chain(g) {
            insert_unique(&mut self.allowed_entry(v, g).patterns, idx);
        }
    }

    /// `...` in group `g` opens `g` and the groups it is nested in (`#A: {#B, a: 1}` with
    /// `#B: {...}` is open), like a label declared in `g`.
    pub(crate) fn declare_open(&mut self, v: VertexId, g: GroupId) {
        for g in self.groups.chain(g) {
            self.allowed_entry(v, g).open = true;
        }
    }

    /// Go's `nodeContext.embedClosed`: `w` is spread into `v` (`w...`); `v` remembers the
    /// strongest closing among the values spread into it, which `__reclose` applies.
    pub(crate) fn embed_closed(&mut self, v: VertexId, w: VertexId, group: GroupId) {
        let wx = self.store.v(w);
        let c = if wx.label.is_def()
            || wx.closed_recursive
            || wx.conjuncts.iter().any(|c| c.close.from_def)
        {
            Closing::Recursively
        } else {
            (wx.conjuncts.iter())
                .map(|c| self.groups.closing(c.close.group))
                .max()
                .unwrap_or(Closing::No)
        };
        self.record_spread(v, group, c);
    }

    pub(super) fn record_spread(&mut self, v: VertexId, group: GroupId, c: Closing) {
        if c != Closing::No {
            let scope = if self.groups.is_spread(group) {
                self.groups.parent(group)
            } else {
                group
            };
            if let Scope::Reclose(strength) = &mut self.groups.nodes[scope.0 as usize].scope {
                *strength = (*strength).max(c);
            }
            let e = self.embed_closing.entry(v).or_insert(Closing::No);
            *e = (*e).max(c);
        }
    }

    /// The strongest closing spread into `v` (Go's `embedClosedness`).
    pub(crate) fn embed_closing(&self, v: VertexId) -> Closing {
        self.embed_closing.get(&v).copied().unwrap_or(Closing::No)
    }

    /// Go's getReqSets inherits recursive requirements before the child's
    /// fields are checked. A later selection may observe those errors before
    /// the parent reports the rejected field.
    pub(super) fn inherit_requirements(&mut self, v: VertexId) {
        let x = self.store.v(v);
        let label = x.label;
        if x.arcs.is_empty() || !label.is_data() {
            return;
        }
        let Some(p) = self.field_parent(v) else {
            return;
        };
        if self.store.v(p).allowed().is_empty() {
            return;
        }
        let groups = self.disallowing(p, label);
        self.inherit_groups(v, label, groups);
    }

    fn inherit_groups(&mut self, v: VertexId, label: Label, groups: Vec<GroupId>) {
        for g in groups {
            let child = self.groups.child(g, label);
            self.ensure_groups(v, child);
        }
    }

    /// Marks arcs that some group of `v` does not allow.
    pub(crate) fn check_closedness(&mut self, v: VertexId) {
        // Go's checkTypos skips a struct with its own error. A child
        // error still permits checks of the other fields.
        let x = self.store.v(v);
        if x.arcs.is_empty()
            || x.extra.as_ref().is_some_and(|e| e.typos_checked)
            || x.err.as_ref().is_some_and(|b| !b.close_check)
        {
            return;
        }
        self.stat_requirements(v);
        if self.store.v(v).allowed().is_empty() {
            return;
        }
        self.store.vm(v).extra().typos_checked = true;
        let arcs = self.store.v(v).arcs.clone();
        let mut errs = Vec::new();
        for a in arcs {
            let label = self.store.v(a).label;
            // Go's `allowedInClosed` also checks integer labels.
            if !label.is_data() {
                continue;
            }
            if self.store.v(a).arc_type == crate::ir::ArcType::NotPresent {
                continue;
            }
            // A typo can replace another typo, but not a field's own
            // error or an error it inherited from one of its children.
            if self.fault(a).is_some_and(|(_, b)| !b.close_check) {
                continue;
            }
            let disallowing = self.disallowing(v, label);
            if !disallowing.is_empty() {
                if self.store.v(a).status < crate::store::Status::Finalizing {
                    self.inherit_groups(a, label, disallowing);
                }
                // NewErrf uses the source that forced the field check, then its labels.
                let mut b = Bottom::eval("field not allowed")
                    .at(if self.validator_src.is_none() {
                        self.operand_source.map_or(Pos::NONE, |(_, pos)| pos)
                    } else {
                        self.validator_src
                    })
                    .primary_if_placed();
                for c in &self.store.v(a).conjuncts {
                    use crate::store::ConjExpr;
                    b = match c.expr {
                        ConjExpr::Expr(e) => b.at(self.prog.label_pos(e)),
                        // A computed field holds its value in place of a declaration.
                        ConjExpr::Value(crate::value::Value::Vertex(w), _) => {
                            b.at_all(&self.node_positions(w))
                        }
                        ConjExpr::Value(_, p) => b.at(p),
                    };
                }
                b.close_check = true;
                let b = self.at_node(a, b.arc());
                // Go's DerefDisjunct: report the error on the selected value,
                // without changing a field it happens to share.
                let target = self.store.deref_unshared(a);
                self.unshare(target);
                self.store.vm(target).err = Some(b.clone());
                if self.store.v(a).arc_type <= crate::ir::ArcType::Required {
                    errs.push((a, b));
                }
            }
        }
        if !errs.is_empty() || self.store.v(v).checks().is_some() {
            self.store.vm(v).checks_mut().close_errs = errs;
        }
    }

    /// Whether every closedness group of `v` allows `label`.
    pub(crate) fn allows(&mut self, v: VertexId, label: Label) -> bool {
        self.disallowing(v, label).is_empty()
    }

    /// The closedness groups of `v` that do not allow `label`.
    fn disallowing(&mut self, v: VertexId, label: Label) -> Vec<GroupId> {
        let allowed = self.store.v(v).allowed().to_vec();
        let mut out = Vec::new();
        'groups: for a in &allowed {
            if !self.groups.active(a.group) || a.open || a.labels.contains(&label) {
                continue;
            }
            // In (A & B)..., A and B check each other's fields. A field
            // outside the conjunction is exempt from both requirements.
            if let Some(scope) = self
                .groups
                .ancestors(a.group)
                .find(|&g| self.groups.is_spread(g))
                && !allowed
                    .iter()
                    .any(|s| s.group == scope && s.labels.contains(&label))
            {
                continue;
            }
            for &p in &a.patterns {
                if self.pattern_matches(v, p as usize, label) {
                    continue 'groups;
                }
            }
            if !self.groups.opposite.is_empty() {
                for g in self.groups.chain(a.group) {
                    if let Some(other) = self.groups.opposite.get(&g)
                        && let Some(sibling) = allowed.iter().find(|s| s.group == *other)
                        && (sibling.labels.contains(&label)
                            || sibling
                                .patterns
                                .iter()
                                .any(|&p| self.pattern_matches(v, p as usize, label)))
                    {
                        continue 'groups;
                    }
                }
            }
            out.push(a.group);
        }
        out
    }
}

impl crate::runtime::transfer::Transfer<'_> {
    pub(crate) fn group(&mut self, id: GroupId) -> GroupId {
        if id.is_none() {
            return id;
        }
        if let Some(&mapped) = self.groups.get(&id) {
            return mapped;
        }
        let src = &self.src.groups;
        let node = src.nodes[id.0 as usize];
        let parent = crate::engine::grow_stack(|| self.group(node.parent));
        let mapped = self.dst.groups.add(parent, node.scope);
        self.groups.insert(id, mapped);
        if node.base != id {
            let base = self.group(node.base);
            self.dst.groups.nodes[mapped.0 as usize].base = base;
        }
        if let Some(&other) = src.opposite.get(&id) {
            let opposite = self.group(other);
            self.dst.groups.opposite.insert(mapped, opposite);
        }
        mapped
    }

    /// Restore the lookup keys used when a later unification re-enters a scope.
    pub(crate) fn group_indexes(&mut self) {
        let src = &self.src.groups;
        for (&(parent, label), child) in &src.child {
            if let (Some(&p), Some(&c)) = (self.groups.get(&parent), self.groups.get(child)) {
                let label = self.label(label);
                self.dst.groups.child.insert((p, label), c);
            }
        }
        for (&(inner, outer), nested) in &src.nest {
            if let (Some(&a), Some(&b), Some(&n)) = (
                self.groups.get(&inner),
                self.groups.get(&outer),
                self.groups.get(nested),
            ) {
                self.dst.groups.nest.insert((a, b), n);
            }
        }
        for (&(site, label), root) in &src.def_roots {
            if let Some(&r) = self.groups.get(root)
                && let Some(&v) = self.vertices.get(&VertexId(site))
            {
                let label = self.label(label);
                self.dst.groups.def_roots.insert((v.0, label), r);
            }
        }
    }
}
