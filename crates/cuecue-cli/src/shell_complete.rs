//! Cobra's __complete protocol. The same usage text drives the help,
//! interactive completions and the command tree in the Bash script.
use crate::{Fail, SHELLS, help::section};
use cuecue_stdlib::text::strconv::parse_bool;
use std::fmt::Write as _;

pub(crate) struct Flag {
    pub(crate) name: &'static str,
    pub(crate) short: Option<&'static str>,
    pub(crate) takes_value: bool,
    pub(crate) repeatable: bool,
    pub(crate) description: String,
    pub(crate) inherited: bool,
}

pub(crate) fn commands(path: &str) -> Vec<(&'static str, &'static str)> {
    let Some((_, list)) =
        section("usage", path).and_then(|s| s.split_once("\nAvailable Commands:\n"))
    else {
        return Vec::new();
    };
    list.lines()
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.trim().split_once(' '))
        .map(|(name, desc)| (name, desc.trim()))
        .collect()
}

pub(crate) fn flags(path: &str) -> Vec<Flag> {
    let usage = section("usage", path)
        .or_else(|| section("flag", "help"))
        .unwrap_or_default();
    let mut flags = Vec::new();
    for (heading, inherited) in [("Global Flags:\n", true), ("Flags:\n", false)] {
        let Some((_, rows)) = usage.split_once(&format!("\n{heading}")) else {
            continue;
        };
        for row in rows.lines().take_while(|line| !line.is_empty()) {
            let Some((spec, desc)) = row.trim().split_once("  ") else {
                continue;
            };
            let Some((short, long)) = spec.split_once("--") else {
                continue;
            };
            let name = long.split(['[', ' ']).next().unwrap_or_default();
            let desc = desc.trim();
            flags.push(Flag {
                name,
                short: short.strip_prefix('-').and_then(|s| s.strip_suffix(", ")),
                takes_value: !long.contains("[=true|false]"),
                repeatable: long.ends_with(" stringArray") || long.ends_with(" strings"),
                description: desc
                    .split_once(" (default ")
                    .map_or(desc, |(d, _)| d)
                    .to_owned(),
                inherited,
            });
        }
    }
    if !path.is_empty() {
        flags.push(help_flag(path));
    }
    flags.sort_by_key(|flag| (!flag.inherited, flag.name));
    flags
}

fn help_flag(path: &str) -> Flag {
    Flag {
        name: "help",
        short: Some("h"),
        takes_value: false,
        repeatable: false,
        description: format!("help for {}", command_name(path)),
        inherited: false,
    }
}

fn command_name(path: &str) -> &str {
    path.split_whitespace().next_back().unwrap_or("cue")
}

fn child(path: &str, name: &str) -> Option<String> {
    if name.contains(char::is_whitespace) {
        return None;
    }
    if path.is_empty() && matches!(name, "__complete" | "__completeNoDesc") {
        return Some(name.to_owned());
    }
    if path == "help" {
        return crate::help::topic_name(name).map(|topic| format!("help {topic}"));
    }
    let next = if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path} {name}")
    };
    // Hidden commands still accept completions when typed explicitly.
    (next == "help" || section("usage", &next).is_some()).then_some(next)
}

fn lookup<'a>(flags: &'a [Flag], name: &str) -> Option<&'a Flag> {
    flags.iter().find(|f| {
        if name.len() == 1 {
            f.short == Some(name)
        } else {
            f.name == name
        }
    })
}

// Cobra finds the command before parsing its flags. A value may itself
// be a command name, and a persistent flag can precede a subcommand.
fn find(words: &[String]) -> Result<(String, Vec<&str>), String> {
    let mut path = String::new();
    let mut args = Vec::new();
    let mut rest = words.iter().map(String::as_str);
    while let Some(word) = rest.next() {
        if word == "--" {
            args.push(word);
            break;
        }
        if word.starts_with('-') || word.is_empty() {
            args.push(word);
            if !word.contains('=') && (word.starts_with("--") || word.len() == 2) {
                let boolean = if let Some(long) = word.strip_prefix("--") {
                    long == "help"
                        || flags(&path)
                            .iter()
                            .any(|f| f.name == long && !f.takes_value)
                } else {
                    word == "-h"
                        || flags(&path)
                            .iter()
                            .any(|f| f.short == Some(&word[1..]) && !f.takes_value)
                };
                if !boolean && let Some(value) = rest.next() {
                    args.push(value);
                }
            }
        } else if let Some(next) = child(&path, word) {
            path = next;
        } else if path.is_empty() {
            return Err(format!(
                "unable to find a command for arguments: [{}]",
                words.join(" ")
            ));
        } else {
            args.push(word);
            break;
        }
    }
    args.extend(rest);
    Ok((path, args))
}

