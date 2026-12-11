//! `cue help` and `-h/--help`: the help text of `cue` v0.18.0, captured by `help/gen.sh`.

use crate::{Fail, Result};

const HELP: &str = include_str!("../help/help.txt");

/// The `kind` (`help` or `usage`) section for command or topic `path`.
fn section(kind: &str, path: &str) -> Option<&'static str> {
    let head = format!("-- {kind} {path} --\n");
    let start = HELP.find(&head)? + head.len();
    let end = HELP[start..]
        .find("\n-- ")
        .map_or(HELP.len(), |i| start + i + 1);
    Some(&HELP[start..end])
}

/// Prints the help for `topic`; an unknown topic fails with the usage of the nearest command.
pub(crate) fn print(topic: &[String]) -> Result<()> {
    if topic.first().is_some_and(|t| t == "cmd") {
        return print_cmd(&topic[1..], false);
    }
    let path = topic.join(" ");
    if let Some(text) = section("help", &path) {
        return crate::output::stdout(text);
    }
    let mut known = topic.len();
    while section("usage", &topic[..known].join(" ")).is_none() {
        known -= 1;
    }
    let usage = section("usage", &topic[..known].join(" ")).unwrap_or_default();
    Err(Fail::new(format!("Unknown help topic: {path}\n{usage}")))
}

/// Prints the help `-h`/`--help` asks for: the help flag is then listed too.
pub(crate) fn print_flag(topic: &[String]) -> Result<()> {
    if topic == ["cmd"] {
        return print_cmd(&[], true);
    }
    print(topic)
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
            text = text.replacen(
                "Flags:\n",
                "Flags:\n  -h, --help[=true|false]          help for cmd\n",
                1,
            );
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

/// The command path of an invocation asking for help with `-h`/`--help`, if it does.
pub(crate) fn requested(args: &[String]) -> Option<Vec<String>> {
    let args: Vec<&String> = args.iter().take_while(|a| *a != "--").collect();
    if !args
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "--help=true" | "-h=true"))
    {
        return None;
    }
    let mut path = Vec::new();
    for a in args.into_iter().filter(|a| !a.starts_with('-')) {
        path.push(a.clone());
        if section("usage", &path.join(" ")).is_none() {
            path.pop();
            break;
        }
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sections() {
        let root = super::section("help", "");
        assert!(root.is_some_and(|t| t.starts_with("CUE makes it easy")));
        assert!(super::section("help", "mod publish").is_some());
        let p = super::requested(&["mod".into(), "tidy".into(), "-h".into()]);
        assert_eq!(p, Some(vec!["mod".to_owned(), "tidy".to_owned()]));
        assert!(super::print(&["nosuch".into()]).is_err());
    }
}
