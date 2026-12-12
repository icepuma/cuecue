//! `cue trim` (Go's `cmd/cue/cmd/trim.go`).

use clap::Args;
use cuecue_format::FormatOptions;
use cuecue_syntax::version;
use cuecue_tools::SourceFile;
use cuecue_tools::diff;
use cuecue_tools::trim::{self, TrimFile};

use crate::input::{self, Env, LoadOpts};
use crate::{Fail, Result};

#[derive(Args, Debug)]
pub(crate) struct TrimArgs {
    args: Vec<String>,
    /// filename or - for stdout with optional file prefix
    #[arg(short = 'o', long = "outfile")]
    outfile: Option<String>,
    /// overwrite existing regular files
    #[arg(short = 'f', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    force: Option<bool>,
    /// simplify output
    #[arg(short = 's', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    simplify: Option<bool>,
    /// trace computation
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    trace: Option<bool>,
    /// only run simulation
    #[arg(short = 'n', long = "dry-run", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    dry_run: Option<bool>,
    /// fallback language version for input outside a module (for example, v0.17.0)
    #[arg(long = "language-version")]
    language_version: Option<String>,
}

fn on(b: Option<bool>) -> bool {
    b.unwrap_or(false)
}

/// Go's `runTrim`.
pub(crate) fn trim(a: &TrimArgs, ignore: bool) -> Result<()> {
    let env = Env::new()?;
    let opts = LoadOpts {
        language_version: a.language_version.as_deref(),
        ..LoadOpts::default()
    };
    let (insts, mut ctx) = input::instances(&env, &a.args, &opts)?;
    let built = ctx.build_instances(insts, &cuecue::ArgOptions::default())?;
    if !ignore {
        for s in &built.values {
            ctx.validate(s.value, false)
                .map_err(|e| Fail::new(e.to_string()))?;
        }
    }

    let dst = a.outfile.clone().unwrap_or_default();
    if !dst.is_empty() && dst != "-" && !on(a.force) && std::fs::symlink_metadata(&dst).is_ok() {
        return Err(Fail::new(format!(
            "error writing \"{dst}\": file already exists"
        )));
    }

    // Trim every instance's files, keeping the trees for the check and the output.
    let mut trimmed: Vec<Vec<SourceFile<'_>>> = Vec::new();
    let mut overlay = std::collections::BTreeMap::new();
    let mut stdin = None;
    for s in &built.values {
        let inst = &built.instances[s.instance];
        // Files outside the instance's directory (of ancestor directories) are left alone;
        // files named as arguments are all trimmed.
        let dir = format!("{}/", inst.dir.trim_end_matches('/'));
        let user = inst.import_path.is_empty();
        let mut parsed = Vec::new();
        for f in &inst.files {
            let v = f.language_version.as_deref().unwrap_or(version::LATEST);
            let sf = SourceFile::parse(&f.src, Some(v)).map_err(|d| {
                Fail::new(d.first().map_or_else(String::new, |d| d.message.clone()))
            })?;
            parsed.push(sf);
        }
        let mut tfs: Vec<TrimFile<'_, '_>> = inst
            .files
            .iter()
            .zip(parsed.iter_mut())
            .map(|(f, file)| TrimFile {
                path: &f.path,
                file,
                trim: user || f.path.starts_with(&dir),
            })
            .collect();
        trim::files_with_imports(
            &mut ctx,
            s.value,
            &mut tfs,
            inst.imports.iter().map(|(_, dep)| dep.as_ref()),
        )
        .map_err(|es| Fail::new(es.into_iter().map(|e| e.msg).collect::<Vec<_>>().join("\n")))?;
        for (f, sf) in inst.files.iter().zip(&mut parsed) {
            let b = cuecue_format::print(&mut sf.tree, sf.root, &FormatOptions::default());
            if f.path == "-" {
                // The overlay cannot hold stdin, so reload it from the trimmed file.
                stdin = Some(b);
            } else {
                overlay.insert(f.path.clone(), b);
            }
        }
        trimmed.push(parsed);
    }

    // Reload the trimmed files and check they evaluate as before. They are built in the
    // same context, so the values compare; main instances never share a package there.
    let reopts = LoadOpts {
        language_version: a.language_version.as_deref(),
        overlay,
        stdin,
        ..LoadOpts::default()
    };
    let (tinsts, _) = input::instances(&env, &a.args, &reopts)?;
    let tbuilt = ctx.build_instances(tinsts, &cuecue::ArgOptions::default())?;
    if tbuilt.values.len() != built.values.len() {
        return Err(Fail::new("unexpected number of new instances"));
    }
    if !ignore {
        for s in &tbuilt.values {
            ctx.validate(s.value, false)
                .map_err(|e| Fail::new(e.to_string()))?;
        }
        for (s, t) in built.values.iter().zip(&tbuilt.values) {
            let (k, script) = diff::FINAL.diff(&mut ctx, s.value, t.value);
            if k != diff::DiffKind::Identity {
                let mut text = script.map_or_else(String::new, |es| diff::print(&mut ctx, &es));
                text.push_str("Aborting trim, output differs after trimming. This is a bug! Use -i to force trim.\n");
                text.push_str("You can file a bug here: https://cuelang.org/issues/new?assignees=&labels=NeedsInvestigation&template=bug_report.md&title=\n");
                crate::output::stdout(&text)?;
                return Err(Fail::new(""));
            }
        }
    }

    if on(a.dry_run) {
        return Ok(());
    }
    let fmt = FormatOptions {
        simplify: on(a.simplify),
        ..FormatOptions::default()
    };
    let mut out = String::new();
    for (s, parsed) in built.values.iter().zip(&mut trimmed) {
        let inst = &built.instances[s.instance];
        for (f, sf) in inst.files.iter().zip(parsed.iter_mut()) {
            let b = cuecue_format::print(&mut sf.tree, sf.root, &fmt);
            // Trimmed stdin goes to stdout unless an output file is given.
            if dst == "-" || (dst.is_empty() && f.path == "-") {
                out.push_str(&b);
                continue;
            }
            let (path, old) = if dst.is_empty() {
                (env.root.join(&f.path), Some(f.src.as_str()))
            } else {
                (std::path::PathBuf::from(&dst), None)
            };
            if old == Some(b.as_str()) {
                continue;
            }
            std::fs::write(&path, &b).map_err(|e| Fail::new(e.to_string()))?;
        }
    }
    crate::output::stdout(&out)
}
