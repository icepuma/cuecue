//! Copy the reachable graph between independent evaluator arenas. Allocate each
//! destination ID before following back edges. Never force a suspended value.
mod ir;
mod store;
mod value;

use super::Runtime;
use crate::builtin::FuncId;
use crate::engine::{DECODED_FILES, Engine, grow_stack};
use crate::hash::FxMap;
use crate::ir::{ExprId, LetId, PkgId, Pos, StructId};
use crate::label::{Label, LabelKind, Sym};
use crate::store::{CloseCtx, DefId, EnvId, GroupId, RefId, VertexId};
use std::collections::HashMap;

/// The imported roots and the source metadata that the host must retain.
#[derive(Debug, Default)]
pub struct Imported {
    pub roots: Vec<VertexId>,
    /// The common error vertex if a host limit or cancellation stopped the batch.
    pub error: Option<VertexId>,
    /// Original file numbers in destination order, starting at `first_file`.
    pub files: Vec<u32>,
    /// Source and destination package identities.
    pub packages: HashMap<PkgId, PkgId>,
}

pub(crate) struct Transfer<'a> {
    pub(crate) src: &'a Engine,
    pub(crate) dst: &'a mut Engine,
    first_file: u32,
    files: Vec<u32>,
    file_ids: FxMap<u32, u32>,
    packages: HashMap<PkgId, PkgId>,
    exprs: FxMap<ExprId, ExprId>,
    structs: FxMap<StructId, StructId>,
    lets: FxMap<LetId, LetId>,
    pub(crate) vertices: FxMap<VertexId, VertexId>,
    envs: FxMap<EnvId, EnvId>,
    error_env: Option<EnvId>,
    refs: FxMap<RefId, RefId>,
    pub(crate) groups: FxMap<GroupId, GroupId>,
    defs: FxMap<u32, u32>,
    stats: FxMap<u32, u32>,
    calls: FxMap<u32, u32>,
    comps: FxMap<u32, u32>,
    builtins: FxMap<FuncId, FuncId>,
    builtin_pkgs: FxMap<usize, usize>,
    pub(crate) let_bindings: FxMap<EnvId, Vec<(LetId, VertexId)>>,
}

impl Runtime {
    /// Import roots together so that shared subgraphs retain their identity.
    /// If the destination stops, all roots share one error vertex. The
    /// destination stays stopped. Use [`Self::fresh`] for the next job.
    ///
    /// # Panics
    /// If a root is invalid or the destination runs out of arena indices.
    pub fn import_values(
        &mut self,
        source: &Runtime,
        roots: &[VertexId],
        first_file: u32,
    ) -> Imported {
        if roots.is_empty() {
            return Imported::default();
        }
        let mut t = Transfer {
            src: &source.eng,
            dst: &mut self.eng,
            first_file,
            files: Vec::new(),
            file_ids: FxMap::default(),
            packages: HashMap::new(),
            exprs: FxMap::default(),
            structs: FxMap::default(),
            lets: FxMap::default(),
            vertices: FxMap::default(),
            envs: FxMap::default(),
            error_env: None,
            refs: FxMap::default(),
            groups: FxMap::default(),
            defs: FxMap::default(),
            stats: FxMap::default(),
            calls: FxMap::default(),
            comps: FxMap::default(),
            builtins: FxMap::default(),
            builtin_pkgs: FxMap::default(),
            let_bindings: FxMap::default(),
        };
        if t.stopped().is_none() {
            t.index_lets();
        }
        let mut roots: Vec<_> = roots.iter().map(|&v| t.vertex(v)).collect();
        // Package roots may be reached through a parent link without an import expression.
        for (i, p) in source.eng.pkgs.iter().enumerate() {
            if t.stopped().is_some() {
                break;
            }
            if p.root.is_some_and(|r| t.vertices.contains_key(&r)) {
                t.package(PkgId(i.try_into().expect("too many packages")));
            }
        }
        if let Some(error) = t.stopped() {
            // A nested dependency can fail after other roots have been copied.
            // Never expose an incomplete graph, including via a package root.
            roots.fill(error);
            for (_, id) in t.packages.drain() {
                t.dst.pkgs[id.0 as usize].root = None;
            }
            // The common error has no source positions. Do not retain source
            // files for the discarded roots, including any successful prefix.
            return Imported {
                roots,
                error: Some(error),
                ..Imported::default()
            };
        }
        t.group_indexes();
        Imported {
            roots,
            error: None,
            files: t.files,
            packages: t.packages,
        }
    }
}

