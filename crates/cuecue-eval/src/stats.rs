//! Evaluation statistics: Go's `cue/stats.Counts`.

/// The counters of Go's `stats.Counts` (cue v0.18), in its field order. The engine counts
/// them at the points Go's evaluator does; see `engine/stats.rs`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// The evaluator version (`EvalVersion`): 3, Go's `evalv3`, once anything was counted.
    pub eval_version: i64,
    pub unifications: i64,
    pub disjuncts: i64,
    pub notifications: i64,
    pub conjuncts: i64,
    pub num_close_ids: i64,
    pub conjunct_infos: i64,
    pub max_conjunct_infos: i64,
    pub max_req_sets: i64,
    pub max_redirect: i64,
    pub generation_mismatch: i64,
    pub misaligned_conjunct: i64,
    pub misaligned_constraint: i64,
    pub skipped_notification: i64,
    pub resolve_dep: i64,
    pub order_edges: i64,
    pub freed: i64,
    pub reused: i64,
    pub allocs: i64,
    pub retained: i64,
}

/// Go's `internal.EvalV3`.
pub(crate) const EVAL_VERSION: i64 = 3;

impl Stats {
    /// Go's `Counts.Add`: sums the counters, keeps the maxima, and takes the evaluator
    /// version from the first counts added.
    pub fn add(&mut self, o: &Stats) {
        if self.eval_version == 0 {
            self.eval_version = o.eval_version;
        }
        self.unifications += o.unifications;
        self.conjuncts += o.conjuncts;
        self.disjuncts += o.disjuncts;
        self.notifications += o.notifications;
        self.generation_mismatch += o.generation_mismatch;
        self.misaligned_conjunct += o.misaligned_conjunct;
        self.misaligned_constraint += o.misaligned_constraint;
        self.skipped_notification += o.skipped_notification;
        self.num_close_ids += o.num_close_ids;
        self.conjunct_infos += o.conjunct_infos;
        self.max_conjunct_infos = self.max_conjunct_infos.max(o.max_conjunct_infos);
        self.max_req_sets = self.max_req_sets.max(o.max_req_sets);
        self.max_redirect = self.max_redirect.max(o.max_redirect);
        self.resolve_dep += o.resolve_dep;
        self.order_edges += o.order_edges;
        self.freed += o.freed;
        self.retained += o.retained;
        self.reused += o.reused;
        self.allocs += o.allocs;
    }

    /// The counters by their Go names, in Go's field order.
    pub fn fields(&self) -> [(&'static str, i64); 20] {
        [
            ("EvalVersion", self.eval_version),
            ("Unifications", self.unifications),
            ("Disjuncts", self.disjuncts),
            ("Notifications", self.notifications),
            ("Conjuncts", self.conjuncts),
            ("NumCloseIDs", self.num_close_ids),
            ("ConjunctInfos", self.conjunct_infos),
            ("MaxConjunctInfos", self.max_conjunct_infos),
            ("MaxReqSets", self.max_req_sets),
            ("MaxRedirect", self.max_redirect),
            ("GenerationMismatch", self.generation_mismatch),
            ("MisalignedConjunct", self.misaligned_conjunct),
            ("MisalignedConstraint", self.misaligned_constraint),
            ("SkippedNotification", self.skipped_notification),
            ("ResolveDep", self.resolve_dep),
            ("OrderEdges", self.order_edges),
            ("Freed", self.freed),
            ("Reused", self.reused),
            ("Allocs", self.allocs),
            ("Retained", self.retained),
        ]
    }
}
