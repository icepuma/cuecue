//! `export`, `vet`, `eval` and `def`.

use crate::input::{self, Env, LoadOpts};
use crate::output::{Format, Sink};
use crate::{EvalArgs, Fail, Result};

/// Flags the embedding API cannot honour yet.
fn reject_unsupported(a: &EvalArgs) -> Result<()> {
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
        schema: &a.schema,
        data,
        tags: &a.inject,
        tag_vars: EvalArgs::on(a.inject_vars),
        split: a.merge == Some(false),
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
        docs.push((label, l.ctx.export(v)?));
    }
    if sink.format == Format::Cue {
        let mut popts = cuecue::PrintOptions::default();
        popts.definitions = false;
        popts.docs = true;
        popts.indent = "\t".into();
        let mut texts: Vec<String> = Vec::new();
        for (_, v) in l.values.clone() {
            texts.push(l.ctx.print(v, &popts));
        }
        return sink.write(&sink.cue(&texts));
    }
    if EvalArgs::on(a.list) && !has_data(&a.args) {
        let all = docs.into_iter().map(|(_, e)| e).collect();
        docs = vec![(String::new(), cuecue::Exported::List(all))];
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
    o.split |= data;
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

pub(crate) fn eval(a: &EvalArgs, ignore: bool) -> Result<()> {
    reject_unsupported(a)?;
    if a.out.as_deref().is_some_and(|o| !o.starts_with("cue")) {
        // `eval --out json|yaml|...` writes data like `export`.
        return export(a);
    }
    let sink = Sink::new(
        Some("cue"),
        a.outfile.as_deref(),
        EvalArgs::on(a.force),
        false,
    )?;
    let all = EvalArgs::on(a.all);
    let mut popts = cuecue::PrintOptions::default();
    popts.hidden = all || EvalArgs::on(a.show_hidden);
    popts.optional = all || EvalArgs::on(a.show_optional);
    popts.attributes = EvalArgs::on(a.show_attributes);
    popts.definitions = !EvalArgs::on(a.concrete);
    popts.errors = ignore;
    let env = Env::new()?;
    let mut l = input::load(&env, &a.args, &opts(a))?;
    let n = a.expression.len();
    let mut out = String::new();
    for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
        if n > 1 {
            out.push_str("// ");
            out.push_str(&a.expression[i % n]);
            out.push('\n');
        } else if i > 0 && (n == 0 || i % n == 0) {
            out.push_str("// ---\n");
        }
        if !ignore {
            l.ctx.validate(v, EvalArgs::on(a.concrete))?;
        }
        out.push_str(&l.ctx.print(v, &popts));
    }
    sink.write(&out)
}

pub(crate) fn def(a: &EvalArgs) -> Result<()> {
    reject_unsupported(a)?;
    let sink = Sink::new(
        Some("cue"),
        a.outfile.as_deref(),
        EvalArgs::on(a.force),
        false,
    )?;
    let mut popts = cuecue::PrintOptions::default();
    popts.hidden = true;
    popts.optional = true;
    popts.attributes = true;
    popts.docs = true;
    popts.schema = true;
    popts.indent = "\t".into();
    let env = Env::new()?;
    let mut l = input::load(&env, &a.args, &opts(a))?;
    let mut texts = Vec::new();
    for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
        l.ctx.validate(v, false)?;
        // `-p` names the package; else each instance keeps its own clause and file comments.
        let head = match &a.package {
            Some(p) => format!("package {p}\n\n"),
            None => l.heads[i].clone(),
        };
        texts.push(head + &l.ctx.print(v, &popts));
    }
    sink.write(&sink.cue(&texts))
}
