//! `cue help` and `-h/--help`: the help text of `cue` v0.18.0, captured by `help/gen.sh`.

use crate::{Fail, Result};

const HELP: &str = include_str!("../help/help.txt");

/// The `kind` (`help` or `usage`) section for command or topic `path`.
pub(crate) fn section(kind: &str, path: &str) -> Option<&'static str> {
    let head = format!("-- {kind} {path} --\n");
    let start = HELP.find(&head)? + head.len();
    let end = HELP[start..]
        .find("\n-- ")
        .map_or(HELP.len(), |i| start + i + 1);
    Some(&HELP[start..end])
}

/// Additional topics are children of the help command in Cobra. The
/// generated experiments help also declares the singular alias.
pub(crate) fn topic_name(name: &str) -> Option<&'static str> {
    let name = match name {
        "experiment" => "experiments",
        _ => name,
    };
    section("flag", "help")?
        .lines()
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix("cue help ")?
                .split_whitespace()
                .next()
        })
        .find(|&topic| topic == name)
}

/// Prints the help for `topic`; an unknown topic fails with the usage of the nearest command.
pub(crate) fn print(topic: &[String]) -> Result<()> {
    if topic.first().is_some_and(|t| t == "cmd") {
        return print_cmd(&topic[1..], false);
    }
    // A non-runnable topic shows its own help even with trailing arguments.
    let path = topic
        .first()
        .and_then(|name| topic_name(name))
        .map_or_else(|| topic.join(" "), str::to_owned);
    if let Some(text) = section("help", &path) {
        return crate::output::stdout(text);
    }
    unknown(topic)
}

pub(crate) fn unknown(topic: &[String]) -> Result<()> {
    let path = topic.join(" ");
    let mut known = topic.len();
    while section("usage", &topic[..known].join(" ")).is_none() {
        known -= 1;
    }
    let usage = section("usage", &topic[..known].join(" ")).unwrap_or_default();
    Err(Fail::new(format!("Unknown help topic: {path}\n{usage}")))
}

/// Prints the help `-h`/`--help` asks for: cobra then adds the help flag to the command's
/// flags (`InitDefaultHelpFlag`), which `cue help` does not.
pub(crate) fn print_flag(topic: &[String]) -> Result<()> {
    if topic == ["cmd"] {
        return print_cmd(&[], true);
    }
    if let [cmd, name] = topic
        && cmd == "help"
    {
        return print(std::slice::from_ref(name));
    }
    if topic == ["help"] {
        let text = section("flag", "help").unwrap_or_default();
        return crate::output::stdout(&with_help_flag(text, "help"));
    }
    let path = topic.join(" ");
    match section("help", &path) {
        // The root's own help flag is hidden (`cmd.Flag("help").Hidden` in Go's root.go).
        Some(text) if !topic.is_empty() => {
            let name = topic.last().map_or("cue", String::as_str);
            crate::output::stdout(&with_help_flag(text, name))
        }
        _ => print(topic),
    }
}

/// `text` with cobra's `-h, --help` flag in its `Flags:` section, which pflag keeps sorted
/// by name and aligned (`FlagUsages`): the usages start three columns after the longest
/// flag. A command without flags gets the section, before its global flags.
fn with_help_flag(text: &str, name: &str) -> String {
    use std::fmt::Write as _;
    let help = format!("  -h, --help[=true|false]\x00help for {name}");
    if text.contains("--help[=true|false]") {
        return text.to_owned();
    }
    let Some(start) = text
        .find("\nFlags:\n")
        .map(|i| i + "\nFlags:\n".len())
        .or_else(|| text.starts_with("Flags:\n").then_some("Flags:\n".len()))
    else {
        let line = help.replace('\x00', "   ");
        let at = text.find("Global Flags:\n").unwrap_or(text.len());
        return format!("{}Flags:\n{line}\n\n{}", &text[..at], &text[at..]);
    };
    let end = text[start..]
        .find("\n\n")
        .map_or(text.len(), |i| start + i + 1);
    // Each flag: its left column and its usage lines (continuations keep their place).
    let mut flags: Vec<(String, Vec<String>)> = Vec::new();
    let mut col = 0;
    for line in text[start..end].lines() {
        let body = line.trim_start();
        if body.starts_with('-') {
            let lead = line.len() - body.len();
            let left_len = lead + body.find("  ").unwrap_or(body.len());
            let usage_at = line[left_len..]
                .find(|c| c != ' ')
                .map_or(line.len(), |i| left_len + i);
            col = usage_at;
            flags.push((
                line[..left_len].to_owned(),
                vec![line[usage_at..].to_owned()],
            ));
        } else if let Some(f) = flags.last_mut() {
            f.1.push(line.get(col..).unwrap_or(line.trim_start()).to_owned());
        }
    }
    let (left, usage) = help.split_once('\x00').unwrap_or_default();
    flags.push((left.to_owned(), vec![usage.to_owned()]));
    let long = |l: &str| {
        l.split("--").nth(1).map_or_else(String::new, |n| {
            n.split(['[', ' ']).next().unwrap_or(n).to_owned()
        })
    };
    flags.sort_by_key(|f| long(&f.0));
    let width = flags.iter().map(|f| f.0.len()).max().unwrap_or(0) + 3;
    let mut out = text[..start].to_owned();
    for (left, usage) in flags {
        for (i, u) in usage.iter().enumerate() {
            let l = if i == 0 { left.as_str() } else { "" };
            let _ = writeln!(out, "{l:width$}{u}");
        }
    }
    out.push_str(&text[end..]);
    out
}

