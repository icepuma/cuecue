//! `cue import`: convert data and schemas to CUE files.

use std::fmt::Write as _;
use std::io::Write as _;

use crate::cuetext::{self, Gen};
use crate::input::{self, DataFile, Env};
use crate::{Fail, ImportArgs, Result, on, output};
use cuecue::Interpretation;
use cuecue_load::FileKind;

pub(crate) fn import(a: &ImportArgs) -> Result<()> {
    // Import always places the input into files.
    cuecue::ArgOptions::validate_placement(
        true,
        on(a.input.with_context),
        !a.input.schema.is_empty(),
    )?;
    // Go's runImport reserves the first bare argument for the mode, even if a
    // directory has that name. A qualifier (json:) is part of the inputs.
    let (mode, rest) = match a.input.args.split_first() {
        Some((m, rest)) if !m.contains(['/', '\\', ':', '.']) => (Some(m.as_str()), rest),
        _ => (None, a.input.args.as_slice()),
    };
    let extensions = match mode {
        Some("binary") if a.ext.is_empty() => {
            return Err(Fail::new("use of --ext flag required in binary mode"));
        }
        Some("binary" | "proto") => {
            let (dirs, files) = input::import_inputs(&Env::new()?, rest)?;
            let inputs: Vec<_> = dirs
                .into_iter()
                .map(|d| d.display_path)
                .chain(files)
                .collect();
            return if mode == Some("proto") {
                crate::encodings::import_proto(a, &inputs)
            } else {
                crate::encodings::import_binary(a, &inputs)
            };
        }
        Some("json") => "json|jsonl|ndjson|ldjson",
        Some("yaml") => "yaml|yml",
        Some("toml") => "toml",
        Some("text") => "txt",
        Some("data" | "auto" | "openapi" | "jsonschema") | None => {
            "json|yaml|yml|toml|jsonl|ndjson|ldjson"
        }
        Some(m) => return Err(Fail::new(format!("unknown mode {}", cuetext::quote(m)))),
    };
    let env = Env::new()?;
    let groups = import_files(&env, a, rest, mode, extensions)?;
    let list = on(a.input.list);
    let mut opts = cuecue::DataOptions::default();
    opts.path.clone_from(&a.input.path);
    opts.with_context = on(a.input.with_context);
    // Go decodes every file (`parseArgs`) before it writes any.
    let mut pending = Vec::new();

    let lang = language_version(&env, a.input.language_version.as_deref());
    for (i, files) in groups.iter().enumerate() {
        let mut schemas = Vec::new();
        let mut values = Vec::new();
        for d in files {
            let data = d.decode()?;
            let docs: Vec<_> = data.documents().collect();
            let interp = match d.file.interpretation {
                Some(Interpretation::Auto) => detect(&data),
                other => other,
            };
            if let Some(interp) = interp {
                let (text, _) = schema(&env, a, &opts, d, &data, interp, &lang)?;
                schemas.push((d, text));
                continue;
            }

            let labels = if a.input.path.is_empty() {
                vec![Some(Vec::new()); docs.len()]
            } else {
                input::data_labels(&env, d, &opts)?
            };
            // Null documents the labels could not be taken from are left out.
            let (docs, labels): (Vec<_>, Vec<_>) = docs
                .into_iter()
                .zip(labels)
                .filter_map(|(doc, ls)| Some((doc, ls?)))
                .unzip();
            let layout = match d.kind() {
                cuecue_load::FileKind::Json | cuecue_load::FileKind::Jsonl => cuetext::Layout::Json,
                cuecue_load::FileKind::Toml => cuetext::Layout::Toml,
                _ => cuetext::Layout::Source,
            };
            let mut g = Gen {
                plain: d.kind() == FileKind::Text,
                hoist: on(a.recursive).then(cuetext::Hoist::default),
                ..Gen::new(Some(d.src()), layout)
            };
            let per_file = on(a.files);
            if (per_file || opts.with_context) && !list && a.input.path.is_empty() {
                for doc in &docs {
                    match doc.kind() {
                        cuecue_encoding::Kind::Map(_) => {}
                        cuecue_encoding::Kind::List(_) => {
                            return Err(Fail::new(
                                "expected struct as object root, did you mean to use the --list flag?",
                            ));
                        }
                        _ => return Err(Fail::new("cannot map non-struct to object root")),
                    }
                }
            }
            let body = if per_file && a.input.path.is_empty() && !list {
                docs.iter()
                    .map(|doc| cuetext::document(*doc, Some(d.src()), layout))
                    .collect::<String>()
            } else if list {
                // One list per label path, in order of first appearance.
                let mut groups: Vec<(&Vec<String>, Vec<usize>)> = Vec::new();
                for (i, ls) in labels.iter().enumerate() {
                    match groups.iter_mut().find(|(l, _)| !per_file && *l == ls) {
                        Some((_, v)) => v.push(i),
                        None => groups.push((ls, vec![i])),
                    }
                }
                for (ls, idx) in groups {
                    head(&mut g, ls);
                    g.out.push('[');
                    for (k, i) in idx.into_iter().enumerate() {
                        if k > 0 {
                            g.out.push_str(", ");
                        }
                        g.value(docs[i], 0);
                    }
                    g.out.push_str("]\n");
                }
                // Go builds the list and the fields of the label paths without positions.
                g.finish(true)
            } else if !a.input.path.is_empty() {
                for (doc, ls) in docs.iter().zip(&labels) {
                    head(&mut g, ls);
                    g.field_value(*doc, 0);
                    g.out.push('\n');
                }
                g.finish(true)
            } else if let ([doc], Some(_)) = (docs.as_slice(), &g.hoist) {
                g.hoist = Some(cuetext::Hoist::new(*doc));
                let root = if doc.entries().len() > 0 {
                    g.fields(*doc, 0);
                    g.reflows(*doc)
                } else {
                    g.value(*doc, 0);
                    true
                };
                g.out.push('\n');
                g.finish(root)
            } else if let ([doc], FileKind::Ini(_) | FileKind::Text) = (docs.as_slice(), d.kind()) {
                cuetext::document_plain(*doc)
            } else if let [doc] = docs.as_slice() {
                cuetext::document(*doc, Some(d.src()), layout)
            } else {
                return Err(Fail::new(format!(
                    "path, list, or files flag needed to handle multiple objects in file {}",
                    d.display
                )));
            };
            let mut text = String::new();
            if let Some(p) = &a.input.package {
                let _ = writeln!(text, "package {p}");
                if !body.trim().is_empty() {
                    text.push('\n');
                }
            }
            match g.hoist.as_ref().map(|h| &h.imports) {
                Some(i) if i.len() == 1 => {
                    let _ = write!(
                        text,
                        "import \"encoding/{}\"\n\n",
                        i.iter().next().unwrap_or(&"")
                    );
                }
                Some(i) if i.len() > 1 => {
                    text.push_str("import (\n");
                    for e in i {
                        let _ = writeln!(text, "\t\"encoding/{e}\"");
                    }
                    text.push_str(")\n\n");
                }
                _ => {}
            }
            if text.is_empty() || !body.trim().is_empty() {
                text.push_str(&body);
            }
            values.push((d, text));
        }
        // Go places schemas first in each directory. In the last group
        // (explicit inputs), schemas only guide the accompanying values.
        if i + 1 < groups.len() || values.is_empty() {
            pending.extend(schemas);
        }
        pending.extend(values);
    }
    let mut stdout = String::new();
    for (d, text) in pending {
        out(a, d, &text, &mut stdout)?;
    }
    output::stdout(&stdout)
}

