//! `cue import`: data files (JSON, JSON Lines, YAML, TOML) to CUE files.

use std::fmt::Write as _;
use std::io::Write as _;

use crate::cuetext::{self, Gen};
use crate::input::{self, DataFile, Env, Interp};
use crate::{EvalArgs, Fail, Result, output};

pub(crate) fn import(a: &EvalArgs) -> Result<()> {
    if !a.schema.is_empty() {
        // `cue` has the flag, but importing always conflicts with it.
        return Err(Fail::new(
            "cannot combine --schema flag with flag \"path\", \"list\", or \"files\"",
        ));
    }
    let name = match &a.name {
        Some(n) => {
            Some(regex::Regex::new(&format!("^(?:{n})$")).map_err(|e| Fail::new(e.to_string()))?)
        }
        None => None,
    };
    match a.args.split_first().map(|(m, r)| (m.as_str(), r)) {
        Some(("binary", rest)) => return crate::encodings::import_binary(a, rest),
        Some(("proto", rest)) => return crate::encodings::import_proto(a, rest),
        _ => {}
    }
    let env = Env::new()?;
    // `cue import [mode] [inputs]`: a leading mode keeps only files of that encoding.
    let (mode, rest) = match a.args.split_first() {
        Some((m, rest))
            if ["json", "jsonl", "yaml", "toml"].contains(&m.as_str())
                && !std::path::Path::new(m).exists() =>
        {
            (Some(m.as_str()), rest)
        }
        _ => (None, a.args.as_slice()),
    };
    let mut args = expand_dirs(rest, a.package.is_some(), name.as_ref())?;
    if let Some(m) = mode {
        let exts: &[&str] = match m {
            "yaml" => &[".yaml", ".yml"],
            "jsonl" => &[".jsonl", ".ldjson", ".ndjson"],
            "json" => &[".json", ".jsonl", ".ndjson", ".ldjson"],
            _ => &[".toml"],
        };
        args.retain(|f| exts.iter().any(|e| f.ends_with(e)));
    }
    let mut inp = input::classify(&env, &args)?;
    // `cue` imports the files of the instance, which it sorts by name.
    inp.data.sort_by(|x, y| x.display.cmp(&y.display));
    let single = inp.data.len() == 1;
    if !inp.cue.is_empty() || inp.stdin_cue.is_some() {
        return Err(Fail::unsupported("import of CUE files"));
    }
    let list = EvalArgs::on(a.list);
    let mut opts = cuecue::DataOptions::default();
    opts.path.clone_from(&a.path);
    opts.with_context = EvalArgs::on(a.with_context);
    // Go decodes every file (`parseArgs`) before it writes any.
    let mut pending: Vec<(&DataFile, String)> = Vec::new();
    let lang = language_version(&env, a.language_version.as_deref());
    for d in &inp.data {
        let data = d.decode()?;
        let docs: Vec<_> = data.documents().collect();
        let detected = d.interp.is_none().then(|| detect(&data)).flatten();
        if detected.is_some() && !single {
            // `cue` drops automatically detected schemas imported with other files.
            continue;
        }
        if let Some(interp) = d.interp.or(detected) {
            let (text, _) = schema(&env, a, &opts, d, &data, interp, &lang)?;
            pending.push((d, text));
            continue;
        }
        let labels = if a.path.is_empty() {
            vec![Some(Vec::new()); docs.len()]
        } else {
            let arg = format!("{}:", fmt_name(d.fmt));
            input::data_labels(&env, &[arg, d.display.clone()], &opts)?
        };
        // Null documents the labels could not be taken from are left out.
        let (docs, labels): (Vec<_>, Vec<_>) = docs
            .into_iter()
            .zip(labels)
            .filter_map(|(doc, ls)| Some((doc, ls?)))
            .unzip();
        let mut g = Gen {
            src: Some(&d.src),
            hoist: EvalArgs::on(a.recursive).then(cuetext::Hoist::default),
            ..Gen::default()
        };
        let body = if EvalArgs::on(a.files) {
            docs.iter()
                .map(|doc| cuetext::document(*doc, Some(&d.src)))
                .collect::<String>()
        } else if list {
            // One list per label path, in order of first appearance.
            let mut groups: Vec<(&Vec<String>, Vec<usize>)> = Vec::new();
            for (i, ls) in labels.iter().enumerate() {
                match groups.iter_mut().find(|(l, _)| *l == ls) {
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
            cuetext::format(&g.out)
        } else if !a.path.is_empty() {
            for (doc, ls) in docs.iter().zip(&labels) {
                head(&mut g, ls);
                g.field_value(*doc, 0);
                g.out.push('\n');
            }
            cuetext::format(&g.out)
        } else if let ([doc], Some(_)) = (docs.as_slice(), &g.hoist) {
            g.hoist = Some(cuetext::Hoist::new(*doc));
            if doc.entries().len() > 0 {
                g.fields(*doc, 0);
            } else {
                g.value(*doc, 0);
            }
            g.out.push('\n');
            cuetext::format(&g.out)
        } else if let ([doc], input::DataFmt::Ini(_)) = (docs.as_slice(), d.fmt) {
            cuetext::document_plain(*doc)
        } else if let [doc] = docs.as_slice() {
            cuetext::document(*doc, Some(&d.src))
        } else {
            return Err(Fail::new(format!(
                "path, list, or files flag needed to handle multiple objects in file {}",
                d.display
            )));
        };
        let mut text = String::new();
        if let Some(p) = &a.package {
            let _ = write!(text, "package {p}\n\n");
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
        text.push_str(&body);
        pending.push((d, text));
    }
    let mut stdout = String::new();
    for (d, text) in pending {
        out(a, d, &text, &mut stdout)?;
    }
    output::stdout(&stdout)
}

/// A JSON Schema or `OpenAPI` input of `def`/`eval`, converted to CUE.
pub(crate) struct SchemaInput {
    pub display: String,
    /// The converted file.
    pub text: String,
    /// Offsets in `text` paired with offsets in `src`, for positions.
    pub map: Vec<(u32, u32)>,
    /// The schema source.
    pub src: String,
    /// `OpenAPI` (whose title is the package doc comment) rather than JSON Schema (whose
    /// title is a file comment).
    pub openapi: bool,
}

/// The schema inputs among `def`/`eval` arguments when all of them are: `jsonschema:`/
/// `openapi:` files, or data files that `cue` detects as schemas. `None` otherwise.
pub(crate) fn schema_inputs(a: &EvalArgs) -> Result<Option<Vec<SchemaInput>>> {
    let (schemas, rest) = split_schemas(a)?;
    Ok((rest.is_empty() && !schemas.is_empty()).then_some(schemas))
}

/// Splits the arguments into schema inputs (converted to CUE) and the rest: files after a
/// `jsonschema:`/`openapi:` qualifier, and JSON/YAML files with a JSON Schema `$schema` or an
/// `OpenAPI` version, as `cue` interprets them.
pub(crate) fn split_schemas(a: &EvalArgs) -> Result<(Vec<SchemaInput>, Vec<String>)> {
    let is_schema_q = |q: &str| q.starts_with("jsonschema") || q.starts_with("openapi");
    let candidate = |x: &str| [".json", ".yaml", ".yml"].iter().any(|e| x.ends_with(e));
    if !a.args.iter().any(|x| is_schema_q(x) || candidate(x)) {
        return Ok((Vec::new(), a.args.clone()));
    }
    let env = Env::new()?;
    let mut opts = cuecue::DataOptions::default();
    opts.path.clone_from(&a.path);
    opts.with_context = EvalArgs::on(a.with_context);
    let lang = language_version(&env, a.language_version.as_deref());
    let (mut schemas, mut rest) = (Vec::new(), Vec::new());
    // A standalone qualifier applies to the files after it.
    let mut qual: Option<&str> = None;
    for x in &a.args {
        if let Some(q) = x.strip_suffix(':').filter(|q| !q.contains(['/', '.'])) {
            qual = Some(q);
            if !is_schema_q(q) {
                rest.push(x.clone());
            }
            continue;
        }
        let combined = x.split_once(':').filter(|(q, _)| is_schema_q(q));
        let (q, file) = match (combined, qual) {
            (Some((q, f)), _) => (Some(q), f),
            (None, Some(q)) if is_schema_q(q) => (Some(q), x.as_str()),
            (None, None) if candidate(x) => (None, x.as_str()),
            _ => {
                rest.push(x.clone());
                continue;
            }
        };
        let args = match q {
            Some(q) => vec![format!("{q}:"), file.to_owned()],
            None => vec![file.to_owned()],
        };
        let inp = input::classify(&env, &args)?;
        let Some(d) = inp.data.first() else {
            rest.push(x.clone());
            continue;
        };
        let data = d.decode()?;
        let Some(interp) = d.interp.or_else(|| detect(&data)) else {
            rest.push(x.clone());
            continue;
        };
        let (text, map) = schema(&env, a, &opts, d, &data, interp, &lang)?;
        schemas.push(SchemaInput {
            display: d.display.clone(),
            text,
            map,
            src: d.src.clone(),
            openapi: interp == Interp::OpenApi,
        });
    }
    Ok((schemas, rest))
}

/// Writes an imported file: to stdout (collected in `stdout`) or next to the input.
fn out(a: &EvalArgs, d: &DataFile, text: &str, stdout: &mut String) -> Result<()> {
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
    write(
        &path,
        text,
        EvalArgs::on(a.force),
        EvalArgs::on(a.dry_run),
        stdout,
    )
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

/// `cue`'s automatic interpretation of data: JSON Schema by a `json-schema.org` `$schema`,
/// `OpenAPI` by an `openapi: "3.…"` field.
fn detect(data: &cuecue_encoding::Data<'_>) -> Option<Interp> {
    let root = data.root()?;
    let field = |k: &str| {
        root.entries()
            .find(|(n, _)| n.as_str() == Some(k))
            .and_then(|(_, v)| v.as_str())
    };
    if field("$schema").is_some_and(|s| {
        s.starts_with("http://json-schema.org/") || s.starts_with("https://json-schema.org/")
    }) {
        Some(Interp::JsonSchema)
    } else if field("openapi").is_some_and(|s| s.starts_with("3.")) {
        Some(Interp::OpenApi)
    } else {
        None
    }
}

/// Converts a JSON Schema or `OpenAPI` file to CUE, placed under `-l` labels if any, with
/// the map of its offsets back to the source (empty when placed).
fn schema(
    env: &Env,
    a: &EvalArgs,
    opts: &cuecue::DataOptions,
    d: &DataFile,
    data: &cuecue_encoding::Data<'_>,
    interp: Interp,
    lang: &str,
) -> Result<(String, Vec<(u32, u32)>)> {
    use cuecue_schema::{jsonschema, openapi};
    let format = match d.fmt {
        input::DataFmt::Yaml => jsonschema::Format::Yaml,
        _ => jsonschema::Format::Json,
    };
    let pkg = if a.path.is_empty() {
        a.package.clone().unwrap_or_default()
    } else {
        String::new()
    };
    let extracted = match interp {
        Interp::JsonSchema => {
            let mut cfg = jsonschema::Config::default();
            cfg.pkg_name = pkg;
            lang.clone_into(&mut cfg.target_language_version);
            for (k, on) in &d.interp_opts {
                match k.as_str() {
                    "strict" => cfg.strict = *on,
                    "strictFeatures" => cfg.strict_features = *on,
                    "strictKeywords" => cfg.strict_keywords = *on,
                    "openOnlyWhenExplicit" => cfg.open_only_when_explicit = *on,
                    _ => {}
                }
            }
            jsonschema::extract_with_map(data, &d.display, &d.src, format, &cfg)
        }
        Interp::OpenApi => {
            let opt = |k: &str| d.interp_opts.iter().find(|(n, _)| n == k).map(|o| o.1);
            let strict = opt("strict").unwrap_or(false);
            let cfg = openapi::Config {
                pkg_name: pkg,
                strict_features: opt("strictFeatures").unwrap_or(strict),
                strict_keywords: opt("strictKeywords").unwrap_or(strict),
            };
            openapi::extract_with_map(data, &d.display, &d.src, format, &cfg)
        }
    };
    let (text, map) = extracted.map_err(|e| Fail::new(e.details().trim_end()))?;
    if a.path.is_empty() {
        return Ok((text, map));
    }
    let mut path = Vec::new();
    for l in &a.path {
        path.extend(parse_label_flag(l)?);
    }
    // Labels are evaluated in the converted schema, or with --with-context in the source.
    let values = if opts.with_context {
        let arg = format!("{}:", fmt_name(d.fmt));
        input::data_labels(env, &[arg, d.display.clone()], opts)?
            .into_iter()
            .next()
            .flatten()
            .unwrap_or_default()
    } else {
        let mut ctx = cuecue::Context::new();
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
            match ctx.export(value) {
                Ok(cuecue::Exported::String(name)) => vs.push(name),
                Ok(other) => return Err(fail(&other.to_json())),
                Err(e) => return Err(fail(&first(&e))),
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
    Ok((place(&text, &labels, a.package.as_deref()), Vec::new()))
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

fn fmt_name(f: input::DataFmt) -> &'static str {
    match f {
        input::DataFmt::Json => "json",
        input::DataFmt::Jsonl => "jsonl",
        input::DataFmt::Yaml => "yaml",
        input::DataFmt::Toml => "toml",
        input::DataFmt::Koala => "xml",
        input::DataFmt::Ini(_) => "ini",
    }
}

/// Replaces directory arguments with the data files in them (`dir/...`: recursively, which
/// needs a package name).
fn expand_dirs(args: &[String], has_pkg: bool, name: Option<&regex::Regex>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut dirs = false;
    for a in args {
        let (dir, rec) = match a.strip_suffix("/...") {
            Some(d) => (d, true),
            None if a == "..." => (".", true),
            None => (a.as_str(), false),
        };
        if !std::path::Path::new(dir).is_dir() {
            out.push(a.clone());
            continue;
        }
        dirs = true;
        if rec && !has_pkg {
            return Err(Fail::new("must specify package name with the -p flag"));
        }
        let mut files = Vec::new();
        walk(std::path::Path::new(dir), rec, &mut files);
        if let Some(re) = name {
            files.retain(|f| re.is_match(f.rsplit('/').next().unwrap_or(f)));
        }
        files.sort();
        out.extend(files);
    }
    if name.is_some() && !dirs {
        return Err(Fail::new("use of -n/--name flag without a directory"));
    }
    Ok(out)
}

fn walk(dir: &std::path::Path, rec: bool, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(['.', '_']) || name == "cue.mod" {
            continue;
        }
        if p.is_dir() {
            if rec {
                walk(&p, rec, out);
            }
        } else if [
            ".json", ".jsonl", ".ldjson", ".ndjson", ".yaml", ".yml", ".toml",
        ]
        .iter()
        .any(|x| name.ends_with(x))
        {
            out.push(p.to_string_lossy().into_owned());
        }
    }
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
        let cwd = std::env::current_dir().map_err(|e| Fail::new(e.to_string()))?;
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
