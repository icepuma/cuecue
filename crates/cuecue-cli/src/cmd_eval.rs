//! `export`, `vet`, `eval` and `def`.

use std::fmt::Write as _;

use crate::input::{self, Env, LoadOpts};
use crate::output::{Format, Sink};
use crate::{EvalArgs, Fail, InjectionArgs, InputArgs, RenderArgs, Result, on};

fn validate_placement(a: &InputArgs) -> Result<()> {
    cuecue::ArgOptions::validate_placement(
        !a.path.is_empty() || on(a.list),
        on(a.with_context),
        !a.schema.is_empty(),
    )?;
    Ok(())
}

fn opts<'a>(a: &'a RenderArgs, mode: &'static str) -> LoadOpts<'a> {
    let mut opts = input_opts(&a.input, &a.injection, mode);
    opts.build.exprs.clone_from(&a.expression);
    if on(a.force) {
        opts.build.package = None;
    }
    opts
}

fn input_opts<'a>(
    a: &'a InputArgs,
    injection: &'a InjectionArgs,
    mode: &'static str,
) -> LoadOpts<'a> {
    let mut data = cuecue::DataOptions::default();
    data.path.clone_from(&a.path);
    data.with_context = on(a.with_context);
    data.list = on(a.list);
    let mut build = cuecue::ArgOptions::default();
    build.data = data;
    build.schema.clone_from(&a.schema);
    build.split = a.merge == Some(false);
    build.package.clone_from(&a.package);
    build.schema_package.clone_from(&a.package);
    LoadOpts {
        build,
        file_mode: Some(mode),
        tags: &injection.inject,
        tag_vars: on(injection.inject_vars),
        proto: (&a.proto_path, a.package.as_deref()),
        tools: false,
        language_version: a.language_version.as_deref(),
        ..LoadOpts::default()
    }
}

fn output(a: &RenderArgs, mode: &str, escape: bool) -> Result<Sink> {
    validate_placement(&a.input)?;
    Sink::new(
        a.out.as_deref(),
        a.outfile.as_deref(),
        on(a.force),
        escape,
        mode,
    )
}

pub(crate) fn export(a: &RenderArgs, escape: bool) -> Result<()> {
    export_as(a, "export", output(a, "export", escape)?)
}

/// Encode data values. Only eval continues after an individual value fails.
fn export_as(a: &RenderArgs, mode: &'static str, mut sink: Sink) -> Result<()> {
    if sink.interpretation.is_some() {
        return def_generate(a, &sink, mode);
    }
    let per_value = mode == "eval";
    sink.package.clone_from(&a.input.package);
    let env = Env::new()?;
    let mut l = input::load(&env, &a.input.args, &opts(a, mode))?;
    let mut docs = Vec::new();
    let mut kept = Vec::new();
    let mut failed = false;
    // Go's runExport stops at the first value that fails, once the values before it are
    // encoded: those reach stdout, an output file is not written.
    let mut hard = None;
    let mut done = l.values.len();
    for (i, (label, v)) in l.values.clone().into_iter().enumerate() {
        let result = match sink.format {
            Format::Json => l.ctx.export_json_data(v),
            Format::Yaml => l.ctx.export_yaml_data(v),
            _ => l.ctx.export(v),
        };
        let mut e = match result {
            Ok(e) => e,
            Err(e) if per_value => {
                let mut msg = String::new();
                if !l.ids[i].is_empty() {
                    let _ = writeln!(msg, "// {}", l.ids[i]);
                }
                let _ = writeln!(msg, "{}", Fail::from(e).msg);
                let _ = std::io::Write::write_all(&mut std::io::stderr(), msg.as_bytes());
                failed = true;
                continue;
            }
            Err(e) if i == 0 => return Err(e.into()),
            Err(e) => {
                hard = Some(Fail::from(e));
                done = i;
                break;
            }
        };
        kept.push(v);
        let mut tags = if sink.format == Format::Yaml {
            l.ctx.yaml_metadata(v, &e)?
        } else {
            Vec::new()
        };
        for p in l.places[i].clone().into_iter().rev() {
            e = cuecue::Exported::Struct(vec![(p, e)]);
            for (path, _) in &mut tags {
                path.insert(0, 0);
            }
        }
        docs.push((label, e));
        sink.yaml_metadata.push(tags);
    }
    if sink.format == Format::Cue {
        let mut popts = cuecue::PrintOptions::default();
        popts.definitions = false;
        popts.docs = true;
        popts.indent = "\t".into();
        popts.compact = sink.compact;
        popts.simplify = true;
        let mut texts: Vec<String> = Vec::new();
        for (i, (_, v)) in l.values.clone().into_iter().enumerate().take(done) {
            let mut out = l.ctx.print_linked(v, &popts);
            out.place(&place_labels(&l.places[i], &l.place_idents[i]));
            texts.push(out.format(&popts));
        }
        let text = sink.cue(&texts);
        return finish(&sink, hard, &text);
    }
    if sink.format == Format::Textproto {
        // Go's `textproto.Encoder` writes each value (already unified with any -d schema),
        // placed at its `-l` labels.
        let mut out = String::new();
        for (i, (_, v)) in l.values.clone().into_iter().enumerate().take(done) {
            out.push_str(&l.ctx.textproto(v, &l.places[i])?);
        }
        return finish(&sink, hard, &out);
    }
    let text = sink.encode_with(&docs, &mut |i, p| l.ctx.position(*kept.get(i)?, p))?;
    if hard.is_some() {
        return finish(&sink, hard, &text);
    }
    if failed {
        // The values that encoded are written; an output file is not.
        if sink.file.is_none() {
            crate::output::stdout(&text)?;
        }
        return Err(Fail::new(""));
    }
    sink.write(&text)
}

