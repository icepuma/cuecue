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
    // Labels are evaluated in the converted schema, or with --with-context in the source.
    let labels = if opts.with_context {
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
        let mut ls = Vec::new();
        for label in &a.path {
            // A full path (`#A: "b":`): identifiers are literal labels.
            if let Some(path) = label.strip_suffix(':') {
                // ponytail: splits on every ':', so quoted labels must not contain one.
                for seg in path.split(':').map(str::trim) {
                    if seg.starts_with('"') {
                        let value = ctx.compile_expr(root, seg)?;
                        if let Ok(cuecue::Exported::String(name)) = ctx.export(value) {
                            ls.push(name);
                        }
                    } else {
                        ls.push(seg.to_owned());
                    }
                }
                continue;
            }
            let fail = |m: &str| Fail::new(format!("error evaluating label {label}: {m}"));
            let value = ctx
                .compile_expr(root, label)
                .map_err(|e| fail(&first(&e)))?;
            match ctx.export(value) {
                Ok(cuecue::Exported::String(name)) => ls.push(name),
                Ok(other) => return Err(fail(&other.to_json())),
                Err(e) => return Err(fail(&first(&e))),
            }
        }
        ls
    };
    Ok((place(&text, &labels, a.package.as_deref()), Vec::new()))
}

/// `labels: { file body }`, with the file's imports and leading comments kept outside.
// ponytail: line-based split of the generated file; enough for extractor output, which
// starts with comments, then imports.
fn place(text: &str, labels: &[String], pkg: Option<&str>) -> String {
    let mut head = String::new();
    let mut imports = String::new();
    let mut body = String::new();
    let mut in_import = false;
    let mut leading = true;
    for line in text.lines() {
        if in_import {
            imports.push_str(line);
            imports.push('\n');
            in_import = line != ")";
        } else if line.starts_with("import ") {
            imports.push_str(line);
            imports.push('\n');
            in_import = line.ends_with('(');
        } else if leading && (line.starts_with("//") || line.is_empty()) {
            if line.starts_with("//") {
                head.push_str(line);
                head.push('\n');
            }
        } else {
            leading = false;
            body.push_str(line);
            body.push('\n');
        }
    }
    // The title comment leads: as the package's doc comment, else a file comment.
    let mut out = head;
    if let Some(p) = pkg {
        let _ = write!(out, "package {p}\n\n");
    } else if !out.is_empty() && !imports.is_empty() {
        out.push('\n');
    }
    if !imports.is_empty() {
        out.push_str(&imports);
        out.push('\n');
    }
    for l in labels {
        // Identifiers from full paths (`#Person:`) stay as written.
        let ident = l.trim_start_matches(['#', '_']);
        if !ident.is_empty()
            && ident.len() < l.len()
            && ident
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        {
            out.push_str(l);
        } else {
            out.push_str(&cuetext::label(l));
        }
        out.push_str(": ");
    }
    out.push_str("{\n");
    out.push_str(&body);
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
