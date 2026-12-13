//! Go's modedit.go records flag operations in command-line order.
use super::{
    ReplaceEdit, edit_local, err, language, module_file, module_root, read, source_kind,
    write_if_changed,
};
use crate::{Fail, Result};
use cuecue_registry::{ModFile, Version, check_path, check_replacement};

pub(crate) const FLAGS: [&str; 8] = [
    "module",
    "language-version",
    "source",
    "drop-source",
    "require",
    "drop-require",
    "replace",
    "drop-replace",
];

#[derive(Debug, Default)]
pub(crate) struct Args(Vec<(usize, &'static str, String)>);

impl clap::Args for Args {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        cmd.args(FLAGS.map(|name| {
            let arg = clap::Arg::new(name)
                .long(name)
                .action(clap::ArgAction::Append);
            if name == "drop-source" {
                arg.num_args(0..=1)
                    .require_equals(true)
                    .default_missing_value("true")
            } else {
                arg
            }
        }))
    }

    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        Self::augment_args(cmd)
    }
}

impl clap::FromArgMatches for Args {
    fn from_arg_matches(m: &clap::ArgMatches) -> clap::error::Result<Self> {
        let mut args = Self::default();
        args.update_from_arg_matches(m)?;
        Ok(args)
    }

    fn update_from_arg_matches(&mut self, m: &clap::ArgMatches) -> clap::error::Result<()> {
        self.0.clear();
        for name in FLAGS {
            if let (Some(indices), Some(values)) = (m.indices_of(name), m.get_many::<String>(name))
            {
                self.0
                    .extend(indices.zip(values).map(|(i, v)| (i, name, v.clone())));
            }
        }
        self.0.sort_unstable_by_key(|arg| arg.0);
        Ok(())
    }
}

pub(crate) enum Edit {
    Module(String),
    Language(String),
    Source(Option<String>),
    Require(Version),
    DropRequire(String),
    Replace(ReplaceEdit),
}

/// Validate each flag before opening the module. Shell completion uses the same checks.
pub(crate) fn parse(name: &str, value: &str) -> Result<Edit> {
    let invalid = |msg: String| {
        Fail::new(format!(
            "invalid argument {} for \"--{name}\" flag: {msg}",
            crate::tool::go_quote(value)
        ))
    };
    match name {
        "module" | "drop-require" => {
            check_path(value).map_err(|e| invalid(e.to_string()))?;
            Ok(if name == "module" {
                Edit::Module(value.into())
            } else {
                Edit::DropRequire(value.into())
            })
        }
        "language-version" => language(value)
            .map(Edit::Language)
            .map_err(|e| invalid(e.msg)),
        "source" => source_kind(value)
            .map(|s| Edit::Source(Some(s)))
            .map_err(|e| invalid(e.msg)),
        "drop-source" => {
            if !cuecue_stdlib::text::strconv::parse_bool(value)
                .map_err(|e| invalid(e.to_string()))?
            {
                return Err(invalid("cannot set --drop-source to false".into()));
            }
            Ok(Edit::Source(None))
        }
        "require" => Version::parse(value)
            .map(Edit::Require)
            .map_err(|e| invalid(e.to_string())),
        "replace" | "drop-replace" => {
            let (old, replacement) = if name == "replace" {
                let (old, repl) = value.split_once('=').ok_or_else(|| invalid(
                    format!("invalid replace {value:?}: missing '=' (want path@majorversion=replacement)")
                ))?;
                (old, Some(repl))
            } else {
                (value, None)
            };
            let v = Version::new(old, "").map_err(|e| invalid(e.to_string()))?;
            if let Some(repl) = replacement {
                check_replacement(repl)
                    .map_err(|e| invalid(format!("invalid replacement {repl:?}: {e}")))?;
            }
            Ok(Edit::Replace((
                v.path().into(),
                replacement.map(str::to_owned),
            )))
        }
        _ => unreachable!("registered edit flag"),
    }
}

pub(super) fn run(args: &Args) -> Result<()> {
    let edits = args
        .0
        .iter()
        .map(|(_, name, v)| parse(name, v))
        .collect::<Result<Vec<_>>>()?;
    let root = module_root()?;
    let mut mf = read(&root)?;
    let mut replaces = Vec::new();
    for edit in edits {
        match edit {
            Edit::Module(m) => mf.module = m,
            Edit::Language(v) => mf.language = Some(v),
            Edit::Source(kind) => mf.source = kind,
            Edit::Require(v) => {
                v.version()
                    .clone_into(&mut mf.deps.entry(v.path().to_owned()).or_default().version);
            }
            Edit::DropRequire(key) => {
                mf.deps.remove(&key);
            }
            Edit::Replace(repl) => replaces.push(repl),
        }
    }
    // modfile.Format checks the result before writing either file.
    let data = mf.format();
    ModFile::parse_non_strict(data.as_bytes(), "").map_err(err)?;
    write_if_changed(&module_file(&root), &data)?;
    if !replaces.is_empty() {
        edit_local(&root, &mf, &replaces)?;
    }
    Ok(())
}
