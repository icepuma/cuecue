use crate::{Context, Error, Instance, Value};

impl Context {
    /// Build every instance independently in input order (Go's `Context.BuildInstances`).
    ///
    /// Each entry is the result of [`Context::build`] for the instance at that index.
    /// The second result contains all build diagnostics in order, or `None` if every
    /// instance built successfully. Evaluation conflicts stay in the resulting values.
    ///
    /// Use [`Context::build_instances`] for command-line file placement and merging.
    pub fn build_all(
        &mut self,
        instances: &[Instance],
    ) -> (Vec<Result<Value, Error>>, Option<Error>) {
        let mut results = Vec::with_capacity(instances.len());
        let mut combined = None;
        for instance in instances {
            let result = self.build(instance);
            if let Err(err) = &result {
                let error = combined.get_or_insert_with(|| Error {
                    diagnostics: Vec::new(),
                });
                error.diagnostics.extend_from_slice(&err.diagnostics);
            }
            results.push(result);
        }
        (results, combined)
    }
}
