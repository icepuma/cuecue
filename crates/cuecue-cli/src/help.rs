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
