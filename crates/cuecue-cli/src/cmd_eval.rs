//! `export`, `vet`, `eval` and `def`.

use std::fmt::Write as _;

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
    let mut l = load(&env, a)?;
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
    let mut l = load(&env, a)?;
    let n = a.expression.len();
    let mut out = String::new();
    // Converted schemas are their own package, named by -p.
    if let (Some(p), true) = (&a.package, l.heads.iter().any(|h| h == SCHEMA)) {
        let _ = write!(out, "package {p}\n\n");
    }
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
    if let Some(target) = schema_target(a) {
        return def_generate(a, &target);
    }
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
    if let Some(schemas) = crate::cmd_import::schema_inputs(a)? {
        return def_schemas(a, &sink, &popts, &schemas);
    }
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

/// `def` of JSON Schema and `OpenAPI` inputs: the converted files unified, under their
/// comments and package clause.
fn def_schemas(
    a: &EvalArgs,
    sink: &Sink,
    popts: &cuecue::PrintOptions,
    schemas: &[crate::cmd_import::SchemaInput],
) -> Result<()> {
    let env = Env::new()?;
    let mut ctx = cuecue::Context::new();
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    let (mut docs, mut package, mut vs) = (Vec::new(), None, Vec::new());
    let mut openapi = false;
    for s in schemas {
        // The leading comments and package clause are printed here; the rest compiles.
        let mut doc = String::new();
        let mut body = String::new();
        let mut leading = true;
        for line in s.text.lines() {
            if leading && line.starts_with("//") {
                doc.push_str(line);
                doc.push('\n');
            } else if leading && let Some(p) = line.strip_prefix("package ") {
                package = Some(p.to_owned());
            } else {
                if !line.is_empty() {
                    leading = false;
                }
                body.push_str(line);
                body.push('\n');
            }
        }
        if !doc.is_empty() {
            docs.push(doc);
        }
        openapi |= s.openapi;
        vs.push(ctx.compile_source(&s.display, &body)?);
    }
    let v = ctx.unify(&vs);
    ctx.validate(v, false)?;
    let package = a.package.clone().or(package);
    // A JSON Schema title is a file comment; an `OpenAPI` one is the package's doc comment,
    // gone without a package.
    let mut head = if openapi && package.is_none() {
        String::new()
    } else {
        docs.join("//\n")
    };
    let body = ctx.print(v, popts);
    // Before a package clause or imports the comment stands alone; else it documents the
    // first field.
    if !head.is_empty() && !openapi && (package.is_some() || body.starts_with("import")) {
        head.push('\n');
    }
    if let Some(p) = package {
        let _ = write!(head, "package {p}\n\n");
    }
    sink.write(&sink.cue(&[head + &body]))
}

/// `def --out jsonschema|openapi[+json|yaml|cue]` or `-o openapi[+…]:file`: the schema kind,
/// its encoding and the output file.
struct SchemaTarget {
    openapi: bool,
    enc: String,
    outfile: Option<String>,
}

fn schema_target(a: &EvalArgs) -> Option<SchemaTarget> {
    let parse = |q: &str| {
        let mut parts = q.split('+');
        let openapi = match parts.next()? {
            "jsonschema" => false,
            "openapi" => true,
            _ => return None,
        };
        let enc = parts.next().unwrap_or("json").to_owned();
        Some((openapi, enc))
    };
    if let Some((openapi, enc)) = a.out.as_deref().and_then(parse) {
        return Some(SchemaTarget {
            openapi,
            enc,
            outfile: a.outfile.clone(),
        });
    }
    let (q, file) = a.outfile.as_deref()?.split_once(':')?;
    let (openapi, enc) = parse(q)?;
    Some(SchemaTarget {
        openapi,
        enc,
        outfile: Some(file.to_owned()),
    })
}

/// Generates a JSON Schema or `OpenAPI` document from the instance and writes it in the
/// target encoding.
fn def_generate(a: &EvalArgs, t: &SchemaTarget) -> Result<()> {
    use cuecue_schema::{cue::CueValue, generate, openapi};
    let sink = Sink::new(
        Some(&t.enc),
        t.outfile.as_deref(),
        EvalArgs::on(a.force),
        false,
    )?;
    let env = Env::new()?;
    let loaded = input::load(&env, &a.args, &opts(a))?;
    let Some(&(_, root)) = loaded.values.first() else {
        return Ok(());
    };
    let ctx = std::cell::RefCell::new(loaded.ctx);
    let cv = CueValue::new(&ctx, root, root);
    let text = if t.openapi {
        openapi::generate(&cv, &openapi::GenConfig::default())
    } else {
        generate::generate(&cv, &generate::GenerateConfig::default())
    }
    .map_err(Fail::new)?;
    // The generated document is CUE (JSON for `OpenAPI`): evaluate it and encode it.
    let mut out = cuecue::Context::new();
    let doc = out.compile_source("-", &text)?;
    if sink.format == Format::Cue {
        let mut popts = cuecue::PrintOptions::default();
        popts.definitions = false;
        popts.indent = "\t".into();
        return sink.write(&sink.cue(&[out.print(doc, &popts)]));
    }
    let exported = out.export(doc)?;
    sink.write(&sink.encode(&[(String::new(), exported)])?)
}

/// The `heads` marker of values converted from JSON Schema or `OpenAPI` inputs.
const SCHEMA: &str = "\0schema";

/// Loads the arguments: JSON Schema and `OpenAPI` inputs converted and unified, else
/// [`input::load`].
fn load(env: &Env, a: &EvalArgs) -> Result<input::Loaded> {
    let Some(schemas) = crate::cmd_import::schema_inputs(a)? else {
        return input::load(env, &a.args, &opts(a));
    };
    let mut ctx = cuecue::Context::new();
    ctx.set_dir(&env.cwd, Some(&env.root.display().to_string()));
    let mut vs = Vec::new();
    for s in &schemas {
        vs.push(ctx.compile_source(&s.display, &s.text)?);
    }
    let v = ctx.unify(&vs);
    let mut l = input::Loaded {
        ctx,
        values: Vec::new(),
        heads: Vec::new(),
    };
    if a.expression.is_empty() {
        l.values.push((String::new(), v));
    }
    for e in &a.expression {
        let x = match input::is_path(e).then(|| l.ctx.lookup(v, e)).flatten() {
            Some(x) => (e.clone(), x),
            None => (String::new(), l.ctx.compile_expr(v, e)?),
        };
        l.values.push(x);
    }
    l.heads = vec![SCHEMA.to_owned(); l.values.len()];
    Ok(l)
}