/// Writes `text`, or with the error `hard` of a later value, writes it to stdout only (not
/// to an output file) and fails with that error.
fn finish(sink: &Sink, hard: Option<Fail>, text: &(impl AsRef<[u8]> + ?Sized)) -> Result<()> {
    let Some(e) = hard else {
        return sink.write(text);
    };
    if sink.file.is_none() {
        crate::output::stdout(text)?;
    }
    Err(e)
}

pub(crate) fn vet(a: &InputArgs, injection: &InjectionArgs, concrete: Option<bool>) -> Result<()> {
    validate_placement(a)?;
    let env = Env::new()?;
    // Data files that are not placed (`-l`, `--list`) are Go's orphaned files, which
    // `vetFiles` checks against the schema one document at a time, always concretely.
    let unplaced = a.path.is_empty() && !on(a.list);
    let mut o = input_opts(a, injection, "input");
    o.build.split |= unplaced;
    o.build.require_schema = unplaced;
    let mut l = input::load(&env, &a.args, &o)?;
    let orphans = unplaced && l.instances.iter().any(|i| !i.data.is_empty());
    // Go's `printError` for each instance: its errors sorted and deduplicated.
    let cwd = crate::input::getwd().ok();
    let text = |mut e: cuecue::Error| {
        if let Some(cwd) = &cwd {
            e.sanitize(cwd);
        }
        e.to_string()
    };
    let mut msgs = Vec::new();
    let mut shown = false;
    for (_, v) in l.values.clone() {
        let res = match (orphans, concrete) {
            (true, _) => l.ctx.validate(v, true),
            (false, Some(c)) => l.ctx.validate(v, c),
            // Without `-c`, an instance that is only incomplete is reported once for all.
            (false, None) => {
                let res = l.ctx.validate(v, true);
                if res.is_ok() {
                    res
                } else {
                    let res = l.ctx.validate(v, false);
                    if res.is_ok() && !shown {
                        shown = true;
                        msgs.push(
                            "some instances are incomplete; use the -c flag to show errors or -c=false to allow incomplete instances"
                                .to_owned(),
                        );
                    }
                    res
                }
            }
        };
        if let Err(e) = res {
            msgs.push(text(e));
        }
    }
    if msgs.is_empty() {
        Ok(())
    } else {
        Err(Fail::new(msgs.join("\n")))
    }
}

