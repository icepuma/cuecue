//! `export`, `vet`, `eval` and `def`.

use std::fmt::Write as _;

use crate::input::{self, Env, LoadOpts};
use crate::output::{Format, Sink};
use crate::{EvalArgs, Fail, Result};

/// Flags the embedding API cannot honour yet.
fn reject_unsupported(a: &EvalArgs) -> Result<()> {
    // `-n/--name` only exists for `import`.
    if a.name.is_some() {
        let long = std::env::args().any(|x| x == "--name" || x.starts_with("--name="));
        return Err(Fail::new(if long {
            "unknown flag: --name".to_owned()
        } else {
            "unknown shorthand flag: 'n' in -n".to_owned()
        }));
    }
    // Go's `parsePlacementFlags`.
    if a.path.is_empty() && !EvalArgs::on(a.list) && !EvalArgs::on(a.files) {
        if EvalArgs::on(a.with_context) {
            return Err(Fail::new(
                "flag \"with-context\" must be used with at least one of flag \"path\", \"list\", or \"files\"",
            ));
        }
    } else if !a.schema.is_empty() {
        return Err(Fail::new(
            "cannot combine --schema flag with flag \"path\", \"list\", or \"files\"",
        ));
    }
    Ok(())
}

fn opts(a: &EvalArgs) -> LoadOpts<'_> {
    let mut data = cuecue::DataOptions::default();
    data.path.clone_from(&a.path);
    data.with_context = EvalArgs::on(a.with_context);
    data.list = EvalArgs::on(a.list);
    let mut build = cuecue::ArgOptions::default();
    build.data = data;
    build.schema.clone_from(&a.schema);
    build.exprs.clone_from(&a.expression);
    build.split = a.merge == Some(false);
    build.package = a.package.clone().filter(|_| !EvalArgs::on(a.force));
    build.schema_package.clone_from(&a.package);
    LoadOpts {
        build,
        tags: &a.inject,
        tag_vars: EvalArgs::on(a.inject_vars),
        proto: (&a.proto_path, a.package.as_deref()),
        tools: false,
        language_version: a.language_version.as_deref(),
        ..LoadOpts::default()
    }
}

pub(crate) fn export(a: &EvalArgs) -> Result<()> {
    export_as(a, false)
}

/// `export`, or `eval` with a data `--out` (`per_value`): Go's runEval encodes each value on
/// its own, reports one that fails and goes on with the others.
fn export_as(a: &EvalArgs, per_value: bool) -> Result<()> {
    reject_unsupported(a)?;
    // Go's encoder interprets the value as a schema for these outputs, as `def` does.
    if let Some(target) = schema_target(a) {
        return def_generate(a, &target);
    }
    let mut sink = Sink::new(
        a.out.as_deref(),
        a.outfile.as_deref(),
        EvalArgs::on(a.force),
        EvalArgs::on(a.escape),
    )?;
    sink.check_form("export")?;
    sink.package.clone_from(&a.package);
    let env = Env::new()?;
    let mut l = input::load(&env, &a.args, &opts(a))?;
    let mut docs = Vec::new();
    let mut kept = Vec::new();
    let mut failed = false;
    for (i, (label, v)) in l.values.clone().into_iter().enumerate() {
        let mut e = match l.ctx.export(v) {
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
            Err(e) => return Err(e.into()),
        };
        kept.push(v);
        let mut tags = if sink.format == Format::Yaml {
            l.ctx.yaml_tags(v, &e)?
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
        sink.yaml_tags.push(tags);
    }
    if sink.format == Format::Cue {
        let mut popts = cuecue::PrintOptions::default();
        popts.definitions = false;
        popts.docs = true;
        popts.indent = "\t".into();
        popts.compact = sink.compact;
        popts.simplify = true;
        let mut texts: Vec<String> = Vec::new();
        for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
            texts.push(place_text(
                l.ctx.print(v, &popts),
                &l.places[i],
                &l.place_idents[i],
                "\t",
            ));
        }
        return sink.write(&sink.cue(&texts));
    }
    if sink.format == Format::Textproto {
        // Go's `textproto.Encoder` writes each value (already unified with any -d schema),
        // placed at its `-l` labels.
        let mut out = String::new();
        for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
            out.push_str(&l.ctx.textproto(v, &l.places[i])?);
        }
        return sink.write(&out);
    }
    if EvalArgs::on(a.list) && !has_data(&a.args) {
        let all = docs.into_iter().map(|(_, e)| e).collect();
        docs = vec![(String::new(), cuecue::Exported::List(all))];
        let tags = std::mem::take(&mut sink.yaml_tags).into_iter().enumerate();
        let tags = tags.flat_map(|(i, ts)| {
            ts.into_iter().map(move |(mut p, t)| {
                p.insert(0, i);
                (p, t)
            })
        });
        sink.yaml_tags = vec![tags.collect()];
    }
    let text = sink.encode_with(&docs, &mut |i, p| l.ctx.position(*kept.get(i)?, p))?;
    if failed {
        // The values that encoded are written; an output file is not.
        if sink.file.is_none() {
            crate::output::stdout(&text)?;
        }
        return Err(Fail::new(""));
    }
    sink.write(&text)
}