/// Writes an imported file: to stdout (collected in `stdout`) or next to the input.
fn out(a: &ImportArgs, d: &DataFile, text: &str, stdout: &mut String) -> Result<()> {
    let path = match a.outfile.as_deref() {
        Some(f) => f.to_owned(),
        None if d.display == "-" => "-".to_owned(),
        None => {
            let stem = d
                .long_name
                .rsplit_once('.')
                .map_or(d.long_name.as_str(), |(s, _)| s);
            format!("{stem}.cue")
        }
    };
    write(&path, text, on(a.force), on(a.dry_run), stdout)
}

/// The module's language version (else `--language-version`), which schema conversion
/// targets.
pub(crate) fn language_version(env: &Env, flag: Option<&str>) -> String {
    let fs = cuecue::OsFs::new(&env.root);
    let loader = cuecue::Loader::new(&fs, &env.cwd);
    loader
        .module()
        .and_then(|m| m.language_version.clone())
        .or_else(|| flag.map(str::to_owned))
        .unwrap_or_default()
}

/// `cue`'s automatic interpretation of data ([`cuecue::detect`]).
fn detect(data: &cuecue_encoding::Data<'_>) -> Option<Interpretation> {
    cuecue::detect(data.root()?)
}

/// Converts a JSON Schema or `OpenAPI` file to CUE, placed under `-l` labels if any, with
/// the map of its offsets back to the source (empty when placed).
fn schema(
    env: &Env,
    a: &ImportArgs,
    opts: &cuecue::DataOptions,
    d: &DataFile,
    data: &cuecue_encoding::Data<'_>,
    interp: Interpretation,
    lang: &str,
) -> Result<(String, Vec<(u32, u32)>)> {
    let pkg = if a.input.path.is_empty() {
        a.input.package.clone().unwrap_or_default()
    } else {
        String::new()
    };
    let root = data.root().ok_or_else(|| Fail::new("empty input"))?;
    let mut sch = cuecue::Schema::new(interp, data, root.id(), d.src(), &d.display);
    sch.tags = d.file.tags.resolved();
    sch.yaml = d.kind() == cuecue_load::FileKind::Yaml;
    sch.package = &pkg;
    sch.language_version = lang;
    let extracted = cuecue_schema::convert(&sch);
    let cuecue::Converted { text, map, .. } = extracted.map_err(Fail::new)?;
    if a.input.path.is_empty() {
        return Ok((text, map));
    }
    let mut path = Vec::new();
    for l in &a.input.path {
        path.extend(parse_label_flag(l)?);
    }
    // Labels are evaluated in the converted schema, or with --with-context in the source.
    let values = if opts.with_context {
        input::data_labels(env, d, opts)?
            .into_iter()
            .next()
            .flatten()
            .unwrap_or_default()
    } else {
        let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
        let root = ctx.compile_str("schema.cue", &text)?;
        let first = |e: &cuecue::Error| {
            e.diagnostics
                .first()
                .map_or(String::new(), |diag| diag.msg.clone())
        };
        let mut vs = Vec::new();
        for l in &path {
            let PathLabel::Expr(x) = l else {
                vs.push(String::new());
                continue;
            };
            let fail = |m: &str| Fail::new(format!("error evaluating label {x}: {m}"));
            let value = ctx.compile_expr(root, x).map_err(|e| fail(&first(&e)))?;
            match &ctx.export(value) {
                Ok(cuecue::Exported::String(name)) => vs.push(name.clone()),
                Ok(other) => return Err(fail(&other.to_json())),
                Err(e) => return Err(fail(&first(e))),
            }
        }
        vs
    };
    let labels: Vec<String> = path
        .iter()
        .zip(
            values
                .iter()
                .map(String::as_str)
                .chain(std::iter::repeat("")),
        )
        .map(|(l, v)| match l {
            PathLabel::Ident(name) => name.clone(),
            PathLabel::Str(s) => cuetext::label(s),
            PathLabel::Expr(_) => cuetext::label(v),
        })
        .collect();
    Ok((
        place(&text, &labels, a.input.package.as_deref()),
        Vec::new(),
    ))
}

