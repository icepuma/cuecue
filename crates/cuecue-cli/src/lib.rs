//! `cuecue`: a command-line interface compatible with `cue` v0.18.0.

// `.cue` and data file extensions are case-sensitive in `cue` too.
#![allow(
    clippy::case_sensitive_file_extension_comparisons,
    clippy::too_many_lines,
    clippy::struct_excessive_bools,
    clippy::naive_bytecount
)]

mod cmd_add;
mod cmd_cmd;
mod cmd_completion;
mod cmd_eval;
mod cmd_exp;
mod cmd_fix;
mod cmd_fmt;
mod cmd_get;
mod cmd_import;
mod cmd_login;
mod cmd_lsp;
mod cmd_mod;
mod cmd_refactor;
mod cmd_trim;
mod cuetext;
mod deps;
mod encodings;
mod help;
mod input;
mod output;
#[cfg(unix)]
mod profile;
mod shell_complete;
mod signal;
mod stats;
mod tool;

use std::io::Write as _;
use std::process::ExitCode;

use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use cmd_mod::ModCmd;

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
}

impl From<cuecue::Error> for Fail {
    /// Errors print sorted and deduplicated, as Go's `errors.Print` does.
    fn from(mut e: cuecue::Error) -> Fail {
        if let Ok(cwd) = crate::input::getwd() {
            e.sanitize(&cwd);
        }
        Fail::new(e.to_string())
    }
}

pub(crate) type Result<T, E = Fail> = std::result::Result<T, E>;

pub(crate) use cuecue_load::os_err;

