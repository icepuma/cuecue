//! Loaded instances to the values a `cue` command works on (Go's `cmd/cue/cmd` `buildInstances`
//! with `orphans.go`): data files joined into packages, `-d` schemas, `-e` expressions.

use cuecue_load::{Instance, Loader};

use crate::context::{Context, DataOptions, Value};
use crate::error::Error;

/// How instances become values, like `cue`'s `-l`, `--list`, `--with-context`, `-d`, `-e`,
/// `-p` and `vet`'s per-document checks. The default builds each instance as is.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ArgOptions {
    /// Placement of data documents (`-l`, `--list`, `--with-context`).
    pub data: DataOptions,
    /// `-d`: expressions selecting the schema each data document is unified with.
    pub schema: Vec<String>,
    /// `-e`: expressions evaluated in each instance; none means the instance itself.
    pub exprs: Vec<String>,
    /// Each data document is its own value, unified with the schema (`vet`, `--merge=false`).
    pub split: bool,
    /// Data files must have a schema to be checked against (`vet`'s `vetFiles`).
    pub require_schema: bool,
    /// `-p` (without `--force`): data placed into a package of another name is an error.
    pub package: Option<String>,
    /// `-p`: the package clause of schemas converted from data files.
    pub schema_package: Option<String>,
}

impl ArgOptions {
    /// Check data placement options before loading any files.
    ///
    /// # Errors
    ///
    /// Returns the flag conflict reported by Go's `parsePlacementFlags`.
    pub fn validate_placement(
        placement: bool,
        with_context: bool,
        schema: bool,
    ) -> Result<(), Error> {
        // Go's `parsePlacementFlags`.
        if !placement {
            if with_context {
                return Err(Error::msg(
                    "flag \"with-context\" must be used with at least one of flag \"path\", \"list\", or \"files\"",
                ));
            }
        } else if schema {
            return Err(Error::msg(
                "cannot combine --schema flag with flag \"path\", \"list\", or \"files\"",
            ));
        }
        Ok(())
    }
}

/// One selected value.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Selected {
    /// The `-e` path it was looked up by (`cue` names it in messages), else empty.
    pub label: String,
    pub value: Value,
    /// The index of its instance in [`Built::instances`].
    pub instance: usize,
    /// The instance value it was selected from, where an `-e` value's references resolve.
    pub root: Value,
    /// The labels `-l` places the value under when no data files were placed (Go's
    /// `placeValue`); empty otherwise.
    pub placement: Vec<String>,
    /// Per placement label: written as an identifier (`-l '#A:'` places a definition) rather
    /// than computed as a string.
    pub placement_ident: Vec<bool>,
    /// The value is its instance's unified with the package named next to the files, so it
    /// is no instance's own value and has no package head (Go's `instanceIterator.value`).
    pub unified: bool,
}

/// Instances with orphaned data files placed, and the values selected from them.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Built {
    pub instances: Vec<Instance>,
    pub values: Vec<Selected>,
}

impl Context {
    /// Loads `cue`-style arguments ([`Loader::load_args`]: packages, CUE files, data files and
    /// `qualifier:` scopes) and builds them as `opts` says.
    pub fn load_instances(
        &mut self,
        loader: &Loader<'_>,
        args: &[String],
        opts: &ArgOptions,
    ) -> Result<Built, Error> {
        self.check_running()?;
        ArgOptions::validate_placement(
            !opts.data.path.is_empty() || opts.data.list,
            opts.data.with_context,
            !opts.schema.is_empty(),
        )?;
        let insts = loader
            .load_args(args)
            .map_err(|e| Error::msg(e.to_string()))?;
        self.build_instances(insts, opts)
    }

