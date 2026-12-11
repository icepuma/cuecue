//! Writing exported values: `--out json|yaml|toml|text|cue` and `-o/--outfile`.

use std::io::Write as _;

use cuecue_encoding::{FileId, Kind, NodeRef, json, toml, yaml};

use crate::{Fail, Result, cuetext};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Json,
    Yaml,
    Toml,
    Text,
    Cue,
}

impl Format {
    pub(crate) fn parse(s: &str) -> Result<Format> {
        Ok(match s {
            "json" => Format::Json,
            "yaml" => Format::Yaml,
            "toml" => Format::Toml,
            "text" => Format::Text,
            "cue" => Format::Cue,
            _ => return Err(Fail::new(format!("unknown file type \"{s}\""))),
        })
    }

    /// The format implied by a file name's extension.
    fn from_ext(name: &str) -> Option<Format> {
        Some(match name.rsplit_once('.')?.1 {
            "json" => Format::Json,
            "yaml" | "yml" => Format::Yaml,
            "toml" => Format::Toml,
            "txt" => Format::Text,
            "cue" => Format::Cue,
            _ => return None,
        })
    }
}

/// Where and how to write: from `--out` and `-o/--outfile` (`[fmt:]file` or `-`).
#[derive(Debug)]
pub(crate) struct Sink {
    pub format: Format,
    pub file: Option<String>,
    pub force: bool,
    pub escape: bool,
    /// `json+compact`.
    pub compact: bool,
    /// `yaml+indentSequences` (default true).
    pub indent_seq: bool,
    /// `-p`: the package clause of `--out cue` output.
    pub package: Option<String>,
}

/// Splits `fmt+opt[=bool]+...` into the format and its boolean options.
fn split_opts(s: &str) -> Result<(&str, Vec<(&str, bool)>)> {
    let mut it = s.split('+');
    let f = it.next().unwrap_or_default();
    let mut opts = Vec::new();
    for o in it {
        let (k, v) = match o.split_once('=') {
            Some((k, v)) => (
                k,
                v.parse::<bool>()
                    .map_err(|_| Fail::new(format!("invalid value {v:?} for {k}")))?,
            ),
            None => (o, true),
        };
        opts.push((k, v));
    }
    Ok((f, opts))
}

impl Sink {
    pub(crate) fn new(
        out: Option<&str>,
        outfile: Option<&str>,
        force: bool,
        escape: bool,
    ) -> Result<Sink> {
        let (out, opts) = match out {
            Some(o) => {
                let (f, opts) = split_opts(o)?;
                (Some(f), opts)
            }
            None => (None, Vec::new()),
        };
        let mut format = out.map(Format::parse).transpose()?;
        let (mut compact, mut indent_seq) = (false, true);
        for (k, v) in opts {
            match (format, k) {
                (Some(Format::Json | Format::Cue), "compact") => compact = v,
                (Some(Format::Yaml), "indentSequences") => indent_seq = v,
                _ => return Err(Fail::new(format!("field \"{k}\" not allowed"))),
            }
        }
        let mut file = None;
        if let Some(of) = outfile.filter(|f| *f != "-") {
            let (q, name) = match of.split_once(':') {
                Some((q, n)) if !q.contains('/') && !q.contains('.') => (Some(q), n),
                _ => (None, of),
            };
            if format.is_none() {
                format = match q {
                    Some(q) => Some(Format::parse(q)?),
                    None => Format::from_ext(name),
                };
            }
            file = Some(name.to_owned());
            if format.is_none() {
                return Err(Fail::new(if name.contains('.') {
                    format!("unknown file extension {}", ext(name))
                } else {
                    format!("no encoding specified for file {name:?}")
                }));
            }
        }
        Ok(Sink {
            format: format.unwrap_or(Format::Json),
            file,
            force,
            escape,
            compact,
            indent_seq,
            package: None,
        })
    }

    /// Encodes exported documents (compact JSON from the evaluator), with `cue`'s separators.
    pub(crate) fn encode(&self, docs: &[(String, String)]) -> Result<String> {
        let mut out = String::new();
        for (i, (path, j)) in docs.iter().enumerate() {
            let data = json::decode(j, FileId(0)).map_err(|e| Fail::new(e.to_string()))?;
            let Some(root) = data.root() else { continue };
            if i > 0 {
                match self.format {
                    Format::Yaml => out.push_str("---\n"),
                    Format::Cue => out.push_str("// ---\n"),
                    _ => {}
                }
            }
            match self.format {
                Format::Json => {
                    out.push_str(&json::encode(
                        root,
                        if self.compact { "" } else { "    " },
                        self.escape,
                    ));
                    out.push('\n');
                }
                Format::Yaml => out.push_str(&yaml::encode(root, self.indent_seq)),
                Format::Toml => {
                    out.push_str(&toml::encode(root).map_err(|e| Fail::new(format!("toml: {e}")))?);
                }
                Format::Cue => {
                    if i == 0
                        && let Some(p) = &self.package
                    {
                        out.push_str("package ");
                        out.push_str(p);
                        out.push_str("\n\n");
                    }
                    out.push_str(&cuetext::document(root, None));
                }
                Format::Text => match root.kind() {
                    Kind::String(s) => {
                        out.push_str(s);
                        out.push('\n');
                    }
                    k => {
                        let prefix = if path.is_empty() {
                            String::new()
                        } else {
                            format!("{path}: ")
                        };
                        return Err(Fail::new(format!(
                            "{prefix}cannot use value {} (type {}) as string",
                            compact(root),
                            kind_name(k)
                        )));
                    }
                },
            }
        }
        Ok(out)
    }

    /// Writes the output to stdout or the outfile.
    pub(crate) fn write(&self, text: &str) -> Result<()> {
        let Some(f) = &self.file else {
            return stdout(text);
        };
        if !self.force && std::path::Path::new(f).exists() {
            return Err(Fail::new(format!(
                "error writing \"{f}\": file already exists"
            )));
        }
        std::fs::write(f, text).map_err(|e| Fail::new(format!("error writing \"{f}\": {e}")))
    }
}

fn ext(name: &str) -> String {
    name.rsplit_once('.')
        .map_or_else(String::new, |(_, e)| format!(".{e}"))
}

/// Writes to stdout, ignoring a closed pipe.
pub(crate) fn stdout(text: &str) -> Result<()> {
    let mut o = std::io::stdout().lock();
    match o.write_all(text.as_bytes()).and_then(|()| o.flush()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(Fail::new(e.to_string())),
        _ => Ok(()),
    }
}

fn kind_name(k: &Kind<'_>) -> &'static str {
    match k {
        Kind::Null | Kind::Empty => "null",
        Kind::Bool(_) => "bool",
        Kind::Int(_) => "int",
        Kind::Float(_) => "float",
        Kind::String(_) | Kind::DateTime(..) => "string",
        Kind::Bytes(_) => "bytes",
        Kind::List(_) => "list",
        _ => "struct",
    }
}

/// CUE's compact value form in messages: `{a:1,b:[1,2]}`.
fn compact(n: NodeRef<'_, '_>) -> String {
    match n.kind() {
        Kind::List(_) => format!("[{}]", n.items().map(compact).collect::<Vec<_>>().join(",")),
        Kind::Map(_) => format!(
            "{{{}}}",
            n.entries()
                .map(|(k, v)| format!(
                    "{}:{}",
                    cuetext::label(k.as_str().unwrap_or_default()),
                    compact(v)
                ))
                .collect::<Vec<_>>()
                .join(",")
        ),
        _ => json::encode(n, "", false),
    }
}
