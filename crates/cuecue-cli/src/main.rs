//! `cuecue`: a command-line interface compatible with `cue` v0.18.0.
//!
//! Each subcommand matches `cue`'s flags, output bytes, error text and exit codes for what
//! the `cuecue` embedding API supports; the rest fails with a "not yet supported" error.

// `.cue` and data file extensions are case-sensitive in `cue` too.
#![allow(
    clippy::case_sensitive_file_extension_comparisons,
    clippy::too_many_lines,
    clippy::struct_excessive_bools,
    clippy::naive_bytecount
)]

mod cmd_eval;
mod cmd_fix;
mod cmd_fmt;
mod cmd_get;
mod cmd_import;
mod cmd_mod;
mod cuetext;
mod deps;
mod encodings;
mod help;
mod input;
mod output;

use std::io::Write as _;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// A failed command: the text for stderr (without the trailing newline) and the exit code.
#[derive(Debug)]
pub(crate) struct Fail {
    pub msg: String,
    pub code: u8,
}

impl Fail {
    pub(crate) fn new(msg: impl Into<String>) -> Fail {
        Fail {
            msg: msg.into(),
            code: 1,
        }
    }

    pub(crate) fn unsupported(what: &str) -> Fail {
        Fail::new(format!("{what}: not yet supported by cuecue"))
    }
}

impl From<cuecue::Error> for Fail {
    /// Errors print sorted and deduplicated, as Go's `errors.Print` does.
    fn from(mut e: cuecue::Error) -> Fail {
        if let Ok(cwd) = getwd() {
            e.sanitize(&cwd);
        }
        Fail::new(e.to_string())
    }
}

pub(crate) type Result<T, E = Fail> = std::result::Result<T, E>;

/// An OS error as Go prints it (`syscall.Errno.Error`: the C library's message starting
/// lowercase, `permission denied`), else the error's own text.
/// Go's `os.Getwd`: `$PWD` when it names the current directory (keeping a path through
/// symlinks, as the shell shows it), else the operating system's answer.
pub(crate) fn getwd() -> std::io::Result<std::path::PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let Some(pwd) = std::env::var_os("PWD").map(std::path::PathBuf::from)
            && pwd.is_absolute()
            && let (Ok(a), Ok(b)) = (std::fs::metadata(&pwd), std::fs::metadata("."))
            && a.dev() == b.dev()
            && a.ino() == b.ino()
        {
            return Ok(pwd);
        }
    }
    std::env::current_dir()
}

pub(crate) fn os_err(e: &std::io::Error) -> String {
    let s = e.to_string();
    let Some(code) = e.raw_os_error() else {
        return s;
    };
    let s = s.strip_suffix(&format!(" (os error {code})")).unwrap_or(&s);
    let mut cs = s.chars();
    cs.next()
        .map_or_else(String::new, |c| c.to_lowercase().chain(cs).collect())
}

#[derive(Parser, Debug)]
#[command(
    name = "cuecue",
    about = "cuecue evaluates, validates and exports CUE",
    disable_version_flag = true,
    disable_help_subcommand = true
)]
struct Cli {
    /// change working directory before running command (must be the first flag)
    #[arg(short = 'C', long = "chdir", global = true)]
    chdir: Vec<String>,
    /// print all available errors
    #[arg(short = 'E', long = "all-errors", global = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    all_errors: Option<bool>,
    /// proceed in the presence of errors
    #[arg(short = 'i', long = "ignore", global = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    ignore: Option<bool>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// evaluate and print a configuration
    Eval(EvalArgs),
    /// output data in a standard format
    Export(EvalArgs),
    /// validate data
    Vet(EvalArgs),
    /// print consolidated definitions
    Def(EvalArgs),
    /// rewrite packages to latest standards
    Fix(cmd_fix::FixArgs),
    /// formats CUE configuration files
    Fmt(cmd_fmt::FmtArgs),
    /// convert other formats to CUE files
    Import(EvalArgs),
    /// download packages or modules for non-CUE languages
    Get {
        #[command(subcommand)]
        cmd: cmd_get::GetCmd,
    },
    /// module maintenance
    Mod {
        #[command(subcommand)]
        cmd: cmd_mod::ModCmd,
    },
    /// print the CUE version and build information
    Version,
    /// show help text for a command or topic
    Help { topic: Vec<String> },
}

