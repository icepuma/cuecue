//! Data files read as schemas (Go's `internal/encoding` interpretations): `jsonschema:` and
//! `openapi:` files, and `.json`/`.yaml`/... files whose value is detected as one, are
//! converted to CUE by the host's [`Interpreter`] and join their instance as CUE files, like
//! Go's `build.Instance.AddSyntax`.

use std::fmt;
use std::sync::Arc;

use cuecue_encoding::{Data, NodeId, NodeRef};
use cuecue_load::{DataFile, File, FileKind, FileOrigin, Instance, Interpretation, SchemaTags};

use crate::context::Context;
use crate::error::Error;

/// A schema document to convert to CUE.
#[derive(Debug)]
#[non_exhaustive]
pub struct Schema<'a> {
    /// [`Interpretation::JsonSchema`] or [`Interpretation::OpenApi`].
    pub interpretation: Interpretation,
    /// The qualifier's tags, with Go's defaults ([`SchemaTags::resolved`]).
    pub tags: SchemaTags,
    pub data: &'a Data<'a>,
    /// The document of `data` to convert.
    pub document: NodeId,
    /// The source `data` was decoded from.
    pub src: &'a str,
    /// The file as `cue` names it in messages.
    pub name: &'a str,
    /// The source is YAML (else JSON).
    pub yaml: bool,
    /// The package clause to add (`-p`), or empty.
    pub package: &'a str,
    /// The language version the CUE must be valid at, or empty for the latest.
    pub language_version: &'a str,
}

impl<'a> Schema<'a> {
    /// Document `document` of `data`, decoded from JSON `src` of file `name`, with default
    /// tags and no package clause.
    pub fn new(
        interpretation: Interpretation,
        data: &'a Data<'a>,
        document: NodeId,
        src: &'a str,
        name: &'a str,
    ) -> Self {
        Schema {
            interpretation,
            tags: SchemaTags::default().resolved(),
            data,
            document,
            src,
            name,
            yaml: false,
            package: "",
            language_version: "",
        }
    }
}

/// A schema converted to CUE.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Converted {
    /// The CUE source.
    pub text: String,
    /// `(CUE offset, source offset)` pairs mapping `text` back to the schema's source,
    /// ordered by CUE offset.
    pub map: Vec<(u32, u32)>,
    /// The number of `//` lines `text` starts with that are the generator's comment of the
    /// file (the schema's title and description). Go's generator makes it a comment group
    /// of its own, which a parser of the text would join to a first field's doc comment, so
    /// the schema is compiled without it.
    pub head: usize,
}

impl Converted {
    pub fn new(text: String, map: Vec<(u32, u32)>, head: usize) -> Self {
        Converted { text, map, head }
    }

    /// The text without the [`Converted::head`] lines (and the blank lines after them),
    /// with its map, and the head lines.
    fn split_head(self) -> (String, Vec<(u32, u32)>, Vec<String>) {
        let mut lines = Vec::new();
        let mut at = 0;
        for line in self.text.split_inclusive('\n') {
            let l = line.trim();
            if lines.len() == self.head && !l.is_empty() {
                break;
            }
            if !l.is_empty() {
                lines.push(l.to_owned());
            }
            at += line.len();
        }
        let cut = u32::try_from(at).unwrap_or(u32::MAX);
        let map = (self.map.into_iter())
            .filter(|&(c, _)| c >= cut)
            .map(|(c, s)| (c - cut, s))
            .collect();
        (self.text[at..].to_owned(), map, lines)
    }
}

/// Converts schemas to CUE (Go's `jsonschema.Extract` and `openapi.Extract`). Set with
/// [`Context::set_interpreter`]; `cuecue-schema` provides one.
#[derive(Clone)]
pub struct Interpreter(Arc<Convert>);

type Convert = dyn Fn(&Schema<'_>) -> Result<Converted, String> + Send + Sync;

impl Interpreter {
    pub fn new(
        f: impl Fn(&Schema<'_>) -> Result<Converted, String> + Send + Sync + 'static,
    ) -> Self {
        Interpreter(Arc::new(f))
    }
}

impl fmt::Debug for Interpreter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Interpreter")
    }
}

/// Go's `encoding.Detect`: `OpenAPI` by an `openapi: "3.…"` field with `info.title` and
/// `info.version` strings, JSON Schema by a `$schema` URL on `json-schema.org` ending in
/// `/schema`.
pub fn detect(doc: NodeRef<'_, '_>) -> Option<Interpretation> {
    fn get<'d, 'a>(n: NodeRef<'d, 'a>, k: &str) -> Option<NodeRef<'d, 'a>> {
        n.entries()
            .find(|(l, _)| l.as_str() == Some(k))
            .map(|(_, v)| v)
    }
    fn string<'d>(n: Option<NodeRef<'d, '_>>) -> Option<&'d str> {
        n.and_then(NodeRef::as_str)
    }
    let info = get(doc, "info");
    if string(get(doc, "openapi")).is_some_and(|s| s.starts_with("3."))
        && string(info.and_then(|i| get(i, "title"))).is_some()
        && string(info.and_then(|i| get(i, "version"))).is_some()
    {
        return Some(Interpretation::OpenApi);
    }
    let url = string(get(doc, "$schema"))?;
    is_json_schema_url(url).then_some(Interpretation::JsonSchema)
}

