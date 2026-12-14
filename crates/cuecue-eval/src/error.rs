//! Bottom values: evaluation errors with CUE-compatible messages and source positions.

use std::fmt;
use std::sync::Arc;

use crate::ir::Pos;
use crate::label::Label;

/// The class of an error (Go `adt.ErrorCode`). The order matters: when several errors combine,
/// the most severe code wins (`Eval` over `Incomplete`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ErrCode {
    /// A definite error: conflicts, invalid operations.
    Eval,
    /// An explicit `error()` call.
    User,
    /// A literal `_|_` participates in normal disjunction error selection.
    LegacyUser,
    /// An infinitely nested structure.
    StructuralCycle,
    /// Not enough information yet (non-concrete values, unresolved references in progress).
    Incomplete,
    /// A reference cycle that did not resolve.
    Cycle,
}

/// Go's cycle sentinel. Only this instance is temporary. A reported
/// cycle, even with the same code and text, is a distinct error.
pub(crate) static CYCLE_PLACEHOLDER: std::sync::LazyLock<Arc<Bottom>> =
    std::sync::LazyLock::new(|| {
        let mut cycle = Bottom::new(ErrCode::Cycle, "cycle error");
        cycle.path = Some(Vec::new());
        cycle.arc()
    });

/// An error value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bottom {
    pub code: ErrCode,
    pub msg: String,
    /// Positions of the conjuncts involved, in report order.
    pub pos: Vec<Pos>,
    /// The path at which the error was detected, if known (set when reporting).
    pub path: Option<Vec<Label>>,
    /// Errors folded into this one (e.g. every failed disjunct).
    pub children: Vec<Arc<Bottom>>,
    /// The first position is where the error is (Go's `Position()`), reported before the
    /// others; otherwise all positions are reported sorted.
    pub primary: bool,
    /// A source may be both the primary position and an input to a check.
    pub primary_is_input: bool,
    /// A field that closedness does not allow (Go's `Bottom.CloseCheck`).
    pub close_check: bool,
    /// A failed child was the first error returned by a composite value.
    pub(crate) child_error: bool,
    /// The requested path was absent. An existing field can also be bottom.
    pub not_exists: bool,
    /// Information that needs an enclosing call or a completed value.
    pub(crate) deferred: Option<Box<Deferred>>,
    /// For an error wrapping another (Go's `errors.Wrapf`): the length of its own text,
    /// which `msg` continues with `: ` and the wrapped message; 0 if it wraps nothing.
    pub wrap: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Deferred {
    /// Vertex whose missing field caused the error (Go's Bottom.Node).
    pub lookup_node: Option<crate::store::VertexId>,
    /// A read of an active disjunction stays cyclic until that choice finishes.
    pub disjunction: Option<crate::store::VertexId>,
    /// An operand read that requires a concrete scalar.
    pub concrete_cycle: bool,
    /// Resolver that can still supply the value for a field-set read.
    pub value_wait: Option<crate::store::VertexId>,
    /// The path in a function result, relative to the call site.
    pub relative: Option<Vec<Label>>,
    pub message: Option<Message>,
    pub suggestion: Option<String>,
}

/// An error interpolation can reorder, repeat or omit its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Message {
    pub start: usize,
    pub format: Vec<u8>,
    pub args: Vec<MessageArg>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MessageArg {
    Scalar(Vec<u8>),
    Node(String, MessageNode),
    Vertex(crate::store::VertexId),
    /// An evaluated scalar returned by close, with its source vertex.
    BaseValue {
        source: crate::store::VertexId,
        partial: bool,
    },
    /// The original elements of an and/or call, before simplification.
    Terms(crate::store::VertexId),
}

/// The node backing a compact message. Resolve its identity in the
/// current arena only when formatting, including after a graph transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessageNode {
    Expression(crate::ir::ExprId, &'static str),
    Vertex(crate::store::VertexId),
    Builtin(crate::builtin::FuncId),
}