pub(crate) fn eval(flags: &EvalArgs, ignore: bool) -> Result<()> {
    let a = &flags.render;
    let sink = output(a, "eval", false)?;
    if sink.format != Format::Cue || sink.interpretation.is_some() {
        return export_as(a, "eval", sink);
    }
    let all = on(flags.all);
    let mut popts = cuecue::PrintOptions::default();
    popts.hidden = all || on(flags.show_hidden);
    popts.optional = all || on(flags.show_optional);
    popts.attributes = on(flags.show_attributes);
    popts.definitions = !on(flags.concrete);
    popts.errors = ignore;
    popts.concrete = on(flags.concrete);
    popts.compact = sink.compact;
    popts.simplify = on(flags.simplify);
    let env = Env::new()?;
    let mut l = input::load(&env, &a.input.args, &opts(a, "eval"))?;
    let n = a.expression.len();
    let mut out = String::new();
    // Like Go's runEval, an invalid value is reported (under a `// expr` header when there
    // are several expressions) and the others are still printed; the command then fails
    // without writing an output file.
    let mut failed = false;
    for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
        let id = (n > 1).then(|| a.expression[i % n].as_str());
        // A selected expression can itself be a cycle. Go reports that
        // error even when cycles in its child fields are still allowed.
        let mut validation = cuecue::ValidateOptions::concrete(popts.concrete);
        validation.disallow_cycles = !ignore && n > 0 && l.ctx.is_incomplete(v);
        if !ignore && let Err(e) = l.ctx.validate_with(v, validation) {
            // Go heads the error with the expression, or else the instance's ID when there
            // are several instances.
            let mut msg = String::new();
            if let Some(id) = id.or(Some(l.ids[i].as_str()).filter(|s| !s.is_empty())) {
                let _ = writeln!(msg, "// {id}");
            }
            let _ = writeln!(msg, "{}", Fail::from(e).msg);
            let _ = std::io::Write::write_all(&mut std::io::stderr(), msg.as_bytes());
            failed = true;
            continue;
        }
        if let Some(id) = id {
            let _ = writeln!(out, "// {id}");
        } else if !out.is_empty() {
            // Go's encoder separates a file from any written before it.
            out.push_str("// ---\n");
        }
        // The encoder gives the file `-p`'s package clause.
        let mut file = l.ctx.print_linked(v, &popts);
        file.place(&place_labels(&l.places[i], &l.place_idents[i]));
        l.ctx
            .add_file_head(&mut file, None, a.input.package.as_deref());
        out.push_str(&file.format(&popts));
    }
    if failed {
        if sink.file.is_none() {
            crate::output::stdout(&out)?;
        }
        return Err(Fail::new(""));
    }
    sink.write(&out)
}

pub(crate) fn def(a: &RenderArgs, inline_imports: bool) -> Result<()> {
    let sink = output(a, "def", false)?;
    if sink.format != Format::Cue || sink.interpretation.is_some() {
        return export_as(a, "def", sink);
    }
    let mut popts = cuecue::PrintOptions::default();
    popts.hidden = true;
    popts.optional = true;
    popts.attributes = true;
    popts.docs = true;
    popts.schema = true;
    popts.indent = "\t".into();
    popts.inline_imports = inline_imports;
    popts.compact = sink.compact;
    popts.simplify = true;
    if sink.form == Some("graph") {
        // A graph resolves references and drops definitions.
        popts.schema = false;
        popts.definitions = false;
    }
    let env = Env::new()?;
    let mut l = input::load(&env, &a.input.args, &opts(a, "def"))?;
    // The output targets the language version of the first instance that has one (its
    // module's, else --language-version), as Go's `TargetLanguageVersion`.
    popts.language_version = l
        .instances
        .iter()
        .find_map(|i| i.language_version.clone().filter(|v| !v.is_empty()))
        .or_else(|| a.input.language_version.clone());
    let mut texts = Vec::new();
    for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
        l.ctx.validate(v, false)?;
        // An instance keeps its package clause and file comments; a value placed with -l is
        // no longer the package, but `cue def`'s field holding it takes the files' doc
        // comments. `-p` names a package that has no clause.
        let inst = l.heads[i]
            .filter(|_| popts.schema || l.places[i].is_empty())
            .map(|k| &l.instances[k]);
        let labels = place_labels(&l.places[i], &l.place_idents[i]);
        let head = |ctx: &cuecue::Context, out: &mut cuecue::DefOutput| {
            out.place(&labels);
            ctx.add_file_head(out, inst, a.input.package.as_deref());
        };
        let text = if popts.schema {
            // The output targets the selected language version, else the instance's (its
            // module's).
            let mut popts = popts.clone();
            if popts.language_version.is_none()
                && let Some(k) = l.heads[i]
            {
                popts
                    .language_version
                    .clone_from(&l.instances[k].language_version);
            }
            def_text(&mut l.ctx, v, &popts, head)?
        } else {
            let mut out = l.ctx.print_linked(v, &popts);
            head(&l.ctx, &mut out);
            out.format(&popts)
        };
        texts.push(text);
    }
    sink.write(&sink.cue(&texts))
}

