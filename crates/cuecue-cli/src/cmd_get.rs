//! `cue get crd`: Kubernetes CRDs to one CUE package per version (`cuecue-schema`).

use std::collections::BTreeSet;
use std::io::Write as _;

use clap::Subcommand;
use cuecue_schema::{crd, jsonschema::Format};

use crate::input::{self, DataFmt, Env};
use crate::{Fail, Result};

#[derive(Subcommand, Debug)]
pub(crate) enum GetCmd {
    /// convert Kubernetes CRDs to packages in the current module
    Crd {
        files: Vec<String>,
        /// CRD group to filter by
        #[arg(short = 'g', long)]
        group: Option<String>,
        /// fallback language version for input outside a module (for example, v0.17.0)
        #[arg(long = "language-version")]
        language_version: Option<String>,
    },
    /// add Go dependencies to the current module
    Go {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

pub(crate) fn run(cmd: &GetCmd) -> Result<()> {
    let GetCmd::Crd {
        files,
        group,
        language_version,
    } = cmd
    else {
        return Err(Fail::unsupported("cue get go"));
    };
    if files.is_empty() {
        return Err(Fail::new("must specify at least one file"));
    }
    let env = Env::new()?;
    let inp = input::classify(&env, files)?;
    if let Some(f) = files.iter().find(|f| {
        let ext = f.rsplit_once('.').map(|(_, e)| e);
        ext.is_some_and(|e| e != "cue" && !e.contains('/')) && !std::path::Path::new(f).is_dir()
    }) && !inp.cue.is_empty()
    {
        let ext = f.rsplit_once('.').map_or("", |(_, e)| e);
        return Err(Fail::new(format!("unknown file extension .{ext}")));
    }
    if !inp.cue.is_empty() || inp.stdin_cue.is_some() {
        return Err(Fail::new("input must be individual files not packages"));
    }
    let cfg = crd::Config {
        target_language_version: crate::cmd_import::language_version(
            &env,
            language_version.as_deref(),
        ),
        definition: true,
    };
    let mut group = group.clone().unwrap_or_default();
    let auto = group.is_empty();
    let mut groups = BTreeSet::new();
    let mut err = std::io::stderr().lock();
    for d in &inp.data {
        let data = d.decode()?;
        let format = if d.fmt == DataFmt::Yaml {
            Format::Yaml
        } else {
            Format::Json
        };
        let crds = crd::extract(&data, &d.display, &d.src, format, &cfg)
            .map_err(|e| Fail::new(e.details().trim_end()))?;
        for c in crds {
            if auto {
                groups.insert(c.group.clone());
                if group.is_empty() {
                    group.clone_from(&c.group);
                }
            }
            if c.group != group {
                continue;
            }
            for v in &c.versions {
                let path = format!("{}/{}.cue", v.name, c.singular);
                let _ = writeln!(err, "writing {path}");
                std::fs::create_dir_all(&v.name)
                    .and_then(|()| std::fs::write(&path, &v.source))
                    .map_err(|e| Fail::new(format!("open {path}: {e}")))?;
            }
        }
    }
    if groups.len() > 1 {
        let g: Vec<_> = groups.into_iter().collect();
        return Err(Fail::new(format!(
            "multiple CRD groups found: {}",
            g.join(" ")
        )));
    }
    Ok(())
}
