//! Validation of an evaluated value (Go's `adt.ValidateAll`, behind `cue.Value.Validate`).

use std::sync::Arc;

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::export::ExportError;
use crate::hash::FxMap;
use crate::ir::{ArcType, Pos};
use crate::kind::DefaultMode;
use crate::label::Label;
use crate::store::VertexId;
use crate::value::Value;

/// Options for Go CUE's `Value.Validate`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ValidateOptions {
    /// Require concrete data, including all required fields.
    pub concrete: bool,
    /// Require all required fields outside definitions, allowing constraints.
    pub final_data: bool,
    /// Reject cycles even in hidden fields and definitions.
    pub disallow_cycles: bool,
}

impl ValidateOptions {
    /// Select Go's `Concrete` option.
    pub fn concrete(concrete: bool) -> Self {
        Self {
            concrete,
            ..Self::default()
        }
    }
}

/// What is checked (Go's `ValidateConfig`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Config {
    /// Every value outside definitions must be concrete.
    pub concrete: bool,
    /// No required field may be left outside definitions.
    pub final_: bool,
    /// Cycles are errors.
    pub disallow_cycles: bool,
    /// Incomplete errors are reported even when `concrete` is not.
    pub report_incomplete: bool,
    /// Stop after the first error (Go's `Validate` rather than `ValidateAll`).
    pub first_only: bool,
}

/// How a structure-shared vertex was validated (Go's `sharedVisit`): a full visit also
/// performs the checks that only apply outside definitions, such as concreteness.
const PARTIAL_VISIT: u8 = 1;
const FULL_VISIT: u8 = 2;

struct Validator<'a> {
    cfg: Config,
    eng: &'a mut Engine,
    in_definition: u32,
    errs: Vec<ExportError>,
    /// The errors in `errs` (Go's `seen`).
    seen: Vec<Arc<Bottom>>,
    /// The references of the shared vertices on the path (Go's `sharedPositions`).
    shared: Vec<Pos>,
    /// How each structure-shared vertex was validated (Go's `visited`).
    visited: FxMap<VertexId, u8>,
    /// The path of the vertex being validated: one stack, pushed and popped per level, so a
    /// deep value does not copy its path at every level.
    path: Vec<Label>,
}

impl Engine {
    /// Every error of the evaluated value `v`, each with the path it occurred at (Go's
    /// `ValidateAll`).
    pub(crate) fn validate_all(&mut self, v: VertexId, cfg: Config) -> Vec<ExportError> {
        self.finalize(v);
        let path = self.path_of(v);
        let mut x = Validator {
            cfg,
            eng: self,
            in_definition: 0,
            errs: Vec::new(),
            seen: Vec::new(),
            shared: Vec::new(),
            visited: FxMap::default(),
            path,
        };
        x.validate(v);
        if let Some(errors) = x.eng.stopped_export(v) {
            return errors;
        }
        for e in &mut x.errs {
            x.eng.render_error(&mut e.err);
        }
        x.errs
    }
}