/// A `-l` label: an identifier or string of a full path (`#A: "b":`), or an expression to
/// evaluate (`strings.ToLower(kind)`, or an interpolation or `(x)` in a full path).
enum PathLabel {
    Ident(String),
    Str(String),
    Expr(String),
}

/// Go's `parsePlacementFlags`: one expression, else a full path (`parseFullPath`).
fn parse_label_flag(flag: &str) -> Result<Vec<PathLabel>> {
    use cuecue_syntax::{Decl, ExprKind, FileId, Label, parse_file};
    let res = parse_file(flag, FileId(0));
    if res.diagnostics.is_empty()
        && let [Decl::Embed(_)] = &res.ast[res.ast.file.decls]
    {
        return Ok(vec![PathLabel::Expr(flag.to_owned())]);
    }
    let fail = |msg: String| {
        Fail::new(format!(
            "labels must be expressions (-l foo -l 'strings.ToLower(bar)') or full paths (-l '\"foo\": \"\\(strings.ToLower(bar))\":) : {msg}"
        ))
    };
    if !flag.trim().ends_with(':') {
        return Err(fail(format!("path {flag:?} must end with a colon")));
    }
    // The "_" filler makes the colon-terminated path parse; it is the deepest value.
    let src = format!("{flag}_");
    let res = parse_file(&src, FileId(0));
    if let Some(diag) = res.diagnostics.first() {
        return Err(fail(format!(
            "parser error in path {flag:?}: {}",
            diag.message
        )));
    }
    let ast = &res.ast;
    let [mut decl] = ast[ast.file.decls] else {
        return Err(fail(
            "path flag must be a space-separated sequence of labels".to_owned(),
        ));
    };
    let mut out = Vec::new();
    loop {
        let Decl::Field(field) = decl else {
            return Err(fail(format!("{flag:?} not a sequence of labels")));
        };
        out.push(match field.label {
            Label::Ident(id) => PathLabel::Ident(ast.name(id.name).to_owned()),
            Label::String(x) if ast[x].kind == ExprKind::String => {
                let lit = ast[x].span.text(&src);
                match cuecue_syntax::literal::unquote(lit) {
                    Ok(unq) => {
                        PathLabel::Str(unq.into_string().unwrap_or_else(|bytes| match bytes {
                            cuecue_syntax::literal::Unquoted::Bytes(bytes) => {
                                String::from_utf8_lossy(&bytes).into_owned()
                            }
                            cuecue_syntax::literal::Unquoted::Str(text) => text,
                        }))
                    }
                    Err(_) => PathLabel::Expr(lit.to_owned()),
                }
            }
            Label::String(x) => PathLabel::Expr(ast[x].span.text(&src).to_owned()),
            Label::Dynamic(x) => PathLabel::Expr(format!("({})", ast[x].span.text(&src))),
            Label::Pattern(x) => PathLabel::Expr(format!("[{}]", ast[x].span.text(&src))),
            _ => return Err(fail(format!("unsupported label type in {flag:?}"))),
        });
        let ExprKind::Struct { decls, .. } = ast[field.value].kind else {
            break;
        };
        let [next] = ast[decls] else {
            return Err(fail("path value may not contain a struct".to_owned()));
        };
        decl = next;
    }
    Ok(out)
}