/// The file `cue def` prints for `v`, with what `head` adds around it (Go's `toFile`),
/// finalized as Go's exporter does (`exporter.finalize`): the references linked to what they
/// point at, then `astutil.Sanitize`d for the target language version.
pub(crate) fn def_text(
    ctx: &mut cuecue::Context,
    v: cuecue::Value,
    popts: &cuecue::PrintOptions,
    head: impl FnOnce(&cuecue::Context, &mut cuecue::DefOutput),
) -> Result<String> {
    let mut out = ctx.print_linked(v, popts);
    head(ctx, &mut out);
    if popts.compact {
        return Ok(out.source());
    }
    let Ok((tree, root, links)) = out.tree() else {
        return Ok(out.source());
    };
    let mut refs = cuecue_tools::astutil::Refs::default();
    for (ident, to) in links {
        refs.set_node(ident, Some(to));
    }
    let version = popts.language_version.as_deref().unwrap_or("");
    let experiments =
        cuecue_syntax::version::FileExperiments::new(version, &[]).map_err(Fail::new)?;
    let mut f = cuecue_tools::SourceFile {
        tree,
        root,
        refs,
        experiments,
    };
    if let Err(errs) = cuecue_tools::astutil::sanitize_files(&mut [&mut f]) {
        let msgs: Vec<String> = (errs.into_iter())
            .map(|e| format!("export: {}", e.msg))
            .collect();
        return Err(Fail::new(msgs.join("\n")));
    }
    let fo = cuecue_format::FormatOptions {
        indent: popts.indent.clone(),
        simplify: popts.simplify,
        ..cuecue_format::FormatOptions::default()
    };
    Ok(cuecue_format::print(&mut f.tree, f.root, &fo))
}

/// Generates a JSON Schema or `OpenAPI` document from the instance and writes it in the
/// target encoding.
fn def_generate(a: &RenderArgs, sink: &Sink, mode: &'static str) -> Result<()> {
    use cuecue_schema::{cue::CueValue, generate, openapi};
    let is_openapi = sink.interpretation == Some(cuecue_load::Interpretation::OpenApi);
    let env = Env::new()?;
    let loaded = input::load(&env, &a.input.args, &opts(a, mode))?;
    let (Some(&(_, v)), Some(&root)) = (loaded.values.first(), loaded.roots.first()) else {
        return Ok(());
    };
    let mut lctx = loaded.ctx;
    // Go's generators iterate the fields of the value, which fails on its errors.
    lctx.validate(v, false)?;
    let ctx = std::cell::RefCell::new(lctx);
    // References of a `-e` value resolve in its instance.
    let cv = CueValue::new(&ctx, root, v);
    let text = if is_openapi && cuecue_schema::experiment("openapiv2") {
        let cfg = openapi::v2::GenerateConfig {
            all_schemas: sink.all_schemas,
            ..openapi::v2::GenerateConfig::default()
        };
        openapi::v2::generate(&cv, cfg).map_err(Fail::new)?
    } else if is_openapi {
        openapi::generate(&cv, &openapi::GenConfig::default())
            .map_err(|e| Fail::from(e.into_error(&ctx, v)))?
    } else {
        generate::generate(&cv, &generate::GenerateConfig::default()).map_err(Fail::new)?
    };
    // The generated document is CUE (JSON for `OpenAPI`): evaluate it and encode it.
    let mut out = cuecue::Context::with_registry(cuecue_schema::registry());
    let doc = out.compile_source("-", &text)?;
    if sink.format == Format::Cue {
        let mut popts = cuecue::PrintOptions::default();
        popts.definitions = false;
        popts.indent = "\t".into();
        popts.simplify = true;
        return sink.write(&sink.cue(&[out.print(doc, &popts)]));
    }
    let exported = out.export(doc)?;
    sink.write(&sink.encode(&[(String::new(), exported)])?)
}

/// The `-l` labels as written: an identifier label (`-l '#A:'`) as is, any other quoted if
/// it is not an identifier.
fn place_labels(labels: &[String], idents: &[bool]) -> Vec<String> {
    (labels.iter().zip(idents))
        .map(|(p, &ident)| {
            if ident {
                p.clone()
            } else {
                crate::cuetext::label(p)
            }
        })
        .collect()
}