impl Validator<'_> {
    fn check_concrete(&self) -> bool {
        self.cfg.concrete && self.in_definition == 0
    }

    fn check_final(&self) -> bool {
        (self.cfg.concrete || self.cfg.final_) && self.in_definition == 0
    }

    /// Records `b` at the current path.
    fn add(&mut self, b: Arc<Bottom>) {
        self.push(b, false);
    }

    /// Records `b`, made by the check itself, at the current path.
    fn add_made(&mut self, b: Arc<Bottom>) {
        self.push(b, true);
    }

    fn push(&mut self, b: Arc<Bottom>, made: bool) {
        if self.seen.iter().any(|s| Arc::ptr_eq(s, &b)) {
            return;
        }
        self.seen.push(b.clone());
        self.errs.push(ExportError {
            path: self.path.clone(),
            err: b,
            made,
        });
    }

    fn validate(&mut self, v: VertexId) {
        let n = self.shared.len();
        if let Some(p) = self.eng.shared_position(v) {
            self.shared.push(p);
        }
        crate::engine::grow_stack(|| self.validate_inner(v));
        self.shared.truncate(n);
    }

    fn validate_inner(&mut self, v: VertexId) {
        self.eng.finalize(v);
        let w = self.eng.store.deref(v);
        if self.eng.check_finalized_size(w).is_err() {
            return;
        }
        if w != v {
            // Each dereferenced node is processed at most once per kind of visit, which
            // bounds the work and prevents cycles.
            let visit = if self.check_final() {
                FULL_VISIT
            } else {
                PARTIAL_VISIT
            };
            if self.visited.get(&w).is_some_and(|&s| s >= visit) {
                return;
            }
            self.visited.insert(w, visit);
        }
        let mut x = w;
        if let Some(b) = self.eng.store.v(w).err.clone() {
            match b.code {
                ErrCode::Cycle => {
                    if self.check_final() || self.cfg.disallow_cycles {
                        self.add(b);
                    }
                }
                ErrCode::Incomplete => {
                    if self.cfg.report_incomplete || self.check_concrete() {
                        self.add(b);
                    }
                }
                _ => self.add(b),
            }
            return;
        } else if self.check_concrete() {
            match self.concrete_default(w) {
                Ok(Some(d)) => x = d,
                Ok(None) => return,
                Err(b) => {
                    self.add_made(b.arc());
                    return;
                }
            }
        }
        for a in self.eng.store.v(x).arcs.clone() {
            let ax = self.eng.store.v(a);
            let (label, arc_type) = (ax.label, ax.arc_type);
            if self.cfg.first_only
                && !self.errs.is_empty()
                && !(arc_type == ArcType::Required && self.cfg.final_ && self.in_definition == 0)
            {
                break;
            }
            self.path.push(label);
            if arc_type == ArcType::Required && self.cfg.final_ && self.in_definition == 0 {
                let b = self.eng.required_not_present(a).at_all(&self.shared);
                self.add_made(b.arc());
            } else if arc_type == ArcType::Member {
                // Go's `IsRegular`: regular fields and list elements.
                let def = u32::from(!label.is_data());
                self.in_definition += def;
                self.validate(a);
                self.in_definition -= def;
            }
            self.path.pop();
        }
    }

    /// Go's `ConcreteDefault` checked with `IsConcrete`: the vertex whose arcs to validate
    /// (`None` for a scalar), or the incomplete error (Go's `NewIncompleteValueError`).
    fn concrete_default(&mut self, w: VertexId) -> Result<Option<VertexId>, Bottom> {
        let x = self.eng.store.v(w);
        if x.is_disjunction {
            let ds = x.disjuncts().to_vec();
            let defaults: Vec<_> = ds.iter().filter(|d| d.mode == DefaultMode::Is).collect();
            if defaults.len() == 1 {
                let value = &defaults[0].value;
                if self.eng.check_scalar_size(value).is_err() {
                    return Ok(None);
                }
                return match value.clone() {
                    Value::Vertex(d) => {
                        self.eng.finalize(d);
                        let d = self.eng.store.deref(d);
                        if self.eng.check_finalized_size(d).is_err() {
                            return Ok(None);
                        }
                        self.concrete_default(d)
                    }
                    v if v.is_concrete_scalar() => Ok(None),
                    v => {
                        let s = self.eng.fmt_value(&v);
                        Err(self.incomplete(&s, None))
                    }
                };
            }
            if defaults.len() > 1 {
                // The disjunction of the defaults, unmarked.
                let s: Vec<String> = defaults
                    .iter()
                    .map(|d| self.eng.fmt_value(&d.value))
                    .collect();
                let b = Bottom::incomplete(format!("incomplete value {}", s.join(" | ")))
                    .at_all(&self.eng.value_pos(w))
                    .at_all(&self.eng.default_conjunct_positions(w))
                    .at_all(&self.shared);
                return Err(b);
            }
            let s = self.eng.fmt_value(&Value::Vertex(w));
            return Err(self.incomplete(&s, Some(w)));
        }
        if x.is_list || x.is_struct {
            return Ok(Some(w));
        }
        let val = self.eng.value_of(w);
        let open = match &val {
            Value::Vertex(y) => *y == w,
            Value::Bottom(_) => false,
            v => !v.is_concrete_scalar(),
        };
        if open {
            let s = self.eng.fmt_value(&val);
            return Err(self.incomplete(&s, Some(w)));
        }
        // An embedded scalar's definitions and hidden fields are validated too.
        Ok(Some(w))
    }

    fn incomplete(&self, s: &str, w: Option<VertexId>) -> Bottom {
        let mut b = Bottom::incomplete(format!("incomplete value {s}"));
        if let Some(w) = w {
            b = b
                .at_all(&self.eng.value_pos(w))
                .at_all(&self.eng.incomplete_conjunct_positions(w))
                .at_all(&self.shared);
        }
        b
    }
}

impl Engine {
    /// Go's `IsFinal`: whether `v` can no longer become more specific, considering regular
    /// fields only.
    pub(crate) fn is_final(&mut self, v: &Value) -> bool {
        self.is_final_closed(v, false)
    }

    fn is_final_closed(&mut self, v: &Value, closed: bool) -> bool {
        match v {
            Value::Vertex(w) => {
                self.finalize(*w);
                let w = self.store.deref(*w);
                let x = self.store.v(w);
                let allowed = x.allowed();
                let closed = closed || (!allowed.is_empty() && allowed.iter().all(|g| !g.open));
                if let Some(e) = &x.err {
                    // Incomplete errors could be resolved by making a struct more specific.
                    return e.code != ErrCode::Incomplete && e.code != ErrCode::Cycle;
                }
                if x.is_disjunction {
                    return false;
                }
                if !(x.is_struct || x.is_list) {
                    let val = self.value_of(w);
                    return match val {
                        Value::Vertex(y) if y == w => false,
                        val => self.is_final_closed(&val, closed),
                    };
                }
                // If it is not closed, it can still become more specific.
                if !closed {
                    return false;
                }
                for a in x.arcs.clone() {
                    if !self.store.v(a).label.is_data() {
                        continue;
                    }
                    self.finalize(a);
                    let ax = self.store.v(self.store.deref(a));
                    if self.store.v(a).arc_type != ArcType::Member && ax.err.is_none() {
                        return false;
                    }
                    if !self.is_final_closed(&Value::Vertex(a), false) {
                        return false;
                    }
                }
                true
            }
            Value::Bottom(b) => b.code != ErrCode::Incomplete && b.code != ErrCode::Cycle,
            v => v.is_concrete_scalar(),
        }
    }
}
