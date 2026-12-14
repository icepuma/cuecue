//! Reuse of evaluated fields between builds of a loaded package.

use super::{Context, Error, Instance, Value};
use cuecue_eval::FieldReads;
use cuecue_syntax::Decl;

/// An evaluated package and the field reads observed while evaluating it.
/// Keep this handle for the next edit. Earlier values remain usable in their context.
#[derive(Debug)]
pub struct IncrementalBuild {
    value: Value,
    reads: FieldReads,
    imports: super::ImportCache,
    limits_revision: u64,
    imported_lets: u32,
    reused: Vec<String>,
}

impl IncrementalBuild {
    /// The package value, including any evaluation diagnostics.
    pub fn value(&self) -> Value {
        self.value
    }

    /// Top-level selectors with at least one result reused from the previous build.
    pub fn reused_fields(&self) -> &[String] {
        &self.reused
    }
}

impl Context {
    /// Build and evaluate an instance, recording dependencies for the next edit.
    /// Pass the last result as `previous`. A different context starts a fresh build.
    /// Changes to package scope or imports require new name resolution. Reuse includes
    /// scalar leaves in static containers and individual terms of constrained
    /// fields. Dynamic keys run on each build. A change to a key invalidates
    /// the old and new labels and their readers.
    /// As with [`Context::build`], inspect the value to get evaluation errors.
    pub fn build_incremental(
        &mut self,
        instance: &Instance,
        previous: Option<&IncrementalBuild>,
    ) -> Result<IncrementalBuild, Error> {
        self.check_running()?;
        let prior = previous
            .filter(|old| {
                old.value.context_id() == self.id && old.limits_revision == self.limits_revision
            })
            .and_then(|old| {
                let (id, _) = self.rt.root_package(old.value.vertex(self.id))?;
                let input = self.sources().instances.get(&id)?;
                (old.imports.keys().all(|key| key.dir == self.dir) && same_imports(input, instance))
                    .then(|| (old, std::sync::Arc::clone(input)))
            });
        // A fresh configuration numbers let declarations in compilation order.
        // Reuse the import prefix only when that entire graph is unchanged.
        let (imports, prefix) = prior.as_ref().map_or_else(Default::default, |(old, _)| {
            (std::sync::Arc::clone(&old.imports), old.imported_lets)
        });
        let cache = std::mem::replace(&mut self.pkgs, imports);
        self.rt.begin_configuration(prefix);
        let result = self.build(instance);
        let imports = std::mem::replace(&mut self.pkgs, cache);
        let value = result?;
        let root = value.vertex(self.id);
        self.rt.begin_field_tracking(root);
        if let Some((old, input)) = prior
            && let Some(changes) = changed_fields(&input, instance)
        {
            self.rt
                .reuse_declarations(old.value.vertex(self.id), root, &old.reads, &changes);
        }
        self.rt.finalize(root);
        let reads = self
            .rt
            .finish_field_tracking()
            .ok_or_else(|| Error::msg("field dependency recording interrupted"))?;
        let mut reused: Vec<_> = reads
            .reused_fields()
            .map(|label| self.rt.label_selector(label))
            .collect();
        reused.sort();
        Ok(IncrementalBuild {
            value,
            reads,
            imports,
            imported_lets: self.imported_lets,
            limits_revision: self.limits_revision,
            reused,
        })
    }
}

// Compare declarations in file order. A field may have several conjuncts.
// A changed set of names can shadow builtins, even in otherwise identical fields.
fn changed_fields(old: &Instance, new: &Instance) -> Option<Vec<bool>> {
    if old.package_id() != new.package_id()
        || old.package != new.package
        || old.dir != new.dir
        || old.language_version != new.language_version
        || old.files.len() != new.files.len()
        || !old.data.is_empty()
        || !new.data.is_empty()
        || !old.embeds.is_empty()
        || !new.embeds.is_empty()
    {
        return None;
    }
    let mut changes = Vec::new();
    for (old_file, new_file) in old.files.iter().zip(&new.files) {
        if old_file.path != new_file.path
            || old_file.origin != new_file.origin
            || old_file.language_version != new_file.language_version
            || old_file.imports != new_file.imports
            || old_file.injections != new_file.injections
        {
            return None;
        }
        let (old_ast, new_ast) = (&old_file.parsed.ast, &new_file.parsed.ast);
        let (left, right) = (&old_ast[old_ast.file.decls], &new_ast[new_ast.file.decls]);
        if left.len() != right.len() {
            return None;
        }
        let (mut old_end, mut new_end) = (0, 0);
        for (one, two) in left.iter().zip(right) {
            let (prior, current) = match (one, two) {
                (Decl::Field(a), Decl::Field(b)) => (a.value, b.value),
                (Decl::Let { expr: a, .. }, Decl::Let { expr: b, .. })
                | (Decl::Comprehension(a), Decl::Comprehension(b)) => (*a, *b),
                // Attributes remain part of the next header or the file suffix.
                (Decl::Attribute(_), Decl::Attribute(_)) => continue,
                _ => return None,
            };
            // Keep the entire header, including aliases and dynamic keys.
            // A name change can shadow a builtin in an unchanged expression.
            if old_file
                .src
                .get(old_end..old_ast[prior].span.start as usize)?
                != new_file
                    .src
                    .get(new_end..new_ast[current].span.start as usize)?
            {
                return None;
            }
            let (a, b) = (old_ast.decl_span(one), new_ast.decl_span(two));
            changes.push(a.text(&old_file.src) != b.text(&new_file.src));
            old_end = a.end as usize;
            new_end = b.end as usize;
        }
        if old_file.src.get(old_end..)? != new_file.src.get(new_end..)? {
            return None;
        }
    }
    Some(changes)
}

fn same_imports(old: &Instance, new: &Instance) -> bool {
    if old.imports.len() != new.imports.len()
        || !old
            .files
            .iter()
            .flat_map(|f| &f.imports)
            .eq(new.files.iter().flat_map(|f| &f.imports))
    {
        return false;
    }
    let before = old.import_fingerprints();
    let after = new.import_fingerprints();
    old.imports
        .iter()
        .zip(&new.imports)
        .all(|((a, dep), (b, next))| a == b && before.get(dep) == after.get(next))
}
