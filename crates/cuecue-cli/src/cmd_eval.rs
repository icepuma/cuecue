//! `export`, `vet`, `eval` and `def`.

use crate::input::{self, Env, Inputs, LoadOpts};
use crate::output::{Format, Sink};
use crate::{EvalArgs, Fail, Result};

/// Flags the embedding API cannot honour yet.
fn reject_unsupported(a: &EvalArgs) -> Result<()> {
    if !a.inject.is_empty() || EvalArgs::on(a.inject_vars) {
        return Err(Fail::unsupported("tag injection (-t/-T)"));
    }
    if !a.path.is_empty() || EvalArgs::on(a.with_context) {
        return Err(Fail::unsupported("placing data with -l/--with-context"));
    }
    if a.schema.len() > 1 {
        return Err(Fail::unsupported("several -d schemas"));
    }
    if a.merge == Some(false) {
        return Err(Fail::unsupported("--merge=false"));
    }
    Ok(())
}

fn opts(a: &EvalArgs) -> LoadOpts<'_> {
    LoadOpts {
        exprs: &a.expression,
        schema: a.schema.first().map(String::as_str),
        list: EvalArgs::on(a.list),
        doc: None,
    }
}

pub(crate) fn export(a: &EvalArgs) -> Result<()> {
    reject_unsupported(a)?;
    let mut sink = Sink::new(
        a.out.as_deref(),
        a.outfile.as_deref(),
        EvalArgs::on(a.force),
        EvalArgs::on(a.escape),
    )?;
    sink.package.clone_from(&a.package);
    let env = Env::new()?;
    let inp = input::classify(&env, &a.args)?;
    let mut l = input::load(env, &inp, &opts(a))?;
    let mut docs = Vec::new();
    for (label, v) in l.values.clone() {
        match l.ctx.export_json(v) {
            Ok(j) => docs.push((label, j)),
            Err(e) => return Err(l.error(e)),
        }
    }
    if EvalArgs::on(a.list) && inp.data.is_empty() {
        let joined = docs
            .iter()
            .map(|(_, j)| j.as_str())
            .collect::<Vec<_>>()
            .join(",");
        docs = vec![(String::new(), format!("[{joined}]"))];
    }
    sink.write(&sink.encode(&docs)?)
}

/// Messages of errors that only mean "not concrete yet".
// ponytail: classifies by message text; use a diagnostic kind once `cuecue::Error` has one.
fn incomplete(d: &cuecue::Diagnostic) -> bool {
    d.msg.starts_with("incomplete value")
        || d.msg.starts_with("non-concrete value")
        || d.msg.contains("undefined field")
        || d.msg.starts_with("cannot reference optional field")
        || d.msg.starts_with("invalid non-concrete")
        || d.msg.starts_with("unresolved disjunction")
        || d.msg == "field is required but not present"
}

pub(crate) fn vet(a: &EvalArgs) -> Result<()> {
    reject_unsupported(a)?;
    if !a.expression.is_empty() {
        return Err(Fail::new("unknown shorthand flag: 'e' in -e"));
    }
    let env = Env::new()?;
    let inp = input::classify(&env, &a.args)?;
    if inp.data.is_empty() {
        return vet_one(a, env, &inp, &opts(a), a.concrete);
    }
    // Every data document is validated on its own; errors of all of them are reported.
    let mut errs = Vec::new();
    for (f, d) in inp.data.iter().enumerate() {
        let n = d.decode()?.documents().len();
        for k in 0..n {
            let mut o = opts(a);
            o.doc = Some((f, k));
            let env = Env::new()?;
            if let Err(e) = vet_one(a, env, &inp, &o, Some(a.concrete.unwrap_or(true))) {
                errs.push(e.msg);
            }
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(Fail::new(errs.join("\n")))
    }
}

fn vet_one(
    a: &EvalArgs,
    env: Env,
    inp: &Inputs,
    o: &LoadOpts<'_>,
    concrete: Option<bool>,
) -> Result<()> {
    let _ = a;
    let mut l = input::load(env, inp, o)?;
    let mut all = cuecue::Error {
        diagnostics: Vec::new(),
    };
    for (_, v) in l.values.clone() {
        if let Err(e) = l.ctx.export_json(v) {
            all.diagnostics.extend(e.diagnostics);
        }
    }
    if all.diagnostics.is_empty() {
        return Ok(());
    }
    if concrete == Some(true) {
        return Err(l.error(all));
    }
    let (inc, real): (Vec<_>, Vec<_>) = all.diagnostics.into_iter().partition(incomplete);
    if !real.is_empty() {
        return Err(l.error(cuecue::Error { diagnostics: real }));
    }
    if concrete.is_none() && !inc.is_empty() {
        return Err(Fail::new(
            "some instances are incomplete; use the -c flag to show errors or -c=false to allow incomplete instances",
        ));
    }
    Ok(())
}

pub(crate) fn eval(a: &EvalArgs) -> Result<()> {
    reject_unsupported(a)?;
    let sink = Sink::new(
        a.out.as_deref(),
        a.outfile.as_deref(),
        EvalArgs::on(a.force),
        false,
    )?;
    if sink.format != Format::Json && sink.format != Format::Cue || a.out.is_some() {
        // `eval --out json|yaml` is `export` without the concreteness requirement.
        return Err(Fail::unsupported("eval --out"));
    }
    Err(Fail::unsupported(
        "eval (printing values as CUE needs a Value printer in the cuecue API)",
    ))
}

pub(crate) fn def(a: &EvalArgs) -> Result<()> {
    reject_unsupported(a)?;
    Err(Fail::unsupported(
        "def (printing definitions needs a Value printer in the cuecue API)",
    ))
}