impl Bottom {
    /// A unique replacement selector for a missing field, separate from the CUE message.
    pub fn suggestion(&self) -> Option<&str> {
        self.deferred.as_ref()?.suggestion.as_deref()
    }

    /// Go's error list prints the first message and the number of others.
    pub(crate) fn write_summary(&self, out: &mut String) {
        out.push_str(&self.msg);
        if !self.children.is_empty() {
            out.push_str(" (and ");
            out.push_str(&self.children.len().to_string());
            out.push_str(" more errors)");
        }
    }

    // The sentinel and its permanent copy have no field or source.
    pub(crate) fn is_unplaced_cycle(&self) -> bool {
        self.code == ErrCode::Cycle && self.path.as_deref() == Some(&[]) && self.pos.is_empty()
    }

    pub(crate) fn is_placeholder(self: &Arc<Self>) -> bool {
        Arc::ptr_eq(self, &CYCLE_PLACEHOLDER)
    }

    pub(crate) fn deferred(&mut self) -> &mut Deferred {
        self.deferred.get_or_insert_default()
    }

    /// Combining diagnostics creates a new Go Bottom without its Node.
    pub(crate) fn clear_lookup_node(&mut self) {
        if let Some(d) = &mut self.deferred {
            d.lookup_node = None;
        }
    }

    /// Go's `CombineErrors` creates a new bottom when a task returns
    /// the error that the operator context has already recorded. Its
    /// diagnostic survives, without the child, close or lookup flags.
    pub(crate) fn combined_with_self(&self) -> Arc<Self> {
        let mut err = self.clone();
        err.child_error = false;
        err.close_check = false;
        err.clear_lookup_node();
        err.arc()
    }

    pub(crate) fn take_relative(&mut self) -> Option<Vec<Label>> {
        self.deferred.as_mut()?.relative.take()
    }

    pub(crate) fn resolve_child_paths(&mut self, base: &[Label]) {
        for child in &mut self.children {
            if child.path.is_some()
                || child.deferred.as_ref().is_none_or(|d| d.relative.is_none())
                    && child.children.is_empty()
            {
                continue;
            }
            let child = Arc::make_mut(child);
            if let Some(rel) = child.take_relative() {
                let mut path = base.to_vec();
                path.extend_from_slice(&rel);
                child.path = Some(path);
            }
            child.resolve_child_paths(base);
        }
    }

    pub fn new(code: ErrCode, msg: impl Into<String>) -> Bottom {
        Bottom {
            code,
            msg: msg.into(),
            pos: Vec::new(),
            path: None,
            children: Vec::new(),
            primary: false,
            primary_is_input: false,
            close_check: false,
            child_error: false,
            not_exists: false,
            deferred: None,
            wrap: 0,
        }
    }

    /// This error wrapped in one with message `own` (Go's `errors.Wrapf`).
    #[must_use]
    pub fn wrapped(&self, own: &str) -> Bottom {
        let mut w = self.clone();
        w.prepend(own);
        w.wrap = u32::try_from(own.len()).unwrap_or(0);
        w
    }

    pub(crate) fn prepend(&mut self, own: &str) {
        self.msg = format!("{own}: {}", self.msg);
        if let Some(msg) = self.deferred.as_mut().and_then(|d| d.message.as_mut()) {
            msg.start += own.len() + 2;
        }
    }

    /// Go errors.Wrapf applies the wrapper to every member of an error list.
    pub(crate) fn wrapped_at(&self, own: &str, pos: Pos) -> Bottom {
        let mut w = self.wrapped(own).first_at(pos);
        // Interpolation and dynamic keys create a new Bottom at the reader.
        w.close_check = false;
        w.primary |= !pos.is_none();
        w.children = self
            .children
            .iter()
            .map(|b| b.wrapped_at(own, pos).arc())
            .collect();
        w
    }

