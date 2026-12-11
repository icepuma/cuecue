//! `CUE_DEBUG` flags (Go's `internal/cuedebug`).

/// The flags of a `CUE_DEBUG` value. Only those cuecue acts on are kept; the others are
/// still validated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DebugFlags {
    pub tools_flow: bool,
    pub parser_trace: bool,
    /// Fields in a struct are sorted by name instead of in source order.
    pub sort_fields: bool,
}

/// Go's `cuedebug.Config` fields, lower-cased, and whether each is an int.
const FLAGS: [(&str, bool); 8] = [
    ("http", false),
    ("strict", false),
    ("logeval", true),
    ("sharing", false),
    ("sortfields", false),
    ("opendef", false),
    ("toolsflow", false),
    ("parsertrace", false),
];

impl DebugFlags {
    /// Parses a `CUE_DEBUG` value as Go's `cuedebug.Init`: comma-separated `name[=value]`
    /// elements, or the error `cue` reports (`error in CUE_DEBUG: ...`, several joined by
    /// newlines).
    pub fn parse(env: &str) -> Result<DebugFlags, String> {
        let mut flags = DebugFlags::default();
        let mut errs = Vec::new();
        for elem in env.split(',').filter(|e| !e.is_empty()) {
            let (name, value) = match elem.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (elem, None),
            };
            let Some(&(_, int)) = FLAGS.iter().find(|(n, _)| *n == name) else {
                errs.push(format!("unknown flag {elem:?}"));
                continue;
            };
            let kind = if int { "int" } else { "bool" };
            let on = match (value, int) {
                (None, false) => true,
                (None, true) => {
                    errs.push(format!("value needed for {kind} flag {name:?}"));
                    continue;
                }
                (Some(v), false) => {
                    let Some(b) = parse_bool(v) else {
                        errs.push(format!(
                            "invalid {kind} value for {name}: strconv.ParseBool: parsing {v:?}: invalid syntax"
                        ));
                        continue;
                    };
                    b
                }
                (Some(v), true) => {
                    if let Err(e) = atoi(v) {
                        errs.push(format!(
                            "invalid {kind} value for {name}: strconv.Atoi: parsing {v:?}: {e}"
                        ));
                    }
                    continue;
                }
            };
            match name {
                "toolsflow" => flags.tools_flow = on,
                "parsertrace" => flags.parser_trace = on,
                "sortfields" => flags.sort_fields = on,
                _ => {}
            }
        }
        if errs.is_empty() {
            Ok(flags)
        } else {
            Err(format!("error in CUE_DEBUG: {}", errs.join("\n")))
        }
    }

    /// The flags of the `CUE_DEBUG` environment variable; an invalid value sets none.
    pub fn from_env() -> DebugFlags {
        DebugFlags::parse(&std::env::var("CUE_DEBUG").unwrap_or_default()).unwrap_or_default()
    }
}

/// Go's `strconv.ParseBool`.
fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Go's `strconv.Atoi` on a 64-bit platform: the error text after the parsed string.
fn atoi(s: &str) -> Result<i64, &'static str> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid syntax");
    }
    s.parse::<i64>().map_err(|_| "value out of range")
}

#[cfg(test)]
mod tests {
    use super::DebugFlags;

    #[test]
    fn parses_like_cuedebug() {
        assert_eq!(
            DebugFlags::parse("toolsflow,parsertrace=1,logeval=2,sharing=false,sortfields"),
            Ok(DebugFlags {
                tools_flow: true,
                parser_trace: true,
                sort_fields: true,
            })
        );
        assert_eq!(
            DebugFlags::parse("unknown,logeval,strict=x"),
            Err("error in CUE_DEBUG: unknown flag \"unknown\"\nvalue needed for int flag \"logeval\"\ninvalid bool value for strict: strconv.ParseBool: parsing \"x\": invalid syntax".into())
        );
    }
}