/// Go's `isJSONSchema` on a parsed URL: host `json-schema.org`, last path element `schema`.
fn is_json_schema_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if scheme.is_empty() {
        return false;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    let path = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    host == "json-schema.org" && path.rsplit('/').next() == Some("schema")
}

impl Context {
    /// Sets the converter for data files read as schemas. Without one, files with an
    /// explicit `jsonschema:`/`openapi:` interpretation are an error and detected schemas
    /// stay data.
    pub fn set_interpreter(&mut self, i: Interpreter) {
        self.interpreter = Some(i);
    }

    /// Converts the data files of `inst` that are schemas to CUE files of it (Go's
    /// `AddSyntax`). `package` is the package clause to give them (`-p`). Without other data
    /// the schemas are the values instead (Go's `getDecoders` swap): they stay data files,
    /// each document converted as it is read.
    pub(crate) fn interpret(
        &mut self,
        inst: &mut Instance,
        package: Option<&str>,
    ) -> Result<(), Error> {
        let (mut schemas, mut values) = (Vec::new(), Vec::new());
        for df in std::mem::take(&mut inst.data) {
            match self.schema_file(&df)? {
                Some(json) => schemas.push(json),
                None => values.push(df),
            }
        }
        if values.is_empty() {
            inst.data = schemas;
            return Ok(());
        }
        for df in &schemas {
            let files = self.convert(df, inst, package)?;
            inst.files.extend(files);
        }
        inst.data = values;
        Ok(())
    }

    /// A data file read as a schema (Go classifies a file by its first document), with a
    /// schema written as CUE (`openapi+cue:`) as JSON; `None` if it is data.
    fn schema_file(&mut self, df: &DataFile) -> Result<Option<DataFile>, Error> {
        let Some(interp) = df.interpretation else {
            return Ok(None);
        };
        let name = self.display(&df.path);
        let json = if df.kind == FileKind::Cue {
            let v = self.compile_source(&name, df.text().unwrap_or_default())?;
            let mut json = df.clone();
            json.kind = FileKind::Json;
            json.content = cuecue_load::Content::Text(self.export_json(v)?);
            json
        } else {
            df.clone()
        };
        // Go's getDecoders: a file read as a schema is one whatever it holds (decode errors
        // are reported when it is converted); an `auto:` one if its first document is one
        // (decode errors are then reported when the file is read as data).
        if interp != Interpretation::Auto {
            if self.interpreter.is_none() {
                return Err(no_interpreter(interp));
            }
            return Ok(Some(json));
        }
        let Ok(decoded) = json.decode(cuecue_encoding::FileId(0)) else {
            return Ok(None);
        };
        if self.interpreter.is_none() || decoded.documents().next().and_then(detect).is_none() {
            return Ok(None);
        }
        Ok(Some(json))
    }

    /// The CUE files of a schema file, one per document; a document that is no schema joins
    /// the schema as data.
    fn convert(
        &mut self,
        df: &DataFile,
        inst: &Instance,
        package: Option<&str>,
    ) -> Result<Vec<File>, Error> {
        let Some(interp) = df.interpretation else {
            return Ok(Vec::new());
        };
        let name = self.display(&df.path);
        let (src, kind) = (Arc::<str>::from(df.text().unwrap_or_default()), df.kind);
        let decoded = df.decode(cuecue_encoding::FileId(0)).map_err(|e| {
            let fi = self.add_loaded_file(&df.path, &src);
            self.decode_error(&df.path, fi, &e)
        })?;
        let docs: Vec<(NodeRef<'_, '_>, Option<Interpretation>)> = decoded
            .documents()
            .map(|d| match interp {
                Interpretation::Auto => (d, detect(d)),
                i => (d, Some(i)),
            })
            .collect();
        let Some(interpreter) = self.interpreter.clone() else {
            return Err(no_interpreter(interp));
        };
        let mut files = Vec::new();
        for (doc, interpretation) in docs {
            let mut floats = Vec::new();
            let (text, map, head) = if let Some(interpretation) = interpretation {
                let schema = Schema {
                    interpretation,
                    tags: df.tags.resolved(),
                    data: &decoded,
                    document: doc.id(),
                    src: &src,
                    name: &name,
                    yaml: kind == FileKind::Yaml,
                    package: package.unwrap_or_default(),
                    language_version: inst.language_version.as_deref().unwrap_or_default(),
                };
                (interpreter.0)(&schema).map_err(Error::msg)?.split_head()
            } else {
                let mut t = crate::data::Text::default();
                t.node(doc, &src, kind == FileKind::Json);
                floats = t.floats;
                (t.text, t.map, Vec::new())
            };
            let mut file = File::parse(df.path.clone(), text, inst.language_version.clone());
            file.origin = Some(Arc::new(FileOrigin {
                source: Arc::clone(&src),
                map,
                schema: interpretation.map(|i| (i, head)),
            }));
            Arc::get_mut(&mut file.parsed)
                .expect("just parsed")
                .ast
                .mark_float_literals(&floats);
            files.push(file);
        }
        Ok(files)
    }

