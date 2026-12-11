//! Writing exported values: `--out json|yaml|toml|text|cue` and `-o/--outfile`.

use std::io::Write as _;

use cuecue_encoding::{Builder, FileId, Kind, NodeId, NodeRef, Span, json, toml, yaml};

use crate::{Fail, Result, cuetext};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    Json,
    Yaml,
    Toml,
    Text,
    Cue,
    /// `ini`, with its `flavor=` (`""`: generic).
    Ini(&'static str),
    /// Raw bytes of a string or bytes value.
    Binary,
    /// Protocol buffers text format (written from values: see `cuecue::Context::textproto`).
    Textproto,
}

impl Format {
    pub(crate) fn parse(s: &str) -> Result<Format> {
        Ok(match s {
            "json" => Format::Json,
            "yaml" => Format::Yaml,
            "toml" => Format::Toml,
            "text" => Format::Text,
            "cue" => Format::Cue,
            "binary" => Format::Binary,
            "textproto" => Format::Textproto,
            _ if let Some(f) = crate::encodings::output_format(s)? => f,
            _ => return Err(Fail::new(format!("unknown file type \"{s}\""))),
        })
    }

    /// The format implied by a file name's extension.
    pub(crate) fn from_ext(name: &str) -> Option<Format> {
        Some(match name.rsplit_once('.')?.1 {
            "json" => Format::Json,
            "yaml" | "yml" => Format::Yaml,
            "toml" => Format::Toml,
            "txt" => Format::Text,
            "cue" => Format::Cue,
            "ini" => Format::Ini(""),
            "textproto" | "textpb" => Format::Textproto,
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
    /// The form qualifier of `-o form:file` (`data`, `graph`, `dag`, `schema`).
    pub form: Option<&'static str>,
    /// Per document of [`Sink::encode`]: YAML tags by child-index path
    /// ([`cuecue::Context::yaml_tags`]).
    pub yaml_tags: Vec<Vec<(Vec<usize>, String)>>,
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
            Some(o) if let Ok(Some(_)) = crate::encodings::output_format(o) => {
                (Some(o), Vec::new())
            }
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
        let mut form = None;
        if let Some(of) = outfile.filter(|f| *f != "-") {
            let (mut q, name) = match of.split_once(':') {
                Some((q, n)) if !q.contains('/') && !q.contains('.') => (Some(q), n),
                _ => (None, of),
            };
            if let Some(f) = ["data", "graph", "dag", "schema"]
                .into_iter()
                .find(|f| q == Some(*f))
            {
                form = Some(f);
                q = None;
            }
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
            form,
            yaml_tags: Vec::new(),
        })
    }

    /// Checks the `-o` form qualifier against the form `mode` (`export`, `eval`, `def`) writes
    /// CUE in: export writes data, def a schema (or a graph), eval its final form.
    pub(crate) fn check_form(&self, mode: &str) -> Result<()> {
        let ok = match (self.form, mode) {
            (None, _) => true,
            _ if self.format != Format::Cue => true,
            (Some("data"), "export") | (Some("graph" | "schema"), "def") => true,
            _ => false,
        };
        if ok {
            return Ok(());
        }
        Err(Fail::new(format!(
            "form \"{}\" is not supported for encoding \"cue\" in {mode} mode",
            self.form.unwrap_or_default()
        )))
    }

    /// Encodes exported documents, with `cue`'s separators (not `--out cue`: see
    /// [`Sink::cue`]).
    pub(crate) fn encode(&self, docs: &[(String, cuecue::Exported)]) -> Result<String> {
        self.encode_with(docs, &mut |_, _| None)
    }

    /// Like [`Sink::encode`]; `pos` gives the source position of a path in a document, for
    /// encoder errors.
    pub(crate) fn encode_with(
        &self,
        docs: &[(String, cuecue::Exported)],
        pos: &mut dyn FnMut(usize, &str) -> Option<String>,
    ) -> Result<String> {
        let mut out = String::new();
        for (i, (path, e)) in docs.iter().enumerate() {
            let j;
            let data = if self.format == Format::Json {
                j = e.to_json();
                // Go's json.Encoder checks MarshalJSON output with compact (its scanner), whose
                // errors (such as "exceeded max depth" past 10,000 levels) print as they are.
                json::compact(j.as_bytes()).map_err(|e| Fail::new(e.message))?;
                json::decode(&j, FileId(0)).map_err(|e| Fail::new(e.to_string()))?
            } else {
                let mut b = Builder::new(FileId(0));
                let tags = self.yaml_tags.get(i).map_or(&[][..], Vec::as_slice);
                let root = build(&mut b, e, &mut Vec::new(), tags);
                b.document(root);
                b.finish()
            };
            let Some(root) = data.root() else { continue };
            if i > 0 && self.format == Format::Yaml {
                out.push_str("---\n");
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
                Format::Cue | Format::Textproto => {
                    return Err(Fail::new("internal: --out cue and textproto encode values"));
                }
                Format::Ini(f) => {
                    out.push_str(&crate::encodings::encode_ini(root, f, &mut |p| pos(i, p))?);
                }
                Format::Binary => match root.kind() {
                    Kind::String(s) => out.push_str(s),
                    Kind::Bytes(b) => out.push_str(&String::from_utf8_lossy(b)),
                    k => {
                        return Err(Fail::new(format!(
                            "cannot use value {} (type {}) as bytes",
                            compact(root),
                            kind_name(k)
                        )));
                    }
                },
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

    /// Joins values printed as CUE (`--out cue`): a `package` clause from `-p`, `// ---`
    /// between documents.
    pub(crate) fn cue(&self, docs: &[String]) -> String {
        let mut out = String::new();
        if let Some(p) = &self.package {
            out.push_str("package ");
            out.push_str(p);
            out.push_str("\n\n");
        }
        out.push_str(&docs.join("// ---\n"));
        out
    }

    /// Writes the output to stdout or the outfile.
    pub(crate) fn write(&self, text: &str) -> Result<()> {
        let Some(f) = &self.file else {
            return stdout(text);
        };
        // Go's `encoding.writer`: create exclusively unless forced; an existing file that is
        // not regular (a named pipe, `/dev/null`) is written to anyway.
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true);
        if self.force {
            opts.create(true).truncate(true);
        } else {
            opts.create_new(true);
        }
        let file = match opts.open(f) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::metadata(f).is_ok_and(|m| !m.file_type().is_file()) {
                    std::fs::OpenOptions::new().write(true).open(f)
                } else {
                    return Err(Fail::new(format!(
                        "error writing \"{f}\": file already exists"
                    )));
                }
            }
            r => r,
        };
        file.and_then(|mut w| w.write_all(text.as_bytes()))
            .map_err(|e| Fail::new(format!("error writing \"{f}\": {e}")))
    }
}

fn ext(name: &str) -> String {
    name.rsplit_once('.')
        .map_or_else(String::new, |(_, e)| format!(".{e}"))
}

/// Set by `CUE_BENCH`: what commands print to stdout is dropped (Go's `cmd.SetOut(io.Discard)`).
static DISCARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Drops all further output to stdout through [`stdout`].
pub(crate) fn discard_stdout() {
    DISCARD.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Writes to stdout, ignoring a closed pipe.
pub(crate) fn stdout(text: &str) -> Result<()> {
    if DISCARD.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }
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

/// An exported value as an encoder tree, with the YAML `tags` of nodes by child-index path.
fn build<'a>(
    b: &mut Builder<'a>,
    e: &'a cuecue::Exported,
    path: &mut Vec<usize>,
    tags: &[(Vec<usize>, String)],
) -> NodeId {
    // Nested values recurse here, on a grown stack as Go's goroutine stacks grow.
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, || {
        build_inner(b, e, path, tags)
    })
}

