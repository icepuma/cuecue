//! `cue import`: data files (JSON, JSON Lines, YAML, TOML) to CUE files.

use std::io::Write as _;

use crate::cuetext::{self, Gen};
use crate::input::{self, Env};
use crate::{EvalArgs, Fail, Result, output};

pub(crate) fn import(a: &EvalArgs) -> Result<()> {
    if !a.path.is_empty() || EvalArgs::on(a.with_context) || EvalArgs::on(a.recursive) {
        return Err(Fail::unsupported("import -l/--with-context/-R"));
    }
    if EvalArgs::on(a.files) || !a.schema.is_empty() {
        return Err(Fail::unsupported("import --files/-d"));
    }
    let env = Env::new()?;
    let inp = input::classify(&env, &a.args)?;
    if !inp.cue.is_empty() || inp.stdin_cue.is_some() {
        return Err(Fail::unsupported(
            "import of schemas (jsonschema, openapi) and directories",
        ));
    }
    for d in &inp.data {
        let data = d.decode()?;
        let docs: Vec<_> = data.documents().collect();
        let body = if EvalArgs::on(a.list) {
            let mut g = Gen {
                src: Some(&d.src),
                ..Gen::default()
            };
            g.out.push('[');
            for (i, doc) in docs.iter().enumerate() {
                if i > 0 {
                    g.out.push_str(", ");
                }
                g.value(*doc, 0);
            }
            g.out.push_str("]\n");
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
            Some("-") => output::stdout(&text)?,
            Some(f) => write(f, &text, EvalArgs::on(a.force))?,
            None if d.display == "-" => output::stdout(&text)?,
            None => {
                let stem = d
                    .long_name
                    .rsplit_once('.')
                    .map_or(d.long_name.as_str(), |(s, _)| s);
                write(&format!("{stem}.cue"), &text, EvalArgs::on(a.force))?;
            }
        }
    }
    Ok(())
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