impl Transfer<'_> {
    fn package(&mut self, id: PkgId) -> PkgId {
        if let Some(&mapped) = self.packages.get(&id) {
            return mapped;
        }
        let mut p = self.src.pkgs[id.0 as usize].clone();
        let mapped = PkgId(self.dst.pkgs.len().try_into().expect("too many packages"));
        self.packages.insert(id, mapped);
        p.imported = true;
        self.dst.pkgs.push(p.clone());
        p.builtin = p.builtin.map(|b| self.builtin_pkg(b));
        p.outer = p.outer.map(|e| self.env(e));
        p.root = p.root.map(|v| self.vertex(v));
        for x in &mut p.files {
            *x = self.expr(*x);
        }
        for v in &mut p.values {
            *v = self.vertex(*v);
        }
        self.dst.pkgs[mapped.0 as usize] = p;
        mapped
    }

    fn sym(&mut self, s: Sym) -> Sym {
        self.dst.int.import(&self.src.int, s)
    }

    pub(crate) fn label(&mut self, l: Label) -> Label {
        match l.kind() {
            LabelKind::Int | LabelKind::AnyString | LabelKind::AnyIndex => l,
            kind => Label::new(self.sym(l.sym()), kind),
        }
    }

    pub(crate) fn pos(&mut self, p: Pos) -> Pos {
        if p.is_none() {
            return p;
        }
        Pos {
            file: self.file(p.file),
            ..p
        }
    }

    fn file(&mut self, id: u32) -> u32 {
        if let Some(&mapped) = self.file_ids.get(&id) {
            return mapped;
        }
        let mapped = if id < DECODED_FILES {
            let n = self.first_file + u32::try_from(self.files.len()).expect("too many files");
            self.files.push(id);
            n
        } else if let Some((name, text)) = self.src.decoded.get((id - DECODED_FILES) as usize) {
            self.dst.decoded_file(name, text)
        } else {
            super::builtin_file(self.builtin_pkg((u32::MAX - 1 - id) as usize))
        };
        self.file_ids.insert(id, mapped);
        if let Some(name) = self.src.file_names.get(&id) {
            self.dst.file_names.insert(mapped, name.clone());
        }
        let src = &self.src.prog;
        let dst = &mut self.dst.prog;
        for (from, to) in [
            (&src.short_circuit, &mut dst.short_circuit),
            (&src.testing, &mut dst.testing),
            (&src.open_lists, &mut dst.open_lists),
            (&src.explicit_open, &mut dst.explicit_open),
        ] {
            if from.contains(&id) {
                to.push(mapped);
            }
        }
        mapped
    }

    pub(crate) fn close(&mut self, c: CloseCtx) -> CloseCtx {
        CloseCtx {
            group: self.group(c.group),
            via: c.via.map(|x| self.expr(x)),
            refs: self.ref_id(c.refs),
            def: self.def(c.def),
            ..c
        }
    }

    pub(crate) fn def(&mut self, d: DefId) -> DefId {
        DefId {
            id: self.def_id(d.id),
            outer: self.def_id(d.outer),
            embedding: self.def_id(d.embedding),
            stat: self.stat_id(d.stat),
        }
    }

    pub(crate) fn def_id(&mut self, id: u32) -> u32 {
        if id == 0 {
            return 0;
        }
        if let Some(&mapped) = self.defs.get(&id) {
            return mapped;
        }
        let (parent, pos) = self.src.defs[id as usize];
        let parent = grow_stack(|| self.def_id(parent));
        let pos = self.pos(pos);
        let mapped = self
            .dst
            .new_def(
                DefId {
                    id: parent,
                    ..Default::default()
                },
                pos,
            )
            .id;
        self.defs.insert(id, mapped);
        mapped
    }

    pub(crate) fn stat_id(&mut self, id: u32) -> u32 {
        if id == 0 {
            return 0;
        }
        if let Some(&mapped) = self.stats.get(&id) {
            return mapped;
        }
        let parent = grow_stack(|| self.stat_id(self.src.stats.def_parents[id as usize]));
        let mapped = self
            .dst
            .stats
            .def_parents
            .len()
            .try_into()
            .expect("too many scopes");
        self.dst.stats.def_parents.push(parent);
        self.stats.insert(id, mapped);
        mapped
    }

    pub(crate) fn comp_id(&mut self, id: u32) -> u32 {
        if id == 0 {
            return 0;
        }
        *self.comps.entry(id).or_insert_with(|| {
            self.dst.next_comp += 1;
            self.dst.next_comp
        })
    }
}
