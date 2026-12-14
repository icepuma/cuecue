//! Writing exported values: `--out json|yaml|toml|text|cue` and `-o/--outfile`.

use cuecue_load::{FileKind, Interpretation, OutputFile};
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
    /// `ini`, with its `flavor=` (`""`: generic).
    Ini(&'static str),
    /// Raw bytes of a string or bytes value.
    Binary,
    /// Protocol buffers text format (written from values: see `cuecue::Context::textproto`).
    Textproto,
}

impl Format {
    pub(crate) fn parse(s: &str) -> Result<Format> {
        Self::from_kind(OutputFile::parse(&format!("{s}:-"), FileKind::Json)?.kind)
    }

    pub(crate) fn from_ext(name: &str) -> Option<Format> {
        Self::from_kind(FileKind::of_path(name)?).ok()
    }

    fn from_kind(kind: FileKind) -> Result<Self> {
        Ok(match kind {
            FileKind::Json | FileKind::Jsonl => Self::Json,
            FileKind::Yaml => Self::Yaml,
            FileKind::Toml => Self::Toml,
            FileKind::Text => Self::Text,
            FileKind::Cue => Self::Cue,
            FileKind::Ini(flavor) => Self::Ini(flavor.unwrap_or_default()),
            FileKind::Binary => Self::Binary,
            FileKind::Textproto => Self::Textproto,
            other => {
                return Err(Fail::new(format!(
                    "unsupported encoding {:?}",
                    other.encoding()
                )));
            }
        })
    }
}

/// Where and how to write: from `--out` and `-o/--outfile` (`[fmt:]file` or `-`).
#[derive(Debug)]
pub(crate) struct Sink {
    pub format: Format,
    pub interpretation: Option<Interpretation>,
    pub all_schemas: bool,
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
    /// Per document of [`Sink::encode`]: YAML tags and source literals by child-index path
    /// ([`cuecue::Context::yaml_metadata`]).
    pub yaml_metadata: Vec<Vec<(Vec<usize>, cuecue::YamlMetadata)>>,
}

impl Sink {
    pub(crate) fn new(
        out: Option<&str>,
        outfile: Option<&str>,
        force: bool,
        escape: bool,
        mode: &str,
    ) -> Result<Sink> {
        let name = outfile.filter(|s| !s.is_empty()).unwrap_or("-");
        let qualified;
        let spec = if let Some(out) = out.filter(|s| !s.is_empty()) {
            if out.contains(':') && name.contains(':') {
                return Err(Fail::new(
                    "cannot specify qualifier in both --out and --outfile",
                ));
            }
            qualified = format!("{out}:{name}");
            &qualified
        } else {
            name
        };
        let default = if matches!(mode, "def" | "eval") {
            FileKind::Cue
        } else {
            FileKind::Json
        };
        let target = OutputFile::parse(spec, default)?;
        if target.interpretation == Some(Interpretation::Auto) {
            return Err(Fail::new("unsupported interpretation \"auto\""));
        }
        let sink = Sink {
            format: Format::from_kind(target.kind)?,
            interpretation: target.interpretation,
            all_schemas: target.tags.all_schemas.unwrap_or(false),
            file: (target.name != "-").then(|| target.name.to_owned()),
            force,
            escape,
            compact: target.compact,
            indent_seq: target.indent_sequences,
            package: None,
            form: target.form,
            yaml_metadata: Vec::new(),
        };
        sink.check_form(mode)?;
        Ok(sink)
    }

    /// Checks the `-o` form qualifier against the form `mode` (`export`, `eval`, `def`) writes
    /// CUE in: export writes data, def a schema (or a graph), eval its final form.
    fn check_form(&self, mode: &str) -> Result<()> {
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
    pub(crate) fn encode(&self, docs: &[(String, cuecue::Exported)]) -> Result<Vec<u8>> {
        self.encode_with(docs, &mut |_, _| None)
    }

    /// Like [`Sink::encode`]; `pos` gives the source position of a path in a document, for
    /// encoder errors.
    pub(crate) fn encode_with(
        &self,
        docs: &[(String, cuecue::Exported)],
        pos: &mut dyn FnMut(usize, &str) -> Option<String>,
    ) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for (i, (path, e)) in docs.iter().enumerate() {
            let j;
            let data = if self.format == Format::Json {
                j = e.to_json();
                // Go's json.Encoder checks MarshalJSON output with compact (its scanner), whose
                // errors (such as "exceeded max depth" past 10,000 levels) print as they are.
                json::compact(j.as_bytes()).map_err(|e| Fail::new(e.message))?;
                json::decode(&j, FileId(0)).map_err(|e| Fail::new(e.to_string()))?
            } else {
                let metadata = self.yaml_metadata.get(i).map_or(&[][..], Vec::as_slice);
                let preview = (self.format == Format::Yaml).then(yaml::goccy);
                cuecue::exported_data(e, metadata, preview)
            };
            let Some(root) = data.root() else { continue };
            if i > 0 && self.format == Format::Yaml {
                out.extend_from_slice(b"---\n");
            }
            match self.format {
                Format::Json => {
                    out.extend(
                        json::encode(root, if self.compact { "" } else { "    " }, self.escape)
                            .into_bytes(),
                    );
                    out.push(b'\n');
                }
                Format::Yaml => out.extend(yaml::encode(root, self.indent_seq).into_bytes()),
                Format::Toml => {
                    out.extend(
                        toml::encode(root)
                            .map_err(|e| Fail::new(format!("toml: {e}")))?
                            .into_bytes(),
                    );
                }
                Format::Cue | Format::Textproto => {
                    return Err(Fail::new("internal: --out cue and textproto encode values"));
                }
                Format::Ini(f) => {
                    out.extend(
                        crate::encodings::encode_ini(root, f, &mut |p| pos(i, p))?.into_bytes(),
                    );
                }
                Format::Binary => match root.kind() {
                    Kind::String(s) => out.extend_from_slice(s.as_bytes()),
                    Kind::Bytes(b) => out.extend_from_slice(b),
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
                        out.extend_from_slice(s.as_bytes());
                        out.push(b'\n');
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
    pub(crate) fn write(&self, text: &(impl AsRef<[u8]> + ?Sized)) -> Result<()> {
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
        file.and_then(|mut w| w.write_all(text.as_ref()))
            .map_err(|e| Fail::new(format!("error writing \"{f}\": {e}")))
    }
}

/// Set by `CUE_BENCH`: what commands print to stdout is dropped (Go's `cmd.SetOut(io.Discard)`).
static DISCARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Drops all further output to stdout through [`stdout`].
pub(crate) fn discard_stdout() {
    DISCARD.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Writes to stdout, ignoring a closed pipe.
pub(crate) fn stdout(text: &(impl AsRef<[u8]> + ?Sized)) -> Result<()> {
    if DISCARD.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(());
    }
    let mut o = std::io::stdout().lock();
    match o.write_all(text.as_ref()).and_then(|()| o.flush()) {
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
            let data = cuecue::exported_data(&e, &[], None);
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