fn validate(path: &str, flag: &Flag, value: &str) -> Result<(), String> {
    use crate::cmd_mod;
    let invalid = |reason: &str| {
        let short = flag.short.map_or_else(String::new, |s| format!("-{s}, "));
        format!(
            "invalid argument {value:?} for \"{short}--{}\" flag: {reason}",
            flag.name
        )
    };
    if path == "mod edit" && cmd_mod::edit::FLAGS.contains(&flag.name) {
        return cmd_mod::edit::parse(flag.name, value)
            .map(drop)
            .map_err(|e| e.msg);
    }
    if !flag.takes_value {
        parse_bool(value).map_err(|_| invalid("must be true or false"))?;
    }
    match (path, flag.name) {
        (_, "chdir") => return Err(invalid("must be the first argument")),
        (_, "listen-timeout" | "remote-listen-timeout") => {
            cuecue_stdlib::time::parse_duration(value)
                .map_err(|_| invalid(r#"must be a duration like "30s" or "5m""#))?;
        }
        _ => {}
    }
    Ok(())
}

#[derive(Default)]
struct Parsed {
    used: Vec<&'static str>,
    positional: bool,
    end_flags: bool,
}

/// Clap returns only the first unrecognized short option. Cobra reports
/// the remaining letters too, using the same flag parser as completion.
pub(crate) fn flag_error(words: &[String]) -> Option<String> {
    let (path, args) = find(words).ok()?;
    parse(&flags(&path), &args, |_, _| Ok(())).err()
}

fn parse(
    flags: &[Flag],
    args: &[&str],
    check: impl Fn(&Flag, &str) -> Result<(), String>,
) -> Result<Parsed, String> {
    let mut parsed = Parsed::default();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if arg == "--" {
            parsed.end_flags = true;
            parsed.positional |= args.next().is_some();
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            parsed.positional = true;
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            if long.starts_with(['-', '=']) {
                return Err(format!("bad flag syntax: {arg}"));
            }
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            let flag = flags
                .iter()
                .find(|f| f.name == name)
                .ok_or_else(|| format!("unknown flag: --{name}"))?;
            let value = match value {
                Some(v) => v,
                None if flag.takes_value => args
                    .next()
                    .ok_or_else(|| format!("flag needs an argument: --{name}"))?,
                None => "true",
            };
            check(flag, value)?;
            parsed.used.push(flag.name);
        } else {
            let mut short = &arg[1..];
            while let Some(c) = short.chars().next() {
                let name = &short[..c.len_utf8()];
                let flag = flags
                    .iter()
                    .find(|f| f.short == Some(name))
                    .ok_or_else(|| format!("unknown shorthand flag: '{c}' in -{short}"))?;
                let rest = &short[c.len_utf8()..];
                let value = if let Some(v) = rest.strip_prefix('=').filter(|v| !v.is_empty()) {
                    short = "";
                    v
                } else if flag.takes_value {
                    let v = if rest.is_empty() {
                        args.next()
                            .ok_or_else(|| format!("flag needs an argument: '{c}' in -{short}"))?
                    } else {
                        rest
                    };
                    short = "";
                    v
                } else {
                    short = rest;
                    "true"
                };
                check(flag, value)?;
                parsed.used.push(flag.name);
            }
        }
    }
    Ok(parsed)
}

fn value_flag(arg: &str) -> Option<&str> {
    if let Some(name) = arg.strip_prefix("--") {
        return (!name.is_empty()).then_some(name);
    }
    let short = arg.strip_prefix('-')?;
    let (at, _) = short.char_indices().next_back()?;
    Some(&short[at..])
}

fn complete(words: &[String], prefix: &str, descriptions: bool) -> Result<(String, bool), String> {
    let (mut path, mut args) = find(words)?;
    // The hidden protocol command itself has DisableFlagParsing set.
    let protocol = matches!(path.as_str(), "__complete" | "__completeNoDesc");
    let descriptions = descriptions && path != "__completeNoDesc";
    if protocol {
        "__complete".clone_into(&mut path);
        args.clear();
    }
    let mut flags = flags(&path);
    let visible = flags.len();
    if path.is_empty() {
        flags.push(help_flag(&path));
    }
    for name in ["cpuprofile", "memprofile"] {
        flags.push(Flag {
            name,
            short: None,
            takes_value: true,
            repeatable: false,
            description: String::new(),
            inherited: true,
        });
    }

    // Cobra removes a final value-taking flag before parsing completed
    // arguments. A new '-' starts a flag, even after a value-taking flag.
    let attached = prefix.starts_with('-');
    let candidate = if protocol {
        None
    } else if attached {
        prefix
            .split_once('=')
            .and_then(|(name, _)| value_flag(name))
    } else {
        args.last()
            .copied()
            .filter(|a| !a.contains('='))
            .and_then(value_flag)
    };
    let flag = candidate.and_then(|name| lookup(&flags, name));
    let value = flag.is_some_and(|f| attached || f.takes_value);
    if value && !attached {
        args.pop();
    }
    let parsed =
        parse(&flags, &args, |flag, value| validate(&path, flag, value)).map_err(|error| {
            format!(
                "Error while parsing flags from args [{}]: {error}",
                args.join(" ")
            )
        })?;
    if let Some(name) = candidate
        && flag.is_none()
        && !parsed.end_flags
    {
        return Err(format!(
            "Subcommand '{}' does not support flag '{name}'",
            command_name(&path)
        ));
    }
    if parsed.used.contains(&"help") {
        return Ok((String::new(), true));
    }
    if value {
        return Ok((String::new(), false));
    }
    let mut out = String::new();
    let mut add = |name: &str, description: &str| {
        if name.starts_with(prefix) {
            if descriptions && !description.is_empty() {
                let _ = writeln!(out, "{name}\t{description}");
            } else {
                let _ = writeln!(out, "{name}");
            }
        }
    };
    if attached && !prefix.contains('=') && !parsed.end_flags {
        for f in &flags[..visible] {
            if f.repeatable || !parsed.used.contains(&f.name) {
                add(&format!("--{}", f.name), &f.description);
                if let Some(short) = f.short {
                    add(&format!("-{short}"), &f.description);
                }
            }
        }
        return Ok((out, true));
    }
    if !parsed.positional {
        if path == "completion" {
            for shell in SHELLS {
                add(shell, "");
            }
            return Ok((out, true));
        }
        let children = commands(&path);
        for (name, description) in &children {
            add(name, description);
        }
        return Ok((out, !children.is_empty()));
    }
    Ok((out, false))
}

pub(crate) fn run(args: &[String], descriptions: bool) -> Result<(), Fail> {
    let Some((prefix, words)) = args.split_last() else {
        return Err(Fail::new("requires at least 1 arg(s), only received 0"));
    };
    let descriptions = descriptions
        && [
            "CUE_COMPLETION_DESCRIPTIONS",
            "COBRA_COMPLETION_DESCRIPTIONS",
        ]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|s| !s.is_empty()))
        .and_then(|v| parse_bool(&v).ok())
        .unwrap_or(true);
    let (mut output, no_files) = complete(words, prefix, descriptions).unwrap_or_else(|error| {
        eprintln!("[Debug] [Error] {error}");
        (String::new(), false)
    });
    let (code, name) = if no_files {
        (4, "NoFileComp")
    } else {
        (0, "Default")
    };
    let _ = writeln!(output, ":{code}");
    crate::output::stdout(&output)?;
    eprintln!("Completion ended with directive: ShellCompDirective{name}");
    Ok(())
}
