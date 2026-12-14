//! Immutable CUE values for concurrent readers.

use crate::{Context, Kind, Literal, Selector, Value};
use std::sync::Arc;

/// A finalized value that owns its graph independently of the original context.
/// Cloning the handle shares the snapshot. Its read methods require no locks.
/// Use [`Self::thaw`] to evaluate further constraints in a worker's own context.
#[derive(Clone, Debug)]
pub struct FrozenValue(Arc<Snapshot>);

#[derive(Debug)]
struct Snapshot {
    context: Context,
    value: Value,
    kind: Kind,
    literal: Option<Literal>,
}

impl Context {
    /// Finalize a value and copy its reachable graph into an immutable snapshot.
    /// This preserves CUE constraints, defaults, references, errors and source locations.
    /// The original context can be dropped after this call.
    ///
    /// # Panics
    /// If `value` belongs to a different context.
    ///
    /// ```
    /// let mut ctx = cuecue::Context::new();
    /// let schema = ctx.compile_str("schema.cue", "port: int & >0").unwrap();
    /// let frozen = ctx.freeze(schema);
    /// drop(ctx);
    /// let mut worker = cuecue::Context::new();
    /// let schema = frozen.thaw(&mut worker);
    /// let data = worker.compile_str("data.cue", "port: 8080").unwrap();
    /// let result = worker.unify(&[schema, data]);
    /// assert_eq!(worker.export_json(result).unwrap(), r#"{"port":8080}"#);
    /// ```
    pub fn freeze(&mut self, value: Value) -> FrozenValue {
        self.rt.finalize(value.vertex(self.id));
        let mut context = self.fresh();
        let value = context.import_value(self, value);
        FrozenValue::new(context, value)
    }

    /// Build a loaded package in its own arena. The last snapshot owner
    /// releases the arena. The calling context retains no files or values
    /// from this build. As with [`Context::fresh`], each job inherits the
    /// host settings and starts with an independent cancellation token.
    ///
    /// # Errors
    /// Returns compilation diagnostics or a host budget error. The snapshot
    /// retains CUE evaluation errors and incomplete constraints.
    pub fn build_frozen(&self, instance: &crate::Instance) -> Result<FrozenValue, crate::Error> {
        let mut job = self.fresh();
        let value = job.build(instance)?;
        job.rt.finalize(value.vertex(job.id));
        let frozen = FrozenValue::new(job, value);
        if let Some(reason) = frozen.0.context.stop_reason() {
            return Err(crate::Error::msg(reason));
        }
        Ok(frozen)
    }
}

impl FrozenValue {
    fn new(mut context: Context, value: Value) -> Self {
        // Select a default for scalar inspection once, before publishing the graph.
        let kind = context.kind(value);
        let literal = context.literal(value);
        FrozenValue(Arc::new(Snapshot {
            context,
            value,
            kind,
            literal,
        }))
    }

    /// The concrete kind before default selection, as in [`Context::kind`].
    pub fn kind(&self) -> Kind {
        self.0.kind
    }

    /// The concrete scalar after default selection, as in [`Context::literal`].
    pub fn literal(&self) -> Option<&Literal> {
        self.0.literal.as_ref()
    }

    /// The original path, including any selection through a shared value.
    pub fn path(&self) -> Vec<Selector<'_>> {
        self.0.context.path(self.0.value)
    }

    /// The documentation of this field.
    pub fn doc(&self) -> Option<String> {
        self.0.context.doc(self.0.value)
    }

    /// Distinct field documentation groups in declaration order.
    pub fn doc_groups(&self) -> Vec<String> {
        self.0.context.doc_groups(self.0.value)
    }

    /// The body of the field attribute with the given name.
    pub fn attribute(&self, name: &str) -> Option<String> {
        self.0.context.attribute(self.0.value, name)
    }

    /// Import the graph into `destination`. Other readers retain their original value.
    pub fn thaw(&self, destination: &mut Context) -> Value {
        destination.import_value(&self.0.context, self.0.value)
    }
}