fn build_inner<'a>(
    b: &mut Builder<'a>,
    e: &'a cuecue::Exported,
    path: &mut Vec<usize>,
    tags: &[(Vec<usize>, String)],
) -> NodeId {
    use cuecue::Exported as E;
    let sp = Span::new(0, 0);
    let id = match e {
        E::Null => b.scalar(Kind::Null, sp),
        E::Bool(x) => b.scalar(Kind::Bool(*x), sp),
        E::Num(n) => {
            let t = n.to_json();
            match n.kind() {
                cuecue::NumKind::Int => b.scalar(Kind::Int(t.into()), sp),
                cuecue::NumKind::Float => b.scalar(Kind::Float(t.into()), sp),
            }
        }
        E::String(s) => b.string(s.as_str(), sp),
        E::Bytes(x) => b.scalar(Kind::Bytes(x.as_slice().into()), sp),
        E::List(xs) => {
            let mut ids = Vec::with_capacity(xs.len());
            for (i, x) in xs.iter().enumerate() {
                path.push(i);
                ids.push(build(b, x, path, tags));
                path.pop();
            }
            b.list(&ids, sp)
        }
        E::Struct(fs) => {
            let mut ids = Vec::with_capacity(fs.len() * 2);
            for (i, (k, v)) in fs.iter().enumerate() {
                ids.push(b.string(k.as_str(), sp));
                path.push(i);
                ids.push(build(b, v, path, tags));
                path.pop();
            }
            b.map(&ids, sp)
        }
    };
    if let Some((_, t)) = tags.iter().find(|(p, _)| p == path) {
        b.tag(id, t.as_str());
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 12,000-field chain encodes as YAML and TOML on a 2 MiB thread (YAML and TOML output
    /// grows quadratically with depth, so this stays small); as JSON it fails like Go's
    /// json.Encoder, past its scanner's 10,000 levels.
    #[test]
    fn deep_values_encode() {
        let h = std::thread::spawn(|| {
            let mut e = cuecue::Exported::Null;
            for _ in 0..12_000 {
                e = cuecue::Exported::Struct(vec![("a".into(), e)]);
            }
            let mut b = Builder::new(FileId(0));
            let root = build(&mut b, &e, &mut Vec::new(), &[]);
            b.document(root);
            let data = b.finish();
            let root = data.root().expect("root");
            assert!(yaml::encode(root, false).ends_with("a: null\n"));
            assert!(toml::encode(root).is_ok());
            let j = e.to_json();
            let err = json::compact(j.as_bytes()).expect_err("too deep");
            assert_eq!(err.message, "exceeded max depth");
        });
        assert!(h.join().is_ok());
    }
}