/// The flags shared by `eval`, `export`, `vet`, `def` and `import` (unused ones are rejected
/// per command, as `cue` does by not defining them).
#[derive(Args, Debug, Default, Clone)]
pub(crate) struct EvalArgs {
    pub args: Vec<String>,
    #[arg(short = 'e', long = "expression")]
    pub expression: Vec<String>,
    #[arg(long)]
    pub out: Option<String>,
    #[arg(short = 'o', long = "outfile")]
    pub outfile: Option<String>,
    #[arg(short = 'f', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub force: Option<bool>,
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub escape: Option<bool>,
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub list: Option<bool>,
    #[arg(short = 'c', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub concrete: Option<bool>,
    #[arg(short = 'a', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub all: Option<bool>,
    #[arg(short = 'H', long = "show-hidden", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub show_hidden: Option<bool>,
    #[arg(short = 'O', long = "show-optional", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub show_optional: Option<bool>,
    #[arg(short = 'A', long = "show-attributes", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub show_attributes: Option<bool>,
    #[arg(short = 's', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub simplify: Option<bool>,
    #[arg(short = 't', long = "inject")]
    pub inject: Vec<String>,
    #[arg(short = 'T', long = "inject-vars", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub inject_vars: Option<bool>,
    #[arg(short = 'p', long)]
    pub package: Option<String>,
    #[arg(short = 'l', long)]
    pub path: Vec<String>,
    #[arg(short = 'd', long)]
    pub schema: Vec<String>,
    #[arg(long = "with-context", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub with_context: Option<bool>,
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub merge: Option<bool>,
    #[arg(long = "language-version")]
    pub language_version: Option<String>,
    #[arg(long = "inline-imports", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub inline_imports: Option<bool>,
    #[arg(long = "dry-run", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub dry_run: Option<bool>,
    #[arg(long)]
    pub ext: Vec<String>,
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub files: Option<bool>,
    #[arg(short = 'n', long)]
    pub name: Option<String>,
    #[arg(short = 'R', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub recursive: Option<bool>,
    #[arg(long = "proto_path", short = 'I')]
    pub proto_path: Vec<String>,
    #[arg(long = "proto_enum")]
    pub proto_enum: Option<String>,
}

impl EvalArgs {
    pub(crate) fn on(b: Option<bool>) -> bool {
        b.unwrap_or(false)
    }
}

const VERSION: &str = "cuecue version v0.18.0

CUE language version v0.18.0
";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    if let Some(path) = help::requested(&argv[1..]) {
        return finish(help::print(&path));
    }
    let cli = match Cli::try_parse_from(&argv) {
        Ok(c) => c,
        Err(e) => return clap_error(&e),
    };
    // `-C dir` is only allowed as the very first argument.
    let first = argv.get(1).map_or("", String::as_str);
    let first_is_chdir = first == "-C"
        || first == "--chdir"
        || first.starts_with("-C=")
        || first.starts_with("--chdir=");
    for (i, dir) in cli.chdir.iter().enumerate() {
        if i > 0 || !first_is_chdir {
            return report(&Fail::new(format!(
                "invalid argument {dir:?} for \"-C, --chdir\" flag: must be the first argument"
            )));
        }
        if let Err(e) = std::env::set_current_dir(dir) {
            return report(&Fail::new(format!("chdir {dir}: {}", os_err(&e))));
        }
    }
    let res = match cli.cmd {
        None => help::print(&[]),
        Some(Cmd::Eval(a)) => cmd_eval::eval(&a, EvalArgs::on(cli.ignore)),
        Some(Cmd::Export(a)) => cmd_eval::export(&a),
        Some(Cmd::Vet(a)) => cmd_eval::vet(&a),
        Some(Cmd::Def(a)) => cmd_eval::def(&a),
        Some(Cmd::Import(a)) => cmd_import::import(&a),
        Some(Cmd::Fix(a)) => cmd_fix::fix(&a),
        Some(Cmd::Fmt(a)) => cmd_fmt::fmt(&a),
        Some(Cmd::Get { cmd }) => cmd_get::run(&cmd),
        Some(Cmd::Mod { cmd }) => cmd_mod::run(&cmd),
        Some(Cmd::Version) => output::stdout(VERSION),
        Some(Cmd::Help { topic }) => help::print(&topic),
    };
    finish(res)
}