/// `labels: { file body }`. Go turns the generated file into an expression and lets
/// `astutil.Sanitize` re-add its imports; the file's leading comments stay file comments.
fn place(text: &str, labels: &[String], pkg: Option<&str>) -> String {
    let r = cuecue_syntax::parse_file(text, cuecue_syntax::FileId(0));
    let ast = &r.ast;
    // File attributes (`@jsonschema(...)` before any import) belong to the body too.
    let first_decl = ast[ast.file.attrs]
        .iter()
        .map(|a| a.span.start)
        .chain(ast[ast.file.decls].iter().map(|d| ast.decl_span(d).start))
        .min()
        .map_or(text.len(), |start| start as usize);
    let imports = match ast.import_decls() {
        [first, .., last] | [first @ last] => {
            Some((first.span.start as usize, last.span.end as usize))
        }
        [] => None,
    };
    let lead_end = imports.map_or(first_decl, |(start, _)| start);
    let mut head = String::new();
    for g in ast.comments() {
        if (g.span.end as usize) <= lead_end {
            head.push_str(g.span.text(text));
            head.push('\n');
        }
    }
    let body = imports.map_or(&text[first_decl..], |(_, end)| text[end..].trim_start());
    // The title comment leads: as the package's doc comment, else a file comment.
    let mut out = head;
    if let Some(p) = pkg {
        let _ = write!(out, "package {p}\n\n");
    } else if !out.is_empty() && imports.is_some() {
        out.push('\n');
    }
    if let Some((start, end)) = imports {
        out.push_str(&text[start..end]);
        out.push_str("\n\n");
    }
    for l in labels {
        out.push_str(l);
        out.push_str(": ");
    }
    out.push_str("{\n");
    out.push_str(body);
    out.push_str("}\n");
    cuetext::format(&out)
}

