//! Data-only CUE configuration for external validators.
use crate::{Fail, Result, input};
use cuecue::{Context, Diagnostic, Error, Value, flow::TaskError};
use cuecue_syntax::{FileId, SourceMap, literal::quote};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone)]
pub(crate) struct Profile {
    pub url: String,
    pub token: String,
}

pub(crate) fn load(path: &str, name: &str) -> Result<Option<Profile>> {
    if path.is_empty() {
        if !name.is_empty() {
            return Err(Fail::new(
                "--extprofile can only be set in conjunction with --extconfig",
            ));
        }
        return Ok(None);
    }
    let src = std::fs::read_to_string(path).map_err(|e| {
        let op = if e.kind() == std::io::ErrorKind::IsADirectory {
            "read"
        } else {
            "open"
        };
        Fail::new(format!(
            "reading external config file: {op} {path}: {}",
            crate::os_err(&e)
        ))
    })?;
    parse(path, name, &src).map(Some)
}

fn wrap(mut error: Error, context: &str) -> Fail {
    for d in &mut error.diagnostics {
        d.msg = format!("{context}: {}", d.msg);
    }
    error.into()
}

fn parse(path: &str, name: &str, src: &str) -> Result<Profile> {
    let mut ctx = Context::new();
    let mut display = path.to_owned();
    if Path::new(path).is_absolute() {
        let env = input::Env::new()?;
        ctx.set_dir(&env.cwd, None);
        if let Ok(p) = Path::new(path).strip_prefix(&env.root) {
            display = ctx.display(&p.to_string_lossy());
        }
    }

    let syntax = "invalid config file syntax";
    let parsed = cuecue_syntax::parse_file(src, FileId(0));
    let failures = if parsed.diagnostics.is_empty() {
        cuecue_load::validate_data(&parsed.ast, src)
    } else {
        parsed
            .diagnostics
            .into_iter()
            .map(|d| (d.message, d.span.start))
            .collect()
    };
    if !failures.is_empty() {
        let map = SourceMap::new(src);
        let diagnostics = failures
            .into_iter()
            .map(|(msg, offset)| {
                let at = map.line_col(offset);
                Diagnostic {
                    path: String::new(),
                    msg,
                    positions: vec![format!("{display}:{}:{}", at.line, at.col)],
                    primary: true,
                    help: None,
                    incomplete: false,
                }
            })
            .collect();
        return Err(wrap(Error { diagnostics }, syntax));
    }

    let root = ctx
        .compile_source(&display, src)
        .map_err(|e| wrap(e, syntax))?;
    if let Some(e) = ctx.value_err(root) {
        return Err(wrap(ctx.task_error(&e), syntax));
    }
    ctx.validate(root, true)
        .map_err(|e| wrap(e, "invalid config file value"))?;
    decode(&mut ctx, root, name, path)
}

// Go's Value.Decode checks all profiles, including inactive ones. Keep
// collecting field errors so one failure does not hide another.
fn collect<T: Default>(value: Result<T, TaskError>, errors: &mut TaskError) -> T {
    value.unwrap_or_else(|e| {
        errors.append(e);
        T::default()
    })
}

fn decode(ctx: &mut Context, root: Value, name: &str, path: &str) -> Result<Profile> {
    let mut errors = TaskError::default();
    let mut active = String::new();
    let mut profiles = BTreeMap::new();
    for (field, v) in collect(ctx.value_fields(root), &mut errors) {
        if field.eq_ignore_ascii_case("activeProfile") {
            active = collect(ctx.value_string(v), &mut errors);
        } else if field.eq_ignore_ascii_case("profiles") && !ctx.is_null(v) {
            for (key, entry) in collect(ctx.value_fields(v), &mut errors) {
                if ctx.is_null(entry) {
                    continue;
                }
                let mut profile = Profile {
                    url: String::new(),
                    token: String::new(),
                };
                for (member, value) in collect(ctx.value_fields(entry), &mut errors) {
                    if member.eq_ignore_ascii_case("serverURL") {
                        profile.url = collect(ctx.value_string(value), &mut errors);
                    } else if member.eq_ignore_ascii_case("token") {
                        profile.token = collect(ctx.value_string(value), &mut errors);
                    } else if member.eq_ignore_ascii_case("name") {
                        collect(ctx.value_string(value), &mut errors);
                    }
                }
                profiles.insert(key, profile);
            }
        }
    }
    if !errors.is_empty() {
        return Err(wrap(ctx.task_error(&errors), "cannot decode config file"));
    }
    let selected = if name.is_empty() { &active } else { name };
    let mut profile = profiles.remove(selected).ok_or_else(|| {
        Fail::new(format!(
            "profile {} not found in config file {path}",
            quote(selected)
        ))
    })?;
    profile
        .url
        .truncate(profile.url.trim_end_matches('/').len());
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::{load, parse};

    #[test]
    fn selects_active_or_named_profile() {
        let src = r#"
activeProfile: "work"
profiles: {
    work: {serverURL: "https://example.test/validate///", token: "local", name: "test"}
    "other profile": {serverURL: "ws://localhost:9000"}
}
"#;
        let active = parse("cfg.cue", "", src).expect("active profile");
        assert_eq!(active.url, "https://example.test/validate");
        assert_eq!(active.token, "local");
        let other = parse("cfg.cue", "other profile", src).expect("named profile");
        assert_eq!(other.url, "ws://localhost:9000");
        assert_eq!(other.token, "");
        assert_eq!(
            parse("cfg.cue", "missing", src).err().expect("error").msg,
            "profile \"missing\" not found in config file cfg.cue"
        );
        assert!(load("", "").expect("no configuration").is_none());
        assert!(load("", "work").is_err());
    }

    #[test]
    fn checks_form_and_all_profiles() {
        for (src, error) in [
            (
                "activeProfile: x",
                "invalid config file syntax: references not allowed in data mode:\n    cfg.cue:1:16",
            ),
            (
                "x: 1 + 2",
                "invalid config file syntax: expressions not allowed in data mode:\n    cfg.cue:1:4",
            ),
            (
                "package p",
                "invalid config file syntax: references not allowed in data mode:\n    cfg.cue:1:9",
            ),
            (
                "profiles: bad: token: 42",
                "profiles.bad.token: cannot decode config file: cannot use value 42 (type int) as string:\n    cfg.cue:1:23",
            ),
            (
                "profiles: bad: {name: 42, token: [1]}",
                "profiles.bad.token: cannot decode config file: cannot use value [1] (type list) as string\nprofiles.bad.name: cannot decode config file: cannot use value 42 (type int) as string:\n    cfg.cue:1:23",
            ),
            (
                "x!: 1",
                "x: invalid config file value: field is required but not present:\n    cfg.cue:1:1",
            ),
        ] {
            assert_eq!(
                parse("cfg.cue", "work", src).err().expect("error").msg,
                error
            );
        }
    }
}
