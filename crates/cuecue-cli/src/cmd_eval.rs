//! `export`, `vet`, `eval` and `def`.

use crate::input::{self, Env, LoadOpts};
use crate::output::{Format, Sink};
use crate::{EvalArgs, Fail, Result};

/// Flags the embedding API cannot honour yet.
fn reject_unsupported(a: &EvalArgs) -> Result<()> {
    if a.schema.len() > 1 {
        return Err(Fail::unsupported("several -d schemas"));
    }
    if a.merge == Some(false) {
        return Err(Fail::unsupported("--merge=false"));
    }
    if EvalArgs::on(a.with_context) && a.path.is_empty() && !EvalArgs::on(a.list) {
        return Err(Fail::new(
            "flag \"with-context\" must be used with at least one of flag \"path\", \"list\", or \"files\"",
        ));
    }
    Ok(())
}

fn opts(a: &EvalArgs) -> LoadOpts<'_> {
    let mut data = cuecue::DataOptions::default();
    data.path.clone_from(&a.path);
    data.with_context = EvalArgs::on(a.with_context);
    data.list = EvalArgs::on(a.list);
    LoadOpts {
        exprs: &a.expression,
        schema: a.schema.first().map(String::as_str),
        data,
        tags: &a.inject,
        tag_vars: EvalArgs::on(a.inject_vars),
        split: false,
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
    let mut l = input::load(&env, &a.args, &opts(a))?;
    let mut docs = Vec::new();
    for (label, v) in l.values.clone() {
        docs.push((label, l.ctx.export_json(v)?));
    }
    if EvalArgs::on(a.list) && !has_data(&a.args) {
        let joined = docs
            .iter()
            .map(|(_, j)| j.as_str())
            .collect::<Vec<_>>()
            .join(",");
        docs = vec![(String::new(), format!("[{joined}]"))];
    }
    sink.write(&sink.encode(&docs)?)
}

/// Whether the arguments name data files (`--list` then lists their documents).
fn has_data(args: &[String]) -> bool {
    args.iter().any(|a| {
        a.ends_with(':')
            || [
                ".json", ".jsonl", ".ldjson", ".ndjson", ".yaml", ".yml", ".toml",
            ]
            .iter()
            .any(|e| a.ends_with(e))
    })
}

pub(crate) fn vet(a: &EvalArgs) -> Result<()> {
    reject_unsupported(a)?;
    if !a.expression.is_empty() {
        return Err(Fail::new("unknown shorthand flag: 'e' in -e"));
    }
    let env = Env::new()?;
    let data = has_data(&a.args);
    let mut o = opts(a);
    // Every data document is validated on its own; errors of all of them are reported.
    o.split = data;
    let mut l = input::load(&env, &a.args, &o)?;
    let concrete = if data {
        Some(a.concrete.unwrap_or(true))
    } else {
        a.concrete
    };
    let mut errs = Vec::new();
    for (_, v) in l.values.clone() {
        if let Err(e) = l.ctx.export_json(v) {
            errs.push(e);
        }
    }
    let mut msgs = Vec::new();
    let mut incomplete = false;
    for e in errs {
        if concrete == Some(true) {
            msgs.push(e.to_string());
            continue;
        }
        let (inc, real): (Vec<_>, Vec<_>) = e.diagnostics.into_iter().partition(|d| d.incomplete);
        incomplete |= !inc.is_empty();
        if !real.is_empty() {
            msgs.push(cuecue::Error { diagnostics: real }.to_string());
        }
    }
    if !msgs.is_empty() {
        return Err(Fail::new(msgs.join("\n")));
    }
    if concrete.is_none() && incomplete {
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