/// Whether the arguments name data files (`--list` then lists their documents).
fn has_data(args: &[String]) -> bool {
    args.iter().any(|a| {
        a.ends_with(':')
            || [
                ".json",
                ".jsonl",
                ".ldjson",
                ".ndjson",
                ".yaml",
                ".yml",
                ".toml",
                ".textproto",
                ".textpb",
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
    // Data files that are not placed (`-l`, `--list`) are Go's orphaned files, which
    // `vetFiles` checks against the schema one document at a time, always concretely.
    let unplaced = a.path.is_empty() && !EvalArgs::on(a.list);
    let mut o = opts(a);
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
        let res = match (orphans, a.concrete) {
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

/// The `--out` of `eval`/`def`, which write CUE: `cue` with its options (`cue+compact`).
fn cue_out(a: &EvalArgs) -> &str {
    a.out
        .as_deref()
        .filter(|o| o.starts_with("cue"))
        .unwrap_or("cue")
}

pub(crate) fn eval(a: &EvalArgs, ignore: bool) -> Result<()> {
    reject_unsupported(a)?;
    if a.out.as_deref().is_some_and(|o| !o.starts_with("cue")) {
        // `eval --out json|yaml|...` writes data like `export`, value by value.
        return export_as(a, true);
    }
    let sink = Sink::new(
        Some(cue_out(a)),
        a.outfile.as_deref(),
        EvalArgs::on(a.force),
        false,
    )?;
    sink.check_form("eval")?;
    let all = EvalArgs::on(a.all);
    let mut popts = cuecue::PrintOptions::default();
    popts.hidden = all || EvalArgs::on(a.show_hidden);
    popts.optional = all || EvalArgs::on(a.show_optional);
    popts.attributes = EvalArgs::on(a.show_attributes);
    popts.definitions = !EvalArgs::on(a.concrete);
    popts.errors = ignore;
    popts.compact = sink.compact;
    popts.simplify = EvalArgs::on(a.simplify);
    let env = Env::new()?;
    let mut l = input::load(&env, &a.args, &opts(a))?;
    let n = a.expression.len();
    let mut out = String::new();
    // Like Go's runEval, an invalid value is reported (under a `// expr` header when there
    // are several expressions) and the others are still printed; the command then fails
    // without writing an output file.
    let mut failed = false;
    for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
        let id = (n > 1).then(|| a.expression[i % n].as_str());
        if !ignore && let Err(e) = l.ctx.validate(v, EvalArgs::on(a.concrete)) {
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
        let body = place_text(
            l.ctx.print(v, &popts),
            &l.places[i],
            &l.place_idents[i],
            "    ",
        );
        out.push_str(&l.ctx.file_text(None, a.package.as_deref(), &body));
    }
    if failed {
        if sink.file.is_none() {
            crate::output::stdout(&out)?;
        }
        return Err(Fail::new(""));
    }
    sink.write(&out)
}

pub(crate) fn def(a: &EvalArgs) -> Result<()> {
    reject_unsupported(a)?;
    if let Some(target) = schema_target(a) {
        return def_generate(a, &target);
    }
    let sink = Sink::new(
        Some(cue_out(a)),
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
    popts.inline_imports = EvalArgs::on(a.inline_imports);
    popts.compact = sink.compact;
    popts.simplify = true;
    sink.check_form("def")?;
    if sink.form == Some("graph") {
        // A graph resolves references and drops definitions.
        popts.schema = false;
        popts.definitions = false;
    }
    let env = Env::new()?;
    let mut l = input::load(&env, &a.args, &opts(a))?;
    // The output targets the language version of the first instance that has one (its
    // module's, else --language-version), as Go's `TargetLanguageVersion`.
    popts.language_version = l
        .instances
        .iter()
        .find_map(|i| i.language_version.clone().filter(|v| !v.is_empty()))
        .or_else(|| a.language_version.clone());
    let mut texts = Vec::new();
    for (i, (_, v)) in l.values.clone().into_iter().enumerate() {
        l.ctx.validate(v, false)?;
        // An instance keeps its package clause and file comments; a value placed with -l is
        // no longer the package. `-p` names a package that has no clause.
        let inst = l.heads[i]
            .filter(|_| l.places[i].is_empty())
            .map(|k| &l.instances[k]);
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
            def_text(&mut l.ctx, v, &popts)?
        } else {
            l.ctx.print(v, &popts)
        };
        let body = place_text(text, &l.places[i], &l.place_idents[i], "\t");
        texts.push(l.ctx.file_text(inst, a.package.as_deref(), &body));
    }
    sink.write(&sink.cue(&texts))
}

/// The file `cue def` prints for `v`, finalized as Go's exporter does (`exporter.finalize`):
/// the references linked to what they point at, then `astutil.Sanitize`d for the target
/// language version.
pub(crate) fn def_text(
    ctx: &mut cuecue::Context,
    v: cuecue::Value,
    popts: &cuecue::PrintOptions,
) -> Result<String> {
    let out = ctx.print_linked(v, popts);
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

/// `def --out jsonschema|openapi[+json|yaml|cue]` or `-o openapi[+…]:file`: the schema kind,
/// its encoding and the output file.
struct SchemaTarget {
    openapi: bool,
    enc: String,
    /// The `allSchemas` tag: every top-level definition in `components.schemas` (`OpenAPI`
    /// under `CUE_EXPERIMENT=openapiv2`).
    all_schemas: bool,
    outfile: Option<String>,
}

fn schema_target(a: &EvalArgs) -> Option<SchemaTarget> {
    // The qualifiers in any order: `openapi+yaml`, `yaml+openapi+allSchemas`.
    let parse = |q: &str| {
        let mut openapi = None;
        let mut enc = "json".to_owned();
        let mut all_schemas = false;
        for p in q.split('+') {
            match p {
                "jsonschema" => openapi = Some(false),
                "openapi" => openapi = Some(true),
                "allSchemas" => all_schemas = true,
                _ => p.clone_into(&mut enc),
            }
        }
        let openapi = openapi?;
        Some((openapi, enc, all_schemas))
    };
    if let Some((openapi, enc, all_schemas)) = a.out.as_deref().and_then(parse) {
        return Some(SchemaTarget {
            openapi,
            enc,
            all_schemas,
            outfile: a.outfile.clone(),
        });
    }
    let (q, file) = a.outfile.as_deref()?.split_once(':')?;
    let (openapi, enc, all_schemas) = parse(q)?;
    Some(SchemaTarget {
        openapi,
        enc,
        all_schemas,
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
    let (Some(&(_, v)), Some(&root)) = (loaded.values.first(), loaded.roots.first()) else {
        return Ok(());
    };
    let mut lctx = loaded.ctx;
    // Go's generators iterate the fields of the value, which fails on its errors.
    lctx.validate(v, false)?;
    let ctx = std::cell::RefCell::new(lctx);
    // References of a `-e` value resolve in its instance.
    let cv = CueValue::new(&ctx, root, v);
    let text = if t.openapi && cuecue_schema::experiment("openapiv2") {
        let cfg = openapi::v2::GenerateConfig {
            all_schemas: t.all_schemas,
            ..openapi::v2::GenerateConfig::default()
        };
        openapi::v2::generate(&cv, cfg)
    } else if t.openapi {
        openapi::generate(&cv, &openapi::GenConfig::default())
    } else {
        generate::generate(&cv, &generate::GenerateConfig::default())
    }
    .map_err(Fail::new)?;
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

/// Printed CUE `text` placed under `labels`; a single field folds into the path
/// (`a: b: {...}`). `indent` is the printer's indent unit.
fn place_text(text: String, labels: &[String], idents: &[bool], indent: &str) -> String {
    if labels.is_empty() {
        return text;
    }
    let mut t = String::new();
    for (p, &ident) in labels.iter().zip(idents) {
        // An identifier label (`-l '#A:'`) is written as is.
        if ident {
            t.push_str(p);
        } else {
            t.push_str(&crate::cuetext::label(p));
        }
        t.push_str(": ");
    }
    let parsed = cuecue_syntax::parse_file(&text, cuecue_syntax::FileId(0));
    if matches!(
        &parsed.ast[parsed.ast.file.decls],
        [cuecue_syntax::Decl::Field(_)]
    ) {
        t.push_str(&text);
    } else {
        let _ = write!(t, "{{\n{text}}}\n");
    }
    let opts = cuecue_format::FormatOptions {
        indent: indent.to_owned(),
        ..cuecue_format::FormatOptions::default()
    };
    cuecue_format::format_source(&t, &opts).unwrap_or(t)
}
