//! `cue import`: data files (JSON, JSON Lines, YAML, TOML) to CUE files.

use std::io::Write as _;

use crate::cuetext::{self, Gen};
use crate::input::{self, Env};
use crate::{EvalArgs, Fail, Result, output};

pub(crate) fn import(a: &EvalArgs) -> Result<()> {
    if EvalArgs::on(a.recursive) || !a.schema.is_empty() {
        return Err(Fail::unsupported("import -R/-d"));
    }
    let name = match &a.name {
        Some(n) => {
            Some(regex::Regex::new(&format!("^(?:{n})$")).map_err(|e| Fail::new(e.to_string()))?)
        }
        None => None,
    };
    let env = Env::new()?;
    let args = expand_dirs(&a.args, a.package.is_some(), name.as_ref())?;
    let inp = input::classify(&env, &args)?;
    if !inp.cue.is_empty() || inp.stdin_cue.is_some() {
        return Err(Fail::unsupported(
            "import of schemas (jsonschema, openapi) and directories",
        ));
    }
    let list = EvalArgs::on(a.list);
    let mut opts = cuecue::DataOptions::default();
    opts.path.clone_from(&a.path);
    opts.with_context = EvalArgs::on(a.with_context);
    let mut stdout = String::new();
    for d in &inp.data {
        let data = d.decode()?;
        let docs: Vec<_> = data.documents().collect();
        let labels = if a.path.is_empty() {
            vec![Vec::new(); docs.len()]
        } else {
            let arg = format!("{}:", fmt_name(d.fmt));
            input::data_labels(&env, &[arg, d.display.clone()], &opts)?
        };
        let mut g = Gen {
            src: Some(&d.src),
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
        } else if let [doc] = docs.as_slice() {
            cuetext::document(*doc, Some(&d.src))
        } else {
            return Err(Fail::new(format!(
                "path, list, or files flag needed to handle multiple objects in file {}",
                d.display
            )));
        };
        let text = match &a.package {
            Some(p) => format!("package {p}\n\n{body}"),
            None => body,
        };
        match a.outfile.as_deref() {
            Some("-") => stdout.push_str(&text),
            Some(f) => write(f, &text, EvalArgs::on(a.force))?,
            None if d.display == "-" => stdout.push_str(&text),
            None => {
                let stem = d
                    .long_name
                    .rsplit_once('.')
                    .map_or(d.long_name.as_str(), |(s, _)| s);
                write(&format!("{stem}.cue"), &text, EvalArgs::on(a.force))?;
            }
        }
    }
    output::stdout(&stdout)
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

fn write(path: &str, text: &str, force: bool) -> Result<()> {
    if !force && std::path::Path::new(path).exists() {
        let _ = writeln!(
            std::io::stderr(),
            "Skipping file \"{path}\": already exists.\nUse -f to override."
        );
        return Ok(());
    }
    std::fs::write(path, text).map_err(|e| Fail::new(format!("error writing \"{path}\": {e}")))
}