fn finish(res: Result<()>) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => report(&f),
    }
}

fn report(f: &Fail) -> ExitCode {
    let mut err = std::io::stderr().lock();
    if !f.msg.is_empty() {
        let nl = if f.msg.ends_with('\n') { "" } else { "\n" };
        let _ = write!(err, "{}{nl}", f.msg);
    }
    ExitCode::from(f.code)
}

/// Renders clap's errors the way cobra does (`unknown flag: --x`, `unknown command "x" for "cue"`).
const MOD_HELP: &str = "Run 'cue help mod' for known subcommands.";

fn clap_error(e: &clap::Error) -> ExitCode {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let ctx = |k| match e.get(k) {
        Some(ContextValue::String(s)) => s.clone(),
        Some(ContextValue::Strings(s)) => s.join(" "),
        _ => String::new(),
    };
    // The first non-flag argument: the command `cobra` would have dispatched to.
    let cmd = std::env::args().skip(1).find(|a| !a.starts_with('-'));
    let in_mod = cmd.as_deref() == Some("mod");
    let msg = match e.kind() {
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand | ErrorKind::MissingSubcommand
            if in_mod =>
        {
            format!("mod must be run as one of its subcommands\n{MOD_HELP}")
        }
        ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            let _ = write!(std::io::stdout(), "{}", e.render());
            return ExitCode::SUCCESS;
        }
        ErrorKind::InvalidSubcommand if in_mod => format!(
            "mod must be run as one of its subcommands: unknown subcommand \"{}\"\n{MOD_HELP}",
            ctx(ContextKind::InvalidSubcommand)
        ),
        ErrorKind::UnknownArgument
            if in_mod && std::env::args().nth(2).is_none_or(|a| a.starts_with('-')) =>
        {
            format!("mod must be run as one of its subcommands\n{MOD_HELP}")
        }
        ErrorKind::InvalidValue if ctx(ContextKind::InvalidValue).is_empty() => {
            let last = std::env::args().next_back().unwrap_or_default();
            if last.starts_with("--") {
                format!("flag needs an argument: {last}")
            } else {
                let short = last.trim_start_matches('-');
                format!("flag needs an argument: '{short}' in -{short}")
            }
        }
        ErrorKind::UnknownArgument => {
            let a = ctx(ContextKind::InvalidArg);
            let a = a.split('=').next().unwrap_or_default().to_owned();
            if let Some(s) = a.strip_prefix("--") {
                format!("unknown flag: --{s}")
            } else {
                format!(
                    "unknown shorthand flag: '{}' in {a}",
                    a.trim_start_matches('-').chars().next().unwrap_or('?')
                )
            }
        }
        ErrorKind::InvalidSubcommand => {
            let c = ctx(ContextKind::InvalidSubcommand);
            let mut m = format!("unknown command \"{c}\" for \"cue\"");
            let near: Vec<String> = {
                use clap::CommandFactory as _;
                Cli::command()
                    .get_subcommands()
                    .map(|s| s.get_name().to_owned())
                    .filter(|n| levenshtein(n, &c) <= 2 || n.starts_with(c.as_str()))
                    .collect()
            };
            if !near.is_empty() {
                m.push_str("\n\nDid you mean this?\n");
                for n in near {
                    m.push('\t');
                    m.push_str(&n);
                    m.push('\n');
                }
                m.push('\n');
            }
            m
        }
        _ => e.render().to_string(),
    };
    report(&Fail::new(msg))
}

/// Edit distance, for cobra's "Did you mean this?" suggestions.
fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}
