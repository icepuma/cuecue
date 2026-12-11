//! Finalization: evaluating a vertex and all its regular arcs, recursively.

use crate::engine::Engine;
use crate::ir::ArcType;
use crate::store::{Status, VertexId};

impl Engine {
    /// Fully evaluates `v`: expands it and finalizes every member arc. Optional and required
    /// field constraints are left unevaluated (they are only evaluated when looked up).
    pub(crate) fn finalize(&mut self, v: VertexId) {
        self.expand(v);
        let v = self.store.deref(v);
        if self.store.v(v).status >= Status::Finalizing {
            return;
        }
        if self.enter().is_err() {
            return;
        }
        self.store.vm(v).status = Status::Finalizing;
        let arcs = self.store.v(v).arcs.clone();
        for a in arcs {
            if self.store.v(a).arc_type == ArcType::Member {
                self.finalize(a);
            }
        }
        self.store.vm(v).status = Status::Final;
        self.leave();
    }
}