    /// A document of a data file that is a schema (read with `jsonschema:`/`openapi:`, or
    /// detected), converted to CUE: Go's decoder interprets each document it streams. A
    /// `placed` document (`-l`, `--list`, `--with-context`) is the
    /// converted file as an expression, as Go's `placeOrphans` places it.
    pub(crate) fn interpret_document(
        &self,
        df: &DataFile,
        data: &Data<'_>,
        doc: NodeRef<'_, '_>,
        inst: &Instance,
        opts: &crate::context::DataOptions,
        heads: &mut crate::context::SchemaHeads,
    ) -> Result<Option<crate::data::Text>, Error> {
        let placed = !opts.path.is_empty() || opts.list || opts.with_context;
        let language_version = inst.language_version.as_deref();
        let interpretation = match df.interpretation {
            None => return Ok(None),
            Some(Interpretation::Auto) => match detect(doc) {
                Some(i) => i,
                None => return Ok(None),
            },
            Some(i) => i,
        };
        let Some(interpreter) = &self.interpreter else {
            if df.interpretation == Some(Interpretation::Auto) {
                return Ok(None);
            }
            return Err(no_interpreter(interpretation));
        };
        let name = self.display(&df.path);
        let schema = Schema {
            interpretation,
            tags: df.tags.resolved(),
            data,
            document: doc.id(),
            src: df.text().unwrap_or_default(),
            name: &name,
            yaml: df.kind == FileKind::Yaml,
            package: "",
            language_version: language_version.unwrap_or_default(),
        };
        let (text, map, head) = (interpreter.0)(&schema).map_err(Error::msg)?.split_head();
        if data.documents().next().map(NodeRef::id) == Some(doc.id()) {
            heads.insert(df.path.clone(), (interpretation, head));
        }
        let t = crate::data::Text {
            text,
            map,
            ..Default::default()
        };
        Ok(Some(if placed {
            to_expr(&t, language_version)
        } else {
            t
        }))
    }
}

fn no_interpreter(i: Interpretation) -> Error {
    Error::msg(format!(
        "no interpreter for {} files",
        match i {
            Interpretation::OpenApi => "openapi",
            _ => "jsonschema",
        }
    ))
}

/// Go's `internal.ToExpr` of a converted file, for placing it (`-l`, `--list`): the
/// declarations after its preamble (package clause and imports) as a struct literal.
fn to_expr(t: &crate::data::Text, language_version: Option<&str>) -> crate::data::Text {
    let f = File::parse(
        String::new(),
        t.text.clone(),
        language_version.map(str::to_owned),
    );
    let ast = &f.parsed.ast;
    let start = if ast.file.package.is_none() && ast.file.imports.len == 0 {
        0
    } else {
        ast.file
            .decls
            .ids()
            .next()
            .map_or(t.text.len(), |d| ast.decl_span(ast.decl(d)).start as usize)
    };
    let start32 = u32::try_from(start).unwrap_or(u32::MAX);
    let mut out = crate::data::Text::default();
    // The declarations start on a line of their own, so that a doc comment of the first one
    // stays one.
    out.text.push_str("{\n");
    let base = u32::try_from(out.text.len()).unwrap_or(u32::MAX);
    if let Some(&(_, s)) = t.map.iter().rev().find(|(g, _)| *g <= start32) {
        out.map.push((base, s));
    }
    for &(g, s) in t.map.iter().filter(|(g, _)| *g > start32) {
        out.map.push((g - start32 + base, s));
    }
    out.text.push_str(&t.text[start..]);
    out.text.push_str("\n}");
    out.imports = ast[ast.file.imports]
        .iter()
        .map(|s| s.span.text(&t.text).to_owned())
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_schema_urls() {
        assert!(is_json_schema_url(
            "http://json-schema.org/draft-07/schema#"
        ));
        assert!(is_json_schema_url(
            "https://json-schema.org/draft/2020-12/schema"
        ));
        assert!(!is_json_schema_url(
            "https://json-schema.org/draft/2020-12/meta"
        ));
        assert!(!is_json_schema_url("json-schema.org/schema"));
        assert!(!is_json_schema_url("https://example.com/schema"));
    }
}