#[derive(Parser, Debug)]
#[command(
    name = "cuecue",
    about = "cuecue evaluates, validates and exports CUE",
    disable_version_flag = true,
    disable_help_flag = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[arg(short = 'h', long = "help", global = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    help: Option<bool>,
    /// change working directory before running command (must be the first flag)
    #[arg(short = 'C', long = "chdir", global = true)]
    chdir: Vec<String>,
    /// print all available errors
    #[arg(short = 'E', long = "all-errors", global = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    all_errors: Option<bool>,
    /// proceed in the presence of errors
    #[arg(short = 'i', long = "ignore", global = true, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    ignore: Option<bool>,
    #[cfg(unix)]
    #[arg(long, global = true, hide = true, default_value = "")]
    cpuprofile: String,
    #[cfg(unix)]
    #[arg(long, global = true, hide = true, default_value = "")]
    memprofile: String,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    Lsp(cmd_lsp::LspArgs),
    /// run a user-defined workflow command
    #[command(name = "cmd")]
    Custom(cmd_cmd::CmdArgs),
    /// Generate completion script
    Completion {
        shells: Vec<String>,
    },
    /// evaluate and print a configuration
    Eval(EvalArgs),
    /// output data in a standard format
    Export {
        #[command(flatten)]
        args: RenderArgs,
        #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        escape: Option<bool>,
    },
    /// validate data
    Vet {
        #[command(flatten)]
        args: InputArgs,
        #[command(flatten)]
        injection: InjectionArgs,
        #[arg(short = 'c', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        concrete: Option<bool>,
    },
    /// print consolidated definitions
    Def {
        #[command(flatten)]
        args: RenderArgs,
        #[arg(short = 'A', long = "show-attributes", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        show_attributes: Option<bool>,
        #[arg(long = "inline-imports", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        inline_imports: Option<bool>,
    },
    /// experimental commands
    #[command(hide = true)]
    Exp {
        #[command(subcommand)]
        cmd: cmd_exp::ExpCmd,
    },
    /// rewrite packages to latest standards
    Fix(cmd_fix::FixArgs),
    /// remove superfluous fields
    Trim(cmd_trim::TrimArgs),
    /// bulk append to CUE files
    #[command(hide = true)]
    Add(cmd_add::AddArgs),
    /// refactor and rewrite CUE code
    #[command(hide = true)]
    Refactor {
        #[command(subcommand)]
        cmd: cmd_refactor::RefactorCmd,
    },
    /// formats CUE configuration files
    Fmt(cmd_fmt::FmtArgs),
    /// convert other formats to CUE files
    Import(ImportArgs),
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
    /// log into a CUE registry
    Login(cmd_login::LoginArgs),
    /// print the CUE version and build information
    Version {
        args: Vec<String>,
    },
    /// show help text for a command or topic
    Help {
        topic: Vec<String>,
    },
}

#[derive(Args, Debug)]
pub(crate) struct InputArgs {
    pub args: Vec<String>,
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub list: Option<bool>,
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
    #[arg(long = "proto_path", short = 'I')]
    pub proto_path: Vec<String>,
    #[arg(long = "proto_enum")]
    pub proto_enum: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct InjectionArgs {
    #[arg(short = 't', long = "inject")]
    pub inject: Vec<String>,
    #[arg(short = 'T', long = "inject-vars", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub inject_vars: Option<bool>,
}

#[derive(Args, Debug)]
pub(crate) struct RenderArgs {
    #[command(flatten)]
    pub input: InputArgs,
    #[command(flatten)]
    pub injection: InjectionArgs,
    #[arg(short = 'e', long = "expression")]
    pub expression: Vec<String>,
    #[arg(long)]
    pub out: Option<String>,
    #[arg(short = 'o', long = "outfile")]
    pub outfile: Option<String>,
    #[arg(short = 'f', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub force: Option<bool>,
}

#[derive(Args, Debug)]
pub(crate) struct EvalArgs {
    #[command(flatten)]
    pub render: RenderArgs,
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
}

#[derive(Args, Debug)]
pub(crate) struct ImportArgs {
    #[command(flatten)]
    pub input: InputArgs,
    #[arg(short = 'o', long = "outfile")]
    pub outfile: Option<String>,
    #[arg(short = 'f', long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    pub force: Option<bool>,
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
}

fn on(b: Option<bool>) -> bool {
    b.unwrap_or(false)
}

const VERSION: &str = "cuecue version v0.18.0

CUE language version v0.18.0
";

/// Cobra's Command.Find uses the first argument that is neither a flag nor its value.
fn command_index(argv: &[String]) -> Option<usize> {
    // Root flags without a value (Go's `NoOptDefVal`): `-E`, `-i`, `-h`.
    let no_value = |name: &str| matches!(name, "E" | "all-errors" | "i" | "ignore" | "h" | "help");
    let mut i = 1;
    while i < argv.len() {
        let s = argv[i].as_str();
        let rest = argv.len() - i - 1;
        if s == "--" {
            return None;
        }
        let takes_value = if let Some(l) = s.strip_prefix("--") {
            !l.contains('=') && !no_value(l)
        } else {
            s.len() == 2 && s.starts_with('-') && !no_value(&s[1..])
        };
        if takes_value {
            if rest <= 1 {
                return None;
            }
            i += 2;
            continue;
        }
        if !s.is_empty() && !s.starts_with('-') {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub use stats::StatsFiles;

/// Run the command with process counters or with the test runner's counter files.
pub fn run(files: &StatsFiles) -> ExitCode {
    let bench = stats::Bench::start();
    let code = dispatch(files);
    if let Some(b) = bench {
        b.finish(files);
    }
    code
}

// pflag consumes the next word even if it starts with a dash. Scalar flags
// take their last value. Append flags retain all occurrences.
fn command(cmd: clap::Command) -> clap::Command {
    cmd.args_override_self(true)
        .subcommand_required(false)
        .arg_required_else_help(false)
        .mut_args(|arg| {
            if arg.is_positional() {
                return arg;
            }
            if arg.get_value_parser().type_id() == clap::value_parser!(bool).type_id() {
                let short = arg
                    .get_short()
                    .map_or_else(String::new, |c| format!("-{c}, "));
                let name = format!("{short}--{}", arg.get_long().unwrap_or_default());
                return arg.value_parser(move |v: &str| {
                    cuecue_stdlib::text::strconv::parse_bool(v).map_err(|_| {
                        format!(
                            "invalid argument {} for \"{name}\" flag: must be true or false",
                            tool::go_quote(v)
                        )
                    })
                });
            }
            arg.allow_hyphen_values(true)
        })
        .mut_subcommands(command)
}

fn dispatch(files: &StatsFiles) -> ExitCode {
    let mut argv: Vec<String> = std::env::args().collect();
    // `-C dir` is only allowed as the very first argument.
    let first = argv.get(1).map_or("", String::as_str);
    let first_is_chdir = first == "-C"
        || first == "--chdir"
        || first.starts_with("-C=")
        || first.starts_with("--chdir=");
    let mut completion = None;
    if let Some(i) = command_index(&argv) {
        if matches!(argv[i].as_str(), "__complete" | "__completeNoDesc") {
            // Pass the unfinished command line through, including --help.
            // Global flags before the request still apply, in particular -C.
            completion = Some(argv.split_off(i));
        } else {
            // Flags before the command belong to it (cue -t prod cmd tag).
            argv[1..=i].rotate_right(1);
        }
    }
    if argv.get(1).is_some_and(|s| s == "lsp") {
        cmd_lsp::legacy_args(&mut argv[2..]);
    }
    let mut matches = match command(Cli::command()).try_get_matches_from(&argv) {
        Ok(m) => m,
        Err(e) => return clap_error(&e, &argv[1..]),
    };
    for (i, dir) in matches
        .get_many::<String>("chdir")
        .into_iter()
        .flatten()
        .enumerate()
    {
        if i > 0 || !first_is_chdir {
            return report(&Fail::new(format!(
                "invalid argument {dir:?} for \"-C, --chdir\" flag: must be the first argument"
            )));
        }
        if let Err(e) = std::env::set_current_dir(dir) {
            return report(&Fail::new(format!("chdir {dir}: {}", os_err(&e))));
        }
    }
    if matches.get_one::<bool>("help") == Some(&true) {
        return finish(help::print_flag(&help::path(&matches)));
    }
    let cli = match Cli::from_arg_matches_mut(&mut matches) {
        Ok(c) => c,
        Err(e) => return clap_error(&e, &argv[1..]),
    };
    // Cobra stops looking for child commands at --. The help command can
    // still look up ordinary commands, but additional topics are children.
    if let Some(Cmd::Help { topic }) = &cli.cmd
        && let Some(first) = topic.first()
        && help::topic_name(first).is_some()
        && !argv
            .iter()
            .skip(2)
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == first)
    {
        return finish(help::unknown(topic));
    }
    if let Some(request) = completion {
        return finish(shell_complete::run(
            &request[1..],
            request[0] == "__complete",
        ));
    }
    // Cobra runs ExactArgs and OnlyValidArgs before the command hook.
    let exact_one = match &cli.cmd {
        Some(Cmd::Completion { shells }) => Some(shells),
        Some(Cmd::Mod {
            cmd:
                ModCmd::Upgrade { version, .. }
                | ModCmd::Publish { version, .. }
                | ModCmd::Rename {
                    new_module_path: version,
                },
        }) => Some(version),
        _ => None,
    };
    if let Some(args) = exact_one
        && args.len() != 1
    {
        return report(&Fail::new(format!(
            "accepts 1 arg(s), received {}",
            args.len()
        )));
    }
    if let Some(Cmd::Completion { shells }) = &cli.cmd
        && !SHELLS.contains(&shells[0].as_str())
    {
        return report(&Fail::new(format!(
            "invalid argument {} for \"cue completion\"",
            tool::go_quote(&shells[0])
        )));
    }
    // Go's `mkRunE`: every command but help checks `CUE_EXPERIMENT`, then `CUE_DEBUG`,
    // before it runs.
    if !matches!(cli.cmd, None | Some(Cmd::Help { .. })) {
        let checked = cuecue_syntax::version::global_experiments(
            &std::env::var("CUE_EXPERIMENT").unwrap_or_default(),
        )
        .and_then(|_| cuecue::DebugFlags::parse(&std::env::var("CUE_DEBUG").unwrap_or_default()));
        if let Err(e) = checked {
            return report(&Fail::new(e));
        }
    }
    // Go's `mkRunE`: the stats file is checked before the command runs, and the stats are
    // written after it, whether it failed or not.
    let stats = match &cli.cmd {
        None | Some(Cmd::Help { .. }) => None,
        Some(_) => match stats::encoder() {
            Ok(s) => s,
            Err(f) => return report(&f),
        },
    };
    #[cfg(unix)]
    let res = profile::run(cli);
    #[cfg(not(unix))]
    let res = run_cmd(cli);
    if let Some(s) = stats
        && let Err(f) = stats::write(&s, files)
    {
        return report(&f);
    }
    finish(res)
}

const SHELLS: [&str; 4] = ["bash", "zsh", "fish", "powershell"];

fn run_cmd(cli: Cli) -> Result<()> {
    match cli.cmd {
        None => help::print(&[]),
        Some(Cmd::Completion { shells }) => {
            let script = cmd_completion::script(&shells[0]).expect("validated shell");
            output::stdout(&script)
        }
        Some(Cmd::Custom(a)) => cmd_cmd::run(&a),
        Some(Cmd::Eval(a)) => cmd_eval::eval(&a, on(cli.ignore)),
        Some(Cmd::Export { args, escape }) => cmd_eval::export(&args, on(escape)),
        Some(Cmd::Vet {
            args,
            injection,
            concrete,
        }) => cmd_eval::vet(&args, &injection, concrete),
        Some(Cmd::Def {
            args,
            inline_imports,
            ..
        }) => cmd_eval::def(&args, on(inline_imports)),
        Some(Cmd::Import(a)) => cmd_import::import(&a),
        Some(Cmd::Exp { cmd }) => cmd_exp::run(&cmd),
        Some(Cmd::Fix(a)) => cmd_fix::fix(&a),
        Some(Cmd::Fmt(a)) => cmd_fmt::fmt(&a),
        Some(Cmd::Trim(a)) => cmd_trim::trim(&a, on(cli.ignore)),
        Some(Cmd::Refactor { cmd }) => cmd_refactor::run(&cmd),
        Some(Cmd::Add(a)) => cmd_add::add(&a),
        Some(Cmd::Get { cmd }) => cmd_get::run(&cmd),
        Some(Cmd::Mod { cmd }) => cmd_mod::run(&cmd),
        Some(Cmd::Login(a)) => cmd_login::login(&a),
        Some(Cmd::Lsp(a)) => cmd_lsp::run(&a),
        Some(Cmd::Version { .. }) => output::stdout(VERSION),
        Some(Cmd::Help { topic }) => help::print(&topic),
    }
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

/// The command group (Go's `commandGroup`: `mod`, `exp`, `exp ast`, `get`, `refactor`) the
/// arguments dispatch to, if they stop at one, with the first argument after it, which names
/// no subcommand of it.
fn command_group() -> Option<(String, Option<String>)> {
    use clap::CommandFactory as _;
    let root = Cli::command();
    let mut cur = &root;
    let mut depth = 0;
    let mut args = std::env::args().skip(1).filter(|a| !a.starts_with('-'));
    let mut rest = None;
    for a in args.by_ref() {
        match cur.find_subcommand(&a) {
            Some(c) => {
                cur = c;
                depth += 1;
            }
            // At the top a word may be a flag's value (`-C dir`).
            None if depth == 0 => {}
            None => {
                rest = Some(a);
                break;
            }
        }
    }
    (depth > 0 && cur.has_subcommands()).then(|| (cur.get_name().to_owned(), rest))
}

/// Go's `commandGroup` run: the group needs one of its subcommands.
fn group_error(name: &str, arg: Option<&str>) -> String {
    let unknown = arg.map_or_else(String::new, |a| {
        format!(": unknown subcommand {}", tool::go_quote(a))
    });
    format!(
        "{name} must be run as one of its subcommands{unknown}\nRun 'cue help {name}' for known subcommands."
    )
}

/// Renders clap's errors the way cobra does (`unknown flag: --x`, `unknown command "x" for "cue"`).
fn clap_error(e: &clap::Error, words: &[String]) -> ExitCode {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    let ctx = |k| match e.get(k) {
        Some(ContextValue::String(s)) => s.clone(),
        Some(ContextValue::Strings(s)) => s.join(" "),
        _ => String::new(),
    };
    // The command group `cobra` would have run, which takes any flags (Go's
    // `FParseErrWhitelist.UnknownFlags`).
    let group = command_group();
    let msg = match (e.kind(), &group) {
        (
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            | ErrorKind::MissingSubcommand
            | ErrorKind::InvalidSubcommand
            | ErrorKind::UnknownArgument,
            Some((name, arg)),
        ) => group_error(name, arg.as_deref()),
        (ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand, _) => {
            let _ = write!(std::io::stdout(), "{}", e.render());
            return ExitCode::SUCCESS;
        }
        (ErrorKind::ValueValidation, _) => {
            std::error::Error::source(e).map_or_else(|| e.to_string(), ToString::to_string)
        }
        (ErrorKind::InvalidValue, _) if ctx(ContextKind::InvalidValue).is_empty() => {
            let last = std::env::args().next_back().unwrap_or_default();
            if last.starts_with("--") {
                format!("flag needs an argument: {last}")
            } else {
                let short = last.trim_start_matches('-');
                format!("flag needs an argument: '{short}' in -{short}")
            }
        }
        (ErrorKind::UnknownArgument, _) => {
            let a = ctx(ContextKind::InvalidArg);
            let a = a.split('=').next().unwrap_or_default().to_owned();
            if let Some(s) = a.strip_prefix("--") {
                format!("unknown flag: --{s}")
            } else {
                shell_complete::flag_error(words).unwrap_or_else(|| {
                    format!(
                        "unknown shorthand flag: '{}' in {a}",
                        a.trim_start_matches('-').chars().next().unwrap_or('?')
                    )
                })
            }
        }
        (ErrorKind::InvalidSubcommand, _) => {
            let c = ctx(ContextKind::InvalidSubcommand);
            let mut m = format!("unknown command {} for \"cue\"", tool::go_quote(&c));
            let c = c.to_lowercase();
            // The usage list is in Cobra order and excludes hidden commands.
            let near: Vec<_> = shell_complete::commands("")
                .into_iter()
                .map(|(name, _)| name)
                .filter(|&n| n != "help")
                .filter(|n| levenshtein(n, &c) <= 2 || n.starts_with(&c))
                .collect();
            if !near.is_empty() {
                m.push_str("\n\nDid you mean this?\n");
                for n in near {
                    m.push('\t');
                    m.push_str(n);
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
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.bytes().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.bytes().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}