/// `cue help cmd [name [inputs]]`: the help of `cue cmd` lists the workflow commands of the
/// package (Go's `addCustomCommands` in the help function).
fn print_cmd(args: &[String], flag: bool) -> Result<()> {
    let (name, inputs) = match args.split_first() {
        Some((n, rest)) => (Some(n), rest),
        None => (None, &[][..]),
    };
    let cmds = crate::cmd_cmd::commands(inputs);
    let help = section("help", "cmd").unwrap_or_default();
    let Some(name) = name else {
        let mut text = with_commands(help, &cmds);
        if flag {
            text = with_help_flag(&text, "cmd");
        }
        return crate::output::stdout(&text);
    };
    let Some(c) = cmds.iter().find(|c| c.name == *name) else {
        let usage = with_commands(section("usage", "cmd").unwrap_or_default(), &cmds);
        return Err(Fail::new(format!("Unknown cmd command: {name}\n{usage}")));
    };
    // Cobra's help of a subcommand: its long (or short) text, then its usage.
    let mut text = String::new();
    let about = if c.long.is_empty() { &c.short } else { &c.long };
    if !about.is_empty() {
        text.push_str(about.trim_end());
        text.push_str("\n\n");
    }
    let globals = help.find("Global Flags:").map_or("", |i| &help[i..]);
    text.push_str("Usage:\n  cue cmd ");
    text.push_str(&c.usage);
    text.push_str(" [flags]\n\n");
    text.push_str(globals);
    crate::output::stdout(&text)
}

/// Cobra's help or usage of `cue cmd` once the workflow commands are its subcommands.
fn with_commands(text: &str, cmds: &[crate::cmd_cmd::Command]) -> String {
    use std::fmt::Write as _;
    if cmds.is_empty() {
        return text.to_owned();
    }
    let pad = cmds.iter().map(|c| c.name.len()).max().unwrap_or(0).max(11);
    let mut list = String::new();
    for c in cmds {
        let _ = writeln!(list, "  {:pad$} {}", c.name, c.short);
    }
    let line = "  cue cmd [flags] <name> [inputs]\n";
    text.replacen(line, &format!("{line}  cue cmd [command]\n"), 1)
        .replacen(
            "\nFlags:\n",
            &format!("\nAvailable Commands:\n{list}\nFlags:\n"),
            1,
        )
        + "\nUse \"cue cmd [command] --help\" for more information about a command.\n"
}

/// Only command names contribute to the help path.
pub(crate) fn path(mut args: &clap::ArgMatches) -> Vec<String> {
    let mut path = Vec::new();
    while let Some((name, child)) = args.subcommand() {
        if name == "help"
            && let Some(topic) = child
                .get_many::<String>("topic")
                .and_then(|mut ts| ts.next())
            && child.index_of("topic") < child.index_of("help")
            && let Some(name) = topic_name(topic)
        {
            return vec!["help".into(), name.into()];
        }
        path.push(name.to_owned());
        if name == "lsp"
            && child
                .get_many::<String>("args")
                .and_then(|mut a| a.next())
                .is_some_and(|s| s == "serve")
        {
            path.push("serve".into());
        }
        args = child;
    }
    path
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;
    #[test]
    fn help_topic_alias() {
        assert_eq!(super::topic_name("experiment"), Some("experiments"));
        assert_eq!(super::topic_name("experiments"), Some("experiments"));
        assert_eq!(super::topic_name("module"), None);
        assert_eq!(super::topic_name("eval"), None);
        assert!(super::section("help", "experiments").is_some());
    }

    #[test]
    fn help_flag_selects_the_topic_only_after_its_name() {
        let path = |args: &[&str]| {
            let m = crate::command(crate::Cli::command())
                .no_binary_name(true)
                .get_matches_from(args);
            (m.get_one::<bool>("help") == Some(&true)).then(|| super::path(&m))
        };
        for name in ["experiment", "experiments"] {
            assert_eq!(
                path(&["help", name, "--help"]),
                Some(vec!["help".into(), "experiments".into()])
            );
            assert_eq!(path(&["help", "-h", name]), Some(vec!["help".into()]));
        }
        assert_eq!(
            path(&["help", "modules", "-h"]),
            Some(vec!["help".into(), "modules".into()])
        );
        assert_eq!(path(&["help", "eval", "-h"]), Some(vec!["help".into()]));
        assert_eq!(path(&["help", "--", "-h"]), None);
    }

    #[test]
    fn sections() {
        let root = super::section("help", "");
        assert!(root.is_some_and(|t| t.starts_with("CUE makes it easy")));
        assert!(super::section("help", "mod publish").is_some());
        let m =
            crate::command(crate::Cli::command()).get_matches_from(["cue", "mod", "tidy", "-h"]);
        assert_eq!(super::path(&m), ["mod", "tidy"]);
        assert!(super::print(&["nosuch".into()]).is_err());
    }
}