    /// Builds loaded instances as `opts` says. Data files named next to a package join it
    /// (Go's orphaned files).
    pub fn build_instances(
        &mut self,
        mut insts: Vec<Instance>,
        opts: &ArgOptions,
    ) -> Result<Built, Error> {
        self.check_running()?;
        // Files named on the command line go with at most one package: any of them for Go's
        // `buildInstances`, data files for `cue cmd`'s `mergeToolData`.
        if let Some(user) = insts.iter().find(|i| i.import_path.is_empty())
            && insts.len() > 2
            && (!opts.data.after_files || !user.data.is_empty())
        {
            return Err(Error::msg(format!(
                "too many packages defined ({}) in combination with files",
                insts.len() - 1
            )));
        }
        // Go's `buildInstances` with one package and CUE files named alongside it: the package
        // is the schema (`p.instance`), and what is output is the files' instance, with the
        // data placed in it, unified with the package (`instanceIterator.value`). Data that
        // is not merged is checked against the package alone (`streamingIterator`).
        let mut package = None;
        if insts.len() == 2
            && !opts.data.after_files
            && opts.schema.is_empty()
            && let Some(u) = insts.iter().position(|i| i.import_path.is_empty())
            && !insts[u].files.is_empty()
        {
            let p = insts.remove(1 - u);
            package = Some(self.build(&p)?);
        }
        if insts.len() > 1
            && let Some(i) = insts
                .iter()
                .position(|i| i.files.is_empty() && !i.data.is_empty())
        {
            let orphan = insts.remove(i);
            for inst in &mut insts {
                inst.data.extend(orphan.data.iter().cloned());
            }
        }
        // With data files, `-l` placed their documents instead.
        let place = !insts.iter().any(|i| !i.data.is_empty());
        for inst in &mut insts {
            self.interpret(inst, opts.schema_package.as_deref())?;
            // Go's schema is the package, or the CUE and schema files named next to the data.
            // A `-d` schema reports its own errors first.
            if opts.require_schema
                && opts.schema.is_empty()
                && inst.files.is_empty()
                && !inst.data.is_empty()
            {
                return Err(Error::msg("data files specified without a schema"));
            }
        }
        let mut values = Vec::new();
        for (n, inst) in insts.iter().enumerate() {
            let mut opts = opts.clone();
            if let Some(p) = package {
                opts.data.schema.get_or_insert(p);
                opts.data.after_files = true;
            }
            let opts = &opts;
            let vs = match package {
                Some(p) if opts.split && !inst.data.is_empty() => {
                    let docs = self.data(inst, &opts.data)?;
                    docs.into_iter().map(|d| self.unify(&[d, p])).collect()
                }
                Some(p) => {
                    let vs = self.instance_values(inst, opts)?;
                    vs.into_iter().map(|v| self.unify_at(v, p)).collect()
                }
                None => self.instance_values(inst, opts)?,
            };
            for v in vs {
                for (label, value) in self.expressions(v, &opts.exprs)? {
                    let (mut placement, mut placement_ident) = (Vec::new(), Vec::new());
                    if place {
                        for l in &opts.data.path {
                            for l in self.label(value, l)? {
                                placement.push(l.name);
                                placement_ident.push(l.ident);
                            }
                        }
                    }
                    values.push(Selected {
                        label,
                        value,
                        instance: n,
                        root: v,
                        placement,
                        placement_ident,
                        unified: package.is_some(),
                    });
                }
            }
        }
        Ok(Built {
            instances: insts,
            values,
        })
    }

    fn instance_values(&mut self, inst: &Instance, opts: &ArgOptions) -> Result<Vec<Value>, Error> {
        if let Some(p) = &opts.package
            && !inst.data.is_empty()
            && !inst.files.is_empty()
            && inst.package != "_"
            && inst.package != *p
        {
            return Err(Error::msg(format!(
                "\"package\" flag clashes with existing package name ({p} vs {})",
                inst.package
            )));
        }
        // Data alone that holds no documents (an empty JSON Lines file) is no value.
        if inst.files.is_empty() && !inst.data.is_empty() && self.data(inst, &opts.data)?.is_empty()
        {
            return Ok(Vec::new());
        }
        if !opts.schema.is_empty() && inst.data.is_empty() {
            return Err(Error::msg(if inst.files.is_empty() {
                "-d/--schema flag specified without a schema"
            } else {
                "-d/--schema flag requires non-CUE input files"
            }));
        }
        if inst.data.is_empty() || (opts.schema.is_empty() && !opts.split) {
            return Ok(vec![self.build_with(inst, &opts.data)?]);
        }
        let mut cue_only = inst.clone();
        cue_only.data.clear();
        let root = self.build(&cue_only)?;
        let schema = if opts.schema.is_empty() {
            root
        } else {
            if inst.files.is_empty() {
                return Err(Error::msg("-d/--schema flag specified without a schema"));
            }
            let mut ss = Vec::new();
            for d in &opts.schema {
                ss.push(self.compile_expr_as(root, d, "--schema")?);
            }
            self.unify(&ss)
        };
        let mut inst = inst.clone();
        if opts.split {
            // `cue` takes the documents of separate files in path order.
            inst.data.sort_by(|a, b| a.path.cmp(&b.path));
        }
        let mut data = opts.data.clone();
        data.schema = Some(schema);
        let docs = self.data(&inst, &data)?;
        // With `-d`, the documents are Go's orphaned values, each unified with the schema on
        // its own (`streamingIterator`). `cue` unifies the data with the schema
        // (`v.Unify(schema)`), in that order, which decides the order of conflict operands.
        Ok(if opts.split || !opts.schema.is_empty() {
            docs.into_iter().map(|d| self.unify(&[d, schema])).collect()
        } else {
            let mut all = docs;
            all.push(schema);
            vec![self.unify(&all)]
        })
    }

    /// The `-e` expressions evaluated in `v`, each with its label (the path, for a plain
    /// selector path that resolves, so errors keep it); no expressions means `v` itself.
    pub fn expressions(
        &mut self,
        v: Value,
        exprs: &[String],
    ) -> Result<Vec<(String, Value)>, Error> {
        if exprs.is_empty() {
            return Ok(vec![(String::new(), v)]);
        }
        let mut out = Vec::new();
        for e in exprs {
            // Go builds every expression (`BuildExpr`, `adt.Resolve`): a path that reads an
            // erroneous struct fails, as `x.a` does when `x` has a failing field.
            let x = self.compile_expr(v, e)?;
            let label = if is_path(e) && self.lookup(v, e).is_some() {
                e.clone()
            } else {
                String::new()
            };
            out.push((label, x));
        }
        Ok(out)
    }
}

/// Whether `e` is a plain selector path (`a.b.#c`), looked up rather than compiled.
fn is_path(e: &str) -> bool {
    !e.is_empty()
        && e.split('.').all(|p| {
            let p = p.trim_start_matches(['#', '_']);
            let mut cs = p.chars();
            cs.next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '$')
                && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                && !matches!(p, "true" | "false" | "null")
        })
}