/// `labels: ` before a document.
fn head(g: &mut Gen<'_>, labels: &[String]) {
    for l in labels {
        g.out.push_str(&cuetext::label(l));
        g.out.push_str(": ");
    }
}

/// Import package data first, then the explicit files as a single instance.
/// The file filter only applies to packages. Go's getDecoders overrides the
/// encoding only when a mode and --ext were both specified.
fn import_files(
    env: &Env,
    a: &ImportArgs,
    args: &[String],
    mode: Option<&str>,
    extensions: &str,
) -> Result<Vec<Vec<DataFile>>> {
    let pattern = a.name.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| {
        let exts = if a.ext.is_empty() {
            extensions.into()
        } else {
            a.ext.join("|")
        };
        format!(r"\.({exts})$")
    });
    let filter = regex::Regex::new(&pattern).map_err(|e| Fail::new(e.to_string()))?;
    let no_encoding = || Fail::new("unsupported encoding \"\"");
    let forced = mode.filter(|_| !a.ext.is_empty()).map(|m| {
        let interp = Interpretation::from_qualifier(m);
        let kind = if interp.is_some() {
            Some(FileKind::Yaml)
        } else {
            FileKind::from_qualifier(m)
        };
        (kind, interp)
    });
    let (dirs, inputs) = input::import_inputs(env, args)?;
    if dirs.len() > 1
        && a.input.package.as_deref().is_none_or(str::is_empty)
        && dirs.iter().any(|d| d.package == "_")
    {
        return Err(Fail::new("must specify package name with the -p flag"));
    }
    let mut files = Vec::new();
    for dir in dirs {
        let absolute = env.root.join(dir.dir);
        let mut paths: Vec<_> = dir
            .other_files
            .into_iter()
            .filter(|name| filter.is_match(name))
            .map(|name| absolute.join(name).to_string_lossy().into_owned())
            .filter(|path| filter.is_match(path))
            .collect();
        paths.sort();
        if let Some((kind, _)) = forced
            && !paths.is_empty()
        {
            paths.insert(0, format!("{}:", kind.ok_or_else(no_encoding)?.encoding()));
        } else {
            paths.retain(|p| FileKind::of_path(p).is_some());
        }
        if let Some(pkg) = &a.input.package
            && !paths.is_empty()
            && !dir.files.is_empty()
            && dir.package != "_"
            && dir.package != *pkg
        {
            return Err(Fail::new(format!(
                "\"package\" flag clashes with existing package name ({pkg} vs {})",
                dir.package
            )));
        }
        files.push(input::classify(env, &paths, input::CueFiles::Schema)?);
    }
    if a.name.as_ref().is_some_and(|s| !s.is_empty()) && files.is_empty() {
        return Err(Fail::new("use of -n/--name flag without a directory"));
    }
    let mut data = input::classify(env, &inputs, input::CueFiles::Schema)?;
    data.sort_by(|x, y| x.display.cmp(&y.display));
    files.push(data);
    for d in files.iter_mut().flatten() {
        if let Some((kind, interp)) = forced {
            d.file.interpretation = interp;
            d.file.kind = kind.ok_or_else(no_encoding)?;
        }
        if d.kind() == FileKind::Textproto {
            return Err(Fail::new("cannot import textproto files"));
        }
    }
    Ok(files)
}

/// Go's `getFilename` and `writeFile`.
fn write(path: &str, text: &str, force: bool, dry_run: bool, stdout: &mut String) -> Result<()> {
    if path != "-" && !force && std::path::Path::new(path).exists() {
        let _ = writeln!(
            std::io::stderr(),
            "Skipping file \"{path}\": already exists.\nUse -f to override."
        );
        return Ok(());
    }
    if dry_run {
        let cwd = crate::input::getwd().map_err(|e| Fail::new(e.to_string()))?;
        let p = std::path::Path::new(path);
        let rel = p.strip_prefix(&cwd).unwrap_or(p);
        let _ = writeln!(std::io::stderr(), "importing into {}", rel.display());
        return Ok(());
    }
    if path == "-" {
        stdout.push_str(text);
        return Ok(());
    }
    std::fs::write(path, text).map_err(|e| Fail::new(format!("error writing \"{path}\": {e}")))
}