    /// Go's one-element `errors.list` of this error: its message is the error's own
    /// (`list.Msg`), without what it wraps (a list does not unwrap).
    #[must_use]
    pub fn listed(&self) -> Bottom {
        let mut b = self.clone();
        b.clear_lookup_node();
        let n = std::mem::take(&mut b.wrap) as usize;
        if n > 0 {
            b.msg.truncate(n);
            if let Some(d) = &mut b.deferred {
                d.message = None;
            }
        }
        b
    }

    pub fn eval(msg: impl Into<String>) -> Bottom {
        Bottom::new(ErrCode::Eval, msg)
    }

    pub fn incomplete(msg: impl Into<String>) -> Bottom {
        Bottom::new(ErrCode::Incomplete, msg)
    }

    #[must_use]
    pub fn at(mut self, p: Pos) -> Bottom {
        if self.primary && self.pos.first() == Some(&p) {
            self.primary_is_input = true;
        }
        if !p.is_none() && !self.pos.contains(&p) {
            self.pos.push(p);
        }
        self
    }

    /// Puts `p` before the positions already there.
    #[must_use]
    pub fn first_at(mut self, p: Pos) -> Bottom {
        if !p.is_none() {
            if self.pos.first() != Some(&p) {
                self.primary_is_input = self.pos.contains(&p);
            }
            self.pos.retain(|&q| q != p);
            self.pos.insert(0, p);
        }
        self
    }

    /// Marks the first position as the primary one.
    #[must_use]
    pub fn primary(mut self) -> Bottom {
        self.primary = true;
        self
    }

    /// Marks the first position as the primary one, if there is one.
    #[must_use]
    pub fn primary_if_placed(self) -> Bottom {
        if self.pos.is_empty() {
            self
        } else {
            self.primary()
        }
    }

    #[must_use]
    pub fn at_all(mut self, ps: &[Pos]) -> Bottom {
        for &p in ps {
            self = self.at(p);
        }
        self
    }

    pub fn is_incomplete(&self) -> bool {
        matches!(self.code, ErrCode::Incomplete | ErrCode::Cycle)
    }

    pub fn arc(self) -> Arc<Bottom> {
        Arc::new(self)
    }
}

impl fmt::Display for Bottom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

/// Go's `CombineErrors` keeps both fatal errors, in code order. A more
/// definite error takes precedence over an incomplete one.
pub(crate) fn combine(a: Arc<Bottom>, b: Arc<Bottom>) -> Arc<Bottom> {
    let (a, b) = if a.code <= b.code { (a, b) } else { (b, a) };
    if a.code != b.code && b.is_incomplete() {
        return a;
    }
    if Arc::ptr_eq(&a, &b) || *a == *b || a.children.iter().any(|c| **c == *b) {
        return a;
    }
    let mut c = (*a).clone();
    c.child_error = false;
    c.clear_lookup_node();
    c.close_check |= b.close_check;
    c.children.push(b);
    c.arc()
}

/// Result alias used throughout the evaluator.
pub(crate) type EvalResult<T> = Result<T, Arc<Bottom>>;

/// Go's `errors.Sanitize`. The two sorts determine which input positions
/// survive duplicate messages. The key contains the primary position and
/// path, so only the message can differ within a group.
pub fn sanitize<T, K: Ord>(errors: &mut Vec<T>, key: impl Fn(&T) -> K, msg: impl Fn(&T) -> &str) {
    if errors.len() < 2 {
        return;
    }
    let mut keyed: Vec<_> = errors.drain(..).map(|e| (key(&e), e)).collect();
    crate::go_sort(&mut keyed, |a, b| a.0 < b.0);
    for group in keyed.chunk_by_mut(|a, b| a.0 == b.0) {
        crate::go_sort(group, |a, b| msg(&a.1) < msg(&b.1));
    }
    keyed.dedup_by(|a, b| a.0 == b.0 && msg(&a.1) == msg(&b.1));
    errors.extend(keyed.into_iter().map(|(_, e)| e));
}
