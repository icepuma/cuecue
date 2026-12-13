//! Shell completion for the CUE command. See `cmd_completion/NOTICE` for
//! the source and license of the Cobra templates and Bash generator.

use crate::shell_complete::{Flag, commands, flags};
use std::fmt::Write as _;

// Cobra uses the public command name even when invoked via another path.
const PROGRAM: &str = "cue";

pub(crate) fn script(shell: &str) -> Option<String> {
    let template = match shell {
        "bash" => include_str!("cmd_completion/completion.bash"),
        "fish" => include_str!("cmd_completion/completion.fish"),
        "powershell" => include_str!("cmd_completion/completion.ps1"),
        "zsh" => include_str!("cmd_completion/completion.zsh"),
        _ => return None,
    };
    let mut script = template
        .replace("@PROGRAM@", PROGRAM)
        .replace("@PADDED_PROGRAM@", &format!("{PROGRAM:<36}"));
    if shell == "bash" {
        let mut tree = String::new();
        bash_command(&mut tree, "");
        script = script.replace("@COMMAND_TREE@", &tree);
    }
    Some(script)
}

// CUE calls Cobra's original GenBashCompletion. It emits each command
// after its children, with local flags before inherited flags.
fn bash_command(out: &mut String, path: &str) -> Vec<&'static str> {
    let mut children = commands(path);
    children.sort_unstable_by_key(|&(name, _)| name);
    // A flag inherited by a child is persistent on its parent.
    let mut persistent = Vec::new();
    for &(child, _) in &children {
        persistent.extend(bash_command(out, format!("{path} {child}").trim_start()));
    }

    let name = if path.is_empty() {
        let _ = writeln!(out, "_{PROGRAM}_root_command()");
        PROGRAM.to_owned()
    } else {
        let name = format!("{PROGRAM}_{}", path.replace(' ', "_").replace(':', "__"));
        let _ = writeln!(out, "_{name}()");
        name
    };
    let _ = writeln!(out, "{{\n    last_command={name:?}\n");
    out.push_str("    command_aliases=()\n\n    commands=()\n");
    for (child, _) in children {
        let _ = writeln!(out, "    commands+=({child:?})");
    }
    out.push_str(
        "
    flags=()
    two_word_flags=()
    local_nonpersistent_flags=()
    flags_with_completion=()
    flags_completion=()

",
    );
    let mut options = flags(path);
    options.sort_unstable_by_key(|f| (f.inherited, f.name));
    let mut inherited = Vec::new();
    for flag in options {
        // Cobra initializes the help flag only on the command being run.
        if flag.name != "help" || path == "completion" {
            if flag.inherited {
                inherited.push(flag.name);
            }
            bash_flag(
                out,
                &flag,
                !flag.inherited && !persistent.contains(&flag.name),
            );
        }
    }

    out.push_str("\n    must_have_one_flag=()\n    must_have_one_noun=()\n");
    if path == "completion" {
        let mut shells = crate::SHELLS;
        shells.sort_unstable();
        for shell in shells {
            let _ = writeln!(out, "    must_have_one_noun+=({shell:?})");
        }
    }
    out.push_str("    noun_aliases=()\n}\n\n");
    inherited
}

fn bash_flag(out: &mut String, flag: &Flag, local: bool) {
    let name = flag.name;
    let suffix = if flag.takes_value { "=" } else { "" };
    let _ = writeln!(out, "    flags+=(\"--{name}{suffix}\")");
    if flag.takes_value {
        let _ = writeln!(out, "    two_word_flags+=(\"--{name}\")");
    }
    if let Some(short) = flag.short {
        let prefix = if flag.takes_value { "two_word_" } else { "" };
        let _ = writeln!(out, "    {prefix}flags+=(\"-{short}\")");
    }
    if local {
        let _ = writeln!(out, "    local_nonpersistent_flags+=(\"--{name}\")");
        if flag.takes_value {
            let _ = writeln!(out, "    local_nonpersistent_flags+=(\"--{name}=\")");
        }
        if let Some(short) = flag.short {
            let _ = writeln!(out, "    local_nonpersistent_flags+=(\"-{short}\")");
        }
    }
}
