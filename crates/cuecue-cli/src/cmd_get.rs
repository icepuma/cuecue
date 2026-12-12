//! `cue get go` and `cue get crd`: Kubernetes CRDs to one CUE package per version (`cuecue-schema`).

use std::collections::BTreeSet;
use std::io::Write as _;

use clap::Subcommand;
use cuecue_schema::{crd, jsonschema::Format};

use crate::input::{self, Env};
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
    Go(GoArgs),
}

#[derive(clap::Args, Debug)]
pub(crate) struct GoArgs {
    #[arg(long)]
    local: bool,
    #[arg(short = 'p', long)]
    package: Option<String>,
    #[arg(long)]
    outfile: Option<String>,
    #[arg(long)]
    language_version: Option<String>,
    #[arg(long, default_value = "json,yaml")]
    codec: String,
    #[arg(long, value_delimiter = ',')]
    omit: Vec<String>,
    #[arg(short = 'e', long, default_value = "")]
    exclude: String,
    #[arg(short, long)]
    verbose: bool,
    packages: Vec<String>,
}

fn go(a: &GoArgs) -> Result<()> {
    if a.local && a.outfile.is_some() {
        return Err(Fail::new("--local and --outfile are mutually exclusive"));
    }
    let env = Env::new()?;
    let fs = cuecue::OsFs::new(&env.root);
    let loader = cuecue::Loader::new(&fs, &env.cwd);
    let root = env.root.join(loader.module_root().unwrap_or(&env.cwd));
    let version = crate::cmd_import::language_version(&env, a.language_version.as_deref());
    if let Some(v) = &a.language_version {
        cuecue_syntax::version::check_language_version(v).map_err(Fail::new)?;
    }
    if loader.module().is_some() {
        for entry in std::fs::read_dir(".").map_err(|e| Fail::new(e.to_string()))? {
            let name = entry.map_err(|e| Fail::new(e.to_string()))?.file_name();
            let path = std::path::Path::new(&env.cwd).join(&name);
            if path.extension().is_some_and(|s| s == "cue") && env.root.join(&path).is_file() {
                let src = std::fs::read_to_string(&name).map_err(|e| Fail::new(e.to_string()))?;
                let parsed = cuecue_syntax::parse_file(&src, cuecue_syntax::FileId(0));
                if let Some((off, msg)) =
                    loader.version_attr_error(&path.to_string_lossy(), &src, &parsed.ast)
                {
                    let lc = cuecue_syntax::SourceMap::new(&src).line_col(off);
                    return Err(Fail::new(format!(
                        "{msg}:\n    ./{}:{}:{}",
                        name.display(),
                        lc.line,
                        lc.col
                    )));
                }
            }
        }
    }
    if !a.exclude.is_empty() {
        eprintln!("Flag --exclude has been deprecated, use --omit instead");
    }
    let cfg = cuecue_tools::getgo::Config {
        root: &root,
        version: &version,
        local: a.local,
        package: a.package.as_deref(),
        outfile: a.outfile.as_deref(),
        codec: &a.codec,
        omit: &a.omit,
        exclude: &a.exclude,
        verbose: a.verbose,
    };
    cuecue_tools::getgo::extract(&cfg, &a.packages).map_err(Fail::new)
}

pub(crate) fn run(cmd: &GetCmd) -> Result<()> {
    let (files, group, language_version) = match cmd {
        GetCmd::Go(a) => return go(a),
        GetCmd::Crd {
            files,
            group,
            language_version,
        } => (files, group, language_version),
    };
    if files.is_empty() {
        return Err(Fail::new("must specify at least one file"));
    }
    let env = Env::new()?;
    let inp = input::classify(&env, files)?;
    if inp.cue {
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
        let format = if d.kind() == cuecue_load::FileKind::Yaml {
            Format::Yaml
        } else {
            Format::Json
        };
        let crds = crd::extract(&data, &d.display, d.src(), format, &cfg)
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
